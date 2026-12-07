#!/bin/sh
# Checklist: "Fresh install, then `docker run --rm hello-world` succeeds in
# under 60 s, including the first image download" and "`sparrowed reset` and
# `sparrowed uninstall` leave nothing behind except what the user chose to keep".
#
# Runs release/install.sh from a local release server into an ISOLATED home
# (SPARROWED_HOME, DOCKER_CONFIG and SPARROWED_APP_DIR under /tmp), so the
# developer's real ~/.sparrowed, ~/.docker and ~/Applications are untouched.
# The archive's sparrowed-daemon is built with `test-keys` so it trusts the
# throwaway key in tests/keys/ for the local manifest.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# The guest image `make guest` built (version from guest/VERSION).
G=${G:-$(cat guest/VERSION)}
GUEST_DIST=${GUEST_DIST:-build/guest/dist}
PORT=${PORT:-18766}
REL=$repo/build/release-test
E=/tmp/spe2e
export SPARROWED_HOME=$E/home DOCKER_CONFIG=$E/docker SPARROWED_APP_DIR=$E/apps
unset DOCKER_HOST DOCKER_CONTEXT
pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }

KEYS=$repo/tests/keys
mkdir -p "$KEYS"
[ -f "$KEYS/test.key" ] || minisign -G -W -p "$KEYS/test.pub" -s "$KEYS/test.key" >/dev/null
SPARROWED_UPDATE_TEST_PUBKEY=$(tail -1 "$KEYS/test.pub")
export SPARROWED_UPDATE_TEST_PUBKEY

echo "== building release binaries (sparrowed-daemon with test-keys)"
cargo build -q --release -p sparrowed-daemon -p sparrowed-cli --features sparrowed-daemon/test-keys --target-dir target/testkeys
rm -rf "$REL" "$E"
# FRESH_CHANNEL=beta tests the beta installer with only a beta channel
# published, as for a first release before its promotion to stable.
CH=${FRESH_CHANNEL:-stable}
echo "== channel: $CH"
mkdir -p "$REL/channels/$CH" "$REL/guest/$G" "$REL/app/$V" "$E"
app=""
[ -d build/dist/Sparrowed.app ] && app=build/dist/Sparrowed.app
archive=$(release/package.sh "$V" target/testkeys/release build/host-tools "$app" "$REL/app/$V")
minisign -S -s "$KEYS/test.key" -m "$archive" -t "e2e archive" >/dev/null </dev/null
cp "$GUEST_DIST"/*.zst "$REL/guest/$G/"
KEY_ID=test release/make-manifest.sh "$CH" "http://127.0.0.1:$PORT" "$REL/guest/$G" "$G" >"$REL/channels/$CH/manifest.json"
minisign -S -s "$KEYS/test.key" -m "$REL/channels/$CH/manifest.json" -t "e2e manifest" >/dev/null </dev/null
release/make-install.sh "$V" "http://127.0.0.1:$PORT/app/$V/$(basename "$archive")" "$archive" \
	"$(tail -1 "$KEYS/test.pub")" "$CH" >"$REL/install.sh"
(cd "$REL" && exec python3 -m http.server "$PORT" --bind 127.0.0.1 >/dev/null 2>&1) &
srv=$!
cleanup() {
	kill "$srv" 2>/dev/null || true
	if [ -S "$SPARROWED_HOME/run/daemon.sock" ]; then
		curl -s --unix-socket "$SPARROWED_HOME/run/daemon.sock" -X POST http://x/v1/shutdown >/dev/null 2>&1 || true
	fi
}
trap cleanup EXIT
sleep 1

# The release default update URL is the public channel; point this isolated
# install at the local server before installing.
mkdir -p "$SPARROWED_HOME"
printf '[update]\nurl = "http://127.0.0.1:%s"\n' "$PORT" >"$SPARROWED_HOME/config.toml"

echo "== fresh install"
t0=$(date +%s)
# Stock macOS PATH: no Homebrew zstd/minisign, like a fresh Mac.
curl -fsSL "http://127.0.0.1:$PORT/install.sh" |
	env PATH=/usr/bin:/bin:/usr/sbin:/sbin SPARROWED_INSTALL_ALLOW_LOCALHOST_HTTP=1 \
		SPARROWED_SETUP_ARGS="--no-use-context --no-launch-agent" sh
out=$("$SPARROWED_HOME/bin/docker" --context sparrowed run --rm hello-world 2>&1 || true)
t1=$(date +%s)
el=$((t1 - t0))
if echo "$out" | grep -q "Hello from Docker"; then
	ok "hello-world after fresh install"
	echo "   install + first hello-world (incl. guest + image download): ${el}s"
	[ "$el" -lt 60 ] && ok "fresh install to hello-world in ${el}s (< 60 s)" || bad "took ${el}s (>= 60 s)"
else
	bad "hello-world: $out"
	exit 1
fi
"$SPARROWED_HOME/bin/sparrowed" status | head -3
if [ "$CH" = beta ]; then
	grep -q 'channel = "beta"' "$SPARROWED_HOME/config.toml" &&
		ok "the beta installer put the install on the beta channel" || bad "update channel is not beta"
fi
codesign -d --entitlements - "$SPARROWED_HOME/bin/sparrowed-daemon" 2>&1 | grep -q com.apple.security.virtualization &&
	ok "installed sparrowed-daemon carries the virtualization entitlement" || bad "entitlement missing"
[ -d "$SPARROWED_APP_DIR/Sparrowed.app" ] && ok "Sparrowed.app installed" || echo "SKIP: no app bundle in archive"

echo "== reset"
"$SPARROWED_HOME/bin/docker" --context sparrowed volume create keepme >/dev/null
"$SPARROWED_HOME/bin/sparrowed" reset --yes
[ ! -e "$SPARROWED_HOME/vm/data.img" ] && ok "reset deleted the data disk" || bad "data disk still there"
"$SPARROWED_HOME/bin/docker" --context sparrowed volume ls -q | grep -q keepme && bad "volume survived reset" || ok "fresh engine after reset has no old volumes"

echo "== uninstall --keep-data"
"$SPARROWED_HOME/bin/sparrowed" uninstall --yes --keep-data
left=$(find "$SPARROWED_HOME" -mindepth 1 2>/dev/null | sort | tr '\n' ' ')
echo "   left behind: $left"
[ "$left" = "$SPARROWED_HOME/vm $SPARROWED_HOME/vm/data.img " ] && ok "uninstall --keep-data kept only the data disk" || bad "unexpected files: $left"
[ ! -e "$SPARROWED_APP_DIR/Sparrowed.app" ] && ok "app removed" || bad "app still installed"
ls "$DOCKER_CONFIG/contexts/meta" 2>/dev/null | grep -q . && bad "docker context left behind" || ok "docker context removed"
pgrep -f "$SPARROWED_HOME/bin/sparrowed-daemon" >/dev/null && bad "daemon still running" || ok "daemon stopped"
pgrep -f "$SPARROWED_HOME/bin/gvproxy" >/dev/null && bad "gvproxy still running" || ok "gvproxy stopped"

echo "== uninstall --delete-data"
rm -rf "$SPARROWED_HOME/bin"
SPARROWED_INSTALL_ALLOW_LOCALHOST_HTTP=1 SPARROWED_SKIP_GUEST=1 SPARROWED_SETUP_ARGS="--no-use-context --no-launch-agent" sh "$REL/install.sh" >/dev/null 2>&1 </dev/null || true
"$SPARROWED_HOME/bin/sparrowed" uninstall --yes --delete-data
[ ! -e "$SPARROWED_HOME" ] && ok "uninstall --delete-data removed everything" || bad "left: $(find "$SPARROWED_HOME" | tr '\n' ' ')"

echo
echo "fresh-install e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
