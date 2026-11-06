#!/bin/sh
# Build the guest's third-party components from source (why: third_party/README.md):
#   moby        dockerd, docker-proxy
#   containerd  containerd, containerd-shim-runc-v2
#   runc        runc (cgo, static-pie, libseccomp)
#   busybox     Alpine's busybox and busybox-static packages, plus our patches
#
# Runs as root inside the pinned Alpine aarch64 build container with the repo
# at /src (`make third-party-linux`). The source tarballs, the Go toolchain and
# the busybox APKBUILD were fetched and sha256-checked on the host into
# build/third_party/src/ by `cargo xtask fetch`. Each build reproduces the
# flags of the upstream release binary (go version -m of the official build).
#
# Output: build/third_party/linux-arm64/{dockerd,docker-proxy,containerd,
#   containerd-shim-runc-v2,runc,apk/*.apk,components.txt}
set -eu

SRC=${SRC:-/src}
TP=$SRC/build/third_party
OUT=$TP/linux-arm64
# Sources build inside the container (the Mac's shared folder cannot hold the
# placeholder files tar uses for symlinks). The Go caches, the bulk of the disk
# use, live on the Mac (via /src) so that dropping them frees space at once.
WORK=${WORK:-/work}
. "$SRC/build/lock.env"
. "$SRC/third_party/common.sh"

[ "$(uname -m)" = aarch64 ] || tp_die "must run on aarch64 (got $(uname -m))"
[ -n "${ALPINE_SOURCE_BUILD_TOOLS:-}" ] || tp_die "[alpine.source_build_tools] is empty (run 'make lock-guest')"
t0=$(date +%s)
rm -rf "${WORK:?}" "${OUT:?}"
mkdir -p "$WORK" "$OUT/apk" "$TP/apk-cache"

tp_log "build tools (pinned in [alpine.source_build_tools])"
REPOS=$WORK/repositories
printf '%s/v%s/main\n%s/v%s/community\n' "$ALPINE_MIRROR" "$ALPINE_BRANCH" "$ALPINE_MIRROR" "$ALPINE_BRANCH" >"$REPOS"
apk update --quiet --repositories-file "$REPOS" >/dev/null 2>&1 || true
# shellcheck disable=SC2086
apk add --quiet --repositories-file "$REPOS" --cache-dir "$TP/apk-cache" $ALPINE_SOURCE_BUILD_TOOLS >/dev/null ||
	tp_die "cannot install the pinned build tools (run 'make lock-guest')"

tp_log "go $GO_TOOLCHAIN_VERSION"
tar -xzf "$TP/src/go-linux-arm64.tar.gz" -C "$WORK"
tp_go_env "$WORK/go" "$TP/cache/linux"
: >"$OUT/components.txt"

# Version stamps: the tag commit's time (GitHub archives keep it as file
# mtimes; LICENSE is never rewritten, unlike go.mod after `go get`).
src_time() { date -u -d "@$(stat -c %Y "$WORK/$1/LICENSE")" +%Y-%m-%dT%H:%M:%S.000000000+00:00; }

build_moby() {
	tp_unpack moby
	tp_patch moby src
	tp_go_deps moby "$SRC_MOBY_GO_GET"
	tp_patch moby vendor
	tp_drop_modcache moby
	cd "$WORK/moby"
	v=github.com/moby/moby/v2/dockerversion
	# Same as upstream's static build (hack/make.sh) except: no journald tag
	# (the guest has no systemd) and no "Docker Engine - Community" platform
	# name, since this is not Docker's build.
	ld="-w -X $v.Version=$SRC_MOBY_VERSION -X $v.GitCommit=$(echo "$SRC_MOBY_COMMIT" | cut -c1-7)"
	ld="$ld -X $v.BuildTime=$(src_time moby) -extldflags -static"
	tags="netgo osusergo static_build nri_no_wasm"
	tp_log "moby: dockerd"
	CGO_ENABLED=1 go build -o "$OUT/dockerd" -tags "$tags" -ldflags "$ld" ./cmd/dockerd
	tp_log "moby: docker-proxy"
	CGO_ENABLED=0 go build -o "$OUT/docker-proxy" -tags "$tags" -ldflags "$ld" ./cmd/docker-proxy
	for b in dockerd docker-proxy; do
		tp_check_binary "$OUT/$b" "$SRC_MOBY_GO_GET"
	done
	tp_drop_buildcache
	rm -rf "${WORK:?}/moby"
	tp_record "moby $SRC_MOBY_VERSION ($SRC_MOBY_COMMIT): dockerd docker-proxy; go_get: $SRC_MOBY_GO_GET; patches: $(ls "$SRC/third_party/patches/moby" | tr '\n' ' ')"
	cd /
}

build_containerd() {
	tp_unpack containerd
	tp_patch containerd src
	tp_go_deps containerd "$SRC_CONTAINERD_GO_GET"
	tp_patch containerd vendor
	tp_drop_modcache containerd
	cd "$WORK/containerd"
	p=github.com/containerd/containerd/v2
	ld="-X $p/version.Version=v$SRC_CONTAINERD_VERSION -X $p/version.Revision=$SRC_CONTAINERD_COMMIT"
	ld="$ld -X $p/version.Package=$p -s -w -extldflags -static"
	tags="urfave_cli_no_docs osusergo netgo static_build"
	tp_log "containerd: containerd"
	CGO_ENABLED=0 go build -o "$OUT/containerd" -tags "$tags" -ldflags "$ld" ./cmd/containerd
	tp_log "containerd: containerd-shim-runc-v2"
	CGO_ENABLED=0 go build -o "$OUT/containerd-shim-runc-v2" -tags "$tags no_grpc" -ldflags "$ld" ./cmd/containerd-shim-runc-v2
	for b in containerd containerd-shim-runc-v2; do
		tp_check_binary "$OUT/$b" "$SRC_CONTAINERD_GO_GET"
	done
	tp_drop_buildcache
	rm -rf "${WORK:?}/containerd"
	tp_record "containerd $SRC_CONTAINERD_VERSION ($SRC_CONTAINERD_COMMIT): containerd containerd-shim-runc-v2; go_get: $SRC_CONTAINERD_GO_GET"
	cd /
}

build_runc() {
	tp_unpack runc
	tp_patch runc src
	tp_go_deps runc "$SRC_RUNC_GO_GET"
	tp_patch runc vendor
	tp_drop_modcache runc
	cd "$WORK/runc"
	[ "$(cat VERSION)" = "$SRC_RUNC_VERSION" ] || tp_die "runc: VERSION is $(cat VERSION), lockfile says $SRC_RUNC_VERSION"
	# runc's `make static`: static-pie with libseccomp, commit as `git describe --long`.
	ld="-X main.gitCommit=v$SRC_RUNC_VERSION-0-g$(echo "$SRC_RUNC_COMMIT" | cut -c1-7)"
	ld="$ld -linkmode external -extldflags -static-pie"
	tp_log "runc"
	CGO_ENABLED=1 go build -trimpath -buildmode=pie -tags "seccomp urfave_cli_no_docs netgo osusergo" \
		-ldflags "$ld" -o "$OUT/runc" .
	tp_check_binary "$OUT/runc" "$SRC_RUNC_GO_GET"
	file "$OUT/runc" | grep -q 'static-pie linked' || tp_die "runc is not a static-pie binary"
	tp_drop_buildcache
	rm -rf "${WORK:?}/runc"
	tp_record "runc $SRC_RUNC_VERSION ($SRC_RUNC_COMMIT): runc; go_get: $SRC_RUNC_GO_GET"
	cd /
}

# Alpine's own recipe (abuild), with our patches appended after Alpine's.
build_busybox() {
	# Inside the container's own filesystem: abuild sets owners and setuid
	# bits, which the Mac's shared folder does not allow.
	bw=/tmp/busybox-build
	rm -rf "$bw"
	d=$bw/aports/main/busybox
	mkdir -p "$d"
	cp "$TP/src/busybox-APKBUILD" "$d/APKBUILD"
	cd "$d"
	grep -q "^pkgver=${SRC_BUSYBOX_VERSION%-r*}\$" APKBUILD && grep -q "^pkgrel=${SRC_BUSYBOX_VERSION##*-r}\$" APKBUILD ||
		tp_die "busybox: APKBUILD is not version $SRC_BUSYBOX_VERSION"
	# The other local files come from the same aports commit: the sources,
	# which abuild checks (with the busybox tarball) against the APKBUILD's
	# sha512sums, and the install/trigger scripts (run by apk at install
	# time), which are not in sha512sums and are pinned in the lockfile.
	base=${SRC_BUSYBOX_URL%/APKBUILD}
	scripts=$(sh -c '. ./APKBUILD; for s in $install; do echo "$s"; done; for t in $triggers; do echo "${t%%=*}"; done')
	files="$(sh -c '. ./APKBUILD; for s in $source; do case $s in *://*) ;; *) echo "$s" ;; esac; done') $scripts"
	for f in $files; do
		wget -q -O "$f" "$base/$f" || tp_die "busybox: cannot fetch $f"
	done
	for s in $scripts; do
		case " $SRC_BUSYBOX_SCRIPTS " in *" $s="*) ;; *) tp_die "busybox: script $s is not pinned in [src.busybox].scripts" ;; esac
	done
	for e in $SRC_BUSYBOX_SCRIPTS; do
		echo "${e#*=}  ${e%%=*}" | sha256sum -c - >/dev/null 2>&1 ||
			tp_die "busybox: ${e%%=*} does not match its sha256 in the lockfile"
	done
	export SRCDEST=$bw/distfiles
	mkdir -p "$SRCDEST"
	abuild -F fetch verify || tp_die "busybox: sources do not match the APKBUILD's sha512sums"
	n=0
	for p in "$SRC/third_party/patches/busybox"/*.patch; do
		cp "$p" "sparrowed-$(basename "$p")"
		awk -v line="source=\"\$source sparrowed-$(basename "$p")\"" \
			'/^_staticdir=/ && !done { print line; done = 1 } { print }' APKBUILD >APKBUILD.new
		mv APKBUILD.new APKBUILD
		n=$((n + 1))
	done
	[ "$n" -gt 0 ] || tp_die "busybox: no patches"
	# check() needs network access and zip; the image build tests what we ship.
	grep -q '^options="suid net"' APKBUILD || tp_die "busybox: unexpected options= line"
	sed -i 's/^options="suid net"/options="suid net !check"/' APKBUILD
	abuild -F checksum >/dev/null
	# Throwaway signing key for abuild's local repo index; never leaves the
	# container (the image build installs the .apk files directly).
	if [ ! -f /root/.abuild/abuild.conf ]; then
		abuild-keygen -a -n >/dev/null 2>&1 || tp_die "busybox: abuild-keygen failed"
		cp /root/.abuild/*.rsa.pub /etc/apk/keys/
	fi
	tp_log "busybox: abuild"
	abuild -F -P "$bw/apkrepo" >"$bw/abuild.log" 2>&1 || {
		tail -n 40 "$bw/abuild.log" >&2
		tp_die "busybox: abuild failed"
	}
	for p in busybox busybox-static; do
		f=$bw/apkrepo/main/aarch64/$p-$SRC_BUSYBOX_VERSION.apk
		[ -f "$f" ] || tp_die "busybox: $f was not built"
		cp "$f" "$OUT/apk/"
	done
	tp_record "busybox $SRC_BUSYBOX_VERSION (aports ${base##*/raw/}): busybox busybox-static; patches: $(ls "$SRC/third_party/patches/busybox" | tr '\n' ' ')"
	cd /
	rm -rf "$bw"
}

build_moby
build_containerd
build_runc
build_busybox

# Static C libraries linked into shipped binaries (musl into the cgo builds
# and busybox-static, libseccomp into runc, utmps/skalibs into busybox): their
# apk records, so that the guest SBOM covers them too.
awk -v want=" musl-dev libseccomp-static utmps-static skalibs-static " '
	/^$/ { if (keep) printf "%s\n", rec; rec = ""; keep = 0; next }
	{ rec = rec $0 "\n"; if ($0 ~ /^P:/ && index(want, " " substr($0, 3) " ")) keep = 1 }
	END { if (keep) printf "%s\n", rec }' /lib/apk/db/installed >"$OUT/static-libs.apkdb"
grep -q '^P:libseccomp-static$' "$OUT/static-libs.apkdb" && grep -q '^P:musl-dev$' "$OUT/static-libs.apkdb" ||
	tp_die "could not record the static libraries for the SBOM"

if [ -z "${THIRD_PARTY_KEEP_CACHE:-}" ]; then
	go clean -cache -modcache
	rm -rf "${TP:?}/cache/linux"
fi
rm -rf "${WORK:?}"
# Give the outputs to the owner of the checkout (on Linux CI they would
# otherwise belong to the container's root), then mark the build complete.
chown -R "$(stat -c %u:%g "$SRC")" "$OUT" 2>/dev/null || true
touch "$OUT/.stamp"
tp_log "done in $(($(date +%s) - t0))s"
cat "$OUT/components.txt"
ls -l "$OUT" "$OUT/apk"
