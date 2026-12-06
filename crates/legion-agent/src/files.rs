//! Secrets and configs for a task's containers (DESIGN.md §3.4).
//!
//! Before the pod starts, the agent fetches every `Secret` and `Config` its
//! containers name and writes them to a tmpfs of its own at
//! `<files dir>/<task uid>`, so nothing secret touches disk. Each file a
//! container asks for is bind-mounted (nullfs) read-only at its target; a
//! container sees only its own. Values asked for as environment variables
//! are passed to the runtime, which keeps them in the container's record.
//!
//! The values are read once per pod start: a changed Secret reaches a task
//! when its pod next starts.
//!
//! The same tmpfs holds the pod's `resolv.conf`, mounted at
//! `/etc/resolv.conf` in every container that does not mount its own, and
//! its `hosts`, at `/etc/hosts`: `localhost`, and the containers' own host
//! names at the pod's address, as Docker and Kubernetes give them, for the
//! programs that look themselves up (a Next.js server binding to
//! `$HOSTNAME`). The address is written in once the pod has it, before
//! its containers start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::runtime::{ContainerSpec, Mount};
use legion_api::Kind;
use legion_api::service::{Container, PodSpec};
use legion_sys::Sys;

use crate::control::{Assignment, Control};

/// Room on a task's tmpfs beyond its files.
const SLACK: u64 = 1 << 20;

/// What a file takes at most on a tmpfs: whole pages, of up to this.
const PAGE: u64 = 16 << 10;

/// The size of a tmpfs for files of these lengths: tmpfs counts each in
/// whole pages, so many small files take far more than their bytes.
fn tmpfs_size(lengths: impl Iterator<Item = usize>) -> u64 {
    lengths
        .map(|n| (n as u64).div_ceil(PAGE).max(1) * PAGE)
        .sum::<u64>()
        + SLACK
}

/// What a pod's containers get, by container name.
#[derive(Debug, Default)]
pub(crate) struct Files {
    env: BTreeMap<String, BTreeMap<String, String>>,
    mounts: BTreeMap<String, Vec<Mount>>,
    /// Cloud-init `user-data` fetched from a `Secret` or `Config` for a VM pod.
    vm_user_data: Option<Vec<u8>>,
    /// Initial workload identity state, if the pod enabled `spec.identity`.
    identity: Option<crate::identity::State>,
}

impl Files {
    /// Adds a container's secrets and configs to its spec.
    pub fn apply(&self, container: &str, spec: &mut ContainerSpec) {
        if let Some(env) = self.env.get(container) {
            spec.env.extend(env.clone());
        }
        if let Some(mounts) = self.mounts.get(container) {
            spec.mounts.extend(mounts.iter().cloned());
        }
    }

    /// Cloud-init `user-data` bytes fetched from a `Secret` or `Config`, if any.
    pub fn vm_user_data(&self) -> Option<&[u8]> {
        self.vm_user_data.as_deref()
    }

    /// Takes the initial workload identity state prepared for this pod, if any.
    pub fn take_identity(&mut self) -> Option<crate::identity::State> {
        self.identity.take()
    }
}

/// A task's directory, the mount point of its tmpfs.
/// Whether two absolute paths name the same place, however spelt
/// (`/etc/`, `//etc`, `/./etc`).
fn same_path(a: &str, b: &str) -> bool {
    let parts = |p: &str| -> Vec<String> {
        p.split('/')
            .filter(|c| !matches!(*c, "" | "."))
            .map(str::to_owned)
            .collect()
    };
    parts(a) == parts(b)
}

pub(crate) fn task_dir(root: &Path, uid: &str) -> PathBuf {
    root.join(uid)
}

fn dir_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Secret => "secrets",
        _ => "configs",
    }
}

fn wants_files(pod: &PodSpec) -> bool {
    pod.uses_workload_identity()
        || pod
            .containers()
            .any(|c| !c.secrets.is_empty() || !c.configs.is_empty())
}

const RESOLV_CONF: &str = "/etc/resolv.conf";
const HOSTS: &str = "/etc/hosts";

/// The host names the pod's containers have: a stateful task's
/// `<service>-<ordinal>`, else each container's own name (the runtime's
/// default), with the task's name.
pub(crate) fn host_names(a: &Assignment) -> Vec<String> {
    match a.spec.hostname() {
        Some(h) => vec![h],
        None => std::iter::once(a.key.name.clone())
            .chain(
                a.spec
                    .pod
                    .containers()
                    .map(|c| crate::pod::container_name(a, Some(&c.name))),
            )
            .collect(),
    }
}

/// A pod's `/etc/hosts`: `localhost`, and `names` at `ip` once known.
pub(crate) fn hosts_text(names: &[String], ip: Option<std::net::Ipv4Addr>) -> String {
    let mut out = String::from(
        "127.0.0.1\tlocalhost localhost.my.domain\n::1\t\tlocalhost localhost.my.domain\n",
    );
    if let Some(ip) = ip
        && !names.is_empty()
    {
        out += &format!("{ip}\t{}\n", names.join(" "));
    }
    out
}

/// Writes the pod's address into its `/etc/hosts`, once it has one; for a
/// pod whose files carry one (a pod on the network).
pub(crate) async fn write_hosts(
    sys: &std::sync::Arc<dyn Sys>,
    root: &Path,
    a: &Assignment,
    ip: std::net::Ipv4Addr,
) -> Result<(), String> {
    let path = task_dir(root, &a.uid).join("hosts");
    let text = hosts_text(&host_names(a), Some(ip));
    crate::task::blocking(sys, move |_| {
        if !path.exists() {
            return Ok(());
        }
        write_file(&path, text.as_bytes()).map_err(|e| format!("writing the pod's hosts: {e}"))
    })
    .await
}

/// Fetches the pod's secrets and configs and writes the files, with
/// `resolv_conf` if given. The error says what is missing or failed.
pub(crate) async fn prepare<C: Control>(
    control: &C,
    sys: &std::sync::Arc<dyn Sys>,
    root: &Path,
    a: &Assignment,
    resolv_conf: Option<String>,
) -> Result<Files, String> {
    let pod = &a.spec.pod;
    let mut values = BTreeMap::new();
    for (kind, name) in pod.container_data_refs() {
        let what = kind.as_str().to_lowercase();
        match control.data(&a.key.namespace, kind, &name).await {
            Ok(Some(v)) => {
                values.insert((kind, name), v);
            }
            Ok(None) => return Err(format!("{what} {name} not found")),
            Err(e) => return Err(format!("reading {what} {name}: {e}")),
        }
    }

    let mut files = Files::default();
    // VM pods never mount jail `/etc/resolv.conf`, `/etc/hosts`, or nullfs
    // Secret/Config files; they only consume an optional `userDataSecret` or
    // `userDataConfig` which `stage_vm_seed` writes inside a private tmpfs.
    if let Some(vm) = pod.vm() {
        if let Some(ci) = &vm.cloud_init {
            if let Some(name) = &ci.user_data_secret {
                files.vm_user_data = values.get(&(Kind::Secret, name.clone())).cloned();
            } else if let Some(name) = &ci.user_data_config {
                files.vm_user_data = values.get(&(Kind::Config, name.clone())).cloned();
            }
        }
        return Ok(files);
    }
    for c in pod.containers() {
        let mut env = BTreeMap::new();
        for e in &c.env {
            let key = match (&e.secret, &e.config) {
                (Some(n), _) => (Kind::Secret, n.clone()),
                (_, Some(n)) => (Kind::Config, n.clone()),
                _ => continue,
            };
            let text = String::from_utf8(values[&key].clone()).map_err(|_| {
                format!(
                    "container {}: env {} needs text, and {} {} is binary",
                    c.name,
                    e.name,
                    key.0.as_str().to_lowercase(),
                    key.1
                )
            })?;
            env.insert(e.name.clone(), text);
        }
        if !env.is_empty() {
            files.env.insert(c.name.clone(), env);
        }
    }
    if !wants_files(pod) && resolv_conf.is_none() {
        return Ok(files);
    }

    let dir = task_dir(root, &a.uid);
    for c in pod.containers() {
        let mut m = mounts(c, &dir);
        // By parts: a spec admitted before paths had one spelling may say
        // `/etc/`.
        let own = m.iter().any(|m| m.destination == RESOLV_CONF)
            || c.volume_mounts
                .iter()
                .any(|v| same_path(&v.path, RESOLV_CONF) || same_path(&v.path, "/etc"));
        if resolv_conf.is_some() && !own {
            let source = dir.join("resolv.conf");
            m.push(Mount::nullfs(&source.to_string_lossy(), RESOLV_CONF, true));
        }
        let own_hosts = m.iter().any(|m| m.destination == HOSTS)
            || c.volume_mounts
                .iter()
                .any(|v| same_path(&v.path, HOSTS) || same_path(&v.path, "/etc"));
        if resolv_conf.is_some() && !own_hosts {
            let source = dir.join("hosts");
            m.push(Mount::nullfs(&source.to_string_lossy(), HOSTS, true));
        }
        if let Some(id_cfg) = pod.workload_identity() {
            let source = crate::identity::identity_dir(root, &a.uid);
            m.push(Mount::nullfs(
                &source.to_string_lossy(),
                &id_cfg.mount_path,
                true,
            ));
        }
        files.mounts.insert(c.name.clone(), m);
    }
    // Two concurrent generations of identity files (cert, key, ca, bundle,
    // spiffe-id, token) during atomic swap need ~16 pages on tmpfs.
    let identity_pages = pod.uses_workload_identity().then_some((16 * PAGE) as usize);
    let size = tmpfs_size(
        values
            .values()
            .map(Vec::len)
            .chain(resolv_conf.as_ref().map(String::len))
            .chain(resolv_conf.as_ref().map(|_| 4096))
            .chain(identity_pages),
    );
    let hosts = resolv_conf
        .as_ref()
        .map(|_| hosts_text(&host_names(a), None));
    let write = move |sys: &dyn Sys| -> Result<(), String> {
        let path = dir.to_str().ok_or("the files directory is not UTF-8")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating {path}: {e}"))?;
        let mounted = sys.mounts(path).map_err(|e| e.to_string())?;
        if !mounted.iter().any(|m| m == path) {
            sys.mount_tmpfs(path, Some(size), 0o700)
                .map_err(|e| format!("mounting the task's tmpfs: {e}"))?;
        }
        for ((kind, name), value) in &values {
            let sub = dir.join(dir_name(*kind));
            std::fs::create_dir_all(&sub).map_err(|e| format!("creating {sub:?}: {e}"))?;
            write_file(&sub.join(name), value).map_err(|e| format!("writing {name}: {e}"))?;
        }
        if let Some(conf) = &resolv_conf {
            write_file(&dir.join("resolv.conf"), conf.as_bytes())
                .map_err(|e| format!("writing resolv.conf: {e}"))?;
        }
        if let Some(hosts) = &hosts {
            write_file(&dir.join("hosts"), hosts.as_bytes())
                .map_err(|e| format!("writing hosts: {e}"))?;
        }
        Ok(())
    };
    crate::task::blocking(sys, write).await?;
    if let Some(id_cfg) = pod.workload_identity() {
        let state = crate::identity::issue_and_write(control, sys, root, a, 1).await?;
        let mount_path = id_cfg.mount_path.trim_end_matches('/');
        let bundle_path = format!("{mount_path}/bundle.pem");
        let server = control.api_server();
        for c in pod.containers() {
            let entry = files.env.entry(c.name.clone()).or_default();
            let mut set_default = |name: &str, val: String| {
                if !c.env.iter().any(|e| e.name == name) && !entry.contains_key(name) {
                    entry.insert(name.to_owned(), val);
                }
            };
            set_default("LEGION_IDENTITY_DIR", mount_path.to_owned());
            set_default("LEGION_IDENTITY", bundle_path.clone());
            set_default("LEGION_SPIFFE_ID", state.spiffe_id.clone());
            if let Some(ref srv) = server {
                set_default("LEGION_SERVER", srv.clone());
            }
        }
        files.identity = Some(state);
    }
    Ok(files)
}

fn mounts(c: &Container, dir: &Path) -> Vec<Mount> {
    let file = |kind, f: &legion_api::service::FileRef| {
        let source = dir.join(dir_name(kind)).join(&f.name);
        let target = f.target.clone().expect("admission sets the target");
        Mount::nullfs(&source.to_string_lossy(), &target, true)
    };
    c.secrets
        .iter()
        .map(|f| file(Kind::Secret, f))
        .chain(c.configs.iter().map(|f| file(Kind::Config, f)))
        .collect()
}

/// Writes a file readable by any user in the container: images often run
/// as a user of their own, and the container sees only its own files.
fn write_file(path: &Path, value: &[u8]) -> std::io::Result<()> {
    write_file_mode(path, value, 0o444)
}

fn write_file_mode(path: &Path, value: &[u8], _mode: u32) -> std::io::Result<()> {
    // Names are DNS labels, so no value is called `.<name>.new`.
    let name = path.file_name().expect("a file name").to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.new"));
    std::fs::write(&tmp, value)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(_mode))?;
    }
    std::fs::rename(&tmp, path)
}

/// Builds a NoCloud `cidata` seed ISO for a bhyve VM inside a private `0700`
/// tmpfs at `<files dir>/<task uid>/vm-seed`, so `Secret` user-data never
/// touches ZFS disk and `files::release` unmounts it automatically on teardown.
pub(crate) async fn stage_vm_seed(
    sys: &std::sync::Arc<dyn Sys>,
    root: &Path,
    a: &Assignment,
    config: &legion_runtime::VmConfig,
    cloud_init: Option<&legion_api::service::VmCloudInit>,
    fetched_user_data: Option<&[u8]>,
) -> Result<String, String> {
    let meta = vm_meta_data(&a.uid, &config.hostname, cloud_init);
    let user: Vec<u8> = match (
        fetched_user_data,
        cloud_init.and_then(|c| c.user_data.as_deref()),
    ) {
        (Some(bytes), _) => bytes.to_vec(),
        (None, Some(text)) => text.as_bytes().to_vec(),
        (None, None) => b"#cloud-config\n".to_vec(),
    };
    let net = vm_network_config(config);

    let mount_dir = task_dir(root, &a.uid).join("vm-seed");
    let content_bytes = (meta.len() + user.len() + net.len()) as u64;
    // Staging files + ISO9660 output both live in tmpfs briefly before `seed/`
    // is removed; 2x content + 4 MiB covers small seeds and ISO overhead.
    let size = content_bytes.saturating_mul(2) + (4 << 20);

    crate::task::blocking(sys, move |sys| -> Result<String, String> {
        let mount_path = mount_dir
            .to_str()
            .ok_or("the VM seed directory is not UTF-8")?
            .to_owned();
        std::fs::create_dir_all(&mount_dir).map_err(|e| format!("creating {mount_path}: {e}"))?;
        let mounted = sys.mounts(&mount_path).map_err(|e| e.to_string())?;
        if !mounted.iter().any(|m| m == &mount_path) {
            sys.mount_tmpfs(&mount_path, Some(size), 0o700)
                .map_err(|e| format!("mounting the VM seed tmpfs: {e}"))?;
        }
        let seed_dir = mount_dir.join("seed");
        std::fs::create_dir_all(&seed_dir)
            .map_err(|e| format!("creating {}: {e}", seed_dir.display()))?;
        write_file_mode(&seed_dir.join("meta-data"), meta.as_bytes(), 0o600)
            .map_err(|e| format!("writing meta-data: {e}"))?;
        write_file_mode(&seed_dir.join("user-data"), &user, 0o600)
            .map_err(|e| format!("writing user-data: {e}"))?;
        write_file_mode(&seed_dir.join("network-config"), net.as_bytes(), 0o600)
            .map_err(|e| format!("writing network-config: {e}"))?;

        let iso_path = mount_dir.join("seed.iso");
        let iso_str = iso_path
            .to_str()
            .ok_or("the VM seed ISO path is not UTF-8")?
            .to_owned();
        sys.makefs_iso(&iso_path, &seed_dir, "cidata")
            .map_err(|e| format!("building cloud-init seed ISO: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&iso_path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("setting permissions on {iso_str}: {e}"))?;
        }
        let _ = std::fs::remove_dir_all(&seed_dir);
        Ok(iso_str)
    })
    .await
}

fn vm_meta_data(
    instance_id: &str,
    hostname: &str,
    cloud_init: Option<&legion_api::service::VmCloudInit>,
) -> String {
    let mut out = format!("instance-id: {instance_id}\nlocal-hostname: {hostname}\n");
    if let Some(ci) = cloud_init {
        if !ci.ssh_authorized_keys.is_empty() {
            out.push_str("public-keys:\n");
            for key in &ci.ssh_authorized_keys {
                let quoted = serde_json::to_string(key).expect("string serialises");
                out.push_str(&format!("  - {quoted}\n"));
            }
        }
        if let Some(extra) = &ci.meta_data
            && !extra.is_empty()
        {
            out.push_str(extra);
            if !extra.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

fn vm_network_config(config: &legion_runtime::VmConfig) -> String {
    let mut out = String::from("version: 2\nethernets:\n  pod:\n    match: { name: \"*\" }\n");
    match &config.ip6 {
        Some(ip6) => out.push_str(&format!("    addresses: [{}, {ip6}/64]\n", config.ip)),
        None => out.push_str(&format!("    addresses: [{}]\n", config.ip)),
    }
    out.push_str(&format!("    gateway4: {}\n", config.gateway));
    if let Some(gw6) = &config.gateway6 {
        out.push_str(&format!("    gateway6: {gw6}\n"));
    }
    out.push_str(&format!(
        "    mtu: {}\n    nameservers: {{ addresses: [{}] }}\n",
        config.mtu, config.dns
    ));
    out
}

/// What the agent keeps of a container's restarts, to go on with after it
/// restarts itself: a pod's containers are counted each on its own.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Restarts {
    /// Restarts so far, for `maxAttempts`.
    pub attempts: u32,
    /// Its exit counted and its restart due.
    pub pending: bool,
    /// How it finished for good, once it has.
    pub done: Option<Done>,
}

/// How a container finished for good.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Done {
    /// Its exit code.
    pub code: i32,
    /// What happened, for the task's status.
    pub what: String,
    /// It failed: a code other than 0, or a run ended for it (a failed
    /// probe, a memory kill), whatever code that left.
    pub failed: bool,
}

/// Where a task's restarts are kept: beside its files, gone with them.
fn restarts_path(root: &Path, uid: &str) -> PathBuf {
    task_dir(root, uid).join("restarts.json")
}

/// Keeps a task's restarts, by container name.
pub(crate) fn save_restarts(
    root: &Path,
    uid: &str,
    restarts: &BTreeMap<String, Restarts>,
) -> std::io::Result<()> {
    let path = restarts_path(root, uid);
    std::fs::create_dir_all(task_dir(root, uid))?;
    let tmp = path.with_file_name(".restarts.json.new");
    std::fs::write(&tmp, serde_json::to_vec(restarts).expect("serialises"))?;
    std::fs::rename(&tmp, &path)
}

/// The restarts kept for a task; none if there are none, or they can't be
/// read.
pub(crate) fn load_restarts(root: &Path, uid: &str) -> BTreeMap<String, Restarts> {
    std::fs::read(restarts_path(root, uid))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Removes a task's files: unmounts its tmpfs and deletes the directory.
/// Its containers must be gone, or their mounts would keep the files busy.
pub(crate) fn release(sys: &dyn Sys, root: &Path, uid: &str) -> Result<(), String> {
    let dir = task_dir(root, uid);
    let Some(path) = dir.to_str() else {
        return Err("the files directory is not UTF-8".into());
    };
    if !dir.exists() {
        return Ok(());
    }
    // Deepest first, in case anything was mounted inside.
    let mut mounted = sys.mounts(path).map_err(|e| e.to_string())?;
    mounted.sort_by_key(|m| std::cmp::Reverse(m.len()));
    for m in mounted {
        sys.unmount(&m).map_err(|e| e.to_string())?;
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("removing {path}: {e}"))
}

/// Task uids that have a files directory.
pub(crate) fn present(root: &Path) -> Vec<String> {
    match std::fs::read_dir(root) {
        Ok(entries) => entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{PAGE, SLACK, hosts_text, same_path, tmpfs_size};

    #[test]
    fn a_tmpfs_holds_each_file_in_whole_pages() {
        // Many small files: their pages, not their bytes.
        let small = tmpfs_size(std::iter::repeat_n(10, 300));
        assert_eq!(small, 300 * PAGE + SLACK);
        assert_eq!(tmpfs_size([0].into_iter()), PAGE + SLACK);
        assert_eq!(
            tmpfs_size([PAGE as usize + 1].into_iter()),
            2 * PAGE + SLACK
        );
        assert_eq!(tmpfs_size(std::iter::empty()), SLACK);
    }

    #[test]
    fn paths_compare_by_parts() {
        for etc in ["/etc", "/etc/", "//etc", "/./etc/"] {
            assert!(same_path(etc, "/etc"), "{etc}");
        }
        assert!(!same_path("/etc2", "/etc"));
        assert!(!same_path("/etc/resolv.conf", "/etc"));
    }

    #[test]
    fn a_pods_hosts_name_its_containers_at_its_address_once_known() {
        let names = vec!["web-1-1".to_owned(), "shop_web-1-1_app".to_owned()];
        let before = hosts_text(&names, None);
        assert!(before.starts_with("127.0.0.1	localhost"), "{before}");
        assert!(!before.contains("web-1-1"), "no address yet: {before}");
        let after = hosts_text(&names, Some("10.200.0.7".parse().unwrap()));
        assert!(
            after.ends_with(
                "10.200.0.7	web-1-1 shop_web-1-1_app
"
            ),
            "{after}"
        );
    }

    #[tokio::test]
    async fn vm_seed_iso_is_staged_in_tmpfs_and_cleaned_up_on_release() {
        use legion_api::service::VmCloudInit;
        use legion_api::task::{TaskSpec, TaskStatus};
        use legion_api::{Kind, ObjectKey};
        use legion_runtime::VmConfig;
        use legion_sys::Sys;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let sys: Arc<dyn Sys> = Arc::new(legion_sys::FakeSys::new());
        let a = crate::control::Assignment {
            key: ObjectKey::new(Kind::Task, "shop", "vm-0"),
            uid: "task-uid-42".into(),
            spec: serde_json::from_value::<TaskSpec>(serde_json::json!({
                "node": "n1",
                "service": "vm",
                "serviceUid": "svc-1",
                "serviceGeneration": 1,
                "slot": 0,
                "stateful": true,
                "pod": { "containers": [] }
            }))
            .unwrap(),
            status: TaskStatus::default(),
            labels: Default::default(),
        };
        let cfg = VmConfig {
            cpus: 2,
            memory: 1 << 30,
            uefi: true,
            tap: "tap0".into(),
            ip: "10.200.0.10/24".into(),
            gateway: "10.200.0.1".into(),
            ip6: Some("fd00:10:200::a".into()),
            gateway6: Some("fd00:10:200::1".into()),
            mtu: 1500,
            dns: "10.200.0.1".into(),
            hostname: "vm-0".into(),
            disks: Vec::new(),
            seed_iso: None,
        };
        let ci = VmCloudInit {
            user_data: None,
            user_data_secret: Some("vm-init".into()),
            user_data_config: None,
            meta_data: Some("region: lab-1".into()),
            ssh_authorized_keys: vec!["ssh-ed25519 AAAA test@host".into()],
        };
        let iso = super::stage_vm_seed(
            &sys,
            dir.path(),
            &a,
            &cfg,
            Some(&ci),
            Some(b"#cloud-config\npackages: [vim]\n"),
        )
        .await
        .unwrap();

        let mount_path = super::task_dir(dir.path(), &a.uid).join("vm-seed");
        let mounts = sys.mounts(mount_path.to_str().unwrap()).unwrap();
        assert!(mounts.contains(&mount_path.to_str().unwrap().to_owned()));
        assert!(!mount_path.join("seed").exists());

        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&iso).unwrap()).unwrap();
        assert_eq!(manifest["label"], "cidata");
        let meta = manifest["files"]["meta-data"].as_str().unwrap();
        assert!(meta.contains("instance-id: task-uid-42"), "{meta}");
        assert!(meta.contains("local-hostname: vm-0"), "{meta}");
        assert!(meta.contains("public-keys:"), "{meta}");
        assert!(meta.contains("ssh-ed25519 AAAA test@host"), "{meta}");
        assert!(meta.contains("region: lab-1"), "{meta}");
        assert_eq!(
            manifest["files"]["user-data"].as_str().unwrap(),
            "#cloud-config\npackages: [vim]\n"
        );
        let net = manifest["files"]["network-config"].as_str().unwrap();
        assert!(
            net.contains("addresses: [10.200.0.10/24, fd00:10:200::a/64]"),
            "{net}"
        );
        assert!(net.contains("gateway4: 10.200.0.1"), "{net}");
        assert!(net.contains("gateway6: fd00:10:200::1"), "{net}");

        super::release(sys.as_ref(), dir.path(), &a.uid).unwrap();
        assert!(!super::task_dir(dir.path(), &a.uid).exists());
        assert!(sys.mounts(mount_path.to_str().unwrap()).unwrap().is_empty());
    }
}
