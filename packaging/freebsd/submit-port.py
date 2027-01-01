#!/usr/bin/env python3
"""Files a port update at https://bugs.freebsd.org over Bugzilla's REST API.

    packaging/freebsd/submit-port.py --version X.Y.Z --patch FILE --log FILE \\
        --comment FILE [--bug ID] [--cc ADDRESS]... [--send]

Opens "sysutils/legion: Update to X.Y.Z" with the comment, the patch (`git
format-patch` against ports main, maintainer-approval set) and the log of
`poudriere testport`. With --bug it adds them to that report instead, and
marks your earlier attachments there obsolete; only their owner can do that
to a committer's. Without --send it only says what it
would do.

The API key (Preferences, API Keys, on that site) is read from the
environment's BUGZILLA_API_KEY or from ~/.config/bugzilla-api-key,
which only its owner may read. It is not taken as an argument, which other
users of the host could see.
"""

import argparse
import base64
import json
import os
import pathlib
import stat
import sys
import urllib.error
import urllib.parse
import urllib.request

BASE = os.environ.get("BUGZILLA_REST", "https://bugs.freebsd.org/bugzilla/rest")
KEY_FILE = pathlib.Path("~/.config/bugzilla-api-key").expanduser()
PORT = "sysutils/legion"


def api_key():
    key = os.environ.get("BUGZILLA_API_KEY", "").strip()
    if key:
        return key
    if not KEY_FILE.exists():
        sys.exit(f"no API key: set BUGZILLA_API_KEY or write {KEY_FILE} (mode 600)")
    if stat.S_IMODE(KEY_FILE.stat().st_mode) & 0o077:
        sys.exit(f"{KEY_FILE} can be read by others: chmod 600 it")
    return KEY_FILE.read_text().strip()


def call(method, path, body=None, key=None):
    data = None
    if body is not None:
        # In the body, not the URL, which servers log.
        data = json.dumps({**body, "api_key": key}).encode()
    request = urllib.request.Request(
        BASE + path, data=data, method=method,
        headers={"Content-Type": "application/json", "Accept": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            answer = json.load(response)
    except urllib.error.HTTPError as e:
        sys.exit(f"{method} {path}: HTTP {e.code}: {e.read().decode(errors='replace')[:500]}")
    except urllib.error.URLError as e:
        sys.exit(f"{method} {path}: {e.reason}")
    if answer.get("error"):
        sys.exit(f"{method} {path}: {answer.get('message')}")
    return answer


def open_reports():
    query = urllib.parse.urlencode({
        "short_desc": f"{PORT}: Update to", "short_desc_type": "allwordssubstr",
        "include_fields": "id,summary,status,is_open"})
    return [b for b in call("GET", f"/bug?{query}")["bugs"] if b["is_open"]]


def attachment(path, summary, patch):
    a = {
        "file_name": path.name,
        "summary": summary,
        "content_type": "text/plain" if patch or path.suffix != ".xz" else "application/x-xz",
        "is_patch": patch,
        "data": base64.b64encode(path.read_bytes()).decode(),
    }
    if patch:
        a["flags"] = [{"name": "maintainer-approval", "status": "+"}]
    return a


def main():
    p = argparse.ArgumentParser(description="File a port update with FreeBSD.")
    p.add_argument("--version", required=True)
    p.add_argument("--patch", required=True, type=pathlib.Path)
    p.add_argument("--log", required=True, type=pathlib.Path)
    p.add_argument("--comment", required=True, type=pathlib.Path)
    p.add_argument("--bug", type=int, help="add to this report instead of opening one")
    p.add_argument("--cc", action="append", default=[])
    p.add_argument("--send", action="store_true", help="file it; else only say what would be")
    args = p.parse_args()

    summary = f"{PORT}: Update to {args.version}"
    comment = args.comment.read_text().strip()
    patch = args.patch.read_text()
    if f"DISTVERSION=\t{args.version}" not in patch:
        sys.exit(f"{args.patch} does not set DISTVERSION to {args.version}")
    files = [
        attachment(args.patch, f"{PORT} {args.version} (git format-patch against main)", True),
        attachment(args.log, f"poudriere testport, {args.version}", False),
    ]

    already = [b for b in open_reports() if b["id"] != args.bug]
    if already:
        for b in already:
            print(f"open already: {b['id']} {b['summary']} ({b['status']})")
        sys.exit("add to it with --bug")

    print(f"{'Report ' + str(args.bug) if args.bug else 'A new report'}: {summary}")
    for f in files:
        print(f"  {f['file_name']}: {f['summary']}, {len(base64.b64decode(f['data']))} bytes")
    if args.cc:
        print("  cc", ", ".join(args.cc))
    print("\n" + comment + "\n")
    if not args.send:
        print("Nothing sent. Give --send to file it.")
        return

    key = api_key()
    bug, new = args.bug, []
    if not bug:
        bug = call("POST", "/bug", {
            "product": "Ports & Packages", "component": "Individual Port(s)",
            "version": "Latest", "op_sys": "Any", "platform": "Any",
            "severity": "Affects Some People", "summary": summary,
            "description": comment, "cc": args.cc}, key)["id"]
        print(f"opened {bug}")
    for f in files:
        ids = call("POST", f"/bug/{bug}/attachment", {"ids": [bug], **f}, key)["ids"]
        new += [int(i) for i in ids]
        print(f"attached {f['file_name']}: {ids}")
    if args.bug:
        change = {"summary": summary, "comment": {"body": comment}}
        if args.cc:
            change["cc"] = {"add": args.cc}
        call("PUT", f"/bug/{bug}", change, key)
        listed = call("GET", f"/bug/{bug}/attachment?exclude_fields=data")["bugs"][str(bug)]
        mine = {a["creator"] for a in listed if a["id"] in new}
        for a in listed:
            if a["is_obsolete"] or a["id"] in new:
                continue
            if a["creator"] not in mine:
                print(f"left as it is, {a['creator']}'s: {a['id']}")
                continue
            call("PUT", f"/bug/attachment/{a['id']}", {"ids": [a["id"]], "is_obsolete": True}, key)
            print(f"obsolete: {a['id']}")
    print(f"https://bugs.freebsd.org/bugzilla/show_bug.cgi?id={bug}")


if __name__ == "__main__":
    main()
