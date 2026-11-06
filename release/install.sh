#!/bin/sh
# sparrowed installer.
#
#   curl -fsSL https://<downloads>/install.sh | sh
#
# Installs into ~/.sparrowed and ~/Applications/Sparrowed.app (no sudo),
# ad-hoc signs sparrowedd with the virtualization entitlement, runs
# `sparrowed setup`, then downloads the guest image through sparrowed's own
# signed-update path.
#
# Integrity: this script pins the sha256 of the app archive below (the script
# itself is signed: install.sh.minisig). If `minisign` is installed, the
# archive's minisign signature is verified as well. Release values are filled
# in by release/make-install.sh.
#
# Environment: SPARROWED_HOME (default ~/.sparrowed), SPARROWED_APP_DIR
# (default ~/Applications), SPARROWED_SETUP_ARGS (passed to `sparrowed setup`),
# SPARROWED_SKIP_GUEST=1 (do not download the guest image now).
set -eu

VERSION="@VERSION@"
ARCHIVE_URL="@ARCHIVE_URL@"
ARCHIVE_SHA256="@ARCHIVE_SHA256@"
MINISIGN_PUBKEY="@MINISIGN_PUBKEY@"

HOME_DIR=${SPARROWED_HOME:-$HOME/.sparrowed}
APP_DIR=${SPARROWED_APP_DIR:-$HOME/Applications}

say() { printf '%s\n' "$*"; }
die() {
	printf 'sparrowed install: %s\n' "$*" >&2
	exit 1
}

[ "$(uname -s)" = Darwin ] || die "sparrowed runs on macOS only"
[ "$(uname -m)" = arm64 ] || die "sparrowed needs an Apple-silicon Mac"
major=$(sw_vers -productVersion | cut -d. -f1)
[ "$major" -ge 14 ] || die "macOS 14 Sonoma or later is required (found $(sw_vers -productVersion))"
[ "$(id -u)" -ne 0 ] || die "do not run the installer as root"

proto="=https"
case "$ARCHIVE_URL" in
http://127.0.0.1:*) [ -n "${SPARROWED_INSTALL_ALLOW_LOCALHOST_HTTP:-}" ] && proto="=http" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
say "Downloading sparrowed ${VERSION}…"
curl -fsSL --proto "$proto" -o "$tmp/sparrowed.tar.zst" "$ARCHIVE_URL" || die "download failed: $ARCHIVE_URL"
got=$(shasum -a 256 "$tmp/sparrowed.tar.zst" | cut -d' ' -f1)
[ "$got" = "$ARCHIVE_SHA256" ] || die "checksum mismatch (expected $ARCHIVE_SHA256, got $got); not installing"
say "✓ sha256 verified"
if command -v minisign >/dev/null 2>&1 && [ -n "$MINISIGN_PUBKEY" ] && [ "${MINISIGN_PUBKEY#@}" = "$MINISIGN_PUBKEY" ]; then
	curl -fsSL --proto "$proto" -o "$tmp/sparrowed.tar.zst.minisig" "$ARCHIVE_URL.minisig" ||
		die "could not download the signature"
	minisign -Vm "$tmp/sparrowed.tar.zst" -P "$MINISIGN_PUBKEY" -x "$tmp/sparrowed.tar.zst.minisig" >/dev/null ||
		die "minisign signature verification FAILED; not installing"
	say "✓ minisign signature verified"
fi

tar -xf "$tmp/sparrowed.tar.zst" -C "$tmp" || die "could not unpack the archive"
src="$tmp/sparrowed-$VERSION"
[ -x "$src/bin/sparrowedd" ] || die "archive layout unexpected"

# Stop a running daemon (upgrade).
if [ -S "$HOME_DIR/run/sparrowedd.sock" ]; then
	curl -s --unix-socket "$HOME_DIR/run/sparrowedd.sock" -X POST http://localhost/v1/shutdown >/dev/null 2>&1 || true
	i=0
	while [ -S "$HOME_DIR/run/sparrowedd.sock" ] && [ $i -lt 120 ]; do sleep 0.25; i=$((i + 1)); done
fi

mkdir -p "$HOME_DIR/bin" "$HOME_DIR/run" "$HOME_DIR/logs" "$HOME_DIR/images" "$HOME_DIR/vm"
chmod 700 "$HOME_DIR" "$HOME_DIR/run"
for f in "$src"/bin/*; do
	n=$(basename "$f")
	install -m 0755 "$f" "$HOME_DIR/bin/.$n.new"
	mv -f "$HOME_DIR/bin/.$n.new" "$HOME_DIR/bin/$n"
done
codesign -s - --force --entitlements "$src/entitlements/sparrowedd.entitlements" "$HOME_DIR/bin/sparrowedd" 2>/dev/null ||
	die "could not sign sparrowedd with the virtualization entitlement"
say "✓ installed binaries into $HOME_DIR/bin"

if [ -d "$src/Sparrowed.app" ]; then
	mkdir -p "$APP_DIR"
	rm -rf "$APP_DIR/Sparrowed.app.old"
	[ -d "$APP_DIR/Sparrowed.app" ] && mv "$APP_DIR/Sparrowed.app" "$APP_DIR/Sparrowed.app.old"
	cp -R "$src/Sparrowed.app" "$APP_DIR/Sparrowed.app"
	rm -rf "$APP_DIR/Sparrowed.app.old"
	say "✓ installed $APP_DIR/Sparrowed.app"
fi

export SPARROWED_HOME="$HOME_DIR"
# shellcheck disable=SC2086
"$HOME_DIR/bin/sparrowed" setup ${SPARROWED_SETUP_ARGS:-} </dev/tty || "$HOME_DIR/bin/sparrowed" setup ${SPARROWED_SETUP_ARGS:-} </dev/null

if [ -z "${SPARROWED_SKIP_GUEST:-}" ]; then
	say "Downloading the guest image…"
	"$HOME_DIR/bin/sparrowed" update || die "guest image download failed; retry with: sparrowed update"
fi
say ""
say "sparrowed $VERSION is installed. Try:  docker --context sparrowed run --rm hello-world"
say "Add $HOME_DIR/bin to your PATH for the sparrowed command."
