//! Controllers (DESIGN.md §3.3). They run on the leader only: each pass
//! reads Services, Jobs, CronJobs, Tasks, Nodes, Volumes and Namespaces
//! from the local store,
//! plans the writes that converge them ([`plan`]) and makes them with version
//! preconditions, so a write based on stale state fails and the next pass
//! sees the newer state.
//!
//! A pass runs when the store changes (debounced), when a planned wait ends
//! (restart backoff), and every few seconds regardless.

pub mod plan;
#[cfg(test)]
mod plan_tests;
pub(crate) mod simulate;

use std::time::Duration;

use legion_api::{Kind, Object};
use legion_store::{Command, NodeId, Outcome, Precondition, Store};
use tokio::sync::watch;
use tokio::time::Instant;

use plan::{Action, CronJob, Job, Jobs, Memory, Namespaces, Node, Service, Task, Volume, Volumes};

/// Changes arriving within this window are handled in one pass.
const DEBOUNCE: Duration = Duration::from_millis(50);
const PERIOD: Duration = Duration::from_secs(5);

/// Runs the controllers whenever this manager leads, until `closing` turns
/// true.
pub async fn run(
    store: Store,
    id: NodeId,
    usage: std::sync::Arc<crate::usage::Usage>,
    closing: watch::Receiver<bool>,
) {
    while_leading(&store, id, closing, "controllers", || lead(&store, &usage)).await
}

/// Runs `lead` whenever this manager leads, stopping it when another does,
/// until `closing` turns true.
pub(crate) async fn while_leading<F, Fut>(
    store: &Store,
    id: NodeId,
    mut closing: watch::Receiver<bool>,
    what: &str,
    mut lead: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut metrics = store.raft.metrics();
    loop {
        // Wait for leadership.
        loop {
            if *closing.borrow() {
                return;
            }
            if metrics.borrow().current_leader == Some(id) {
                break;
            }
            tokio::select! {
                changed = metrics.changed() => if changed.is_err() { return },
                _ = closing.changed() => {}
            }
        }
        tracing::info!("leading: {what} started");
        tokio::select! {
            _ = lead() => {}
            _ = lost(&mut metrics, id) => tracing::info!("no longer leading: {what} stopped"),
            _ = closing.wait_for(|c| *c) => return,
        }
    }
}

async fn lost(
    metrics: &mut watch::Receiver<openraft::RaftMetrics<NodeId, openraft::BasicNode>>,
    id: NodeId,
) {
    while metrics.borrow().current_leader == Some(id) {
        if metrics.changed().await.is_err() {
            return;
        }
    }
}

async fn lead(store: &Store, usage: &crate::usage::Usage) {
    let mut memory = Memory::default();
    let mut wake_events = usage.wake_events();
    loop {
        let from = match store.applied_version() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("reading the store: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        memory.usage = usage.fresh();
        memory.members = usage.members();
        memory.ingress = usage.ingress();
        memory.wakes = usage.wakes();
        let wake = pass(store, &mut memory).await;
        // Sleep until something changes, the planned wake-up, or the period.
        let mut watcher = match store.watch(from, None) {
            Ok(w) => w,
            Err(_) => continue,
        };
        let deadline = wake.map_or(Instant::now() + PERIOD, |w| w.min(Instant::now() + PERIOD));
        tokio::select! {
            ev = watcher.next() => if ev.is_ok() {
                tokio::time::sleep(DEBOUNCE).await;
            },
            Ok(()) = wake_events.changed() => {},
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

/// One reconcile pass; returns when the next one is due at the latest.
async fn pass(store: &Store, memory: &mut Memory) -> Option<Instant> {
    let (services, jobs, tasks, nodes, volumes, namespaces) = match read(store) {
        Ok(state) => state,
        Err(e) => {
            tracing::warn!("reading the store: {e}");
            return Some(Instant::now() + Duration::from_secs(1));
        }
    };
    let plan = plan::plan(
        &services,
        &jobs,
        &tasks,
        &nodes,
        &volumes,
        &namespaces,
        memory,
        Instant::now(),
    );
    for action in plan.actions {
        if let Err(e) = apply(store, action).await {
            tracing::debug!("controller write: {e}");
        }
    }
    plan.wake
}

type State = (
    Vec<Service>,
    Jobs,
    Vec<Task>,
    Vec<Node>,
    Volumes,
    Namespaces,
);

fn read(store: &Store) -> Result<State, legion_store::Error> {
    // Every kind the plan weighs, read at one version: read one by one, a
    // Service read before its deletion and its Tasks after it made the
    // plan start a Task for a Service that was gone (found by an audit).
    let (_, lists) = store.list_kinds(
        &[
            Kind::ImagePolicy,
            Kind::Service,
            Kind::Job,
            Kind::CronJob,
            Kind::Task,
            Kind::Node,
            Kind::Volume,
            Kind::Namespace,
            Kind::Config,
            Kind::Secret,
        ],
        None,
    )?;
    let [
        policies,
        services,
        jobs,
        cron_jobs,
        tasks,
        nodes,
        volumes,
        namespace_objects,
        configs,
        secrets,
    ]: [Vec<Object>; 10] = lists.try_into().expect("a list for each kind");
    let mut data_map = std::collections::BTreeMap::new();
    for o in configs.into_iter().chain(secrets) {
        let bytes = serde_json::from_value::<legion_api::data::DataSpec>(o.spec)
            .ok()
            .and_then(|d| d.synced_bytes().ok().flatten());
        data_map.insert((o.kind, o.metadata.namespace, o.metadata.name), bytes);
    }
    // The patterns of every ImagePolicy: a pod they cover waits for the
    // resolver's check of its signatures.
    let patterns: Vec<String> = policies
        .iter()
        .filter_map(|o| legion_api::parse::<legion_api::image::ImagePolicySpec>(&o.spec).ok())
        .flat_map(|p| p.images)
        .collect();
    let services = services
        .into_iter()
        .filter_map(|o| {
            let spec: legion_api::service::ServiceSpec = parsed(&o)?;
            let covered = crate::images::covered(&spec.pod, &patterns);
            let data_digest = if spec.update.roll_on_data_change {
                plan::compute_data_digest(&o.metadata.namespace, &spec.pod, &data_map)
            } else {
                String::new()
            };
            Some(Service {
                object: o,
                spec,
                refused: Default::default(),
                covered,
                data_digest,
            })
        })
        .collect();
    let jobs = Jobs {
        jobs: jobs
            .into_iter()
            .filter_map(|o| {
                let spec: legion_api::job::JobSpec = parsed(&o)?;
                let status = status_of(&o);
                let covered = crate::images::covered(&spec.pod, &patterns);
                Some(Job {
                    object: o,
                    spec,
                    status,
                    covered,
                })
            })
            .collect(),
        cron_jobs: cron_jobs
            .into_iter()
            .filter_map(|o| {
                let spec = parsed(&o)?;
                let status = status_of(&o);
                Some(CronJob {
                    object: o,
                    spec,
                    status,
                })
            })
            .collect(),
        wall: legion_api::clock::now(),
    };
    let tasks = tasks
        .into_iter()
        .filter_map(|o| {
            let spec = parsed(&o)?;
            let status = serde_json::from_value(o.status.clone()).unwrap_or_default();
            Some(Task {
                object: o,
                spec,
                status,
            })
        })
        .collect();
    let nodes = nodes
        .into_iter()
        .filter_map(|o| {
            let spec = parsed(&o)?;
            let status = serde_json::from_value(o.status.clone()).unwrap_or_default();
            Some(Node {
                object: o,
                spec,
                status,
            })
        })
        .collect();
    let volumes = volumes
        .into_iter()
        .filter_map(|o| {
            let spec = parsed(&o)?;
            let status = status_of(&o);
            let key = (o.metadata.namespace.clone(), o.metadata.name.clone());
            Some((
                key,
                Volume {
                    object: o,
                    spec,
                    status,
                },
            ))
        })
        .collect();
    let mut namespaces = Namespaces::default();
    for o in namespace_objects {
        let Some(spec) = parsed::<legion_api::admit::NamespaceSpec>(&o) else {
            continue;
        };
        if let Some(q) = spec.quota {
            namespaces.quotas.insert(o.metadata.name.clone(), q);
        }
        namespaces.security.insert(o.metadata.name, spec.security);
    }
    Ok((services, jobs, tasks, nodes, volumes, namespaces))
}

/// The cluster as the controller reads it, for a dry run.
pub(crate) fn read_cluster(store: &Store) -> Result<plan::dryrun::Cluster, legion_store::Error> {
    let (services, jobs, tasks, nodes, volumes, namespaces) = read(store)?;
    Ok(plan::dryrun::Cluster {
        services,
        jobs,
        tasks,
        nodes,
        volumes,
        namespaces,
    })
}

fn status_of<T: serde::de::DeserializeOwned + Default>(o: &Object) -> T {
    serde_json::from_value(o.status.clone()).unwrap_or_default()
}

fn parsed<T: legion_api::Spec>(o: &Object) -> Option<T> {
    match legion_api::parse(&o.spec) {
        Ok(spec) => Some(spec),
        Err(e) => {
            tracing::warn!(object = %o.key(), "unreadable spec: {e}");
            None
        }
    }
}

pub(crate) async fn apply(store: &Store, action: Action) -> Result<(), String> {
    let command = match action {
        Action::Create(object) => Command::Put {
            object,
            precondition: Precondition::MustNotExist,
        },
        Action::Update(object, version) => Command::Put {
            object,
            precondition: Precondition::Version(version),
        },
        Action::Delete(key, version) => Command::Delete {
            key,
            precondition: Precondition::Version(version),
        },
    };
    let out = tokio::time::timeout(crate::COMMIT_TIMEOUT, store.client_write(command))
        .await
        .map_err(|_| crate::no_quorum().message().to_owned())?
        .map_err(|e| e.to_string())?;
    match out.data {
        Outcome::Written(_) | Outcome::Deleted { .. } => Ok(()),
        other => Err(format!("{other:?}")),
    }
}
