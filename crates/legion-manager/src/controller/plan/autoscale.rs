//! The autoscaler (DESIGN.md §3.3 & §6.13): a replicated service with
//! `autoscale` runs the replica count that brings its tasks' average CPU /
//! memory use and/or cluster-wide HTTP ingress traffic (`rps`, `concurrency`,
//! `p95Latency`) to the configured targets.
//!
//! CPU/memory use comes from the tasks' nodes with their heartbeats (rctl's
//! `pcpu` and `memoryuse`), counted only for ready tasks and only from the node
//! each runs on. HTTP traffic metrics come from the agents' `Route` ingress
//! proxies and are aggregated cluster-wide on the leader.
//!
//! Each configured target recommends a count (staying put within a tenth of its
//! target); the highest recommendation wins, clamped to `[min, max]`. Growth is
//! immediate; shrinking above 0 respects `downDelay`. When `min == 0`
//! (scale-to-zero), shrinking from `>= 1` to `0` additionally requires zero
//! HTTP traffic for `idleTimeout` (default `downDelay`), and any incoming
//! `Dispatcher.WakeService` request or HTTP traffic wakes the service from 0 to
//! at least 1 replica immediately.

use std::time::Duration;

use legion_api::dispatch::TaskUsage;
use legion_api::service::{AutoscaleStatus, ServiceStatus};
use legion_api::task::TaskState;
use tokio::time::Instant;

use super::{Memory, Plan, Service, Task};

/// Use this close to a target, relatively, changes nothing.
const TOLERANCE: f64 = 0.1;

/// The replica count `s` runs now, and its autoscaling status.
pub(super) fn replicas(
    s: &Service,
    tasks: &[&Task],
    previous: &ServiceStatus,
    memory: &mut Memory,
    now: Instant,
    plan: &mut Plan,
) -> (u32, Option<AutoscaleStatus>) {
    let uid = &s.object.metadata.uid;
    let Some(a) = &s.spec.autoscale else {
        memory.recommended.remove(uid);
        memory.last_traffic.remove(uid);
        memory.scaled_to_zero_at.remove(uid);
        return (s.spec.replicas.unwrap_or(1), None);
    };
    let current = previous
        .autoscale
        .as_ref()
        .map_or(s.spec.replicas.unwrap_or(a.min), |x| x.replicas)
        .clamp(a.min, a.max);

    let svc_key = (
        s.object.metadata.namespace.clone(),
        s.object.metadata.name.clone(),
    );
    let ingress = memory.ingress.get(&svc_key).cloned().unwrap_or_default();
    let wake_at = memory.wakes.get(&svc_key).copied();
    let wake_window = a.effective_wake_timeout().max(Duration::from_secs(30));
    let wake_active = wake_at.is_some_and(|w| {
        let after_zero = memory.scaled_to_zero_at.get(uid).is_none_or(|z| w >= *z);
        after_zero && now.saturating_duration_since(w) <= wake_window
    });

    // A service with no ready task yet whose task is actively pulling an image
    // or starting must not be killed mid-boot by a short idleTimeout.
    let has_ready = tasks
        .iter()
        .any(|t| t.active() && t.status.state == TaskState::Running && t.status.ready);
    let booting = !has_ready
        && tasks.iter().any(|t| {
            t.active() && matches!(t.status.state, TaskState::Preparing | TaskState::Starting)
        });

    // Track the last instant traffic, wake, or cold-start boot occurred so
    // idleTimeout never scales down prematurely (during image pulls, cold
    // starts, or right after leader failover).
    if ingress.rps > 0.0 || ingress.in_flight > 0 || (current >= 1 && booting) {
        memory.last_traffic.insert(uid.clone(), now);
    } else if let Some(w) = wake_at.filter(|_| wake_active) {
        let entry = memory.last_traffic.entry(uid.clone()).or_insert(w);
        if w > *entry {
            *entry = w;
        }
    } else if current >= 1 {
        memory.last_traffic.entry(uid.clone()).or_insert(now);
    }

    let mut status = AutoscaleStatus {
        replicas: current,
        ..Default::default()
    };
    if a.has_traffic_target()
        || ingress.rps > 0.0
        || ingress.in_flight > 0
        || ingress.p95_latency_ms.is_some()
    {
        status.rps = Some((ingress.rps * 10.0).round() / 10.0);
        status.in_flight = Some(ingress.in_flight);
        status.p95_latency_ms = ingress.p95_latency_ms;
    }

    let mut recommended = current;
    if current == 0 {
        if wake_active || ingress.rps > 0.0 || ingress.in_flight > 0 {
            let mut need = 1u32;
            if let Some(target_rps) = a.rps
                && ingress.rps > 0.0
            {
                need = need.max((ingress.rps / f64::from(target_rps)).ceil() as u32);
            }
            if let Some(target_conc) = a.concurrency
                && ingress.in_flight > 0
            {
                need =
                    need.max((f64::from(ingress.in_flight) / f64::from(target_conc)).ceil() as u32);
            }
            recommended = need.clamp(1, a.max);
            let entry = memory.last_traffic.entry(uid.clone()).or_insert(now);
            if now > *entry {
                *entry = now;
            }
        } else {
            recommended = 0;
        }
    } else {
        let mut wanted = Vec::new();

        // 1. CPU & Memory targets (rctl reports on ready tasks).
        if a.cpu.is_some() || a.memory.is_some() {
            let ready: Vec<&&Task> = tasks
                .iter()
                .filter(|t| t.active() && t.status.state == TaskState::Running && t.status.ready)
                .collect();
            let measured: Vec<(&Task, TaskUsage)> = ready
                .iter()
                .filter_map(|t| {
                    let key = format!("{}/{}", t.object.metadata.namespace, t.object.metadata.name);
                    let (node, usage) = memory.usage.get(&key)?;
                    (*node == t.spec.node).then_some((**t, *usage))
                })
                .collect();
            if measured.is_empty() {
                if !a.has_traffic_target() {
                    status.message = "no use reported for the service's ready tasks".into();
                }
            } else {
                // Both in thousandths: of a CPU, and of a byte. Each target counts
                // the tasks whose pod requests that resource: one that does not
                // (the old pod, during an update that adds the request) counts as
                // one without a report.
                let request = |t: &Task, cpu: bool| -> f64 {
                    t.spec
                        .pod
                        .containers
                        .iter()
                        .map(|c| {
                            let r = &c.resources.requests;
                            if cpu {
                                r.cpu.map_or(0, |c| c.millis()) as f64
                            } else {
                                r.memory.map_or(0, |m| m.0) as f64
                            }
                        })
                        .sum()
                };
                for (target, cpu, out) in [
                    (a.cpu, true, &mut status.cpu),
                    (a.memory, false, &mut status.memory),
                ] {
                    let Some(target) = target else { continue };
                    let (mut used, mut requested, mut n) = (0.0, 0.0, 0usize);
                    for (t, u) in &measured {
                        let r = request(t, cpu);
                        if r > 0.0 {
                            used += if cpu { u.cpu * 10.0 } else { u.memory as f64 };
                            requested += r;
                            n += 1;
                        }
                    }
                    if requested <= 0.0 {
                        continue;
                    }
                    let percent = 100.0 * used / requested;
                    *out = Some(percent.round() as u32);
                    let ratio = percent / f64::from(target);
                    let missing = (ready.len() - n) as f64;
                    let n = n as f64;
                    wanted.push(if (ratio - 1.0).abs() <= TOLERANCE {
                        current
                    } else if ratio > 1.0 {
                        current.max((n * ratio).ceil() as u32)
                    } else {
                        current.min((n * ratio + missing).ceil() as u32)
                    });
                }
            }
        }

        // 2. HTTP RPS target (cluster-wide RPS / target RPS per replica).
        if let Some(target_rps) = a.rps {
            if ingress.rps <= 0.0 {
                wanted.push(0);
            } else {
                let ratio = (ingress.rps / f64::from(current)) / f64::from(target_rps);
                let ideal = (ingress.rps / f64::from(target_rps)).ceil() as u32;
                wanted.push(if (ratio - 1.0).abs() <= TOLERANCE {
                    current
                } else if ratio > 1.0 {
                    current.max(ideal)
                } else {
                    current.min(ideal)
                });
            }
        }

        // 3. HTTP concurrent in-flight target (cluster-wide in-flight / target per replica).
        if let Some(target_conc) = a.concurrency {
            if ingress.in_flight == 0 {
                wanted.push(0);
            } else {
                let ratio =
                    (f64::from(ingress.in_flight) / f64::from(current)) / f64::from(target_conc);
                let ideal = (f64::from(ingress.in_flight) / f64::from(target_conc)).ceil() as u32;
                wanted.push(if (ratio - 1.0).abs() <= TOLERANCE {
                    current
                } else if ratio > 1.0 {
                    current.max(ideal)
                } else {
                    current.min(ideal)
                });
            }
        }

        // 4. HTTP p95 latency target (cluster-wide p95 ms / target ms).
        if let Some(target_lat) = a.p95_latency {
            let target_ms = target_lat.as_std().as_millis().max(1) as f64;
            if let Some(p95) = ingress.p95_latency_ms {
                let ratio = f64::from(p95) / target_ms;
                let ideal = (f64::from(current) * ratio).ceil() as u32;
                wanted.push(if (ratio - 1.0).abs() <= TOLERANCE {
                    current
                } else if ratio > 1.0 {
                    current.max(ideal)
                } else {
                    current.min(ideal.max(1))
                });
            } else if ingress.rps <= 0.0 && ingress.in_flight == 0 {
                wanted.push(0);
            } else {
                wanted.push(current);
            }
        }

        if let Some(most) = wanted.into_iter().max() {
            recommended = most.clamp(a.min, a.max);
        }
    }

    // Recommendations over the last `downDelay`, starting with the count
    // as it was when this leader first saw the service.
    let window = memory
        .recommended
        .entry(uid.clone())
        .or_insert_with(|| vec![(now, current)]);
    let delay = a.down_delay.as_std();
    window.retain(|(at, _)| *at + delay > now);
    if window
        .last()
        .is_none_or(|(at, r)| *r != recommended || now.duration_since(*at).as_secs() >= 1)
    {
        window.push((now, recommended));
    }

    status.replicas = if recommended >= current {
        recommended
    } else {
        let most = window.iter().map(|(_, r)| *r).max().unwrap_or(recommended);
        if a.min == 0 && recommended == 0 {
            let idle_delay = a.effective_idle_timeout();
            let last = memory.last_traffic.get(uid).copied().unwrap_or(now);
            if now.saturating_duration_since(last) >= idle_delay {
                if current == 1 || most == 0 {
                    0
                } else {
                    if let Some((oldest, _)) = window.first() {
                        plan.wake_at(*oldest + delay);
                    }
                    most.min(current)
                }
            } else {
                plan.wake_at(last + idle_delay);
                most.max(1).min(current)
            }
        } else {
            if most > recommended
                && let Some((oldest, _)) = window.first()
            {
                plan.wake_at(*oldest + delay);
            }
            most.min(current)
        }
    };

    status.scaled_to_zero = a.min == 0 && status.replicas == 0;
    if status.scaled_to_zero {
        memory.scaled_to_zero_at.entry(uid.clone()).or_insert(now);
    } else {
        memory.scaled_to_zero_at.remove(uid);
    }

    (status.replicas, Some(status))
}
