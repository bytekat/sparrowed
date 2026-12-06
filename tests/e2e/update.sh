#!/bin/sh
# End-to-end update test against a local, signed manifest server.
#
#   1. guest upgrade from slot A (installed) to slot B
#   2. the updater rejects a bad sha256, a bad signature, an expired manifest
#      and a downgrade
#   3. a deliberately broken guest image rolls back automatically
#
# Uses a throwaway minisign key in tests/keys/ (gitignored) and a sparrowed-daemon
# built with the `test-keys` feature (trusts $SPARROWED_UPDATE_TEST_PUBKEY and
# http://127.0.0.1). Needs: make guest done for version A (installed) and
# GUEST_DIST = a guest dist dir (Image.zst, initramfs.zst, root.erofs.zst).
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
# Test-only versions: they can never collide with real releases.
A=0.0.1-e2e
B=0.0.2-e2e
BROKEN=0.0.3-e2e
NEWER=0.0.4-e2e
OLDER=0.0.0-e2e
PORT=${PORT:-18765}
SRV=$repo/build/update-server
KEYS=$repo/tests/keys
GUEST_DIST=${GUEST_DIST:-$repo/build/guest/dist}
# Isolated install: the developer's ~/.sparrowed is never touched.
E=/tmp/spe2e-up
export SPARROWED_HOME=$E/home
export DOCKER_HOST=unix://$SPARROWED_HOME/run/docker.sock
S=$SPARROWED_HOME/bin/sparrowed

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }

mkdir -p "$KEYS"
[ -f "$KEYS/test.key" ] || minisign -G -W -p "$KEYS/test.pub" -s "$KEYS/test.key" >/dev/null
SPARROWED_UPDATE_TEST_PUBKEY=$(tail -1 "$KEYS/test.pub")
export SPARROWED_UPDATE_TEST_PUBKEY

echo "== building sparrowed-daemon with test-keys"
cargo build -q --release -p sparrowed-daemon -p sparrowed-cli --features sparrowed-daemon/test-keys --target-dir target/testkeys
rm -rf "$E"
mkdir -p "$SPARROWED_HOME/bin" "$SPARROWED_HOME/images/$A"
for b in sparrowed-daemon sparrowed; do install -m 0755 target/testkeys/release/$b "$SPARROWED_HOME/bin/$b"; done
for t in gvproxy docker; do install -m 0755 build/host-tools/$t "$SPARROWED_HOME/bin/$t"; done
codesign -s - --force --entitlements entitlements/sparrowed-daemon.entitlements "$SPARROWED_HOME/bin/sparrowed-daemon" 2>/dev/null
for f in Image initramfs root.erofs; do zstd -q -d "$GUEST_DIST/$f.zst" -o "$SPARROWED_HOME/images/$A/$f"; done
ln -s "$A" "$SPARROWED_HOME/images/current"
printf '[update]\nurl = "http://127.0.0.1:%s"\nauto = false\n' "$PORT" >"$SPARROWED_HOME/config.toml"

srv_pid=
cleanup() {
	[ -n "$srv_pid" ] && kill "$srv_pid" 2>/dev/null || true
	curl -s --unix-socket "$SPARROWED_HOME/run/daemon.sock" -X POST http://x/v1/shutdown >/dev/null 2>&1 || true
	i=0
	while pgrep -f "$SPARROWED_HOME/bin/sparrowed-daemon" >/dev/null && [ $i -lt 120 ]; do sleep 0.25; i=$((i + 1)); done
	rm -rf "$E"
}
trap cleanup EXIT

# Lay out the server: guest/<ver>/{Image,initramfs,root.erofs}.zst
rm -rf "$SRV"
mkdir -p "$SRV/channels/stable"
publish_guest() { # version srcdir
	mkdir -p "$SRV/guest/$1"
	cp "$2"/Image.zst "$2"/initramfs.zst "$2"/root.erofs.zst "$SRV/guest/$1/"
}
publish_manifest() { # version [days] [issued]
	ISSUED_AT=${3:-} KEY_ID=test release/make-manifest.sh stable "http://127.0.0.1:$PORT" "$SRV/guest/$1" "$1" "${2:-14}" \
		>"$SRV/channels/stable/manifest.json"
	minisign -S -s "$KEYS/test.key" -m "$SRV/channels/stable/manifest.json" -t "e2e $1" >/dev/null </dev/null
}
(cd "$SRV" && exec python3 -m http.server "$PORT" --bind 127.0.0.1 >/dev/null 2>&1) &
srv_pid=$!
sleep 1

"$S" start >/dev/null
echo "== installed guest: $(readlink "$SPARROWED_HOME/images/current")"

# 1. A -> B
publish_guest "$B" "$GUEST_DIST"
publish_manifest "$B"
out=$("$S" update 2>&1) || true
echo "$out"
case "$out" in *"guest image $B staged"*) ok "guest $B downloaded, verified, staged" ;; *) bad "staging $B" ;; esac
"$S" restart >/dev/null
"$S" status | grep -E "Versions" || true
"$S" status | grep -q "guest $B" && ok "VM now runs guest $B (slot B)" || bad "VM is not running $B"
[ "$(readlink "$SPARROWED_HOME/images/previous")" = "$A" ] && ok "previous slot is $A" || bad "previous slot"
docker_ok=$("$SPARROWED_HOME/bin/docker" run --rm hello-world 2>&1 | grep -c "Hello from Docker" || true)
[ "$docker_ok" = 1 ] && ok "hello-world works on $B" || bad "hello-world on $B"

# 1b. Manual rollback is not undone by the next update check
"$S" rollback | tail -1
"$S" restart >/dev/null
"$S" status | grep -q "guest $A" && ok "manual rollback to $A" || bad "manual rollback"
publish_manifest "$B"
out=$("$S" update 2>&1 || true)
case "$out" in *"up to date"*) ok "rolled-back $B is not re-applied automatically" ;; *) bad "rolled-back version re-offered: $out" ;; esac

# 2. Rejections
expect_reject() { # label pattern
	out=$("$S" update 2>&1) && { bad "$1 was accepted: $out"; return; }
	case "$out" in *$2*) ok "$1 rejected: $(echo "$out" | tail -1)" ;; *) bad "$1: unexpected error: $out" ;; esac
}

# 2a. bad sha256: corrupt an artifact after the manifest was signed
publish_guest "$NEWER" "$GUEST_DIST"
publish_manifest "$NEWER"
# same size, different bytes -> only the sha256 can catch it
printf 'tampered' | dd of="$SRV/guest/$NEWER/root.erofs.zst" bs=1 seek=4096 conv=notrunc 2>/dev/null
expect_reject "bad sha256" "sha256 mismatch"
[ -d "$SPARROWED_HOME/images/$NEWER" ] && bad "corrupt image was installed" || ok "nothing installed from the corrupt download"

# 2a'. bigger than the signed size (compromised mirror serving junk)
publish_guest "$NEWER" "$GUEST_DIST"
publish_manifest "$NEWER"
head -c 1048576 /dev/urandom >>"$SRV/guest/$NEWER/root.erofs.zst"
expect_reject "oversized artifact" "manifest says"

# 2b. bad signature: change the manifest after signing
publish_guest "$NEWER" "$GUEST_DIST"
publish_manifest "$NEWER"
sed -i '' "s/\"min_app\": \"0.1.0\"/\"min_app\": \"0.0.1\"/" "$SRV/channels/stable/manifest.json"
expect_reject "bad signature" "signature is invalid"

# 2c. expired manifest (issued 30 days ago, valid 14)
old=$(date -u -v-30d +%Y-%m-%dT%H:%M:%SZ)
publish_manifest "$NEWER" 14 "$old"
expect_reject "expired manifest" "expired"

# 2d. downgrade
publish_guest "$OLDER" "$GUEST_DIST"
publish_manifest "$OLDER"
expect_reject "downgrade" "refusing downgrade"

# 3. Broken image -> automatic rollback to the running image (A)
bd=$repo/build/guest-broken
rm -rf "$bd"
mkdir -p "$bd"
cp "$GUEST_DIST/Image.zst" "$GUEST_DIST/initramfs.zst" "$bd/"
head -c 4194304 /dev/urandom | zstd -q -o "$bd/root.erofs.zst"
publish_guest "$BROKEN" "$bd"
publish_manifest "$BROKEN"
out=$("$S" update 2>&1) || true
case "$out" in *"guest image $BROKEN staged"*) ok "broken guest $BROKEN staged (valid signature + sha)" ;; *) bad "staging broken image: $out" ;; esac
t0=$(date +%s)
"$S" restart 2>&1 | tail -1
echo "   restart with broken image took $(($(date +%s) - t0))s"
st=$("$S" status)
echo "$st"
echo "$st" | grep -q "^Engine:      running" && ok "engine running after rollback" || bad "engine not running after rollback"
echo "$st" | grep -q "guest $A" && ok "rolled back to $A" || bad "not on $A after rollback"
echo "$st" | grep -q "Rollback:.*$BROKEN failed to start" && ok "rollback reported in status" || bad "rollback not reported"
[ "$(readlink "$SPARROWED_HOME/images/current")" = "$A" ] && ok "current slot is $A" || bad "current slot"
grep -q "\"$BROKEN\"" "$SPARROWED_HOME/images/state.json" && ok "$BROKEN recorded as failed (never retried)" || bad "failed list"
out=$("$S" update --check 2>&1 || true)
case "$out" in *"up to date"*) ok "failed $BROKEN is no longer offered" ;; *) bad "failed version still offered: $out" ;; esac


echo
echo "update e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
