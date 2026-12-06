//! Runs the real binary: a daemon plus CLI commands against it.

use std::net::TcpListener;
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const LEGION: &str = env!("CARGO_BIN_EXE_legion");

struct Daemon {
    child: Child,
    server: String,
    _dir: tempfile::TempDir,
}

impl Daemon {
    /// Kills the daemon, as a crash would, and hands back its data
    /// directory.
    fn kill(mut self) -> tempfile::TempDir {
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::mem::replace(&mut self._dir, tempfile::tempdir().unwrap())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A free port; the race with other processes is acceptable in tests.
fn free_addr() -> String {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    format!("127.0.0.1:{port}")
}

fn start_daemon() -> Daemon {
    // Another test may take the free port before the daemon listens on it;
    // the daemon then exits, and another port is tried.
    for _ in 0..5 {
        let mut daemon = spawn_daemon(tempfile::tempdir().unwrap(), free_addr());
        match up(&mut daemon) {
            Ok(()) => return daemon,
            Err((true, _)) => continue,
            Err((false, log)) => panic!("daemon did not come up:\n{log}"),
        }
    }
    panic!("daemon exited on five ports");
}

fn start_daemon_in(dir: tempfile::TempDir, server: String) -> Daemon {
    let mut daemon = spawn_daemon(dir, server);
    wait_up(&mut daemon);
    daemon
}

/// Starts a daemon without waiting for it to answer.
fn spawn_daemon(dir: tempfile::TempDir, server: String) -> Daemon {
    // Appended to across restarts, and shown if the daemon does not come up.
    let log_path = dir.path().join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .unwrap();
    let child = Command::new(LEGION)
        .args(["daemon", "--no-agent", "--listen", &server, "--data-dir"])
        .arg(dir.path())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    Daemon {
        child,
        server,
        _dir: dir,
    }
}

/// Waits for the daemon to answer; shows its log if it does not.
fn wait_up(daemon: &mut Daemon) {
    if let Err((_, log)) = up(daemon) {
        panic!("daemon did not come up:\n{log}");
    }
}

/// Waits for the daemon to answer. Otherwise the tail of its log, and
/// whether it exited rather than staying silent.
fn up(daemon: &mut Daemon) -> Result<(), (bool, String)> {
    let tail = |daemon: &Daemon| {
        let log = std::fs::read_to_string(daemon._dir.path().join("daemon.log"));
        let log = log.unwrap_or_default();
        let tail: Vec<&str> = log.lines().rev().take(30).collect();
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    };
    // Generous: the first start of a freshly built binary can be slow (on
    // Windows, while it is scanned).
    let deadline = Instant::now() + Duration::from_secs(60);
    while !legion(daemon, &["status"]).status.success() {
        if daemon.child.try_wait().unwrap().is_some() {
            return Err((true, tail(daemon)));
        }
        if Instant::now() >= deadline {
            return Err((false, tail(daemon)));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn legion(d: &Daemon, args: &[&str]) -> Output {
    Command::new(LEGION)
        .arg("--server")
        .arg(&d.server)
        .arg("--identity")
        .arg(d._dir.path().join("admin.pem"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs a command that must succeed and returns its stdout.
fn ok(d: &Daemon, args: &[&str]) -> String {
    let out = legion(d, args);
    assert!(
        out.status.success(),
        "legion {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn daemon_and_cli() {
    let d = start_daemon();
    assert!(ok(&d, &["status"]).contains("none (run `legion init`)"));
    assert!(ok(&d, &["init"]).contains("cluster initialized"));
    assert!(ok(&d, &["status"]).contains("Leader"));

    let manifest = d._dir.path().join("app.yaml");
    std::fs::write(
        &manifest,
        r#"
apiVersion: legion/v1
kind: Service
metadata:
  name: web
  namespace: shop
  labels: { app: web, tier: front }
spec:
  replicas: 3
  pod:
    containers: [{ name: web, image: localhost/web:1 }]
---
apiVersion: legion/v1
kind: Service
metadata: { name: db, namespace: shop, labels: { app: db } }
spec: { pod: { containers: [{ name: db, image: postgres:17 }] } }
---
"#,
    )
    .unwrap();
    let applied = ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);
    assert!(applied.contains("Service/shop/web created"), "{applied}");
    assert!(applied.contains("Service/shop/db created"), "{applied}");
    let again = ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);
    assert_eq!(again.matches("unchanged").count(), 2, "{again}");

    // `diff` is silent and succeeds when nothing would change...
    assert_eq!(ok(&d, &["diff", "-f", manifest.to_str().unwrap()]), "");
    // ...and shows the change and exits 1 otherwise.
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("replicas: 3", "replicas: 4")).unwrap();
    let diff = legion(&d, &["diff", "-f", manifest.to_str().unwrap()]);
    assert_eq!(diff.status.code(), Some(1));
    let diff = String::from_utf8_lossy(&diff.stdout);
    assert!(diff.contains("--- live Service/shop/web"), "{diff}");
    assert!(
        diff.contains(
            "-  replicas: 3
+  replicas: 4"
        ),
        "{diff}"
    );
    assert!(!diff.contains("Service/shop/db"), "{diff}");
    std::fs::write(&manifest, &text).unwrap();

    let table = ok(&d, &["list", "services", "-n", "shop"]);
    assert!(table.starts_with("NAMESPACE"), "{table}");
    assert_eq!(table.lines().count(), 3, "{table}");
    let selected = ok(&d, &["list", "svc", "-A", "-l", "tier=front"]);
    assert!(
        selected.contains("web") && !selected.contains("db"),
        "{selected}"
    );
    // A list of one is still a list, in JSON; a get is the object.
    let one: serde_json::Value = serde_json::from_str(&ok(
        &d,
        &["list", "svc", "-A", "-l", "tier=front", "-o", "json"],
    ))
    .unwrap();
    assert_eq!(one.as_array().map(Vec::len), Some(1), "{one}");
    assert_eq!(one[0]["metadata"]["name"], "web", "{one}");
    let got: serde_json::Value = serde_json::from_str(&ok(
        &d,
        &["get", "service", "web", "-n", "shop", "-o", "json"],
    ))
    .unwrap();
    assert_eq!(got["metadata"]["name"], "web", "{got}");

    let yaml = ok(&d, &["get", "service", "web", "-n", "shop"]);
    assert!(yaml.contains("replicas: 3"), "{yaml}");
    assert!(yaml.contains("generation: 1"), "{yaml}");

    // A new image starts an update (no agent: it never finishes), which
    // `rollback` undoes.
    let rolled = legion(&d, &["rollback", "web", "-n", "shop"]);
    assert!(
        String::from_utf8_lossy(&rolled.stderr).contains("no update to roll back"),
        "{rolled:?}"
    );
    std::fs::write(&manifest, text.replace("web:1", "web:2")).unwrap();
    ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);
    let updating = || ok(&d, &["list", "services", "-n", "shop"]).contains("updating");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !updating() {
        assert!(std::time::Instant::now() < deadline, "no update");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(ok(&d, &["rollback", "web", "-n", "shop"]).contains("rolling back"));
    let yaml = ok(&d, &["get", "service", "web", "-n", "shop"]);
    assert!(yaml.contains("image: localhost/web:1"), "{yaml}");
    let rolling = || ok(&d, &["list", "services", "-n", "shop"]).contains("rolling-back");
    while !rolling() {
        assert!(std::time::Instant::now() < deadline, "no rollback");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(&manifest, &text).unwrap();

    ok(&d, &["delete", "service", "web", "-n", "shop"]);
    let missing = legion(&d, &["get", "service", "web", "-n", "shop"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not found"));

    let bad = legion(&d, &["list", "pods"]);
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown kind"));
}

#[test]
fn compose_stacks() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let dir = d._dir.path();
    std::fs::write(dir.join("pw.txt"), "s3cret").unwrap();
    let compose = dir.join("compose.yaml");
    let app = r#"
services:
  web:
    image: nginx:1.27
    ports: ["8080:80"]
    depends_on: [db]
    deploy: { replicas: 2 }
  db:
    image: postgres:17
    secrets: [db_pw]
    volumes: ["data:/var/lib/postgresql/data"]
volumes:
  data: {}
secrets:
  db_pw: { file: pw.txt }
"#;
    std::fs::write(&compose, app).unwrap();
    let file = compose.to_str().unwrap();

    // Something Legion cannot honour: a warning, or a refusal with --strict.
    let strict = legion(&d, &["stack", "deploy", "shop", "-c", file, "--strict"]);
    assert!(!strict.status.success());
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(
        stderr.contains("warning: services.web.depends_on"),
        "{stderr}"
    );
    assert!(
        !ok(&d, &["list", "services", "-n", "shop"]).contains("web"),
        "nothing deployed"
    );

    let deployed = ok(&d, &["stack", "deploy", "shop", "-c", file]);
    for line in [
        "Namespace/shop created",
        "Volume/shop/data created",
        "Secret/shop/db-pw created",
        "Service/shop/db created",
        "Service/shop/web created",
    ] {
        assert!(deployed.contains(line), "{line}\n{deployed}");
    }
    let yaml = ok(&d, &["get", "service", "web", "-n", "shop"]);
    assert!(yaml.contains("legion.stack: shop"), "{yaml}");
    assert!(yaml.contains("publishedPort: 8080"), "{yaml}");
    let again = ok(&d, &["stack", "deploy", "shop", "-c", file]);
    // The namespace is left alone once it exists.
    assert_eq!(again.matches("unchanged").count(), 4, "{again}");

    let converted = ok(&d, &["stack", "convert", "shop", "-c", file, "-n", "other"]);
    assert_eq!(converted.matches("kind: Service").count(), 2, "{converted}");
    assert!(converted.contains("namespace: other"), "{converted}");

    // Without db, --prune removes it, and its secret, which the file no
    // longer has; the volume keeps its data.
    let web_only = app.replace("    depends_on: [db]\n", "");
    let web_only = &web_only[..web_only.find("  db:").unwrap()];
    std::fs::write(&compose, web_only).unwrap();
    let pruned = ok(&d, &["stack", "deploy", "shop", "-c", file, "--prune"]);
    assert!(pruned.contains("Service/shop/db deleted"), "{pruned}");
    assert!(pruned.contains("Secret/shop/db-pw deleted"), "{pruned}");
    assert!(!pruned.contains("Volume/shop/data deleted"), "{pruned}");
    let services = ok(&d, &["list", "services", "-n", "shop"]);
    assert!(
        services.contains("web") && !services.contains(" db "),
        "{services}"
    );

    // rm takes the services and secrets; volumes keep their data.
    let removed = ok(&d, &["stack", "rm", "shop"]);
    assert!(removed.contains("Service/shop/web deleted"), "{removed}");
    assert!(ok(&d, &["list", "volumes", "-n", "shop"]).contains("data"));
    assert!(!legion(&d, &["stack", "rm", "shop"]).status.success());
}

#[test]
fn a_second_manager_joins() {
    let first = start_daemon();
    ok(&first, &["init"]);
    let token = ok(&first, &["join-token", "manager"]).trim().to_owned();
    assert!(token.starts_with("LGN-1-"), "{token}");

    // The new node joins from an empty data directory, then starts.
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let out = Command::new(LEGION)
        .args([
            "join",
            &token,
            "--manager",
            &first.server,
            "--advertise",
            &addr,
        ])
        .args(["--node-name", "m2", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("joined as manager m2"));
    // Joining again into the same directory is refused.
    let again = Command::new(LEGION)
        .args(["join", &token, "--manager", &first.server, "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!again.status.success());

    let second = start_daemon_in(dir, addr);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = ok(&second, &["status"]);
        if status.matches("voter").count() >= 2 && !status.contains("learner") {
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(200));
    }
    // The second manager's own admin credentials work against the first.
    let manifest = second._dir.path().join("ns.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1\nkind: Namespace\nmetadata: { name: shop }\n",
    )
    .unwrap();
    ok(&second, &["apply", "-f", manifest.to_str().unwrap()]);
    assert!(ok(&first, &["get", "namespace", "shop"]).contains("name: shop"));
}

/// Runs a command with another identity.
fn legion_as(d: &Daemon, identity: &std::path::Path, args: &[&str]) -> Output {
    Command::new(LEGION)
        .arg("--server")
        .arg(&d.server)
        .arg("--identity")
        .arg(identity)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn users_get_their_roles() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let dir = d._dir.path();
    let pem = dir.join("alice.pem");
    let pem_arg = pem.to_str().unwrap();
    let made = ok(
        &d,
        &[
            "user", "create", "alice", "--role", "edit", "-n", "shop", "-o", pem_arg,
        ],
    );
    assert!(made.contains("user alice's credentials"), "{made}");
    assert!(made.contains("RoleBinding/shop/alice created"), "{made}");
    // Never overwritten.
    let again = legion(&d, &["user", "create", "alice", "-o", pem_arg]);
    assert!(!again.status.success());
    // Credentials that can't be written take their binding back.
    let nowhere = dir.join("missing").join("bob.pem");
    let failed = legion(
        &d,
        &[
            "user",
            "create",
            "bob",
            "--role",
            "view",
            "-n",
            "shop",
            "-o",
            nowhere.to_str().unwrap(),
        ],
    );
    assert!(!failed.status.success());
    let binding = legion(&d, &["get", "rolebinding", "bob", "-n", "shop"]);
    assert!(!binding.status.success(), "the binding stayed");
    // And one that was there before is put back as it was, labels too.
    let labelled = dir.join("alice-binding.yaml");
    std::fs::write(
        &labelled,
        "apiVersion: legion/v1\nkind: RoleBinding\n\
         metadata: { name: alice, namespace: shop, labels: { team: payments } }\n\
         spec: { user: alice, role: edit }\n",
    )
    .unwrap();
    ok(&d, &["apply", "-f", labelled.to_str().unwrap()]);
    let kept = ok(&d, &["get", "rolebinding", "alice", "-n", "shop"]);
    assert!(kept.contains("team: payments"), "{kept}");
    let failed = legion(
        &d,
        &[
            "user",
            "create",
            "alice",
            "--role",
            "admin",
            "-n",
            "shop",
            "-o",
            nowhere.to_str().unwrap(),
        ],
    );
    assert!(!failed.status.success());
    let back = ok(&d, &["get", "rolebinding", "alice", "-n", "shop"]);
    assert!(back.contains("role: edit"), "{back}");
    assert!(back.contains("team: payments"), "{back}");
    assert!(kept.contains("role: edit"), "{kept}");
    // A new role for a bound user keeps the binding's labels.
    let second = dir.join("alice-admin.pem");
    ok(
        &d,
        &[
            "user",
            "create",
            "alice",
            "--role",
            "admin",
            "-n",
            "shop",
            "-o",
            second.to_str().unwrap(),
        ],
    );
    let rebound = ok(&d, &["get", "rolebinding", "alice", "-n", "shop"]);
    assert!(rebound.contains("role: admin"), "{rebound}");
    assert!(rebound.contains("team: payments"), "{rebound}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&pem).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let manifest = dir.join("web.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1\nkind: Service\nmetadata: { name: web, namespace: shop }\n\
         spec: { pod: { containers: [{ name: web, image: \"web:1\" }] } }\n",
    )
    .unwrap();
    let applied = legion_as(&d, &pem, &["apply", "-f", manifest.to_str().unwrap()]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let listed = legion_as(&d, &pem, &["list", "services", "-n", "shop"]);
    assert!(String::from_utf8_lossy(&listed.stdout).contains("web"));
    // A stack too, though the user may not create its namespace.
    let compose = dir.join("compose.yaml");
    std::fs::write(&compose, "services:\n  api:\n    image: api:1\n").unwrap();
    let deployed = legion_as(
        &d,
        &pem,
        &["stack", "deploy", "shop", "-c", compose.to_str().unwrap()],
    );
    let stdout = String::from_utf8_lossy(&deployed.stdout);
    assert!(
        deployed.status.success(),
        "{}",
        String::from_utf8_lossy(&deployed.stderr)
    );
    assert!(stdout.contains("Service/shop/api created"), "{stdout}");
    // Elsewhere, and on the cluster itself, nothing.
    for args in [
        &["list", "services", "-n", "default"][..],
        &["list", "nodes"],
        &["join-token", "worker"],
        &["user", "create", "mallory", "-o", "unused.pem"],
    ] {
        let out = legion_as(&d, &pem, args);
        assert!(!out.status.success(), "{args:?} was allowed");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("user alice"), "{args:?}: {stderr}");
    }
}

/// `legion restore` in `dir`.
fn restore(dir: &std::path::Path, file: Option<&std::path::Path>) -> Output {
    let mut cmd = Command::new(LEGION);
    cmd.arg("restore").arg("--data-dir").arg(dir);
    if let Some(file) = file {
        cmd.arg(file);
    }
    cmd.output().unwrap()
}

fn namespace(d: &Daemon, name: &str) {
    let manifest = d._dir.path().join(format!("{name}.yaml"));
    std::fs::write(
        &manifest,
        format!("apiVersion: legion/v1\nkind: Namespace\nmetadata: {{ name: {name} }}\n"),
    )
    .unwrap();
    ok(d, &["apply", "-f", manifest.to_str().unwrap()]);
}

fn voters(d: &Daemon) -> usize {
    ok(d, &["status"]).matches("voter").count()
}

#[test]
fn a_manager_is_rebuilt_on_a_new_disk_from_its_backup_and_keys() {
    let first = start_daemon();
    ok(&first, &["init"]);
    namespace(&first, "kept");
    let backups = tempfile::tempdir().unwrap();
    let file = backups.path().join("backup.json");
    ok(&first, &["backup", "-o", file.to_str().unwrap()]);
    let server = first.server.clone();
    let lost = first.kill();

    // The disk is lost; what was kept apart of it is the keys: the
    // manager's `pki`, its `node-id` and the admins' credentials.
    let new = tempfile::tempdir().unwrap();
    copy_dir(&lost.path().join("pki"), &new.path().join("pki"));
    for f in ["node-id", "admin.pem"] {
        std::fs::copy(lost.path().join(f), new.path().join(f)).unwrap();
    }
    drop(lost);
    let out = restore(new.path(), Some(&file));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = start_daemon_in(new, server);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !legion(&first, &["get", "namespace", "kept"])
        .status
        .success()
    {
        assert!(
            Instant::now() < deadline,
            "the rebuilt manager does not serve"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(voters(&first), 1);
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).unwrap();
        }
    }
}

#[test]
fn a_manager_is_restored_from_a_backup_and_from_its_own_store() {
    let first = start_daemon();
    ok(&first, &["init"]);
    let token = ok(&first, &["join-token", "manager"]).trim().to_owned();
    namespace(&first, "kept");
    let backups = tempfile::tempdir().unwrap();
    let file = backups.path().join("backup.json");
    let out = ok(&first, &["backup", "-o", file.to_str().unwrap()]);
    assert!(out.contains("backed up"), "{out}");
    namespace(&first, "lost");

    let busy = restore(first._dir.path(), Some(&file));
    assert!(!busy.status.success(), "restored under a running daemon");
    assert!(
        String::from_utf8_lossy(&busy.stderr).contains("stop the daemon"),
        "{}",
        String::from_utf8_lossy(&busy.stderr)
    );
    let server = first.server.clone();
    let dir = first.kill();
    let out = restore(dir.path(), Some(&file));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = start_daemon_in(dir, server);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !legion(&first, &["get", "namespace", "kept"])
        .status
        .success()
    {
        assert!(
            Instant::now() < deadline,
            "the restored manager does not serve"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        !legion(&first, &["get", "namespace", "lost"])
            .status
            .success()
    );
    assert_eq!(voters(&first), 1);

    // The backed-up token lets a manager join the restored cluster.
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let out = Command::new(LEGION)
        .args([
            "join",
            &token,
            "--manager",
            &first.server,
            "--advertise",
            &addr,
        ])
        .args(["--node-name", "m2", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let second = start_daemon_in(dir, addr);
    let deadline = Instant::now() + Duration::from_secs(30);
    while voters(&first) < 2 {
        assert!(Instant::now() < deadline, "{}", ok(&first, &["status"]));
        std::thread::sleep(Duration::from_millis(200));
    }
    namespace(&second, "joined");

    // The second manager is lost: the first restarts the cluster from its
    // own store, with everything written so far.
    drop(second);
    let server = first.server.clone();
    let dir = first.kill();
    let out = restore(dir.path(), None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = start_daemon_in(dir, server);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !legion(&first, &["get", "namespace", "joined"])
        .status
        .success()
    {
        assert!(
            Instant::now() < deadline,
            "the restarted manager does not serve"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(voters(&first), 1);
    let kept = std::fs::read_dir(first._dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("store.redb.")
        })
        .count();
    assert_eq!(kept, 2, "both old stores kept");
}

/// `node drain --wait` follows the drain (PLAN.md, phase 5): a node never
/// heard from blocks it, so the wait times out with 2 and says why; a
/// drain cancelled meanwhile ends the wait with 1.
#[test]
fn a_drain_is_waited_for() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let manifest = d._dir.path().join("node.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1
kind: Node
metadata: { name: n2 }
spec: {}
",
    )
    .unwrap();
    ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);

    let out = legion(
        &d,
        &[
            "node",
            "drain",
            "n2",
            "--wait",
            "--timeout",
            "8",
            "-o",
            "json",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let last: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(last["node"], "n2", "{last}");
    assert_eq!(last["phase"], "blocked", "{last}");
    assert_eq!(last["reason"], "unreachable", "{last}");

    let waiting = Command::new(LEGION)
        .arg("--server")
        .arg(&d.server)
        .arg("--identity")
        .arg(d._dir.path().join("admin.pem"))
        .args(["node", "drain", "n2", "--wait"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    ok(&d, &["node", "activate", "n2"]);
    let out = waiting.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no longer draining"), "{err}");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("n2 blocked (unreachable)"), "{said}");
}

/// Joins another manager to `first`'s cluster and starts it, as voter.
fn join_manager(first: &Daemon, name: &str) -> Daemon {
    let token = ok(first, &["join-token", "manager"]).trim().to_owned();
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let out = Command::new(LEGION)
        .args(["join", &token, "--manager", &first.server, "--advertise"])
        .arg(&addr)
        .args(["--node-name", name, "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    start_daemon_in(dir, addr)
}

/// A drain waiter asking through a follower rides out the leader's loss:
/// it keeps asking through the election, and hears the new leader.
#[test]
fn a_drain_waiter_survives_the_leaders_loss() {
    let first = start_daemon();
    ok(&first, &["init"]);
    let mut managers = vec![first];
    for name in ["m2", "m3"] {
        let m = join_manager(&managers[0], name);
        managers.push(m);
    }
    let voters = |d: &Daemon| ok(d, &["status"]).matches("voter").count();
    let deadline = Instant::now() + Duration::from_secs(60);
    while voters(&managers[0]) < 3 {
        assert!(
            Instant::now() < deadline,
            "{}",
            ok(&managers[0], &["status"])
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let leads = |d: &Daemon| ok(d, &["status"]).contains("state:    Leader");
    let deadline = Instant::now() + Duration::from_secs(30);
    let leader = loop {
        if let Some(i) = managers.iter().position(&leads) {
            break i;
        }
        assert!(Instant::now() < deadline, "no leader");
        std::thread::sleep(Duration::from_millis(200));
    };
    let (asked, other) = match leader {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    };

    let manifest = managers[asked]._dir.path().join("node.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1
kind: Node
metadata: { name: n2 }
spec: {}
",
    )
    .unwrap();
    ok(
        &managers[asked],
        &["apply", "-f", manifest.to_str().unwrap()],
    );
    let waiting = Command::new(LEGION)
        .arg("--server")
        .arg(&managers[asked].server)
        .arg("--identity")
        .arg(managers[asked]._dir.path().join("admin.pem"))
        .args(["node", "drain", "n2", "--wait"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The node never came up: blocked, as the first leader wrote.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ok(&managers[asked], &["get", "node", "n2", "-o", "json"]).contains("unreachable") {
        assert!(Instant::now() < deadline, "no drain status");
        std::thread::sleep(Duration::from_millis(200));
    }

    // The leader goes; the waiter keeps asking while the others elect.
    let gone = managers.remove(leader);
    drop(gone);
    let (asked, other) = (
        asked - usize::from(asked > leader),
        other - usize::from(other > leader),
    );
    std::thread::sleep(Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !legion(&managers[other], &["node", "activate", "n2"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "no new leader");
        std::thread::sleep(Duration::from_millis(500));
    }
    let out = waiting.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no longer draining"), "{err}");
    // And the new leader took the drain status away.
    let deadline = Instant::now() + Duration::from_secs(30);
    while ok(&managers[asked], &["get", "node", "n2", "-o", "json"]).contains("\"drain\"") {
        assert!(Instant::now() < deadline, "drain status kept");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_volume_is_asked_to_move() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let manifest = d._dir.path().join("vol.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1\nkind: Volume\nmetadata: { name: cache }\nspec: { size: 1Gi }\n",
    )
    .unwrap();
    ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);
    let out = ok(&d, &["volume", "move", "cache", "n2"]);
    assert!(out.contains("moves to n2"), "{out}");
    let out = ok(&d, &["volume", "move", "cache", "n2"]);
    assert!(out.contains("already"), "{out}");
    let got = ok(&d, &["get", "volume", "cache"]);
    assert!(
        got.contains("node: n2") && got.contains("size: 1Gi"),
        "{got}"
    );
    let bad = legion(&d, &["volume", "move", "cache", "Not_A_Node"]);
    assert!(!bad.status.success());
}

#[test]
fn the_daemon_seals_its_store() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let manifest = d._dir.path().join("secret.yaml");
    std::fs::write(
        &manifest,
        "apiVersion: legion/v1\nkind: Secret\nmetadata: { name: db }\nspec: { text: correct-horse-battery }\n",
    )
    .unwrap();
    ok(&d, &["apply", "-f", manifest.to_str().unwrap()]);
    assert!(d._dir.path().join("pki/store.key").exists());
    let dir = d.kill();
    let store = std::fs::read(dir.path().join("store.redb")).unwrap();
    // The text, and its base64 as the Secret's spec holds it.
    for needle in ["correct-horse-battery", "Y29ycmVjdC1ob3JzZS1iYXR0ZXJ5"] {
        assert!(
            !store.windows(needle.len()).any(|w| w == needle.as_bytes()),
            "{needle} in the store"
        );
    }
}

/// `legion unlock` against `d` with `key` on stdin.
fn unlock(d: &Daemon, key: &str) -> Output {
    use std::io::Write;
    let mut child = Command::new(LEGION)
        .args(["--server", &d.server, "unlock"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{key}").unwrap();
    child.wait_with_output().unwrap()
}

/// Waits until the daemon's private keys are sealed, or all in the clear.
fn wait_sealed(d: &Daemon, sealed: bool) {
    let pki = d._dir.path().join("pki");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let done = ["ca.key", "node.key", "store.key"].iter().all(|f| {
            pki.join(format!("{f}.sealed")).exists() == sealed && pki.join(f).exists() != sealed
        });
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "keys not sealed={sealed}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Waits for a locked daemon to listen, and checks a wrong key fails.
fn refuses(d: &Daemon, key: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let out = unlock(d, key);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "unlocked with {key}");
        if err.contains("does not unlock") {
            return;
        }
        assert!(Instant::now() < deadline, "{err}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn autolock_seals_the_keys_and_a_restart_waits_for_the_unlock_key() {
    let d = start_daemon();
    ok(&d, &["init"]);
    namespace(&d, "kept");
    assert!(ok(&d, &["autolock", "show"]).contains("autolock is off"));
    let key = ok(&d, &["autolock", "enable"]).trim().to_owned();
    assert!(key.starts_with("LGN-UNLOCK-"), "{key}");
    assert_eq!(ok(&d, &["autolock", "enable"]).trim(), key, "kept");
    assert_eq!(ok(&d, &["autolock", "show"]).trim(), key);
    wait_sealed(&d, true);

    // Restarted, it serves nothing but Unlock until given the key.
    let server = d.server.clone();
    let dir = d.kill();
    let mut d = spawn_daemon(dir, server);
    let wrong = format!("LGN-UNLOCK-{}", "A".repeat(43));
    refuses(&d, &wrong);
    assert!(!legion(&d, &["status"]).status.success(), "locked");
    let out = unlock(&d, &key);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_up(&mut d);
    assert!(ok(&d, &["get", "namespace", "kept"]).contains("name: kept"));

    // Rotated, the old key no longer opens it.
    let rotated = ok(&d, &["autolock", "rotate"]).trim().to_owned();
    assert_ne!(rotated, key);
    let sealed_at = std::fs::read(d._dir.path().join("pki/store.key.sealed")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while std::fs::read(d._dir.path().join("pki/store.key.sealed")).unwrap() == sealed_at {
        assert!(Instant::now() < deadline, "not resealed");
        std::thread::sleep(Duration::from_millis(200));
    }
    let server = d.server.clone();
    let dir = d.kill();
    let mut d = spawn_daemon(dir, server);
    refuses(&d, &key);
    assert!(unlock(&d, &rotated).status.success());
    wait_up(&mut d);

    // Disabled, the keys are in the clear again and a restart needs none.
    assert!(ok(&d, &["autolock", "disable"]).contains("autolock is off"));
    wait_sealed(&d, false);
    let server = d.server.clone();
    let dir = d.kill();
    let d = start_daemon_in(dir, server);
    assert!(ok(&d, &["get", "namespace", "kept"]).contains("name: kept"));
}

#[test]
fn a_restore_seals_the_keys_as_its_backup_says() {
    let d = start_daemon();
    ok(&d, &["init"]);
    let backups = tempfile::tempdir().unwrap();
    let file = backups.path().join("backup.json");
    ok(&d, &["backup", "-o", file.to_str().unwrap()]);
    let key = ok(&d, &["autolock", "enable"]).trim().to_owned();
    wait_sealed(&d, true);
    let key_file = backups.path().join("unlock");
    std::fs::write(&key_file, &key).unwrap();

    // Taken with autolock off: restored, a restart needs no key.
    let server = d.server.clone();
    let dir = d.kill();
    let out = Command::new(LEGION)
        .arg("restore")
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--unlock-key-file")
        .arg(&key_file)
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.path().join("pki/store.key.sealed").exists());
    let d = start_daemon_in(dir, server);
    assert!(ok(&d, &["autolock", "show"]).contains("autolock is off"));
}

#[test]
fn every_manager_seals_its_keys_once_autolock_is_on() {
    let first = start_daemon();
    ok(&first, &["init"]);
    let token = ok(&first, &["join-token", "manager"]).trim().to_owned();
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let out = Command::new(LEGION)
        .args([
            "join",
            &token,
            "--manager",
            &first.server,
            "--advertise",
            &addr,
        ])
        .args(["--node-name", "m2", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let second = start_daemon_in(dir, addr);
    let deadline = Instant::now() + Duration::from_secs(30);
    while voters(&first) < 2 {
        assert!(Instant::now() < deadline, "{}", ok(&first, &["status"]));
        std::thread::sleep(Duration::from_millis(200));
    }
    // Enabled through the second, which forwards to the leader.
    let key = ok(&second, &["autolock", "enable"]).trim().to_owned();
    wait_sealed(&first, true);
    wait_sealed(&second, true);
    assert_eq!(ok(&first, &["autolock", "show"]).trim(), key);
}

/// `legion audit` lists what was changed and refused, newest last, and
/// narrows it by actor, action or namespace (PLAN.md phase 7).
#[test]
fn the_audit_trail_lists_changes_and_narrows() {
    let d = start_daemon();
    ok(&d, &["init"]);
    namespace(&d, "kept");
    let events = || -> Vec<serde_json::Value> {
        let out = ok(&d, &["audit", "--action", "apply", "-o", "json"]);
        serde_json::from_str(&out).unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let listed = events();
        if !listed.is_empty() {
            break listed;
        }
        assert!(Instant::now() < deadline, "no audit events");
        std::thread::sleep(Duration::from_millis(200));
    };
    let e = &listed[0];
    assert_eq!(e["action"], "apply");
    assert_eq!(e["target"]["kind"], "Namespace");
    assert_eq!(e["target"]["name"], "kept");
    assert_eq!(e["result"], "ok");
    assert_eq!(e["actor"]["kind"], "admin");
    let none = ok(&d, &["audit", "--actor", "nobody", "-o", "json"]);
    assert_eq!(none.trim(), "[]");
    let table = ok(&d, &["audit", "--since", "1h"]);
    assert!(table.contains("Namespace/kept"), "{table}");
}

/// End-to-end GitOps through the real daemon and CLI: reconcile from a live
/// bare Git repo over HTTP, detect and heal out-of-band drift on sync,
/// suspend/resume, update on commit 2, and prune removed manifests.
#[test]
fn gitops_reconciles_heals_drift_and_prunes_via_cli() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Legion Test")
            .env("GIT_AUTHOR_EMAIL", "test@legion.local")
            .env("GIT_COMMITTER_NAME", "Legion Test")
            .env("GIT_COMMITTER_EMAIL", "test@legion.local")
            .output()
            .expect("git must be installed");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let repo_dir = tempfile::tempdir().unwrap();
    let bare = repo_dir.path().join("app.git");
    let work = repo_dir.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(&work, &["init", "-b", "main"]);
    git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::create_dir_all(work.join("deploy")).unwrap();
    std::fs::write(
        work.join("deploy/01-cfg.yaml"),
        "apiVersion: legion/v1\nkind: Config\nmetadata:\n  name: greeting\nspec:\n  text: hello-v1\n",
    )
    .unwrap();
    std::fs::write(
        work.join("deploy/02-extra.yaml"),
        "apiVersion: legion/v1\nkind: Config\nmetadata:\n  name: extra\nspec:\n  text: remove-me\n",
    )
    .unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "v1"]);
    git(&work, &["push", "-u", "origin", "main"]);
    git(&bare, &["update-server-info"]);

    // Minimal single-threaded HTTP/1.0 server serving `bare` under `/app.git/...`.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let bare_bg = bare.clone();
    let srv = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut req_line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    if reader.read_line(&mut req_line).is_ok() {
                        let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                        let rel = path.strip_prefix("/app.git/").unwrap_or("");
                        let rel = rel.split('?').next().unwrap_or("");
                        let file_path = bare_bg.join(rel);
                        if !rel.contains("..")
                            && file_path.is_file()
                            && let Ok(bytes) = std::fs::read(&file_path)
                        {
                            let hdr = format!(
                                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
                                bytes.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(&bytes);
                            continue;
                        }
                        let _ = stream
                            .write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let d = start_daemon();
    ok(&d, &["init"]);
    namespace(&d, "gitops");

    let repo_yaml = format!(
        "apiVersion: legion/v1\nkind: GitRepo\nmetadata:\n  name: demo\n  namespace: gitops\nspec:\n  url: http://{addr}/app.git\n  ref: main\n  path: deploy\n  intervalSeconds: 300\n  prune: true\n"
    );
    let manifest_file = repo_dir.path().join("gitrepo.yaml");
    std::fs::write(&manifest_file, &repo_yaml).unwrap();
    ok(&d, &["apply", "-f", manifest_file.to_str().unwrap()]);

    // Trigger sync and wait for completion.
    let sync1 = ok(&d, &["gitrepo", "sync", "demo", "-n", "gitops", "--wait"]);
    assert!(sync1.contains("synced"), "{sync1}");

    let table = ok(&d, &["list", "gitrepo", "-n", "gitops"]);
    assert!(
        table.contains("demo") && table.contains("synced"),
        "{table}"
    );

    let status_out = ok(&d, &["gitrepo", "status", "demo", "-n", "gitops", "--diff"]);
    assert!(
        status_out.contains("greeting") && status_out.contains("extra"),
        "{status_out}"
    );

    // Out-of-band drift on `greeting`: overwrite it manually, then sync to self-heal.
    let drift_file = repo_dir.path().join("drift.yaml");
    std::fs::write(
        &drift_file,
        "apiVersion: legion/v1\nkind: Config\nmetadata:\n  name: greeting\n  namespace: gitops\n  labels:\n    legion.gitops: demo\nspec:\n  text: drifted\n",
    )
    .unwrap();
    ok(&d, &["apply", "-f", drift_file.to_str().unwrap()]);
    let healed = ok(&d, &["gitrepo", "sync", "demo", "-n", "gitops", "--wait"]);
    assert!(healed.contains("synced"), "{healed}");
    let cfg_json: serde_json::Value = serde_json::from_str(&ok(
        &d,
        &["get", "config", "greeting", "-n", "gitops", "-o", "json"],
    ))
    .unwrap();
    let decoded = serde_json::from_value::<legion_api::data::DataSpec>(cfg_json["spec"].clone())
        .unwrap()
        .bytes()
        .unwrap();
    assert_eq!(decoded, b"hello-v1", "drift must be self-healed");

    // Suspend and resume via CLI.
    let susp = ok(&d, &["gitrepo", "suspend", "demo", "-n", "gitops"]);
    assert!(susp.contains("suspended"), "{susp}");
    let res = ok(&d, &["gitrepo", "resume", "demo", "-n", "gitops"]);
    assert!(res.contains("resumed"), "{res}");

    // Commit 2: update greeting to hello-v2 and delete extra -> pruned!
    std::fs::remove_file(work.join("deploy/02-extra.yaml")).unwrap();
    std::fs::write(
        work.join("deploy/01-cfg.yaml"),
        "apiVersion: legion/v1\nkind: Config\nmetadata:\n  name: greeting\nspec:\n  text: hello-v2\n",
    )
    .unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-m", "v2"]);
    git(&work, &["push", "origin", "main"]);
    git(&bare, &["update-server-info"]);

    let sync2 = ok(&d, &["gitrepo", "sync", "demo", "-n", "gitops", "--wait"]);
    assert!(
        sync2.contains("synced") && sync2.contains("1 managed"),
        "{sync2}"
    );
    let cfg2_json: serde_json::Value = serde_json::from_str(&ok(
        &d,
        &["get", "config", "greeting", "-n", "gitops", "-o", "json"],
    ))
    .unwrap();
    let decoded2 = serde_json::from_value::<legion_api::data::DataSpec>(cfg2_json["spec"].clone())
        .unwrap()
        .bytes()
        .unwrap();
    assert_eq!(decoded2, b"hello-v2");
    let extra_out = legion(&d, &["get", "config", "extra", "-n", "gitops"]);
    assert!(!extra_out.status.success(), "extra must have been pruned");

    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();
}

#[test]
fn weighted_route_applies_renders_table_and_rejects_invalid_controls() {
    let d = start_daemon();
    ok(&d, &["init"]);

    let dir = tempfile::tempdir().unwrap();
    let route_file = dir.path().join("route.yaml");
    std::fs::write(
        &route_file,
        "apiVersion: legion/v1
kind: Route
metadata:
  name: api
  namespace: default
spec:
  host: api.example.org
  path: /api
  stripPrefix: true
  backends:
    - service: api-v1
      weight: 90
    - service: api-v2
      port: 8080
      weight: 10
  matches:
    - headers:
        x-canary: \"true\"
      service: api-v2
  rateLimit:
    requestsPerSecond: 100
    burst: 200
    by: clientIp
  headers:
    responseSet:
      X-Frame-Options: DENY
  cors:
    allowOrigins:
      - https://app.example.org
",
    )
    .unwrap();

    ok(&d, &["apply", "-f", route_file.to_str().unwrap()]);
    let table = ok(&d, &["list", "route", "-n", "default"]);
    assert!(
        table.contains("BACKENDS") && table.contains("CONTROLS"),
        "{table}"
    );
    assert!(
        table.contains("api-v1 (90%), api-v2:8080 (10%)")
            && table.contains("matches(1)")
            && table.contains("stripPrefix")
            && table.contains("rate 100/s")
            && table.contains("cors")
            && table.contains("headers"),
        "{table}"
    );

    // Invalid: both stripPrefix and rewritePath must be refused by admission.
    let bad_file = dir.path().join("bad-route.yaml");
    std::fs::write(
        &bad_file,
        "apiVersion: legion/v1
kind: Route
metadata:
  name: bad
  namespace: default
spec:
  host: bad.example.org
  path: /api
  service: api-v1
  stripPrefix: true
  rewritePath: /v2
",
    )
    .unwrap();
    let bad_out = legion(&d, &["apply", "-f", bad_file.to_str().unwrap()]);
    assert!(
        !bad_out.status.success(),
        "expected admission to reject stripPrefix + rewritePath"
    );
}
