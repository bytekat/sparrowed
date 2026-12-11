# Local Container Engine for macOS — Architecture

Nov 5, 2026 · @Bytekat

## Overview

**Sparrowed** (renamed from the placeholder codename "Berth") is a small, open-source container engine for Apple-silicon Macs. It runs one lightweight Linux VM with the upstream Docker Engine inside, and you drive it with the normal `docker` and `docker compose` commands, a CLI, and a menu-bar app. Keep "Docker" out of the product name because it's a trademark.

**Who it's for:** beginner and intermediate developers who want to run containers to test or build their app locally. Experts can tune everything in one config file.

**Design principles**

1. **Minimal:** one VM, one engine, few moving parts. Reuse battle-tested components rather than writing new ones.
2. **Optimized by default:** sized for the Mac it runs on, starts on demand, stops when idle. An 8 GB M1 needs no tuning.
3. **Secure by default:** no root on the host, nothing exposed to the network, signed updates, continuous patching.
4. **Docker-compatible:** the unmodified Docker CLI, Compose and Buildx, so existing `compose.yaml` files work.
5. **Free to run:** a public repo (Apache-2.0), free CI runners, and Cloudflare R2's free tier for downloads.

**Platform:** Apple silicon (M1 or later) on macOS 14 Sonoma or later. The reference machine is an M1 with 8 GB RAM.

| v1 includes | Not in v1 |
| --- | --- |
| `docker run`, `build`, `compose` | Kubernetes |
| Container ports on `localhost` | Intel Macs; Linux and Windows hosts (planned: M10, M11) |
| Bind mounts from the home folder | Multiple VMs or profiles, GPU access |
| amd64 images through Rosetta | Extensions, scanning users' images |
| CLI + menu-bar app | File-change event forwarding (v2) |
| Signed auto-updates for the app and guest image | Dynamic memory balloon (v1.1) |

## System architecture

Sparrowed has three layers: the menu-bar app and CLI, one daemon on the Mac (`sparrowed-daemon`) that owns everything, and a small Linux VM running the Docker Engine.

&#91;embedded content: Sparrowed architecture · host daemon, gvproxy, Linux VM\]

Everything left of the VM runs as your user. The only paths into the VM are vsock (control and Docker API), the virtual network card behind gvproxy, and the virtiofs shares.

**What happens on `docker compose up`**

1. The `docker` CLI connects to `~/.sparrowed/run/docker.sock` through the `sparrowed` context.
2. If the VM is stopped, `sparrowed-daemon` boots it (target: 3 seconds or less) and holds the connection until Docker is ready.
3. API traffic flows over vsock port 6001 to `sparrowed-agent`, which bridges it to `dockerd`.
4. Containers start. The agent reports published ports, and `sparrowed-daemon` exposes them on `127.0.0.1` through gvproxy.
5. Bind mounts such as `-v $(pwd):/app` resolve to the same path inside the VM through virtiofs.

## Guest OS

The guest is **Alpine Linux (current stable branch, 3.24)** running Alpine's **`linux-virt` LTS kernel**, booted from a read-only root image, with the **upstream Docker Engine** installed, built from its release tag with security fixes (see below). All three are small, widely used, and patched on a predictable schedule.

**Kernel choice**

| Option | Who patches it | Verdict |
| --- | --- | --- |
| Alpine [`linux-virt`](https://pkgs.alpinelinux.org/package/edge/main/x86/linux-virt) (6.18 LTS series, virtio-focused build) | Alpine's kernel maintainers, following kernel.org LTS point releases | **v1 choice.** No kernel builds of our own, and patches arrive through Alpine. |
| Custom kernel.org LTS build (Alpine's virt config plus Kata Containers fragments, drivers built in) | Us, at every LTS point release | Fallback if `linux-virt` is missing a required option; v2 candidate for faster boot |
| Firecracker-style microVM config | Us | Rejected: built for Firecracker's device model, not Apple's virtio-pci devices |

Apple's Virtualization framework boots an **uncompressed arm64 `Image`**, so the image pipeline decompresses Alpine's `vmlinuz-virt`. *(Settled in M0.)* On aarch64 Alpine ships `vmlinuz-virt` as an **EFI zboot** PE (`MZ`…`zimg`, gzip payload), which `VZLinuxBootLoader` rejects with "Internal Virtualization error". `guest/build.sh` slices the payload out using the zboot header, gunzips it, checks the `ARMd` magic at 0x38, and drops the zero-filled BSS tail (cut at `_edata`): 36.3 MB → 26.7 MB, which VZ loads faster.

**Required kernel features.** The image build fails if any of these are missing; this is checked in milestone M0.

- virtio: `virtio_pci`, `virtio_blk`, `virtio_net`, `virtio_console`, `virtio_balloon`, `virtio_rng`
- `CONFIG_VIRTIO_FS` (virtiofs) and `CONFIG_VIRTIO_VSOCKETS` (vsock)
- Filesystems: erofs, ext4, overlayfs
- cgroup v2 controllers; netfilter/nftables with iptables-nft compatibility; bridge, veth, `br_netfilter`
- `binfmt_misc` (needed for Rosetta) and zram with zstd

**Root filesystem**

- Alpine minirootfs plus a short package list (`guest/packages.txt`, names only): OpenRC, BusyBox, e2fsprogs, iptables (nft backend), ca-certificates, kmod, procps-ng, xz. The exact version of every package in the resolved closure is pinned in `components.lock.toml` `[alpine.packages]` (regenerated by `make lock-guest`, or by the weekly `lock-guest` workflow, which fails and attaches the refreshed lockfile when Alpine has replaced a pinned revision); the build fails if apk resolves anything else.
- **The kernel package is not installed into the root image.** `linux-virt` depends on `mkinitfs`, which depends on `apk-tools` (and cryptsetup, device-mapper, …). The build installs the pinned kernel (`[alpine.kernel]`) into a scratch root (apk still verifies its signature), takes the `Image`, and copies only the needed modules (`guest/modules.txt` plus their `modules.dep` closure: 267 of 887), decompressed so that loading them is a plain read.
- The Docker Engine: `dockerd` and `docker-proxy` (moby), `containerd` and `containerd-shim-runc-v2`, and `runc`, **built from their upstream release tags** by `make third-party`. They are static, with the upstream release binaries' build tags and flags, except that dockerd drops the `journald` tag (the guest has no systemd) and Docker's "Docker Engine - Community" platform name. `docker-init` is Alpine's `tini-static`, as in Alpine's own docker package. Every input is pinned by version and sha256.
- `sparrowed-agent`, a static musl Rust binary.
- `apk` is removed from the final image. Packed as compressed **EROFS** (lz4). The download target is under 80 MB for kernel, initramfs and root combined; measure in M0.

Upstream Docker releases are preferred over Alpine's `docker` package because packages in Alpine's community repo get shorter security support. Upstream releases ship security fixes immediately, and they let us pin the engine version separately from Alpine.

**Why build from source** *(decided 6 Nov 2026)*. Sparrowed ships no library with a known vulnerability. The upstream release binaries lag behind fixes in their Go dependencies: at the time of writing, the newest Docker Engine, docker CLI, containerd, runc, buildx, compose and gvproxy releases all embedded vulnerable `golang.org/x/net`, `x/crypto`, `go-jose`, `moby/sys/user`, `cilium/ebpf`, `moby/go-archive`, `insomniacslk/dhcp` `klauspost/compress` or Go standard-library versions. The docker CLI's release binary is also built in GOPATH mode, which records no module versions, so scanners could not see its libraries at all. `make third-party` therefore rebuilds them from the same release tags with the official Go toolchain. It raises only the vulnerable modules, each listed with its fixed version as `go_get` under `[src.*]` in the lockfile, and applies small patches from `third_party/patches/` where no fixed release exists. BusyBox is rebuilt from Alpine's own recipe the same way, with a wget fix. `third_party/README.md` lists each patch and the update procedure. The cost: we rebuild whenever upstream releases or a dependency fix appears, and we carry each patch until upstream has the fix.

**Disk layout**

| Device | Contents | Mode | Lifetime |
| --- | --- | --- | --- |
| `vda` · `root.erofs` | OS, Docker Engine, agent | Read-only | Replaced by each guest update (A/B slots) |
| `vdb` · `data.img` (ext4, sparse, 64 GiB max) | `/var/lib/docker`, `/var/lib/containerd`, `/var/lib/sparrowed` | Read-write | Kept across updates; wiped only by `sparrowed reset`; `sparrowed repair-disk` keeps an APFS clone, then boots once with `sparrowed.fsck=repair` (initramfs runs `e2fsck -fy`, boot timeout 30 min) |
| tmpfs | Overlay upper layer over the **whole** root (so `/etc`, `/var/log` and the mount points for shared folders at any absolute path are writable), plus `/run` | Read-write | Cleared at shutdown |

**Boot sequence**

1. `VZLinuxBootLoader` loads the kernel `Image` and a tiny initramfs (static BusyBox plus the modules for virtio-blk, erofs, ext4 and overlay). Command line: `console=hvc0 quiet` plus `sparrowed.*` parameters (shares, Rosetta).
2. The initramfs mounts the EROFS root read-only under a tmpfs overlay, mounts the data disk (formatting it only if it is entirely blank, never otherwise), then runs `switch_root`.
3. OpenRC starts, in order: zram swap, networking (DHCP from gvproxy), the Rosetta binfmt handler, the virtiofs mounts, `dockerd` (which starts containerd), and `sparrowed-agent`.
4. The agent reports **ready** to the host once `dockerd` answers `/_ping`.

Target: 3 seconds or less from power-on to Docker ready on an M1 Mac; measure in milestone M1.

## Host side

One user-level daemon, **`sparrowed-daemon`**, owns the VM. The CLI and the menu-bar app are thin clients of it. Nothing on the host runs as root.

| Component | Built with | Role |
| --- | --- | --- |
| `sparrowed-daemon` | Rust (tokio) | VM lifecycle through Apple's Virtualization framework ([`objc2-virtualization`](https://docs.rs/crate/objc2-virtualization/latest)), Docker socket proxy, port-forward control, sleep/wake handling, updater, IPC API. Runs as a launchd LaunchAgent. |
| `sparrowed` CLI | Rust (clap) | `setup`, `start`, `stop`, `status`, `logs`, `config`, `update`, `rollback`, `reset`, `doctor`, `uninstall` |
| Sparrowed.app | Tauri 2 (Rust + small web UI) | Menu-bar icon: engine state, start/stop, containers grouped by Compose project, live CPU and memory use of the VM (from `/proc/stat` and `/proc/meminfo`, sampled every 10 s), data disk use, update notices and "Check for Updates…". Talks only to `sparrowed-daemon` over IPC: `/v1/status`, `/v1/containers` and, from "Check for Updates…", `/v1/update/check`. The daemon answers `/v1/containers` without counting it as Docker activity and without booting a stopped VM, so the app never keeps the VM awake. |
| `gvproxy` | Go, from [gvisor-tap-vsock](https://github.com/containers/gvisor-tap-vsock) (Apache-2.0); built from its release tag by `make third-party` | User-mode network stack, DNS, port forwarding |
| Bundled client tools | `docker` CLI (in module mode, so its libraries are visible to scanners), `compose` and `buildx` plugins built from their release tags (`make third-party`); `docker-credential-osxkeychain` as the upstream binary | `docker` CLI, `compose` and `buildx` plugins, `docker-credential-osxkeychain` |

**VM devices.** `VZLinuxBootLoader` and two `VZVirtioBlockDevice` disks, plus:

- `VZVirtioNetworkDevice` attached through `VZFileHandleNetworkDeviceAttachment` to gvproxy
- `VZVirtioFileSystemDevice` for shared folders, and `VZLinuxRosettaDirectoryShare`
- `VZVirtioSocketDevice` for vsock
- `VZVirtioTraditionalMemoryBalloonDevice` (present in v1, driven in v1.1)
- `VZVirtioEntropyDevice`
- a virtio console that writes to `~/.sparrowed/logs/console.log`

All VZ objects are created and used on one serial dispatch queue owned by a dedicated thread; the tokio side talks to it over channels.

**Signing.** `sparrowed-daemon` needs the `com.apple.security.virtualization` entitlement. The installer ad-hoc signs it (`codesign -s - --entitlements sparrowed-daemon.entitlements`). Notarization comes later, once there's an Apple Developer account.

**Host ↔ guest channels (vsock)**

| Port | Purpose |
| --- | --- |
| 6000 | Control: JSON-lines RPC for `hello` (versions), `ready`, `set_time`, `stats`, `port_event`, `fstrim`, `shutdown` |
| 6001 | Docker API stream; the agent bridges it to `/var/run/docker.sock` |

**Docker socket and context.** `sparrowed-daemon` listens on `~/.sparrowed/run/docker.sock` (mode 0600, inside a 0700 directory). `sparrowed setup` creates a Docker context named `sparrowed` and asks whether to make it the current one. A `/var/run/docker.sock` symlink for tools that hardcode that path is opt-in, through `sparrowed setup --system-socket` (one-time `sudo`).

**IPC (CLI and app ↔ `sparrowed-daemon`).** HTTP/1.1 with JSON over `~/.sparrowed/run/daemon.sock`, versioned under `/v1`:

- `GET /v1/status`
- `POST /v1/start` · `POST /v1/stop` · `POST /v1/restart`
- `GET /v1/config` · `PATCH /v1/config`
- `GET /v1/ports` · `GET /v1/containers` (for the menu-bar app; quiet, never boots the VM)
- `GET /v1/logs?follow=true`
- `GET /v1/update` · `POST /v1/update/check` · `POST /v1/update/apply` · `POST /v1/update/rollback`
- `POST /v1/reset` (requires `confirm_wipe_data: true`) · `POST /v1/shutdown`

**Files on disk**

```
~/.sparrowed/
  config.toml          user settings (every key optional)
  bin/                 docker, docker-credential-osxkeychain, gvproxy
  run/                 docker.sock, daemon.sock, gvproxy sockets
  images/<version>/    kernel Image, initramfs, root.erofs (+ manifest copy)
  images/current  ->   active slot;  images/previous -> rollback slot
  vm/data.img          persistent Docker data disk
  logs/                daemon.log, console.log (rotated)
~/.docker/cli-plugins/ docker-compose, docker-buildx (symlinks into ~/.sparrowed/bin)
~/Library/LaunchAgents/com.sparrowed.daemon.plist
```

## Networking, files and x86 images

Networking runs in user mode through gvproxy, published ports are bound to `localhost` only, the home folder is shared over virtiofs, and Rosetta is on by default.

**Network path**

- The VM's network card connects to gvproxy over a unixgram socket pair (`VZFileHandleNetworkDeviceAttachment`, gvproxy's `--listen-vfkit` mode). The guest gets `192.168.127.2`; the gateway and DNS server is `192.168.127.1`; the Mac is reachable at `192.168.127.254`. These are gvproxy's defaults.
- **Why not Apple's built-in NAT (vmnet):** it commonly breaks with corporate VPNs and when you switch networks. With user-mode networking, container traffic leaves the Mac as ordinary traffic from the gvproxy process, so VPN routes and firewalls apply as they would to any app. gvproxy is the same stack Podman uses on macOS.
- **DNS:** gvproxy's DNS server on the gateway, plus a static entry `host.docker.internal → 192.168.127.254` so containers reach services on the Mac the same way they do on Docker Desktop. Split DNS over a corporate VPN gets tested in M3.

**Publishing ports to `localhost`**

1. The agent subscribes to Docker events. When a container with published ports starts, it sends `{proto, port}` to `sparrowed-daemon`.
2. `sparrowed-daemon` calls gvproxy's forwarder API to expose `127.0.0.1:<port>` and `[::1]:<port>` (macOS resolves `localhost` to `::1` first) → `192.168.127.2:<port>`, and unexposes them when the container stops.
3. If a port is already taken on the Mac, `sparrowed status` and the menu-bar app name the container and the port.

Ports bind to **127.0.0.1 even when `compose.yaml` asks for 0.0.0.0**. Ports a container publishes on `127.0.0.1`, `::1`, `::` or another specific address only get Docker DNAT rules for local traffic, so the agent splices `192.168.127.2:<port>` to the container's own address. Hardening idioms like `127.0.0.1:5432:5432` therefore work too. If incremental port events may have been lost, the agent sends a full snapshot after each `hello` and whenever its event queue lags, and the daemon reconciles against it. Exposing them to the LAN is opt-in (`network.expose_to_lan = true`). TCP is required for v1; UDP ships if gvproxy's forwarder supports it cleanly (verify in M3).

**Shared folders (virtiofs)**

- `$HOME`, `/private/tmp` and `/private/var/folders` are shared and mounted inside the guest **at the same absolute paths**, so `-v $(pwd):/app` works unchanged. Extra folders go in `files.shares`. `/` is never shared.
- The docs and `sparrowed doctor` recommend named volumes for write-heavy folders (`node_modules`, database data), which run at native speed inside the VM.
- **v1 limitation:** file-change events don't cross virtiofs, so hot reload needs polling (`CHOKIDAR_USEPOLLING=true`, `WATCHPACK_POLLING=true`). v2 plan: watch FSEvents on the Mac and replay them in the guest.

**amd64 images (Rosetta)**

- `VZLinuxRosettaDirectoryShare` is mounted at `/run/rosetta`, and `binfmt_misc` routes x86\_64 binaries to it, so `docker run --platform linux/amd64 …` just works.
- If Rosetta isn't installed, `sparrowed setup` offers to run `softwareupdate --install-rosetta`. v1 bundles no QEMU fallback.
- The default platform stays `linux/arm64`. The CLI and menu-bar app warn when an amd64-only image is pulled, since it runs slower.

**Clock sync.** On wake (detected every 5 seconds: the wall clock jumped ahead of the monotonic clock, which stops while the Mac sleeps) and every 60 seconds, `sparrowed-daemon` sends the host's UTC time over the control channel. The agent steps the guest clock when drift exceeds 1 second. No NTP runs in the guest.

## Optimized defaults

Sparrowed sizes itself on first run, starts the VM only when Docker is used, and stops it when idle, so an 8 GB M1 needs no tuning. Every value below can be overridden in `~/.sparrowed/config.toml` or with `sparrowed config set`.

| Setting | Default | On an 8 GB M1 | Why |
| --- | --- | --- | --- |
| `vm.cpus` | min(4, host cores ÷ 2) | 4 | Leaves headroom for macOS, the editor and terminal agents |
| `vm.memory` | 37.5% of RAM, clamped to 2–8 GiB | 3 GiB | Keeps the Mac out of swap with other tools open |
| `vm.start` | `on-demand`: the first Docker API call boots the VM | — | Uses no VM memory until containers are needed |
| `vm.idle_stop` | 15 min with no running containers and no API connection that moved data in that window | — | Returns all VM memory to macOS. A connection left open but silent, such as a finished client's BuildKit session or a quiet `docker events`, does not keep the VM up |
| Guest swap | zram, 25% of VM memory, zstd | 768 MiB | Absorbs spikes without disk swapping |
| `vm.disk_max` | 64 GiB sparse | — | Uses only the space actually written |
| Container logs | `local` driver, 10 MB × 3 files per container | — | Logs can't fill the disk |
| Build cache | BuildKit GC on, keep at most 10 GB | — | Bounded disk use |
| Userland proxy | Off (NAT inside the VM) | — | Fewer processes |
| Rosetta | On | — | amd64 images work without setup |
| `network.expose_to_lan` | `false` (bind to 127.0.0.1) | — | Safe default |
| `update.auto` | Check every 24 h; download guest patches automatically; apply on next VM start | — | Patched without interrupting work |
| `sparrowed-daemon` at login | On (launchd), almost no idle cost; the VM stays off until used | — | `docker` works right after login |

**Targets to measure on the reference Mac (M1, 8 GB)**

- `sparrowed-daemon` + `gvproxy` together use less than 60 MB of memory when idle.
- A stopped VM holds no VM memory.
- Cold start to Docker ready takes 3 seconds or less; `docker run --rm hello-world` with the image cached finishes in under 5 seconds from a stopped VM.

**v1.1, dynamic memory:** the agent reports `MemAvailable` every few seconds, and `sparrowed-daemon` drives the balloon device. It returns memory to macOS when the guest is idle and gives it back under load, never shrinking below the guest's working set plus a margin.

## Security model

The VM is the security boundary. Everything on the host runs unprivileged, and nothing listens on the network unless the user opts in.

| Threat | Mitigation |
| --- | --- |
| Malicious or compromised container image | Runs inside the VM (hypervisor boundary), plus namespaces, cgroups v2 and Docker's default seccomp profile. On the Mac it can reach only the shared folders. |
| Dev services exposed on public Wi-Fi | Published ports bind to 127.0.0.1; LAN exposure is opt-in |
| Another local process using the Docker API (root in the VM, plus write access to shared folders) | Socket mode 0600 inside a 0700 directory; no TCP API; no SSH server |
| Tampered update, compromised mirror, freeze or rollback attack | Signed manifest (Ed25519/minisign), sha256 per artifact, manifest expiry, versions only move forward |
| Known vulnerabilities in guest components | Patch pipeline and guest-only updates (next two sections) |
| Registry credentials leaking | Stored in the macOS Keychain through `docker-credential-osxkeychain`, never as plaintext in `config.json` |
| Privilege escalation on the host | No root daemon, no privileged helper, no kernel or system extension |
| Privacy | No telemetry. The update check is an anonymous GET of a static file. |

**Guest hardening**

- Read-only root filesystem; no package manager in the image; no SSH or getty on the network.
- `sparrowed-agent` listens only on vsock.
- Sysctls: `kernel.kptr_restrict=2`, `kernel.dmesg_restrict=1`, `kernel.unprivileged_bpf_disabled=1`, `net.core.bpf_jit_harden=2`.
- AppArmor isn't usable on Alpine's aarch64 `linux-virt` build ([lockdown LSM not enabled](https://gitlab.alpinelinux.org/alpine/aports/-/issues/16015)). v1 relies on seccomp; revisit if a custom kernel is adopted.

**Shared-folder scope.** `$HOME` is shared by default so beginners' bind mounts just work. Users can narrow it (`files.shares = ["~/code"]`), and `sparrowed doctor` points this out.

**Unsigned distribution (for now).** Without notarization, Gatekeeper can't vouch for the app. The installer makes up for part of that: before installing, it checks the app archive against a sha256 pinned in the signed `install.sh` (see the update channel section). Notarize once an Apple Developer account is available.

## Supply chain and patching

Every third-party artifact is pinned by version and sha256 in one lockfile. Each release ships an SBOM, scans run daily against the versions users actually have, and fixes follow a severity-based deadline.

**One lockfile for every third-party input** (`components.lock.toml`), whether downloaded or built from source

```toml
[alpine]
branch = "3.24"
minirootfs = { url = "…/alpine-minirootfs-3.24.x-aarch64.tar.gz", sha256 = "…" }
packages = ["linux-virt=6.18.x-r0", "openrc=…", "iptables=…"]   # exact versions

[go_toolchain]    # official Go release used for the source builds (not shipped)
version = "1.x.y"
linux_arm64 = { url = "https://go.dev/dl/go1.x.y.linux-arm64.tar.gz", sha256 = "…" }

[src.containerd]  # built from source by `make third-party` (also: moby, runc, buildx, compose, gvproxy)
version = "x.y.z"
commit = "…"
url = "https://github.com/containerd/containerd/archive/refs/tags/vx.y.z.tar.gz"
sha256 = "…"
go_get = ["golang.org/x/net@v0.62.0"]   # vulnerable modules raised to their first fixed version

[src.busybox]     # Alpine's APKBUILD at a fixed aports commit, rebuilt with our patches
url = "https://raw.githubusercontent.com/alpinelinux/aports/<commit>/main/busybox/APKBUILD"   # official mirror; GitLab blocks CI runners
sha256 = "…"

# also: docker-credential-osxkeychain (pinned download)
```

**Checks**

| Area | Tool | Runs | Blocks a release on |
| --- | --- | --- | --- |
| Rust dependencies | `cargo-audit` (RustSec), `cargo-deny` (advisories, licenses, sources) | Every PR and daily | Any advisory without a recorded triage; a disallowed license |
| Our code | `clippy -D warnings`, `rustfmt`; CodeQL default setup once the repo is public (on a private repo it needs a paid GitHub plan) | Every PR | New high-severity findings |
| Guest image and bundled binaries | `syft` generates the SBOM (SPDX); `grype` scans it, including Go and static binaries. The Rust SBOMs list only crates compiled for the shipped targets | Every build, plus daily on the current `main` lockfile (`scan.yml`) | **Any** finding, of any severity and with or without an upstream fix, that is not recorded in `security/triage.toml` (as not affected, or fixed by one of our patches) |
| Secrets | GitHub secret scanning with push protection, once the repo is public (on a private repo it needs a paid GitHub plan) | Always | Any detected secret |
| Provenance | GitHub artifact attestations (build provenance) | Every release | — |
| Updates | Renovate (`.github/renovate.json`): Cargo, GitHub Actions (pinned to digests), plus a regex manager for the `# renovate:` entries in `components.lock.toml` (bumps `version` only; `check-pins` fails until url, sha256 and commit are refreshed). Security alerts at any time | Weekly (Monday) | — |

**Patch deadlines**

| Severity | Release within | Path |
| --- | --- | --- |
| Critical, or listed in CISA KEV, in a reachable component | 72 hours | E2E gate, then straight to stable |
| High | 7 days | Beta for 24 hours, then stable |
| Medium or Low | Next monthly release | Beta, then stable |

**How a fix flows**

1. The daily scan or Renovate flags a vulnerable component and opens an issue or PR labelled `security`.
2. The lockfile is bumped. CI rebuilds the guest image and host binaries, regenerates the SBOM and rescans.
3. The Mac E2E suite runs (see the build and test plan).
4. A maintainer approves the protected `release` environment. CI signs and uploads the release.
5. Users' `sparrowed-daemon` downloads the new guest image in the background and applies it on the next VM start. For Critical fixes, the CLI and menu-bar app show "Restart engine to apply security update".

**Triage notes.** "Not affected" and "fixed by our patch" decisions live in `security/triage.toml` (component, CVE, reason, reviewer, expiry, and optionally the exact version and type), so scanners stay quiet without hiding anything else. The kernel produces many CVEs: rebuild on every Alpine `linux-virt` update and triage by reachability, since the VM exposes only virtio devices.

## Update channel and distribution

Updates are static, signed manifests and artifacts in a **Cloudflare R2** bucket, with GitHub Releases as a mirror. R2 charges no egress fees, and its free tier covers 10 GB-month of storage, 1 million Class A and 10 million Class B operations each month ([pricing](https://upstash.com/kb/cloudflare-r2-pricing-in-2026-storage-operations-and-real-monthly-bills)). Amazon S3 would work with the same layout, but it [charges about $0.09/GB for egress after the first 100 GB](https://www.spendbase.co/nl/?p=35561).

**Bucket layout** (served from a custom domain; R2's `r2.dev` URLs are meant for development, not production traffic)

```
channels/stable/manifest.json      + manifest.json.minisig
channels/beta/manifest.json        + manifest.json.minisig
app/<ver>/sparrowed-<ver>-darwin-arm64.tar.xz       (CLI, sparrowed-daemon, Sparrowed.app, gvproxy, docker tools;
                                                     xz, not zstd: macOS /usr/bin/tar can't read zstd)
guest/<ver>/Image.zst  initramfs.zst  root.erofs.zst  sbom.spdx.json
install.sh                         + install.sh.minisig
```

**Manifest**

```json
{
  "schema": 1,
  "channel": "stable",
  "issued_at": "2026-11-05T00:00:00Z",
  "expires_at": "2026-11-19T00:00:00Z",
  "key_id": "sparrowed-2026a",
  "app":   { "version": "1.2.0", "min_macos": "14.0", "url": "…", "sha256": "…", "size": 0 },
  "guest": { "version": "2026.11.1", "min_app": "1.0.0",
             "files": { "Image": {"url": "…", "sha256": "…"}, "initramfs": {…}, "root": {…} } },
  "security": { "advisories": ["CVE-…"], "severity": "high", "prompt_restart": true },
  "mirrors": ["https://github.com/<org>/sparrowed/releases/download/"]
}
```

**What the client does**

1. Once a day (plus random jitter) and at launch, `sparrowed-daemon` fetches the manifest and its signature for the configured channel.
2. It rejects the manifest unless the signature verifies against a public key compiled into `sparrowed-daemon`, `expires_at` is in the future, and every version is newer than the installed one.
3. It downloads artifacts into `~/.sparrowed/staging/`, checks each sha256, and falls back to the mirror on failure (mirror URL = `<mirror><guest-|app-><version>/<file>`, the GitHub Releases layout). A version that once failed to boot is never staged again.
4. **Guest update:** unpack into a new `images/<ver>/` slot. On the next VM start, `current` points at the new slot and `previous` at the old one. If Docker isn't ready within 30 seconds, `sparrowed-daemon` rolls back automatically and reports it. The data disk is never touched.
5. **App update:** binaries are replaced atomically by rename, re-signed ad-hoc with the entitlement, and `sparrowed-daemon` restarts itself through launchd. The VM lives inside the sparrowed-daemon process, so the swap waits until the engine is stopped (idle stop, sparrowed stop, or the user choosing "Restart to update"). It never interrupts running containers.
6. `sparrowed rollback` switches to the previous guest slot by hand.

**Release flow**

1. A git tag starts CI. Host binaries build on a `macos-15` arm64 runner; the guest image builds on `ubuntu-24.04-arm` (both free for public repos).
2. The SBOM and vulnerability gate runs (previous section).
3. A maintainer approves the protected `release` environment. CI signs with minisign and uploads to R2 using an API token scoped to that one bucket.
4. The release goes to the **beta** manifest first. After 48 hours with no regressions, the **stable** manifest is re-signed to point at the same artifacts.
5. A scheduled job re-signs both manifests twice a week to push `expires_at` forward 14 days, so a stale or frozen mirror can't silently hold users back. It runs in its own `resign` environment (no reviewer, `main` only) and re-stamps only manifests that already verify against our key, so it cannot publish anything new.
6. The root `install.sh` (the documented one-liner) always installs the current **stable** release: publish puts the beta installer under `channels/beta/install.sh`, and promote rebuilds and signs the root `install.sh` from the stable archive after checking it against the verified manifest.
7. A security release is marked at promote time (`severity`, `advisories`, `prompt_restart` workflow inputs). Promote enforces the minimum time on beta from the patch-deadline table: 48 hours normally, 24 hours for High, none for Critical.

**Signing keys.** Ed25519 (minisign). The private key lives only in the `release` environment secret, which requires a reviewer. The public key is compiled into `sparrowed-daemon` and `install.sh`. To rotate, ship the next public key one release before switching to it.

**Installing without notarization**

- **Primary:** `curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sh`. The script itself is signed (`install.sh.minisig`) and pins the sha256 of the app archive. A fresh Mac has no Ed25519 verifier, so the archive's minisign signature is checked only when `minisign` is installed; everything after installation goes through the compiled-in key. After those checks it installs into `~/.sparrowed` and `~/Applications/Sparrowed.app`, ad-hoc signs `sparrowed-daemon` with the entitlement, registers the LaunchAgent and runs `sparrowed setup`.
- **Homebrew:** [official casks must now pass Gatekeeper checks](https://github.com/orgs/Homebrew/discussions/7050), so an unsigned app can't be an official cask. Use a project tap with a **formula that builds from source** instead, and move to an official cask after notarization.
- **Uninstall:** `sparrowed uninstall` removes everything, and asks before deleting the Docker data disk.

**Cost.** R2 storage stays well under the free tier: about 100 MB per release, keeping the last 10. Downloads cost nothing because egress is free. The one real expense is a domain on Cloudflare for the bucket's custom hostname.

## Build, test and hand-off plan

Claude Code builds Sparrowed on the reference Mac in seven milestones. Each ends at a gate that must pass before the next one starts.

**Milestones and exit gates.** The gate column is the original hand-off list and is authoritative (restored 6 Dec 2026). "Also checked" lists the extra evidence recorded while building, from the earlier reconstruction of this table.

| Milestone | Scope | Exit gate (authoritative) | Also checked (evidence in `docs/EVIDENCE.md`) |
| --- | --- | --- | --- |
| **M0** Skeleton and guest image | Cargo workspace and crate stubs, `components.lock.toml`, Makefile targets, entitlements, CI workflow skeletons, guest image build (`make guest`) with the kernel feature check | Image builds in CI, kernel feature check passes, SBOM and scan green | `make lint test` green; `make guest` produces `Image`, `initramfs`, `root.erofs`; the kernel check passes and rejects a config with an option removed; download size measured (< 80 MB) |
| **M1** Boot | `sparrowed-vm` (objc2-virtualization, one serial dispatch queue), `sparrowed-daemon` boots the VM, console log, agent on vsock answers `hello` and reports `ready` | `sparrowed-daemon` boots the image, console log written, agent reports ready over vsock | Agent `ready` over vsock with Docker answering `/_ping`; cold-start time measured (target ≤ 3 s); clean shutdown |
| **M2** Docker engine | Data disk, Docker socket proxy over vsock 6001, IPC API, CLI (`start`, `stop`, `status`, `logs`, `config`), `sparrowed` Docker context, on-demand start, seccomp check, sparrowed builds its own guest image | `docker run hello-world` works through the `sparrowed` context; seccomp active | `docker run --rm hello-world` through the context; `hello-world` from a stopped VM measured; seccomp active; `make guest CONTAINER_CONTEXT=sparrowed` works |
| **M3** Networking | gvproxy, DHCP/DNS, `host.docker.internal`, published ports on 127.0.0.1 through the forwarder API, port conflicts, UDP check | Sample Compose app answers on localhost, bind mounts work, VPN DNS checked | Compose sample (web + Postgres + Redis) answers on `localhost:8080`; `lsof` shows 127.0.0.1 only; UDP result recorded |
| **M4** Files, Rosetta and lifecycle | virtiofs shares at the same paths, Rosetta, idle stop, clock sync and sleep/wake, zram, auto-sizing, TRIM check, memory targets | On-demand start in 3 s or less, idle stop, zram, Rosetta, clock correct after wake | Bind mount works both ways; `uname -m` prints `x86_64` for amd64; idle stop and on-demand restart; idle memory < 60 MB; stopped VM holds no memory |
| **M5** Updates | `sparrowed-update` (minisign manifest, sha256, expiry, no downgrade), A/B slots, automatic rollback, `update`/`rollback` commands, release tooling | Signed manifest on R2, A/B update and auto-rollback pass the fault tests | A→B upgrade against a local signed manifest; each rejection path refused; broken image rolls back |
| **M6** App and distribution | Tauri menu-bar app, `install.sh`, LaunchAgent, `setup`/`doctor`/`reset`/`uninstall`, SBOM and scan, release and resign workflows, README | The full E2E checklist passes on an 8 GB M1 Mac | Full end-to-end checklist below |

**All authoritative gates are met (7 Dec 2026).** M5 closed with the first public release: v0.1.1 on the beta channel, signed manifest on the real R2 bucket, installed from `downloads.sparrowed.com` on a clean home through to `hello-world` (`docs/EVIDENCE.md`). The end-to-end checklist below is fully checked (7 Dec). Everything else in the gates is met; see `docs/EVIDENCE.md`.

### Roadmap after v0.1 (M7–M12)

Planned 11 Dec 2026, after v0.1.1 reached the stable channel. Sparrowed is built first for developers who cannot afford better hardware, and stays open to everyone. No paid accounts for now: no notarization and no iPhone app until donations cover them; the Android app ships through Bytekat's existing Google Play account. Same rules as M0–M6: one milestone at a time, gates proven with evidence in `docs/EVIDENCE.md`, new dependencies asked about first. The full plan with design notes and research sources is summarised in `docs/DECISIONS.md` (#28–#33).

| Milestone | Scope | Exit gate |
| --- | --- | --- |
| **M7** v1.0, ready for everyone (Mac) | v0.1.2 patch (`serde_json` advisories, installer message); written licence promise, DCO, GitHub Sponsors; Homebrew tap formula (`bytekat/homebrew-sparrowed`, no notarization needed); `sparrowed migrate --from <context>` (images and named volumes from Docker Desktop, OrbStack or Colima, never deleting the source); read-ahead of the guest image before boot; clock resync on the macOS wake notification; third-party notices file | 1.0.0 on stable after 48 h on beta; `make e2e` green including new `migrate` and `cold-cache` cases; `brew install bytekat/sparrowed/sparrowed` to `hello-world` on a clean home; first start after `purge` ≤ 3 s (or the measured limit recorded); scans clean |
| **M8** Lighter on small Macs | Measure what macOS gets back (host footprint idle, after a 2 GB allocate/free, after `drop_caches`, balloon inflate/deflate); drop guest page cache when no containers run; drive the balloon **only if** it measurably lowers the host footprint (see risk table); BuildKit GC sized from the disk cap; real on-disk size (allocated blocks) in `status` and the menu; "Free disk space…" menu item | Memory numbers published honestly; data disk shrinks after a cleanup (before/after); no boot-time or e2e regression |
| **M9** Hot reload without polling | Spike first (2–3 days): daemon watches FSEvents only under folders used by running bind mounts, batches events over vsock (`Call::FsEvents`), agent re-applies the file's timestamp so inotify fires in containers; echo suppression; `node_modules`, `.git` and build output ignored by default; `files.events` off switch. If the spike fails: document Compose Watch instead | A Vite dev server in `node:22-alpine` reloads within 1 s of a Mac-side edit without polling variables; nodemon restarts; 1,000 rapid writes cause no loop or CPU spike; idle CPU unchanged |
| **M10** Platform layer and Linux | `VmBackend` trait with capability flags behind the current `Vm` API; Mac-only helpers moved behind per-OS modules; Linux native mode (systemd user service managing rootless or system dockerd, same CLI and config, signed updates, `install.sh` Linux branch, headless server mode); libkrun spike on Linux KVM and Mac HVF measuring memory return, boot time, Rosetta and file-sharing speed | Daemon and CLI build and test on Linux CI (arm64 and x86-64); fresh Ubuntu 24.04 runs `hello-world` and the Compose sample with the same commands; libkrun result recorded with a recommendation |
| **M11** Windows (WSL2) | `.wsl` distro from the guest recipe (x86-64 and arm64) with upstream dockerd; Rust named-pipe server at `\\.\pipe\docker_engine` forwarding over Hyper-V vsock (falls back to `sparrowed_engine` plus a context when Docker Desktop owns the pipe); idle stop via `wsl --terminate`; Tauri tray app; signing through the SignPath Foundation (free for open source), unsigned with a SmartScreen note until accepted. Needs a real Windows 11 machine for testing | On Windows 11: install, `hello-world`, Compose sample on `localhost`, VS Code's Docker extension connects through the pipe, same `sparrowed` commands |
| **M12** Phone remote control (Android first) | Remote access off by default; QR pairing (daemon key + one-time secret), SPAKE2 or Noise, keys pinned; iroh transport (LAN direct, self-hostable relay); scoped control API only, never the Docker socket; viewer/operator roles, revoke, audit log, menu indicator; Tauri 2 mobile app (Flutter as fallback), Play Store-ready from the first release under Bytekat's account, also on GitHub Releases and F-Droid; `docs/REMOTE-SECURITY.md` threat model | App live on at least Play closed testing; pairing under 30 s; view and restart a container on the Mac and on a Linux server-mode host; revoke cuts access immediately; raw Docker API unreachable from the phone (tested); threat model published |

**Rules for the hand-off**

- Work one milestone at a time, and record measured numbers (boot time, memory, image size) in the open decisions table below.
- `components.lock.toml` is the only place third-party versions live.
- Never commit signing keys. Tests generate a throwaway minisign key under `tests/keys/`, which is gitignored.

**Repository layout**

```
sparrowed/
  Cargo.toml                  workspace
  components.lock.toml        pinned third-party artifacts
  crates/
    sparrowed-core/               config, paths, logging, shared types
    sparrowed-proto/              host↔guest and CLI↔daemon messages (serde)
    sparrowed-vm/                 Virtualization framework wrapper (macOS only)
    sparrowed-update/             manifest verification, downloads, A/B slots
    sparrowed-daemon/             daemon
    sparrowed-cli/                `sparrowed` binary
    sparrowed-agent/              guest agent (aarch64-unknown-linux-musl)
  app/                        Tauri 2 menu-bar app
  guest/
    build.sh                  builds kernel Image, initramfs, root.erofs
    check-kernel.sh           required kernel feature check
    packages.txt              pinned apk list
    rootfs/                   OpenRC services, daemon.json, sysctl, overlay files
  release/                    manifest generator, signing, R2 upload, SBOM and scan
  third_party/                source builds of upstream components (build-linux.sh, build-darwin.sh, patches/)
  entitlements/sparrowed-daemon.entitlements
  security/triage.toml
  tests/e2e/                  Mac-only end-to-end tests
  .github/workflows/          ci.yml, guest.yml, scan.yml (daily), release.yml, resign.yml (weekly)
```

**Toolchain on the Mac:** Xcode Command Line Tools; Rust stable with `aarch64-apple-darwin` and `aarch64-unknown-linux-musl` (cross-compile the agent with `cargo-zigbuild`); Node for the Tauri UI; `minisign`, `syft` and `grype` from Homebrew.

**Building the guest image needs Linux.** Until Sparrowed runs, `make fetch-guest` downloads the image built by CI on `ubuntu-24.04-arm`, or `make guest` builds it locally with any existing container runtime. From M2 on, Sparrowed builds its own guest image.

**Test levels**

| Level | Where it runs | What it covers |
| --- | --- | --- |
| Unit | Every PR, on `macos-15` and Ubuntu runners | Config, manifest verification, IPC, port mapping, agent protocol |
| Guest smoke | `ubuntu-24.04-arm`, booting the image in QEMU | Kernel boots, root mounts, `dockerd` answers `/_ping`, kernel feature check |
| End-to-end | The reference Mac (`make e2e`) | The checklist below |

End-to-end tests can't run on GitHub-hosted runners: [arm64 macOS runners don't support nested virtualization](https://docs.github.com/ru/actions/reference/github-hosted-runners-reference). If a self-hosted Mac runner is added later, run it only on `main` and tags, never on pull requests from forks.

**End-to-end checklist (v1.0 gate)**: `make e2e`. Results from the reference M1 are in `docs/EVIDENCE.md`.

- [x] Fresh install, then `docker run --rm hello-world` succeeds in under 60 s, including the first image download. 10 s from a local release server (`fresh-install.sh`).
- [x] Cold start to Docker ready in 3 s or less (0.97–1.32 s; guest 2026.11.3 under heavy load: mean 1.63 s); `hello-world` from a stopped VM in under 5 s (1.2 s).
- [x] Sample Compose app (web + Postgres + Redis): `curl localhost:8080` returns 200.
- [x] Bind mount: Mac edits appear in the container, and container writes appear on the Mac, at the same absolute path. In-place edits show up within about 1 s (FUSE attribute cache).
- [x] `docker run --platform linux/amd64 alpine uname -m` prints `x86_64`.
- [x] Published ports listen on 127.0.0.1 only (`lsof -iTCP -sTCP:LISTEN`), also `[::1]`.
- [x] Idle stop fires (timeout set to 1 minute in the test), and the next `docker ps` boots the VM again.
- [x] Clock drift under 2 s after sleep and wake (manual: `pmset sleepnow`). 15 min real sleep on 7 Dec: the daemon stepped the guest clock by 899.8 s on wake; drift within ±0.6 s from 2 s after wake (see `docs/EVIDENCE.md`).
- [x] Guest upgrade from slot A to B succeeds against a local manifest server signed with the test key.
- [x] The updater rejects a bad sha256, a bad signature, an expired manifest and a downgrade (plus an oversized artifact and an untrusted key).
- [x] A deliberately broken guest image triggers automatic rollback to the previous slot.
- [x] Idle memory: `sparrowed-daemon` + `gvproxy` under 60 MB (19–30 MB); a stopped VM holds no memory.
- [x] `sparrowed reset` and `sparrowed uninstall` leave nothing behind except what the user chose to keep.

## Open decisions and risks

Each risk below has a fallback, and none blocks starting M0. Claude Code should settle the "verify" items at the milestone named, and record the result here.

| Item | Risk | Fallback | Settle in |
| --- | --- | --- | --- |
| `linux-virt` kernel config | Missing an option (vsock, erofs, nftables, binfmt) | Build the same LTS source with Alpine's config plus a fragment | **Settled M0:** `linux-virt` 6.18.60 has all 57 required options. virtio-blk, virtio-net, vsock, erofs, ext4, overlay and virtiofs are modules (`=m`), so the initramfs loads them; virtio-pci and virtio-console are built in. No custom kernel needed. |
| Guest download size | Over the 80 MB target | Trim modules, zstd EROFS | **Measured M0:** 66.5 MiB total (Image.zst 8.2 MiB, initramfs 1.1 MiB, root.erofs.zst 57.1 MiB). The Docker Engine binaries dominate. |
| gvproxy in-VM API | gvproxy serves its forwarder API inside the VM at `192.168.127.1:80`, so any container could open ports on the Mac | Always start gvproxy with `-api-token-file` (random 0600 token never given to the guest) and use `-services` (no `/connect`) for the host API | **Done M3:** sparrowed-daemon writes a fresh 64-hex-char token (0600) per boot and passes `-services`, `-ssh-port=-1`. |
| `objc2-virtualization` maturity (0.3.x) | Gaps in the bindings for newer VZ APIs | A small Swift shim exposed over a C ABI | **Settled M1:** 0.3.2 covers everything used (Linux boot loader, virtio blk/net/fs/vsock/balloon/entropy/console, Rosetta share, delegates via `define_class!`); no shim needed. |
| Cold-start time | Over the 3 s target | Custom kernel, trimmed OpenRC | **Measured M1:** 0.86–1.03 s power-on to Docker `/_ping` on the M1 (VZ start ≈ 0.15 s, kernel + initramfs ≈ 0.35 s, OpenRC → dockerd ready ≈ 0.5 s). First boot after install: 3.0 s (formats the data disk). |
| TRIM/discard through VZ disks | The data disk never shrinks after `docker prune` | `sparrowed disk compact` (offline copy into a new sparse file) | **Settled M4:** discard works. After deleting 1 GiB, `fstrim` shrank `data.img` from 1707 to 666 MiB allocated. The agent trims at every shutdown and the daemon trims hourly; no compact command needed. |
| Returning memory to macOS while the VM runs | VZ's balloon offers no free page reporting, and inflating it did not lower the host footprint in public tests ([lima#4220](https://github.com/lima-vm/lima/issues/4220), [lima PR #4226](https://github.com/lima-vm/lima/pull/4226)); one report on macOS 27.2 disagrees | Idle stop (a stopped VM holds no memory), dropping the guest page cache, and the libkrun spike (libkrun supports free page reporting) | **Open, M8:** measure on our own machine before promising anything; M10 libkrun spike if VZ cannot return it. |
| Idle memory | `sparrowed-daemon` + `gvproxy` over 60 MB | — | **Measured M4:** 28.2 MB with the engine running and idle (release build); 12.8 MB with the engine stopped (gvproxy runs only while the VM runs). A stopped VM leaves no VZ process. |
| Image store | The classic overlay2 store keeps one platform per tag, so pulling an amd64 variant replaces the arm64 one | — | **Decided M4:** use Docker 29's containerd image store (`features.containerd-snapshotter`); amd64 and arm64 variants coexist. |
| virtiofs attribute cache | Host edits can look stale inside containers | — | **Measured M4:** in-place rewrites become visible within about 1 s (FUSE attribute timeout set by VZ); rename-based saves are immediate. Documented. |
| gvproxy DNS on corporate VPNs | Split-DNS names don't resolve in containers | Forward DNS to the macOS resolver through `sparrowed-daemon` | **Split DNS verified 7 Dec 2026** with a `/etc/resolver` rule, the mechanism VPN clients use (`tests/e2e/split-dns.sh`). gvproxy 0.9.0 answered A through the macOS resolver but forwarded AAAA to the `/etc/resolv.conf` servers, which returned NXDOMAIN; musl (Alpine) then failed the whole lookup (`ENOTFOUND` in node:22-alpine). gvproxy 0.9.1 answers A and AAAA through the macOS resolver, returns NODATA instead of NXDOMAIN, and follows host DNS changes (VPN connect/disconnect); all checks pass. **Full-tunnel VPN verified 7 Dec 2026** with Cloudflare WARP: DNS, HTTPS, `docker pull`, `host.docker.internal`, published ports and split DNS work with WARP on, and keep working when WARP connects or disconnects while sparrowed runs (no restart). Settled. |
| UDP port forwarding | Not supported cleanly by gvproxy's forwarder | Document as TCP-only in v1 | **Settled M3:** supported. `-p 5300:5300/udp` listens on 127.0.0.1:5300 and datagrams reach the container. |
| Seccomp in Docker static builds | Default profile not active | Use Alpine's `docker` package for the engine | **Settled M2:** active. `docker info` shows `name=seccomp,profile=builtin`; containers run with `Seccomp: 2`; the static runc links libseccomp (2.6.0 in the upstream build; Alpine's 2.6.1 in our source build since 6 Nov 2026). |
| `hello-world` from a stopped VM | Over 5 s | — | **Measured M2:** 1.15–1.37 s with the image cached (on-demand boot included). |
| Ad-hoc signing | Install friction; no official Homebrew cask | `curl` installer plus a source-built tap formula; notarize later | Ongoing |
| Custom domain for R2 | Small yearly cost | GitHub Releases as the primary channel | **Settled 6 Dec 2026:** `sparrowed.com` registered 7 Nov 2026 (registrar Spaceship, renews 7 Nov; DNS on Cloudflare, DNSSEC on). `DEFAULT_UPDATE_URL` is `https://downloads.sparrowed.com`, an R2 custom domain, with GitHub Releases as the signed mirror. The address names no hosting provider, so R2 can later be replaced by a redirect without touching installs (the daemon's curl follows redirects over HTTPS only). Install: `curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh \| sh`. **Keep Cloudflare bot protection off for this zone** (Bot Fight Mode, Block AI bots, Browser Integrity Check; security level low): on 6 Dec 2026 Bot Fight Mode answered GitHub runners with a JavaScript challenge (HTTP 403, `cf-mitigated: challenge`), which curl cannot pass, so it would also break installs and update checks from VPNs, offices and cloud machines. Every file is signed, so the challenge adds no protection. |
| Download client | A TLS stack and HTTP client in the daemon | — | **Decided M5:** shell out to `/usr/bin/curl` (`--proto =https`, system trust store); every artifact is checked against its sha256 anyway. `.zst` artifacts are decoded with the pure-Rust `ruzstd`. |
| Kernel CVE volume | Noisy scans, alert fatigue | Track `linux-virt` bumps plus reachability triage | **Decided 6 Dec 2026:** Renovate opens a PR for each Alpine `linux-virt` update; Claude prepares the bump (rebuild, e2e, scan) and the maintainer merges. Kernel CVEs are triaged by reachability: the VM exposes only virtio devices and runs the user's own containers. |
| Name and license | "Sparrowed" may clash; license unconfirmed | Rename before v1.0; Apache-2.0 suggested | **Confirmed 6 Nov 2026:** renamed from Berth to Sparrowed; Apache-2.0 `LICENSE` added. Daemon renamed to `sparrowed-daemon` and identifiers to `com.sparrowed.*` on 6 Dec 2026. No trademark search done. |
| Release signing key | — | — | **Settled 6 Dec 2026:** main `sparrowed-2026a` (B39C388C9275ED64) and standby `sparrowed-2026b` (202866C106E6E664) are in `RELEASE_KEYS`; the secret lives only in the GitHub `release` and `resign` environments and in offline backups. v0.1.0 and v0.1.1 were signed with the main key. |
| Upstream Go CVEs in bundled binaries | The scan gate blocks a release | Bump versions or triage by reachability | **Settled 6 Nov 2026:** the M6 scan found 33 Critical/High findings, all in Go modules inside Docker, containerd, runc, gvproxy, compose and buildx, whose newest releases still shipped them. These components (and the docker CLI and busybox) are now built from source with the vulnerable modules raised and three patches (`third_party/README.md`). The gate now fails on any untriaged finding, of any severity. Result: zero untriaged findings, see `docs/EVIDENCE.md`. |

## Sources

- [Alpine `linux-virt` package (LTS kernel)](https://pkgs.alpinelinux.org/package/edge/main/x86/linux-virt)
- [Alpine aarch64 `linux-virt` lacks the lockdown LSM (AppArmor)](https://gitlab.alpinelinux.org/alpine/aports/-/issues/16015)
- [`objc2-virtualization` crate](https://docs.rs/crate/objc2-virtualization/latest)
- [gvisor-tap-vsock (gvproxy)](https://github.com/containers/gvisor-tap-vsock)
- [Cloudflare R2 pricing and free tier](https://upstash.com/kb/cloudflare-r2-pricing-in-2026-storage-operations-and-real-monthly-bills)
- [S3 vs R2 egress costs](https://www.spendbase.co/nl/?p=35561)
- [Homebrew: casks must pass Gatekeeper](https://github.com/orgs/Homebrew/discussions/7050)
- [GitHub-hosted runners: no nested virtualization on arm64 macOS](https://docs.github.com/ru/actions/reference/github-hosted-runners-reference)
