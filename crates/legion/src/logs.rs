//! `legion logs`: single-container streaming and multiplexed Service/Job/selector
//! tailing with deterministic ANSI prefixes and automatic rolling-update follow
//! (DESIGN.md §6.15).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::IsTerminal;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use legion_api::Kind;
use legion_api::task::{TaskSpec, TaskState, TaskStatus};
use legion_proto::v1::objects_client::ObjectsClient;
use legion_proto::v1::{ListRequest, Object as PbObject, WatchRequest, watch_event};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tonic::transport::Channel;

use crate::session::{LogChunk, LogStream, Target};

/// Readable ANSI foreground colors (skipping black/white/dim red for contrast).
const PALETTE: &[&str] = &[
    "\x1b[36m", // cyan
    "\x1b[32m", // green
    "\x1b[33m", // yellow
    "\x1b[35m", // magenta
    "\x1b[34m", // blue
    "\x1b[96m", // bright cyan
    "\x1b[92m", // bright green
    "\x1b[93m", // bright yellow
    "\x1b[95m", // bright magenta
];

const ANSI_RESET: &str = "\x1b[0m";

/// Arguments for `legion logs`.
pub struct LogsArgs {
    pub target: Option<String>,
    pub namespace: Option<String>,
    pub container: Option<String>,
    pub selector: Vec<String>,
    pub follow: bool,
    pub tail: Option<u32>,
    pub timestamps: bool,
    pub no_color: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerFilter {
    Service(String),
    Job(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiplexFilter {
    pub owner: Option<OwnerFilter>,
    pub selector: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogsMode {
    /// Legacy single-task (or bare service name picking one running task) stream.
    Single(String),
    /// Concurrent multi-task/multi-container multiplexed stream.
    Multiplex(MultiplexFilter),
}

/// Parses the positional target and `-l/--selector` flags into a [`LogsMode`].
pub fn parse_mode(target: Option<&str>, selectors: &[String]) -> anyhow::Result<LogsMode> {
    let selector = parse_selectors(selectors)?;
    match target {
        None => {
            if selector.is_empty() {
                bail!("specify a task, service/<name>, job/<name>, or -l/--selector key=value");
            }
            Ok(LogsMode::Multiplex(MultiplexFilter {
                owner: None,
                selector,
            }))
        }
        Some(raw) => {
            if let Some(svc) = raw
                .strip_prefix("service/")
                .or_else(|| raw.strip_prefix("svc/"))
            {
                if svc.is_empty() {
                    bail!("missing service name after {:?}", raw);
                }
                Ok(LogsMode::Multiplex(MultiplexFilter {
                    owner: Some(OwnerFilter::Service(svc.to_owned())),
                    selector,
                }))
            } else if let Some(job) = raw.strip_prefix("job/") {
                if job.is_empty() {
                    bail!("missing job name after {:?}", raw);
                }
                Ok(LogsMode::Multiplex(MultiplexFilter {
                    owner: Some(OwnerFilter::Job(job.to_owned())),
                    selector,
                }))
            } else if !selector.is_empty() {
                bail!(
                    "cannot combine single task {raw:?} with -l/--selector; use service/<name>, job/<name>, or omit the task name"
                );
            } else {
                Ok(LogsMode::Single(raw.to_owned()))
            }
        }
    }
}

fn parse_selectors(raw: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            bail!("selector {item:?} must be key=value");
        };
        if k.is_empty() {
            bail!("selector {item:?} has an empty key");
        }
        out.insert(k.to_owned(), v.to_owned());
    }
    Ok(out)
}

/// Deterministic FNV-1a 64-bit hash so a `(task, container)` gets the same ANSI
/// color across runs and platforms.
pub fn ansi_color_for(key: &str) -> &'static str {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

fn use_color(no_color: bool) -> bool {
    if no_color {
        return false;
    }
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    std::io::stdout().is_terminal()
}

pub fn format_prefix(task: &str, container: &str, color: bool) -> String {
    let key = format!("{task}/{container}");
    if color {
        format!("{}[{key}]{ANSI_RESET}", ansi_color_for(&key))
    } else {
        format!("[{key}]")
    }
}

pub fn format_timestamp_ms(at_ms: i64) -> String {
    let nanos: u128 = if at_ms > 0 {
        (at_ms as u128) * 1_000_000
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    };
    legion_api::clock::format_nanos(nanos)
}

pub fn format_line(prefix: Option<&str>, timestamps: bool, at_ms: i64, line: &str) -> String {
    match (timestamps, prefix) {
        (true, Some(p)) => format!("{} {p} {line}\n", format_timestamp_ms(at_ms)),
        (true, None) => format!("{} {line}\n", format_timestamp_ms(at_ms)),
        (false, Some(p)) => format!("{p} {line}\n"),
        (false, None) => format!("{line}\n"),
    }
}

/// Buffers raw bytes per stream (stdout/stderr) into complete UTF-8 lines so
/// concurrent streams never interleave mid-line.
#[derive(Default)]
struct LineSplitter {
    stdout_buf: Vec<u8>,
    stderr_buf: Vec<u8>,
}

impl LineSplitter {
    fn push_raw(&mut self, stderr: bool, data: &[u8]) -> Vec<String> {
        let buf = if stderr {
            &mut self.stderr_buf
        } else {
            &mut self.stdout_buf
        };
        buf.extend_from_slice(data);
        let mut lines = Vec::new();
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let mut raw = buf.drain(..=pos).collect::<Vec<u8>>();
            // Drop trailing '\n' and optional '\r'.
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            lines.push(String::from_utf8_lossy(&raw).into_owned());
        }
        lines
    }

    fn flush(&mut self) -> Vec<(bool, String)> {
        let mut out = Vec::new();
        for (stderr, buf) in [(false, &mut self.stdout_buf), (true, &mut self.stderr_buf)] {
            if !buf.is_empty() {
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                out.push((stderr, String::from_utf8_lossy(buf).into_owned()));
                buf.clear();
            }
        }
        out
    }
}

struct OutLine {
    stderr: bool,
    formatted: String,
}

/// Entry point for `legion logs`.
pub async fn run(channel: &Channel, args: LogsArgs) -> anyhow::Result<()> {
    let mode = parse_mode(args.target.as_deref(), &args.selector)?;
    match mode {
        LogsMode::Single(task) => run_single(channel, task, &args).await,
        LogsMode::Multiplex(filter) => run_multiplexed(channel, filter, &args).await,
    }
}

async fn run_single(channel: &Channel, task: String, args: &LogsArgs) -> anyhow::Result<()> {
    let target = Target {
        namespace: args.namespace.clone().unwrap_or_default(),
        task,
        container: args.container.clone().unwrap_or_default(),
    };
    if !args.timestamps {
        return crate::session::logs(channel, &target, args.follow, args.tail).await;
    }
    let mut stream = LogStream::open_timed(channel, &target, args.follow, args.tail, true).await?;
    let (mut stdout, mut stderr) = (tokio::io::stdout(), tokio::io::stderr());
    let mut split = LineSplitter::default();
    while let Some(chunk) = stream.next_chunk().await? {
        match chunk {
            LogChunk::Line {
                stderr: is_err,
                data,
                at_ms,
            } => {
                let text = trim_line_end(&data);
                let out = format_line(None, true, at_ms, &text);
                write_out(&mut stdout, &mut stderr, is_err, out.as_bytes()).await?;
            }
            LogChunk::Raw {
                stderr: is_err,
                data,
            } => {
                for line in split.push_raw(is_err, &data) {
                    let out = format_line(None, true, 0, &line);
                    write_out(&mut stdout, &mut stderr, is_err, out.as_bytes()).await?;
                }
            }
        }
    }
    for (is_err, line) in split.flush() {
        let out = format_line(None, true, 0, &line);
        write_out(&mut stdout, &mut stderr, is_err, out.as_bytes()).await?;
    }
    Ok(())
}

async fn write_out(
    stdout: &mut tokio::io::Stdout,
    stderr: &mut tokio::io::Stderr,
    is_err: bool,
    bytes: &[u8],
) -> anyhow::Result<()> {
    if is_err {
        stderr.write_all(bytes).await?;
        stderr.flush().await?;
    } else {
        stdout.write_all(bytes).await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn trim_line_end(data: &[u8]) -> String {
    let mut slice = data;
    if slice.ends_with(b"\n") {
        slice = &slice[..slice.len() - 1];
    }
    if slice.ends_with(b"\r") {
        slice = &slice[..slice.len() - 1];
    }
    String::from_utf8_lossy(slice).into_owned()
}

/// Checks whether a Task object matches the filter and returns its container
/// names if it is scheduled and ready to open a log stream for.
fn match_task(
    obj: &PbObject,
    ns: &str,
    filter: &MultiplexFilter,
    owner_labels: &HashMap<(bool, String), BTreeMap<String, String>>,
    container_filter: Option<&str>,
) -> Option<(String, String, Vec<String>, bool)> {
    if obj.namespace != ns {
        return None;
    }
    let spec: TaskSpec = serde_json::from_slice(&obj.spec_json).ok()?;
    match &filter.owner {
        Some(OwnerFilter::Service(svc)) if spec.job || spec.service != *svc => return None,
        Some(OwnerFilter::Job(job)) if !spec.job || spec.service != *job => return None,
        _ => {}
    }
    if !filter.selector.is_empty() {
        let mut effective: BTreeMap<&str, &str> = BTreeMap::new();
        if let Some(ol) = owner_labels.get(&(spec.job, spec.service.clone())) {
            for (k, v) in ol {
                effective.insert(k.as_str(), v.as_str());
            }
        }
        for (k, v) in &obj.labels {
            effective.insert(k.as_str(), v.as_str());
        }
        for (k, v) in &filter.selector {
            if effective.get(k.as_str()) != Some(&v.as_str()) {
                return None;
            }
        }
    }
    if spec.node.is_empty() {
        return None;
    }
    let status: TaskStatus = serde_json::from_slice(&obj.status_json).unwrap_or_default();
    if !matches!(
        status.state,
        TaskState::Starting | TaskState::Running | TaskState::Complete | TaskState::Failed
    ) {
        return None;
    }
    let mut containers = Vec::new();
    for c in spec
        .pod
        .init_containers
        .iter()
        .chain(spec.pod.containers.iter())
    {
        if let Some(want) = container_filter
            && c.name != want
        {
            continue;
        }
        if !containers.iter().any(|n| n == &c.name) {
            containers.push(c.name.clone());
        }
    }
    if containers.is_empty() {
        return None;
    }
    let starting = status.state == TaskState::Starting;
    let uid = if obj.uid.is_empty() {
        obj.name.clone()
    } else {
        obj.uid.clone()
    };
    Some((uid, obj.name.clone(), containers, starting))
}

async fn load_owner_labels(
    objects: &mut ObjectsClient<Channel>,
    ns: &str,
) -> anyhow::Result<HashMap<(bool, String), BTreeMap<String, String>>> {
    let mut map = HashMap::new();
    for (is_job, kind) in [(false, Kind::Service), (true, Kind::Job)] {
        let resp = objects
            .list(ListRequest {
                kind: kind.to_string(),
                namespace: ns.to_owned(),
                ..Default::default()
            })
            .await
            .with_context(|| format!("listing {kind} in {ns}"))?
            .into_inner();
        for o in resp.objects {
            let labels: BTreeMap<String, String> = o.labels.into_iter().collect();
            map.insert((is_job, o.name), labels);
        }
    }
    Ok(map)
}

async fn run_multiplexed(
    channel: &Channel,
    filter: MultiplexFilter,
    args: &LogsArgs,
) -> anyhow::Result<()> {
    let ns = args.namespace.clone().unwrap_or_else(|| "default".into());
    let color = use_color(args.no_color);
    let mut objects = ObjectsClient::new(channel.clone());

    let mut owner_labels = if !filter.selector.is_empty() {
        load_owner_labels(&mut objects, &ns).await?
    } else {
        HashMap::new()
    };

    let list = objects
        .list(ListRequest {
            kind: Kind::Task.to_string(),
            namespace: ns.clone(),
            ..Default::default()
        })
        .await
        .with_context(|| format!("listing Tasks in {ns}"))?
        .into_inner();
    let mut version = list.version;

    // Single writer task ensures atomic line output with immediate flushing.
    let (tx, mut rx) = mpsc::channel::<OutLine>(2048);
    let writer: JoinHandle<anyhow::Result<()>> = tokio::spawn(async move {
        let (mut stdout, mut stderr) = (tokio::io::stdout(), tokio::io::stderr());
        while let Some(line) = rx.recv().await {
            if write_out(
                &mut stdout,
                &mut stderr,
                line.stderr,
                line.formatted.as_bytes(),
            )
            .await
            .is_err()
            {
                // Broken pipe or closed stdout: stop streaming cleanly.
                break;
            }
        }
        Ok(())
    });

    let mut active: HashSet<(String, String)> = HashSet::new();
    let mut readers: Vec<JoinHandle<()>> = Vec::new();

    let spawn_for_task = |obj: &PbObject,
                          tail: Option<u32>,
                          retry_open: bool,
                          owner_labels: &HashMap<(bool, String), BTreeMap<String, String>>,
                          active: &mut HashSet<(String, String)>,
                          readers: &mut Vec<JoinHandle<()>>| {
        let Some((uid, task_name, containers, starting)) =
            match_task(obj, &ns, &filter, owner_labels, args.container.as_deref())
        else {
            return;
        };
        for container in containers {
            if !active.insert((uid.clone(), container.clone())) {
                continue;
            }
            let ch = channel.clone();
            let tx = tx.clone();
            let ns = ns.clone();
            let task = task_name.clone();
            let prefix = format_prefix(&task, &container, color);
            let follow = args.follow;
            let timestamps = args.timestamps;
            let allow_retry = follow && (retry_open || starting);
            readers.push(tokio::spawn(async move {
                stream_container(
                    ch,
                    Target {
                        namespace: ns,
                        task,
                        container,
                    },
                    prefix,
                    follow,
                    tail,
                    timestamps,
                    allow_retry,
                    tx,
                )
                .await;
            }));
        }
    };

    for obj in &list.objects {
        spawn_for_task(
            obj,
            args.tail,
            false,
            &owner_labels,
            &mut active,
            &mut readers,
        );
    }

    if !args.follow {
        drop(tx);
        for h in readers {
            let _ = h.await;
        }
        let _ = writer.await;
        return Ok(());
    }

    // Follow mode: watch Objects for replacement tasks (e.g. rolling updates)
    // and newly created tasks, spawning readers with `tail: None` so zero
    // startup lines of new replicas are missed.
    let watch_kind = if filter.selector.is_empty() {
        Kind::Task.to_string()
    } else {
        // Watch all kinds so Service/Job label updates are tracked alongside Tasks.
        String::new()
    };

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    'watch_loop: loop {
        // Periodically prune finished reader handles to keep memory bounded.
        readers.retain(|h| !h.is_finished());
        if tx.is_closed() {
            break 'watch_loop;
        }

        let stream_res = tokio::select! {
            _ = &mut ctrl_c => break 'watch_loop,
            r = objects.watch(WatchRequest {
                kind: watch_kind.clone(),
                from_version: version,
            }) => r,
        };
        let mut stream = match stream_res {
            Ok(resp) => resp.into_inner(),
            Err(status) => {
                if status.code() == tonic::Code::Aborted {
                    // Store compacted or snapshot reset: re-list cleanly.
                    if !filter.selector.is_empty()
                        && let Ok(ol) = load_owner_labels(&mut objects, &ns).await
                    {
                        owner_labels = ol;
                    }
                    if let Ok(resp) = objects
                        .list(ListRequest {
                            kind: Kind::Task.to_string(),
                            namespace: ns.clone(),
                            ..Default::default()
                        })
                        .await
                    {
                        let inner = resp.into_inner();
                        version = inner.version;
                        for obj in &inner.objects {
                            spawn_for_task(
                                obj,
                                None,
                                true,
                                &owner_labels,
                                &mut active,
                                &mut readers,
                            );
                        }
                    }
                }
                tokio::select! {
                    _ = &mut ctrl_c => break 'watch_loop,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => continue 'watch_loop,
                }
            }
        };

        loop {
            let next = tokio::select! {
                _ = &mut ctrl_c => break 'watch_loop,
                msg = stream.message() => msg,
            };
            match next {
                Ok(Some(ev)) => {
                    let ev_type = ev.r#type();
                    if let Some(obj) = ev.object {
                        if obj.version > version {
                            version = obj.version;
                        }
                        if obj.namespace != ns {
                            continue;
                        }
                        match obj.kind.as_str() {
                            "Service" | "Job" if !filter.selector.is_empty() => {
                                let is_job = obj.kind == "Job";
                                if ev_type == watch_event::Type::Delete {
                                    owner_labels.remove(&(is_job, obj.name));
                                } else {
                                    owner_labels.insert(
                                        (is_job, obj.name),
                                        obj.labels.into_iter().collect(),
                                    );
                                }
                            }
                            "Task" if ev_type != watch_event::Type::Delete => {
                                spawn_for_task(
                                    &obj,
                                    None,
                                    true,
                                    &owner_labels,
                                    &mut active,
                                    &mut readers,
                                );
                            }
                            _ => {}
                        }
                    }
                }
                Ok(None) | Err(_) => {
                    tokio::select! {
                        _ = &mut ctrl_c => break 'watch_loop,
                        _ = tokio::time::sleep(Duration::from_millis(300)) => break,
                    }
                }
            }
        }
    }

    for h in readers {
        h.abort();
    }
    drop(tx);
    let _ = writer.await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn stream_container(
    channel: Channel,
    target: Target,
    prefix: String,
    follow: bool,
    tail: Option<u32>,
    timestamps: bool,
    retry_open: bool,
    tx: mpsc::Sender<OutLine>,
) {
    let mut attempt = 0u32;
    let mut got_any_chunk = false;

    loop {
        if tx.is_closed() {
            return;
        }
        let mut stream =
            match LogStream::open_timed(&channel, &target, follow, tail, timestamps).await {
                Ok(s) => s,
                Err(_) if retry_open && !got_any_chunk && attempt < 60 => {
                    attempt += 1;
                    let backoff_ms = match attempt {
                        1..=4 => 200,
                        5..=12 => 350,
                        _ => 500,
                    };
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }
                Err(_) => return,
            };

        let mut split = LineSplitter::default();
        let mut retryable_err = false;
        loop {
            match stream.next_chunk().await {
                Ok(Some(chunk)) => {
                    got_any_chunk = true;
                    match chunk {
                        LogChunk::Line {
                            stderr,
                            data,
                            at_ms,
                        } => {
                            let text = trim_line_end(&data);
                            let formatted = format_line(Some(&prefix), timestamps, at_ms, &text);
                            if tx.send(OutLine { stderr, formatted }).await.is_err() {
                                return;
                            }
                        }
                        LogChunk::Raw { stderr, data } => {
                            for line in split.push_raw(stderr, &data) {
                                let formatted = format_line(Some(&prefix), timestamps, 0, &line);
                                if tx.send(OutLine { stderr, formatted }).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(_) if retry_open && !got_any_chunk && attempt < 60 => {
                    // Pods.Session is bidirectional streaming: an unavailable or
                    // not-yet-started container reports its error on the first
                    // inbound frame rather than when opening the stream.
                    retryable_err = true;
                    break;
                }
                Err(_) => break,
            }
        }

        if retryable_err {
            attempt += 1;
            let backoff_ms = match attempt {
                1..=4 => 200,
                5..=12 => 350,
                _ => 500,
            };
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            continue;
        }

        for (stderr, line) in split.flush() {
            let formatted = format_line(Some(&prefix), timestamps, 0, &line);
            let _ = tx.send(OutLine { stderr, formatted }).await;
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mode_handles_single_service_job_and_selector() {
        assert_eq!(
            parse_mode(Some("web-1-abc"), &[]).unwrap(),
            LogsMode::Single("web-1-abc".into())
        );
        assert_eq!(
            parse_mode(Some("service/web"), &[]).unwrap(),
            LogsMode::Multiplex(MultiplexFilter {
                owner: Some(OwnerFilter::Service("web".into())),
                selector: BTreeMap::new(),
            })
        );
        assert_eq!(
            parse_mode(Some("svc/api"), &[]).unwrap(),
            LogsMode::Multiplex(MultiplexFilter {
                owner: Some(OwnerFilter::Service("api".into())),
                selector: BTreeMap::new(),
            })
        );
        assert_eq!(
            parse_mode(Some("job/migrate"), &[]).unwrap(),
            LogsMode::Multiplex(MultiplexFilter {
                owner: Some(OwnerFilter::Job("migrate".into())),
                selector: BTreeMap::new(),
            })
        );
        assert_eq!(
            parse_mode(None, &["app=web".into(), "tier=fe".into()]).unwrap(),
            LogsMode::Multiplex(MultiplexFilter {
                owner: None,
                selector: BTreeMap::from([
                    ("app".into(), "web".into()),
                    ("tier".into(), "fe".into()),
                ]),
            })
        );
        assert!(parse_mode(None, &[]).is_err());
        assert!(parse_mode(Some("service/"), &[]).is_err());
        assert!(parse_mode(Some("job/"), &[]).is_err());
        assert!(parse_mode(Some("web-1"), &["app=web".into()]).is_err());
        assert!(parse_mode(None, &["bad-selector".into()]).is_err());
    }

    #[test]
    fn ansi_color_is_deterministic_and_no_color_strips_escapes() {
        let c1 = ansi_color_for("web-1-abc/app");
        let c2 = ansi_color_for("web-1-abc/app");
        assert_eq!(c1, c2);
        assert!(c1.starts_with("\x1b["));

        let plain = format_prefix("web-1-abc", "app", false);
        assert_eq!(plain, "[web-1-abc/app]");
        assert!(!plain.contains('\x1b'));

        let colored = format_prefix("web-1-abc", "app", true);
        assert!(colored.contains("[web-1-abc/app]"));
        assert!(colored.ends_with(ANSI_RESET));
    }

    #[test]
    fn line_splitter_buffers_partial_chunks_and_strips_crlf() {
        let mut s = LineSplitter::default();
        assert!(s.push_raw(false, b"hel").is_empty());
        assert_eq!(
            s.push_raw(false, b"lo\r\nworld\npart"),
            vec!["hello".to_owned(), "world".to_owned()]
        );
        // Stderr is buffered independently of stdout.
        assert_eq!(s.push_raw(true, b"err1\n"), vec!["err1".to_owned()]);
        assert_eq!(s.flush(), vec![(false, "part".to_owned())]);
    }

    #[test]
    fn format_line_supports_timestamps_and_prefix() {
        let l = format_line(Some("[t1/app]"), false, 0, "hello");
        assert_eq!(l, "[t1/app] hello\n");

        let lt = format_line(Some("[t1/app]"), true, 1_700_000_000_123, "hello");
        assert!(lt.starts_with("2023-11-14T22:13:20.123000000Z [t1/app] hello\n"));
    }

    #[test]
    fn match_task_merges_owner_and_task_labels_and_skips_pending() {
        let spec = serde_json::json!({
            "service": "web",
            "serviceUid": "s1",
            "serviceGeneration": 1,
            "node": "n1",
            "pod": {
                "initContainers": [{"name": "init", "image": "a:1"}],
                "containers": [{"name": "app", "image": "a:1"}, {"name": "sidecar", "image": "b:1"}]
            }
        });
        let running = serde_json::json!({"state": "running"});
        let pending = serde_json::json!({"state": "pending"});

        let obj = PbObject {
            kind: "Task".into(),
            namespace: "shop".into(),
            name: "web-1-abc".into(),
            uid: "u1".into(),
            labels: HashMap::from([("version".into(), "v2".into())]),
            spec_json: serde_json::to_vec(&spec).unwrap(),
            status_json: serde_json::to_vec(&running).unwrap(),
            ..Default::default()
        };
        let owners = HashMap::from([(
            (false, "web".into()),
            BTreeMap::from([
                ("app".into(), "web".into()),
                ("version".into(), "v1".into()),
            ]),
        )]);
        let filter = MultiplexFilter {
            owner: None,
            selector: BTreeMap::from([
                ("app".into(), "web".into()),
                ("version".into(), "v2".into()),
            ]),
        };

        let m = match_task(&obj, "shop", &filter, &owners, None).expect("matched");
        assert_eq!(m.0, "u1");
        assert_eq!(m.1, "web-1-abc");
        assert_eq!(m.2, vec!["init", "app", "sidecar"]);

        // Container filter narrows to one container.
        let m_one = match_task(&obj, "shop", &filter, &owners, Some("sidecar")).expect("matched");
        assert_eq!(m_one.2, vec!["sidecar"]);

        // Pending task is skipped until scheduled/starting.
        let mut obj_pending = obj.clone();
        obj_pending.status_json = serde_json::to_vec(&pending).unwrap();
        assert!(match_task(&obj_pending, "shop", &filter, &owners, None).is_none());
    }
}
