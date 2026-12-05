//! Sessions with tasks' containers (DESIGN.md §4.2): `logs`, `exec` and
//! `port-forward`. Agents keep a `Sessions` stream open with every manager;
//! a user opens a session at any of them, which checks their rights,
//! offers it down the stream of the task's node, and joins the user's
//! stream to the one the agent opens with `Attach`. Nothing is forwarded
//! between managers, and nodes need no port of their own.
//!
//! Logs take `view` in the task's namespace; exec and port-forward, which
//! act inside the pod, take `edit`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use legion_api::task::{TaskSpec, TaskState, TaskStatus};
use legion_api::{Kind, Object, ObjectKey};
use legion_proto::v1::pods_server::Pods;
use legion_proto::v1::session_frame::Frame;
use legion_proto::v1::session_open::Action;
use legion_proto::v1::{InputClosed, SessionFrame, SessionOffer, SessionOpen};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};

use crate::api::{ApiService, check_namespace};
use crate::authz::Verb;

/// How long an agent has to attach to a session offered to it.
pub(crate) const ATTACH_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a client has to send its `open` frame.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) type Frames = ReceiverStream<Result<SessionFrame, Status>>;

/// The agents connected to this manager and the sessions offered to them.
#[derive(Default)]
pub(crate) struct Hub {
    inner: Mutex<HubState>,
}

#[derive(Default)]
struct HubState {
    /// Each node's `Sessions` streams, newest last; a reconnecting agent
    /// may briefly have two.
    agents: HashMap<String, Vec<mpsc::Sender<Result<SessionOffer, Status>>>>,
    /// Offered sessions waiting for their agent to attach, by id.
    pending: HashMap<String, Pending>,
}

struct Pending {
    node: String,
    attached: oneshot::Sender<Attachment>,
}

/// An offered session's entry in [`HubState::pending`], removed when
/// dropped (an agent attaching has removed it already).
struct Waiting<'a> {
    hub: &'a Hub,
    id: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.hub.inner.lock().unwrap().pending.remove(&self.id);
    }
}

/// An agent's end of a session.
pub(crate) struct Attachment {
    pub(crate) from_agent: Streaming<SessionFrame>,
    pub(crate) to_agent: mpsc::Sender<Result<SessionFrame, Status>>,
}

impl Hub {
    /// A new `Sessions` stream for `node`.
    pub(crate) fn follow(&self, node: &str) -> ReceiverStream<Result<SessionOffer, Status>> {
        let (tx, rx) = mpsc::channel(16);
        let mut s = self.inner.lock().unwrap();
        let streams = s.agents.entry(node.to_owned()).or_default();
        streams.retain(|t| !t.is_closed());
        streams.push(tx);
        ReceiverStream::new(rx)
    }

    /// Offers a session to `node`'s agent; resolves once it attaches.
    pub(crate) async fn offer(
        self: &Arc<Self>,
        node: &str,
        offer: SessionOffer,
    ) -> Result<Attachment, Status> {
        self.offer_within(node, offer, ATTACH_TIMEOUT).await
    }

    async fn offer_within(
        self: &Arc<Self>,
        node: &str,
        offer: SessionOffer,
        limit: Duration,
    ) -> Result<Attachment, Status> {
        let id = offer.id.clone();
        let (attached, wait) = oneshot::channel();
        let agent = {
            let mut s = self.inner.lock().unwrap();
            let agent = s.agents.get_mut(node).and_then(|streams| {
                streams.retain(|t| !t.is_closed());
                streams.last().cloned()
            });
            if agent.is_some() {
                s.pending.insert(
                    id.clone(),
                    Pending {
                        node: node.to_owned(),
                        attached,
                    },
                );
            }
            agent
        };
        let agent = agent.ok_or_else(|| {
            Status::unavailable(format!(
                "the agent of node {node} is not connected to this manager"
            ))
        })?;
        // However this ends, given up on included, the offer goes.
        let _waiting = Waiting { hub: self, id };
        // The time counts from the offer, its queueing included: an agent
        // that stopped taking offers has a full queue.
        let offered = async {
            agent
                .send(Ok(offer))
                .await
                .map_err(|_| Status::unavailable(format!("the agent of node {node} went away")))?;
            wait.await
                .map_err(|_| Status::unavailable(format!("the agent of node {node} went away")))
        };
        tokio::time::timeout(limit, offered)
            .await
            .unwrap_or_else(|_| {
                Err(Status::unavailable(format!(
                    "the agent of node {node} did not take the session"
                )))
            })
    }

    /// An agent attaching to session `id`; `node` is the node it acts for,
    /// or `None` for a manager or without TLS, which may attach to any.
    pub(crate) fn attach(
        &self,
        node: Option<&str>,
        id: &str,
        from_agent: Streaming<SessionFrame>,
    ) -> Result<Frames, Status> {
        let mut s = self.inner.lock().unwrap();
        let unknown = || Status::not_found(format!("no session {id} is waiting"));
        match s.pending.get(id) {
            Some(p) if node.is_none_or(|n| n == p.node) => {}
            _ => return Err(unknown()),
        }
        let pending = s.pending.remove(id).expect("checked");
        drop(s);
        let (to_agent, rx) = mpsc::channel(16);
        pending
            .attached
            .send(Attachment {
                from_agent,
                to_agent,
            })
            .map_err(|_| unknown())?;
        Ok(ReceiverStream::new(rx))
    }
}

#[derive(Clone)]
pub(crate) struct PodsService {
    pub(crate) api: ApiService,
}

#[tonic::async_trait]
impl Pods for PodsService {
    type SessionStream = Frames;

    async fn session(
        &self,
        req: Request<Streaming<SessionFrame>>,
    ) -> Result<Response<Frames>, Status> {
        let actor = crate::audit::actor(&req, self.api.peer_tls.is_some());
        let caller = self.api.caller(&req)?;
        let mut from_user = req.into_inner();
        let open = match tokio::time::timeout(OPEN_TIMEOUT, from_user.next()).await {
            Ok(Some(Ok(SessionFrame {
                frame: Some(Frame::Open(open)),
            }))) => open,
            Ok(Some(Err(status))) => return Err(status),
            _ => return Err(Status::invalid_argument("a session starts with `open`")),
        };
        let mut open = open;
        if open.namespace.is_empty() {
            open.namespace = "default".into();
        }
        check_namespace(&open.namespace)?;
        let verb = match open.action {
            Some(Action::Logs(_)) => Verb::Read,
            // Reading a task's files is as much as a shell in it.
            Some(Action::Exec(_) | Action::Port(_) | Action::Files(_)) => Verb::Write,
            Some(
                Action::VolumeSend(_)
                | Action::VolumeReceive(_)
                | Action::VolumeDrop(_)
                | Action::ReplicaSend(_)
                | Action::ReplicaReceive(_)
                | Action::SeedSend(_)
                | Action::SeedReceive(_)
                | Action::ResumeToken(_)
                | Action::SnapshotGuid(_)
                | Action::ExportSync(_),
            ) => {
                return Err(Status::invalid_argument(
                    "volumes move between nodes only when the managers move them",
                ));
            }
            Some(Action::VolumeExport(_) | Action::VolumeImport(_)) => {
                return Err(Status::invalid_argument(
                    "a volume's data is backed up and restored with `legion volume backup` and `restore`",
                ));
            }
            Some(Action::Build(_)) => {
                return Err(Status::invalid_argument(
                    "images are built by applying a Build, which the managers run",
                ));
            }
            Some(Action::VolumeSnapshot(_)) => {
                return Err(Status::invalid_argument(
                    "volume snapshots go through Volumes.Snapshot",
                ));
            }
            Some(Action::BackupRun(_) | Action::BackupList(_) | Action::BackupRestore(_)) => {
                return Err(Status::invalid_argument(
                    "a Volume's backups go through its `backup` and Volumes.Backups and RestoreFrom",
                ));
            }
            Some(Action::ArchiveRun(_)) => {
                return Err(Status::invalid_argument(
                    "a database's log is archived by the managers, as its `replication.archive` says",
                ));
            }
            Some(Action::ArchiveFetch(_)) => {
                return Err(Status::invalid_argument(
                    "a database's log is fetched by the managers, as its `replication.restore` says",
                ));
            }
            Some(Action::ImageOp(_)) => {
                return Err(Status::invalid_argument(
                    "node image actions go through Cluster.NodeImages",
                ));
            }
            Some(Action::Doctor(_)) => {
                return Err(Status::invalid_argument(
                    "a node's diagnosis goes through Cluster.Diagnose",
                ));
            }
            Some(Action::Connections(_)) => {
                return Err(Status::invalid_argument(
                    "nodes' connections go through Cluster.Connections",
                ));
            }
            None => return Err(Status::invalid_argument("the session needs an action")),
        };
        let action = match open.action {
            Some(Action::Logs(_)) => "logs",
            Some(Action::Port(_)) => "port-forward",
            Some(Action::Files(_)) => "files",
            _ => "exec",
        };
        let target = crate::audit::target("Task", &open.namespace, &open.task);
        let opened = async {
            // A follower serves sessions from its own replica (its agents
            // attach to it), which may lag the leader or be cut off from it:
            // RoleBindings revoked there still let the caller in. So the
            // replica first catches up with the leader, which confirms it
            // still leads; cut off, the session is refused.
            self.api.consistent().await?;
            caller.check(&self.api.store, verb, Kind::Task, &open.namespace)?;
            let task = self.task(&open, verb == Verb::Read)?;
            let spec: TaskSpec = legion_api::parse(&task.spec).map_err(internal)?;
            let status: TaskStatus =
                serde_json::from_value(task.status.clone()).unwrap_or_default();
            open.task = task.metadata.name.clone();
            open.container = container(&spec, &open.container, &open.task)?;
            been_on_node(&spec, &status, &open.task)?;
            let interactive = !matches!(open.action, Some(Action::Logs(_)));
            if interactive && status.state != TaskState::Running {
                return Err(Status::failed_precondition(format!(
                    "task {} is {}, not running",
                    open.task,
                    serde_json::to_value(status.state)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default()
                )));
            }
            let namespace = open.namespace.clone();
            let offer = SessionOffer {
                id: legion_pki::random_secret(),
                open: Some(open),
                task_uid: task.metadata.uid.clone(),
                pod_ip: status.ip.unwrap_or_default(),
            };
            let mut closing = self.api.closing.clone();
            let attachment = tokio::select! {
                a = self.api.sessions.offer(&spec.node, offer) => a?,
                _ = closing.wait_for(|c| *c) => {
                    return Err(Status::unavailable("the manager is shutting down"));
                }
            };
            let (to_user, rx) = mpsc::channel(16);
            // The caller's rights are checked again every few seconds, as a
            // removed worker's streams are: a session ends once they're gone.
            let store = self.api.store.clone();
            let revoked = async move {
                loop {
                    tokio::time::sleep(crate::authz::REVOCATION_CHECK).await;
                    if let Err(e) = caller.check(&store, verb, Kind::Task, &namespace) {
                        return e;
                    }
                }
            };
            tokio::spawn(relay(
                from_user,
                to_user,
                attachment,
                revoked,
                self.api.closing.clone(),
            ));
            Ok(Response::new(ReceiverStream::new(rx)))
        }
        .await;
        self.api.audited(actor, action, target, opened)
    }
}

impl PodsService {
    /// The task `open` names, or a running task of the Service, or else the
    /// Job, it names. With `finished`, a Service or Job with none running
    /// gives the task that last ended on a node, whose output the node
    /// keeps.
    fn task(&self, open: &SessionOpen, finished: bool) -> Result<Object, Status> {
        let store = &self.api.store;
        let key = ObjectKey::new(Kind::Task, &open.namespace, &open.task);
        if let Some(t) = store.get(&key).map_err(internal)? {
            return Ok(t);
        }
        let mut tasks: Vec<(Object, bool, TaskState, bool)> = store
            .list(Kind::Task, Some(&open.namespace))
            .map_err(internal)?
            .objects
            .into_iter()
            .filter_map(|t| {
                let spec = legion_api::parse::<TaskSpec>(&t.spec).ok()?;
                (spec.service == open.task).then_some(())?;
                let status =
                    serde_json::from_value::<TaskStatus>(t.status.clone()).unwrap_or_default();
                let on_node = on_node(&spec, &status);
                Some((t, spec.job, status.state, on_node))
            })
            .collect();
        let exists = |kind| {
            let key = ObjectKey::new(kind, &open.namespace, &open.task);
            store.get(&key).map(|o| o.is_some()).map_err(internal)
        };
        let job = if exists(Kind::Service)? {
            false
        } else if exists(Kind::Job)? {
            true
        } else if let Some((_, job, ..)) = tasks.first() {
            *job
        } else {
            return Err(Status::not_found(format!(
                "no task, service or job {} in namespace {}",
                open.task, open.namespace
            )));
        };
        tasks.retain(|(_, j, ..)| *j == job);
        let running = tasks
            .iter()
            .filter(|(_, _, s, _)| *s == TaskState::Running)
            .min_by(|a, b| a.0.metadata.name.cmp(&b.0.metadata.name));
        // Rejected tasks never ran.
        let ended = || {
            tasks
                .iter()
                .filter(|(_, _, s, on_node)| {
                    *on_node && s.is_terminal() && *s != TaskState::Rejected
                })
                .max_by_key(|(t, ..)| t.metadata.version)
        };
        let found = running.or_else(|| ended().filter(|_| finished));
        found.map(|(t, ..)| t.clone()).ok_or_else(|| {
            let owner = if job { "job" } else { "service" };
            Status::failed_precondition(format!("{owner} {} has no running task", open.task))
        })
    }
}

/// Refuses a session with `task` if its node never had its pod: not
/// placed yet, stopped before it was, or rejected by the node.
fn been_on_node(spec: &TaskSpec, status: &TaskStatus, task: &str) -> Result<(), Status> {
    if spec.node.is_empty() || status.state == TaskState::Pending {
        return Err(Status::failed_precondition(format!(
            "task {task} is not on a node yet"
        )));
    }
    if !on_node(spec, status) {
        return Err(Status::failed_precondition(format!(
            "task {task} was {}, so it never ran",
            crate::controller::plan::NEVER_PLACED
        )));
    }
    if status.state == TaskState::Rejected {
        return Err(Status::failed_precondition(format!(
            "task {task} was rejected: {}",
            status.message
        )));
    }
    Ok(())
}

/// Whether a task has been on its node, whose agent has its pod or logs:
/// a global one names its node before it is placed there.
fn on_node(spec: &TaskSpec, status: &TaskStatus) -> bool {
    !spec.node.is_empty()
        && !(status.state == TaskState::Shutdown
            && status.message == crate::controller::plan::NEVER_PLACED)
}

/// The container `asked` for, which may be left out when the pod has only
/// one.
fn container(spec: &TaskSpec, asked: &str, task: &str) -> Result<String, Status> {
    let pod = &spec.pod;
    let names = || {
        pod.init_containers
            .iter()
            .chain(&pod.containers)
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if asked.is_empty() {
        return match pod.containers.as_slice() {
            [only] => Ok(only.name.clone()),
            _ => Err(Status::invalid_argument(format!(
                "task {task} has containers {}: name one",
                names()
            ))),
        };
    }
    if pod
        .init_containers
        .iter()
        .chain(&pod.containers)
        .any(|c| c.name == asked)
    {
        Ok(asked.to_owned())
    } else {
        Err(Status::not_found(format!(
            "task {task} has no container {asked}; it has {}",
            names()
        )))
    }
}

/// Carries input from the user to the agent and output back, until either
/// side ends, `revoked` resolves (the user may no longer: it ends with why),
/// or the manager shuts down. Dropping the agent's streams ends the session
/// there.
async fn relay(
    mut from_user: Streaming<SessionFrame>,
    to_user: mpsc::Sender<Result<SessionFrame, Status>>,
    agent: Attachment,
    revoked: impl std::future::Future<Output = Status>,
    mut closing: tokio::sync::watch::Receiver<bool>,
) {
    let Attachment {
        mut from_agent,
        to_agent,
    } = agent;
    // Each way runs on its own, so one side not reading holds up only
    // what goes to it.
    let up = async {
        while let Some(frame) = from_user.next().await {
            match frame {
                Ok(SessionFrame {
                    frame: Some(f @ (Frame::Input(_) | Frame::InputClosed(_) | Frame::Resize(_))),
                }) => {
                    if to_agent
                        .send(Ok(SessionFrame { frame: Some(f) }))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(_) => {
                    let _ = to_user
                        .send(Err(Status::invalid_argument(
                            "after `open`, a client sends only input and resizes",
                        )))
                        .await;
                    return;
                }
                // The user is gone.
                Err(_) => return,
            }
        }
        // The user has no more to send, which closes input; output goes on.
        let closed = SessionFrame {
            frame: Some(Frame::InputClosed(InputClosed {})),
        };
        if to_agent.send(Ok(closed)).await.is_ok() {
            std::future::pending::<()>().await;
        }
    };
    let down = async {
        while let Some(frame) = from_agent.next().await {
            match frame {
                Ok(SessionFrame {
                    frame: Some(Frame::Error(e)),
                }) => {
                    let _ = to_user
                        .send(Err(Status::new(tonic::Code::from_i32(e.code), e.message)))
                        .await;
                    return;
                }
                Ok(
                    f @ SessionFrame {
                        frame: Some(Frame::ExitCode(_)),
                    },
                ) => {
                    let _ = to_user.send(Ok(f)).await;
                    return;
                }
                Ok(
                    f @ SessionFrame {
                        frame: Some(Frame::Stdout(_) | Frame::Stderr(_) | Frame::Line(_)),
                    },
                ) => {
                    if to_user.send(Ok(f)).await.is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(status) => {
                    let _ = to_user
                        .send(Err(Status::unavailable(format!(
                            "lost the agent: {}",
                            status.message()
                        ))))
                        .await;
                    return;
                }
            }
        }
    };
    let shutting_down = tokio::select! {
        () = up => false,
        () = down => false,
        () = to_user.closed() => false,
        // The attach ended on the manager's side: its node was removed.
        () = to_agent.closed() => false,
        e = revoked => {
            let _ = to_user.send(Err(e)).await;
            false
        }
        () = shutdown(&mut closing) => true,
    };
    if shutting_down {
        let _ = to_user
            .send(Err(Status::unavailable("manager shutting down")))
            .await;
    }
}

/// Resolves once the manager starts shutting down. Unlike `wait_for`, its
/// output holds no lock guard, so `select!` loops awaiting in other arms
/// stay `Send`.
pub(crate) async fn shutdown(closing: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = closing.wait_for(|c| *c).await;
}

fn internal(e: impl std::fmt::Display) -> Status {
    Status::internal(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An offer given up on before the agent attaches leaves nothing
    /// behind.
    #[tokio::test]
    async fn an_abandoned_offer_goes() {
        let hub = Arc::new(Hub::default());
        let mut offers = hub.follow("n1");
        let offer = SessionOffer {
            id: "s1".into(),
            ..Default::default()
        };
        let waiting = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.offer("n1", offer).await.map(drop) })
        };
        offers.next().await.expect("offered").unwrap();
        assert!(hub.inner.lock().unwrap().pending.contains_key("s1"));
        waiting.abort();
        let _ = waiting.await;
        assert!(hub.inner.lock().unwrap().pending.is_empty());
    }

    /// An agent that stops taking offers fails them in time, though its
    /// queue is full.
    #[tokio::test]
    async fn a_full_queue_fails_the_offer_in_time() {
        let hub = Arc::new(Hub::default());
        let _offers = hub.follow("n1");
        let mut waiting = Vec::new();
        for i in 0..20 {
            let hub = hub.clone();
            let offer = SessionOffer {
                id: format!("s{i}"),
                ..Default::default()
            };
            waiting.push(tokio::spawn(async move {
                hub.offer_within("n1", offer, Duration::from_millis(200))
                    .await
                    .map(drop)
            }));
        }
        for w in waiting {
            let err = w.await.unwrap().unwrap_err();
            assert_eq!(err.code(), tonic::Code::Unavailable);
        }
        assert!(hub.inner.lock().unwrap().pending.is_empty());
    }

    #[test]
    fn a_global_task_stopped_before_it_was_placed_was_never_on_its_node() {
        let mut spec: TaskSpec = serde_json::from_value(serde_json::json!({
            "service": "web", "serviceUid": "u", "serviceGeneration": 1,
            "node": "n1",
            "pod": { "containers": [{ "name": "app", "image": "i" }] },
        }))
        .unwrap();
        let ended = |state, message: &str| TaskStatus {
            state,
            message: message.into(),
            ..Default::default()
        };
        assert!(on_node(&spec, &ended(TaskState::Shutdown, "")));
        assert!(on_node(&spec, &ended(TaskState::Complete, "")));
        let never = ended(TaskState::Shutdown, crate::controller::plan::NEVER_PLACED);
        assert!(!on_node(&spec, &never));
        // Asked for by its own name, it is refused all the same.
        let err = been_on_node(&spec, &never, "web-n1-1").unwrap_err();
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        assert!(err.message().contains("never ran"), "{err}");
        been_on_node(&spec, &ended(TaskState::Shutdown, ""), "web-n1-1").unwrap();
        spec.node.clear();
        assert!(!on_node(&spec, &ended(TaskState::Shutdown, "")));
    }

    #[test]
    fn container_names() {
        let spec: TaskSpec = serde_json::from_value(serde_json::json!({
            "service": "web", "serviceUid": "u", "serviceGeneration": 1,
            "pod": {
                "initContainers": [{ "name": "setup", "image": "i" }],
                "containers": [{ "name": "app", "image": "i" }],
            },
        }))
        .unwrap();
        assert_eq!(container(&spec, "", "t").unwrap(), "app");
        assert_eq!(container(&spec, "setup", "t").unwrap(), "setup");
        let err = container(&spec, "db", "t").unwrap_err();
        assert_eq!(
            err.message(),
            "task t has no container db; it has setup, app"
        );

        let mut two = spec.clone();
        two.pod.containers.push(two.pod.containers[0].clone());
        two.pod.containers[1].name = "sidecar".into();
        let err = container(&two, "", "t").unwrap_err();
        assert_eq!(
            err.message(),
            "task t has containers setup, app, sidecar: name one"
        );
    }
}
