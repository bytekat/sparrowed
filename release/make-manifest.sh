#!/bin/sh
# Generate a channel manifest for a guest image (and optionally an app
# archive). Hashes are computed from the files being published.
#
#   release/make-manifest.sh <channel> <base-url> <guest-dist-dir> <guest-version> [days-valid] > manifest.json
#
# <guest-dist-dir> holds Image.zst, initramfs.zst, root.erofs.zst (build/guest/dist).
# Artifacts are expected at <base-url>/guest/<version>/<file>.
# Env: KEY_ID (default sparrowed-2026a), MIN_APP (default 0.1.0),
#      APP_VERSION/APP_ARCHIVE (optional), MIRRORS (space separated),
#      SECURITY_SEVERITY, SECURITY_ADVISORIES (space separated), PROMPT_RESTART=true|false,
#      ISSUED_AT (default now, UTC).
set -eu
channel=${1:?channel}
base=${2:?base url}
dist=${3:?guest dist dir}
version=${4:?guest version}
days=${5:-14}
key_id=${KEY_ID:-sparrowed-2026a}
min_app=${MIN_APP:-0.1.0}
issued=${ISSUED_AT:-$(date -u +%Y-%m-%dT%H:%M:%SZ)}
issued_epoch=$(date -j -u -f %Y-%m-%dT%H:%M:%SZ "$issued" +%s 2>/dev/null || date -u -d "$issued" +%s)
expires=$(date -u -r $((issued_epoch + days * 86400)) +%Y-%m-%dT%H:%M:%SZ 2>/dev/null ||
	date -u -d "@$((issued_epoch + days * 86400))" +%Y-%m-%dT%H:%M:%SZ)
sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
size() { wc -c <"$1" | tr -d ' '; }
file_entry() { # name file
	printf '"%s": { "url": "%s/guest/%s/%s", "sha256": "%s", "size": %s }' \
		"$1" "$base" "$version" "$(basename "$2")" "$(sum "$2")" "$(size "$2")"
}
json_list() { # space separated -> JSON array of strings
	out=""
	for x in $1; do out="$out${out:+, }\"$x\""; done
	printf '[%s]' "$out"
}
app=null
if [ -n "${APP_ARCHIVE:-}" ]; then
	app=$(printf '{ "version": "%s", "min_macos": "14.0", "url": "%s/app/%s/%s", "sha256": "%s", "size": %s }' \
		"$APP_VERSION" "$base" "$APP_VERSION" "$(basename "$APP_ARCHIVE")" "$(sum "$APP_ARCHIVE")" "$(size "$APP_ARCHIVE")")
fi
sev=null
[ -n "${SECURITY_SEVERITY:-}" ] && sev="\"$SECURITY_SEVERITY\""
cat <<JSON
{
  "schema": 1,
  "channel": "$channel",
  "issued_at": "$issued",
  "expires_at": "$expires",
  "key_id": "$key_id",
  "app": $app,
  "guest": {
    "version": "$version",
    "min_app": "$min_app",
    "files": {
      $(file_entry Image "$dist/Image.zst"),
      $(file_entry initramfs "$dist/initramfs.zst"),
      $(file_entry root "$dist/root.erofs.zst")
    }
  },
  "security": { "advisories": $(json_list "${SECURITY_ADVISORIES:-}"), "severity": $sev, "prompt_restart": ${PROMPT_RESTART:-false} },
  "mirrors": $(json_list "${MIRRORS:-}")
}
JSON
