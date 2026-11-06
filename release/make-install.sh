#!/bin/sh
# Fill in release/install.sh for one release.
#   release/make-install.sh <version> <archive url> <archive file> <minisign public key (base64 line)> > install.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
version=${1:?version}
url=${2:?archive url}
archive=${3:?archive file}
pubkey=${4:-}
sha=$(shasum -a 256 "$archive" | cut -d' ' -f1)
sed -e "s|@VERSION@|$version|" -e "s|@ARCHIVE_URL@|$url|" -e "s|@ARCHIVE_SHA256@|$sha|" \
	-e "s|@MINISIGN_PUBKEY@|$pubkey|" "$here/install.sh"
