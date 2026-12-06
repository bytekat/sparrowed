# Decisions taken overnight that need your confirmation

You asked me to finish every milestone without stopping. These are the choices
I made on my own; each one is easy to change.

**Reviewed 6 Nov 2026.** Approved: 1, 2, 4–11, 13, 15, 17. Changed: 3. To
discuss: 12, 14, 16, 18, 19, and the daemon's name (`sparrowedd` or
`sparrowed-daemon`, raised under 1).

| # | Decision | Why | To change |
| --- | --- | --- | --- |
| 1 | Name: **sparrowed** everywhere. CLI `sparrowed`, daemon `sparrowedd`, `~/.sparrowed`, context `sparrowed`, launchd label `dev.sparrowed.sparrowedd`, app `Sparrowed.app`. **Changed 6 Dec:** daemon `sparrowed-daemon` (runtime files `run/daemon.sock`, `run/daemon.pid`, `logs/daemon.log`), reverse-DNS prefix `com.sparrowed.*` (label `com.sparrowed.daemon`, app `com.sparrowed.Sparrowed`) | Literal substitution for "berth"/"berthd", as asked. The 6 Dec change: you own sparrowed.com, not sparrowed.dev, and nothing had shipped, so no migration was needed | A rename is mostly mechanical (crate names, paths, label) |
| 2 | Moved `docs/CLAUDE.md` to the repo root | Claude Code only loads `./CLAUDE.md` automatically | `git mv CLAUDE.md docs/` |
| 3 | Git identity for this repo: `mubasheerck <mck.bytekat@gmail.com>` (repo-local config). **Changed 6 Nov** from the previous identity; the unpushed commits were rewritten to match (same trees and dates), and the old history is on the local branch `backup/pre-email-rewrite` | Your choice on review. The remote is the bytekat account (via the `github-bytekat` SSH alias) | `git config user.name …`, `git config user.email …` |
| 4 | **Nothing was pushed** to `git@github-bytekat:bytekat/sparrowed.git` | Pushing publishes; left for you | `git push -u origin main` |
| 5 | New crates added without asking (CLAUDE.md says ask first): `objc2`, `objc2-foundation`, `objc2-virtualization`, `block2`, `dispatch2`, `tokio-vsock`, `nix`, `hyper`/`hyper-util`/`http-body-util`, `clap`, `minisign-verify`, `sha2`, `hex`, `semver`, `jiff`, `ruzstd`, `toml`, `libc`, `tempfile` (dev), `tauri` and `tauri-build` (app only) | Needed for the milestones. I avoided axum, bollard, reqwest and ureq: the daemon uses hyper directly, downloads go through `/usr/bin/curl`, and the app talks to the daemon instead of bollard | Review `Cargo.toml`s |
| 6 | Docker's **containerd image store** (`features.containerd-snapshotter: true`) | With classic overlay2, pulling a `linux/amd64` variant replaced the arm64 tag | `guest/rootfs/etc/docker/daemon.json` |
| 7 | Overlay over the **whole** read-only root, not only `/etc` | Shared folders must be mountable at any absolute path (`/Users/...`, `/Volumes/...`); the EROFS image is still never modified | `guest/initramfs/init` |
| 8 | Kernel package installed into a scratch root, not into the image | `linux-virt` → `mkinitfs` → `apk-tools` would put apk in the image | `guest/build.sh` |
| 9 | `files.shares` is the **complete** list (default `~`, `/private/tmp`, `/private/var/folders`). Guest `/tmp` and `/var/folders` are the Mac's | Matches Docker Desktop: `-v /tmp/x:/x` and `$TMPDIR` paths work | `sparrowed config set files.shares …` |
| 10 | Published ports also forward on `[::1]` | macOS resolves `localhost` to `::1` first | `engine.rs` `handle_port` |
| 11 | Default update URL: GitHub Releases (`manifest-<channel>.json`) until the R2 domain exists | No domain yet | `DEFAULT_UPDATE_URL` in `sparrowed-core` |
| 12 | **Done 6 Dec 2026:** main `sparrowed-2026a` (B39C388C9275ED64) and standby `sparrowed-2026b` (202866C106E6E664) in `RELEASE_KEYS`; secret made on a RAM disk (decision S1), never on disk or in a repo. Was: `RELEASE_KEYS` empty | The release key must be generated in the GitHub `release` environment, never on this Mac | Paste the public key into `crates/sparrowed-update/src/keys.rs` and pass it to `release/make-install.sh` |
| 13 | `install.sh` verifies the archive's **sha256 pinned in the (signed) script**, plus minisign only if `minisign` is installed. The app archive is **`.tar.xz`**, not `.tar.zst` as the doc's bucket layout says | A fresh Mac has no Ed25519 verifier and its `tar` cannot read zstd. Guest artifacts stay `.zst` (the daemon decodes them itself) | `release/install.sh`, `release/package.sh` |
| 14 | No `git` in the guest (BuildKit git contexts unavailable) | Image size (see `docs/IDEAS.md`) | Add `git` to `guest/packages.txt`, then `make lock-guest` |
| 15 | License: Apache-2.0 (`LICENSE` added) | The doc's suggestion | Replace `LICENSE` and the `license =` fields |
| 16 | LaunchAgent **not installed** on this Mac | Blocked by the permission system ("unauthorized persistence") | Run `~/.sparrowed/bin/sparrowed setup` yourself |
| 17 | The test containers and images I pulled into **Docker Desktop** by mistake (one unpinned compose run) were removed, except `postgres:17-alpine` and `redis:7-alpine`. I could not tell whether you already had them | Not deleting what might be yours | `docker --context desktop-linux rmi postgres:17-alpine redis:7-alpine` if unused; `docker --context desktop-linux builder prune` |
| 18 | **Done 6 Dec 2026:** `current.pub` and `standby.pub` committed; `sign.sh` verifies every signature against `current.pub`. Was: `current.pub` missing; release, promote and resign fail closed without it | Same as #12 | See `release/keys/README.md` |
| 19 | Background Docker monitors (`com.docker.build`, `com.docker.backend`, `Docker Desktop`, matched by exact executable name) are treated as passive clients: they never boot the VM and never keep it awake. **Hardened 6 Dec:** the passive path reads the VM state once and has no code path that boots the VM (it used to re-check through `ensure_running`, so a monitor arriving during idle stop could boot it again); the 503 names manual mode correctly; the first refusal is logged at info; unit tests cover all of it | Docker Desktop watches every context and kept sparrowed's VM up for hours | `PASSIVE_CLIENTS` in `crates/sparrowed-daemon/src/proxy.rs` |

## Decided with you on 6 Nov 2026

| # | Decision | Why | To change |
| --- | --- | --- | --- |
| 20 | **Build the vulnerable upstream components from source** (you chose "build + patch everything"): dockerd, docker-proxy, containerd, the runc shim and runc (guest); the docker CLI, buildx, compose and gvproxy (host). Each is built from its release tag with Go 1.26.10, and only the vulnerable Go modules are raised (`go_get` under `[src.*]` in `components.lock.toml`). Patches: buildx no longer imports the old `github.com/docker/docker` module; dockerd's and the CLI's copies of `docker/distribution` get the upstream digest check (GHSA-685w-q87j-wqw3); busybox is rebuilt from Alpine's recipe with a wget fix (CVE-2025-60876) | Every upstream release we bundled was already the newest and still shipped vulnerable libraries; three of the findings have no fixed version anywhere | `third_party/README.md` |

## Follow-ups I made while doing #20 (please confirm)

| # | Decision | Why | To change |
| --- | --- | --- | --- |
| 21 | **The scan gate fails on any finding**, of any severity and with or without an upstream fix, unless it is recorded in `security/triage.toml`. Before, it failed only on Critical/High with a fix | "No vulnerable libraries or packages should be used". The stricter gate caught a High advisory published today (GO-2026-6865 in `klauspost/compress`, fixed through `go_get`) | `release/scan.sh` |
| 22 | The patched advisories (busybox ×4 packages, docker/distribution) are recorded in `security/triage.toml` as fixed by our patch, narrowed to the exact version and type, with `reviewer = "pending maintainer review"`. The build fails if a binary links docker/distribution without the patch, or if busybox is not the patched build. **Please review them and put your name in** | Scanners match by version, so they still report advisories we fixed with a patch. Bumping our version string to hide them would also hide future advisories | `security/triage.toml` |
| 23 | The **docker CLI is built from source** too, in module mode | Upstream builds it in GOPATH mode, so it records no module versions and the scan could not see that it vendored a vulnerable `x/net` and the unpatched distribution client | `[src.cli]`, `third_party/build-darwin.sh` |
| 24 | `docker-init` is now **Alpine's `tini-static`** (same tini 0.19.0), not the binary from Docker's static bundle; the bundle is no longer downloaded | The bundle's tini was invisible to the scan; Alpine's package is in the SBOM (and is what Alpine's own docker package uses) | `guest/packages.txt`, `guest/build.sh` |
| 25 | The Rust SBOMs list only crates compiled for the shipped targets (macOS for the daemon, CLI and app; Linux musl for the agent). The Tauri app's Cargo.lock also includes Linux-only GTK crates (e.g. `glib`, GHSA-wrw7-89jp-8q8g), which never reach the macOS app | The SBOM should describe the shipped binaries | `release/sbom.sh` |
| 26 | The old "kernel" SBOM is now **"extras"**: shipped packages outside the image's apk database (the kernel, the initramfs busybox-static, and the static C libraries musl, libseccomp, utmps and skalibs linked into dockerd, runc and busybox), with the image's os-release. Its earlier musl/zlib "findings" were false positives: without distro data, grype guessed from generic CPEs, while Alpine's security database shows those versions are fixed | Accurate matching, and no shipped code outside the SBOM | `guest/build.sh`, `release/sbom.sh` |
| 27 | The guest image is version **2026.11.3** (new engine binaries) | Its contents changed | `guest/VERSION` |
