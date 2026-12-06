#!/bin/sh
# Sign a manifest (or install.sh) with minisign, then verify the signature
# against the main public key, so a secret that does not match
# release/keys/current.pub fails here instead of on users' machines. In CI the
# secret key comes from the protected `release`/`resign` environment; never
# commit it.
#   release/sign.sh <secret key file> <file> [trusted comment]
#   PUBKEY=<file> overrides the public key checked (default: release/keys/current.pub)
set -eu
key=${1:?secret key}
file=${2:?file}
comment=${3:-"sparrowed $(basename "$file") $(date -u +%Y-%m-%dT%H:%M:%SZ)"}
pub=${PUBKEY:-$(dirname "$0")/keys/current.pub}
[ -s "$key" ] || { echo "sign.sh: secret key file $key is empty (MINISIGN_SECRET_KEY not set?)" >&2; exit 1; }
minisign -S -s "$key" -m "$file" -t "$comment" ${MINISIGN_PASSWORD_STDIN:+-W}
minisign -V -q -p "$pub" -m "$file" ||
	{ echo "sign.sh: the signature does not verify against $pub: the secret key is not the main release key" >&2; exit 1; }
echo "signed $file -> $file.minisig (verified against $pub)"
