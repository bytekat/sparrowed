#!/bin/sh
# Build the bundled host tools from source (why: third_party/README.md):
#   cli      docker         (in module mode, so its libraries are visible to scanners)
#   buildx   docker-buildx  (CLI plugin)
#   compose  docker-compose (CLI plugin; cgo, for FSEvents file watching)
#   gvproxy  gvproxy        (VM networking)
#
# Runs on an Apple-silicon Mac with the Xcode Command Line Tools
# (`make third-party-darwin`). The source tarballs and the Go toolchain were
# fetched and sha256-checked into build/third_party/src/ by `cargo xtask
# fetch`. Each build reproduces the flags of the upstream release binary.
#
# Output: build/third_party/darwin-arm64/{docker,docker-buildx,docker-compose,gvproxy,components.txt}
set -eu

SRC=$(cd "$(dirname "$0")/.." && pwd)
TP=$SRC/build/third_party
OUT=$TP/darwin-arm64
WORK=$TP/work-darwin
. "$SRC/build/lock.env"
. "$SRC/third_party/common.sh"

[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || tp_die "must run on an Apple-silicon Mac"
xcrun --find clang >/dev/null 2>&1 || tp_die "needs the Xcode Command Line Tools (xcode-select --install)"
t0=$(date +%s)
rm -rf "${WORK:?}" "${OUT:?}"
mkdir -p "$WORK" "$OUT"

tp_log "go $GO_TOOLCHAIN_VERSION"
tar -xzf "$TP/src/go-darwin-arm64.tar.gz" -C "$WORK"
tp_go_env "$WORK/go" "$TP/cache/darwin"
export GOOS=darwin GOARCH=arm64
# cgo builds (compose) otherwise inherit this Mac's OS version as their
# minimum; upstream ships 11.0. Checked for every output below.
export MACOSX_DEPLOYMENT_TARGET=11.0
MIN_MACOS=14.0 # sparrowed's supported floor
: >"$OUT/components.txt"

# The tag commit's time (GitHub archives keep it as file mtimes).
src_time() { date -u -r "$(stat -f %m "$WORK/$1/$2")" +%Y-%m-%dT%H:%M:%SZ; }

build_cli() {
	tp_unpack cli
	# docker/cli keeps its module file as vendor.mod (CalVer tags); upstream
	# builds in GOPATH mode, which records no dependencies. Module mode with
	# the same file records them all.
	(cd "$WORK/cli" && cp vendor.mod go.mod && cp vendor.sum go.sum)
	tp_patch cli src
	tp_go_deps cli "$SRC_CLI_GO_GET"
	tp_patch cli vendor
	tp_drop_modcache cli
	cd "$WORK/cli"
	v=github.com/docker/cli/cli/version
	tp_log "cli: docker"
	CGO_ENABLED=0 go build -tags grpcnotrace -o "$OUT/docker" \
		-ldflags "-X $v.GitCommit=$(echo "$SRC_CLI_COMMIT" | cut -c1-7) -X $v.BuildTime=$(src_time cli vendor.mod) -X $v.Version=$SRC_CLI_VERSION" \
		./cmd/docker
	tp_check_binary "$OUT/docker" "$SRC_CLI_GO_GET"
	tp_drop_buildcache
	rm -rf "${WORK:?}/cli"
	tp_record "cli $SRC_CLI_VERSION ($SRC_CLI_COMMIT): docker; go_get: $SRC_CLI_GO_GET; patches: $(ls "$SRC/third_party/patches/cli" | tr '\n' ' ')"
	cd "$SRC"
}

build_buildx() {
	tp_unpack buildx
	tp_patch buildx src
	# tidy: the patch removes buildx's only import of github.com/docker/docker.
	tp_go_deps buildx "$SRC_BUILDX_GO_GET" tidy
	tp_patch buildx vendor
	tp_drop_modcache buildx
	cd "$WORK/buildx"
	p=github.com/docker/buildx
	tp_log "buildx: docker-buildx"
	CGO_ENABLED=0 go build -trimpath -o "$OUT/docker-buildx" \
		-ldflags "-s -w -X $p/version.Version=v$SRC_BUILDX_VERSION -X $p/version.Revision=$SRC_BUILDX_COMMIT -X $p/version.Package=$p" \
		./cmd/buildx
	tp_check_binary "$OUT/docker-buildx" "$SRC_BUILDX_GO_GET" github.com/docker/docker
	tp_drop_buildcache
	rm -rf "${WORK:?}/buildx"
	tp_record "buildx $SRC_BUILDX_VERSION ($SRC_BUILDX_COMMIT): docker-buildx; go_get: $SRC_BUILDX_GO_GET; patches: $(ls "$SRC/third_party/patches/buildx" | tr '\n' ' ')"
	cd "$SRC"
}

build_compose() {
	tp_unpack compose
	tp_patch compose src
	tp_go_deps compose "$SRC_COMPOSE_GO_GET"
	tp_patch compose vendor
	cd "$WORK/compose"
	tp_log "compose: docker-compose"
	CGO_ENABLED=1 go build -trimpath -tags "fsnotify e2e" -o "$OUT/docker-compose" \
		-ldflags "-w -X github.com/docker/compose/v5/internal.Version=v$SRC_COMPOSE_VERSION" ./cmd
	tp_check_binary "$OUT/docker-compose" "$SRC_COMPOSE_GO_GET"
	tp_drop_buildcache
	rm -rf "${WORK:?}/compose"
	tp_record "compose $SRC_COMPOSE_VERSION ($SRC_COMPOSE_COMMIT): docker-compose; go_get: $SRC_COMPOSE_GO_GET"
	cd "$SRC"
}

build_gvproxy() {
	tp_unpack gvproxy
	tp_patch gvproxy src
	tp_go_deps gvproxy "$SRC_GVPROXY_GO_GET"
	tp_patch gvproxy vendor
	tp_drop_modcache gvproxy
	cd "$WORK/gvproxy"
	tp_log "gvproxy"
	CGO_ENABLED=0 go build -o "$OUT/gvproxy" \
		-ldflags "-s -w -X github.com/containers/gvisor-tap-vsock/pkg/types.gitVersion=v$SRC_GVPROXY_VERSION" ./cmd/gvproxy
	tp_check_binary "$OUT/gvproxy" "$SRC_GVPROXY_GO_GET"
	tp_drop_buildcache
	rm -rf "${WORK:?}/gvproxy"
	tp_record "gvproxy $SRC_GVPROXY_VERSION ($SRC_GVPROXY_COMMIT): gvproxy; go_get: $SRC_GVPROXY_GO_GET"
	cd "$SRC"
}

build_cli
build_buildx
build_compose
build_gvproxy

# Apple silicon refuses to run unsigned code; the Go linker and ld sign
# ad hoc, which is what the upstream release binaries carry too.
for b in docker docker-buildx docker-compose gvproxy; do
	codesign -v "$OUT/$b" 2>/dev/null || codesign -s - --force "$OUT/$b"
	minos=$(otool -l "$OUT/$b" | awk '/LC_BUILD_VERSION/ { f = 1 } f && $1 == "minos" { print $2; exit }')
	[ -n "$minos" ] || tp_die "$b: no LC_BUILD_VERSION"
	[ "$(printf '%s\n%s\n' "$minos" "$MIN_MACOS" | sort -t. -k1,1n -k2,2n | tail -n1)" = "$MIN_MACOS" ] ||
		tp_die "$b: needs macOS $minos, above sparrowed's floor of $MIN_MACOS"
done

if [ -z "${THIRD_PARTY_KEEP_CACHE:-}" ]; then
	go clean -cache -modcache
	rm -rf "${TP:?}/cache/darwin"
fi
rm -rf "${WORK:?}"
tp_log "done in $(($(date +%s) - t0))s"
cat "$OUT/components.txt"
ls -l "$OUT"
