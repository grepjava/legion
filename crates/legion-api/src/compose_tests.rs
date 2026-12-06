use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use super::*;
use crate::Kind;
use crate::service::ServiceSpec;

const APP: &str = r#"
version: "3.8"
x-common: &common
  restart: always
services:
  web:
    <<: *common
    image: "nginx:${TAG:-1.27}"
    command: nginx -g "daemon off;"
    environment:
      - DB_HOST=db
      - HOME_DIR=$$HOME
    ports: ["8080:80", "127.0.0.1:5353:53/udp"]
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost"]
      interval: 10s
      retries: 2
    secrets: [db_password]
    configs: [{ source: nginx_conf, target: /etc/nginx/nginx.conf }]
    depends_on: [db]
    cap_add: [NET_RAW, SYS_ADMIN]
    cap_drop: [ALL]
    deploy:
      replicas: 3
      update_config: { parallelism: 1, delay: 10s, order: start-first, failure_action: rollback }
      restart_policy: { condition: on-failure, max_attempts: 3 }
      resources: { limits: { cpus: "0.5", memory: 512M }, reservations: { memory: 128M } }
      placement: { constraints: ["node.role == worker"] }
      labels: { tier: front }
  db:
    image: postgres:17
    volumes: ["db_data:/var/lib/postgresql/data", "./init.sql:/init.sql:ro"]
    tmpfs: /run
    env_file: db.env
    environment: { POSTGRES_PASSWORD_FILE: /run/secrets/db_password }
    secrets: [{ source: db_password, target: pw }]
    healthcheck: { test: pg_isready }
    x-legion: { placement: { tolerations: [{ key: dedicated }] }, pod: { imagePullSecrets: [registry-login] } }
volumes:
  db_data: {}
  shared: { external: true }
secrets:
  db_password: { file: ./db_password.txt }
configs:
  nginx_conf: { file: ./nginx.conf }
networks:
  front: {}
"#;

#[test]
fn pull_policies() {
    let stack = convert_with(
        r#"
services:
  held: { image: "app:1", pull_policy: never }
  fresh: { image: "app:1", pull_policy: always }
  built: { image: "app:1", pull_policy: build }
"#,
        &[],
    )
    .unwrap();
    let policy = |name: &str| spec(&stack, name).pod.containers[0].pull_policy;
    assert_eq!(policy("held"), crate::image::PullPolicy::Never);
    assert_eq!(policy("fresh"), crate::image::PullPolicy::Resolve);
    assert_eq!(policy("built"), crate::image::PullPolicy::Resolve);
    let warnings = stack.warnings.join("\n");
    assert!(
        warnings.contains("services.built.pull_policy: build not supported"),
        "{warnings}"
    );
    assert!(!warnings.contains("services.fresh"), "{warnings}");
}

fn convert_with(yaml: &str, env: &[(&str, &str)]) -> Result<Stack, String> {
    let env: BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    let lookup = move |k: &str| env.get(k).cloned();
    let read = |path: &str| -> Result<Vec<u8>, String> {
        match path {
            "./db_password.txt" => Ok(b"s3cret\n".to_vec()),
            "./nginx.conf" => Ok(b"events {}\n".to_vec()),
            "db.env" => Ok(b"# comment\nPGDATA=/var/lib/postgresql/data\n".to_vec()),
            p => Err(format!("{p}: no such file")),
        }
    };
    convert(
        yaml,
        "shop",
        "shop",
        &Inputs {
            env: &lookup,
            read: &read,
        },
    )
}

fn spec(stack: &Stack, name: &str) -> ServiceSpec {
    let o = stack
        .objects
        .iter()
        .find(|o| o.kind == Kind::Service && o.metadata.name == name)
        .unwrap();
    crate::parse(&o.spec).unwrap()
}

#[test]
fn converts_a_stack() {
    let stack = convert_with(APP, &[]).unwrap();
    let keys: Vec<String> = stack.objects.iter().map(|o| o.key().to_string()).collect();
    assert_eq!(
        keys,
        [
            "Volume/shop/db-data",
            "Secret/shop/db-password",
            "Config/shop/nginx-conf",
            "Service/shop/db",
            "Service/shop/web",
        ]
    );
    assert!(
        stack
            .objects
            .iter()
            .all(|o| o.metadata.labels[LABEL_STACK] == "shop")
    );
    assert_eq!(stack.objects[1].spec["data"], STANDARD.encode("s3cret\n"));

    let web = spec(&stack, "web");
    assert_eq!(web.replicas, Some(3));
    let c = &web.pod.containers[0];
    assert_eq!(c.image, "nginx:1.27");
    assert_eq!(c.args, ["nginx", "-g", "daemon off;"]);
    let env: Vec<(&str, &str)> = c
        .env
        .iter()
        .map(|e| (e.name.as_str(), e.value.as_deref().unwrap()))
        .collect();
    assert_eq!(env, [("DB_HOST", "db"), ("HOME_DIR", "$HOME")]);
    let ports = &web.endpoint.as_ref().unwrap().ports;
    assert_eq!(ports.len(), 2);
    assert_eq!((ports[0].port, ports[0].published_port), (80, Some(8080)));
    assert_eq!((ports[1].port, ports[1].published_port), (53, Some(5353)));
    assert_eq!(ports[1].protocol, crate::service::Protocol::Udp);
    assert_eq!(c.secrets[0].name, "db-password");
    assert_eq!(
        c.secrets[0].target.as_deref(),
        Some("/run/secrets/db_password")
    );
    assert_eq!(
        c.configs[0].target.as_deref(),
        Some("/etc/nginx/nginx.conf")
    );
    let probe = c.probes.liveness.as_ref().unwrap();
    assert_eq!(
        probe.exec.as_ref().unwrap().command,
        ["curl", "-f", "http://localhost"]
    );
    assert_eq!((probe.period.0, probe.failure_threshold), (10_000, 2));
    assert_eq!(c.probes.readiness, c.probes.liveness);
    assert_eq!(c.resources.limits.cpu.unwrap().0, 500);
    assert_eq!(c.resources.limits.memory.unwrap().0, 512 << 20);
    assert_eq!(c.resources.requests.memory.unwrap().0, 128 << 20);
    assert_eq!(web.update.order, crate::service::UpdateOrder::StartFirst);
    assert_eq!(
        web.update.failure_action,
        crate::service::FailureAction::Rollback
    );
    assert_eq!(web.pod.restart_policy.max_attempts, 3);
    assert_eq!(web.placement.constraints, ["node.role == worker"]);
    assert_eq!(
        c.security.allow,
        [crate::security::Allow::RawSockets].into()
    );
    assert_eq!(stack.objects[4].metadata.labels["tier"], "front");

    let db = spec(&stack, "db");
    let c = &db.pod.containers[0];
    let mounts: Vec<(&str, &str)> = c
        .volume_mounts
        .iter()
        .map(|m| (m.name.as_str(), m.path.as_str()))
        .collect();
    assert_eq!(
        mounts,
        [("tmpfs-0", "/run"), ("db-data", "/var/lib/postgresql/data")]
    );
    assert!(db.pod.volumes[0].tmpfs.is_some());
    assert_eq!(db.pod.volumes[1].volume.as_ref().unwrap().name, "db-data");
    assert!(c.env.iter().any(|e| e.name == "PGDATA"));
    assert_eq!(c.secrets[0].target.as_deref(), Some("/run/secrets/pw"));
    assert_eq!(
        c.probes
            .liveness
            .as_ref()
            .unwrap()
            .exec
            .as_ref()
            .unwrap()
            .command,
        ["/bin/sh", "-c", "pg_isready"]
    );
    assert_eq!(db.placement.tolerations[0].key, "dedicated");
    assert_eq!(db.pod.image_pull_secrets, ["registry-login"]);
    assert_eq!(db.pod.containers.len(), 1, "merged into the pod");

    let warnings = stack.warnings.join("\n");
    for expected in [
        "volumes.db_data: named db-data in Legion",
        "services.web.restart: ignored",
        "services.web.depends_on: ignored",
        "services.web.cap_add: SYS_ADMIN: not supported, ignored",
        "services.web.ports[1]: the host address is ignored",
        "services.db.volumes[1]: bind mounts of host paths are not supported",
        "networks: not separated yet",
    ] {
        assert!(warnings.contains(expected), "{expected}\n{warnings}");
    }
}

#[test]
fn interpolation() {
    let stack = convert_with(APP, &[("TAG", "1.28")]).unwrap();
    assert_eq!(spec(&stack, "web").pod.containers[0].image, "nginx:1.28");
    let stack = convert_with("services: { a: { image: \"a:${MISSING}x\" } }", &[]).unwrap();
    assert_eq!(spec(&stack, "a").pod.containers[0].image, "a:x");
    assert!(stack.warnings[0].contains("$MISSING is not set"));
    let err = convert_with("services: { a: { image: \"${IMG:?set IMG}\" } }", &[]);
    assert_eq!(err.unwrap_err(), "services.a.image: IMG: set IMG");
    let stack = convert_with(
        "services: { a: { image: \"b${E-x}:${E:-c}\" } }",
        &[("E", "")],
    )
    .unwrap();
    assert_eq!(spec(&stack, "a").pod.containers[0].image, "b:c");
}

/// What a template asks for: each variable once, in the order the file
/// names it, with the default any use gives; `$$` is no variable.
#[test]
fn the_variables_read_are_listed() {
    let stack = convert_with(
        "services: { a: { image: \"${IMG:-a:1}\", command: [\"$$HOME\", \"$PORT\", \"${IMG}\", \"${TAG?tag}\", \"${R-}\"] } }",
        &[("TAG", "1")],
    )
    .unwrap();
    let got: Vec<_> = stack
        .variables
        .iter()
        .map(|v| (v.name.as_str(), v.default.as_deref(), v.required))
        .collect();
    assert_eq!(
        got,
        [
            ("IMG", Some("a:1"), false),
            ("PORT", None, false),
            ("TAG", None, true),
            ("R", Some(""), false),
        ]
    );
}

#[test]
fn errors_name_the_place() {
    for (yaml, error) in [
        (
            "services: { a: { build: . } }",
            "services.a.image: required",
        ),
        (
            "services: { a: { image: a, volumes: [\"data:/d\"] } }",
            "services.a.volumes[0]: volume data is not declared under volumes",
        ),
        (
            "services: { a: { image: a, ports: [\"8000-8001:80\"] } }",
            "port ranges are not supported",
        ),
        (
            "services: { a: { image: a, deploy: { placement: { constraints: [\"node.id == x\"] } } } }",
            "Service/shop/a:",
        ),
        ("volumes: {}", "services: the compose file has none"),
        (
            "services: { a: { image: a } }
volumes: { app_data: {}, app-data: {} }",
            "another entry is also named app-data",
        ),
        (
            "services: { a: { image: a } }
secrets: { db_pw: { content: x }, db-pw: { content: y } }",
            "another entry is also named db-pw",
        ),
    ] {
        let err = convert_with(yaml, &[]).unwrap_err();
        assert!(err.contains(error), "{yaml}: {err}");
    }
}

#[test]
fn helpers() {
    assert_eq!(
        words(&json!("sh -c 'echo \"hi there\"' a\\ b"), "").unwrap(),
        ["sh", "-c", "echo \"hi there\"", "a b"]
    );
    assert_eq!(
        docker_bytes(&json!("1g"), "").unwrap(),
        (1u64 << 30).to_string()
    );
    assert_eq!(docker_bytes(&json!("100kb"), "").unwrap(), "102400");
    assert_eq!(docker_bytes(&json!("100KiB"), "").unwrap(), "102400");
    assert_eq!(
        docker_bytes(&json!("2 mib"), "").unwrap(),
        (2u64 << 20).to_string()
    );
    assert_eq!(docker_bytes(&json!(2048), "").unwrap(), "2048");
    assert!(docker_bytes(&json!("1x"), "").is_err());
}

#[test]
fn tmpfs_names_miss_named_volumes() {
    let stack = convert_with(
        "services:
  a:
    image: a
    tmpfs: /run
    volumes: [\"tmpfs-0:/data\"]
volumes:
  tmpfs-0: {}
",
        &[],
    )
    .unwrap();
    let a = spec(&stack, "a");
    let mounts: Vec<_> = a.pod.containers[0]
        .volume_mounts
        .iter()
        .map(|m| (m.name.as_str(), m.path.as_str()))
        .collect();
    assert_eq!(mounts, [("tmpfs-1", "/run"), ("tmpfs-0", "/data")]);
    let data = a.pod.volumes.iter().find(|v| v.name == "tmpfs-0").unwrap();
    assert!(data.volume.is_some(), "{:?}", a.pod.volumes);
}

#[test]
fn x_legion_merges_named_entries_and_volume_fields() {
    let stack = convert_with(
        "services:
  a:
    image: a
    ports: [\"8080:80\", \"8081:80\"]
    x-legion: { pod: { containers: [{ name: a, workingDir: /srv }] } }
volumes:
  shared:
    x-legion: { driver: nfs, nfs: { server: files, path: /export } }
",
        &[],
    )
    .unwrap();
    let a = spec(&stack, "a");
    // Merged into the converted container, not replacing it.
    assert_eq!(a.pod.containers.len(), 1);
    assert_eq!(a.pod.containers[0].image, "a");
    assert_eq!(a.pod.containers[0].working_dir.as_deref(), Some("/srv"));
    // Two published ports on one target: the second VIP port is its own.
    let ports = &a.endpoint.as_ref().unwrap().ports;
    let ports: Vec<_> = ports.iter().map(|p| (p.port, p.published_port)).collect();
    assert_eq!(ports, [(80, Some(8080)), (8081, Some(8081))]);
    let v = stack
        .objects
        .iter()
        .find(|o| o.kind == Kind::Volume)
        .unwrap();
    let v: crate::volume::VolumeSpec = crate::parse(&v.spec).unwrap();
    assert_eq!(v.driver, crate::volume::VolumeDriver::Nfs);
    assert_eq!(v.nfs.unwrap().server, "files");
}

#[test]
fn x_legion_replaces_the_variant_it_sets() {
    let stack = convert_with(
        r#"services:
  a:
    image: a
    healthcheck: { test: ["CMD", "true"] }
    environment: { X: one }
    volumes: ["data:/data"]
    x-legion:
      pod:
        containers:
          - name: a
            env: [{ name: X, secret: x }]
            probes: { liveness: { http: { port: 80 } } }
        volumes: [{ name: data, tmpfs: {} }]
volumes:
  data: {}
"#,
        &[],
    )
    .unwrap();
    let a = spec(&stack, "a");
    let c = &a.pod.containers[0];
    let x = c.env.iter().find(|e| e.name == "X").unwrap();
    assert_eq!((x.value.as_deref(), x.secret.as_deref()), (None, Some("x")));
    let live = c.probes.liveness.as_ref().unwrap();
    assert!(live.http.is_some() && live.exec.is_none(), "{live:?}");
    let data = a.pod.volumes.iter().find(|v| v.name == "data").unwrap();
    assert!(data.tmpfs.is_some() && data.volume.is_none(), "{data:?}");
}

#[test]
fn ports_on_one_target_keep_their_own_vip_ports() {
    let ports = |ports: &str| {
        let stack = convert_with(
            &format!(
                "services:
  a:
    image: a
    ports: {ports}
"
            ),
            &[],
        )?;
        let a = spec(&stack, "a");
        Ok::<_, String>(
            a.endpoint
                .unwrap()
                .ports
                .iter()
                .map(|p| (p.port, p.published_port))
                .collect::<Vec<_>>(),
        )
    };
    // `80` beside `8080:80` adds nothing.
    assert_eq!(ports("[\"8080:80\", \"80\"]").unwrap(), [(80, Some(8080))]);
    assert_eq!(ports("[\"80\", \"8080:80\"]").unwrap(), [(80, Some(8080))]);
    assert_eq!(ports("[\"80\", \"80:80\"]").unwrap(), [(80, Some(80))]);
    // One published on its target keeps it, in either order.
    assert_eq!(
        ports("[\"8080:80\", \"80:80\"]").unwrap(),
        [(80, Some(80)), (8080, Some(8080))]
    );
    assert_eq!(
        ports("[\"80:80\", \"8080:80\"]").unwrap(),
        [(80, Some(80)), (8080, Some(8080))]
    );
    assert_eq!(
        ports("[\"80\", \"8080:80\", \"8081:80\"]").unwrap(),
        [(80, Some(8080)), (8081, Some(8081))]
    );
    // `8081` keeps its own VIP port; `8081:80` can't have it.
    let e = ports("[\"8080:80\", \"8081:80\", \"8081\"]").unwrap_err();
    assert!(e.contains("ports[1]: the service's port 8081/tcp"), "{e}");
    assert_eq!(
        ports("[\"8080:80\", \"8082:80\", \"8081\"]").unwrap(),
        [(80, Some(8080)), (8081, None), (8082, Some(8082))]
    );
}

#[test]
fn external_names_are_not_made_too() {
    let e = convert_with(
        "services:
  a: { image: a }
volumes:
  db_data: { external: true }
  db-data: {}
",
        &[],
    )
    .unwrap_err();
    assert!(e.contains("another entry is also named db-data"), "{e}");
    // Two external ones may name one Volume.
    assert!(
        convert_with(
            "services:
  a: { image: a }
volumes:
  x: { external: true, name: shared }
  y: { external: true, name: shared }
",
            &[],
        )
        .is_ok()
    );
}

#[test]
fn read_only_tmpfs_mounts_stay_read_only() {
    let stack = convert_with(
        "services:
  a:
    image: a
    volumes: [{ type: tmpfs, target: /cache, read_only: true }]
",
        &[],
    )
    .unwrap();
    let a = spec(&stack, "a");
    assert!(a.pod.containers[0].volume_mounts[0].read_only);
}

/// The keys `converts_a_stack` does not use, each as docs/COMPOSE.md says
/// it is converted.
#[test]
fn the_rest_of_the_matrix() {
    let stack = convert_with(
        r#"services:
  a:
    image: a
    entrypoint: ["/bin/sh", "-c"]
    command: "echo hi"
    working_dir: /srv
    user: "www:www"
    expose: ["9000", "9001/udp"]
    ports:
      - { target: 80, published: 8080, protocol: tcp, mode: host }
    stop_grace_period: 20s
    healthcheck: { test: ["CMD-SHELL", "test -f /ok"], timeout: 2s }
    privileged: true
    devices: ["/dev/tun0"]
    network_mode: host
    deploy:
      mode: global
      endpoint_mode: dnsrr
      placement: { preferences: [{ spread: node.labels.zone }] }
      resources: { limits: { pids: 50 } }
      rollback_config: { parallelism: 2 }
  b:
    image: b
    healthcheck: { test: "pg_isready -q" }
    secrets: [token]
    configs: [motd]
secrets:
  token: { environment: TOKEN }
configs:
  motd: { content: hello }
"#,
        &[("TOKEN", "t0ken")],
    )
    .unwrap();
    let a = spec(&stack, "a");
    let c = &a.pod.containers[0];
    assert_eq!(c.command, ["/bin/sh", "-c"], "entrypoint");
    assert_eq!(c.args, ["echo", "hi"], "command");
    assert_eq!(c.working_dir.as_deref(), Some("/srv"));
    assert_eq!(c.user.as_deref(), Some("www:www"));
    let ports: Vec<(u16, crate::service::Protocol)> = c
        .ports
        .iter()
        .map(|p| (p.container_port, p.protocol))
        .collect();
    assert!(
        ports.contains(&(9000, crate::service::Protocol::Tcp))
            && ports.contains(&(9001, crate::service::Protocol::Udp)),
        "{ports:?}"
    );
    let endpoint = a.endpoint.as_ref().unwrap();
    assert_eq!(endpoint.mode, crate::service::EndpointMode::Dnsrr);
    let p = &endpoint.ports[0];
    assert_eq!((p.port, p.published_port), (80, Some(8080)));
    assert_eq!(p.publish, crate::service::Publish::Host);
    assert_eq!(a.pod.stop_grace_period.0, 20_000);
    let probe = c.probes.liveness.as_ref().unwrap();
    assert_eq!(
        probe.exec.as_ref().unwrap().command,
        ["/bin/sh", "-c", "test -f /ok"]
    );
    assert_eq!(probe.timeout.0, 2_000);
    assert_eq!(a.mode, crate::service::ServiceMode::Global);
    assert_eq!(a.placement.preferences.len(), 1);
    assert_eq!(c.resources.limits.maxproc, Some(50));

    let b = spec(&stack, "b");
    let probe = b.pod.containers[0].probes.liveness.as_ref().unwrap();
    assert_eq!(
        probe.exec.as_ref().unwrap().command,
        ["/bin/sh", "-c", "pg_isready -q"]
    );
    assert_eq!(
        (probe.period.0, probe.timeout.0),
        (30_000, 30_000),
        "Docker's defaults"
    );
    assert_eq!(
        b.pod.containers[0].configs[0].target.as_deref(),
        Some("/motd"),
        "Swarm's default target"
    );
    let token = stack
        .objects
        .iter()
        .find(|o| o.kind == Kind::Secret)
        .unwrap();
    assert_eq!(token.spec["data"], STANDARD.encode("t0ken"));

    let warnings = stack.warnings.join("\n");
    for expected in [
        "services.a.privileged: not supported",
        "services.a.devices: not supported",
        "services.a.network_mode: not supported",
        "services.a.deploy.rollback_config: not supported, ignored",
    ] {
        assert!(warnings.contains(expected), "{expected}\n{warnings}");
    }
}

#[test]
fn freebsd_jail_annotations_become_what_a_container_is_allowed() {
    let yaml = r#"
services:
  db:
    image: ghcr.io/daemonless/postgres:latest
    annotations:
      org.freebsd.jail.allow.sysvipc: "true"
      org.freebsd.jail.allow.raw_sockets: "false"
      org.freebsd.jail.allow.mount: "true"
      io.podman.unrelated: "x"
  ping:
    image: ghcr.io/daemonless/uptime-kuma:latest
    cap_add: [NET_RAW]
    annotations: ["org.freebsd.jail.allow.raw_sockets=true", "org.freebsd.jail.allow.mlock=1"]
"#;
    let stack = convert_with(yaml, &[]).unwrap();
    let allowed = |name: &str| spec(&stack, name).pod.containers[0].security.allow.clone();
    assert_eq!(allowed("db"), [crate::security::Allow::Sysvipc].into());
    assert_eq!(
        allowed("ping"),
        [
            crate::security::Allow::RawSockets,
            crate::security::Allow::Mlock
        ]
        .into()
    );
    assert!(
        stack
            .warnings
            .iter()
            .any(|w| w.contains("allow.mount") && w.contains("not one Legion sets")),
        "{:?}",
        stack.warnings
    );
}

#[test]
fn a_stacks_namespace_allows_what_its_containers_ask_for() {
    let yaml = "services:\n  db:\n    image: pg\n    annotations: { org.freebsd.jail.allow.sysvipc: \"true\" }\n  web:\n    image: web\n";
    let stack = convert_with(yaml, &[]).unwrap();
    assert_eq!(
        stack.namespace_spec(),
        json!({ "security": { "allow": ["sysvipc"] } })
    );
    let plain = convert_with("services:\n  web:\n    image: web\n", &[]).unwrap();
    assert_eq!(plain.namespace_spec(), json!({}));
    // A Volume the host mounts, as the stack declares it: allowed too.
    let nfs = convert_with(
        "services:\n  a:\n    image: a\n    volumes: [shared:/srv]\nvolumes:\n  shared:\n    x-legion: { driver: nfs, nfs: { server: files, path: /export } }\n",
        &[],
    )
    .unwrap();
    assert_eq!(
        nfs.namespace_spec(),
        json!({ "security": { "allow": ["nfsVolumes"] } })
    );
}

#[test]
fn deploy_placement_max_replicas_per_node_maps_directly() {
    let yaml = r#"
services:
  web:
    image: nginx:1
    deploy:
      replicas: 4
      placement:
        max_replicas_per_node: 2
"#;
    let stack = convert_with(yaml, &[]).unwrap();
    assert!(stack.warnings.is_empty(), "{:?}", stack.warnings);
    let s = spec(&stack, "web");
    assert_eq!(s.placement.max_replicas_per_node, Some(2));
}
