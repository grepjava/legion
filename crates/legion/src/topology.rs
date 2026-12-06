//! `legion topology`: a namespace as the console's Topology page draws it,
//! in text. Each Service with its tasks, what reaches it from outside (its
//! Routes and published ports), the Volumes its pods use, what may reach it
//! (`Cluster.Reach`) and the connections the nodes saw (`Cluster.Connections`).

use legion_api::Object;
use legion_proto::v1 as pb;
use serde_json::Value;

/// What the namespace holds, as read.
pub struct Namespace<'a> {
    pub services: &'a [Object],
    pub tasks: &'a [Object],
    pub routes: &'a [Object],
    pub volumes: &'a [Object],
    pub reach: &'a [pb::ReachEdge],
    /// `None` when the managers could not say (too old, or refused).
    pub seen: Option<&'a [pb::ConnectionEdge]>,
}

fn str_of<'v>(v: &'v Value, path: &[&str]) -> &'v str {
    path.iter()
        .fold(v, |v, p| &v[*p])
        .as_str()
        .unwrap_or_default()
}

/// The Volumes a Service's pods mount: those it names, and a stateful
/// one's claims, a Volume per claim and wanted ordinal (its members' own
/// data, which this listed as no service's before).
fn mounted(s: &Object) -> Vec<String> {
    let name = s.metadata.name.as_str();
    let ordinals = if str_of(&s.spec, &["mode"]) == "stateful" {
        s.spec["replicas"].as_u64().unwrap_or(1) as u32
    } else {
        0
    };
    s.spec["pod"]["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|v| {
            if let Some(named) = v["volume"]["name"].as_str() {
                vec![named.to_owned()]
            } else if v["claim"].is_object() {
                let claim = v["name"].as_str().unwrap_or_default();
                (0..ordinals)
                    .map(|n| legion_api::service::claim_volume(claim, name, n))
                    .collect()
            } else {
                Vec::new()
            }
        })
        .collect()
}

/// The lines `legion topology` prints, a block for each service.
pub fn lines(ns: &Namespace) -> Vec<String> {
    let mut services: Vec<&Object> = ns.services.iter().collect();
    services.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    let mut out = Vec::new();
    for s in services {
        let name = s.metadata.name.as_str();
        let (spec, status) = (&s.spec, &s.status);
        let ready = format!(
            "{}/{} ready",
            status["ready"].as_u64().unwrap_or(0),
            status["desired"].as_u64().unwrap_or(0)
        );
        let mut head = format!("{name}  {ready}");
        if spec["stopped"].as_bool() == Some(true) {
            head.push_str(", stopped");
        }
        if spec["paused"].as_bool() == Some(true) {
            head.push_str(", paused");
        }
        out.push(head);
        let mut field = |label: &str, items: Vec<String>| {
            if !items.is_empty() {
                out.push(format!("  {label:<13} {}", items.join("; ")));
            }
        };

        let mut ports = Vec::new();
        let got = status["publishedPorts"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for p in spec["endpoint"]["ports"].as_array().into_iter().flatten() {
            let port = p["port"].as_u64().unwrap_or(0);
            let protocol = p["protocol"].as_str().unwrap_or("tcp");
            let mut what = format!("{port}/{protocol}");
            if let Some(publish @ ("ingress" | "host")) = p["publish"].as_str() {
                let at = got.iter().find(|g| {
                    g["port"].as_u64() == Some(port)
                        && g["protocol"].as_str().unwrap_or("tcp") == protocol
                });
                let on = if publish == "host" {
                    "on nodes running it"
                } else {
                    "on every node"
                };
                match at.and_then(|g| g["publishedPort"].as_u64()) {
                    Some(at) => what.push_str(&format!(", published :{at} {on}")),
                    None => what.push_str(", not published yet"),
                }
            }
            ports.push(what);
        }
        field("ports", ports);

        let mut routes: Vec<String> = ns
            .routes
            .iter()
            .filter_map(|r| {
                let path = str_of(&r.spec, &["path"]);
                let path = if path.is_empty() { "/" } else { path };
                let host = str_of(&r.spec, &["host"]);
                if str_of(&r.spec, &["service"]) == name {
                    return Some(format!("{host}{path} (Route {})", r.metadata.name));
                }
                if let Some(backends) = r.spec["backends"].as_array() {
                    let total: u64 = backends
                        .iter()
                        .map(|b| b["weight"].as_u64().unwrap_or(1))
                        .sum();
                    if let Some(b) = backends
                        .iter()
                        .find(|b| b["service"].as_str() == Some(name))
                    {
                        let w = b["weight"].as_u64().unwrap_or(1);
                        let pct = (w * 100 + total / 2).checked_div(total).unwrap_or(0);
                        return Some(format!("{host}{path} (Route {}, {pct}%)", r.metadata.name));
                    }
                }
                if r.spec["matches"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["service"].as_str() == Some(name)))
                {
                    return Some(format!("{host}{path} (Route {}, match)", r.metadata.name));
                }
                None
            })
            .collect();
        routes.sort();
        field("routes", routes);

        let mut tasks: Vec<String> = ns
            .tasks
            .iter()
            .filter(|t| str_of(&t.spec, &["service"]) == name)
            .filter(|t| str_of(&t.spec, &["desiredState"]) != "shutdown")
            .map(|t| {
                let mut what = format!(
                    "{} {}",
                    t.metadata.name,
                    str_of(&t.status, &["state"]).to_owned()
                );
                let node = str_of(&t.spec, &["node"]);
                if !node.is_empty() {
                    what.push_str(&format!(" on {node}"));
                }
                let ip = str_of(&t.status, &["ip"]);
                if !ip.is_empty() {
                    what.push_str(&format!(" {ip}"));
                }
                what
            })
            .collect();
        tasks.sort();
        field("tasks", tasks);

        let volumes: Vec<String> = mounted(s)
            .iter()
            .map(String::as_str)
            .map(|v| match ns.volumes.iter().find(|o| o.metadata.name == v) {
                None => format!("{v} (missing)"),
                Some(o) if o.status["lost"].as_bool() == Some(true) => format!("{v} (lost)"),
                Some(o) => {
                    let at = match str_of(&o.status, &["node"]) {
                        "" => v.to_owned(),
                        node => format!("{v} on {node}"),
                    };
                    // Its ZFS replica: a copy on another node.
                    match str_of(&o.status, &["replica", "node"]) {
                        "" => at,
                        copy => format!("{at}, copy on {copy}"),
                    }
                }
            })
            .collect();
        field("volumes", volumes);

        // A replicated database: its log streamed from the primary's task to
        // each replica's.
        let r = &status["replication"];
        if let Some(primary) = r["primary"].as_str() {
            let members = r["members"].as_object();
            let task_of = |m: &str| -> String {
                members
                    .and_then(|ms| ms.get(m))
                    .and_then(|x| x["task"].as_str())
                    .unwrap_or(m)
                    .to_owned()
            };
            let mut streams: Vec<String> = members
                .into_iter()
                .flatten()
                .filter(|(m, x)| m.as_str() != primary && x["role"] == "replica")
                .map(|(m, x)| {
                    let to = task_of(m);
                    if x["streaming"].as_bool() == Some(true) {
                        let mode = if x["synchronous"].as_bool() == Some(true) {
                            "sync"
                        } else {
                            "async"
                        };
                        let lag = x["lag"]["bytes"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| x["lag"]["bytes"].as_u64().map(|b| b.to_string()));
                        match lag {
                            Some(b) => format!("{to} streaming ({mode}, {b} B behind)"),
                            None => format!("{to} streaming ({mode})"),
                        }
                    } else {
                        format!("{to} not streaming")
                    }
                })
                .collect();
            streams.sort();
            let mut line = vec![format!("primary {}", task_of(primary))];
            line.extend(streams);
            field("replication", line);
        }

        let allowed: Vec<String> = ns
            .reach
            .iter()
            .filter(|e| e.to == name && (e.from != name || e.from_job))
            .map(|e| {
                let from = if e.from.is_empty() {
                    "(other namespaces)".to_owned()
                } else if e.from_job {
                    format!("job/{}", e.from)
                } else {
                    e.from.clone()
                };
                let ports = if e.all_ports {
                    "all ports".to_owned()
                } else {
                    e.ports
                        .iter()
                        .map(|p| format!("{}/{}", p.port, p.protocol))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                format!("{from} {ports}")
            })
            .collect();
        field("may reach it", allowed);

        if let Some(seen) = ns.seen {
            let is_it = |e: &Option<pb::ConnectionEnd>| {
                e.as_ref()
                    .is_some_and(|e| e.kind == "service" && e.name == name)
            };
            let said = |e: &pb::ConnectionEdge, other: Option<&pb::ConnectionEnd>| {
                let via = match e.via.as_str() {
                    "" => String::new(),
                    via => format!(" via {via}"),
                };
                format!(
                    "{} {}/{}{via} x{}",
                    crate::cli::connection_end(other),
                    e.port,
                    e.protocol,
                    e.connections
                )
            };
            let into: Vec<String> = seen
                .iter()
                .filter(|e| is_it(&e.to))
                .map(|e| said(e, e.from.as_ref()))
                .collect();
            let from: Vec<String> = seen
                .iter()
                .filter(|e| is_it(&e.from) && !is_it(&e.to))
                .map(|e| said(e, e.to.as_ref()))
                .collect();
            field("seen in", into);
            field("seen out", from);
        }
        out.push(String::new());
    }
    // Volumes no service uses, so none above names them.
    let used: std::collections::BTreeSet<String> = ns.services.iter().flat_map(mounted).collect();
    let mut unused: Vec<&str> = ns
        .volumes
        .iter()
        .map(|v| v.metadata.name.as_str())
        .filter(|v| !used.contains(*v))
        .collect();
    unused.sort();
    if !unused.is_empty() {
        out.push(format!("volumes no service uses: {}", unused.join(", ")));
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use legion_api::Kind;

    use super::*;

    fn object(kind: Kind, name: &str, spec: Value, status: Value) -> Object {
        let mut o = Object::new(kind, "shop", name, spec);
        o.status = status;
        o
    }

    #[test]
    fn a_namespace_reads_as_its_services_with_what_reaches_them() {
        let services = [
            object(
                Kind::Service,
                "web",
                serde_json::json!({
                    "endpoint": { "ports": [{ "port": 80, "publish": "ingress" }] },
                    "pod": { "volumes": [{ "name": "d", "volume": { "name": "data" } }] }
                }),
                serde_json::json!({
                    "ready": 2, "desired": 2,
                    "publishedPorts": [{ "port": 80, "publishedPort": 30080 }]
                }),
            ),
            object(
                Kind::Service,
                "db",
                serde_json::json!({ "endpoint": { "ports": [{ "port": 5432 }] }, "paused": true }),
                serde_json::json!({ "ready": 0, "desired": 1 }),
            ),
        ];
        let tasks = [
            object(
                Kind::Task,
                "web-1-1",
                serde_json::json!({ "service": "web", "node": "n1", "desiredState": "running" }),
                serde_json::json!({ "state": "running", "ip": "10.200.0.3" }),
            ),
            object(
                Kind::Task,
                "web-1-0",
                serde_json::json!({ "service": "web", "node": "n1", "desiredState": "shutdown" }),
                serde_json::json!({ "state": "shutdown" }),
            ),
        ];
        let routes = [object(
            Kind::Route,
            "site",
            serde_json::json!({ "host": "shop.example.org", "service": "web" }),
            Value::Null,
        )];
        let volumes = [
            object(
                Kind::Volume,
                "data",
                Value::Null,
                serde_json::json!({ "node": "n1" }),
            ),
            object(Kind::Volume, "spare", Value::Null, Value::Null),
        ];
        let reach = [
            pb::ReachEdge {
                from: "web".into(),
                to: "db".into(),
                all_ports: false,
                ports: vec![pb::ReachPort {
                    protocol: "tcp".into(),
                    port: 5432,
                }],
                from_job: false,
            },
            // A Job named as the Service is: still said, as a Job.
            pb::ReachEdge {
                from: "db".into(),
                to: "db".into(),
                all_ports: true,
                ports: vec![],
                from_job: true,
            },
        ];
        let end = |kind: &str, name: &str| {
            Some(pb::ConnectionEnd {
                kind: kind.into(),
                name: name.into(),
            })
        };
        let seen = [pb::ConnectionEdge {
            from: end("outside", ""),
            to: end("service", "web"),
            protocol: "tcp".into(),
            port: 80,
            via: "published".into(),
            connections: 3,
            clients: 2,
        }];
        let ns = Namespace {
            services: &services,
            tasks: &tasks,
            routes: &routes,
            volumes: &volumes,
            reach: &reach,
            seen: Some(&seen),
        };
        assert_eq!(
            lines(&ns),
            [
                "db  0/1 ready, paused",
                "  ports         5432/tcp",
                "  may reach it  web 5432/tcp; job/db all ports",
                "",
                "web  2/2 ready",
                "  ports         80/tcp, published :30080 on every node",
                "  routes        shop.example.org/ (Route site)",
                "  tasks         web-1-1 running on n1 10.200.0.3",
                "  volumes       data on n1",
                "  seen in       (outside) 80/tcp via published x3",
                "",
                "volumes no service uses: spare",
            ]
        );
    }

    #[test]
    fn a_stateful_services_members_show_their_own_volumes() {
        let services = [object(
            Kind::Service,
            "pg",
            serde_json::json!({
                "mode": "stateful",
                "replicas": 2,
                "pod": { "volumes": [{ "name": "data", "claim": { "size": "1Gi" } }] }
            }),
            serde_json::json!({
                "ready": 2, "desired": 2,
                "replication": {
                    "primary": "pg-0",
                    "members": {
                        "pg-0": { "task": "pg-0-1", "role": "primary" },
                        "pg-1": {
                            "task": "pg-1-1", "role": "replica", "streaming": true,
                            "lag": { "bytes": "0" }
                        }
                    }
                }
            }),
        )];
        let volumes = [
            object(
                Kind::Volume,
                "data-pg-0",
                Value::Null,
                serde_json::json!({ "node": "n1", "replica": { "node": "n3" } }),
            ),
            object(
                Kind::Volume,
                "data-pg-1",
                Value::Null,
                serde_json::json!({ "node": "n2" }),
            ),
        ];
        let ns = Namespace {
            services: &services,
            tasks: &[],
            routes: &[],
            volumes: &volumes,
            reach: &[],
            seen: None,
        };
        assert_eq!(
            lines(&ns),
            [
                "pg  2/2 ready",
                "  volumes       data-pg-0 on n1, copy on n3; data-pg-1 on n2",
                "  replication   primary pg-0-1; pg-1-1 streaming (async, 0 B behind)"
            ]
        );
    }

    #[test]
    fn weighted_and_match_routes_appear_under_each_referenced_service() {
        let services = [
            object(
                Kind::Service,
                "web-v1",
                serde_json::json!({}),
                serde_json::json!({ "ready": 1, "desired": 1 }),
            ),
            object(
                Kind::Service,
                "web-v2",
                serde_json::json!({}),
                serde_json::json!({ "ready": 1, "desired": 1 }),
            ),
            object(
                Kind::Service,
                "web-qa",
                serde_json::json!({}),
                serde_json::json!({ "ready": 1, "desired": 1 }),
            ),
        ];
        let routes = [object(
            Kind::Route,
            "site",
            serde_json::json!({
                "host": "shop.example.org",
                "path": "/api",
                "backends": [
                    { "service": "web-v1", "weight": 80 },
                    { "service": "web-v2", "weight": 20 }
                ],
                "matches": [
                    { "headers": { "x-qa": "1" }, "service": "web-qa" }
                ]
            }),
            Value::Null,
        )];
        let ns = Namespace {
            services: &services,
            tasks: &[],
            routes: &routes,
            volumes: &[],
            reach: &[],
            seen: None,
        };
        assert_eq!(
            lines(&ns),
            [
                "web-qa  1/1 ready",
                "  routes        shop.example.org/api (Route site, match)",
                "",
                "web-v1  1/1 ready",
                "  routes        shop.example.org/api (Route site, 80%)",
                "",
                "web-v2  1/1 ready",
                "  routes        shop.example.org/api (Route site, 20%)",
            ]
        );
    }
}
