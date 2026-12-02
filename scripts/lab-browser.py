"""The lab's browser on Windows, for the console's browser tests.

Users open the console from a desktop, so the tests drive a desktop
browser: Chrome (else Edge) on this Windows machine, headless, while the
tests run on the lab's first VM. Run from WSL by scripts/lab (`run
--browser`), or by hand; it ends when its standard input closes.

  python scripts/lab-browser.py KEY [SSH-PORT]

It starts:
- the browser, its DevTools endpoint on 127.0.0.1:9322;
- a file server on 127.0.0.1:9323 for what the tests upload and download:
  GET /list/CTX (names and sizes, JSON), GET /file/CTX/NAME, PUT
  /file/CTX/NAME (answers the file's path here, for the browser to open);
- an SSH connection to the VM (lab@127.0.0.1:SSH-PORT, 2301 by default,
  WSL's port forwarded to Windows), with KEY, carrying both ports to the VM
  (its 127.0.0.1:9322 and :9323) and a SOCKS proxy here on 127.0.0.1:9324
  whose connections leave from the VM, so the browser reaches the lab's
  network and the VM's own host names and loopback. It connects again
  whenever it drops (the VM is reset at each run).
"""

import http.server
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

CDP, FILES, SOCKS = 9322, 9323, 9324


def browser_program():
    for p in [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ]:
        if os.path.exists(p):
            return p
    sys.exit("no Chrome or Edge found")


def ssh_program():
    for p in [r"C:\Windows\System32\OpenSSH\ssh.exe", r"C:\Program Files\Git\usr\bin\ssh.exe"]:
        if os.path.exists(p):
            return p
    return shutil.which("ssh") or sys.exit("no ssh found")


def files_handler(root):
    class Files(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def target(self):
            parts = [urllib.parse.unquote(p) for p in self.path.strip("/").split("/")]
            if any(p in ("", ".", "..") or "\\" in p or ":" in p for p in parts[1:]):
                return None, None
            return parts[0], os.path.join(root, *parts[1:])

        def answer(self, code, body, kind="application/octet-stream"):
            self.send_response(code)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            what, path = self.target()
            if what == "list" and path and os.path.isdir(path):
                names = [
                    {"name": n, "size": os.path.getsize(os.path.join(path, n))}
                    for n in sorted(os.listdir(path))
                    if os.path.isfile(os.path.join(path, n))
                ]
                return self.answer(200, json.dumps(names).encode(), "application/json")
            if what == "list" and path:
                return self.answer(200, b"[]", "application/json")
            if what == "dir" and path:
                os.makedirs(path, exist_ok=True)
                return self.answer(200, path.encode(), "text/plain")
            if what == "file" and path and os.path.isfile(path):
                with open(path, "rb") as f:
                    return self.answer(200, f.read())
            self.answer(404, b"not found", "text/plain")

        def do_PUT(self):
            what, path = self.target()
            if what != "file" or not path:
                return self.answer(400, b"PUT /file/CTX/NAME", "text/plain")
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "wb") as f:
                f.write(self.rfile.read(int(self.headers.get("Content-Length", 0))))
            self.answer(200, path.encode(), "text/plain")

    return Files


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    key, port = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "2301"
    root = tempfile.mkdtemp(prefix="legion-lab-browser-")
    files = http.server.ThreadingHTTPServer(("127.0.0.1", FILES), files_handler(os.path.join(root, "files")))
    threading.Thread(target=files.serve_forever, daemon=True).start()
    browser = subprocess.Popen(
        [
            browser_program(),
            "--headless=new",
            f"--remote-debugging-port={CDP}",
            f"--user-data-dir={os.path.join(root, 'profile')}",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            # The consoles' certificates are of each cluster's own CA. This
            # Chrome has a profile of its own, used for nothing else.
            "--ignore-certificate-errors",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    stop = threading.Event()
    current = {}

    def tunnel():
        while not stop.is_set():
            ssh = current["ssh"] = subprocess.Popen(
                [
                    ssh_program(), "-N", "-p", port, "-i", key,
                    "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=NUL",
                    "-o", "ServerAliveInterval=10", "-o", "ExitOnForwardFailure=yes",
                    "-o", "LogLevel=ERROR",
                    "-D", f"127.0.0.1:{SOCKS}",
                    "-R", f"127.0.0.1:{CDP}:127.0.0.1:{CDP}",
                    "-R", f"127.0.0.1:{FILES}:127.0.0.1:{FILES}",
                    "lab@127.0.0.1",
                ],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
            )
            print("tunnel: connecting", flush=True)
            while ssh.poll() is None and not stop.is_set():
                time.sleep(1)
            if ssh.poll() is None:
                ssh.terminate()
            # Why it ended, for the log: a refused key, a port taken.
            for line in (ssh.stderr.read() or "").splitlines()[-5:]:
                print(f"tunnel: {line}", flush=True)
            print(f"tunnel: ended ({ssh.returncode})", flush=True)
            time.sleep(2)

    tunneling = threading.Thread(target=tunnel, daemon=True)
    tunneling.start()
    print(f"lab browser: {browser_program()}, files in {root}", flush=True)
    try:
        # Ends with its caller: standard input closed (or Ctrl-C).
        while sys.stdin.read(1024):
            pass
    except KeyboardInterrupt:
        pass
    finally:
        stop.set()
        for p in (current.get("ssh"), browser):
            if p and p.poll() is None:
                p.terminate()
                try:
                    p.wait(10)
                except subprocess.TimeoutExpired:
                    p.kill()
        files.shutdown()
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
