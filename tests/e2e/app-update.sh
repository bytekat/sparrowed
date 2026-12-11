#!/bin/sh
# App self-update: install the current version into an isolated home, publish
# the next patch version in a
# signed manifest, `sparrowed update` downloads + verifies + stages it, and
# the daemon installs it only once the engine is stopped (never interrupting
# containers), then exits so it can be restarted on the new binary.
set -eu
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
OLD=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# The next patch version, so the test keeps working after every bump.
NEW=${NEW:-$(echo "$OLD" | awk -F. '{ print $1 "." $2 "." $3 + 1 }')}
# The guest image `make guest` built (version from guest/VERSION).
G=${G:-$(cat guest/VERSION)}
GUEST_DIST=${GUEST_DIST:-build/guest/dist}
PORT=${PORT:-18767}
REL=$repo/build/release-test-app
E=/tmp/spe2e
export SPARROWED_HOME=$E/home DOCKER_CONFIG=$E/docker SPARROWED_APP_DIR=$E/apps
unset DOCKER_HOST DOCKER_CONTEXT
pass=0
fail=0
ok() { pass=$((pass + 1)); echo "PASS: $*"; }
bad() { fail=$((fail + 1)); echo "FAIL: $*"; }
KEYS=$repo/tests/keys
SPARROWED_UPDATE_TEST_PUBKEY=$(tail -1 "$KEYS/test.pub")
export SPARROWED_UPDATE_TEST_PUBKEY
S=$SPARROWED_HOME/bin/sparrowed

echo "== building $OLD and $NEW"
cargo build -q --release -p sparrowed-daemon -p sparrowed-cli --features sparrowed-daemon/test-keys --target-dir target/testkeys
SPARROWED_VERSION=$NEW cargo build -q --release -p sparrowed-daemon -p sparrowed-cli --features sparrowed-daemon/test-keys --target-dir target/testkeys-next
rm -rf "$REL" "$E"
mkdir -p "$REL/channels/stable" "$REL/guest/$G" "$E"
a_old=$(release/package.sh "$OLD" target/testkeys/release build/host-tools "" "$REL/app/$OLD")
a_new=$(release/package.sh "$NEW" target/testkeys-next/release build/host-tools build/dist/Sparrowed.app "$REL/app/$NEW")
cp "$GUEST_DIST"/*.zst "$REL/guest/$G/"
publish() { # extra env for make-manifest
	env "$@" KEY_ID=test release/make-manifest.sh stable "http://127.0.0.1:$PORT" "$REL/guest/$G" "$G" >"$REL/channels/stable/manifest.json"
	minisign -S -s "$KEYS/test.key" -m "$REL/channels/stable/manifest.json" -t e2e >/dev/null </dev/null
}
publish X=1
release/make-install.sh "$OLD" "http://127.0.0.1:$PORT/app/$OLD/$(basename "$a_old")" "$a_old" "" >"$REL/install.sh"
(cd "$REL" && exec python3 -m http.server "$PORT" --bind 127.0.0.1 >/dev/null 2>&1) &
srv=$!
trap 'kill $srv 2>/dev/null; "$S" uninstall --yes --delete-data >/dev/null 2>&1 || true' EXIT
sleep 1
mkdir -p "$SPARROWED_HOME"
printf '[update]\nurl = "http://127.0.0.1:%s"\nauto = false\n' "$PORT" >"$SPARROWED_HOME/config.toml"
env PATH=/usr/bin:/bin:/usr/sbin:/sbin SPARROWED_INSTALL_ALLOW_LOCALHOST_HTTP=1 \
	SPARROWED_SETUP_ARGS="--no-use-context --no-launch-agent" sh "$REL/install.sh" >/dev/null 2>&1 </dev/null
"$S" start >/dev/null
"$SPARROWED_HOME/bin/docker" --context sparrowed run -d --name busy alpine:3.24 sleep 600 >/dev/null
before=$("$S" status | sed -n 's/^Versions: *sparrowed-daemon \([^ ]*\).*/\1/p')
[ "$before" = "$OLD" ] && ok "installed sparrowed-daemon $OLD" || bad "installed version $before"

echo "== publish app $NEW"
publish APP_VERSION="$NEW" APP_ARCHIVE="$a_new"
out=$("$S" update 2>&1 || true)
echo "$out"
case "$out" in *"sparrowed $NEW downloaded"*) ok "app $NEW downloaded, verified and staged" ;; *) bad "update: $out" ;; esac
sleep 8
"$SPARROWED_HOME/bin/docker" --context sparrowed ps --format '{{.Names}}' | grep -q busy && ok "running container untouched while the engine runs" || bad "container disturbed"
now=$("$S" status | sed -n 's/^Versions: *sparrowed-daemon \([^ ]*\).*/\1/p')
[ "$now" = "$OLD" ] && ok "update waits while the engine runs (still $OLD)" || bad "updated while running ($now)"

echo "== stop the engine -> update installs"
"$S" stop >/dev/null
i=0
while [ -S "$SPARROWED_HOME/run/daemon.sock" ] && [ $i -lt 60 ]; do sleep 0.5; i=$((i + 1)); done
[ ! -S "$SPARROWED_HOME/run/daemon.sock" ] && ok "daemon installed the update and exited for restart" || bad "daemon did not restart"
"$S" start >/dev/null
after=$("$S" status | sed -n 's/^Versions: *sparrowed-daemon \([^ ]*\).*/\1/p')
[ "$after" = "$NEW" ] && ok "sparrowed-daemon now reports $NEW" || bad "sparrowed-daemon reports $after"
"$S" --version | grep -q "$NEW" && ok "CLI replaced too ($("$S" --version))" || bad "CLI version"
codesign -d --entitlements - "$SPARROWED_HOME/bin/sparrowed-daemon" 2>&1 | grep -q com.apple.security.virtualization &&
	ok "new sparrowed-daemon re-signed with the entitlement" || bad "entitlement missing after update"
[ -d "$SPARROWED_APP_DIR/Sparrowed.app" ] && ok "menu-bar app installed by the update" || bad "app not installed"
"$SPARROWED_HOME/bin/docker" --context sparrowed ps -a --format '{{.Names}}' | grep -q busy && ok "containers and data kept across the app update" || bad "container lost"

echo
echo "app-update e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
