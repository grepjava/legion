//! The Legion manager (DESIGN.md §3.2): the replicated store, the public API
//! and the Raft transport, served together on one gRPC port, and the
//! controllers, which run while this manager leads, and the dispatcher,
//! which agents follow their work through.
//!
//! With [`Tls`], every connection is mutual TLS with certificates from the
//! cluster CA: the API takes admins and managers, the dispatcher workers and
//! managers, the Raft transport only managers. Without it (tests only) everything is plaintext.

pub mod acme;
pub(crate) mod acme_dns;
pub mod actions;
mod activity;
mod alerts;
mod api;
mod audit;
mod authz;
pub mod autolock;
mod balancers;
mod build;
pub mod ca;
mod connections;
pub mod console;
pub mod external_secrets;
mod gateway;
mod gitops;
mod lead;
pub use gateway::Console;
pub use registry::Registry;
mod archive;
mod backups;
pub mod controller;
mod diagnostics;
mod dispatcher;
mod elections;
mod events;
mod exports;
mod history;
#[cfg(feature = "test-hooks")]
pub mod hooks;
mod image_ops;
pub mod images;
pub mod join;
pub mod logsearch;
mod logsinks;
mod managers;
pub mod metrics;
mod migrate;
mod mirror;
mod namespaces;
mod notify;
mod oidc;
mod prefer;
mod quota;
mod raft_net;
pub mod registry;
mod removed;
pub mod renames;
mod replicate;
pub mod requests;
mod restore;
pub mod roles;
mod security;
mod seed;
mod session;
mod silent;
mod snapshots;
mod tls;
mod upgrade;
mod usage;
pub mod vip;
mod volumes;
mod workload_identity;

use std::future::Future;
use std::path::{Path, PathBuf};

use legion_proto::v1::cluster_server::ClusterServer;
use legion_proto::v1::objects_server::ObjectsServer;
use legion_proto::v1::raft_server::RaftServer;
use legion_store::{NodeId, Store};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;

pub use audit::Retention as AuditRetention;
pub use dispatcher::HEARTBEAT_PERIOD;
pub use join::{Joined, SYSTEM_NAMESPACE, join, join_as};
pub use legion_proto::tls::Credentials;
pub use raft_net::{GrpcNetwork, MAX_MESSAGE};
pub use tls::{Tls, client_config};
pub use workload_identity::normalize_trust_domain;

use legion_pki::Role;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct ManagerConfig {
    pub data_dir: PathBuf,
    /// The node name: the certificate's under TLS; without it (tests),
    /// this, so the leader can still know the managers by name.
    pub name: String,
    /// `host:port` other managers use to reach this one.
    pub advertise: String,
    pub raft: openraft::Config,
    /// `None` serves and calls plaintext: for tests.
    pub tls: Option<Tls>,
    /// How often agents send heartbeats; a node silent for five periods is
    /// suspect, and for `legion_api::node::DOWN_AFTER_HEARTBEATS` down. [`HEARTBEAT_PERIOD`] unless testing.
    pub heartbeat: std::time::Duration,
    /// Whether to run the controllers while leading; off only in tests that
    /// write tasks themselves.
    pub controllers: bool,
    /// The floating address managers share, and the system to set it with.
    pub vip: Option<(std::sync::Arc<dyn legion_sys::Sys>, vip::VipConfig)>,
    /// The key the store seals its values with; `None` writes them in the
    /// clear (tests).
    pub store_key: Option<legion_store::StoreKey>,
    /// Whether routes may name an ACME directory over plain HTTP on this
    /// host's loopback: only tests run an authority there.
    pub acme_loopback: bool,
    /// Whether ACME DNS-01 solvers (RFC 2136 / webhook / custom Cloudflare base)
    /// may contact private (RFC 1918 / ULA) addresses, e.g. an internal BIND server.
    pub acme_allow_private_dns: bool,
    /// Whether registries on this host's loopback are asked over plain
    /// HTTP when tags are resolved: only tests run one there.
    pub registry_loopback: bool,
    /// Registries (`host[:port]`) asked over plain HTTP when tags are
    /// resolved, as the operator set them: internal ones without TLS.
    pub insecure_registries: Vec<String>,
    /// What this manager speaks and works with: this build's, but for
    /// tests posing as another.
    pub protocol: legion_api::protocol::Protocol,
    /// How long audit events are kept, and how many at most.
    pub audit: audit::Retention,
    /// Serve the web console (`--console-listen`): none by default.
    pub console: Option<gateway::Console>,
    /// Serve the built-in cluster OCI registry (`--registry-listen`): none by default.
    pub registry: Option<registry::Registry>,
    /// A witness (`legion join --witness`, docs/HA.md): it votes, so a
    /// quorum may count it, but never stands for leader, so the work a
    /// leader does stays with the full managers.
    pub witness: bool,
    /// SPIFFE trust domain for workload identities (`spiffe://<domain>/...`,
    /// DESIGN.md §6.11). Defaults to `legion.local`.
    pub trust_domain: String,
}

impl ManagerConfig {
    /// Defaults for everything but where the manager keeps its data and is
    /// reached; plaintext until `tls` is set.
    pub fn new(data_dir: impl Into<PathBuf>, advertise: impl Into<String>) -> ManagerConfig {
        ManagerConfig {
            data_dir: data_dir.into(),
            name: String::new(),
            advertise: advertise.into(),
            raft: default_raft_config(),
            tls: None,
            heartbeat: HEARTBEAT_PERIOD,
            controllers: true,
            vip: None,
            store_key: None,
            acme_loopback: false,
            acme_allow_private_dns: false,
            registry_loopback: false,
            insecure_registries: Vec::new(),
            protocol: legion_api::protocol::Protocol::current(),
            audit: audit::Retention::default(),
            console: None,
            registry: None,
            witness: false,
            trust_domain: legion_pki::DEFAULT_TRUST_DOMAIN.to_owned(),
        }
    }
}

/// How long a write waits to be committed. Without a quorum it never is,
/// and callers get an error rather than hang (the write may still apply
/// if a quorum comes back).
pub(crate) const COMMIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The error for a write or read that timed out waiting for a quorum.
pub(crate) fn no_quorum() -> tonic::Status {
    tonic::Status::unavailable(format!(
        "no quorum of managers answered within {}s; it may still apply",
        COMMIT_TIMEOUT.as_secs()
    ))
}

/// Raft timing for managers on a LAN or across sites. openraft also uses
/// the heartbeat interval as the timeout of each replication call, so it
/// must exceed the slowest round trip between managers (with TLS and a
/// disk write); at 250 ms a 225 ms link never kept a leader. Elections
/// then come after 10 to 20 s of silence: a LAN stalling for a few seconds
/// (Wi-Fi, seen 2026-11-29) keeps its leader. A manager that cannot reach
/// a majority does not stand at all (`elections.rs`).
/// Snapshot chunks stay well under the gRPC message limit after JSON
/// encoding.
///
/// A snapshot goes to a manager whose log the leader has compacted past: one
/// joining once the cluster has run a while, or one back after a long time
/// away. Each chunk must arrive within `install_snapshot_timeout`, which
/// openraft leaves at 200 ms: under a round trip to a witness across the
/// internet (230 ms from a home uplink), so such a manager could never join
/// and was sent the first chunk again every 200 ms without end (seen
/// 2026-11-27, a new witness on a VPS). A chunk is 256 KiB, at most about
/// 1 MiB once JSON-encoded (bytes as numbers), which a 4 Mbit/s uplink
/// carries in about 2 s; it has [`SNAPSHOT_CHUNK_TIME`].
pub fn default_raft_config() -> openraft::Config {
    openraft::Config {
        cluster_name: "legion".into(),
        heartbeat_interval: 1000,
        election_timeout_min: 10_000,
        election_timeout_max: 20_000,
        snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(10_000),
        snapshot_max_chunk_size: SNAPSHOT_CHUNK,
        install_snapshot_timeout: SNAPSHOT_CHUNK_TIME.as_millis() as u64,
        ..Default::default()
    }
}

/// Bytes of snapshot a chunk carries (see [`default_raft_config`]).
const SNAPSHOT_CHUNK: u64 = 256 * 1024;
/// How long a snapshot chunk may take to arrive.
const SNAPSHOT_CHUNK_TIME: std::time::Duration = std::time::Duration::from_secs(30);

pub struct Manager {
    id: NodeId,
    /// How long audit events are kept.
    audit: audit::Retention,
    /// Its node name (see `ManagerConfig::name`).
    name: String,
    advertise: String,
    store: Store,
    credentials: Option<std::sync::Arc<Credentials>>,
    /// The CA it certifies joining and renewing nodes with, which a CA
    /// rotation swaps; `None` without the CA key.
    authority: Option<ca::Authority>,
    /// Set once this manager is demoted: what its daemon writes before it
    /// starts again as a worker.
    demoted: std::sync::Arc<tokio::sync::watch::Sender<Option<roles::Demoted>>>,
    /// Signals the daemon to stop its local agent before a rename rewrites
    /// `Task.spec.node` (or clears to `None` if rename retries failed).
    rename_ready: std::sync::Arc<tokio::sync::watch::Sender<Option<String>>>,
    /// Set to `true` by the daemon once its local agent has stopped for rename.
    rename_agent_stopped: std::sync::Arc<tokio::sync::watch::Sender<bool>>,
    /// Set once this manager's rename completes: credentials to save before re-exec.
    renamed: std::sync::Arc<tokio::sync::watch::Sender<Option<renames::Renamed>>>,
    heartbeat: std::time::Duration,
    controllers: bool,
    acme_loopback: bool,
    acme_allow_private_dns: bool,
    registry_loopback: bool,
    insecure_registries: Vec<String>,
    witness: bool,
    protocol: legion_api::protocol::Protocol,
    /// The protocol among managers, and what each was last heard to speak.
    speaking: upgrade::Speaking,
    heard: upgrade::Heard,
    vip: Option<(std::sync::Arc<dyn legion_sys::Sys>, vip::VipConfig)>,
    /// The store as metrics read it, emptied before the store shuts down.
    metrics: metrics::Slot,
    /// Built-in registry state for Prometheus metrics, emptied on shutdown.
    registry_metrics: metrics::RegistrySlot,
    /// The requests it has answered, for the metrics.
    requests: std::sync::Arc<requests::Requests>,
    /// What tasks and nodes use, as their agents report it: for the API,
    /// the controllers and the metrics.
    usage: std::sync::Arc<usage::Usage>,
    console: Option<gateway::Console>,
    registry: Option<registry::Registry>,
    trust_domain: String,
    /// Where it keeps what tasks and nodes used (`history::FILE`).
    data_dir: PathBuf,
}

impl Manager {
    /// Opens the store in `data_dir`, creating the node's identity on first
    /// start. The manager joins no cluster until `Cluster.Init` is called.
    pub async fn open(config: ManagerConfig) -> Result<Manager, Error> {
        std::fs::create_dir_all(&config.data_dir)?;
        let id = node_id(&config.data_dir)?;
        let credentials = config
            .tls
            .as_ref()
            .map(|t| Credentials::new(&t.ca_pem, &t.cert_pem, &t.key_pem))
            .transpose()?;
        let name = match &config.tls {
            Some(t) => legion_pki::identity_of_pem(&t.cert_pem)
                .map(|id| id.name)
                .unwrap_or_default(),
            None => config.name.clone(),
        };
        // The CA that issues comes first among those trusted.
        let authority = match &config.tls {
            Some(Tls {
                ca_pem,
                ca_key_pem: Some(key),
                ..
            }) => {
                let issuing = legion_pki::split_certs(ca_pem)
                    .into_iter()
                    .next()
                    .ok_or("no CA certificate")?;
                Some(ca::Authority::new(legion_pki::Ca::load(&issuing, key)?))
            }
            _ => None,
        };
        let speaking = upgrade::Speaking::new(config.protocol);
        let heard = upgrade::Heard::default();
        let network = GrpcNetwork::new(credentials.clone(), speaking.clone(), heard.clone());
        let key = config.store_key.as_ref();
        let store = Store::open_with(id, &config.data_dir, key, config.raft, network).await?;
        if config.witness {
            // It votes, and answers, but never stands: a full manager
            // leads whenever a quorum is up.
            store.raft.runtime_config().elect(false);
        }
        tracing::info!(
            node_id = id,
            advertise = %config.advertise,
            tls = credentials.is_some(),
            encrypted = key.is_some(),
            "manager open"
        );
        Ok(Manager {
            id,
            audit: config.audit,
            name,
            advertise: config.advertise,
            credentials,
            authority,
            demoted: std::sync::Arc::new(tokio::sync::watch::channel(None).0),
            rename_ready: std::sync::Arc::new(tokio::sync::watch::channel(None).0),
            rename_agent_stopped: std::sync::Arc::new(tokio::sync::watch::channel(false).0),
            renamed: std::sync::Arc::new(tokio::sync::watch::channel(None).0),
            heartbeat: config.heartbeat,
            controllers: config.controllers,
            acme_loopback: config.acme_loopback,
            acme_allow_private_dns: config.acme_allow_private_dns,
            registry_loopback: config.registry_loopback,
            insecure_registries: config.insecure_registries,
            witness: config.witness,
            console: config.console,
            registry: config.registry,
            trust_domain: workload_identity::normalize_trust_domain(&config.trust_domain)
                .unwrap_or_else(|_| legion_pki::DEFAULT_TRUST_DOMAIN.to_owned()),
            protocol: config.protocol,
            speaking,
            heard,
            vip: config.vip,
            metrics: std::sync::Arc::new(std::sync::RwLock::new(Some(store.clone()))),
            registry_metrics: std::sync::Arc::new(std::sync::RwLock::new(None)),
            requests: Default::default(),
            usage: Default::default(),
            data_dir: config.data_dir.clone(),
            store,
        })
    }

    pub fn id(&self) -> NodeId {
        self.id
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The credentials the manager serves and calls with, to renew and to
    /// share with the agent beside it; `None` in plaintext.
    pub fn credentials(&self) -> Option<std::sync::Arc<Credentials>> {
        self.credentials.clone()
    }

    /// The CA it signs with, which the daemon swaps as a CA rotation
    /// begins; `None` without the CA key.
    pub fn authority(&self) -> Option<ca::Authority> {
        self.authority.clone()
    }

    /// What a demotion gave this manager, once it has been demoted: its
    /// daemon writes it and starts again as a worker.
    pub fn demoted(&self) -> tokio::sync::watch::Receiver<Option<roles::Demoted>> {
        self.demoted.subscribe()
    }

    /// Signals when this manager is ready to complete a rename and needs its
    /// local agent stopped first.
    pub fn rename_ready(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.rename_ready.subscribe()
    }

    /// Handle to tell the rename follower that the daemon's local agent has stopped.
    pub fn rename_ack(&self) -> renames::RenameAck {
        renames::RenameAck(self.rename_agent_stopped.clone())
    }

    /// What a completed rename gave this manager: its daemon relabels jails,
    /// writes the new credentials and persisted node name, and starts again.
    pub fn renamed(&self) -> tokio::sync::watch::Receiver<Option<renames::Renamed>> {
        self.renamed.subscribe()
    }

    /// Reads this manager's metrics until its store shuts down.
    pub fn metrics(&self) -> metrics::ManagerMetrics {
        metrics::ManagerMetrics {
            id: self.id,
            store: self.metrics.clone(),
            registry: self.registry_metrics.clone(),
            requests: self.requests.clone(),
            usage: self.usage.clone(),
        }
    }

    /// Serves the API and Raft transport on `listener` until `shutdown`
    /// resolves, then stops the store.
    pub async fn serve(
        self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), Error> {
        // The log may hold commands of the floor's protocol, which an older
        // build cannot apply.
        let floor = upgrade::read(&self.store);
        let speaks = legion_api::protocol::Protocol::said(self.protocol.speaks, 0).speaks;
        if floor > speaks {
            return Err(format!(
                "the cluster's managers speak protocol {floor} and this build {speaks}: run a build that speaks {floor} or newer"
            )
            .into());
        }
        // Bound first: a console or registry that cannot listen stops the start.
        let console = match &self.console {
            Some(c) => Some((gateway::bind(c).await?, c.clone())),
            None => None,
        };
        let registry_bound = match &self.registry {
            Some(r) => {
                let listener = registry::bind(r).await?;
                let bound = listener.local_addr()?;
                let address = registry::advertise_address(r, bound, &self.advertise);
                let storage = registry::open_storage(r, &self.data_dir, self.store.clone())?;
                let state = std::sync::Arc::new(registry::State::new(
                    self.store.clone(),
                    storage,
                    r.clone(),
                    address,
                    self.name.clone(),
                ));
                *self
                    .registry_metrics
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = Some(state.clone());
                Some((std::sync::Arc::new(listener), state))
            }
            None => None,
        };
        let registry_state = registry_bound.as_ref().map(|(_, st)| st.clone());
        let local_registry_addr = registry_state.as_ref().map(|st| st.address.clone());
        let (closing_tx, closing) = tokio::sync::watch::channel(false);
        let usage = self.usage.clone();
        // Each loop supervised: one that panics is said, counted and
        // started again (legion_runtime::supervise), not left ended while
        // the manager runs on without it (found by an audit).
        use legion_runtime::supervise::{supervised, watched};
        let id = self.id;
        let floor = {
            let (store, speaking, heard, c) = (
                self.store.clone(),
                self.speaking.clone(),
                self.heard.clone(),
                closing.clone(),
            );
            supervised("floor", Some(closing.clone()), move || {
                upgrade::run(
                    store.clone(),
                    id,
                    speaking.clone(),
                    heard.clone(),
                    c.clone(),
                )
            })
        };
        let controllers = self.controllers.then(|| {
            let (store, usage, c) = (self.store.clone(), usage.clone(), closing.clone());
            supervised("controllers", Some(closing.clone()), move || {
                controller::run(store.clone(), id, usage.clone(), c.clone())
            })
        });
        let resolver = self.controllers.then(|| {
            let (store, loopback, insecure, creds, local_reg, c) = (
                self.store.clone(),
                self.registry_loopback,
                self.insecure_registries.clone(),
                self.credentials.clone(),
                local_registry_addr.clone(),
                closing.clone(),
            );
            supervised("resolver", Some(closing.clone()), move || {
                images::run(
                    store.clone(),
                    id,
                    loopback,
                    insecure.clone(),
                    creds.clone(),
                    local_reg.clone(),
                    c.clone(),
                )
            })
        });
        let acme = self.controllers.then(|| {
            let (store, loopback, private_dns, c) = (
                self.store.clone(),
                self.acme_loopback,
                self.acme_allow_private_dns,
                closing.clone(),
            );
            supervised("acme", Some(closing.clone()), move || {
                acme::run(store.clone(), id, loopback, private_dns, c.clone())
            })
        });
        let issuer = match (&self.credentials, &self.authority) {
            (Some(c), Some(authority)) => Some(join::Issuer {
                ca: authority.clone(),
                credentials: c.clone(),
                store: self.store.clone(),
            }),
            _ => None,
        };
        let vip = self.vip.clone().map(|(sys, config)| {
            let (metrics, c) = (self.store.raft.metrics(), closing.clone());
            supervised("vip", Some(closing.clone()), move || {
                vip::run(sys.clone(), config.clone(), metrics.clone(), id, c.clone())
            })
        });
        let promote = {
            let (store, c) = (self.store.clone(), closing.clone());
            supervised("promote", Some(closing.clone()), move || {
                join::promote_learners(store.clone(), c.clone())
            })
        };
        let sessions: std::sync::Arc<session::Hub> = Default::default();
        let activity: std::sync::Arc<activity::State> = Default::default();
        let migrator = self.controllers.then(|| {
            let (store, sessions, activity, c) = (
                self.store.clone(),
                sessions.clone(),
                activity.clone(),
                closing.clone(),
            );
            supervised("migrator", Some(closing.clone()), move || {
                migrate::run(
                    store.clone(),
                    sessions.clone(),
                    activity.clone(),
                    id,
                    c.clone(),
                )
            })
        });
        let (audit, audited) = audit::Audit::new(&self.name);
        let audit_lost = audit.lost();
        // Only a console that will serve: it needs TLS and the CA key.
        let console_url = match &console {
            Some((listener, config)) if self.credentials.is_some() && issuer.is_some() => listener
                .local_addr()
                .ok()
                .map(|bound| gateway::base_url(config, bound, &self.advertise)),
            _ => None,
        };
        let api = api::ApiService {
            id: self.id,
            audit,
            history: std::sync::Arc::new(std::sync::Mutex::new(history::Archive::open(
                &self.data_dir.join(history::FILE),
                history::now_ms(),
            ))),
            name: self.name.clone(),
            advertise: self.advertise.clone(),
            console_url,
            store: self.store.clone(),
            closing,
            peer_tls: self.credentials.clone(),
            issuer,
            quota_lock: Default::default(),
            sessions,
            usage,
            protocol: self.protocol,
            speaking: self.speaking.clone(),
            seen: Default::default(),
            ca_seen: Default::default(),
            balancers: Default::default(),
            events: Default::default(),
            activity,
            alerts: Default::default(),
            builds: Default::default(),
            registry_loopback: self.registry_loopback,
            insecure_registries: self.insecure_registries.clone().into(),
            registry: registry_state,
            witness: self.witness,
            trust_domain: self.trust_domain.clone(),
            handing_over: Default::default(),
            elections: elections::Elections::new(self.store.raft.clone(), self.witness),
            leaving: Default::default(),
        };
        let stop = Some(api.closing.clone());
        let names = {
            let api = api.clone();
            supervised("names", stop.clone(), move || {
                managers::run(api.clone(), api.closing.clone())
            })
        };
        let keeping = {
            let api = api.clone();
            supervised("keeping", stop.clone(), move || history::run(api.clone()))
        };
        let preferring = {
            let api = api.clone();
            supervised("preferred leader", stop.clone(), move || {
                prefer::run(api.clone(), api.closing.clone())
            })
        };
        let standing = {
            let api = api.clone();
            supervised("elections", stop.clone(), move || {
                elections::run(api.elections.clone(), api.id, api.closing.clone())
            })
        };
        let silence = {
            let (api, heard) = (api.clone(), self.heard.clone());
            supervised("silence", stop.clone(), move || {
                silent::run(api.clone(), heard.clone(), api.closing.clone())
            })
        };
        let mirroring = {
            let api = api.clone();
            supervised("mirroring", stop.clone(), move || mirror::run(api.clone()))
        };
        let builds = self.controllers.then(|| {
            let (api, insecure) = (api.clone(), self.insecure_registries.clone());
            supervised("builds", stop.clone(), move || {
                build::run(api.clone(), insecure.clone(), api.closing.clone())
            })
        });
        let gitops = self.controllers.then(|| {
            let api = api.clone();
            supervised("gitops", stop.clone(), move || {
                gitops::run(api.clone(), api.closing.clone())
            })
        });
        let external_secrets = self.controllers.then(|| {
            let api = api.clone();
            supervised("external-secrets", stop.clone(), move || {
                external_secrets::run(api.clone(), api.closing.clone())
            })
        });
        let alerting = {
            let api = api.clone();
            supervised("alerting", stop.clone(), move || {
                alerts::track(api.store.clone(), api.alerts.clone(), api.closing.clone())
            })
        };
        // Alerts sent to the receivers, while this manager leads.
        let notifying = {
            let api = api.clone();
            supervised("notifying", stop.clone(), move || notify::run(api.clone()))
        };
        let eventing = {
            let api = api.clone();
            supervised("eventing", stop.clone(), move || {
                events::track(api.store.clone(), api.events.clone(), api.closing.clone())
            })
        };
        let following = {
            let api = api.clone();
            supervised("following", stop.clone(), move || {
                activity::track(api.store.clone(), api.activity.clone(), api.closing.clone())
            })
        };
        let console = console.map(|(listener, config)| {
            let (api, listener) = (api.clone(), std::sync::Arc::new(listener));
            supervised("console", stop.clone(), move || {
                gateway::run(listener.clone(), config.clone(), api.clone())
            })
        });
        let registry_task = registry_bound.and_then(|(listener, state)| {
            let peer = self.credentials.clone()?;
            let api = api.clone();
            let authority = self.authority.clone();
            let advertise = self.advertise.clone();
            let vip_ip = self.vip.as_ref().map(|(_, v)| std::net::IpAddr::V4(v.addr));
            Some(supervised("registry", stop.clone(), move || {
                registry::run(
                    listener.clone(),
                    state.clone(),
                    api.clone(),
                    peer.clone(),
                    authority.clone(),
                    advertise.clone(),
                    vip_ip,
                )
            }))
        });
        let rotation = {
            let api = api.clone();
            supervised("rotation", stop.clone(), move || {
                ca::run(api.clone(), api.closing.clone())
            })
        };
        let demotion = {
            let (api, demoted) = (api.clone(), self.demoted.clone());
            supervised("demotion", stop.clone(), move || {
                roles::follow(api.clone(), demoted.clone(), api.closing.clone())
            })
        };
        let renaming = {
            let (api, data_dir, ready, stopped, renamed) = (
                api.clone(),
                self.data_dir.clone(),
                self.rename_ready.clone(),
                self.rename_agent_stopped.subscribe(),
                self.renamed.clone(),
            );
            supervised("renames", stop.clone(), move || {
                renames::follow(
                    api.clone(),
                    data_dir.clone(),
                    ready.clone(),
                    stopped.clone(),
                    renamed.clone(),
                    api.closing.clone(),
                )
            })
        };
        // What it drains is its own: not started again, but said.
        let auditing = watched(
            "auditing",
            audit::run(
                api.clone(),
                audited,
                audit_lost,
                self.audit,
                api.closing.clone(),
            ),
        );
        let (dispatcher, dispatching) = dispatcher::DispatcherService::start(
            api.clone(),
            self.credentials.is_some(),
            self.heartbeat,
        );
        let raft = raft_net::RaftService {
            store: self.store.clone(),
            speaking: self.speaking.clone(),
            refusals: Default::default(),
            tls: self.credentials.is_some(),
        };
        let mut server =
            tonic::transport::Server::builder().layer(requests::Layer(self.requests.clone()));
        let on = self.credentials.is_some();
        // Managers forward writes to the leader as themselves. Users get
        // what their RoleBindings give (authz.rs).
        const API: &[Role] = &[Role::Admin, Role::Manager, Role::User, Role::Workload];
        const RAFT: &[Role] = &[Role::Manager];
        const DISPATCHER: &[Role] = &[Role::Worker, Role::Manager];
        let router = server
            .add_service(tonic::service::interceptor::InterceptedService::new(
                ObjectsServer::new(api.clone())
                    .max_decoding_message_size(MAX_MESSAGE)
                    .max_encoding_message_size(MAX_MESSAGE),
                tls::only(API, on),
            ))
            .add_service(tonic::service::interceptor::InterceptedService::new(
                ClusterServer::new(api.clone()),
                tls::only(API, on),
            ))
            .add_service(tonic::service::interceptor::InterceptedService::new(
                legion_proto::v1::dispatcher_server::DispatcherServer::new(dispatcher)
                    .max_decoding_message_size(MAX_MESSAGE)
                    .max_encoding_message_size(MAX_MESSAGE),
                tls::only(DISPATCHER, on),
            ))
            .add_service(tonic::service::interceptor::InterceptedService::new(
                legion_proto::v1::pods_server::PodsServer::new(session::PodsService {
                    api: api.clone(),
                }),
                tls::only(API, on),
            ))
            .add_service(tonic::service::interceptor::InterceptedService::new(
                legion_proto::v1::volumes_server::VolumesServer::new(volumes::VolumesService {
                    api: api.clone(),
                }),
                tls::only(API, on),
            ))
            .add_service(legion_proto::v1::join_server::JoinServer::new(
                join::JoinService { api: api.clone() },
            ))
            .add_service(tonic::service::interceptor::InterceptedService::new(
                RaftServer::new(raft)
                    .max_decoding_message_size(MAX_MESSAGE)
                    .max_encoding_message_size(MAX_MESSAGE),
                tls::only(RAFT, on),
            ));
        let leading = api;
        let data_dir = self.data_dir.clone();
        // A restart's file left by one that never came back is not this
        // one's.
        let _ = std::fs::remove_file(data_dir.join(crate::lead::RESTARTING));
        let stopping = {
            let closing_tx = closing_tx.clone();
            async move {
                shutdown.await;
                // Serving still: Raft carries the handover.
                crate::lead::on_stop(&leading, &data_dir).await;
                let _ = closing_tx.send(true);
            }
        };
        // TLS is ended here rather than by tonic, so a renewed certificate
        // is served without a restart.
        let serving: std::pin::Pin<
            Box<dyn Future<Output = Result<(), tonic::transport::Error>> + Send>,
        > = match &self.credentials {
            Some(c) => {
                Box::pin(router.serve_with_incoming_shutdown(c.incoming(listener), stopping))
            }
            None => Box::pin(
                router.serve_with_incoming_shutdown(TcpListenerStream::new(listener), stopping),
            ),
        };
        // Shutting down, it waits for its connections to end; one that never
        // does (half-open through a NAT, a client that went quiet) would hold
        // it forever, so they are given a while, then closed.
        let mut closing = closing_tx.subscribe();
        tokio::select! {
            served = serving => served?,
            _ = async {
                let _ = closing.wait_for(|c| *c).await;
                tokio::time::sleep(SHUTDOWN_GRACE).await;
            } => tracing::warn!(
                "connections still open {SHUTDOWN_GRACE:?} after the shutdown began: closed"
            ),
        }
        // The controllers hold a store handle; they stop on `closing`.
        let _ = closing_tx.send(true);
        if let Some(controllers) = controllers {
            ended("controllers", controllers).await;
        }
        if let Some(resolver) = resolver {
            ended("resolver", resolver).await;
        }
        if let Some(acme) = acme {
            ended("acme", acme).await;
        }
        if let Some(builds) = builds {
            ended("builds", builds).await;
        }
        if let Some(gitops) = gitops {
            ended("gitops", gitops).await;
        }
        if let Some(external_secrets) = external_secrets {
            ended("external-secrets", external_secrets).await;
        }
        if let Some(migrator) = migrator {
            ended("migrator", migrator).await;
        }
        // Released as soon as `closing` turned, for another to take.
        if let Some(vip) = vip {
            ended("vip", vip).await;
        }
        ended("promote", promote).await;
        ended("floor", floor).await;
        ended("names", names).await;
        ended("keeping", keeping).await;
        ended("silence", silence).await;
        ended("elections", standing).await;
        ended("preferred leader", preferring).await;
        ended("mirroring", mirroring).await;
        ended("alerting", alerting).await;
        ended("notifying", notifying).await;
        ended("eventing", eventing).await;
        ended("following", following).await;
        if let Some(console) = console {
            ended("console", console).await;
        }
        if let Some(registry_task) = registry_task {
            ended("registry", registry_task).await;
        }
        ended("rotation", rotation).await;
        ended("demotion", demotion).await;
        ended("renames", renaming).await;
        ended("auditing", auditing).await;
        ended("dispatching", dispatching).await;
        tracing::info!("API stopped; shutting down the store");
        *self.metrics.write().unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .registry_metrics
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.store.shutdown().await?;
        Ok(())
    }
}

/// How long a manager shutting down waits for its connections, and for
/// each of its tasks, before leaving it behind: what holds out longer
/// would hold its shutdown forever.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Waits for a task of a manager shutting down, up to [`SHUTDOWN_GRACE`];
/// one that overruns is said by name and left behind, as the process is
/// about to end.
async fn ended<T>(what: &str, task: impl Future<Output = T>) {
    if tokio::time::timeout(SHUTDOWN_GRACE, task).await.is_err() {
        tracing::warn!(
            task = what,
            "still running {SHUTDOWN_GRACE:?} after the shutdown began: left behind"
        );
    }
}

/// The node's Raft id, generated once and kept in `data_dir/node-id`.
pub fn node_id(dir: &Path) -> Result<NodeId, Error> {
    let path = dir.join("node-id");
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(s.trim().parse()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            use std::hash::{BuildHasher, Hasher};
            // RandomState is seeded randomly per process. Zero is avoided so
            // an id is never mistaken for an unset value.
            let id = std::hash::RandomState::new().build_hasher().finish().max(1);
            // Whole or not at all: a crash must not leave an empty file,
            // which the next start could not read.
            let tmp = dir.join("node-id.tmp");
            {
                use std::io::Write;
                let mut f = std::fs::File::create(&tmp)?;
                writeln!(f, "{id}")?;
                f.sync_all()?;
            }
            std::fs::rename(&tmp, &path)?;
            Ok(id)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod raft_config_tests {
    use std::time::Duration;

    /// A snapshot chunk, at its largest once encoded (every byte 255),
    /// arrives over a slow uplink to a witness far off well within the time
    /// it has: openraft's 200 ms default was under the round trip alone,
    /// so a witness on a VPS never got its snapshot (2026-11-27).
    #[test]
    fn a_snapshot_chunk_reaches_a_witness_across_a_slow_uplink_in_time() {
        let c = super::default_raft_config();
        let chunk = vec![255u8; c.snapshot_max_chunk_size as usize];
        let encoded = serde_json::to_vec(&chunk).unwrap().len();
        // 4 Mbit/s up, 230 ms away: what the real cluster's witness has.
        let rate = 4_000_000.0 / 8.0;
        let takes = Duration::from_millis(2 * 230) + Duration::from_secs_f64(encoded as f64 / rate);
        let has = c.install_snapshot_timeout();
        assert!(
            takes * 4 <= has,
            "a {encoded}-byte chunk takes about {takes:?} of the {has:?} it has"
        );
        // And under the gRPC message limit by far.
        assert!(encoded * 8 < crate::raft_net::MAX_MESSAGE, "{encoded}");
    }
}
