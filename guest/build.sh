#!/bin/sh
# Build the sparrowed guest image: kernel `Image`, `initramfs`, `root.erofs`.
#
# Runs as root inside an Alpine aarch64 container with the repo mounted at
# /src (see `make guest`). Every third-party input comes from
# components.lock.toml via build/lock.env (written by `cargo xtask lock-env`).
#
# Output (build/guest/):
#   Image          uncompressed arm64 kernel (what VZLinuxBootLoader needs)
#   initramfs      zstd cpio: busybox + early modules + /init
#   root.erofs     read-only root (lz4hc EROFS)
#   kernel.config  the kernel's .config, checked by check-kernel.sh
#   manifest.json  versions, sizes and sha256 of the three boot files
#   dist/*.zst     download-compressed copies (sizes reported for the M0 gate)
set -eu

SRC=${SRC:-/src}
OUT=${OUT:-$SRC/build/guest}
WORK=${WORK:-/work}
GUEST_VERSION=${GUEST_VERSION:?GUEST_VERSION must be set}
AGENT=${AGENT:-$SRC/target/aarch64-unknown-linux-musl/release-agent/sparrowed-agent}

. "$SRC/build/lock.env"

log() { printf '\033[1m==> %s\033[0m\n' "$*" >&2; }
die() {
	printf 'build.sh: %s\n' "$*" >&2
	exit 1
}
t0=$(date +%s)

[ "$(uname -m)" = aarch64 ] || die "must run on aarch64 (got $(uname -m))"
[ -x "$AGENT" ] || die "agent binary missing: $AGENT (run 'make agent')"
[ -n "${ALPINE_PACKAGES:-}" ] || die "[alpine.packages] is empty in components.lock.toml (run 'make lock-guest')"

rm -rf "$WORK" "$OUT"
mkdir -p "$WORK" "$OUT/dist"
ROOT=$WORK/rootfs
REPOS=$WORK/repositories
printf '%s/v%s/main\n%s/v%s/community\n' "$ALPINE_MIRROR" "$ALPINE_BRANCH" "$ALPINE_MIRROR" "$ALPINE_BRANCH" >"$REPOS"
apk update --quiet --repositories-file "$REPOS" >/dev/null 2>&1 || true

log "build tools (pinned: busybox-static becomes the initramfs PID 1)"
[ -n "${ALPINE_BUILD_TOOLS:-}" ] || die "[alpine.build_tools] is empty (run 'make lock-guest')"
# shellcheck disable=SC2086
apk add --no-cache --quiet --repositories-file "$REPOS" $ALPINE_BUILD_TOOLS >/dev/null ||
	die "cannot install pinned build tools (run 'make lock-guest')"

# Components built from source with security fixes (make third-party-linux).
TPL=$SRC/build/third_party/linux-arm64
for f in dockerd docker-proxy containerd containerd-shim-runc-v2 runc static-libs.apkdb components.txt \
	"apk/busybox-$SRC_BUSYBOX_VERSION.apk" "apk/busybox-static-$SRC_BUSYBOX_VERSION.apk"; do
	[ -f "$TPL/$f" ] || die "missing $TPL/$f (run 'make third-party-linux')"
done
# The patched busybox carries this message (third_party/patches/busybox).
BB_PATCHED='URL contains a control character or space'
log "busybox-static $SRC_BUSYBOX_VERSION, rebuilt with sparrowed's patches (initramfs PID 1)"
apk add --no-cache --quiet --allow-untrusted "$TPL/apk/busybox-static-$SRC_BUSYBOX_VERSION.apk" >/dev/null ||
	die "cannot install the rebuilt busybox-static"
grep -q "$BB_PATCHED" /bin/busybox.static || die "/bin/busybox.static is not the patched build"

# Every name in packages.txt must be pinned.
for p in $(grep -v '^#' "$SRC/guest/packages.txt" | grep .); do
	case " $ALPINE_PACKAGES " in *" $p="*) ;; *) die "package $p is not pinned in components.lock.toml (run 'make lock-guest')" ;; esac
done

log "minirootfs $ALPINE_RELEASE"
wget -q -O "$WORK/minirootfs.tgz" "$ALPINE_MINIROOTFS_URL"
echo "$ALPINE_MINIROOTFS_SHA256  $WORK/minirootfs.tgz" | sha256sum -c - >/dev/null || die "minirootfs sha256 mismatch"
mkdir -p "$ROOT"
tar -xzf "$WORK/minirootfs.tgz" -C "$ROOT"

log "packages (exact versions from the lockfile)"
# shellcheck disable=SC2086
apk add --root "$ROOT" --repositories-file "$REPOS" --keys-dir "$ROOT/etc/apk/keys" \
	--no-cache --quiet --upgrade $ALPINE_PACKAGES >/dev/null ||
	die "apk add failed: a pinned version may have been superseded upstream (run 'make lock-guest')"

log "busybox $SRC_BUSYBOX_VERSION, rebuilt with sparrowed's patches"
# Same version as Alpine's, so scanners keep matching future advisories; a
# local package file is pinned by its checksum, so apk replaces Alpine's build.
apk add --root "$ROOT" --repositories-file "$REPOS" --keys-dir "$ROOT/etc/apk/keys" \
	--no-cache --quiet --allow-untrusted "$TPL/apk/busybox-$SRC_BUSYBOX_VERSION.apk" >/dev/null ||
	die "cannot install the rebuilt busybox"
grep -q "$BB_PATCHED" "$ROOT/bin/busybox" || die "$ROOT/bin/busybox is not the patched build"

# Fail if apk resolved anything that is not pinned (new dependency upstream).
awk '/^P:/{p=substr($0,3)} /^V:/{print p "=" substr($0,3)}' "$ROOT/lib/apk/db/installed" | sort >"$WORK/installed.txt"
echo "$ALPINE_PACKAGES" | tr ' ' '\n' | sort >"$WORK/pinned.txt"
if ! diff -u "$WORK/pinned.txt" "$WORK/installed.txt" >&2; then
	die "installed package set differs from components.lock.toml (run 'make lock-guest')"
fi

log "kernel $ALPINE_KERNEL_PACKAGE=$ALPINE_KERNEL_VERSION (scratch root; keeps mkinitfs/apk out of the image)"
KROOT=$WORK/kernel
mkdir -p "$KROOT"
apk add --root "$KROOT" --initdb --repositories-file "$REPOS" --keys-dir "$ROOT/etc/apk/keys" \
	--no-cache --no-scripts --quiet "$ALPINE_KERNEL_PACKAGE=$ALPINE_KERNEL_VERSION" >/dev/null ||
	die "cannot install pinned kernel $ALPINE_KERNEL_PACKAGE=$ALPINE_KERNEL_VERSION (run 'make lock-guest')"
KVER=$(cat "$KROOT/usr/share/kernel/virt/kernel.release")
VMLINUZ=$KROOT/boot/vmlinuz-virt
cp "$KROOT/boot/config-$KVER" "$OUT/kernel.config"
mkdir -p "$ROOT/lib/modules"
cp -a "$KROOT/lib/modules/$KVER" "$ROOT/lib/modules/"
rm -f "$ROOT/lib/modules/$KVER/vmlinuz"
# Alpine ships an EFI zboot PE (MZ + "zimg"); VZLinuxBootLoader needs the raw
# arm64 Image. Header: payload offset (u32 LE) @0x08, size @0x0c, codec @0x18.
magic=$(dd if="$VMLINUZ" bs=1 skip=4 count=4 2>/dev/null)
[ "$magic" = zimg ] || die "vmlinuz-virt is not an EFI zboot image (magic '$magic')"
off=$(od -An -tu4 -j8 -N4 "$VMLINUZ" | tr -d ' ')
size=$(od -An -tu4 -j12 -N4 "$VMLINUZ" | tr -d ' ')
codec=$(dd if="$VMLINUZ" bs=1 skip=24 count=4 2>/dev/null)
case "$codec" in
gzip) decompress="gzip -dc" ;;
zstd) decompress="zstd -dc" ;;
*) die "unsupported zboot payload codec '$codec'" ;;
esac
tail -c +$((off + 1)) "$VMLINUZ" | head -c "$size" | $decompress >"$WORK/Image.full"
armmagic=$(dd if="$WORK/Image.full" bs=1 skip=56 count=4 2>/dev/null)
[ "$armmagic" = "ARMd" ] || die "extracted kernel has no arm64 Image magic"
# The tail of Image is zero BSS that the kernel clears itself; dropping it
# makes VZ load ~10 MB less. Cut at _edata from System.map.
text=$(awk '$3=="_text"{print $1}' "$KROOT/boot/System.map-$KVER")
edata=$(awk '$3=="_edata"{print $1}' "$KROOT/boot/System.map-$KVER")
keep=$(((0x$edata - 0x$text + 4095) / 4096 * 4096))
head -c "$keep" "$WORK/Image.full" >"$OUT/Image"
log "kernel $KVER: Image $(wc -c <"$OUT/Image") bytes (full $(wc -c <"$WORK/Image.full"))"

log "prune kernel modules"
MODDIR=$ROOT/lib/modules/$KVER
keep_list=$WORK/modules.keep
: >"$keep_list"
# modules.dep lines: "kernel/x/y.ko.gz: kernel/dep1.ko.gz kernel/dep2.ko.gz"
add_module() { # $1 = relative path from modules.dep
	grep -qxF "$1" "$keep_list" && return 0
	echo "$1" >>"$keep_list"
	for d in $(grep "^$1:" "$MODDIR/modules.dep" | cut -d: -f2); do add_module "$d"; done
}
for m in $(grep -v '^#' "$SRC/guest/modules.txt" | grep .); do
	case "$m" in
	*/)
		for f in $(cd "$MODDIR" && find "kernel/$m" -name '*.ko*' | sort); do add_module "$f"; done
		;;
	*)
		u=$(echo "$m" | tr '-' '_')
		d=$(echo "$m" | tr '_' '-')
		f=$(grep -E "(^|/)($u|$d)\.ko(\.gz|\.zst|\.xz)?:" "$MODDIR/modules.dep" | head -n1 | cut -d: -f1)
		if [ -z "$f" ]; then
			grep -Eq "/($u|$d)\.ko$" "$MODDIR/modules.builtin" && continue
			die "module $m not found"
		fi
		add_module "$f"
		;;
	esac
done
find "$MODDIR/kernel" -name '*.ko*' | sed "s|^$MODDIR/||" | sort >"$WORK/modules.all"
sort -u "$keep_list" >"$WORK/modules.keep.sorted"
comm -23 "$WORK/modules.all" "$WORK/modules.keep.sorted" | while read -r f; do rm -f "$MODDIR/$f"; done
find "$MODDIR/kernel" -type d -empty -delete
# Decompress kept modules so loading is a plain read (no userspace gunzip).
find "$MODDIR/kernel" -name '*.ko.gz' -exec gunzip {} +
depmod -b "$ROOT" "$KVER"
log "modules kept: $(wc -l <"$WORK/modules.keep.sorted") of $(wc -l <"$WORK/modules.all")"

log "kernel feature check"
sh "$SRC/guest/check-kernel.sh" "$OUT/kernel.config" "$MODDIR"

log "docker engine $SRC_MOBY_VERSION, containerd $SRC_CONTAINERD_VERSION, runc $SRC_RUNC_VERSION (built from source)"
for b in dockerd docker-proxy containerd containerd-shim-runc-v2 runc; do
	install -m 0755 "$TPL/$b" "$ROOT/usr/bin/$b"
done
# docker-init: Alpine's static tini (packages.txt), as in Alpine's docker package.
[ -x "$ROOT/sbin/tini-static" ] || die "tini-static is not installed"
ln -sf /sbin/tini-static "$ROOT/usr/bin/docker-init"
mkdir -p "$ROOT/usr/share/sparrowed"
cp "$TPL/components.txt" "$ROOT/usr/share/sparrowed/third-party.txt"

log "sparrowed-agent"
install -m 0755 "$AGENT" "$ROOT/usr/bin/sparrowed-agent"
file "$ROOT/usr/bin/sparrowed-agent" | grep -q 'statically linked' || die "agent must be a static binary"

log "overlay files and services"
cp -a "$SRC/guest/rootfs/." "$ROOT/"
chmod 0755 "$ROOT"/usr/bin/git "$ROOT"/etc/init.d/sparrowed-* "$ROOT"/usr/local/libexec/sparrowed/* 2>/dev/null || true
enable() { # runlevel service...
	lvl=$1
	shift
	mkdir -p "$ROOT/etc/runlevels/$lvl"
	for s in "$@"; do
		[ -e "$ROOT/etc/init.d/$s" ] || die "no init script $s"
		ln -sf "/etc/init.d/$s" "$ROOT/etc/runlevels/$lvl/$s"
	done
}
rm -rf "$ROOT/etc/runlevels"
enable sysinit devfs sysfs cgroups
enable boot modules sysctl hostname sparrowed-agent sparrowed-swap sparrowed-net sparrowed-mounts
enable default sparrowed-docker
# Clean shutdown: stop leftover processes, then remount filesystems read-only
# so the data disk is never left dirty.
enable shutdown killprocs mount-ro
mkdir -p "$ROOT/etc/runlevels/nonetwork"
# Never let anything wipe /tmp: it may be the Mac's /private/tmp (virtiofs).
rm -f "$ROOT/etc/init.d/bootmisc" "$ROOT/etc/init.d/hwdrivers" "$ROOT/etc/init.d/machine-id"

cat >"$ROOT/etc/sparrowed-release" <<EOF
GUEST_VERSION=$GUEST_VERSION
ALPINE_RELEASE=$ALPINE_RELEASE
KERNEL=$KVER
DOCKER_ENGINE=$SRC_MOBY_VERSION
EOF
mkdir -p "$ROOT/usr/share/sparrowed" && cp "$OUT/kernel.config" "$ROOT/usr/share/sparrowed/kernel.config"

log "remove apk and caches"
apk del --root "$ROOT" --repositories-file "$REPOS" --keys-dir "$ROOT/etc/apk/keys" \
	--no-cache --quiet --no-scripts apk-tools >/dev/null || die "could not remove apk-tools"
rm -rf "$ROOT/boot" "$ROOT/var/cache/apk" "$ROOT/etc/apk/cache" "$ROOT/usr/share/man" \
	"$ROOT/usr/share/doc" "$ROOT/lib/apk/exec"
[ ! -e "$ROOT/sbin/apk" ] || die "apk is still in the image"
# Mount points the initramfs/services need on the read-only image.
mkdir -p "$ROOT/mnt/data" "$ROOT/run/rosetta" "$ROOT/Users" "$ROOT/Volumes" "$ROOT/private"

log "root.erofs"
# Reproducible: fixed timestamps (-T0) and a fixed filesystem UUID.
mkfs.erofs -zlz4hc,12 -T0 --all-root -Eztailpacking,fragments -C65536 \
	-U 5370a77e-0000-4000-8000-000000000001 \
	"$OUT/root.erofs" "$ROOT" >/dev/null

log "initramfs"
IRD=$WORK/initramfs
mkdir -p "$IRD/bin" "$IRD/lib/modules" "$IRD/etc" "$IRD/dev" "$IRD/proc" "$IRD/sys"
install -m 0755 /bin/busybox.static "$IRD/bin/busybox"
install -m 0755 "$SRC/guest/initramfs/init" "$IRD/init"
: >"$IRD/etc/initramfs-modules"
for m in $(grep -v '^#' "$SRC/guest/initramfs-modules.txt" | grep .); do
	u=$(echo "$m" | tr '-' '_')
	d=$(echo "$m" | tr '_' '-')
	f=$(find "$MODDIR/kernel" \( -name "$u.ko" -o -name "$d.ko" \) | head -n1)
	[ -n "$f" ] || die "initramfs module $m not in image"
	cp "$f" "$IRD/lib/modules/$m.ko"
	echo "$m" >>"$IRD/etc/initramfs-modules"
done
find "$IRD" -exec touch -h -t 197001010000 {} +
(cd "$IRD" && find . -print0 | sort -z | cpio --null -o -H newc --reproducible --quiet) |
	zstd -19 -q >"$OUT/initramfs"

if [ -n "${KEEP_ROOTFS:-}" ]; then
	log "keeping rootfs tree for SBOM"
	tar -C "$ROOT" -cf "$OUT/rootfs.tar" .
	# Shipped packages that are not in the image's apk db, as apk records for
	# the "extras" SBOM: the kernel (from its scratch root; not its build-only
	# deps such as mkinitfs and apk), the initramfs busybox-static (installed
	# in this build container), and the static C libraries linked into the
	# source-built binaries (recorded by third_party/build-linux.sh).
	mkdir -p "$WORK/kdb/lib/apk/db" "$WORK/kdb/etc"
	pick() { # <installed db> <package>...: print those packages' records
		db=$1
		shift
		awk -v want=" $* " '/^$/ { if (keep) printf "%s\n", rec; rec = ""; keep = 0; next }
			{ rec = rec $0 "\n"; if ($0 ~ /^P:/ && index(want, " " substr($0, 3) " ")) keep = 1 }
			END { if (keep) printf "%s\n", rec }' "$db"
	}
	{
		pick "$KROOT/lib/apk/db/installed" linux-virt
		pick /lib/apk/db/installed busybox-static
		cat "$TPL/static-libs.apkdb"
	} >"$WORK/kdb/lib/apk/db/installed"
	for p in linux-virt busybox-static musl-dev libseccomp-static; do
		grep -q "^P:$p\$" "$WORK/kdb/lib/apk/db/installed" || die "extras SBOM: no record for $p"
	done
	# os-release tells the scanner this is Alpine, so it matches Alpine's
	# security database instead of guessing from generic CPEs.
	osr=$ROOT/usr/lib/os-release
	[ -f "$osr" ] && [ ! -L "$osr" ] || osr=$ROOT/etc/os-release
	[ -f "$osr" ] && [ ! -L "$osr" ] || die "no os-release file in the image"
	cat "$osr" >"$WORK/kdb/etc/os-release"
	tar -C "$WORK/kdb" -cf "$OUT/extras-apkdb.tar" lib/apk/db/installed etc/os-release
fi

log "dist + manifest"
for f in Image initramfs root.erofs; do
	zstd -19 -T0 -q -f "$OUT/$f" -o "$OUT/dist/$f.zst"
done
sum() { sha256sum "$1" | cut -d' ' -f1; }
sz() { wc -c <"$1" | tr -d ' '; }
cat >"$OUT/manifest.json" <<EOF
{
  "version": "$GUEST_VERSION",
  "kernel": "$KVER",
  "alpine": "$ALPINE_RELEASE",
  "docker_engine": "$SRC_MOBY_VERSION",
  "files": {
    "Image":      { "sha256": "$(sum "$OUT/Image")", "size": $(sz "$OUT/Image"), "zst_sha256": "$(sum "$OUT/dist/Image.zst")", "zst_size": $(sz "$OUT/dist/Image.zst") },
    "initramfs":  { "sha256": "$(sum "$OUT/initramfs")", "size": $(sz "$OUT/initramfs"), "zst_sha256": "$(sum "$OUT/dist/initramfs.zst")", "zst_size": $(sz "$OUT/dist/initramfs.zst") },
    "root":       { "sha256": "$(sum "$OUT/root.erofs")", "size": $(sz "$OUT/root.erofs"), "zst_sha256": "$(sum "$OUT/dist/root.erofs.zst")", "zst_size": $(sz "$OUT/dist/root.erofs.zst") }
  }
}
EOF

total=$(($(sz "$OUT/dist/Image.zst") + $(sz "$OUT/dist/initramfs.zst") + $(sz "$OUT/dist/root.erofs.zst")))
log "done in $(($(date +%s) - t0))s"
printf '%-14s %12s %12s\n' file raw download
for f in Image initramfs root.erofs; do
	printf '%-14s %12s %12s\n' "$f" "$(sz "$OUT/$f")" "$(sz "$OUT/dist/$f.zst")"
done
printf '%-14s %12s %12s (%s MiB; target < 80 MB)\n' total "" "$total" "$((total / 1048576))"
