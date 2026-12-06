# Shared helpers for third_party/build-linux.sh and build-darwin.sh (POSIX sh).
# The caller sets SRC (repo root), TP (build/third_party), WORK (scratch dir),
# OUT (output dir) and sources build/lock.env.

tp_log() { printf '\033[1m==> %s\033[0m\n' "$*" >&2; }
tp_die() {
	printf 'third_party: %s\n' "$*" >&2
	exit 1
}

# tp_go_env <goroot> <cachedir>: use the pinned toolchain only (never let the
# go command download another one) and the pinned module proxy/checksum DB.
tp_go_env() {
	export GOROOT="$1" PATH="$1/bin:$PATH"
	# GOENV=off: a developer's `go env -w` settings (GOPRIVATE, GONOSUMDB,
	# GOINSECURE, ...) must not weaken module checks. -modcacherw keeps the
	# module cache deletable with plain rm (make clean) after a failed build.
	export GOENV=off GOTOOLCHAIN=local GOPATH="$2/gopath" GOMODCACHE="$2/gomod" GOCACHE="$2/gobuild"
	export GOPROXY="$GO_TOOLCHAIN_PROXY" GOSUMDB="$GO_TOOLCHAIN_SUMDB" GOFLAGS="-buildvcs=false -modcacherw"
	unset GOPRIVATE GONOSUMDB GONOSUMCHECK GOINSECURE GONOPROXY GOWORK
	[ "$(go env GOVERSION)" = "go$GO_TOOLCHAIN_VERSION" ] ||
		tp_die "toolchain is $(go env GOVERSION), expected go$GO_TOOLCHAIN_VERSION"
}

# tp_unpack <name>: extract build/third_party/src/<name>.tar.gz into $WORK/<name>.
tp_unpack() {
	rm -rf "${WORK:?}/$1"
	mkdir -p "$WORK/$1"
	tar -xzf "$TP/src/$1.tar.gz" -C "$WORK/$1" --strip-components 1 || tp_die "$1: cannot unpack"
}

# tp_patch <name> src|vendor: apply third_party/patches/<name>/*.patch in name
# order. vendor-*.patch files change vendored code and are applied after
# `go mod vendor` (which would otherwise overwrite them); the rest before.
tp_patch() {
	for p in "$SRC/third_party/patches/$1"/*.patch; do
		[ -e "$p" ] || continue
		case "$(basename "$p")" in
		vendor-*) [ "$2" = vendor ] || continue ;;
		*) [ "$2" = src ] || continue ;;
		esac
		tp_log "$1: patch $(basename "$p")"
		patch -p1 -s -N -d "$WORK/$1" -i "$p" || tp_die "$1: $(basename "$p") does not apply"
	done
}

# Prints the version of <module> selected in the current module.
tp_mod_version() { GOFLAGS=-mod=mod go list -m -f '{{.Version}}' "$1" 2>/dev/null; }

# Succeeds if module version $1 >= $2, by semver precedence: pre-releases
# and pseudo-versions (v0.58.1-0.2026...) sort before their release (v0.58.1);
# build metadata (+incompatible) is ignored. `sort -V` gets that wrong.
tp_ver_ge() {
	awk -v a="$1" -v b="$2" '
	function parse(v, core, pre,   i, n, m, x) {
		sub(/^v/, "", v); sub(/\+.*/, "", v)
		i = index(v, "-")
		pre[0] = 0
		if (i) { n = split(substr(v, i + 1), x, "."); for (m = 1; m <= n; m++) pre[m] = x[m]; pre[0] = n; v = substr(v, 1, i - 1) }
		split(v, core, ".")
	}
	function isnum(s) { return s ~ /^[0-9]+$/ }
	function cmp(   i, n) {
		for (i = 1; i <= 3; i++) if (ca[i] + 0 != cb[i] + 0) return (ca[i] + 0 < cb[i] + 0) ? -1 : 1
		if (pa[0] == 0 || pb[0] == 0) return (pa[0] == pb[0]) ? 0 : (pa[0] == 0 ? 1 : -1)
		n = pa[0] < pb[0] ? pa[0] : pb[0]
		for (i = 1; i <= n; i++) {
			if (pa[i] == pb[i]) continue
			if (isnum(pa[i]) && isnum(pb[i])) return (pa[i] + 0 < pb[i] + 0) ? -1 : 1
			if (isnum(pa[i])) return -1
			if (isnum(pb[i])) return 1
			return (pa[i] < pb[i]) ? -1 : 1
		}
		return (pa[0] == pb[0]) ? 0 : (pa[0] < pb[0] ? -1 : 1)
	}
	BEGIN { parse(a, ca, pa); parse(b, cb, pb); exit !(cmp() >= 0) }'
}

# tp_go_deps <name> "<module@version ...>" [tidy]: raise each listed module to
# the given version (the first release with the fix), then re-vendor. Fails if
# a module is not in the build at all or upstream already requires that
# version: the lockfile entry is stale and should be dropped.
tp_go_deps() {
	(
		cd "$WORK/$1"
		# Check every entry against upstream's own versions first: one go get
		# can raise a later entry's module (otel/sdk pulls otel/trace), which
		# must not read as a stale entry.
		for m in $2; do
			mod=${m%@*}
			want=${m#*@}
			have=$(tp_mod_version "$mod") || tp_die "$1: $mod is not a dependency (stale go_get entry?)"
			if tp_ver_ge "$have" "$want"; then
				tp_die "$1: upstream already requires $mod $have (>= $want); drop it from go_get"
			fi
		done
		for m in $2; do
			mod=${m%@*}
			want=${m#*@}
			tp_log "$1: $mod $(tp_mod_version "$mod") -> $want"
			GOFLAGS=-mod=mod go get "$mod@$want" >/dev/null 2>&1 || GOFLAGS=-mod=mod go get "$mod@$want" ||
				tp_die "$1: go get $mod@$want failed"
		done
		[ -z "${3:-}" ] || GOFLAGS=-mod=mod go mod tidy || tp_die "$1: go mod tidy failed"
		if [ -d vendor ]; then go mod vendor || tp_die "$1: go mod vendor failed"; fi
		for m in $2; do
			mod=${m%@*}
			want=${m#*@}
			got=$(tp_mod_version "$mod")
			tp_ver_ge "$got" "$want" || tp_die "$1: $mod is $got after go get, expected >= $want"
		done
	)
}

# tp_check_binary <file> "<module@version ...>" [forbidden-module ...]: the
# built binary must embed each listed module at >= that version, and none of
# the forbidden modules.
tp_check_binary() {
	f=$1
	mods=$2
	shift 2
	info=$(go version -m "$f") || tp_die "$f: no Go build info"
	for m in $mods; do
		mod=${m%@*}
		want=${m#*@}
		got=$(printf '%s\n' "$info" | awk -v m="$mod" '$1 == "dep" && $2 == m { print $3; exit }')
		[ -z "$got" ] && continue # this binary does not link the module
		tp_ver_ge "$got" "$want" || tp_die "$f: links $mod $got, expected >= $want"
	done
	for bad in "$@"; do
		if printf '%s\n' "$info" | awk -v m="$bad" '$1 == "dep" && $2 == m { f = 1 } END { exit !f }'; then
			tp_die "$f: still links $bad"
		fi
	done
	go_ver=$(printf '%s\n' "$info" | head -n1 | awk '{ print $2 }')
	[ "$go_ver" = "go$GO_TOOLCHAIN_VERSION" ] || tp_die "$f: built with $go_ver"
	# docker/distribution has no fixed release (GHSA-685w-q87j-wqw3): every
	# binary that links it must carry our backport (security/triage.toml
	# relies on this). The string is the patch's error message.
	if printf '%s\n' "$info" | awk '$1 == "dep" && $2 == "github.com/docker/distribution" { f = 1 } END { exit !f }'; then
		grep -q 'manifest digest mismatch: requested' "$f" || tp_die "$f: links github.com/docker/distribution without the digest-check patch"
	fi
}

# Disk is tight on 8 GB Macs: once a vendored module is re-vendored, its build
# needs no module cache, and a component's compiled objects are not reused by
# the next one. THIRD_PARTY_KEEP_CACHE=1 keeps both for faster rebuilds.
tp_drop_modcache() {
	[ -n "${THIRD_PARTY_KEEP_CACHE:-}" ] && return 0
	[ -d "$WORK/$1/vendor" ] || return 0
	go clean -modcache
}
tp_drop_buildcache() {
	[ -n "${THIRD_PARTY_KEEP_CACHE:-}" ] && return 0
	go clean -cache -modcache
}

# tp_record <line>: append to the build summary shipped next to the binaries.
tp_record() { printf '%s\n' "$*" >>"$OUT/components.txt"; }
