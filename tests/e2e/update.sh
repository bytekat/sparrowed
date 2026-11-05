#!/bin/sh
# End-to-end update test against a local, signed manifest server.
#
#   1. guest upgrade from slot A (installed) to slot B
#   2. the updater rejects a bad sha256, a bad signature, an expired manifest
#      and a downgrade
#   3. a deliberately broken guest image rolls back automatically
#
# Uses a throwaway minisign key in tests/keys/ (gitignored) and a sparrowedd
# built with the `test-keys` feature (trusts $SPARROWED_UPDATE_TEST_PUBKEY and
# http://127.0.0.1). Needs: make guest done for version A (installed) and
# GUEST_B_DIR = a guest dist dir built with GUEST_VERSION=$B.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
A=${A:-$(cat guest/VERSION)}
B=${B:-2026.11.2}
BROKEN=2026.11.3
NEWER=2026.11.4
OLDER=2026.11.0
PORT=${PORT:-18765}
SRV=$repo/build/update-server
KEYS=$repo/tests/keys
S=$HOME/.sparrowed/bin/sparrowed
export DOCKER_HOST=unix://$HOME/.sparrowed/run/docker.sock
GUEST_B_DIR=${GUEST_B_DIR:-$repo/build/guest-$B}

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }

mkdir -p "$KEYS"
if [ ! -f "$KEYS/test.key" ]; then
	minisign -G -W -p "$KEYS/test.pub" -s "$KEYS/test.key" >/dev/null
fi
SPARROWED_UPDATE_TEST_PUBKEY=$(tail -1 "$KEYS/test.pub")
export SPARROWED_UPDATE_TEST_PUBKEY

stop_daemon() {
	curl -s --unix-socket "$HOME/.sparrowed/run/sparrowedd.sock" -X POST http://x/v1/shutdown >/dev/null 2>&1 || true
	i=0
	while pgrep -x sparrowedd >/dev/null && [ $i -lt 120 ]; do sleep 0.25; i=$((i + 1)); done
}

echo "== building sparrowedd with test-keys"
cargo build -q --release -p sparrowedd --features test-keys --target-dir target/testkeys
stop_daemon
cp "$HOME/.sparrowed/bin/sparrowedd" "$repo/build/sparrowedd.release.bak"
install -m 0755 target/testkeys/release/sparrowedd "$HOME/.sparrowed/bin/sparrowedd"
codesign -s - --force --entitlements entitlements/sparrowedd.entitlements "$HOME/.sparrowed/bin/sparrowedd" 2>/dev/null

restore() {
	stop_daemon
	install -m 0755 "$repo/build/sparrowedd.release.bak" "$HOME/.sparrowed/bin/sparrowedd"
	codesign -s - --force --entitlements entitlements/sparrowedd.entitlements "$HOME/.sparrowed/bin/sparrowedd" 2>/dev/null
	"$S" config unset update.url >/dev/null 2>&1 || true
	"$S" config unset update.auto >/dev/null 2>&1 || true
	[ -n "${srv_pid:-}" ] && kill "$srv_pid" 2>/dev/null || true
}
trap restore EXIT

"$S" config set update.url "http://127.0.0.1:$PORT" >/dev/null
"$S" config set update.auto false >/dev/null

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
echo "== installed guest: $("$S" status | sed -n 's/.*guest \([0-9.]*\).*/\1/p')"

# 1. A -> B
publish_guest "$B" "$GUEST_B_DIR"
publish_manifest "$B"
out=$("$S" update 2>&1) || true
echo "$out"
case "$out" in *"guest image $B staged"*) ok "guest $B downloaded, verified, staged" ;; *) bad "staging $B" ;; esac
"$S" restart >/dev/null
rel=$("$repo/tests/e2e/guest-exec.sh" cat /etc/sparrowed-release 2>/dev/null | grep GUEST_VERSION || true)
echo "   guest reports: $rel"
case "$rel" in *"GUEST_VERSION=$B"*) ok "VM now runs guest $B (slot B)" ;; *) bad "VM is not running $B" ;; esac
"$S" status | grep -E "Versions" || true
[ "$(readlink "$HOME/.sparrowed/images/previous")" = "$A" ] && ok "previous slot is $A" || bad "previous slot"
docker_ok=$("$HOME/.sparrowed/bin/docker" run --rm hello-world 2>&1 | grep -c "Hello from Docker" || true)
[ "$docker_ok" = 1 ] && ok "hello-world works on $B" || bad "hello-world on $B"

# 2. Rejections
expect_reject() { # label pattern
	out=$("$S" update 2>&1) && { bad "$1 was accepted: $out"; return; }
	case "$out" in *$2*) ok "$1 rejected: $(echo "$out" | tail -1)" ;; *) bad "$1: unexpected error: $out" ;; esac
}

# 2a. bad sha256: corrupt an artifact after the manifest was signed
publish_guest "$NEWER" "$GUEST_B_DIR"
publish_manifest "$NEWER"
printf 'tampered' >>"$SRV/guest/$NEWER/root.erofs.zst"
expect_reject "bad sha256" "sha256 mismatch"
[ -d "$HOME/.sparrowed/images/$NEWER" ] && bad "corrupt image was installed" || ok "nothing installed from the corrupt download"

# 2b. bad signature: change the manifest after signing
publish_guest "$NEWER" "$GUEST_B_DIR"
publish_manifest "$NEWER"
sed -i '' "s/\"min_app\": \"0.1.0\"/\"min_app\": \"0.0.1\"/" "$SRV/channels/stable/manifest.json"
expect_reject "bad signature" "signature is invalid"

# 2c. expired manifest (issued 30 days ago, valid 14)
old=$(date -u -v-30d +%Y-%m-%dT%H:%M:%SZ)
publish_manifest "$NEWER" 14 "$old"
expect_reject "expired manifest" "expired"

# 2d. downgrade
publish_guest "$OLDER" "$GUEST_B_DIR"
publish_manifest "$OLDER"
expect_reject "downgrade" "refusing downgrade"

# 3. Broken image -> automatic rollback to B
bd=$repo/build/guest-broken
rm -rf "$bd"
mkdir -p "$bd"
cp "$GUEST_B_DIR/Image.zst" "$GUEST_B_DIR/initramfs.zst" "$bd/"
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
echo "$st" | grep -q "guest $B" && ok "rolled back to $B" || bad "not on $B after rollback"
echo "$st" | grep -q "Rollback:.*$BROKEN failed to start" && ok "rollback reported in status" || bad "rollback not reported"
[ "$(readlink "$HOME/.sparrowed/images/current")" = "$B" ] && ok "current slot is $B" || bad "current slot"
grep -q "\"$BROKEN\"" "$HOME/.sparrowed/images/state.json" && ok "$BROKEN recorded as failed (never retried)" || bad "failed list"

echo
echo "update e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
