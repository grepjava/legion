//! Imperative one-liner CLI commands (`legion run` and `legion expose`,
//! DESIGN.md §6.14).
//!
//! Both commands construct minimal, canonical `legion/v1` objects, validate
//! them locally through [`legion_api::admit::admit`], and either print them
//! (`--dry-run`) or apply them via the standard `Objects.Apply` RPC.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail};
use legion_api::admit::admit;
use legion_api::quantity::{Bytes, Cpu};
use legion_api::service::Protocol;
use legion_api::{Kind, Object};
use serde_json::{Map, Value, json};

/// Output format for `--dry-run` manifests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ManifestFormat {
    #[default]
    Yaml,
    Json,
}

/// Backend protocol for `legion expose --protocol`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum RouteProtocolArg {
    #[default]
    Http1,
    H2c,
    Grpc,
}

/// Arguments for `legion run <name> --image <img[:tag]>`.
#[derive(Debug, Clone, clap::Args)]
pub struct RunArgs {
    /// Name of the Service to create or update (DNS label).
    pub name: String,
    /// Container image (`<image[:tag]>` or `local://<ns>/<name>:<tag>`).
    #[arg(long)]
    pub image: String,
    /// Namespace for the Service (and any created Volume or Route; defaults to active context or `default`).
    #[arg(short, long)]
    pub namespace: Option<String>,
    /// Number of replicated tasks to run.
    #[arg(long, default_value_t = 1)]
    pub replicas: u32,
    /// Container port to expose (repeatable): `8080`, `8080/udp`, `80:8080`, or
    /// `53:5353/udp` (`<published>:<container>` publishes through the ingress
    /// routing mesh).
    #[arg(short = 'p', long = "port")]
    pub ports: Vec<String>,
    /// Environment variable as `KEY=VALUE` (repeatable).
    #[arg(short = 'e', long = "env")]
    pub env: Vec<String>,
    /// Volume mount (repeatable): `<name>:<path>[:<size>][:ro]` (giving `<size>`,
    /// e.g. `data:/var/lib/app:5Gi`, also declares a `Volume`), or
    /// `tmpfs:<path>[:<size>]` for memory-backed scratch space.
    #[arg(short = 'v', long = "volume")]
    pub volumes: Vec<String>,
    /// Also create a `Route` exposing the first TCP `--port` on this hostname.
    #[arg(long)]
    pub route: Option<String>,
    /// Path prefix for `--route` (default `/`).
    #[arg(long, requires = "route", default_value = "/")]
    pub route_path: String,
    /// Enable automatic HTTPS via ACME HTTP-01 on the `--route` (creates/uses
    /// `<name>-tls` unless `--tls-secret` is set).
    #[arg(long, requires = "route")]
    pub acme: bool,
    /// Optional contact email for the ACME account.
    #[arg(long, requires = "acme")]
    pub acme_email: Option<String>,
    /// TLS certificate Secret for `--route` (existing Secret, or custom Secret
    /// name managed by `--acme`).
    #[arg(long, requires = "route")]
    pub tls_secret: Option<String>,
    /// Memory request and limit, e.g. `256Mi`, `1Gi`.
    #[arg(long)]
    pub memory: Option<String>,
    /// CPU request, e.g. `500m`, `1`.
    #[arg(long)]
    pub cpu: Option<String>,
    /// Readiness HTTP probe path on the first TCP `--port`, e.g. `/healthz`.
    #[arg(long)]
    pub probe_http: Option<String>,
    /// Metadata label `key=value` applied to generated objects (repeatable).
    #[arg(short = 'l', long = "label")]
    pub labels: Vec<String>,
    /// Print the generated manifest(s) without contacting a cluster.
    #[arg(long)]
    pub dry_run: bool,
    /// Output format for `--dry-run`.
    #[arg(short, long, value_enum, default_value_t = ManifestFormat::Yaml)]
    pub output: ManifestFormat,
    /// Optional command overriding the image's command (pass after `--`).
    #[arg(last = true)]
    pub command: Vec<String>,
}

/// Arguments for `legion expose <service> --host <host>`.
#[derive(Debug, Clone, clap::Args)]
pub struct ExposeArgs {
    /// Target Service in `--namespace`.
    pub service: String,
    /// Hostname to match, e.g. `app.example.org` or `*.example.org`.
    #[arg(long)]
    pub host: String,
    /// Namespace of the Service and Route (defaults to active context or `default`).
    #[arg(short, long)]
    pub namespace: Option<String>,
    /// Name of the Route object (defaults to `<service>`).
    #[arg(long)]
    pub name: Option<String>,
    /// Path prefix to match (default `/`).
    #[arg(long, default_value = "/")]
    pub path: String,
    /// Backend TCP port on the Service (optional when the Service has one TCP port).
    #[arg(short = 'p', long)]
    pub port: Option<u16>,
    /// Backend protocol (`http1` default, or `h2c` / `grpc`).
    #[arg(long, value_enum, default_value_t = RouteProtocolArg::Http1)]
    pub protocol: RouteProtocolArg,
    /// Strip the matched `--path` prefix before forwarding.
    #[arg(long, conflicts_with = "rewrite_path")]
    pub strip_prefix: bool,
    /// Replace the matched `--path` prefix with this path before forwarding.
    #[arg(long, conflicts_with = "strip_prefix")]
    pub rewrite_path: Option<String>,
    /// Pre-header backend retries on other ready tasks (`0..=5`).
    #[arg(long)]
    pub retries: Option<u32>,
    /// Enable automatic HTTPS via ACME HTTP-01 (uses `<route>-tls` unless
    /// `--tls-secret` is set).
    #[arg(long)]
    pub acme: bool,
    /// Optional contact email for the ACME account.
    #[arg(long, requires = "acme")]
    pub acme_email: Option<String>,
    /// TLS certificate Secret (existing Secret, or custom Secret name for `--acme`).
    #[arg(long)]
    pub tls_secret: Option<String>,
    /// Metadata label `key=value` applied to the Route (repeatable).
    #[arg(short = 'l', long = "label")]
    pub labels: Vec<String>,
    /// Print the generated Route manifest without contacting a cluster.
    #[arg(long)]
    pub dry_run: bool,
    /// Output format for `--dry-run`.
    #[arg(short, long, value_enum, default_value_t = ManifestFormat::Yaml)]
    pub output: ManifestFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PortSpec {
    container_port: u16,
    published_port: Option<u16>,
    protocol: Protocol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VolumeArg {
    Persistent {
        name: String,
        mount_path: String,
        size: Option<Bytes>,
        read_only: bool,
    },
    Tmpfs {
        mount_path: String,
        size: Option<Bytes>,
    },
}

fn parse_port(raw: &str) -> anyhow::Result<PortSpec> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("--port: must not be empty");
    }
    let (ports_part, protocol) = match raw.rsplit_once('/') {
        Some((p, proto)) => {
            let proto = match proto.to_ascii_lowercase().as_str() {
                "tcp" => Protocol::Tcp,
                "udp" => Protocol::Udp,
                other => {
                    bail!("--port {raw:?}: unknown protocol {other:?} (expected `tcp` or `udp`)")
                }
            };
            (p, proto)
        }
        None => (raw, Protocol::Tcp),
    };

    let parse_num = |s: &str, label: &str| -> anyhow::Result<u16> {
        let n: u16 = s
            .parse()
            .map_err(|_| anyhow::anyhow!("--port {raw:?}: invalid {label} port {s:?}"))?;
        if n == 0 {
            bail!("--port {raw:?}: {label} port must be 1-65535");
        }
        Ok(n)
    };

    let (published_port, container_port) = match ports_part.split_once(':') {
        Some((pub_s, ctr_s)) => {
            if ctr_s.contains(':') {
                bail!(
                    "--port {raw:?}: expected `<container>[/proto]` or `<published>:<container>[/proto]`"
                );
            }
            (
                Some(parse_num(pub_s, "published")?),
                parse_num(ctr_s, "container")?,
            )
        }
        None => (None, parse_num(ports_part, "container")?),
    };

    Ok(PortSpec {
        container_port,
        published_port,
        protocol,
    })
}

fn parse_env(raw: &str) -> anyhow::Result<(String, String)> {
    let Some((k, v)) = raw.split_once('=') else {
        bail!("--env {raw:?}: expected KEY=VALUE");
    };
    if k.is_empty() || k.contains('\0') {
        bail!("--env {raw:?}: variable name must be non-empty");
    }
    Ok((k.to_owned(), v.to_owned()))
}

fn parse_label(raw: &str) -> anyhow::Result<(String, String)> {
    let Some((k, v)) = raw.split_once('=') else {
        bail!("--label {raw:?}: expected key=value");
    };
    if k.is_empty() {
        bail!("--label {raw:?}: label key must be non-empty");
    }
    Ok((k.to_owned(), v.to_owned()))
}

fn parse_volume(raw: &str) -> anyhow::Result<VolumeArg> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() < 2 {
        bail!(
            "--volume {raw:?}: expected `<name>:<path>[:<size>][:ro]` or `tmpfs:<path>[:<size>]`"
        );
    }
    let name = parts[0].trim();
    let mount_path = parts[1].trim();
    if name.is_empty() {
        bail!("--volume {raw:?}: volume name must be non-empty");
    }
    if !mount_path.starts_with('/') {
        bail!("--volume {raw:?}: mount path {mount_path:?} must be absolute (start with `/`)");
    }

    let mut size: Option<Bytes> = None;
    let mut read_only = false;
    for opt in &parts[2..] {
        let opt = opt.trim();
        if opt.is_empty() {
            bail!("--volume {raw:?}: empty option segment");
        }
        if opt.eq_ignore_ascii_case("ro") || opt.eq_ignore_ascii_case("readonly") {
            if read_only {
                bail!("--volume {raw:?}: `ro` specified more than once");
            }
            read_only = true;
        } else if let Ok(b) = opt.parse::<Bytes>() {
            if b.0 == 0 {
                bail!("--volume {raw:?}: size must be above zero");
            }
            if size.is_some() {
                bail!("--volume {raw:?}: size specified more than once");
            }
            size = Some(b);
        } else {
            bail!(
                "--volume {raw:?}: unrecognized option {opt:?} (expected a size like `1Gi` or `ro`)"
            );
        }
    }

    if name == "tmpfs" {
        if read_only {
            bail!("--volume {raw:?}: tmpfs mounts cannot be read-only");
        }
        Ok(VolumeArg::Tmpfs {
            mount_path: mount_path.to_owned(),
            size,
        })
    } else {
        Ok(VolumeArg::Persistent {
            name: name.to_owned(),
            mount_path: mount_path.to_owned(),
            size,
            read_only,
        })
    }
}

/// Default ACME TLS Secret name for a Route (`<route>-tls`, fitting within the
/// 63-character DNS label limit).
pub(crate) fn default_tls_secret(route_name: &str) -> String {
    const SUFFIX: &str = "-tls";
    if route_name.len() + SUFFIX.len() <= 63 {
        format!("{route_name}{SUFFIX}")
    } else {
        let prefix = route_name[..63 - SUFFIX.len()].trim_end_matches('-');
        format!("{prefix}{SUFFIX}")
    }
}

fn build_labels(raw: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut labels = BTreeMap::new();
    for entry in raw {
        let (k, v) = parse_label(entry)?;
        labels.insert(k, v);
    }
    Ok(labels)
}

fn validate_object(obj: &Object) -> anyhow::Result<()> {
    let mut copy = obj.clone();
    admit(&mut copy).map_err(|e| anyhow::anyhow!("{}: {e}", obj.key()))?;
    Ok(())
}

/// Builds and locally validates all declarative objects (`Volume`s, `Service`,
/// and optional `Route`) described by `legion run`.
pub fn build_run_objects(args: &RunArgs) -> anyhow::Result<Vec<Object>> {
    let name = args.name.trim();
    let namespace = args.namespace.as_deref().unwrap_or("default").trim();
    let image = args.image.trim();
    if name.is_empty() {
        bail!("service name must not be empty");
    }
    if namespace.is_empty() {
        bail!("namespace must not be empty");
    }
    if image.is_empty() {
        bail!("--image must not be empty");
    }

    let labels = build_labels(&args.labels)?;
    let ports: Vec<PortSpec> = args
        .ports
        .iter()
        .map(|p| parse_port(p))
        .collect::<anyhow::Result<_>>()?;
    let env: Vec<(String, String)> = args
        .env
        .iter()
        .map(|e| parse_env(e))
        .collect::<anyhow::Result<_>>()?;
    let volumes: Vec<VolumeArg> = args
        .volumes
        .iter()
        .map(|v| parse_volume(v))
        .collect::<anyhow::Result<_>>()?;

    let first_tcp_port = ports
        .iter()
        .find(|p| p.protocol == Protocol::Tcp)
        .map(|p| p.container_port);

    if args.route.is_some() && first_tcp_port.is_none() {
        bail!("--route requires at least one TCP --port (e.g. --port 8080)");
    }
    if args.probe_http.is_some() && first_tcp_port.is_none() {
        bail!("--probe-http requires at least one TCP --port (e.g. --port 8080)");
    }

    let cpu_req: Option<Cpu> = match &args.cpu {
        Some(raw) => {
            let c: Cpu = raw
                .trim()
                .parse()
                .map_err(|e| anyhow::anyhow!("--cpu {raw:?}: {e}"))?;
            if c.0 == 0 {
                bail!("--cpu {raw:?}: must be above zero");
            }
            Some(c)
        }
        None => None,
    };
    let mem_bytes: Option<Bytes> = match &args.memory {
        Some(raw) => {
            let b: Bytes = raw
                .trim()
                .parse()
                .map_err(|e| anyhow::anyhow!("--memory {raw:?}: {e}"))?;
            if b.0 == 0 {
                bail!("--memory {raw:?}: must be above zero");
            }
            Some(b)
        }
        None => None,
    };

    // Volumes: collect pod.volumes, container.volumeMounts, and any Volume objects to create.
    let mut created_volumes: BTreeMap<String, Bytes> = BTreeMap::new();
    let mut pod_volume_names: BTreeSet<String> = BTreeSet::new();
    let mut pod_volumes: Vec<Value> = Vec::new();
    let mut volume_mounts: Vec<Value> = Vec::new();

    // Pre-reserve persistent volume names so synthetic tmpfs names never collide.
    let persistent_names: BTreeSet<String> = volumes
        .iter()
        .filter_map(|v| match v {
            VolumeArg::Persistent { name, .. } => Some(name.clone()),
            VolumeArg::Tmpfs { .. } => None,
        })
        .collect();
    let mut tmpfs_idx = 0usize;

    for v in volumes {
        match v {
            VolumeArg::Persistent {
                name: vname,
                mount_path,
                size,
                read_only,
            } => {
                if let Some(sz) = size
                    && let Some(prev) = created_volumes.insert(vname.clone(), sz)
                    && prev != sz
                {
                    bail!("--volume {vname:?}: conflicting sizes ({prev} vs {sz})");
                }
                if pod_volume_names.insert(vname.clone()) {
                    pod_volumes.push(json!({
                        "name": vname,
                        "volume": { "name": vname }
                    }));
                }
                let mut m = Map::new();
                m.insert("name".into(), json!(vname));
                m.insert("path".into(), json!(mount_path));
                if read_only {
                    m.insert("readOnly".into(), json!(true));
                }
                volume_mounts.push(Value::Object(m));
            }
            VolumeArg::Tmpfs { mount_path, size } => {
                let mut vname = if tmpfs_idx == 0 {
                    "tmpfs".to_owned()
                } else {
                    format!("tmpfs-{}", tmpfs_idx + 1)
                };
                tmpfs_idx += 1;
                while persistent_names.contains(vname.as_str()) || pod_volume_names.contains(&vname)
                {
                    tmpfs_idx += 1;
                    vname = format!("tmpfs-{tmpfs_idx}");
                }
                pod_volume_names.insert(vname.clone());
                let tmpfs_val = match size {
                    Some(sz) => json!({ "size": sz.to_string() }),
                    None => json!({}),
                };
                pod_volumes.push(json!({
                    "name": vname,
                    "tmpfs": tmpfs_val
                }));
                volume_mounts.push(json!({
                    "name": vname,
                    "path": mount_path
                }));
            }
        }
    }

    // Build container spec.
    let mut container = Map::new();
    container.insert("name".into(), json!(name));
    container.insert("image".into(), json!(image));
    if !args.command.is_empty() {
        container.insert("command".into(), json!(args.command));
    }
    if !env.is_empty() {
        let env_json: Vec<Value> = env
            .into_iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect();
        container.insert("env".into(), Value::Array(env_json));
    }
    if !ports.is_empty() {
        let ports_json: Vec<Value> = ports
            .iter()
            .map(|p| {
                let mut obj = Map::new();
                obj.insert("containerPort".into(), json!(p.container_port));
                if p.protocol != Protocol::Tcp {
                    obj.insert("protocol".into(), json!(p.protocol.to_string()));
                }
                Value::Object(obj)
            })
            .collect();
        container.insert("ports".into(), Value::Array(ports_json));
    }
    if cpu_req.is_some() || mem_bytes.is_some() {
        let mut requests = Map::new();
        let mut limits = Map::new();
        if let Some(cpu) = cpu_req {
            requests.insert("cpu".into(), json!(cpu.to_string()));
        }
        if let Some(mem) = mem_bytes {
            requests.insert("memory".into(), json!(mem.to_string()));
            limits.insert("memory".into(), json!(mem.to_string()));
        }
        let mut resources = Map::new();
        if !requests.is_empty() {
            resources.insert("requests".into(), Value::Object(requests));
        }
        if !limits.is_empty() {
            resources.insert("limits".into(), Value::Object(limits));
        }
        container.insert("resources".into(), Value::Object(resources));
    }
    if let Some(probe_path) = &args.probe_http {
        let port = first_tcp_port.expect("checked above");
        container.insert(
            "probes".into(),
            json!({
                "readiness": {
                    "http": {
                        "path": probe_path.trim(),
                        "port": port
                    }
                }
            }),
        );
    }
    if !volume_mounts.is_empty() {
        container.insert("volumeMounts".into(), Value::Array(volume_mounts));
    }

    // Build pod spec.
    let mut pod = Map::new();
    pod.insert(
        "containers".into(),
        Value::Array(vec![Value::Object(container)]),
    );
    if !pod_volumes.is_empty() {
        pod.insert("volumes".into(), Value::Array(pod_volumes));
    }

    // Build Service spec.
    let mut service_spec = Map::new();
    service_spec.insert("replicas".into(), json!(args.replicas));
    service_spec.insert("pod".into(), Value::Object(pod));
    if !ports.is_empty() {
        let ep_ports: Vec<Value> = ports
            .iter()
            .map(|p| {
                let mut ep = Map::new();
                ep.insert("port".into(), json!(p.container_port));
                if p.protocol != Protocol::Tcp {
                    ep.insert("protocol".into(), json!(p.protocol.to_string()));
                }
                if let Some(published) = p.published_port {
                    ep.insert("publish".into(), json!("ingress"));
                    ep.insert("publishedPort".into(), json!(published));
                }
                Value::Object(ep)
            })
            .collect();
        service_spec.insert(
            "endpoint".into(),
            json!({
                "mode": "vip",
                "ports": ep_ports
            }),
        );
    }

    let mut out = Vec::new();
    for (vname, size) in created_volumes {
        let mut vol = Object::new(
            Kind::Volume,
            namespace,
            &vname,
            json!({ "size": size.to_string() }),
        );
        vol.metadata.labels = labels.clone();
        validate_object(&vol)?;
        out.push(vol);
    }

    let mut svc = Object::new(Kind::Service, namespace, name, Value::Object(service_spec));
    svc.metadata.labels = labels.clone();
    validate_object(&svc)?;
    out.push(svc);

    if let Some(host) = &args.route {
        let expose = ExposeArgs {
            service: name.to_owned(),
            host: host.clone(),
            namespace: Some(namespace.to_owned()),
            name: Some(name.to_owned()),
            path: args.route_path.clone(),
            port: first_tcp_port,
            protocol: RouteProtocolArg::Http1,
            strip_prefix: false,
            rewrite_path: None,
            retries: None,
            acme: args.acme,
            acme_email: args.acme_email.clone(),
            tls_secret: args.tls_secret.clone(),
            labels: args.labels.clone(),
            dry_run: args.dry_run,
            output: args.output,
        };
        out.push(build_expose_object(&expose)?);
    }

    Ok(out)
}

/// Builds and locally validates the `Route` object described by `legion expose`.
pub fn build_expose_object(args: &ExposeArgs) -> anyhow::Result<Object> {
    let service = args.service.trim();
    let namespace = args.namespace.as_deref().unwrap_or("default").trim();
    let host = args.host.trim().to_ascii_lowercase();
    let route_name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(service);
    let path = args.path.trim();

    if service.is_empty() {
        bail!("service name must not be empty");
    }
    if namespace.is_empty() {
        bail!("namespace must not be empty");
    }
    if host.is_empty() {
        bail!("--host must not be empty");
    }

    let labels = build_labels(&args.labels)?;

    let mut spec = Map::new();
    spec.insert("host".into(), json!(host));
    if !path.is_empty() && path != "/" {
        spec.insert("path".into(), json!(path));
    }
    spec.insert("service".into(), json!(service));
    if let Some(port) = args.port {
        spec.insert("port".into(), json!(port));
    }
    match args.protocol {
        RouteProtocolArg::Http1 => {}
        RouteProtocolArg::H2c | RouteProtocolArg::Grpc => {
            spec.insert("protocol".into(), json!("h2c"));
        }
    }
    if args.strip_prefix {
        spec.insert("stripPrefix".into(), json!(true));
    }
    if let Some(rw) = &args.rewrite_path {
        spec.insert("rewritePath".into(), json!(rw.trim()));
    }
    if let Some(retries) = args.retries {
        spec.insert("retries".into(), json!(retries));
    }
    if args.acme || args.tls_secret.is_some() {
        let secret = args
            .tls_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| default_tls_secret(route_name));
        let mut tls = Map::new();
        tls.insert("secret".into(), json!(secret));
        if args.acme {
            let mut acme = Map::new();
            if let Some(email) = args
                .acme_email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                acme.insert("email".into(), json!(email));
            }
            tls.insert("acme".into(), Value::Object(acme));
        }
        spec.insert("tls".into(), Value::Object(tls));
    }

    let mut route = Object::new(Kind::Route, namespace, route_name, Value::Object(spec));
    route.metadata.labels = labels;
    validate_object(&route)?;
    Ok(route)
}

fn manifest_json_value(o: &Object) -> Value {
    let mut metadata = Map::new();
    metadata.insert("name".into(), json!(o.metadata.name));
    if !o.metadata.namespace.is_empty() {
        metadata.insert("namespace".into(), json!(o.metadata.namespace));
    }
    if !o.metadata.labels.is_empty() {
        metadata.insert(
            "labels".into(),
            serde_json::to_value(&o.metadata.labels).expect("string map serializes"),
        );
    }
    json!({
        "apiVersion": o.api_version,
        "kind": o.kind,
        "metadata": Value::Object(metadata),
        "spec": o.spec,
    })
}

/// Renders one or more manifest objects as clean YAML (multi-document separated
/// by `---`) or pretty JSON.
pub fn render_manifests(objects: &[Object], format: ManifestFormat) -> anyhow::Result<String> {
    match format {
        ManifestFormat::Yaml => {
            let mut out = String::new();
            for (i, o) in objects.iter().enumerate() {
                if i > 0 {
                    out.push_str("---\n");
                }
                out.push_str(&legion_api::manifest::yaml(o));
            }
            Ok(out)
        }
        ManifestFormat::Json => {
            let values: Vec<Value> = objects.iter().map(manifest_json_value).collect();
            let rendered = if values.len() == 1 {
                serde_json::to_string_pretty(&values[0])
            } else {
                serde_json::to_string_pretty(&values)
            }
            .context("serializing manifest as JSON")?;
            Ok(format!("{rendered}\n"))
        }
    }
}

/// Executes `legion run --dry-run` offline without talking to any manager.
pub fn dry_run_run(args: &RunArgs) -> anyhow::Result<()> {
    let objects = build_run_objects(args)?;
    print!("{}", render_manifests(&objects, args.output)?);
    Ok(())
}

/// Executes `legion expose --dry-run` offline without talking to any manager.
pub fn dry_run_expose(args: &ExposeArgs) -> anyhow::Result<()> {
    let route = build_expose_object(args)?;
    print!("{}", render_manifests(&[route], args.output)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use legion_api::route::{BackendProtocol, RouteSpec};
    use legion_api::service::{Publish, ServiceSpec};
    use legion_api::volume::VolumeSpec;

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        cmd: TestCmd,
    }

    #[derive(clap::Subcommand)]
    enum TestCmd {
        Run(RunArgs),
        Expose(ExposeArgs),
    }

    fn parse_run(argv: &[&str]) -> RunArgs {
        let mut full = vec!["legion", "run"];
        full.extend_from_slice(argv);
        match TestCli::try_parse_from(full).unwrap().cmd {
            TestCmd::Run(a) => a,
            _ => unreachable!(),
        }
    }

    fn parse_expose(argv: &[&str]) -> ExposeArgs {
        let mut full = vec!["legion", "expose"];
        full.extend_from_slice(argv);
        match TestCli::try_parse_from(full).unwrap().cmd {
            TestCmd::Expose(a) => a,
            _ => unreachable!(),
        }
    }

    #[test]
    fn run_minimal_emits_valid_yaml_and_roundtrips() {
        let args = parse_run(&["web", "--image", "nginx:1.27", "--dry-run", "-o", "yaml"]);
        let objects = build_run_objects(&args).unwrap();
        assert_eq!(objects.len(), 1);
        let yaml = render_manifests(&objects, ManifestFormat::Yaml).unwrap();
        assert!(yaml.contains("apiVersion: legion/v1"), "{yaml}");
        assert!(yaml.contains("kind: Service"), "{yaml}");
        assert!(yaml.contains("name: web"), "{yaml}");
        assert!(yaml.contains("namespace: default"), "{yaml}");
        assert!(yaml.contains("image: nginx:1.27"), "{yaml}");
        // Must not emit noisy empty labels or default update blocks.
        assert!(!yaml.contains("labels:"), "{yaml}");
        assert!(!yaml.contains("update:"), "{yaml}");

        let mut parsed = legion_api::manifest::parse(&yaml).unwrap();
        assert_eq!(parsed.len(), 1);
        admit(&mut parsed[0]).unwrap();
        let spec: ServiceSpec = legion_api::parse(&parsed[0].spec).unwrap();
        assert_eq!(spec.replicas, Some(1));
        assert_eq!(spec.pod.containers[0].image, "nginx:1.27");
    }

    #[test]
    fn run_full_https_service_with_volume_env_resources_probe_and_command() {
        let args = parse_run(&[
            "api",
            "--image",
            "local://shop/api:v2",
            "-n",
            "shop",
            "--replicas",
            "3",
            "-p",
            "8080",
            "-p",
            "8443:8443/tcp",
            "-p",
            "5353/udp",
            "-e",
            "ENV=prod",
            "-e",
            "DSN=postgres://db:5432/app?sslmode=require",
            "-v",
            "data:/var/lib/api:2Gi",
            "-v",
            "shared:/etc/shared:ro",
            "-v",
            "tmpfs:/tmp:64Mi",
            "--memory",
            "512Mi",
            "--cpu",
            "500m",
            "--probe-http",
            "/healthz",
            "--route",
            "API.Example.Org",
            "--route-path",
            "/v1",
            "--acme",
            "--acme-email",
            "ops@example.org",
            "-l",
            "app=api",
            "--dry-run",
            "-o",
            "yaml",
            "--",
            "/bin/api",
            "--serve",
        ]);

        let objects = build_run_objects(&args).unwrap();
        assert_eq!(objects.len(), 3);
        assert_eq!(objects[0].kind, Kind::Volume);
        assert_eq!(objects[1].kind, Kind::Service);
        assert_eq!(objects[2].kind, Kind::Route);

        let yaml = render_manifests(&objects, ManifestFormat::Yaml).unwrap();
        assert_eq!(yaml.matches("---\n").count(), 2, "{yaml}");

        // Round-trip through Legion's manifest parser and full server admission.
        let mut parsed = legion_api::manifest::parse(&yaml).unwrap();
        assert_eq!(parsed.len(), 3);
        for o in &mut parsed {
            admit(o).unwrap();
            assert_eq!(o.metadata.namespace, "shop");
            assert_eq!(
                o.metadata.labels.get("app").map(String::as_str),
                Some("api")
            );
        }

        let vol: VolumeSpec = legion_api::parse(&parsed[0].spec).unwrap();
        assert_eq!(parsed[0].metadata.name, "data");
        assert_eq!(vol.size, Some(Bytes(2 << 30)));

        let svc: ServiceSpec = legion_api::parse(&parsed[1].spec).unwrap();
        assert_eq!(svc.replicas, Some(3));
        let c = &svc.pod.containers[0];
        assert_eq!(c.command, vec!["/bin/api", "--serve"]);
        assert_eq!(c.env.len(), 2);
        assert_eq!(
            c.env[1].value.as_deref(),
            Some("postgres://db:5432/app?sslmode=require")
        );
        assert_eq!(c.resources.requests.cpu, Some(Cpu(500)));
        assert_eq!(c.resources.requests.memory, Some(Bytes(512 << 20)));
        assert_eq!(c.resources.limits.memory, Some(Bytes(512 << 20)));
        assert_eq!(c.ports.len(), 3);
        assert_eq!(c.volume_mounts.len(), 3);
        assert!(!c.volume_mounts[0].read_only);
        assert!(c.volume_mounts[1].read_only);
        assert_eq!(svc.pod.volumes.len(), 3);
        assert!(svc.pod.volumes[2].tmpfs.is_some());
        let ep = svc.endpoint.as_ref().unwrap();
        assert_eq!(ep.ports[0].publish, Publish::None);
        assert_eq!(ep.ports[1].publish, Publish::Ingress);
        assert_eq!(ep.ports[1].published_port, Some(8443));
        assert_eq!(ep.ports[2].protocol, Protocol::Udp);
        assert!(c.probes.readiness.is_some());

        let route: RouteSpec = legion_api::parse(&parsed[2].spec).unwrap();
        assert_eq!(parsed[2].metadata.name, "api");
        assert_eq!(route.host, "api.example.org");
        assert_eq!(route.path, "/v1");
        assert_eq!(route.service, "api");
        assert_eq!(route.port, Some(8080));
        let tls = route.tls.as_ref().unwrap();
        assert_eq!(tls.secret, "api-tls");
        assert_eq!(
            tls.acme.as_ref().unwrap().email.as_deref(),
            Some("ops@example.org")
        );
    }

    #[test]
    fn run_json_output_formats_single_object_and_multi_object_array() {
        let single = parse_run(&["web", "--image", "nginx", "--dry-run", "-o", "json"]);
        let objs = build_run_objects(&single).unwrap();
        let json_str = render_manifests(&objs, ManifestFormat::Json).unwrap();
        let v: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v["kind"], "Service");
        assert_eq!(v["metadata"]["name"], "web");

        let multi = parse_run(&[
            "web",
            "--image",
            "nginx",
            "-p",
            "80",
            "--route",
            "web.example.org",
            "--dry-run",
            "-o",
            "json",
        ]);
        let objs = build_run_objects(&multi).unwrap();
        let json_str = render_manifests(&objs, ManifestFormat::Json).unwrap();
        let v: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert_eq!(v[0]["kind"], "Service");
        assert_eq!(v[1]["kind"], "Route");
    }

    #[test]
    fn expose_builds_http_h2c_grpc_tls_and_rewrite_routes() {
        let args = parse_expose(&[
            "grpc-api",
            "--host",
            "grpc.example.org",
            "--port",
            "50051",
            "--protocol",
            "grpc",
            "--acme",
            "--retries",
            "2",
            "-n",
            "prod",
            "--dry-run",
            "-o",
            "yaml",
        ]);
        let route_obj = build_expose_object(&args).unwrap();
        let yaml = render_manifests(&[route_obj], ManifestFormat::Yaml).unwrap();
        let mut parsed = legion_api::manifest::parse(&yaml).unwrap();
        assert_eq!(parsed.len(), 1);
        admit(&mut parsed[0]).unwrap();
        let spec: RouteSpec = legion_api::parse(&parsed[0].spec).unwrap();
        assert_eq!(parsed[0].metadata.name, "grpc-api");
        assert_eq!(parsed[0].metadata.namespace, "prod");
        assert_eq!(spec.host, "grpc.example.org");
        assert_eq!(spec.path, "/");
        assert_eq!(spec.service, "grpc-api");
        assert_eq!(spec.port, Some(50051));
        assert_eq!(spec.protocol, BackendProtocol::H2c);
        assert_eq!(spec.retries, Some(2));
        let tls = spec.tls.as_ref().unwrap();
        assert_eq!(tls.secret, "grpc-api-tls");
        assert!(tls.acme.is_some());

        // Custom name, stripPrefix, and existing TLS Secret without ACME.
        let args2 = parse_expose(&[
            "web",
            "--name",
            "web-v2",
            "--host",
            "*.example.org",
            "--path",
            "/v2",
            "--strip-prefix",
            "--tls-secret",
            "wildcard-cert",
        ]);
        let mut obj2 = build_expose_object(&args2).unwrap();
        admit(&mut obj2).unwrap();
        let spec2: RouteSpec = legion_api::parse(&obj2.spec).unwrap();
        assert_eq!(obj2.metadata.name, "web-v2");
        assert!(spec2.strip_prefix);
        assert_eq!(spec2.tls.as_ref().unwrap().secret, "wildcard-cert");
        assert!(spec2.tls.as_ref().unwrap().acme.is_none());
    }

    #[test]
    fn default_tls_secret_respects_dns_label_limit() {
        assert_eq!(default_tls_secret("web"), "web-tls");
        let long = "a".repeat(63);
        let secret = default_tls_secret(&long);
        assert_eq!(secret.len(), 63);
        assert!(secret.ends_with("-tls"));
        legion_api::validate_name(&secret).unwrap();
    }

    #[test]
    fn rejects_invalid_flags_and_specs_cleanly() {
        // --route without any TCP --port
        let err = build_run_objects(&parse_run(&[
            "web",
            "--image",
            "nginx",
            "--route",
            "web.example.org",
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("--port"), "{err}");

        // --route with only UDP --port
        let err = build_run_objects(&parse_run(&[
            "dns",
            "--image",
            "coredns",
            "-p",
            "53/udp",
            "--route",
            "dns.example.org",
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("TCP --port"), "{err}");

        // --probe-http without --port
        let err = build_run_objects(&parse_run(&[
            "web",
            "--image",
            "nginx",
            "--probe-http",
            "/healthz",
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("--port"), "{err}");

        // Invalid port syntax / zero port / bad protocol
        for bad in ["0", "80:0", "8080/sctp", "1:2:3", "abc"] {
            assert!(parse_port(bad).is_err(), "expected error for port {bad:?}");
        }

        // Invalid env / volume
        assert!(parse_env("NOEQUALS").is_err());
        assert!(parse_env("=val").is_err());
        assert!(parse_volume("data").is_err());
        assert!(parse_volume("data:relative/path").is_err());
        assert!(parse_volume("data:/mnt:not-a-size").is_err());
        assert!(parse_volume("tmpfs:/tmp:ro").is_err());

        // Wildcard host with HTTP-01 ACME rejected by Route admission
        let err = build_expose_object(&parse_expose(&["web", "--host", "*.example.org", "--acme"]))
            .unwrap_err();
        assert!(
            err.to_string().contains("wildcard") || err.to_string().contains("DNS-01"),
            "{err}"
        );

        // Invalid Service name (uppercase) rejected by admission
        let err = build_run_objects(&parse_run(&["BadName", "--image", "nginx"])).unwrap_err();
        assert!(!err.to_string().is_empty());

        // Invalid memory / cpu
        assert!(
            build_run_objects(&parse_run(&["web", "--image", "nginx", "--memory", "0"])).is_err()
        );
        assert!(build_run_objects(&parse_run(&["web", "--image", "nginx", "--cpu", "0"])).is_err());

        // Invalid retries > 5 rejected by Route admission
        assert!(
            build_expose_object(&parse_expose(&[
                "web",
                "--host",
                "web.example.org",
                "--retries",
                "9"
            ]))
            .is_err()
        );
    }
}
