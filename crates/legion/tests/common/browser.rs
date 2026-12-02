//! A headless Chromium as the console's lab tests drive it: the program in
//! `LEGION_BROWSER`, spoken to over the DevTools protocol on a pipe
//! (`--remote-debugging-pipe`: commands to its descriptor 3, answers and
//! events from its descriptor 4, each message ending in a NUL), with one
//! page. Each [`Browser`] has a profile of its own, so its own cookies:
//! one per user signed in.
//!
//! Pages are found as a user finds them: buttons by their text, fields by
//! their label. Dialogs (`confirm`) are answered yes.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// What every expression the tests evaluate may use: `H.button(text)` the
/// visible button, link styled as one, or tab whose text is `text`;
/// `H.field(label)` the control labelled `label`, by its `aria-label` or a
/// `<label>` it is in or named by; `H.text()` the page's text.
const HELPERS: &str = r#"
const H = {
  shown: (e) => !!(e.offsetWidth || e.offsetHeight || e.getClientRects().length),
  button: (t) =>
    [...document.querySelectorAll('button, a.button, [role=tab]')]
      .filter(H.shown)
      .find((e) => e.innerText.trim() === t),
  field: (l) =>
    [...document.querySelectorAll(`[aria-label="${l}"]`)].find(H.shown) ??
    H.labelled(
      [...document.querySelectorAll('label')]
        .filter(H.shown)
        .find((x) => x.innerText.trim() === l)
    ),
  // The control a label names: the one inside it, or the one it is for.
  labelled: (x) =>
    x && (x.querySelector('input, select, textarea') ?? (x.htmlFor ? document.getElementById(x.htmlFor) : undefined)),
  text: () => document.body.innerText,
};
"#;

/// `https://authority/path` as `(authority, path)`.
fn path_of(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix("https://")?.split_once('/')
}

/// The console's scripts a page's syntax errors (or its build files
/// answered with an error) name, each fetched again here with curl and set
/// against the build's own file: `(url, intact)`. Intact, the console
/// served it right and the browser spoilt it: the lab's Chromium, Linux's
/// under FreeBSD's Linux ABI, now and then hands a page a script cut short
/// ("Unexpected end of input"), garbled, or another response's body, which
/// TLS rules out on the way. Host names the browser was given
/// (`--host-resolver-rules`, as `(host, ip)` in `maps`) are given to curl
/// alike.
fn scripts_fetched_again(errors: &[String], maps: &[(String, String)]) -> Vec<(String, bool)> {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../legion-console/dist");
    let mut out = Vec::new();
    for e in errors
        .iter()
        .filter(|e| e.starts_with("SyntaxError") || e.starts_with("NotFound"))
    {
        // `(at https://host:port/path:line:column)`: the URL is the first
        // three parts.
        let Some((_, at)) = e.rsplit_once("(at ") else {
            continue;
        };
        let url = at.split(':').take(3).collect::<Vec<_>>().join(":");
        let Some((authority, path)) = path_of(&url) else {
            continue;
        };
        let mut curl = Command::new("curl");
        curl.arg("-sk");
        if let Some((host, port)) = authority.rsplit_once(':') {
            for (_, ip) in maps.iter().filter(|(h, _)| h == host) {
                curl.args(["--resolve", &format!("{host}:{port}:{ip}")]);
            }
        }
        let served = curl.arg(url.as_str()).output();
        let built = std::fs::read(dist.join(path));
        let intact = matches!((served, built), (Ok(s), Ok(b)) if s.stdout == b);
        out.push((url, intact));
    }
    out
}

pub struct Browser {
    child: Child,
    to: File,
    from: Receiver<Value>,
    next: u64,
    session: String,
    /// Where downloads land.
    pub downloads: PathBuf,
    /// The downloads `downloaded` has given, which it won't give again.
    taken: Vec<PathBuf>,
    /// Errors the page reported (exceptions, `console.error`), for a failure's message.
    pub errors: Vec<String>,
    /// Host names mapped to addresses, as the browser was told.
    maps: Vec<(String, String)>,
    /// The console's build files the page loaded: `(url, request id)`, for
    /// what the browser received of one it then could not parse.
    requests: Vec<(String, String)>,
}

fn pipe() -> (RawFd, RawFd) {
    let mut fds = [0; 2];
    assert_eq!(
        unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) },
        0,
        "pipe"
    );
    (fds[0], fds[1])
}

impl Browser {
    /// Starts the browser with its profile, downloads and log in `dir`.
    pub fn start(dir: &Path) -> Browser {
        Browser::start_with(dir, &[])
    }

    /// [`Self::start`], with more of Chromium's flags (host names mapped to
    /// the lab's addresses, say).
    pub fn start_with(dir: &Path, flags: &[&str]) -> Browser {
        let program = std::env::var("LEGION_BROWSER").expect("set LEGION_BROWSER");
        std::fs::create_dir_all(dir).unwrap();
        let downloads = dir.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let log = File::create(dir.join("browser.log")).unwrap();
        let (cmd_r, cmd_w) = pipe();
        let (out_r, out_w) = pipe();
        let mut command = Command::new(program);
        command
            .args([
                "--headless=new",
                // Run as root on the lab, where Chromium's sandbox refuses.
                "--no-sandbox",
                "--disable-gpu",
                "--no-first-run",
                "--remote-debugging-pipe",
                // The console's certificate is of the cluster's own CA.
                "--ignore-certificate-errors",
                "--window-size=1400,1000",
                // One process: on the lab's FreeBSD VMs Chromium (Linux's
                // and FreeBSD's own alike) now and then hands a page another
                // response's body at this one's length (a module that is a
                // font's CSS, an SVG, the next icon), as what it received
                // shows, the console's copies intact and the HTTP cache off
                // alike; the body crosses from the network service to the
                // page's process through shared memory passed between them.
                "--single-process",
            ])
            .args(flags)
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        // Its descriptors 3 and 4, copied above the others first so that a
        // pipe already on 3 or 4 is not closed by the other's dup2.
        unsafe {
            command.pre_exec(move || {
                let r = libc::fcntl(cmd_r, libc::F_DUPFD, 10);
                let w = libc::fcntl(out_w, libc::F_DUPFD, 10);
                if r < 0 || w < 0 || libc::dup2(r, 3) < 0 || libc::dup2(w, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("starting the browser");
        unsafe {
            libc::close(cmd_r);
            libc::close(out_w);
        }
        let to = unsafe { File::from_raw_fd(cmd_w) };
        let from = unsafe { File::from_raw_fd(out_r) };
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(from);
            loop {
                let mut buf = Vec::new();
                match reader.read_until(0, &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        buf.pop();
                        if let Ok(v) = serde_json::from_slice::<Value>(&buf)
                            && tx.send(v).is_err()
                        {
                            return;
                        }
                    }
                }
            }
        });
        // `MAP host ip` rules, for curl to reach the same addresses.
        let maps = flags
            .iter()
            .filter_map(|f| f.strip_prefix("--host-resolver-rules="))
            .flat_map(|rules| rules.split(','))
            .filter_map(
                |rule| match rule.split_whitespace().collect::<Vec<_>>()[..] {
                    ["MAP", host, ip] => Some((host.to_owned(), ip.to_owned())),
                    _ => None,
                },
            )
            .collect();
        let mut b = Browser {
            child,
            to,
            from: rx,
            next: 0,
            session: String::new(),
            downloads,
            taken: Vec::new(),
            errors: Vec::new(),
            maps,
            requests: Vec::new(),
        };
        let target = b.call("Target.createTarget", json!({ "url": "about:blank" }));
        let attached = b.call(
            "Target.attachToTarget",
            json!({ "targetId": target["targetId"], "flatten": true }),
        );
        b.session = attached["sessionId"]
            .as_str()
            .expect("a session")
            .to_owned();
        b.call(
            "Browser.setDownloadBehavior",
            json!({ "behavior": "allow", "downloadPath": b.downloads }),
        );
        b.page("Page.enable", json!({}));
        b.page("Runtime.enable", json!({}));
        b.page("Network.enable", json!({}));
        b.page(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "window.confirm = () => true;" }),
        );
        b
    }

    fn send(&mut self, method: &str, params: Value, session: bool) -> Value {
        match self.send_try(method, params, session) {
            Ok(v) => v,
            Err(e) => panic!("{method}: {e}"),
        }
    }

    /// [`Self::send`], with the browser's refusal returned.
    fn send_try(&mut self, method: &str, params: Value, session: bool) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if session {
            msg["sessionId"] = json!(self.session);
        }
        let mut bytes = serde_json::to_vec(&msg).unwrap();
        bytes.push(0);
        self.to.write_all(&bytes).expect("writing to the browser");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let v = match self.from.recv_timeout(left) {
                Ok(v) => v,
                Err(RecvTimeoutError::Timeout) => panic!("the browser did not answer {method}"),
                Err(RecvTimeoutError::Disconnected) => panic!("the browser ended during {method}"),
            };
            if v["id"] == id {
                if let Some(e) = v.get("error") {
                    return Err(e.clone());
                }
                return Ok(v["result"].clone());
            }
            self.event(&v);
        }
    }

    /// Keeps what the page reports going wrong.
    fn event(&mut self, v: &Value) {
        match v["method"].as_str() {
            Some("Runtime.exceptionThrown") => {
                // Where, too: a script that arrived cut short says only
                // "Invalid or unexpected token" otherwise.
                let d = &v["params"]["exceptionDetails"];
                let what = d["exception"]["description"]
                    .as_str()
                    .or(d["text"].as_str())
                    .unwrap_or("an exception");
                let url = d["url"].as_str().unwrap_or("?");
                self.errors.push(format!(
                    "{what} (at {url}:{}:{})",
                    d["lineNumber"].as_i64().map_or(-1, |n| n + 1),
                    d["columnNumber"].as_i64().map_or(-1, |n| n + 1),
                ));
            }
            // A file of the console's build answered with an error: what
            // the browser asked for is not what the console has (a 404 for
            // a path the browser mangled), which the page itself may only
            // show as a blank.
            Some("Network.responseReceived") => {
                let r = &v["params"]["response"];
                let (url, status) = (r["url"].as_str().unwrap_or(""), r["status"].as_i64());
                if url.contains("/_app/")
                    && let Some(id) = v["params"]["requestId"].as_str()
                {
                    self.requests.retain(|(u, _)| u != url);
                    self.requests.push((url.to_owned(), id.to_owned()));
                }
                if url.contains("/_app/") && status.is_some_and(|s| s >= 400) {
                    self.errors.push(format!(
                        "NotFound: the console answered {} (at {url}:0:0)",
                        status.unwrap_or(0)
                    ));
                }
            }
            Some("Runtime.consoleAPICalled") if v["params"]["type"] == "error" => {
                let args: Vec<String> = v["params"]["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        a["value"]
                            .as_str()
                            .or(a["description"].as_str())
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect();
                self.errors.push(args.join(" "));
            }
            _ => {}
        }
    }

    /// A browser-wide command.
    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(method, params, false)
    }

    /// A command to the page.
    pub fn page(&mut self, method: &str, params: Value) -> Value {
        self.send(method, params, true)
    }

    /// [`Self::page`], `None` where the page refuses it.
    fn page_try(&mut self, method: &str, params: Value) -> Option<Value> {
        self.send_try(method, params, true).ok()
    }

    /// Opens `url` and waits for its document to load.
    pub fn goto(&mut self, url: &str) {
        // Chrome aborts a navigation begun as it sees the network change
        // (`ERR_NETWORK_CHANGED`, as after the console test's offline
        // emulation is lifted, seen 2026-11-30): the same navigation
        // made again a moment later loads. Any other error is the page's.
        let mut tries = 0;
        loop {
            let r = self.page("Page.navigate", json!({ "url": url }));
            match r.get("errorText").and_then(Value::as_str) {
                None => break,
                Some(e) if e.contains("ERR_NETWORK_CHANGED") && tries < 5 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                Some(e) => panic!("opening {url}: {e}"),
            }
        }
        self.until(&format!("{url} loaded"), 30, |b| {
            b.eval("document.readyState === 'complete'") == json!(true)
        });
    }

    /// The value of `expr`, awaited, with [`HELPERS`] in scope.
    pub fn eval(&mut self, expr: &str) -> Value {
        let source = format!("(async () => {{ {HELPERS} return ({expr}); }})()");
        let r = self.page(
            "Runtime.evaluate",
            json!({ "expression": source, "awaitPromise": true, "returnByValue": true }),
        );
        if let Some(e) = r.get("exceptionDetails") {
            panic!("evaluating {expr}: {e}");
        }
        r["result"]["value"].clone()
    }

    /// The page's text, as a user reads it.
    pub fn text(&mut self) -> String {
        self.eval("H.text()")
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// What the browser received of the build file at `url`, set against
    /// the build: "intact", or where it first differs and how long it was.
    fn received(&mut self, url: &str) -> String {
        use base64::Engine as _;
        let Some((_, id)) = self.requests.iter().find(|(u, _)| u == url).cloned() else {
            return "not seen".into();
        };
        let r = self.page_try("Network.getResponseBody", json!({ "requestId": id }));
        let Some(r) = r else {
            return "its body no longer held".into();
        };
        let body = r["body"].as_str().unwrap_or_default();
        let got = if r["base64Encoded"] == json!(true) {
            base64::engine::general_purpose::STANDARD
                .decode(body)
                .unwrap_or_default()
        } else {
            body.as_bytes().to_vec()
        };
        let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../legion-console/dist");
        let Some(built) = path_of(url).and_then(|(_, p)| std::fs::read(dist.join(p)).ok()) else {
            return "not in the build".into();
        };
        if got == built {
            return "intact".into();
        }
        let at = got
            .iter()
            .zip(&built)
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(built.len()));
        let near = |b: &[u8]| {
            String::from_utf8_lossy(&b[at.saturating_sub(8)..(at + 8).min(b.len())]).into_owned()
        };
        format!(
            "{} bytes of {}, first differing at byte {at}: {:?} for {:?}",
            got.len(),
            built.len(),
            near(&got),
            near(&built)
        )
    }

    /// Waits up to `secs` for `f`, failing with what the page shows.
    pub fn until(&mut self, what: &str, secs: u64, mut f: impl FnMut(&mut Browser) -> bool) {
        let mut deadline = Instant::now() + Duration::from_secs(secs);
        // The lab's Chromium (Linux's under the Linux ABI, and FreeBSD's
        // own alike) now and then fails to parse a script the console served
        // intact (cut short, a byte changed, once another body): a reload
        // fetches it afresh. A reload a page needs again and again is still
        // a failure. What the browser received of each says where it went
        // wrong: on the way, or in the browser.
        let mut reloads = 0;
        while !f(self) {
            if Instant::now() > deadline {
                let scripts = scripts_fetched_again(&self.errors, &self.maps);
                let received: Vec<String> =
                    scripts.iter().map(|(url, _)| self.received(url)).collect();
                // Spoilt by the browser, served right: loaded again, up to
                // three times.
                if reloads < 3 && !scripts.is_empty() && scripts.iter().all(|(_, ok)| *ok) {
                    reloads += 1;
                    eprintln!(
                        "the browser spoilt {:?}, which the console serves intact: reload {reloads} ({:?});                          the browser received {received:?}",
                        scripts.iter().map(|(u, _)| u).collect::<Vec<_>>(),
                        self.errors
                    );
                    self.errors.clear();
                    self.page("Page.reload", json!({ "ignoreCache": true }));
                    deadline = Instant::now() + Duration::from_secs(secs);
                    continue;
                }
                let text = self.text();
                panic!(
                    "{what} within {secs} s; the page shows:\n{text}\npage errors: {:?}\n\
                     scripts fetched again, intact as built: {scripts:?}
                     what the browser received of each: {received:?}",
                    self.errors
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits for the page to show `what`.
    pub fn shows(&mut self, what: &str, secs: u64) {
        self.until(&format!("the page shows {what:?}"), secs, |b| {
            b.text().contains(what)
        });
    }

    /// The button with the text `t`: whether it may be pressed, and its title.
    pub fn button(&mut self, t: &str) -> Option<(bool, String)> {
        let v = self.eval(&format!(
            "(() => {{ const e = H.button({t:?}); return e ? [!e.disabled, e.title ?? ''] : null; }})()"
        ));
        v.as_array()
            .map(|a| (a[0] == json!(true), a[1].as_str().unwrap_or("").to_owned()))
    }

    /// Presses the button with the text `t`, waiting for it to be enabled.
    pub fn click(&mut self, t: &str) {
        self.until(&format!("a button {t:?} to press"), 30, |b| {
            matches!(b.button(t), Some((true, _)))
        });
        let asked = self.eval(&format!(
            "(() => {{ const n = document.documentElement.dataset.asked;
               H.button({t:?}).click(); return document.documentElement.dataset.asked !== n; }})()"
        ));
        self.confirm(asked == json!(true));
    }

    /// Presses the action of the console's confirmation (lib/Confirm.svelte)
    /// if the last click opened it, as a user who meant it would, once the
    /// change it checks first is checked; one asking for a name typed, or
    /// whose check finds something blocking, is left for the test to answer.
    pub fn confirm_if_asked(&mut self) {
        self.confirm(false);
    }

    /// As `confirm_if_asked`; `asked`: the console said the click asked
    /// (lib/confirm.svelte.ts), so its dialog is waited for however long a
    /// busy browser takes to open it, rather than half a second.
    fn confirm(&mut self, asked: bool) {
        let opened = Instant::now() + Duration::from_millis(if asked { 30_000 } else { 500 });
        let checked = Instant::now() + Duration::from_secs(30);
        loop {
            let r = self.eval(
                "(() => { const d = document.querySelector('dialog.confirm[open]');
                   if (!d) return 'none';
                   if (d.querySelector('input')) return 'typed';
                   const c = d.querySelector('[data-check]');
                   if (c && c.dataset.check === 'checking') return 'checking';
                   if (c && c.dataset.check === 'blocks') return 'blocks';
                   if (c && c.dataset.check === 'error') return 'error: ' + c.textContent;
                   d.querySelector('button[type=submit]').click(); return 'pressed'; })()",
            );
            let now = Instant::now();
            match r.as_str() {
                Some("none") if now < opened => {}
                Some("none") if asked => {
                    panic!("the confirmation asked for did not open within 30 s")
                }
                Some("checking") if now < checked => {}
                Some("checking") => panic!("the confirmation's check did not end within 30 s"),
                // A check that failed is a fault here, not a reason to go on.
                Some(e) if e.starts_with("error: ") => {
                    panic!("the confirmation's check failed: {e}")
                }
                _ => return,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Answers the console's confirmation asking for `name` typed (what
    /// can't be undone: deleting a Node, a Volume, a Namespace), as a user
    /// who meant it would: types it, then presses the action.
    pub fn confirm_typing(&mut self, name: &str) {
        self.until("the confirmation asking for the name", 30, |b| {
            b.eval("!!document.querySelector('dialog.confirm[open] input')") == json!(true)
        });
        let done = self.eval(&format!(
            "(() => {{ const d = document.querySelector('dialog.confirm[open]');
               const e = d.querySelector('input'); e.focus(); e.value = {name:?};
               e.dispatchEvent(new Event('input', {{ bubbles: true }}));
               return e.value; }})()"
        ));
        assert_eq!(done, json!(name), "the name typed");
        self.until(
            "the action enabled once the name is typed and the change checked",
            30,
            |b| {
                b.eval(
                    "!document.querySelector('dialog.confirm[open] button[type=submit]').disabled",
                ) == json!(true)
            },
        );
        self.eval("document.querySelector('dialog.confirm[open] button[type=submit]').click()");
    }

    /// What the open confirmation's check found, as its text says, once
    /// done: none if it checks nothing.
    pub fn confirmation_check(&mut self) -> Option<String> {
        self.until("the confirmation open", 10, |b| {
            b.eval("!!document.querySelector('dialog.confirm[open]')") == json!(true)
        });
        self.until("the confirmation's check done", 30, |b| {
            b.eval(
                "(() => { const c = document.querySelector('dialog.confirm[open] [data-check]');
                   return !c || c.dataset.check !== 'checking'; })()",
            ) == json!(true)
        });
        self.eval(
            "document.querySelector('dialog.confirm[open] [data-check]')?.textContent ?? null",
        )
        .as_str()
        .map(str::to_owned)
    }

    /// Types `value` into the field labelled `label`, as a user does.
    pub fn fill(&mut self, label: &str, value: &str) {
        self.until(&format!("a field {label:?}"), 30, |b| {
            b.eval(&format!("!!H.field({label:?})")) == json!(true)
        });
        let done = self.eval(&format!(
            "(() => {{ const e = H.field({label:?}); e.focus(); e.value = {value:?};
               e.dispatchEvent(new Event('input', {{ bubbles: true }}));
               e.dispatchEvent(new Event('change', {{ bubbles: true }}));
               return e.value; }})()"
        ));
        assert_eq!(done, json!(value), "{label} holds what was typed");
    }

    /// Chooses `path` in the file field labelled `label`.
    pub fn choose_file(&mut self, label: &str, path: &Path) {
        let source = format!("(() => {{ {HELPERS} return H.field({label:?}); }})()");
        let r = self.page("Runtime.evaluate", json!({ "expression": source }));
        let object = r["result"]["objectId"]
            .as_str()
            .unwrap_or_else(|| panic!("no file field {label:?}"))
            .to_owned();
        self.page(
            "DOM.setFileInputFiles",
            json!({ "files": [path], "objectId": object }),
        );
    }

    /// Types `text` where the focus is, then presses Enter.
    pub fn type_line(&mut self, text: &str) {
        self.page("Input.insertText", json!({ "text": text }));
        for kind in ["keyDown", "keyUp"] {
            self.page(
                "Input.dispatchKeyEvent",
                json!({ "type": kind, "key": "Enter", "code": "Enter",
                        "windowsVirtualKeyCode": 13, "text": if kind == "keyDown" { "\r" } else { "" } }),
            );
        }
    }

    /// A file downloaded whole since the last one this gave, waited for up
    /// to `secs`. Earlier downloads stay where they are, for the steps
    /// that use them later (a Volume's backup, restored at the end).
    pub fn downloaded(&mut self, secs: u64) -> PathBuf {
        let dir = self.downloads.clone();
        let taken = self.taken.clone();
        let mut found = None;
        self.until("a download", secs, |_| {
            found = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| {
                    !taken.contains(p)
                        && p.extension().is_none_or(|e| e != "crdownload")
                        && p.metadata().is_ok_and(|m| m.len() > 0)
                });
            found.is_some()
        });
        let found = found.unwrap();
        self.taken.push(found.clone());
        found
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
