#!/bin/sh
# Resolve exact versions for guest/packages.txt and every dependency on the
# pinned Alpine branch. Prints sorted name=version lines on stdout.
# Runs inside the build container (see `make lock-guest`).
set -eu
SRC=${SRC:-/src}
. "$SRC/build/lock.env"

W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
wget -q -O "$W/mini.tgz" "$ALPINE_MINIROOTFS_URL"
echo "$ALPINE_MINIROOTFS_SHA256  $W/mini.tgz" | sha256sum -c - >/dev/null
mkdir "$W/root"
tar -xzf "$W/mini.tgz" -C "$W/root"
printf '%s/v%s/main\n%s/v%s/community\n' "$ALPINE_MIRROR" "$ALPINE_BRANCH" "$ALPINE_MIRROR" "$ALPINE_BRANCH" >"$W/repos"
pkgs=$(grep -v '^#' "$SRC/guest/packages.txt" | grep . | tr '\n' ' ')
# shellcheck disable=SC2086
apk add --root "$W/root" --repositories-file "$W/repos" --keys-dir "$W/root/etc/apk/keys" \
	--no-cache --no-scripts --quiet --upgrade $pkgs >&2
awk '/^P:/{p=substr($0,3)} /^V:/{print p "=" substr($0,3)}' "$W/root/lib/apk/db/installed" | sort

# Build tools used inside the build container (busybox-static ends up as the
# initramfs PID 1, erofs-utils writes the root image).
apk update --quiet --repositories-file "$W/repos" >/dev/null 2>&1
for t in busybox-static erofs-utils cpio zstd kmod file; do
	v=$(apk policy --repositories-file "$W/repos" "$t" 2>/dev/null | sed -n '2s/^ *\([^:]*\):.*/\1/p')
	[ -n "$v" ] && echo "build:$t=$v"
done

# Kernel: resolved separately (see packages.txt).
mkdir -p "$W/kroot"
apk add --root "$W/kroot" --initdb --repositories-file "$W/repos" --keys-dir "$W/root/etc/apk/keys" \
	--no-cache --no-scripts --quiet linux-virt >&2
awk '/^P:linux-virt$/{k=1} k&&/^V:/{print "kernel:linux-virt=" substr($0,3); exit}' "$W/kroot/lib/apk/db/installed"
