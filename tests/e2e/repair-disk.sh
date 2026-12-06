#!/bin/sh
# `sparrowed repair-disk` end to end, in a throwaway SPARROWED_HOME (the real
# ~/.sparrowed and its data disk are never touched):
#   1. a healthy disk: repair reports no errors, keeps a clone, data survives
#   2. a damaged disk (root directory inode wiped while stopped): a normal
#      start fails with [data-disk] and points at repair-disk; repair-disk
#      fixes it, the engine runs, and the clone still holds the damaged disk
# Needs: target/release binaries (built here), build/host-tools/docker and
# gvproxy, and a guest image with repair support in $GUEST_DIR (default
# build/guest: Image, initramfs, root.erofs; `make guest` or `make fetch-guest`).
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
GUEST_DIR=${GUEST_DIR:-$repo/build/guest}
E=$repo/build/e2e-repair
export SPARROWED_HOME=$E/home
export DOCKER_HOST=unix://$SPARROWED_HOME/run/docker.sock
unset DOCKER_CONTEXT
S=$SPARROWED_HOME/bin/sparrowed
D=$SPARROWED_HOME/bin/docker
DISK=$SPARROWED_HOME/vm/data.img

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }
cleanup() {
	curl -s --unix-socket "$SPARROWED_HOME/run/daemon.sock" -X POST http://x/v1/shutdown >/dev/null 2>&1 || true
	i=0
	while pgrep -f "$SPARROWED_HOME/bin/sparrowed-daemon" >/dev/null && [ $i -lt 120 ]; do sleep 0.25; i=$((i + 1)); done
}
trap cleanup EXIT

echo "== setup (throwaway home $SPARROWED_HOME)"
cargo build -q --release -p sparrowed-daemon -p sparrowed-cli
rm -rf "$E"
mkdir -p "$SPARROWED_HOME/bin" "$SPARROWED_HOME/images/a"
for b in sparrowed-daemon sparrowed; do install -m 0755 "target/release/$b" "$SPARROWED_HOME/bin/$b"; done
for t in gvproxy docker; do install -m 0755 "build/host-tools/$t" "$SPARROWED_HOME/bin/$t"; done
codesign -s - --force --entitlements entitlements/sparrowed-daemon.entitlements "$SPARROWED_HOME/bin/sparrowed-daemon" 2>/dev/null
for f in Image initramfs root.erofs; do cp "$GUEST_DIR/$f" "$SPARROWED_HOME/images/a/$f"; done
ln -s a "$SPARROWED_HOME/images/current"
# Small disk, no shares, no updates: fast and self-contained.
printf '[vm]\ndisk_max = "4GiB"\n[files]\nshares = []\n[update]\nauto = false\n' >"$SPARROWED_HOME/config.toml"
# `sparrowed start` launches this home's daemon in the background.

echo "== 1. healthy disk"
"$S" start >/dev/null
"$D" pull -q alpine:3.24 >/dev/null
"$D" volume create keep >/dev/null
"$D" run --rm -v keep:/k alpine:3.24 sh -c 'echo sparrowed-keep > /k/f'
out=$("$S" repair-disk --yes 2>&1) && rc=0 || rc=$?
echo "$out" | sed 's/^/   /'
[ $rc -eq 0 ] && echo "$out" | grep -q 'found no errors (exit 0)' &&
	ok "repair on a healthy disk reports no errors" || bad "healthy repair (rc $rc)"
n=$(ls "$SPARROWED_HOME/vm" | grep -c '^data.img.before-repair-' || true)
[ "$n" -eq 1 ] && ok "one backup clone kept" || bad "expected 1 backup, found $n"
v=$("$D" run --rm -v keep:/k alpine:3.24 cat /k/f 2>&1 || true)
[ "$v" = sparrowed-keep ] && ok "volume data survives the repair" || bad "volume data after repair: $v"
"$S" status | grep -q 'running' && ok "engine running after repair" || bad "engine not running after repair"
rm -f "$SPARROWED_HOME"/vm/data.img.before-repair-*

echo "== 2. damaged disk"
"$S" stop >/dev/null
# Wipe the root directory's inode (inode 2): e2fsck -p refuses to fix that
# ("UNEXPECTED INCONSISTENCY; RUN fsck MANUALLY"), e2fsck -fy rebuilds it.
python3 - "$DISK" <<'PY'
import struct, sys
f = open(sys.argv[1], "r+b")
f.seek(1024); sb = f.read(1024)
bs = 1024 << struct.unpack_from("<I", sb, 0x18)[0]
inode_size = struct.unpack_from("<H", sb, 0x58)[0]
is64 = struct.unpack_from("<I", sb, 0x60)[0] & 0x80
desc_size = struct.unpack_from("<H", sb, 0xFE)[0] if is64 else 32
f.seek(bs * (1 if bs > 1024 else 2)); gd = f.read(desc_size)
table = struct.unpack_from("<I", gd, 0x08)[0]
if is64 and desc_size >= 64:
    table |= struct.unpack_from("<I", gd, 0x28)[0] << 32
off = table * bs + 1 * inode_size  # inode 2 = index 1 in group 0
f.seek(off); f.write(b"\0" * inode_size)
f.close()
print(f"   wiped inode 2 at offset {off} (block size {bs}, inode size {inode_size})")
PY
"$S" start >/dev/null 2>&1 && bad "start succeeded on a damaged disk" || true
# After the failed start: the kernel records the mount error in the superblock.
before=$(shasum -a 256 "$DISK" | cut -d' ' -f1)
"$S" status 2>&1 | grep -q "repair-disk" &&
	ok "a failed start points at sparrowed repair-disk" || bad "status does not mention repair-disk: $("$S" status 2>&1 | grep 'Last error')"
out=$("$S" repair-disk --yes 2>&1) && rc=0 || rc=$?
echo "$out" | sed 's/^/   /'
[ $rc -eq 0 ] && echo "$out" | grep -q 'found and fixed errors' &&
	ok "repair-disk fixes the damaged disk" || bad "damaged repair (rc $rc)"
"$S" status | grep -q 'running' && ok "engine running after the repair" || bad "engine not running"
b=$(ls "$SPARROWED_HOME"/vm/data.img.before-repair-* 2>/dev/null | head -1)
[ -n "$b" ] && [ "$(shasum -a 256 "$b" | cut -d' ' -f1)" = "$before" ] &&
	ok "the backup holds the disk exactly as it was before the repair" || bad "backup missing or changed"
[ "$(stat -f %Lp "$b" 2>/dev/null)" = 600 ] && ok "backup is mode 0600" || bad "backup mode $(stat -f %Lp "$b" 2>/dev/null)"
"$D" run --rm alpine:3.24 true 2>/dev/null || "$D" run --rm hello-world >/dev/null 2>&1 || true

echo
echo "repair-disk: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
