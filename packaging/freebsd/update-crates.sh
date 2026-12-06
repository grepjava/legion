#!/bin/sh
#
# Regenerates (or checks with --check) packaging/freebsd/port/Makefile.crates
# from Cargo.lock in the exact format emitted by FreeBSD Uses/cargo.mk
# (`make cargo-crates`). Run from the repository root.

set -eu

check=0
if [ "${1:-}" = "--check" ]; then
    check=1
elif [ $# -gt 0 ]; then
    echo "usage: $0 [--check]" >&2
    exit 2
fi

lock="Cargo.lock"
target="packaging/freebsd/port/Makefile.crates"

if [ ! -f "$lock" ]; then
    echo "error: $lock not found (run from repository root)" >&2
    exit 1
fi

tmp=$(mktemp "${TMPDIR:-/tmp}/legion-crates.XXXXXX")
trap 'rm -f "$tmp"' EXIT

awk '
BEGIN { name = ""; ver = ""; src = ""; count = 0 }
function flush_pkg() {
    if (name != "" && ver != "" && src == "registry+https://github.com/rust-lang/crates.io-index") {
        crates[++count] = name "-" ver
    }
    name = ""; ver = ""; src = ""
}
/^\[\[package\]\]/ { flush_pkg(); next }
/^name = "/ {
    s = $0; sub(/^name = "/, "", s); sub(/".*$/, "", s); name = s; next
}
/^version = "/ {
    s = $0; sub(/^version = "/, "", s); sub(/".*$/, "", s); ver = s; next
}
/^source = "/ {
    s = $0; sub(/^source = "/, "", s); sub(/".*$/, "", s); src = s; next
}
END {
    flush_pkg()
    for (i = 1; i <= count; i++) {
        prefix = (i == 1) ? "CARGO_CRATES=\t" : "\t\t"
        suffix = (i < count) ? " \\" : ""
        printf "%s%s%s\n", prefix, crates[i], suffix
    }
}
' "$lock" > "$tmp"

if [ "$check" -eq 1 ]; then
    if ! diff -u "$target" "$tmp"; then
        echo "error: $target is out of sync with $lock (run packaging/freebsd/update-crates.sh)" >&2
        exit 1
    fi
    echo "$target matches $lock ($(wc -l < "$tmp" | tr -d ' ') crates)"
else
    mv "$tmp" "$target"
    echo "updated $target ($(wc -l < "$target" | tr -d ' ') crates)"
fi
