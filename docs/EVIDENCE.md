# Milestone evidence

Measured on the reference machine: Apple M1, 8 GB RAM, macOS 26.5.2 (25F84),
Rust 1.95.0. Raw logs are reproducible with the commands shown; selected
excerpts are pasted verbatim.

## M0 — skeleton, lockfile, guest image, kernel feature check

**Gate:** `make lint test` green; `make guest` produces `Image`, `initramfs`,
`root.erofs`; the kernel check passes and rejects a broken config; download
size < 80 MB.

### `make lint test`

```
cargo fmt --all --check                                  ok
cargo clippy --workspace --all-targets -- -D warnings    ok
cargo clippy -p sparrowed-agent --target aarch64-unknown-linux-musl -- -D warnings   ok
cargo deny check     advisories ok, bans ok, licenses ok, sources ok
cargo audit          Loaded 1409 security advisories ... 0 vulnerabilities
cargo xtask check-pins                                   check-pins: ok
cargo test --workspace
  sparrowed-core   12 passed   (config defaults on 8 GB M1 = 4 CPUs / 3 GiB, clamping, parsing, rotation, 0700 run dir)
  sparrowed-proto   7 passed   (control wire format, oversized/garbage lines rejected)
  sparrowed-agent   5 passed   (docker inspect -> published ports, /proc parsers)
  xtask             2 passed   (lockfile flattening, quoting)
```

### `make guest` (Alpine 3.24.4, linux-virt 6.18.60-r0, Docker Engine 29.9.3 static)

Built with the existing Docker Desktop on this Mac (`CONTAINER=docker`), in 91 s:

```
==> kernel linux-virt=6.18.60-r0 (scratch root; keeps mkinitfs/apk out of the image)
==> kernel 6.18.60-0-virt: Image 26685440 bytes (full 36306944)
==> prune kernel modules
==> modules kept: 267 of 887
==> kernel feature check
check-kernel: OK — all 57 required features present
==> docker engine 29.9.3 (static)
...
file                    raw     download
Image              26685440      8649764
initramfs           1174486      1174526
root.erofs         75698176     59886617
total                           69710907 (66 MiB; target < 80 MB)
```

### Kernel feature check, negative test (`make check-kernel-selftest`)

```
check-kernel: OK — all 57 required features present
check-kernel: MISSING CONFIG_VIRTIO_VSOCKETS (value: not set)
check-kernel: FAIL — 1 required feature(s) missing, 56 present
check-kernel correctly rejected a kernel without vsock
```

### Findings that changed the design (recorded in ARCHITECTURE.md)

1. Alpine's aarch64 `vmlinuz-virt` is an **EFI zboot** image; VZ refuses it
   ("Internal Virtualization error"). The build extracts the raw `Image`
   from the zboot payload and checks the `ARMd` magic.
2. `linux-virt` depends on `mkinitfs` → `apk-tools`, so installing it in the
   root image would ship apk. The kernel is installed into a scratch root
   instead and only the pruned module tree is copied.
3. The data-disk/virtiofs design needs mount points at arbitrary absolute
   paths on a read-only image, so the tmpfs overlay covers the whole root
   (still never modifying the EROFS image) rather than only `/etc`.
4. gvproxy exposes its forwarder API *inside* the VM at 192.168.127.1:80;
   M3 must use `-api-token-file`.

## M1 — boot the VM from Rust; agent reports ready over vsock

**Gate:** `sparrowedd` boots the guest through `objc2-virtualization`, the agent
answers `hello` on vsock 6000 and pushes `ready` once dockerd answers
`/_ping`; cold start measured (target ≤ 3 s); clean shutdown.

### Bring-up with the `sparrowed-vm` example (`make boot-example`)

No network, no shares; data disk already formatted:

```
[   251 ms] VM started (state Running)
[   682 ms] vsock control connected
[   682 ms] {"id":1,"result":{"kind":"hello","agent_version":"0.1.0","protocol":1,"kernel":"6.18.60-0-virt","uptime_ms":280,"docker_ready":false}}
[  1038 ms] {"event":"ready","data":{"docker_version":"29.9.3","uptime_ms":640}}
[  1038 ms] READY
stats: {"id":2,"result":{"kind":"stats","mem_total_kib":2981592,"mem_available_kib":2724120,"swap_total_kib":745396,...,"data_disk_total_bytes":67049664512,...}}
[  4175 ms] GuestStopped after shutdown request (3136 ms)
```

### Through the daemon (`sparrowed start` / `stop`), full device set

gvproxy NIC, three virtiofs shares, Rosetta, vsock, balloon, entropy, console.
Four consecutive cold starts (power-on to Docker `/_ping`), from
`~/.sparrowed/logs/sparrowedd.log`:

```
booting VM guest=2026.11.1 cpus=4 memory_mib=3072 rosetta=true shares=3
engine ready boot_ms=1031 vm_started_ms=171 docker=29.9.3
booting VM guest=2026.11.1 cpus=4 memory_mib=3072 rosetta=false shares=3
engine ready boot_ms=862 vm_started_ms=155 docker=29.9.3
booting VM guest=2026.11.1 cpus=4 memory_mib=3072 rosetta=false shares=1
engine ready boot_ms=925 vm_started_ms=157 docker=29.9.3
booting VM guest=2026.11.1 cpus=4 memory_mib=3072 rosetta=true shares=1
engine ready boot_ms=905 vm_started_ms=152 docker=29.9.3
```

**Cold start: 0.86–1.03 s** (target ≤ 3 s). The very first boot after install
took 3.0 s, because it formats the data disk and VZ initializes Rosetta and
virtiofs for the first time.

Guest console (abridged): OpenRC starts at 0.36 s, Docker starts at 0.50 s;
the shutdown request powers the VM off in about 3 s:

```
[   0.355]    OpenRC 0.63.2 is starting up Linux 6.18.60-0-virt (aarch64)
[   0.480] sparrowed-agent  | * Starting sparrowed-agent ...
[   0.482] sparrowed-mounts | * Mounting shared folders ... [ ok ]
[   0.486] sparrowed-mounts | * Enabling Rosetta for linux/amd64 ... [ ok ]
[   0.504] sparrowed-docker | * Starting sparrowed-docker ... [ ok ]
[   1.981] The system is going down NOW!
[   2.985] Requesting system poweroff
```

### Findings

- objc2-virtualization 0.3.2 covered every API we need. No Swift shim was
  required; every call is `unsafe` and confined to `sparrowed-vm`.
- The vsock fd that VZ hands over is a stream socket. It works as a tokio
  `UnixStream` after `dup()` (the connection object closes its own copy).
- A guest *reboot* does not stop a VZ VM, so a kernel panic must not reboot.
  We keep the default `panic=0` (hang) and the host times out after 30 s.
- First bug found on hardware: the agent could not listen because nothing
  loaded `vmw_vsock_virtio_transport`. No hotplug daemon runs in the guest,
  so the initramfs now loads every virtio driver explicitly.

## M2 — Docker engine through the socket proxy

**Gate:** `docker run --rm hello-world` through the `sparrowed` context;
`hello-world` from a stopped VM measured; seccomp active; sparrowed builds its
own guest image.

### Setup (context only; see "Not done" below)

```
$ sparrowed setup --no-use-context --no-launch-agent
✓ Created Docker context `sparrowed` -> unix:///Users/mubasheerck/.sparrowed/run/docker.sock
  docker-compose: keeping your existing plugin (/Applications/Docker.app/.../docker-compose); sparrowed's copy is at ~/.sparrowed/bin/docker-compose
  docker-buildx: keeping your existing plugin (/Applications/Docker.app/.../docker-buildx); ...
✓ Rosetta is installed: linux/amd64 images run through Rosetta
$ docker context ls
desktop-linux *   Docker Desktop          unix:///Users/mubasheerck/.docker/run/docker.sock
sparrowed         sparrowed (local VM)    unix:///Users/mubasheerck/.sparrowed/run/docker.sock
```

Docker Desktop's current context and plugins were left untouched.

### First `hello-world` (fresh data disk, image pulled through gvproxy)

```
$ docker --context sparrowed run --rm hello-world   ->  Hello from Docker!   (5.6 s incl. pull)
```

### seccomp

```
SecurityOptions=[name=seccomp,profile=builtin name=cgroupns] Cgroup=cgroupfs/v2 Storage=overlay2
Kernel=6.18.60-0-virt OS=Alpine Linux v3.24 Mem=3053154304 CPUs=4 LogDriver=local
$ docker run --rm alpine:3.24 grep Seccomp /proc/self/status
Seccomp:	2
Seccomp_filters:	1
$ docker run --rm alpine:3.24 unshare -r true
unshare: unshare(0x10000000): Operation not permitted      (blocked by the default profile)
```

The "Seccomp in Docker static builds" risk is settled: the static runc is built
with libseccomp 2.6.0 and the default profile is active.

### `hello-world` from a stopped VM (image cached), three runs

```
hello-world from stopped VM: 1.37 s
hello-world from stopped VM: 1.15 s
hello-world from stopped VM: 1.15 s
```

Target < 5 s. Each run started from `sparrowed stop`; the first API call booted the VM on demand.

### sparrowed builds its own guest image

```
$ make guest CONTAINER=~/.sparrowed/bin/docker CONTAINER_CONTEXT=sparrowed
... total 69922532 (66 MiB; target < 80 MB)          1:31 wall (Docker Desktop: 1:35)
```

The repo is bind-mounted from `$HOME` over virtiofs. The kernel `Image` is
byte-identical to the Docker Desktop build. `root.erofs` and the initramfs
differed (random EROFS UUID, module mtimes); the build now pins both. The
self-built image boots and runs `hello-world`.

### CLI

`sparrowed status | logs [-s console|gvproxy] [-f] | config show/get/set/unset | doctor`
all work. Invalid values are rejected with the reason, e.g.
`vm.memory: must be between 512MiB and 75% of RAM (6GiB)` and
`unknown config key "vm.gpu"`.

### Not done: LaunchAgent installation

`sparrowed setup` installs `~/Library/LaunchAgents/dev.sparrowed.sparrowedd.plist`
by default. The permission system blocked this overnight as "unauthorized
persistence", so the tests start the daemon with `sparrowed start`, which
spawns it in the background. Run `sparrowed setup` yourself to install it.

## M3 — networking (gvproxy, DNS, published ports)

**Gate:** the Compose sample (web + Postgres + Redis) answers on
`localhost:8080`; `lsof` shows 127.0.0.1 only; UDP result recorded.

All commands use `DOCKER_HOST=unix://$HOME/.sparrowed/run/docker.sock`.

### Compose sample (`tests/e2e/compose`)

```
$ docker-compose up -d --build --wait          (58 s, first run incl. pulls + pip install)
 Container compose-web-1 Healthy
 Container compose-db-1 Healthy
 Container compose-cache-1 Healthy
$ curl http://localhost:8080/
{"hits": 1, "postgres": "PostgreSQL 17.11 on aarch64-unknown-linux-musl"}
HTTP 200
$ curl "http://[::1]:8080/"
{"hits": 3, "postgres": "PostgreSQL 17.11 on aarch64-unknown-linux-musl"}  HTTP 200 via [::1]
$ lsof -nP -iTCP:8080 -sTCP:LISTEN
gvproxy 35230 mubasheerck   10u  IPv6 ...  TCP [::1]:8080 (LISTEN)
gvproxy 35230 mubasheerck   11u  IPv4 ...  TCP 127.0.0.1:8080 (LISTEN)
```

The counter kept counting (1 → 2 → 3) across a full daemon + VM restart, so
container state persists on the data disk.

### Published ports stay on loopback, even for `-p 0.0.0.0:…`

```
$ docker run -d -p 0.0.0.0:8090:80 nginx:alpine
gvproxy 26838 ...  TCP 127.0.0.1:8090 (LISTEN)
LAN 192.168.31.160:8090 -> refused
$ docker rm -f web2   ->  listeners on 8090 after rm: 0
```

The opt-in works: with `network.expose_to_lan = true`, a new port listens on
`*:8099` and the LAN IP answers 200. The default is back to `false`.

### Port already in use on the Mac

```
$ python3 -m http.server 8095 --bind 127.0.0.1 &
$ docker run -d --name clash -p 8095:80 nginx:alpine
$ sparrowed status
Ports:       127.0.0.1:8080/tcp -> web1
             127.0.0.1:8095/tcp -> clash  NOT FORWARDED: port 8095 is already in use on this Mac
```

### host.docker.internal and DNS

```
$ docker run --rm alpine:3.24 sh -c 'getent hosts host.docker.internal; wget -qO- http://host.docker.internal:8095/'
192.168.127.254   host.docker.internal  host.docker.internal
<!DOCTYPE HTML> ...                     (served by the Mac's 127.0.0.1:8095)
guest /etc/resolv.conf:  search lan / nameserver 192.168.127.1     (search domain from the Mac via DHCP)
```

### UDP

```
$ docker run -d -p 5300:5300/udp alpine:3.24 sh -c 'nc -u -l -p 5300 > /tmp/got'
gvproxy ... UDP 127.0.0.1:5300
(host) sendto 127.0.0.1:5300 "hello-udp-from-mac"
container received: hello-udp-from-mac
```

UDP is forwarded cleanly through gvproxy's forwarder (`"protocol": "udp"`).

### Bugs found and fixed

- DHCP failed instantly because `udhcpc` needs `AF_PACKET` (`af_packet.ko`),
  which module pruning had dropped. It is now kept and part of the kernel
  check (58 features).
- Added `[::1]` forwards next to `127.0.0.1`: macOS resolves `localhost` to
  `::1` first.
- An unpinned `docker-compose` ran the sample on Docker Desktop (the current
  context) instead of sparrowed. The e2e scripts now always pin `DOCKER_HOST`.

## M4 — files, Rosetta and lifecycle

**Gate:** bind mounts work both ways; `uname -m` prints `x86_64` for amd64;
idle stop and on-demand restart work; idle memory < 60 MB; a stopped VM holds no memory.

### Bind mounts at the same absolute path (virtiofs)

```
$ B=/Users/mubasheerck/Development/sparrowed/build/e2e-bind
$ docker run --rm -v "$B:$B" -w "$B" alpine sh -c 'cat from-mac.txt; echo ... > from-container.txt; pwd'
container sees: written on the Mac
/Users/mubasheerck/Development/sparrowed/build/e2e-bind
mac sees: written in the container
-rw-r--r--  1 mubasheerck  staff  25 ... from-container.txt      (owned by the user on the Mac)
/tmp/spX...  -> tmp-ok          (host /private/tmp, also visible as /tmp)
/var/folders/56/.../T/tmp.ZZq2q3VNhA -> tmpdir-ok      ($TMPDIR)
```

Edits made on the Mac while a container runs:

```
echo v2-longer-content > live2.txt
after +0s: v2-                  <- size still cached (FUSE attribute cache)
after +1s: v2-longer-content
editor-style save (write temp + rename): visible immediately
```

Known limitation: VZ's virtiofs server caches attributes for about 1 s, so an
in-place rewrite can look stale for up to a second. Editors that save via
rename are unaffected. This is in addition to the documented v1 limit that
file-change events do not cross virtiofs.

### Rosetta (linux/amd64)

```
$ docker run --rm --platform linux/amd64 alpine:3.24 uname -m
x86_64
$ docker run --rm --platform linux/amd64 python:3.13-alpine python -c 'import platform,sys; ...'
x86_64 3.13.18
$ sparrowed status
Note:        this image will run through Rosetta (slower than arm64 images): alpine:3.24 (linux/amd64)
```

Pulling an amd64 variant used to overwrite the arm64 tag (classic overlay2
store). The guest now uses Docker 29's containerd image store, so both
platforms live under one tag:

```
Driver=overlayfs [driver-type io.containerd.snapshotter.v1]
default: aarch64  amd64: x86_64
alpine:3.24   ├─ linux/amd64 12.9MB   ├─ linux/arm64/v8 13.5MB
```

### Idle stop and on-demand restart

```
$ sparrowed config set vm.idle_stop 1m        (no containers running)
idle test start 00:41:31
INFO sparrowedd::engine: idle stop idle_s=61
00:42:37 Engine:      stopped
$ docker ps          ->  1.47 s, boots the VM again
Engine:      running (cold start 1374 ms, up 0s)
```

### Memory (release build)

```
== engine running, idle (no containers)
sparrowedd  11.9 MB
gvproxy     16.2 MB
sparrowedd + gvproxy: 28.2 MB (target < 60 MB)
== engine stopped
sparrowedd  12.8 MB; gvproxy not running (started per boot)
VZ VirtualMachine processes: running 2 (ours 565 MB RSS + Docker Desktop's), after stop 1 (Docker Desktop's only)
```

A stopped VM holds no memory: the framework's VM process for sparrowed exits.

### Clock sync

```
host:  19:15:12
guest after skew: 18:15:12                  (guest clock set back by 1 h)
guest re-synced within ~60s: drift now 0s
INFO sparrowedd::engine: guest clock sync woke=false stepped=true drift_ms=3600127
```

Wake detection (wall clock advancing more than the monotonic clock) has a
unit test. **Not run:** the real `pmset sleepnow` test, because it would put
this Mac to sleep mid-session. Run it by hand: `pmset sleepnow`, wake the Mac,
then `tests/e2e/guest-exec.sh date -u` and compare with `date -u`.

### zram swap and TRIM

```
/dev/zram0  partition  745396  0  100        comp_algorithm: lzo-rle lzo lz4 [zstd]
data.img allocated before: 929MiB
after writing 1 GiB: 1706MiB
after deleting it (no trim): 1707MiB
/mnt/data: 66480320512 bytes trimmed
after fstrim: 666MiB
```

TRIM passes through VZ's block device and punches holes in the sparse file.
The agent now trims on every shutdown and the daemon trims hourly, so
`sparrowed disk compact` is not needed.

### Sizing

On the 8 GB M1, defaults resolve to 4 CPUs / 3 GiB / 15 min idle stop / 64 GiB
sparse disk / zram 25 % (745 MB). Unit tests cover 4 GB, 16 GB and 64 GB hosts.

## M5 — signed updates, A/B slots, automatic rollback

**Gate:** guest upgrade A→B against a local manifest server signed with the
test key; bad sha256, bad signature, expired manifest and downgrade rejected;
a broken guest image rolls back automatically.

### Unit tests (`cargo test -p sparrowed-update`): 20 passed

There is a negative test for every rejection path:

```
manifest::tests::rejects_tampered_manifest ... ok           (bad signature: body changed)
manifest::tests::rejects_signature_from_untrusted_key ... ok
manifest::tests::rejects_when_no_keys_are_compiled_in ... ok (fail closed)
manifest::tests::rejects_garbage_signature ... ok
manifest::tests::rejects_expired_manifest ... ok
manifest::tests::rejects_manifest_from_the_future ... ok
manifest::tests::rejects_guest_downgrade ... ok
manifest::tests::rejects_app_downgrade ... ok
manifest::tests::rejects_wrong_channel ... ok
manifest::tests::accepts_valid_newer_guest / up_to_date_is_not_an_error ... ok
download::tests::only_https_is_allowed / file_urls_and_checksums / decompresses_zstd ... ok
slots::tests::stage_then_boot_switches_slots / failed_boot_rolls_back_and_is_not_retried /
  manual_rollback_swaps_slots / gc_keeps_current_previous_and_staged / missing_current_is_an_error ... ok
```

### End to end (`tests/e2e/update.sh`): 15 passed, 0 failed

A local `python3 -m http.server` serves `channels/stable/manifest.json(.minisig)`
and `guest/<ver>/*.zst`. The script generates a throwaway minisign key in
`tests/keys/` (gitignored) and uses a `sparrowedd` built with `--features test-keys`:

```
update available: guest image 2026.11.2
guest image 2026.11.2 staged (used at the next engine start); restart the engine to use it
PASS: guest 2026.11.2 downloaded, verified, staged
   guest reports: GUEST_VERSION=2026.11.2
PASS: VM now runs guest 2026.11.2 (slot B)
PASS: previous slot is 2026.11.1
PASS: hello-world works on 2026.11.2
PASS: bad sha256 rejected: sha256 mismatch for root.zst: expected 7abcc5f0…2c7c, got 3e0d4b1d…265c
PASS: nothing installed from the corrupt download
PASS: bad signature rejected: manifest signature is invalid: The signature verification failed
PASS: expired manifest rejected: manifest expired at 2026-10-20T19:32:44Z; refusing a stale or frozen update channel
PASS: downgrade rejected: refusing downgrade of guest image: offered 2026.11.0, installed 2026.11.2
PASS: broken guest 2026.11.3 staged (valid signature + sha)
   restart with broken image took 8s
Rollback:    guest 2026.11.3 failed to start (VM stopped during boot: cannot mount root image (EROFS) from /dev/vda); rolled back to 2026.11.2
PASS: engine running after rollback
PASS: rolled back to 2026.11.2
PASS: rollback reported in status
PASS: current slot is 2026.11.2
PASS: 2026.11.3 recorded as failed (never retried)
```

The full log is in `build/evidence/m5-update-e2e.log`. The broken image's
initramfs printed `FATAL: cannot mount root image` and powered off. The daemon
saw the VM stop, switched `current` back, booted the previous slot and reported
the reason, all within one `sparrowed restart`.

### Release tooling

- `release/make-manifest.sh` builds the manifest (hashes computed from the published files).
- `release/sign.sh` signs with minisign.
- `release/upload-r2.sh` uploads artifacts first and manifests last.

The e2e test uses the first two. Uploading needs R2 credentials and was not run.

### Not done in M5

- **Release public key:** `RELEASE_KEYS` is empty, so every manifest is
  rejected until the maintainer generates the key in the GitHub `release`
  environment and pastes the public half into `crates/sparrowed-update/src/keys.rs`.
- **App self-update:** the app archive is downloaded, verified and unpacked
  into `staging/app-<ver>/`, but the binaries are not swapped in yet. That
  waits for the release archive layout in M6 (see the M6 notes).

## M6 — menu-bar app, installer, setup/reset/uninstall, SBOM and scan

**Gate:** the v1.0 end-to-end checklist. `make e2e` runs four suites:
`tests/e2e/{core,update,fresh-install,app-update}.sh`.

### `tests/e2e/core.sh`: 12 passed, 0 failed (against the installed `~/.sparrowed`)

```
   cold start 1: 1062 ms
   cold start 2: 1321 ms
   cold start 3: 996 ms
PASS: cold start to Docker ready <= 3 s (worst 1321 ms)
PASS: hello-world from stopped VM in 1207 ms (< 5 s)
PASS: curl localhost:8080 -> 200                          (Compose: web + Postgres 17 + Redis 7)
PASS: port 8080 listens on loopback only: 127.0.0.1:8080 [::1]:8080
PASS: 127.0.0.1-bound port reachable from the Mac         (-p 127.0.0.1:8082:80)
PASS: Mac file visible in container
PASS: container write visible on the Mac
PASS: uname -m on linux/amd64 = x86_64
PASS: guest clock skewed by 1 h re-synced (drift 1s)
PASS: sparrowedd + gvproxy = 30 MB (< 60 MB)
PASS: idle stop fired
   VZ VM processes while stopped: 1 (Docker Desktop's own VM counts as 1 if it runs)
PASS: docker ps booted the VM again
```

### `tests/e2e/fresh-install.sh`: 12 passed, 0 failed

The test serves `release/install.sh` from a local release server and installs
into an isolated `SPARROWED_HOME`, `DOCKER_CONFIG` and `SPARROWED_APP_DIR`, so
the developer's real setup is untouched:

```
✓ sha256 verified
✓ installed binaries into /tmp/spe2e/home/bin
✓ installed /tmp/spe2e/apps/Sparrowed.app
✓ Created Docker context `sparrowed` -> unix:///tmp/spe2e/home/run/docker.sock
Downloading the guest image…
update available: guest image 2026.11.2
guest image 2026.11.2 staged (used at the next engine start)
PASS: hello-world after fresh install
   install + first hello-world (incl. guest + image download): 10s
PASS: fresh install to hello-world in 10s (< 60 s)
PASS: installed sparrowedd carries the virtualization entitlement
PASS: Sparrowed.app installed
PASS: reset deleted the data disk
PASS: fresh engine after reset has no old volumes
PASS: uninstall --keep-data kept only the data disk          (left: home/vm, home/vm/data.img)
PASS: app removed
PASS: docker context removed
PASS: daemon stopped
PASS: gvproxy stopped
PASS: uninstall --delete-data removed everything
```

The release server runs on localhost, so download times are optimistic. The
guest image is about 66 MiB on a real connection.

### `tests/e2e/app-update.sh`: 10 passed, 0 failed

```
PASS: installed sparrowedd 0.1.0
sparrowed 0.1.1 downloaded; it is installed when the engine is stopped
PASS: app 0.1.1 downloaded, verified and staged
PASS: running container untouched while the engine runs
PASS: update waits while the engine runs (still 0.1.0)
PASS: daemon installed the update and exited for restart
PASS: sparrowedd now reports 0.1.1
PASS: CLI replaced too (sparrowed 0.1.1)
PASS: new sparrowedd re-signed with the entitlement
PASS: menu-bar app installed by the update
PASS: containers and data kept across the app update
```

### `tests/e2e/update.sh`: 19 passed, 0 failed (isolated home, test-only versions)

The output is in `build/evidence/m5-update-e2e.log`. On top of M5 it adds:
- a manual rollback that the next update check does not undo;
- an oversized artifact rejected ("larger than the 60193653 bytes the signed
  manifest says; download aborted");
- a failed version that is no longer offered.

### Menu-bar app (`app/`, Tauri 2, tray only)

- It is built with `cargo build --release --features custom-protocol` and
  packaged by `release/package-app.sh` (4.7 MB, ad-hoc signed, `LSUIElement`).
- It runs as `"ApplicationType"="UIElement"`, so it has no Dock icon.
- The menu shows engine state, start/stop/restart, resources, containers
  grouped by Compose project with "Open http://localhost:PORT", port
  conflicts, a Rosetta note, update and rollback notices, and Open Logs.
- It polls the daemon (`/v1/status`, `/v1/containers`). That polling does not
  count as Docker activity: idle stop fired with the app running (see core.sh).
- **Not verified visually:** screenshots need Screen Recording permission,
  which this session lacks. Please open the menu and check it.

### SBOM and vulnerability gate (`make sbom scan`)

```
guest         637 packages      (Alpine packages, Docker static binaries' Go modules, kernel modules)
host-tools    268 packages      (gvproxy, docker CLI, compose, buildx, osxkeychain)
rust          141 packages      (Cargo.lock)
== grype: guest        critical+high with fix: 14
== grype: host-tools   critical+high with fix: 19
== grype: rust         critical+high with fix: 0
scan: FAILED
```

The gate works, and it currently **blocks a release** (superseded the same day: the components are now built from source and the scan is green; see below). All the findings are
Go modules inside upstream binaries: `golang.org/x/net` v0.55–0.59 and
`go-jose` in Docker/containerd, and the Go 1.27.1 stdlib plus `moby/go-archive`
in gvproxy/compose/buildx. Fixing them needs newer upstream releases (bump in
`components.lock.toml`) or reviewed entries in `security/triage.toml` (each
with a reason, a reviewer and an expiry). A maintainer has to make those
decisions; nothing was auto-triaged. The grype DB takes about 3 GB in
`~/Library/Caches/grype` and was deleted after the scan because the disk was full.

## Adversarial review (between M5 and M6)

A background workflow ran 6 independent reviewers, one per dimension: update
security, FFI and threading, daemon lifecycle, guest scripts, agent protocol,
and CLI host safety. Each finding of medium severity or above was then checked
by a separate skeptic told to refute it. **21 of 22 were confirmed. All 21 are
fixed** (commit `fix: address adversarial review findings`). Highlights:

| Severity | Finding | Fix (and how it was verified) |
| --- | --- | --- |
| High | The menu-bar app's 3 s Docker poll reset the idle timer, so the VM never idle-stopped | The app polls the daemon's quiet `/v1/containers`; idle stop counts only connections that moved data. core.sh "idle stop fired" with the app running |
| High | `-p 127.0.0.1:X:Y` ports were forwarded but unreachable (DNAT only matches locally) | The agent splices `192.168.127.2:X` to the container. core.sh: 127.0.0.1-bound port returns 200 |
| Medium | Host-side boot errors blacklisted a new guest image | Only image faults roll back |
| Medium | Concurrent update applies shared a work dir | Apply lock + unique dir + cleanup |
| Medium | No download size cap | Signed sizes required; `--max-filesize`. update.sh "oversized artifact rejected" |
| Medium | An older manifest could replace a newer staged update | Newest of current/staged is "installed"; `stage` refuses older |
| Medium | Failed or rolled-back versions were re-downloaded and re-applied | Blocked list. update.sh verifies both |
| Medium | The e2e update test polluted the real `~/.sparrowed` | Isolated home, test-only `0.0.x-e2e` versions; the real install state was cleaned up |
| Medium | Raising `vm.disk_max` never grew the filesystem | `resize2fs` online. Verified 62.4G → 64.4G |
| Medium | Data disk: no fsck; mount errors hidden | `e2fsck -p` first; real error shown; `mount-ro` at shutdown |
| Medium | dockerd killed about 6 s into shutdown | `retry=TERM/20/KILL/5`, `shutdown-timeout: 15`. Verified a SIGTERM handler that takes 8 s completes |
| Medium | uninstall could delete arbitrary dirs via `SPARROWED_HOME`, or touch the global LaunchAgent/context/app | Allowlist; refuses `/` and `$HOME`; ownership checks (unit tests) |
| Medium | `config set key ""` silently unset (`files.shares ""` re-shared all of `$HOME`) | Empty values rejected; `files.shares none` |
| Medium | Accept loops died on EMFILE | Back off and continue; open-file limit 10240 |
| Medium | Port events lost in bursts or on reconnect | Authoritative snapshots + reconcile |
| Low | Duration overflow panic; unpinned build tools; `--system-socket` overwrote other tools' links | Fixed |

Further bugs found while verifying the fixes, and fixed:
- `docker compose build` left BuildKit session connections open forever, which
  also blocked idle stop. The proxy now detects a client that hung up, and
  idle accounting ignores silent connections.
- `sparrowed status | head` panicked on the broken pipe.

### Open: one unexplained agent failure

While verifying fixes, the guest agent **once** stopped answering 20 s after a
boot. The daemon got one non-JSON line on the control channel, then could not
reconnect, and the VM had to be force-stopped. It **did not reproduce** in a
later soak (2 restarts with disk growth and slow-stopping containers, 12 rounds
of mixed API traffic, 0 errors). Killing the agent on purpose shows
supervise-daemon restarts it within about 1.5 s and the daemon reconnects.

Mitigations:
- the agent runs on two threads, so a single blocking call cannot stall both listeners;
- agent panics are written to the kernel log, so they land in `console.log`;
- the daemon logs the offending bytes when it gets a bad control message.

If it happens again, `console.log` and `sparrowedd.log` will show the cause.

### Found after M6: Docker Desktop kept sparrowed's VM awake

After the e2e run, the engine stayed up for about 4 hours despite
`vm.idle_stop = 15m`. `lsof` showed the client: Docker Desktop's
`com.docker.build` (`/Applications/Docker.app/Contents/MacOS/com.docker.build`).
It watches **every** Docker context, including `sparrowed`, over long-lived
connections with periodic traffic. Any Mac with both installed would never
idle-stop, and the monitor could even boot a stopped VM.

Fix: the proxy reads the client's PID (`LOCAL_PEERPID`) and executable path
(`proc_pidpath`). Known background monitors (`com.docker.build`,
`com.docker.backend`) get a 503 while the engine is stopped (they never boot
it) and do not count as activity while it runs. After the fix, with Docker
Desktop running:

```
started 00:40:30
counted api_connections: 0
00:41:37 Engine:      stopped          (idle stop idle_s=64)
00:42:22 after 45s more: Engine:      stopped
```

## Second review round and final verification

Two more adversarial review workflows ran after M6:
- one focused on the installer, release scripts, CI, the menu-bar app and app self-update;
- one re-reviewing the M0–M5 areas, which now include the first-round fixes.

The verifiers confirmed **37 findings** (all 19 from the first workflow and
18 of 20 from the second). A few were duplicates. All are fixed except the
data-disk repair command, which is documented instead (see the README).

| Severity | Finding | Fix |
| --- | --- | --- |
| **Critical** | `install.sh` could not unpack the `.tar.zst` archive on a stock Mac (macOS `tar` needs an external `zstd`; it only worked here because of Homebrew) | The archive is now `.tar.xz`, which `/usr/bin/tar` reads natively. The e2e suites run the installer with `PATH=/usr/bin:/bin:/usr/sbin:/sbin` |
| High | `make guest` always used `cargo zigbuild`, which the Linux CI runners lack | Plain `cargo build` on arm64 Linux |
| High | The release publish job read artifacts from the wrong paths | Named downloads, `jq` for the version, fail if empty |
| High | The weekly resign job would sign whatever the bucket served | Verifies the current signature with `release/keys/current.pub` and checks the channel first |
| High | The stable channel was never published (`promote` ignored) | A real `promote` job: verify beta, re-sign as stable, mark the GitHub release latest |
| High | A cancelled IPC request (client hangs up) could abort a half-done stop | Lifecycle operations run in their own task |
| Medium | GitHub Releases mirror never populated; host tools, kernel and app deps missing from the scan gate; release version not tied to the tag; published guest artifacts could be overwritten | `gh release` mirror; `make host-tools` before the SBOM; kernel and app SBOMs plus `cargo audit` for the app lockfile; tag must equal the Cargo version; refuse to overwrite a guest version with different bytes |
| Medium | App self-update: no rollback; no restart without launchd; re-downloads; partial extraction; race with an on-demand start | Keeps `bin/.prev`, restores after 3 failed starts and blocks that version; respawns itself when not under launchd; already-staged check; atomic unpack with layout check; install holds the lifecycle lock |
| Medium | `min_app` was compared with the offered app instead of the running one | Compared with the installed app |
| Medium | Blank-disk check failed open on read errors (risk of formatting real data) | Fails closed: a full 4 MiB read of zeros is required |
| Medium | Data-disk failures counted as guest-image faults (blocked updates) | Tagged `[data-disk]`, never rolled back |
| Medium | Port snapshot over 64 KiB was dropped silently | Line limit is now 1 MiB; encode failures are logged |
| Medium | Splice accept loop spun on errors; per-connection tasks outlived the splice; agent had 1024 fds | Backoff, a JoinSet owned by the listener, `rc_ulimit -n 65536` |
| Medium | LaunchAgent had no `ExitTimeOut` (launchd kills after 20 s mid-shutdown); re-running setup restarted the engine without asking; `start_daemon` used another home's LaunchAgent | `ExitTimeOut 75`; setup is idempotent and asks before stopping running containers; ownership check |
| Medium | `network.expose_to_lan` change gave no restart hint | Restart hint |
| Low | Requests handled one at a time in the agent (shutdown could queue behind fstrim); start timeout left a half-started VM; plugins ignored `DOCKER_CONFIG`; `SPARROWED_APP_DIR` not remembered | Concurrent request handling; VM stopped on start timeout (not counted as an image fault); `DOCKER_CONFIG` honoured; app dir saved in the LaunchAgent |

### Final `make e2e` on the reference M1 (after all fixes)

```
core e2e: 12 passed, 0 failed          cold start 1072 / 1314 / 1183 ms; hello-world from stopped VM 1243 ms; 28 MB idle
update e2e: 19 passed, 0 failed
fresh-install e2e: 12 passed, 0 failed  install + first hello-world 13 s (installer run with a stock macOS PATH)
app-update e2e: 10 passed, 0 failed
e2e summary:  PASS core · PASS update · PASS fresh-install · PASS app-update
```

The full log is in `build/evidence/final-e2e.log`.

## 6 Nov 2026: no vulnerable libraries (decision #20)

You asked for no vulnerable libraries or packages at all. Every upstream
release we bundled was already its newest version and still embedded
vulnerable Go modules, so those components are now built from source
(`third_party/README.md`).

### Before: the shipped binaries against the 6 Nov vulnerability data (all severities)

```
guest        Critical 3, High 17, Medium 8, Low 3, Unknown 2   (14 distinct advisories)
host-tools   Critical 5, High 29, Medium 9, Unknown 6          (24 distinct advisories)
kernel       High 3, Medium 4, Low 2   (all CPE false positives: no distro data; Alpine's secdb has them fixed)
app          Medium 1                  (glib, a Linux-only GTK crate that never reaches the macOS app)
rust         0
```

Two of the vulnerable binaries were invisible to the scan. The docker CLI is
built upstream in GOPATH mode, so it records no module versions, although it
vendored `golang.org/x/net` v0.60.0 and the unpatched docker/distribution
client. `docker-init` (tini from Docker's bundle) was not in any SBOM.

### Build (`make third-party`, M1, Mac under load)

```
third-party-linux   657 s   dockerd, docker-proxy, containerd, containerd-shim-runc-v2, runc, busybox(-static)
third-party-darwin  555 s   docker, docker-buildx, docker-compose, gvproxy
guest 2026.11.3     113 s   69,581,365 bytes download (66 MiB; 2026.11.2 was 70,252,215)
```

Every built binary is checked with `go version -m`. Each one is built with
go1.26.10 and links the raised modules:
`golang.org/x/net` v0.62.0, `x/crypto` v0.58.1-0.20261009181718-2f1f834330b2,
`go-jose/v4` v4.1.6, `cilium/ebpf` v0.22.0, `moby/sys/user` v0.4.1,
`klauspost/compress` v1.20.2, `moby/go-archive` v0.3.3 and
`insomniacslk/dhcp` v0.0.0-20260719225207. docker-buildx no longer links
`github.com/docker/docker`. dockerd and docker both contain the
docker/distribution digest-check patch, /bin/busybox and the initramfs
busybox both contain the wget fix, runc is static-pie, and docker-compose's
minimum macOS is 11.0. A full clean run of the pipeline passed.

### After: `release/scan.sh` (grype 0.121.1, DB built 2026-11-06T06:21Z)

The gate now fails on any untriaged finding.

```
== grype: guest        findings: 0 (triaged and ignored: 4)
== grype: extras       findings: 0 (triaged and ignored: 1)
== grype: host-tools   findings: 0 (triaged and ignored: 1)
== grype: rust         findings: 0 (triaged and ignored: 0)
== grype: app          findings: 0 (triaged and ignored: 0)
scan: no untriaged vulnerabilities
```

The 6 ignored matches are the two advisories our patches fix. grype
reports them by version only:
CVE-2025-60876 (busybox, busybox-binsh, ssl_client, busybox-static
1.37.0-r31) and GHSA-685w-q87j-wqw3 (github.com/docker/distribution
v2.8.3+incompatible in dockerd and the docker CLI). Between the first and
the final scan, a new High advisory appeared (GO-2026-6865,
`klauspost/compress` v1.20.0 in containerd and compose). The gate caught it,
and it is fixed by a `go_get` raise.

`make lint` (fmt, clippy, cargo-deny, cargo-audit, check-pins) and `make
test` pass.

### `make e2e` with the rebuilt components: 53 passed, 0 failed

```
core 12 · update 19 · fresh-install 12 · app-update 10
cold start to Docker ready <= 3 s (worst 2922 ms)
hello-world from stopped VM in 1938 ms (< 5 s)
fresh install to hello-world in 20 s (< 60 s)
sparrowedd + gvproxy = 18 MB (< 60 MB)
```

These times are slower than overnight because the Mac was busy (load
average 7 to 11). An A/B run settles it: the pre-fix image was rebuilt
byte-identically from the previous commit, and both images were booted
alternately, 7 times each, under the same load:

```
2026.11.2 (upstream binaries)  mean boot 1680 ms, docker ready at guest 1212 ms
2026.11.3 (source builds)      mean boot 1632 ms, docker ready at guest 1170 ms
```

The source builds do not slow down boot.

### Milestone gates: what is still open

My earlier summary said every gate passed except the sleep/wake check. That
overstated it. Against the gates as written:

| Gate | Status |
| --- | --- |
| M0: image builds in CI; kernel check; SBOM and scan green | Kernel check passes. CI has never run (nothing pushed). The scan is green only since this change. |
| M1: boots, console log, agent ready over vsock | Passed |
| M2: hello-world through the context; seccomp active | Passed |
| M3: Compose app on localhost; bind mounts; VPN DNS checked | Passed except VPN DNS: no VPN on this Mac |
| M4: start ≤ 3 s; idle stop; zram; Rosetta; clock after wake | Passed except the clock after a real sleep (only a forced 1 h skew was tested) |
| M5: signed manifest on R2; A/B update and rollback fault tests | Fault tests pass against a local signed server. No R2 bucket, domain or release key yet |
| M6: full E2E checklist on an 8 GB M1 | The automated suite passes (53/53). The menu-bar visual check and sleep/wake are manual and still open |

## 6 Dec 2026: first CI runs on GitHub (M0 gate "image builds in CI")

The repo was pushed and made public (bytekat/sparrowed). First runs and the
fixes they needed:

| Run | Result | Cause, fix |
| --- | --- | --- |
| ci 47596112759 | macos job failed in 1 s | `macos-14` runners retired; workflows moved to `macos-15` (binaries still target macOS 14) |
| guest 47596207433 | failed | gitlab.alpinelinux.org answers runners with HTTP 418; busybox recipe fetched from Alpine's GitHub mirror (same sha256) |
| guest 47596916334 | failed | Alpine replaced 11 pinned revisions; new weekly `lock-guest` workflow re-resolved them (kernel 6.18.66, busybox r32 for CVE-2026-140044, openssl 3.5.10) |
| scan 47598920663 | failed | grype not on PATH (fixed), then real findings: Go 1.26.10 stdlib (8 High, 2 Medium) and otel 1.46.0 (2 Medium); Go 1.26.11, otel 1.47.0 via go_get, docker-credential-osxkeychain 0.9.13 (built with Go 1.27.4); cookie 0.18.3 and url 2.5.9 in the app |

Final state on commit "fix(host-tools): docker-credential-osxkeychain 0.9.13":

```
ci     47602383202  success  (macos-15: lint, test, release build, agent; linux arm64)
guest  47602383207  success  (kernel + initramfs + root.erofs, check-kernel self-test, QEMU smoke test)
scan   47602383515  success
       guest 0 findings (4 triaged) | extras 0 (1) | host-tools 0 (1) | rust 0 | app 0
CodeQL 47602382663  success
lock-guest 47598946983 success (pins current)
```

## 6 Dec 2026: release keys in place

- Keys made with `release/keys/make-keys.sh` on a RAM disk: main `sparrowed-2026a`
  (minisign key id B39C388C9275ED64), standby `sparrowed-2026b` (202866C106E6E664).
  Secret halves only in the maintainer's password manager, a USB stick, and (main,
  password-free) the `release` and `resign` environments.
- resign 47611845925: key self-test passed (`signed selftest -> selftest.minisig
  (verified against release/keys/current.pub)`); then HTTP 403 from
  downloads.sparrowed.com: `cf-mitigated: challenge` (Cloudflare Bot Fight Mode
  challenging the runner). Bot protection turned off for the zone.
- resign 47612274859: success: self-test passed, `stable: not published yet,
  skipped`, `beta: not published yet, skipped`.

## 6 Dec 2026: `sparrowed repair-disk`

tests/e2e/repair-disk.sh (throwaway SPARROWED_HOME, guest from CI run 47615435642):

```
PASS: repair on a healthy disk reports no errors      (e2fsck -fy found no errors (exit 0))
PASS: one backup clone kept
PASS: volume data survives the repair
PASS: engine running after repair
PASS: a failed start points at sparrowed repair-disk  (root inode wiped: mount "Bad message")
PASS: repair-disk fixes the damaged disk              (e2fsck -fy found and fixed errors (exit 1))
PASS: engine running after the repair
PASS: the backup holds the disk exactly as it was before the repair
PASS: backup is mode 0600
repair-disk: 9 passed, 0 failed
```

The first run found a gap: a disk marked clean skips the boot-time `e2fsck -p`,
so a checksum error first shows up as a mount failure, whose message did not
mention repair-disk. Fixed in the initramfs (commit "fix(guest): a data disk
that fails to mount points at repair-disk").

## 7 Dec 2026: full e2e on the installed release build

Release build of `main` (e24d14c, then f6a5e8a) installed with `make install-dev
PROFILE=release`, guest image from CI. Replaced the old pre-rename dev rig
(`sparrowedd`); `~/.sparrowed/vm/data.img` kept.

| Suite | Result | Notes |
| --- | --- | --- |
| core | 13/13 | cold start worst 1212 ms; hello-world from stopped VM 1394 ms; idle memory 18 MB |
| update | 19/19 | |
| fresh-install | 12/12 | install + first hello-world 14 s |
| app-update | 10/10 | |
| repair-disk | 9/9 | |

Manual checks on the installed build:

- seccomp: `Seccomp: 2`, `SecurityOptions=[name=seccomp,profile=builtin name=cgroupns]`.
- zram: `/dev/zram0` 745396 KiB swap, zstd.
- CPU use (new): one busy-loop container on 4 CPUs → `4 CPUs (25% in use)`; after stopping it → `0% in use`.
- Restart: a `--restart unless-stopped` nginx and a volume survive `sparrowed restart`
  (6 s) and a daemon shutdown + `sparrowed start`; the published port answers 200 after both.
- git-URL build: the first installed image still showed BuildKit's `unknown scheme git:
  not found`. BuildKit v0.34.2 enables git sources only if `git version` succeeds at
  dockerd start; the stand-in now answers that (f6a5e8a). Result:
  `git stderr: sparrowed: building from a git URL needs git, which sparrowed's VM does not
  include. Clone it on your Mac and build the folder instead: …`. core.sh now checks it.

Test fixes found on the way: the port-8080 check counted another local server
(`http-server` on `*:8080`) as sparrowed's; it now counts gvproxy only and checks the
Compose app's reply. `make fetch-guest` now creates `build/guest/dist/*.zst` for the
update suites.

## 7 Dec 2026: clock after a real sleep (M4 / E2E checklist)

Engine running with a container (so idle stop could not interfere), then
`pmset sleepnow`; the Mac slept about 15 minutes. Guest vs Mac clock, busybox
`date` (1 s resolution, so about ±1 s):

```
before sleep: drift +0.2 s at 10:02:05
pmset sleepnow at 10:02:13
woke at 10:17:19 after about 901s asleep
  +0s: drift -899.8 s
  +2s: drift +0.6 s
  +4s … +30s: drift between -0.4 s and +0.5 s
INFO sparrowed_daemon::engine: guest clock sync woke=true stepped=true drift_ms=899828
```

The guest clock stops while the Mac sleeps; the daemon's wake detection (5 s
tick) stepped it by 899.8 s right after wake. Passed: drift is under 2 s from the
first sample after the resync. For the first few seconds after a wake the guest
clock can still be behind; see `docs/IDEAS.md` (resync on the macOS wake
notification).

## 7 Dec 2026: VPN DNS (M3) — split DNS and a full-tunnel VPN

**Split DNS**, set up the way VPN clients do it: `/etc/resolver/sparrowed-test.internal`
pointing at a test DNS server on 127.0.0.1:15353 (`tests/e2e/testdns.py`), which answers
`*.sparrowed-test.internal` with 10.99.0.7.

| Lookup from a container | gvproxy 0.9.0 | gvproxy 0.9.1 |
| --- | --- | --- |
| node:22-alpine `dns.lookup` | `ENOTFOUND` | 10.99.0.7 |
| alpine `nslookup` (A + AAAA) | NXDOMAIN | 10.99.0.7 |
| debian `getent ahosts` | 10.99.0.7 | 10.99.0.7 |

0.9.0 answered A through the macOS resolver but forwarded AAAA to `/etc/resolv.conf`'s
servers (NXDOMAIN); musl fails the whole lookup when any answer is NXDOMAIN. Fixed by
gvproxy 0.9.1 (#6). `tests/e2e/split-dns.sh`: 6/6.

**Full-tunnel VPN**: Cloudflare WARP (DNS proxy on 127.0.2.2). Checks: node/alpine and
debian lookups, alpine `nslookup` (no NXDOMAIN), HTTPS from a container
(`cdn-cgi/trace` shows `warp=on`/`off`), `docker pull`, the split-DNS name,
`host.docker.internal` to a server on the Mac, a published port on localhost.

| Situation | Result |
| --- | --- |
| WARP on, engine started with WARP on | 8/8 |
| WARP disconnected while sparrowed ran (same gvproxy pid 59688) | 8/8 |
| WARP reconnected while sparrowed ran (same pid) | 8/8 |
| Cold starts with WARP on | 1799, 1612, 1604, 1537 ms |

Observation: the first on-demand start after 24 min stopped took 8024 ms
(`vm_started_ms=1144`, agent hello at guest uptime 2130 ms, Docker ready at 6350 ms;
normally about 210, 400 and 1240 ms). Every stage was slower, including ones without
networking, so it was not WARP; most likely the VM's files had left the page cache while
the Mac was busy. The 3 s cold-start figures are back-to-back restarts; a first start after
a long idle can be slower. See `docs/IDEAS.md`.

## First public release: v0.1.0 and v0.1.1 on the beta channel (7 Dec 2026)

Closes M5 (signed manifest on the real R2 bucket).

- **v0.1.0** (release run 47771611002, approved by mubasheerck) published guest
  2026.12.1, the app archive and the beta manifest and installer. The first try
  (run 47768975352) failed before publishing: `package.sh` with a relative output
  path; fixed in 0a025c5, tag moved, nothing had been published.
- **Beta check of v0.1.0 failed:** the beta installer left the install on the
  stable channel, so the guest download hit `channels/stable/manifest.json` (404).
  Fixed in PR #7 (installer channel, guest reuse for app-only releases, e2e
  `FRESH_CHANNEL=beta`). 0.1.0 is never promoted.
- **v0.1.1** (release run 47778261816, approved by mubasheerck): publish log
  `guest 2026.12.1: already published, reusing the published files`.
- Checks from this Mac against the live server:
  - `channels/beta/manifest.json`: `Signature and comment signature verified`
    with `release/keys/current.pub`; app 0.1.1, guest 2026.12.1 (sha256 prefixes
    47aba334…, 9d3a002e…, c9e3c12a…, unchanged from v0.1.0), expires
    2026-12-21T08:35:27Z.
  - `channels/beta/install.sh`: signature verified; `VERSION="0.1.1"`, `CHANNEL="beta"`.
  - `curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/channels/beta/install.sh | sh`
    into a throwaway home (`--no-use-context --no-launch-agent`):
    `✓ update channel: beta`, guest 2026.12.1 staged, `Hello from Docker!`.
    Install to first hello-world 53 s over the internet (66 MB guest); cold start
    2578 ms; `sparrowed-daemon 0.1.1 · guest 2026.12.1 · Docker 29.9.3`. Uninstalled
    with `--delete-data` afterwards.
- Stable channel and root `install.sh` stay 404 until the promotion (earliest 9 Dec).

## v0.1.2 on the beta channel (12 Dec 2026)

- Contents: serde_json 1.0.157 (RUSTSEC-2026-0649, -0650, -0659); Go 1.27.5 and
  golang.org/x/net 0.64.0 in every bundled Go component, x/crypto v0.61.0,
  docker-credential-osxkeychain 0.9.14 (GO-2026-7037, -7038, -7039, -7049, -7051,
  -7052); guest 2026.12.2 (linux-virt 6.18.67, libseccomp 2.6.2 after Alpine
  replaced the 6.18.66 / 2.6.1 pins in place); installer message fixed; new logo.
- PR #8 checks: ci, guest (build + QEMU boot), scan (0 untriaged), CodeQL, app all
  green. Local `make e2e` with the CI guest artifact: core, update, fresh-install,
  app-update, repair-disk, split-dns, fresh-install-beta all PASS; cold starts
  1507/1522/1451 ms; `docker --context sparrowed version`: server Go go1.27.5; the
  VM's dockerd, containerd and runc carry go1.27.5.
- Release run 48918174008 (tag v0.1.2 on b712dda): guest, app, scan, publish success.
- `channels/beta/manifest.json` and `channels/beta/install.sh`: `Signature and
  comment signature verified` with `release/keys/current.pub`; app 0.1.2, guest
  2026.12.2, expires 2026-12-26T02:56:35Z; `VERSION="0.1.2"`, `CHANNEL="beta"`;
  the installer prints `✓ sha256 verified`.
- Internet install into a throwaway home (`--no-use-context --no-launch-agent`):
  `Hello from Docker!` 54 s after starting the install; cold start 2042 ms;
  `sparrowed-daemon 0.1.2 · guest 2026.12.2 · Docker 29.9.3`, engine Go go1.27.5.
  Removed afterwards.
- Promotion to stable: from 14 Dec 2026 (48 h on beta), severity low, advisories
  as above.

## v0.1.2 promoted to stable (14 Dec 2026)

- Promote run 49241743800 (dispatch: tag v0.1.2, severity low, the nine
  advisories above, `prompt_restart=false`; approved by mubasheerck), started
  54 h after `app-0.1.2` was published on beta (48 h required): success.
- `channels/stable/manifest.json` and the root `install.sh`: `Signature and
  comment signature verified` with `release/keys/current.pub` (trusted comments
  dated 2026-12-14T08:14:36Z); channel stable, app 0.1.2 (sha256 8fa9bbdf…),
  guest 2026.12.2, expires 2026-12-28T08:14:36Z, `security.severity` low with
  RUSTSEC-2026-0649, -0650, -0659 and GO-2026-7037, -7038, -7039, -7049, -7051,
  -7052; `VERSION="0.1.2"`, `CHANNEL="stable"`.
- GitHub: `app-0.1.2` is no longer a prerelease and is marked Latest;
  `manifest-stable.json(.minisig)` attached.
- `curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sh`
  into a throwaway home (stock PATH, `--no-use-context --no-launch-agent`):
  `Hello from Docker!` 58 s after starting the install; cold start 2164 ms;
  `sparrowed-daemon 0.1.2 · guest 2026.12.2 · Docker 29.9.3`, engine Go go1.27.5;
  `sparrowed update --check`: up to date. Removed with `uninstall --delete-data`.
