#!/bin/sh
# Fill in release/install.sh for one release.
#   release/make-install.sh <version> <archive url> <archive file> <minisign public key (base64 line)> [channel] > install.sh
# channel: stable (default) or beta; the beta installer puts the install on beta.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
version=${1:?version}
url=${2:?archive url}
archive=${3:?archive file}
pubkey=${4:-}
channel=${5:-stable}
case "$channel" in stable | beta) ;; *) echo "make-install.sh: channel must be stable or beta" >&2; exit 1 ;; esac
sha=$(shasum -a 256 "$archive" | cut -d' ' -f1)
# The install one-liner belongs only on the usage line (line 4). An earlier
# search-and-replace pasted it over the word "sha256" in two other places and
# shipped a garbled message, so refuse to build an installer like that.
n=$(grep -c 'install.sh | sh' "$here/install.sh" || true)
if [ "$n" != 1 ] || grep -q 'install.sh | sha256' "$here/install.sh"; then
	echo "make-install.sh: the install one-liner appears outside its usage line in install.sh" >&2
	exit 1
fi
sed -e "s|@VERSION@|$version|" -e "s|@ARCHIVE_URL@|$url|" -e "s|@ARCHIVE_SHA256@|$sha|" \
	-e "s|@MINISIGN_PUBKEY@|$pubkey|" -e "s|@CHANNEL@|$channel|" "$here/install.sh"
