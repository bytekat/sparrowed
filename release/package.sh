#!/bin/sh
# Build the app archive sparrowed-<ver>-darwin-arm64.tar.xz (xz: the stock
# macOS tar reads it without extra tools; it has no built-in zstd):
#   sparrowed-<ver>/bin/{sparrowed-daemon,sparrowed,gvproxy,docker,docker-compose,docker-buildx,docker-credential-osxkeychain}
#   sparrowed-<ver>/Sparrowed.app
#   sparrowed-<ver>/entitlements/sparrowed-daemon.entitlements
#   sparrowed-<ver>/VERSION
#
#   release/package.sh <version> <target dir with sparrowed-daemon+sparrowed> <host-tools dir> <Sparrowed.app or ""> <out dir>
set -eu
version=${1:?version}
target=${2:?target dir}
tools=${3:?host tools dir}
app=${4:-}
out=${5:?out dir}
here=$(cd "$(dirname "$0")/.." && pwd)
stage=$(mktemp -d)
root="$stage/sparrowed-$version"
mkdir -p "$root/bin" "$root/entitlements"
for b in sparrowed-daemon sparrowed; do install -m 0755 "$target/$b" "$root/bin/$b"; done
for t in gvproxy docker docker-compose docker-buildx docker-credential-osxkeychain; do
	install -m 0755 "$tools/$t" "$root/bin/$t"
done
cp "$here/entitlements/sparrowed-daemon.entitlements" "$root/entitlements/"
[ -n "$app" ] && cp -R "$app" "$root/Sparrowed.app"
echo "$version" >"$root/VERSION"
mkdir -p "$out"
# tar runs from the staging dir below, so the output path must be absolute.
out=$(cd "$out" && pwd)
archive="$out/sparrowed-$version-darwin-arm64.tar.xz"
(cd "$stage" && COPYFILE_DISABLE=1 XZ_OPT=-9e /usr/bin/tar -cJf "$archive" "sparrowed-$version")
rm -rf "$stage"
echo "$archive"
