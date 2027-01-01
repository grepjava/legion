# sysutils/legion

The FreeBSD port, ready to copy into a ports tree as `sysutils/legion`.
It builds the `legion` binary with the ports' cargo framework and installs
it with the rc.d script and newsyslog entry from `packaging/freebsd`, the
volume plugin directory, and README.md and DESIGN.md as docs.

`distinfo` is for the latest release, v0.4.4: it holds the checksum of
the release's GitHub tarball, which exists only once the release is
tagged, so between releases it lags `Cargo.lock`.

## For a release

1. Tag the release (`vX.Y.Z`) and push the tag; set `DISTVERSION` here.
2. If `Cargo.lock` changed since `Makefile.crates` was made, refresh it
   with `packaging/freebsd/update-crates.sh` (or on a ports tree:
   `make makesum extract && make cargo-crates > Makefile.crates`).
   Verify sync at any time with `packaging/freebsd/update-crates.sh --check`.
3. `make makesum` fetches the tarball and every crate and writes
   `distinfo`.
4. Test it: `make stage check-plist stage-qa package` with
   `DEVELOPER=yes`, `portlint -AC`, then in poudriere (`poudriere testport
   -o sysutils/legion`) on FreeBSD 15 for amd64 and aarch64.
5. Submit it at https://bugs.freebsd.org. The port is in the ports tree
   (sysutils/legion, committed from bug 300441), so an update is a new
   report, "sysutils/legion: Update to X.Y.Z", with a `git format-patch`
   of the change against ports main and the testport log attached.
   `packaging/freebsd/submit-port.py` files it over Bugzilla's API, or says
   what it would file without `--send`. If the last update's report is
   still open, add to it with `--bug ID`, which also renames it: 0.4.4 went
   to bug 302565 that way, opened for 0.4.3.

Without root, point the ports framework at directories of your own:
`PORTSDIR`, `DISTDIR`, `WRKDIRPREFIX` and `PORT_DBDIR`, with `BATCH=yes`.
A ports tree newer than the installed packages asks for a newer `rust`
than `pkg` has and starts building it; `NO_DEPENDS=yes` builds with the
installed one instead.

`portlint` warns that `IGNORE` should come earlier: it needs `OSVERSION`,
so it follows `bsd.port.pre.mk`.
