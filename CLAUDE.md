# CLAUDE.md — Sparrowed

Sparrowed (formerly the placeholder codename Berth) is a minimal, open-source container engine for Apple-silicon Macs:
one Rust daemon (`sparrowed-daemon`) boots a small Alpine Linux VM through Apple's Virtualization framework
and runs the upstream Docker Engine inside it. Users keep using the normal `docker` / `docker compose` CLI.

**The source of truth is `docs/ARCHITECTURE.md`. Read it before doing anything.**

## How we work

- **One milestone at a time** (M0 → M6, defined in the architecture doc). Do not start the next
  milestone until I approve the current gate.
- **Stop at every gate** and report evidence, not claims: commands run, test output, logs, measured
  numbers (boot time, memory, image size). Then wait.
- **If the doc is wrong or infeasible, stop and say so.** Propose a concrete change to
  `docs/ARCHITECTURE.md` instead of silently working around it. Record measured results and settled
  "verify" items in its "Open decisions and risks" table.
- **Small, reviewable commits.** One logical change per commit; commit at the end of each milestone.
  Conventional commit messages (`feat(sparrowed-daemon): …`, `fix(agent): …`).
- Prefer reusing proven components (gvproxy, Alpine packages, Docker static binaries) over writing new
  ones. Keep scope to what the doc lists for v1; note ideas for later in `docs/IDEAS.md`.
- Ask before adding any new third-party dependency, crate, or service.

## Hard rules

- **Never commit secrets or signing keys.** Tests generate a throwaway minisign key in `tests/keys/`
  (gitignored). The real release key never touches this machine's repo.
- **All third-party artifact versions and sha256 sums live only in `components.lock.toml`.** Never
  hardcode a version or URL elsewhere; read it from the lockfile.
- **Nothing on the host runs as root.** No privileged helpers, no `sudo` in normal code paths. The only
  allowed `sudo` is the opt-in `sparrowed setup --system-socket`.
- **Secure defaults are not optional:** published ports bind to `127.0.0.1`; sockets are `0600` in a
  `0700` dir; no TCP Docker API; no SSH in the guest; updates are rejected unless the signature,
  sha256, expiry and version checks all pass.
- **Never touch the user's existing Docker setup** (Docker Desktop, Colima, `~/.docker/config.json`
  beyond adding the `sparrowed` context and CLI plugin symlinks) without asking.
- Don't delete or rewrite `~/.sparrowed/vm/data.img` outside of `sparrowed reset` with explicit confirmation.

## Environment

- Host: Apple-silicon Mac (reference: M1, 8 GB RAM), macOS 14+. Keep builds and tests memory-friendly;
  don't run multiple heavy builds in parallel.
- Toolchain: Xcode Command Line Tools, Rust stable (`aarch64-apple-darwin`,
  `aarch64-unknown-linux-musl` via `cargo-zigbuild`), Node (Tauri UI), `minisign`, `syft`, `grype`.
- **Building the guest image needs Linux.** Until Sparrowed itself works (M2), use the existing container
  runtime on this Mac (`make guest`) or download CI artifacts (`make fetch-guest`). From M2 on, Sparrowed
  builds its own guest image.
- `sparrowed-daemon` needs the `com.apple.security.virtualization` entitlement. After every build:
  `codesign -s - --force --entitlements entitlements/sparrowed-daemon.entitlements target/<profile>/sparrowed-daemon`
  (wire this into the build/`make` targets so it is never forgotten).
- GitHub-hosted macOS arm64 runners **cannot run VMs** (no nested virtualization). VM-dependent tests
  run locally via `make e2e`; CI runs unit tests, builds, guest smoke tests (QEMU on Linux) and scans.

## Repo map

```
crates/sparrowed-core     config, paths, logging, shared types
crates/sparrowed-proto    host↔guest and CLI↔daemon messages (serde)
crates/sparrowed-vm       Virtualization framework wrapper (macOS only; objc2-virtualization)
crates/sparrowed-update   manifest verification, downloads, A/B slots
crates/sparrowed-daemon   daemon
crates/sparrowed-cli      `sparrowed` binary
crates/sparrowed-agent    guest agent (aarch64-unknown-linux-musl, static)
app/                  Tauri 2 menu-bar app
guest/                image build: build.sh, check-kernel.sh, packages.txt, rootfs/
release/              manifest generator, signing, R2 upload
security/triage.toml  recorded "not affected" / "fixed by our patch" CVE decisions
third_party/          source builds of upstream components with security fixes (patches/, build scripts)
tests/e2e/            Mac-only end-to-end tests
```

## Commands

```
make build          # all host crates + ad-hoc codesign sparrowed-daemon
make release        # the same, release profile
make agent          # cross-compile sparrowed-agent (musl)
make third-party    # build dockerd, containerd, runc, busybox, docker CLI, buildx, compose, gvproxy from pinned sources + fixes
make guest          # build kernel Image, initramfs, root.erofs (needs a Linux container runtime)
make lock-guest     # re-resolve the pinned Alpine packages into components.lock.toml
make host-tools     # docker CLI, compose, buildx, gvproxy, osxkeychain helper into build/host-tools
make install-dev    # install the current build into ~/.sparrowed (dev rig)
make fetch-guest    # download CI-built guest image instead
make test           # unit tests (cargo test --workspace)
make lint           # cargo fmt --check, clippy -D warnings, cargo-deny, cargo-audit
make e2e            # Mac-only end-to-end suite: tests/e2e/{core,update,fresh-install,app-update,repair-disk,split-dns}.sh
make sbom scan      # syft SBOM + grype scan of guest image and bundled binaries (fails on any untriaged finding)
```
Create these targets in M0 if they don't exist; keep this list in sync with the Makefile.

## Code conventions

- Rust stable, edition 2021, `#![deny(unsafe_op_in_unsafe_fn)]`; `unsafe` only in `sparrowed-vm` FFI, each
  block with a `// SAFETY:` comment.
- Errors: `thiserror` in libraries, `anyhow` in binaries. No `unwrap()`/`expect()` outside tests and
  startup invariants.
- Async: tokio. All Virtualization framework objects live on one dedicated dispatch queue/thread in
  `sparrowed-vm`; talk to it through channels only.
- Logging: `tracing`, structured fields, no secrets or tokens in logs.
- Every new behaviour gets a test. Updater code (signature, sha256, expiry, downgrade, rollback) needs
  negative tests for each rejection path.
- `clippy -D warnings` and `cargo fmt` must pass before every commit.

## Definition of done (per milestone)

1. The gate in `docs/ARCHITECTURE.md` passes, with evidence shown to me.
2. `make lint test` green; `make e2e` green for the parts that exist so far.
3. Docs updated: architecture doc (if anything changed), README usage, Open decisions table.
4. Committed, then **stop and wait for my go-ahead**.
