//! Legion's replicated object store (DESIGN.md §3.2).
//!
//! An `openraft` state machine whose log, vote and objects all live in one
//! `redb` file per manager. Every write gets a Raft index, which becomes the
//! object's `metadata.version`. Applied changes feed watch streams that
//! controllers and the API server consume.
//!
//! The Raft transport is left to the caller ([`openraft::RaftNetworkFactory`]):
//! the manager plugs in gRPC, tests plug in an in-process router.

mod backup;
mod cipher;
mod log_store;
mod state_machine;
mod watch;

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use legion_api::{Kind, Object, ObjectKey};
use openraft::{BasicNode, RaftNetworkFactory};
use serde::{Deserialize, Serialize};

pub use backup::{Backup, restore, set_aside};
pub use cipher::{StoreKey, open as open_sealed, seal};
pub use log_store::LogStore;
pub use state_machine::{Listing, StateMachine};
pub use watch::{Event, WatchError, Watcher};

pub type NodeId = u64;

openraft::declare_raft_types!(
    pub TypeConfig:
        D = Command,
        R = Outcome,
        NodeId = NodeId,
        Node = BasicNode,
        SnapshotData = Cursor<Vec<u8>>,
);

pub type Raft = openraft::Raft<TypeConfig>;

/// A change proposed to the store. Everything that varies between replicas
/// (versions, uids) is derived from the log index while applying, so every
/// replica computes the same result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Put {
        object: Object,
        precondition: Precondition,
    },
    Delete {
        key: ObjectKey,
        precondition: Precondition,
    },
    /// A put that holds only while each of `unchanged` is at the version
    /// given (`None`: absent), else a conflict on the first that moved.
    /// Protocol 2 (`legion_api::protocol`): managers propose it only once
    /// every manager applies it.
    Guarded {
        object: Object,
        precondition: Precondition,
        unchanged: Vec<(ObjectKey, Option<u64>)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Precondition {
    #[default]
    None,
    MustNotExist,
    /// The object must exist at exactly this version (optimistic concurrency).
    Version(u64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    /// Membership and blank entries.
    Nothing,
    Written(Object),
    Deleted {
        version: u64,
    },
    /// The precondition failed; `current` is the version found, if any.
    Conflict {
        current: Option<u64>,
    },
    NotFound,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(String),
    #[error("corrupt record: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("store still open after shutdown: another Store clone is alive")]
    StillOpen,
    #[error("encryption: {0}")]
    Sealed(String),
}

impl Error {
    pub(crate) fn db(e: impl Into<redb::Error>) -> Self {
        Error::Db(e.into().to_string())
    }
}

/// One manager's store: the Raft handle plus local reads and watches.
///
/// Reads come from the local state machine. A caller that needs a
/// linearizable read calls `raft.ensure_linearizable()` first.
#[derive(Clone)]
pub struct Store {
    pub raft: Raft,
    state: StateMachine,
    /// The database file, to know when [`Store::shutdown`] has closed it.
    path: std::path::PathBuf,
    /// Set while this leader hands leadership on ([`Store::hush`]).
    hushed: Arc<std::sync::atomic::AtomicBool>,
    /// When this manager last heard from a leader ([`Store::heard_leader`]).
    leader_heard: Arc<std::sync::Mutex<std::time::Instant>>,
}

/// This leader kept quiet while it hands leadership on: it writes nothing
/// ([`Store::client_write`] says it is not the leader) and its callers
/// confirm nothing, so no message reaches the followers and their leases
/// on it run out. Released when dropped.
pub struct Hush(Arc<std::sync::atomic::AtomicBool>);

impl Drop for Hush {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What a write to the store gives: as `Raft::client_write`.
pub type WriteResult = Result<
    openraft::raft::ClientWriteResponse<TypeConfig>,
    openraft::error::RaftError<NodeId, openraft::error::ClientWriteError<NodeId, BasicNode>>,
>;

impl Store {
    /// Keeps this leader quiet until the guard is dropped ([`Hush`]).
    pub fn hush(&self) -> Hush {
        self.hushed.store(true, std::sync::atomic::Ordering::SeqCst);
        Hush(self.hushed.clone())
    }

    /// A leader was heard from now: its log or heartbeat taken as a
    /// follower's, or, leading, a majority confirming it.
    pub fn note_leader(&self) {
        let now = std::time::Instant::now();
        let mut at = self.leader_heard.lock().unwrap_or_else(|e| e.into_inner());
        *at = (*at).max(now);
    }

    /// When this manager last heard from a leader (see
    /// [`Store::note_leader`]), or started, if later. A leader counts nodes'
    /// silence only while a majority confirms it, so once a majority of the
    /// managers last heard from one at some time, none has counted since
    /// that time and a lease (docs/PARTITIONS.md).
    pub fn heard_leader(&self) -> std::time::Instant {
        *self.leader_heard.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this leader is handing leadership on: it writes nothing and
    /// confirms nothing meanwhile.
    pub fn hushed(&self) -> bool {
        self.hushed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Writes `command` through Raft: every write to the store goes this
    /// way, so none goes out while this leader is hushed (it answers as a
    /// manager that does not lead, which callers already take in their
    /// stride).
    // openraft's own error, as `Raft::client_write` gives it.
    #[allow(clippy::result_large_err)]
    pub async fn client_write(&self, command: Command) -> WriteResult {
        if self.hushed() {
            return Err(openraft::error::RaftError::APIError(
                openraft::error::ClientWriteError::ForwardToLeader(
                    openraft::error::ForwardToLeader {
                        leader_id: None,
                        leader_node: None,
                    },
                ),
            ));
        }
        self.raft.client_write(command).await
    }

    /// Opens (or creates) `dir/store.redb` and starts the Raft node,
    /// writing in the clear: for tests.
    pub async fn open<N>(
        id: NodeId,
        dir: &Path,
        config: openraft::Config,
        network: N,
    ) -> Result<Store, Box<dyn std::error::Error + Send + Sync>>
    where
        N: RaftNetworkFactory<TypeConfig>,
    {
        Store::open_with(id, dir, None, config, network).await
    }

    /// Opens (or creates) `dir/store.redb`, every value sealed with `key`
    /// (values from before it was encrypted still read), and starts the
    /// Raft node.
    pub async fn open_with<N>(
        id: NodeId,
        dir: &Path,
        key: Option<&StoreKey>,
        config: openraft::Config,
        network: N,
    ) -> Result<Store, Box<dyn std::error::Error + Send + Sync>>
    where
        N: RaftNetworkFactory<TypeConfig>,
    {
        let path = dir.join("store.redb");
        let db = Arc::new(redb::Database::create(&path)?);
        let codec = Arc::new(cipher::Codec::new(key));
        let log = LogStore::open_with(db.clone(), codec.clone())?;
        let state = StateMachine::open_with(db, codec)?;
        let config = Arc::new(config.validate()?);
        let raft = Raft::new(id, config, network, log, state.clone()).await?;
        Ok(Store {
            raft,
            state,
            path,
            hushed: Default::default(),
            // Before it started it may have heard one up to the moment it
            // stopped: counted as heard now.
            leader_heard: Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
        })
    }

    pub fn get(&self, key: &ObjectKey) -> Result<Option<Object>, Error> {
        self.state.get(key)
    }

    pub fn list(&self, kind: Kind, namespace: Option<&str>) -> Result<Listing, Error> {
        self.state.list(kind, namespace)
    }

    /// Each of `kinds`, read at one version; see
    /// [`StateMachine::list_kinds`].
    pub fn list_kinds(
        &self,
        kinds: &[Kind],
        namespace: Option<&str>,
    ) -> Result<(u64, Vec<Vec<Object>>), Error> {
        self.state.list_kinds(kinds, namespace)
    }

    /// Every object, read at one version, and the managers. The caller
    /// makes it linearizable as for a list.
    pub fn backup(&self) -> Result<Backup, Error> {
        self.state.backup()
    }

    /// Whether `from` is one of the managers this one knows, or this one
    /// knows none yet (it is joining): Raft calls from anything else come
    /// from another cluster, such as the managers of one a restore left.
    pub fn knows(&self, from: Option<NodeId>) -> bool {
        let metrics = self.raft.metrics().borrow().clone();
        let membership = metrics.membership_config.membership();
        let mut nodes = membership.nodes().peekable();
        nodes.peek().is_none() || from.is_some_and(|f| membership.get_node(&f).is_some())
    }

    /// Index of the last entry applied locally.
    pub fn applied_version(&self) -> Result<u64, Error> {
        self.state.applied_version()
    }

    /// Streams changes with a version above `from_version`. Fails with
    /// [`WatchError::Compacted`] when those changes are no longer held in
    /// memory; the caller then lists and watches from the list's version.
    pub fn watch(&self, from_version: u64, kind: Option<Kind>) -> Result<Watcher, WatchError> {
        self.state.watch(from_version, kind)
    }

    /// Stops the Raft node and waits until the database file is closed, so
    /// the same directory can be opened again.
    ///
    /// `Raft::shutdown` alone is not enough: openraft's state machine worker,
    /// snapshot builder and replication tasks hold their own handles and exit
    /// a little later. Fails with [`Error::StillOpen`] if another clone of
    /// this `Store` is still alive.
    pub async fn shutdown(self) -> Result<(), Error> {
        let db = self.state.db_handle();
        let path = self.path.clone();
        // A join error means the Raft core panicked; it has stopped either way.
        let _ = self.raft.shutdown().await;
        drop(self);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while db.strong_count() > 0 {
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::StillOpen);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The count drops before the database's own drop has closed the
        // file, which may still be running on another thread: done once
        // the file opens again.
        loop {
            match redb::Database::open(&path) {
                Err(redb::DatabaseError::DatabaseAlreadyOpen) => {}
                _ => return Ok(()),
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::StillOpen);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}
