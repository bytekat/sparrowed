#!/bin/sh
# Sign a manifest (or install.sh) with minisign. In CI the secret key comes
# from the protected `release` environment; never commit it.
#   release/sign.sh <secret key file> <file> [trusted comment]
set -eu
key=${1:?secret key}
file=${2:?file}
comment=${3:-"sparrowed $(basename "$file") $(date -u +%Y-%m-%dT%H:%M:%SZ)"}
minisign -S -s "$key" -m "$file" -t "$comment" ${MINISIGN_PASSWORD_STDIN:+-W}
echo "signed $file -> $file.minisig"
