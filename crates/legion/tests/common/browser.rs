//! The browser the console's lab tests drive: a desktop one, as users
//! have, not one on the server. `LEGION_BROWSER` is its DevTools endpoint
//! (`http://127.0.0.1:9322`) and `LEGION_BROWSER_FILES` its file server,
//! both brought to the lab's VM by scripts/lab-browser.py, which runs Chrome
//! headless on the Windows machine the lab runs on. Each [`Browser`] is a
//! context of its own there (its own cookies: one per user signed in), with
//! one page, whose connections leave from this VM through the helper's
//! SOCKS proxy, the VM's loopback too: it reaches what a user here would.
//!
//! Pages are found as a user finds them: buttons by their text, fields by
//! their label. Dialogs (`confirm`) are answered yes.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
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
/// served it right and what went wrong was on the way or in the browser,
/// which [`Browser::received`] tells apart. Host names the browser was given
/// (as `(host, ip)` in `maps`) are given to curl alike.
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
    socket: tungstenite::WebSocket<TcpStream>,
    next: u64,
    session: String,
    /// Its context in the browser, and the files it uploads and downloads
    /// there under the same name.
    context: String,
    /// Where downloads are copied to here.
    pub downloads: PathBuf,
    /// The downloads `downloaded` has given, which it won't give again.
    taken: Vec<String>,
    /// Errors the page reported (exceptions, `console.error`), for a failure's message.
    pub errors: Vec<String>,
    /// Host names mapped to addresses, written to this VM's /etc/hosts for
    /// the proxy's connections to find, and taken out at the end.
    maps: Vec<(String, String)>,
    /// The console's build files the page loaded: `(url, request id)`, for
    /// what the browser received of one it then could not parse.
    requests: Vec<(String, String)>,
}

/// The helper's file server (`LEGION_BROWSER_FILES`).
fn files() -> String {
    std::env::var("LEGION_BROWSER_FILES").expect("set LEGION_BROWSER_FILES")
}

/// What ends the /etc/hosts lines of `context`'s mappings, to take them out.
fn hosts_mark(context: &str) -> String {
    format!("# legion lab browser {context}")
}

/// `curl -sf ARGS`'s output, as text.
fn curl(args: &[&str]) -> String {
    let out = Command::new("curl")
        .arg("-sf")
        .args(args)
        .output()
        .expect("curl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl Browser {
    /// A browser of its own, its downloads copied to `dir`.
    pub fn start(dir: &Path) -> Browser {
        Browser::start_with(dir, &[])
    }

    /// [`Self::start`], with host names mapped to addresses, given as
    /// Chromium's `--host-resolver-rules=MAP host ip, ...`: written to this
    /// VM's /etc/hosts, where the proxy's connections look them up.
    pub fn start_with(dir: &Path, flags: &[&str]) -> Browser {
        let endpoint = std::env::var("LEGION_BROWSER").expect("set LEGION_BROWSER");
        std::fs::create_dir_all(dir).unwrap();
        let downloads = dir.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let maps: Vec<(String, String)> = flags
            .iter()
            .map(|f| {
                f.strip_prefix("--host-resolver-rules=")
                    .unwrap_or_else(|| panic!("the lab browser takes host mappings only, not {f}"))
            })
            .flat_map(|rules| rules.split(','))
            .filter_map(
                |rule| match rule.split_whitespace().collect::<Vec<_>>()[..] {
                    ["MAP", host, ip] => Some((host.to_owned(), ip.to_owned())),
                    _ => None,
                },
            )
            .collect();
        // The browser-wide socket the endpoint names.
        let version: Value = serde_json::from_str(&curl(&[
            "--max-time",
            "10",
            &format!("{endpoint}/json/version"),
        ]))
        .unwrap_or_else(|_| panic!("no browser at {endpoint}: is scripts/lab-browser.py running?"));
        let ws = version["webSocketDebuggerUrl"]
            .as_str()
            .expect("the browser's socket")
            .to_owned();
        let authority = ws
            .strip_prefix("ws://")
            .and_then(|r| r.split('/').next())
            .expect("a ws:// socket");
        let tcp = TcpStream::connect(authority).expect("connecting to the browser");
        tcp.set_nodelay(true).ok();
        let (socket, _) = tungstenite::client(ws.as_str(), tcp).expect("the browser's socket");
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut b = Browser {
            socket,
            next: 0,
            session: String::new(),
            context: String::new(),
            downloads,
            taken: Vec::new(),
            errors: Vec::new(),
            maps,
            requests: Vec::new(),
        };
        // Its own context: its own cookies and storage, its connections
        // through the VM, loopback included (`<-loopback>`: not straight to
        // the Windows machine's own).
        let context = b.call(
            "Target.createBrowserContext",
            json!({ "disposeOnDetach": true,
                    "proxyServer": "socks5://127.0.0.1:9324",
                    "proxyBypassList": "<-loopback>" }),
        );
        b.context = context["browserContextId"]
            .as_str()
            .expect("a context")
            .to_owned();
        if !b.maps.is_empty() {
            let mark = hosts_mark(&b.context);
            let mut hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
            for (host, ip) in &b.maps {
                hosts.push_str(&format!("{ip} {host} {mark}\n"));
            }
            std::fs::write("/etc/hosts", hosts).expect("writing /etc/hosts (as root)");
        }
        let target = b.call(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": b.context,
                    "width": 1400, "height": 1000 }),
        );
        let attached = b.call(
            "Target.attachToTarget",
            json!({ "targetId": target["targetId"], "flatten": true }),
        );
        b.session = attached["sessionId"]
            .as_str()
            .expect("a session")
            .to_owned();
        let there = curl(&[&format!("{}/dir/{}", files(), b.context)]);
        assert!(
            !there.is_empty(),
            "the browser's file server at {}",
            files()
        );
        b.call(
            "Browser.setDownloadBehavior",
            json!({ "behavior": "allow", "browserContextId": b.context, "downloadPath": there }),
        );
        b.page(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 1400, "height": 1000, "deviceScaleFactor": 1, "mobile": false }),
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
        self.socket
            .send(tungstenite::Message::text(msg.to_string()))
            .expect("writing to the browser");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if Instant::now() > deadline {
                panic!("the browser did not answer {method}");
            }
            let v: Value = match self.socket.read() {
                Ok(tungstenite::Message::Text(t)) => match serde_json::from_str(t.as_str()) {
                    Ok(v) => v,
                    Err(_) => continue,
                },
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(e) => panic!("the browser's socket during {method}: {e}"),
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
        // A script the page could not parse though the console serves it
        // intact (Chromium on the lab's FreeBSD VMs did so now and then,
        // which is why the browser is now a desktop one): a reload fetches
        // it afresh, three times at most; what the browser received of each
        // says where it went wrong, on the way or in the browser.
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
        // The file where the browser is: put there through its file server.
        let name = path.file_name().expect("a file name").to_string_lossy();
        let there = curl(&[
            "-T",
            &path.display().to_string(),
            &format!("{}/file/{}/up/{name}", files(), self.context),
        ]);
        assert!(
            !there.is_empty(),
            "{} put where the browser is",
            path.display()
        );
        self.page(
            "DOM.setFileInputFiles",
            json!({ "files": [there], "objectId": object }),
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
    /// to `secs`, copied here from where the browser is. Earlier downloads
    /// stay where they are, for the steps that use them later (a Volume's
    /// backup, restored at the end).
    pub fn downloaded(&mut self, secs: u64) -> PathBuf {
        let list = format!("{}/list/{}", files(), self.context);
        let taken = self.taken.clone();
        let mut found = None;
        self.until("a download", secs, |_| {
            let names: Vec<Value> = serde_json::from_str(&curl(&[&list])).unwrap_or_default();
            found = names
                .iter()
                .filter(|f| f["size"].as_u64().is_some_and(|n| n > 0))
                .filter_map(|f| f["name"].as_str())
                .find(|n| !taken.iter().any(|t| t == n) && !n.ends_with(".crdownload"))
                .map(str::to_owned);
            found.is_some()
        });
        let name = found.unwrap();
        let here = self.downloads.join(&name);
        let got = Command::new("curl")
            .args(["-sf", "-o"])
            .arg(&here)
            .arg(format!("{}/file/{}/{name}", files(), self.context))
            .status()
            .expect("curl");
        assert!(
            got.success(),
            "copying the download {name} from the browser"
        );
        self.taken.push(name);
        here
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Its context goes with its socket (`disposeOnDetach`); its host
        // names leave /etc/hosts.
        if !self.maps.is_empty()
            && let Ok(hosts) = std::fs::read_to_string("/etc/hosts")
        {
            let mark = hosts_mark(&self.context);
            let kept: String = hosts
                .lines()
                .filter(|l| !l.ends_with(&mark))
                .map(|l| format!("{l}\n"))
                .collect();
            let _ = std::fs::write("/etc/hosts", kept);
        }
        let _ = self.socket.close(None);
    }
}
