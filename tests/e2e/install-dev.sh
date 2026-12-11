#!/bin/sh
# Install the local dev build into $SPARROWED_HOME (default ~/.sparrowed):
# daemon + CLI, pinned host tools (gvproxy, docker CLI, compose, buildx,
# osxkeychain helper) and the guest image from build/guest as a slot.
#
#   tests/e2e/install-dev.sh <target dir> <guest version>
set -eu
target=${1:?target dir}
version=${2:?guest version}
home=${SPARROWED_HOME:-$HOME/.sparrowed}
repo=$(cd "$(dirname "$0")/../.." && pwd)

mkdir -p "$home/bin" "$home/images" "$home/run" "$home/logs" "$home/vm"
chmod 700 "$home" "$home/run"
for b in sparrowed-daemon sparrowed; do
	install -m 0755 "$repo/$target/$b" "$home/bin/$b.new"
	mv -f "$home/bin/$b.new" "$home/bin/$b"
done
# Copying keeps the signature, but re-sign to be sure the entitlement is there.
codesign -s - --force --entitlements "$repo/entitlements/sparrowed-daemon.entitlements" "$home/bin/sparrowed-daemon"
for t in gvproxy docker docker-compose docker-buildx docker-credential-osxkeychain; do
	install -m 0755 "$repo/build/host-tools/$t" "$home/bin/$t"
done
if [ -f "$repo/build/guest/Image" ]; then
	slot="$home/images/$version"
	rm -rf "$slot.tmp"
	mkdir -p "$slot.tmp"
	for f in Image initramfs root.erofs manifest.json; do
		cp "$repo/build/guest/$f" "$slot.tmp/$f"
	done
	rm -rf "$slot"
	mv "$slot.tmp" "$slot"
	ln -sfn "$version" "$home/images/current"
	echo "installed guest image $version"
fi
# A daemon that is already running keeps executing the old binary until it
# exits, so the e2e suite would test the previous build. Stop the engine and
# shut the daemon down; the next `sparrowed` command starts the new one.
if [ -S "$home/run/daemon.sock" ] && curl -s --max-time 5 --unix-socket "$home/run/daemon.sock" http://x/_ping >/dev/null 2>&1; then
	"$home/bin/sparrowed" stop >/dev/null 2>&1 || true
	curl -s --max-time 10 --unix-socket "$home/run/daemon.sock" -X POST http://x/v1/shutdown >/dev/null 2>&1 || true
	echo "stopped the running sparrowed-daemon (the next command starts the new build)"
fi
echo "installed sparrowed into $home"
