//! Renaming a node in place: `legion node rename OLD NEW`.
//!
//! The leader records the requested rename in `Config/legion-system/node-renames`
//! (`old -> new`). A manager watches its store (`follow`), hands leadership over
//! first if it leads and another full manager can take over, stops its local
//! agent so running jails are never disturbed while `Task.spec.node` moves, and
//! asks the leader to complete the rename (`Cluster.CompleteRename`, or runs it
//! directly when it is the sole full manager). A worker learns the new name from
//! `HeartbeatResponse.rename_to`, stops its agent, and calls
//! `Dispatcher.RenameWorker`.
//!
//! Completing a rename certifies the node under its new name, rewrites the
//! cluster store (Node, Tasks, Volumes, Services, Jobs, CronJobs, Builds,
//! LogSinks, and system configs), revokes certificates issued to the old name,
//! and hands back the new credentials so the daemon relabels its on-disk jail
//! records, saves its new credentials and persisted node name, and re-execs to
//! adopt its running pods with zero downtime.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use legion_api::data::DataSpec;
use legion_api::node::{NodeSpec, NodeState, NodeStatus};
use legion_api::service::{Constraint, NodeAttribute};
use legion_api::volume::VolumeStatus;
use legion_api::{Kind, Object, ObjectKey};
use legion_pki::{CERT_LIFETIME, Identity, Role};
use legion_proto::v1 as pb;
use legion_store::{Command, Outcome, Precondition, Store};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;
use tonic::Status;

use crate::api::ApiService;
use crate::join::SYSTEM_NAMESPACE;

const NAME: &str = "node-renames";
const NODE_SUBNETS: &str = "node-subnets";
const EXCLUSIVE_STORAGE: &str = "exclusive-storage";
/// Minimum protocol version a node must speak to perform an in-place rename.
const MIN_RENAME_PROTOCOL: u32 = 11;
const CAS_ATTEMPTS: usize = 5;

fn key() -> ObjectKey {
    ObjectKey::new(Kind::Config, SYSTEM_NAMESPACE, NAME)
}

fn internal(e: impl std::fmt::Display) -> Status {
    Status::internal(e.to_string())
}

/// Pending renames (`old_name -> new_name`) and the record's version.
fn read(store: &Store) -> Result<(BTreeMap<String, String>, Option<u64>), Status> {
    let Some(o) = store.get(&key()).map_err(internal)? else {
        return Ok((BTreeMap::new(), None));
    };
    let spec: DataSpec = serde_json::from_value(o.spec).map_err(internal)?;
    let renames = serde_json::from_str(spec.text.as_deref().unwrap_or("{}"))
        .map_err(|e| Status::internal(format!("{NAME}: {e}")))?;
    Ok((renames, Some(o.metadata.version)))
}

/// The new name `node` has been asked to take, if any.
pub fn wanted(store: &Store, node: &str) -> Result<Option<String>, Status> {
    Ok(read(store)?.0.get(node).cloned())
}

/// Mutates the `node-renames` record with optimistic concurrency retries.
async fn change(api: &ApiService, f: impl Fn(&mut BTreeMap<String, String>)) -> Result<(), Status> {
    for _ in 0..CAS_ATTEMPTS {
        let (mut map, version) = read(&api.store)?;
        let before = map.clone();
        f(&mut map);
        if map == before {
            return Ok(());
        }
        let spec = DataSpec {
            text: Some(serde_json::to_string(&map).expect("serializes")),
            ..Default::default()
        };
        let object = Object::new(
            Kind::Config,
            SYSTEM_NAMESPACE,
            NAME,
            serde_json::to_value(spec).expect("serializes"),
        );
        let precondition = version.map_or(Precondition::MustNotExist, Precondition::Version);
        match api
            .write(Command::Put {
                object,
                precondition,
            })
            .await?
        {
            Outcome::Written(_) => return Ok(()),
            Outcome::Conflict { .. } => continue,
            other => return Err(Status::internal(format!("unexpected {other:?}"))),
        }
    }
    Err(Status::aborted("node renames keep changing; retry"))
}

/// The leader's address, or `None` if this manager leads.
fn leader(api: &ApiService) -> Result<Option<String>, Status> {
    let m = api.store.raft.metrics().borrow().clone();
    match m.current_leader {
        Some(id) if id == api.id => Ok(None),
        Some(id) => m
            .membership_config
            .membership()
            .get_node(&id)
            .map(|n| Some(n.addr.clone()))
            .ok_or_else(|| Status::unavailable("the leader is not known yet; retry")),
        None => Err(Status::unavailable("no leader; retry")),
    }
}

/// Records, on the leader, that `old` should be renamed to `new`.
pub(crate) async fn request(api: &ApiService, old: &str, new: &str) -> Result<(), Status> {
    legion_api::validate_name(new)
        .map_err(|e| Status::invalid_argument(format!("new node name {new:?}: {e}")))?;
    if old == new {
        return Err(Status::invalid_argument(format!(
            "node is already named {old}"
        )));
    }
    let old_node = api
        .store
        .get(&ObjectKey::new(Kind::Node, "", old))
        .map_err(internal)?;
    let is_manager = crate::managers::id_of(&api.store, old)?.is_some();
    if old_node.is_none() && !is_manager {
        return Err(Status::not_found(format!(
            "node {old} is not in the cluster"
        )));
    }
    if let Some(ref o) = old_node {
        let status: NodeStatus = serde_json::from_value(o.status.clone()).unwrap_or_default();
        if status.state != NodeState::Ready {
            return Err(Status::failed_precondition(format!(
                "node {old} is not ready: it must be online to take up a rename"
            )));
        }
        if status.protocol.speaks > 0 && status.protocol.speaks < MIN_RENAME_PROTOCOL {
            return Err(Status::failed_precondition(format!(
                "node {old} speaks protocol {}, older than {MIN_RENAME_PROTOCOL}: upgrade its daemon first",
                status.protocol.speaks
            )));
        }
    }
    if api
        .store
        .get(&ObjectKey::new(Kind::Node, "", new))
        .map_err(internal)?
        .is_some()
        || crate::managers::id_of(&api.store, new)?.is_some()
    {
        return Err(Status::already_exists(format!(
            "node {new} already exists in the cluster"
        )));
    }
    let (pending, _) = read(&api.store)?;
    if let Some(existing_target) = pending.get(old) {
        if existing_target == new {
            return Ok(());
        }
        return Err(Status::failed_precondition(format!(
            "node {old} already has a rename to {existing_target} in progress"
        )));
    }
    if pending.contains_key(new) || pending.values().any(|v| v == new) {
        return Err(Status::already_exists(format!(
            "name {new} is already reserved by a rename in progress"
        )));
    }
    if crate::roles::wanted(&api.store, old)?.is_some() {
        return Err(Status::failed_precondition(format!(
            "node {old} has a role change in progress; wait for it to finish"
        )));
    }
    // Refuse while a volume migration is actively streaming to or from `old`.
    let volumes = api
        .store
        .list(Kind::Volume, None)
        .map_err(internal)?
        .objects;
    for v in &volumes {
        if let Ok(st) = serde_json::from_value::<VolumeStatus>(v.status.clone())
            && let Some(ref mig) = st.migration
            && (st.node == old || mig.to == old)
        {
            return Err(Status::failed_precondition(format!(
                "volume {}/{} is migrating on/to {old}; wait for it to finish before renaming",
                v.metadata.namespace, v.metadata.name
            )));
        }
    }
    change(api, |m| {
        m.insert(old.to_owned(), new.to_owned());
    })
    .await?;
    tracing::info!(from = old, to = new, "node rename asked");
    Ok(())
}

/// Credentials returned to the renamed node once the store rewrite commits.
#[derive(Debug, Clone)]
pub(crate) struct Completed {
    pub new_name: String,
    pub cert_pem: String,
    pub ca_pem: String,
}

/// Executes a requested rename on the leader: signs a new certificate for `new`,
/// rewrites every cluster object referencing `old`, clears `node-renames[old]`,
/// and revokes certificates issued to `old`.
pub(crate) async fn complete(
    api: &ApiService,
    old: &str,
    role: Role,
    csr_pem: String,
) -> Result<Completed, Status> {
    let Some(new) = wanted(&api.store, old)? else {
        return Err(Status::failed_precondition(format!(
            "node {old} is not asked to rename"
        )));
    };
    if api
        .store
        .get(&ObjectKey::new(Kind::Node, "", &new))
        .map_err(internal)?
        .is_some()
        || crate::managers::id_of(&api.store, &new)?.is_some()
    {
        return Err(Status::already_exists(format!(
            "node {new} already exists in the cluster"
        )));
    }
    let issuer = api
        .issuer
        .as_ref()
        .ok_or_else(|| Status::failed_precondition("this manager cannot issue certificates"))?;
    let ca = issuer.current()?;
    let id = Identity::new(&new, role);
    // Validate the CSR before mutating cluster state.
    ca.sign(&csr_pem, &id, CERT_LIFETIME)
        .map_err(|e| Status::invalid_argument(format!("certificate request: {e}")))?;
    // Ensure the new certificate postdates any historical revocation of `new`.
    crate::removed::issue_after(&api.store, &new).await?;
    let cert_pem = ca
        .sign(&csr_pem, &id, CERT_LIFETIME)
        .map_err(|e| Status::invalid_argument(format!("certificate request: {e}")))?;

    rewrite_store(api, old, &new).await?;

    change(api, |m| {
        m.remove(old);
    })
    .await?;

    // Revoke certificates issued to `old` LAST, after every Raft write has
    // replicated cleanly (including when the sole leader renames itself).
    crate::removed::supersede(api, old).await?;

    tracing::info!(from = old, to = %new, role = role.as_str(), "node renamed");
    Ok(Completed {
        new_name: new,
        cert_pem,
        ca_pem: issuer.credentials.ca_pem(),
    })
}

/// Rewrites every object and system record referencing `old` to `new` in an
/// order that never leaves tasks or volumes pointing at a missing node and
/// never invites the scheduler to double-place tasks while both Node objects
/// briefly coexist.
async fn rewrite_store(api: &ApiService, old: &str, new: &str) -> Result<(), Status> {
    // 1. Create Node/<new> paused so the scheduler never places duplicate tasks
    //    on it while Node/<old> still exists, preserving labels and status.
    let old_node = api
        .store
        .get(&ObjectKey::new(Kind::Node, "", old))
        .map_err(internal)?;
    let original_availability = if let Some(ref src) = old_node {
        let orig_spec: NodeSpec = serde_json::from_value(src.spec.clone()).unwrap_or_default();
        let orig_avail = orig_spec.availability;
        let mut new_spec = src.spec.clone();
        if let Some(map) = new_spec.as_object_mut() {
            map.insert("availability".into(), json!("pause"));
        } else {
            new_spec = json!({ "availability": "pause" });
        }
        let mut new_obj = Object::new(Kind::Node, "", new, new_spec);
        new_obj.metadata.labels = src.metadata.labels.clone();
        new_obj.status = src.status.clone();
        match api
            .write(Command::Put {
                object: new_obj,
                precondition: Precondition::MustNotExist,
            })
            .await?
        {
            Outcome::Written(_) => Some(orig_avail),
            Outcome::Conflict { .. } => {
                return Err(Status::already_exists(format!("node {new} already exists")));
            }
            other => return Err(Status::internal(format!("creating node {new}: {other:?}"))),
        }
    } else {
        None
    };

    // 2. Migrate leader in-memory state so `<new>` is immediately live.
    migrate_memory(api, old, new);

    // 3. System configs: node-subnets, exclusive-storage, registry-endpoints, role-changes.
    rewrite_direct_map_config(api, NODE_SUBNETS, |map| {
        if let Some(v) = map.remove(old) {
            map.insert(new.to_owned(), v);
            true
        } else {
            false
        }
    })
    .await?;

    rewrite_direct_map_config(api, EXCLUSIVE_STORAGE, |map| {
        let mut changed = false;
        for holder in map.values_mut() {
            if replace_string_field(holder, "node", old, new) {
                changed = true;
            }
        }
        changed
    })
    .await?;

    crate::registry::rename_endpoint(api, old, new).await?;
    crate::roles::rename(api, old, new).await?;

    // 4. Volumes, Services, Jobs, CronJobs, Builds, LogSinks, and Tasks.
    rewrite_kind(api, Kind::Volume, |o| rewrite_volume_object(o, old, new)).await?;
    rewrite_kind(api, Kind::Service, |o| rewrite_service_object(o, old, new)).await?;
    rewrite_kind(api, Kind::Job, |o| rewrite_job_object(o, old, new)).await?;
    rewrite_kind(api, Kind::CronJob, |o| rewrite_cronjob_object(o, old, new)).await?;
    rewrite_kind(api, Kind::Build, |o| rewrite_build_object(o, old, new)).await?;
    rewrite_kind(api, Kind::LogSink, |o| rewrite_logsink_object(o, old, new)).await?;
    rewrite_kind(api, Kind::Task, |o| rewrite_task_object(o, old, new)).await?;

    // 5. Manager name table (for Raft members & witnesses).
    crate::managers::rename(api, old, new).await?;

    // 6. Remove Node/<old>.
    if old_node.is_some() {
        let _ = api
            .write(Command::Delete {
                key: ObjectKey::new(Kind::Node, "", old),
                precondition: Precondition::None,
            })
            .await?;
    }

    // 7. Restore Node/<new>'s original availability if it was not Pause.
    if let Some(orig) = original_availability
        && orig != legion_api::node::Availability::Pause
    {
        let avail_str = serde_json::to_value(orig).unwrap_or_else(|_| json!("active"));
        update_object(api, &ObjectKey::new(Kind::Node, "", new), |o| {
            if let Some(map) = o.spec.as_object_mut() {
                map.insert("availability".into(), avail_str.clone());
                true
            } else {
                false
            }
        })
        .await?;
    }

    Ok(())
}

/// Transfers leader in-memory heartbeat and CA tracking from `old` to `new`.
fn migrate_memory(api: &ApiService, old: &str, new: &str) {
    {
        let mut seen = api.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.remove(old);
        seen.insert(new.to_owned(), Instant::now());
    }
    {
        let mut ca = api.ca_seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(digest) = ca.remove(old) {
            ca.insert(new.to_owned(), digest);
        }
    }
}

/// Rewrites a `Config/legion-system/<name>` whose `spec` is directly a JSON
/// object map (`node-subnets`, `exclusive-storage`).
async fn rewrite_direct_map_config(
    api: &ApiService,
    name: &str,
    mut f: impl FnMut(&mut serde_json::Map<String, Value>) -> bool,
) -> Result<(), Status> {
    let key = ObjectKey::new(Kind::Config, SYSTEM_NAMESPACE, name);
    for _ in 0..CAS_ATTEMPTS {
        let Some(mut obj) = api.store.get(&key).map_err(internal)? else {
            return Ok(());
        };
        let version = obj.metadata.version;
        let Some(map) = obj.spec.as_object_mut() else {
            return Ok(());
        };
        if !f(map) {
            return Ok(());
        }
        match api
            .write(Command::Put {
                object: obj,
                precondition: Precondition::Version(version),
            })
            .await?
        {
            Outcome::Written(_) => return Ok(()),
            Outcome::Conflict { .. } => continue,
            other => return Err(Status::internal(format!("rewriting {key}: {other:?}"))),
        }
    }
    Err(Status::aborted(format!("{key} keeps changing; retry")))
}

async fn rewrite_kind(
    api: &ApiService,
    kind: Kind,
    mut f: impl FnMut(&mut Object) -> bool,
) -> Result<(), Status> {
    let keys: Vec<ObjectKey> = api
        .store
        .list(kind, None)
        .map_err(internal)?
        .objects
        .into_iter()
        .map(|o| o.key())
        .collect();
    for key in keys {
        update_object(api, &key, &mut f).await?;
    }
    Ok(())
}

async fn update_object(
    api: &ApiService,
    key: &ObjectKey,
    mut f: impl FnMut(&mut Object) -> bool,
) -> Result<(), Status> {
    for _ in 0..CAS_ATTEMPTS {
        let Some(mut obj) = api.store.get(key).map_err(internal)? else {
            return Ok(());
        };
        let version = obj.metadata.version;
        if !f(&mut obj) {
            return Ok(());
        }
        match api
            .write(Command::Put {
                object: obj,
                precondition: Precondition::Version(version),
            })
            .await?
        {
            Outcome::Written(_) => return Ok(()),
            Outcome::Conflict { .. } => continue,
            other => return Err(Status::internal(format!("rewriting {key}: {other:?}"))),
        }
    }
    Err(Status::aborted(format!("{key} keeps changing; retry")))
}

fn replace_string_field(val: &mut Value, field: &str, old: &str, new: &str) -> bool {
    let Some(map) = val.as_object_mut() else {
        return false;
    };
    let Some(s) = map.get_mut(field) else {
        return false;
    };
    if s.as_str() == Some(old) {
        *s = Value::String(new.to_owned());
        true
    } else {
        false
    }
}

fn rename_map_key(val: &mut Value, field: &str, old: &str, new: &str) -> bool {
    let Some(parent) = val.as_object_mut() else {
        return false;
    };
    let Some(inner) = parent.get_mut(field).and_then(Value::as_object_mut) else {
        return false;
    };
    if let Some(entry) = inner.remove(old) {
        inner.insert(new.to_owned(), entry);
        true
    } else {
        false
    }
}

fn rewrite_constraint(c: &str, old: &str, new: &str) -> Option<String> {
    let parsed = c.parse::<Constraint>().ok()?;
    if parsed.attribute == NodeAttribute::Name && parsed.value == old {
        let op = if parsed.equal { "==" } else { "!=" };
        Some(format!("node.name {op} {new}"))
    } else {
        None
    }
}

fn rewrite_placement_json(parent: &mut Value, old: &str, new: &str) -> bool {
    let Some(constraints) = parent
        .get_mut("placement")
        .and_then(|p| p.get_mut("constraints"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut changed = false;
    for item in constraints.iter_mut() {
        if let Some(s) = item.as_str()
            && let Some(next) = rewrite_constraint(s, old, new)
        {
            *item = Value::String(next);
            changed = true;
        }
    }
    changed
}

fn rewrite_pod_claims_json(pod: &mut Value, old: &str, new: &str) -> bool {
    let Some(volumes) = pod.get_mut("volumes").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for vol in volumes {
        if let Some(replica) = vol.get_mut("claim").and_then(|c| c.get_mut("replica"))
            && replace_string_field(replica, "node", old, new)
        {
            changed = true;
        }
    }
    changed
}

fn rewrite_service_spec_json(spec: &mut Value, old: &str, new: &str) -> bool {
    let mut changed = rewrite_placement_json(spec, old, new);
    if let Some(pod) = spec.get_mut("pod")
        && rewrite_pod_claims_json(pod, old, new)
    {
        changed = true;
    }
    if let Some(restore) = spec
        .get_mut("replication")
        .and_then(|r| r.get_mut("restore"))
        && replace_string_field(restore, "node", old, new)
    {
        changed = true;
    }
    changed
}

pub(crate) fn rewrite_service_object(obj: &mut Object, old: &str, new: &str) -> bool {
    let mut changed = rewrite_service_spec_json(&mut obj.spec, old, new);
    if let Some(spec) = obj.status.get_mut("spec")
        && rewrite_service_spec_json(spec, old, new)
    {
        changed = true;
    }
    if let Some(prev) = obj
        .status
        .get_mut("update")
        .and_then(|u| u.get_mut("previous"))
        && rewrite_service_spec_json(prev, old, new)
    {
        changed = true;
    }
    if rename_map_key(&mut obj.status, "lastTasks", old, new) {
        changed = true;
    }
    if let Some(restore) = obj.status.get_mut("restore")
        && replace_string_field(restore, "node", old, new)
    {
        changed = true;
    }
    if let Some(seeding) = obj.status.get_mut("seeding").and_then(Value::as_object_mut) {
        for seed in seeding.values_mut() {
            if replace_string_field(seed, "fromNode", old, new) {
                changed = true;
            }
            if replace_string_field(seed, "node", old, new) {
                changed = true;
            }
        }
    }
    changed
}

pub(crate) fn rewrite_job_object(obj: &mut Object, old: &str, new: &str) -> bool {
    let mut changed = rewrite_placement_json(&mut obj.spec, old, new);
    if let Some(pod) = obj.spec.get_mut("pod")
        && rewrite_pod_claims_json(pod, old, new)
    {
        changed = true;
    }
    changed
}

pub(crate) fn rewrite_cronjob_object(obj: &mut Object, old: &str, new: &str) -> bool {
    let Some(job) = obj.spec.get_mut("job") else {
        return false;
    };
    let mut changed = rewrite_placement_json(job, old, new);
    if let Some(pod) = job.get_mut("pod")
        && rewrite_pod_claims_json(pod, old, new)
    {
        changed = true;
    }
    changed
}

pub(crate) fn rewrite_volume_object(obj: &mut Object, old: &str, new: &str) -> bool {
    let mut changed = false;
    // spec
    if replace_string_field(&mut obj.spec, "node", old, new) {
        changed = true;
    }
    for sub in ["replica", "nfs", "iscsi"] {
        if let Some(section) = obj.spec.get_mut(sub)
            && replace_string_field(section, "node", old, new)
        {
            changed = true;
        }
    }
    // status
    if replace_string_field(&mut obj.status, "node", old, new) {
        changed = true;
    }
    if let Some(mig) = obj.status.get_mut("migration")
        && replace_string_field(mig, "to", old, new)
    {
        changed = true;
    }
    if let Some(leftovers) = obj
        .status
        .get_mut("leftovers")
        .and_then(Value::as_array_mut)
    {
        for item in leftovers.iter_mut() {
            if item.as_str() == Some(old) {
                *item = Value::String(new.to_owned());
                changed = true;
            }
        }
    }
    if let Some(rep) = obj.status.get_mut("replica") {
        if replace_string_field(rep, "node", old, new) {
            changed = true;
        }
        if replace_string_field(rep, "from", old, new) {
            changed = true;
        }
        if let Some(partial) = rep.get_mut("partial")
            && replace_string_field(partial, "from", old, new)
        {
            changed = true;
        }
    }
    if let Some(exp) = obj.status.get_mut("export")
        && replace_string_field(exp, "node", old, new)
    {
        changed = true;
    }
    changed
}

pub(crate) fn rewrite_task_object(obj: &mut Object, old: &str, new: &str) -> bool {
    let mut changed = replace_string_field(&mut obj.spec, "node", old, new);
    if let Some(pod) = obj.spec.get_mut("pod")
        && rewrite_pod_claims_json(pod, old, new)
    {
        changed = true;
    }
    changed
}

pub(crate) fn rewrite_build_object(obj: &mut Object, old: &str, new: &str) -> bool {
    replace_string_field(&mut obj.status, "node", old, new)
}

pub(crate) fn rewrite_logsink_object(obj: &mut Object, old: &str, new: &str) -> bool {
    rename_map_key(&mut obj.status, "nodes", old, new)
}

/// Handle the daemon uses to signal that its local agent has stopped and the
/// rename follower may safely rewrite `Task.spec.node`.
#[derive(Clone)]
pub struct RenameAck(pub(crate) Arc<watch::Sender<bool>>);

impl RenameAck {
    pub fn agent_stopped(&self) {
        let _ = self.0.send(true);
    }
}

/// What a renamed manager's daemon writes before re-execing under its new name.
#[derive(Debug, Clone)]
pub struct Renamed {
    pub old_name: String,
    pub new_name: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub ca_pem: String,
}

/// While this manager runs, watches `Config/legion-system/node-renames` for
/// its own name. When asked to rename:
/// 1. If leading and another full manager can lead, hands leadership over first.
/// 2. Signals `ready_tx` so the daemon stops its local agent first (preventing
///    the agent from stopping jails while `Task.spec.node` is rewritten), and
///    waits for `agent_stopped` (when a daemon is listening).
/// 3. Completes the rename with the leader (or locally when sole full leader,
///    marking `restarting` so shutdown skips handover) and sends `Renamed` on
///    `renamed_tx`.
pub(crate) async fn follow(
    api: ApiService,
    data_dir: PathBuf,
    ready_tx: Arc<watch::Sender<Option<String>>>,
    mut agent_stopped: watch::Receiver<bool>,
    renamed_tx: Arc<watch::Sender<Option<Renamed>>>,
    mut closing: watch::Receiver<bool>,
) {
    loop {
        if renamed_tx.borrow().is_none()
            && let Ok(Some(new_name)) = wanted(&api.store, &api.name)
        {
            tracing::info!(from = %api.name, to = %new_name, "rename requested for this manager");
            // Step 1: hand leadership over if we lead and another full manager can lead.
            if let Some((to, addr)) = crate::roles::successor(&api) {
                match crate::lead::hand_over(&api, to, &addr).await {
                    Ok(took) => tracing::info!(to, ?took, "leadership handed over, to rename"),
                    Err(e) => tracing::warn!("handing leadership over, to rename: {e}"),
                }
            }
            // Step 2: tell daemon to stop the local agent before mutating Task.spec.node.
            let _ = ready_tx.send(Some(new_name.clone()));
            if ready_tx.receiver_count() > 0 && !*agent_stopped.borrow() {
                let stopped = tokio::select! {
                    r = agent_stopped.wait_for(|v| *v) => r.is_ok(),
                    _ = closing.changed() => return,
                };
                if !stopped {
                    return;
                }
            }
            // Step 3: complete the rename (with retries for transient election races).
            for attempt in 1..=5 {
                match ask_complete(&api, &data_dir).await {
                    Ok(r) => {
                        tracing::info!(
                            from = %r.old_name,
                            to = %r.new_name,
                            "renamed: this manager starts again under its new name"
                        );
                        let _ = renamed_tx.send(Some(r));
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(attempt, "completing rename: {e}");
                        if attempt < 5 {
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                                _ = closing.changed() => return,
                            }
                        }
                    }
                }
            }
            // Could not complete right now; if the daemon already stopped its agent
            // waiting for us, let it restart cleanly as the old name so it retries.
            if *agent_stopped.borrow() {
                tracing::error!("rename failed after retries; restarting daemon under old name");
                let _ = ready_tx.send(None);
                return;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            _ = closing.changed() => return,
        }
    }
}

async fn ask_complete(api: &ApiService, data_dir: &Path) -> Result<Renamed, Status> {
    let (key_pem, csr_pem) = legion_pki::request().map_err(internal)?;
    match leader(api)? {
        Some(addr) => {
            let mut c = pb::cluster_client::ClusterClient::new(crate::raft_net::connect_lazy(
                &addr,
                api.peer_tls.as_ref(),
            ));
            let r = c
                .complete_rename(pb::CompleteRenameRequest { csr_pem })
                .await?
                .into_inner();
            Ok(Renamed {
                old_name: api.name.clone(),
                new_name: r.new_name,
                cert_pem: r.cert_pem,
                key_pem,
                ca_pem: r.ca_pem,
            })
        }
        None => {
            // Sole full leader: complete locally and mark `restarting` so
            // `lead::on_stop` does not stall trying to hand over.
            api.consistent().await?;
            let r = complete(api, &api.name, Role::Manager, csr_pem).await?;
            let _ = std::fs::write(data_dir.join(crate::lead::RESTARTING), "");
            Ok(Renamed {
                old_name: api.name.clone(),
                new_name: r.new_name,
                cert_pem: r.cert_pem,
                key_pem,
                ca_pem: r.ca_pem,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_node_name_constraints_only() {
        assert_eq!(
            rewrite_constraint("node.name == freebsd", "freebsd", "ryzenbsd"),
            Some("node.name == ryzenbsd".into())
        );
        assert_eq!(
            rewrite_constraint("node.name != freebsd", "freebsd", "ryzenbsd"),
            Some("node.name != ryzenbsd".into())
        );
        assert_eq!(
            rewrite_constraint("node.name == intelbsd", "freebsd", "ryzenbsd"),
            None
        );
        assert_eq!(
            rewrite_constraint("node.hostname == freebsd", "freebsd", "ryzenbsd"),
            None
        );
        assert_eq!(
            rewrite_constraint("node.labels.zone == freebsd", "freebsd", "ryzenbsd"),
            None
        );
    }

    #[test]
    fn rewrites_volume_spec_and_status() {
        let mut obj = Object::new(
            Kind::Volume,
            "jax",
            "jax-data",
            json!({
                "node": "freebsd",
                "replica": { "node": "intelbsd", "everySeconds": 60 },
                "nfs": { "node": "freebsd", "path": "/data" },
                "iscsi": { "node": "freebsd" }
            }),
        );
        obj.status = json!({
            "node": "freebsd",
            "leftovers": ["freebsd", "other"],
            "migration": { "to": "freebsd", "phase": "copying" },
            "replica": {
                "node": "intelbsd",
                "from": "freebsd",
                "partial": { "from": "freebsd" }
            },
            "export": { "node": "freebsd" }
        });
        assert!(rewrite_volume_object(&mut obj, "freebsd", "ryzenbsd"));
        assert_eq!(obj.spec["node"], "ryzenbsd");
        assert_eq!(obj.spec["replica"]["node"], "intelbsd");
        assert_eq!(obj.spec["nfs"]["node"], "ryzenbsd");
        assert_eq!(obj.spec["iscsi"]["node"], "ryzenbsd");
        assert_eq!(obj.status["node"], "ryzenbsd");
        assert_eq!(obj.status["leftovers"], json!(["ryzenbsd", "other"]));
        assert_eq!(obj.status["migration"]["to"], "ryzenbsd");
        assert_eq!(obj.status["replica"]["node"], "intelbsd");
        assert_eq!(obj.status["replica"]["from"], "ryzenbsd");
        assert_eq!(obj.status["replica"]["partial"]["from"], "ryzenbsd");
        assert_eq!(obj.status["export"]["node"], "ryzenbsd");

        // Now rename replica target too.
        assert!(rewrite_volume_object(&mut obj, "intelbsd", "i7bsd"));
        assert_eq!(obj.spec["replica"]["node"], "i7bsd");
        assert_eq!(obj.status["replica"]["node"], "i7bsd");
        // Idempotent second call.
        assert!(!rewrite_volume_object(&mut obj, "intelbsd", "i7bsd"));
    }

    #[test]
    fn rewrites_service_constraints_claims_last_tasks_and_replication() {
        let mut obj = Object::new(
            Kind::Service,
            "jax",
            "jax-postgres",
            json!({
                "placement": { "constraints": ["node.name == freebsd", "node.role == manager"] },
                "pod": {
                    "volumes": [
                        { "name": "pg", "claim": { "replica": { "node": "freebsd" } } }
                    ]
                },
                "replication": { "restore": { "node": "freebsd" } }
            }),
        );
        obj.status = json!({
            "lastTasks": { "freebsd": 4, "intelbsd": 2 },
            "spec": {
                "placement": { "constraints": ["node.name != freebsd"] }
            },
            "update": {
                "previous": {
                    "placement": { "constraints": ["node.name == freebsd"] }
                }
            },
            "restore": { "node": "freebsd" },
            "seeding": {
                "1": { "fromNode": "freebsd", "node": "intelbsd" }
            }
        });
        assert!(rewrite_service_object(&mut obj, "freebsd", "ryzenbsd"));
        assert_eq!(
            obj.spec["placement"]["constraints"],
            json!(["node.name == ryzenbsd", "node.role == manager"])
        );
        assert_eq!(
            obj.spec["pod"]["volumes"][0]["claim"]["replica"]["node"],
            "ryzenbsd"
        );
        assert_eq!(obj.spec["replication"]["restore"]["node"], "ryzenbsd");
        assert_eq!(
            obj.status["lastTasks"],
            json!({ "ryzenbsd": 4, "intelbsd": 2 })
        );
        assert_eq!(
            obj.status["spec"]["placement"]["constraints"],
            json!(["node.name != ryzenbsd"])
        );
        assert_eq!(
            obj.status["update"]["previous"]["placement"]["constraints"],
            json!(["node.name == ryzenbsd"])
        );
        assert_eq!(obj.status["restore"]["node"], "ryzenbsd");
        assert_eq!(obj.status["seeding"]["1"]["fromNode"], "ryzenbsd");
        assert_eq!(obj.status["seeding"]["1"]["node"], "intelbsd");
    }

    #[test]
    fn rewrites_task_job_cronjob_build_and_logsink() {
        let mut task = Object::new(
            Kind::Task,
            "jax",
            "jax-api-1-1",
            json!({
                "node": "freebsd",
                "pod": { "volumes": [{ "name": "d", "claim": { "replica": { "node": "freebsd" } } }] }
            }),
        );
        assert!(rewrite_task_object(&mut task, "freebsd", "ryzenbsd"));
        assert_eq!(task.spec["node"], "ryzenbsd");
        assert_eq!(
            task.spec["pod"]["volumes"][0]["claim"]["replica"]["node"],
            "ryzenbsd"
        );

        let mut job = Object::new(
            Kind::Job,
            "jax",
            "migrate",
            json!({ "placement": { "constraints": ["node.name == freebsd"] } }),
        );
        assert!(rewrite_job_object(&mut job, "freebsd", "ryzenbsd"));
        assert_eq!(
            job.spec["placement"]["constraints"],
            json!(["node.name == ryzenbsd"])
        );

        let mut cron = Object::new(
            Kind::CronJob,
            "jax",
            "nightly",
            json!({ "job": { "placement": { "constraints": ["node.name == freebsd"] } } }),
        );
        assert!(rewrite_cronjob_object(&mut cron, "freebsd", "ryzenbsd"));
        assert_eq!(
            cron.spec["job"]["placement"]["constraints"],
            json!(["node.name == ryzenbsd"])
        );

        let mut build = Object::new(Kind::Build, "jax", "b1", json!({}));
        build.status = json!({ "node": "freebsd" });
        assert!(rewrite_build_object(&mut build, "freebsd", "ryzenbsd"));
        assert_eq!(build.status["node"], "ryzenbsd");

        let mut sink = Object::new(Kind::LogSink, "jax", "s1", json!({}));
        sink.status = json!({ "nodes": { "freebsd": { "sent": 10 } } });
        assert!(rewrite_logsink_object(&mut sink, "freebsd", "ryzenbsd"));
        assert!(sink.status["nodes"].get("freebsd").is_none());
        assert_eq!(sink.status["nodes"]["ryzenbsd"]["sent"], 10);
    }
}
