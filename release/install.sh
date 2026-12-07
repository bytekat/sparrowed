#!/bin/sh
# sparrowed installer.
#
#   curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sh
#
# Installs into ~/.sparrowed and ~/Applications/Sparrowed.app (no sudo),
# ad-hoc signs sparrowed-daemon with the virtualization entitlement, runs
# `sparrowed setup`, then downloads the guest image through sparrowed's own
# signed-update path.
#
# Integrity: this script pins the#   curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sha256 of the app archive below (the script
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
# Update channel this installer was published on (stable or beta).
CHANNEL="@CHANNEL@"

HOME_DIR=${SPARROWED_HOME:-$HOME/.sparrowed}
APP_DIR=${SPARROWED_APP_DIR:-$HOME/Applications}

say() { printf '%s\n' "$*"; }
die() {
	printf 'sparrowed install: %s\n' "$*" >&2
	exit 1
}

main() {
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
	curl -fsSL --proto "$proto" -o "$tmp/sparrowed.tar.xz" "$ARCHIVE_URL" || die "download failed: $ARCHIVE_URL"
	got=$(shasum -a 256 "$tmp/sparrowed.tar.xz" | cut -d' ' -f1)
	[ "$got" = "$ARCHIVE_SHA256" ] || die "checksum mismatch (expected $ARCHIVE_SHA256, got $got); not installing"
	say "✓#   curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sha256 verified"
	if command -v minisign >/dev/null 2>&1 && [ -n "$MINISIGN_PUBKEY" ] && [ "${MINISIGN_PUBKEY#@}" = "$MINISIGN_PUBKEY" ]; then
		curl -fsSL --proto "$proto" -o "$tmp/sparrowed.tar.xz.minisig" "$ARCHIVE_URL.minisig" ||
			die "could not download the signature"
		minisign -Vm "$tmp/sparrowed.tar.xz" -P "$MINISIGN_PUBKEY" -x "$tmp/sparrowed.tar.xz.minisig" >/dev/null ||
			die "minisign signature verification FAILED; not installing"
		say "✓ minisign signature verified"
	fi

	/usr/bin/tar -xf "$tmp/sparrowed.tar.xz" -C "$tmp" || die "could not unpack the archive"
	src="$tmp/sparrowed-$VERSION"
	[ -x "$src/bin/sparrowed-daemon" ] || die "archive layout unexpected"

	# Stop a running daemon (upgrade): wait for the process itself; stopping
	# the VM can take up to ~60 s if containers are slow to stop.
	if [ -S "$HOME_DIR/run/daemon.sock" ]; then
		pid=$(cat "$HOME_DIR/run/daemon.pid" 2>/dev/null || true)
		curl -s --unix-socket "$HOME_DIR/run/daemon.sock" -X POST http://localhost/v1/shutdown >/dev/null 2>&1 || true
		if [ -n "$pid" ]; then
			i=0
			while kill -0 "$pid" 2>/dev/null && [ $i -lt 300 ]; do sleep 0.25; i=$((i + 1)); done
			! kill -0 "$pid" 2>/dev/null || die "the running sparrowed-daemon (pid $pid) did not stop; stop it and run the installer again"
		fi
	fi

	mkdir -p "$HOME_DIR/bin" "$HOME_DIR/run" "$HOME_DIR/logs" "$HOME_DIR/images" "$HOME_DIR/vm"
	chmod 700 "$HOME_DIR" "$HOME_DIR/run"
	for f in "$src"/bin/*; do
		n=$(basename "$f")
		install -m 0755 "$f" "$HOME_DIR/bin/.$n.new"
		mv -f "$HOME_DIR/bin/.$n.new" "$HOME_DIR/bin/$n"
	done
	codesign -s - --force --entitlements "$src/entitlements/sparrowed-daemon.entitlements" "$HOME_DIR/bin/sparrowed-daemon" 2>/dev/null ||
		die "could not sign sparrowed-daemon with the virtualization entitlement"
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
	# A custom app location is remembered in the LaunchAgent so app updates
	# and uninstall find it.
	[ -n "${SPARROWED_APP_DIR:-}" ] && export SPARROWED_APP_DIR
	# The beta installer keeps the install on the beta channel, so the guest
	# image below (and later updates) come from where this release lives.
	if [ "$CHANNEL" = beta ]; then
		"$HOME_DIR/bin/sparrowed" config set update.channel beta >/dev/null ||
			die "could not set the update channel to beta"
		say "✓ update channel: beta"
	fi
	# Interactive when a terminal is available (curl | sh keeps one on
	# /dev/tty); otherwise run setup with no input.
	if (: </dev/tty) 2>/dev/null; then
		# shellcheck disable=SC2086
		"$HOME_DIR/bin/sparrowed" setup ${SPARROWED_SETUP_ARGS:-} </dev/tty
	else
		# shellcheck disable=SC2086
		"$HOME_DIR/bin/sparrowed" setup ${SPARROWED_SETUP_ARGS:-} </dev/null
	fi

	if [ -z "${SPARROWED_SKIP_GUEST:-}" ]; then
		say "Downloading the guest image…"
		"$HOME_DIR/bin/sparrowed" update || die "guest image download failed; retry with: sparrowed update"
	fi
	say ""
	say "sparrowed $VERSION is installed. Try:  docker --context sparrowed run --rm hello-world"
	say "Add $HOME_DIR/bin to your PATH for the sparrowed command."
}

# Called last: a truncated download defines functions but runs nothing.
main "$@"
