//! A VM pod on FreeBSD itself (DESIGN.md §6.8): a container with `vm`,
//! its image holding the guest's disk, booted with bhyve on the pod's
//! network. The guest is the bhyve spike's (`legion-net/tests/
//! bhyve-guest.sh`): this host's kernel and `/rescue`, configured from
//! the loader's `legion.*` variables, answering on 8080.
//!
//! It drives a real daemon, so it is ignored by default and run on a
//! disposable host as root, with `vmm` loadable and `LEGION_CLUSTER_LAB`
//! naming a directory for the lab of `tests/common` (this host alone).

mod common;

use std::io::Write;

use common::{Lab, text, wait};
use sha2::{Digest, Sha256};

fn digest(b: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(b))
}

/// An OCI archive of one image, `name`, whose one layer holds `disk` as
/// `/disk.img`.
fn archive(disk: &[u8], name: &str, out: &std::path::Path) {
    let mut layer = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_ustar();
    h.set_mode(0o644);
    h.set_size(disk.len() as u64);
    layer.append_data(&mut h, "disk.img", disk).unwrap();
    let layer = layer.into_inner().unwrap();
    let config = serde_json::to_vec(&serde_json::json!({
        "architecture": "amd64", "os": "freebsd",
        "config": {},
        "rootfs": { "type": "layers", "diff_ids": [digest(&layer)] },
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": { "mediaType": "application/vnd.oci.image.config.v1+json",
                    "digest": digest(&config), "size": config.len() },
        "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar",
                     "digest": digest(&layer), "size": layer.len() }],
    }))
    .unwrap();
    let index = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "manifests": [{ "mediaType": "application/vnd.oci.image.manifest.v1+json",
                        "digest": digest(&manifest), "size": manifest.len(),
                        "annotations": { "org.opencontainers.image.ref.name": name } }],
    }))
    .unwrap();
    let mut a = tar::Builder::new(std::fs::File::create(out).unwrap());
    let mut add = |path: &str, data: &[u8]| {
        let mut h = tar::Header::new_ustar();
        h.set_mode(0o644);
        h.set_size(data.len() as u64);
        a.append_data(&mut h, path, data).unwrap();
    };
    add("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#);
    add("index.json", &index);
    for blob in [&layer, &config, &manifest] {
        let d = digest(blob);
        add(&format!("blobs/sha256/{}", &d["sha256:".len()..]), blob);
    }
    a.finish().unwrap();
}

const IMAGE: &str = "localhost/vm/guest:1";

const APP: &str = r#"
apiVersion: legion/v1
kind: Service
metadata: { name: guest, namespace: default }
spec:
  replicas: 1
  pod:
    containers:
      - name: guest
        image: localhost/vm/guest:1
        pullPolicy: never
        vm: { cpus: 1, memory: 256Mi }
        probes:
          readiness: { tcp: { port: 8080 }, period: 2s }
"#;

fn build_guest_archive(lab: &Lab) -> std::path::PathBuf {
    let disk = lab.dir.join("guest.img");
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../legion-net/tests/bhyve-guest.sh"
    );
    let out = std::process::Command::new("/bin/sh")
        .args([script, disk.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let tar = lab.dir.join("guest.tar");
    archive(&std::fs::read(&disk).unwrap(), IMAGE, &tar);
    tar
}

fn wait_ready_vm_task(lab: &Lab, skip_name: Option<&str>) -> serde_json::Value {
    let task = || {
        lab.list("tasks", "default").into_iter().find(|t| {
            t["status"]["state"] == "running"
                && t["status"]["ready"] == true
                && skip_name.is_none_or(|old| t["metadata"]["name"].as_str() != Some(old))
        })
    };
    let started = std::time::Instant::now();
    while task().is_none() {
        if started.elapsed().as_secs() > 300 {
            eprintln!(
                "=== tasks\n{:#}",
                serde_json::Value::from(lab.list("tasks", "default"))
            );
            let sh = |c: &str| {
                let out = std::process::Command::new("sh")
                    .args(["-c", c])
                    .output()
                    .unwrap();
                eprintln!("=== {c}\n{}{}", text(&out.stdout), text(&out.stderr));
            };
            sh("ls /dev/vmm; ps axww | grep -E '[b]hyve|[t]ap'; ifconfig -l");
            for t in lab.list("tasks", "default") {
                if let Some(n) = t["metadata"]["name"].as_str()
                    && let Some(out) = lab.legion_within(20, &["logs", n, "-n", "default"])
                {
                    eprintln!("=== logs {n}\n{}{}", text(&out.stdout), text(&out.stderr));
                }
            }
            let log = std::fs::read_to_string(lab.dir.join("daemon.log")).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(80).collect();
            eprintln!(
                "=== daemon.log\n{}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            );
            panic!("timed out waiting for the VM task running and ready");
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    eprintln!("ready in {:.1} s", started.elapsed().as_secs_f64());
    task().unwrap()
}

#[test]
#[ignore = "needs root, ZFS, bhyve (vmm) on FreeBSD; see the module docs"]
fn a_vm_pod_boots_and_serves() {
    let mut lab = Lab::local();
    let step = |what: &str| eprintln!("--- {what}");

    step("the guest's disk, as an image");
    let tar = build_guest_archive(&lab);

    step("a manager on this host, the image loaded");
    lab.start_host(&[]);
    lab.ok(&["init"]);
    lab.load_image(tar.to_str().unwrap());
    let file = lab.dir.join("guest.yaml");
    let mut f = std::fs::File::create(&file).unwrap();
    f.write_all(APP.as_bytes()).unwrap();
    // A VM's bhyve runs on the host, outside any jail: refused until the
    // cluster admin allows the namespace VMs.
    let refused = lab.legion(&["apply", "-f", file.to_str().unwrap()], &[]);
    assert!(
        !refused.status.success() && text(&refused.stderr).contains("virtual machines (vm"),
        "{}",
        text(&refused.stderr)
    );
    let allow = lab.dir.join("allow-vm.yaml");
    std::fs::write(
        &allow,
        "apiVersion: legion/v1
kind: Namespace
metadata: { name: default }
spec: { security: { allow: [vm] } }
",
    )
    .unwrap();
    lab.ok(&["apply", "-f", allow.to_str().unwrap()]);
    lab.ok(&["apply", "-f", file.to_str().unwrap()]);

    step("the guest boots with the pod's address, and answers there");
    let t = wait_ready_vm_task(&lab, None);
    let ip = t["status"]["ip"].as_str().unwrap().to_owned();
    let name = t["metadata"]["name"].as_str().unwrap().to_owned();
    // The guest answers one connection at a time, its readiness probe's
    // among them: a call between two may find no listener.
    let mut answer = String::new();
    for _ in 0..10 {
        let out = std::process::Command::new("nc")
            .args(["-N", "-w", "5", &ip, "8080"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        answer = text(&out.stdout).trim().to_owned();
        if !answer.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    assert_eq!(answer, "from-the-guest");
    let logs = lab.ok(&["logs", &name, "-n", "default"]);
    assert!(
        logs.contains(&format!("legion-guest: up {ip}")),
        "its console, as its log: {logs}"
    );

    step("removed, the VM is destroyed");
    lab.ok(&["delete", "service", "guest", "-n", "default"]);
    wait("no VM left", 120, || {
        let out = std::process::Command::new("sh")
            .args(["-c", "ls /dev/vmm 2>/dev/null | grep -c '^legion-' || true"])
            .output()
            .unwrap();
        text(&out.stdout).trim() == "0"
    });
}

const APP_ZVOL: &str = r#"
apiVersion: legion/v1
kind: Namespace
metadata: { name: default }
spec: { security: { allow: [vm] } }
---
apiVersion: legion/v1
kind: Secret
metadata: { name: vm-userdata, namespace: default }
spec:
  text: |
    #cloud-config
    hostname: vm-zvol-lab
---
apiVersion: legion/v1
kind: Volume
metadata: { name: vmdisk, namespace: default }
spec:
  driver: zfs
  volumeMode: block
  size: 64Mi
  sparse: true
---
apiVersion: legion/v1
kind: Service
metadata: { name: guest-zvol, namespace: default }
spec:
  replicas: 1
  pod:
    stopGracePeriod: 5s
    volumes:
      - name: data
        volume: { name: vmdisk }
    containers:
      - name: guest
        image: localhost/vm/guest:1
        pullPolicy: never
        vm:
          cpus: 1
          memory: 256Mi
          disks:
            - volume: data
              driver: virtio-blk
              serial: DATA1
          cloudInit:
            userDataSecret: vm-userdata
            sshAuthorizedKeys:
              - "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestLabKey lab@legion"
        probes:
          readiness: { tcp: { port: 8080 }, period: 2s }
"#;

#[test]
#[ignore = "needs root, ZFS, bhyve (vmm) on FreeBSD; see the module docs"]
fn a_vm_pod_keeps_its_zvol_and_cloud_init_across_restart_and_snapshot() {
    let mut lab = Lab::local();
    let step = |what: &str| eprintln!("--- {what}");

    step("the guest's disk, as an image");
    let tar = build_guest_archive(&lab);

    step("a manager on this host, block Volume + Secret + VM Service applied");
    lab.start_host(&[]);
    lab.ok(&["init"]);
    lab.load_image(tar.to_str().unwrap());
    let file = lab.dir.join("guest-zvol.yaml");
    std::fs::write(&file, APP_ZVOL).unwrap();
    lab.ok(&["apply", "-f", file.to_str().unwrap()]);

    let vol_table = lab.ok(&["list", "volume", "-n", "default"]);
    assert!(
        vol_table.contains("vmdisk") && vol_table.contains("block (thin)"),
        "expected block (thin) mode in volume table:\n{vol_table}"
    );

    step("first boot mounts cloud-init seed ISO and writes marker to zvol (/dev/vtbd1)");
    let t1 = wait_ready_vm_task(&lab, None);
    let name1 = t1["metadata"]["name"].as_str().unwrap().to_owned();
    wait("guest logs show cidata and zvol write", 60, || {
        let logs = lab.ok(&["logs", &name1, "-n", "default"]);
        logs.contains("legion-guest: cidata user-data=#cloud-config")
            && logs.contains("legion-guest: disk-wrote legion-zvol-persisted-v1")
    });

    step("snapshot and clone the block zvol while preserving block/sparse metadata");
    lab.ok(&["volume", "snapshot", "vmdisk", "snap1", "-n", "default"]);
    lab.ok(&[
        "volume",
        "clone",
        "vmdisk@snap1",
        "vmdisk-clone",
        "-n",
        "default",
    ]);
    let clone_json: serde_json::Value = serde_json::from_str(&lab.ok(&[
        "get",
        "volume",
        "vmdisk-clone",
        "-n",
        "default",
        "-o",
        "json",
    ]))
    .unwrap();
    assert_eq!(clone_json["spec"]["volumeMode"], "block", "{clone_json}");
    assert_eq!(clone_json["spec"]["sparse"], true, "{clone_json}");

    step("restart VM and verify marker persists on /dev/vtbd1");
    lab.ok(&["restart", "guest-zvol", "-n", "default"]);
    let t2 = wait_ready_vm_task(&lab, Some(&name1));
    let name2 = t2["metadata"]["name"].as_str().unwrap().to_owned();
    wait("restarted guest reads persisted zvol marker", 60, || {
        let logs = lab.ok(&["logs", &name2, "-n", "default"]);
        logs.contains("legion-guest: disk-read legion-zvol-persisted-v1")
            && logs.contains("legion-guest: cidata user-data=#cloud-config")
    });

    step("removed, the VM is destroyed cleanly");
    lab.ok(&["delete", "service", "guest-zvol", "-n", "default"]);
    wait("no VM left", 120, || {
        let out = std::process::Command::new("sh")
            .args(["-c", "ls /dev/vmm 2>/dev/null | grep -c '^legion-' || true"])
            .output()
            .unwrap();
        text(&out.stdout).trim() == "0"
    });
}
