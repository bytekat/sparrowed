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
