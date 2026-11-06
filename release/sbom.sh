#!/bin/sh
# SBOMs (SPDX JSON) for everything sparrowed ships:
#   build/sbom/guest.spdx.json       guest root filesystem (Alpine packages, Docker static binaries, kernel modules)
#   build/sbom/host-tools.spdx.json  bundled gvproxy, docker CLI, compose, buildx, credential helper
#   build/sbom/rust.spdx.json        Rust dependencies of sparrowedd / sparrowed / agent (Cargo.lock)
# Needs `make guest KEEP_ROOTFS=1` and `make host-tools` first.
set -eu
cd "$(dirname "$0")/.."
out=build/sbom
[ -f build/guest/rootfs.tar ] || { echo "sbom: build the guest with: make guest KEEP_ROOTFS=1" >&2; exit 1; }
rm -rf "$out"
mkdir -p "$out/rootfs"
tar -xf build/guest/rootfs.tar -C "$out/rootfs" 2>/dev/null || true
ver=$(sed -n 's/^GUEST_VERSION=//p' "$out/rootfs/etc/sparrowed-release" 2>/dev/null || cat guest/VERSION)
syft scan "dir:$out/rootfs" -q --source-name sparrowed-guest --source-version "$ver" \
	-o "spdx-json=$out/guest.spdx.json" -o "table=$out/guest.txt"
syft scan dir:build/host-tools -q --source-name sparrowed-host-tools \
	-o "spdx-json=$out/host-tools.spdx.json" -o "table=$out/host-tools.txt"
syft scan file:Cargo.lock -q --source-name sparrowed-rust \
	-o "spdx-json=$out/rust.spdx.json" -o "table=$out/rust.txt"
rm -rf "$out/rootfs"
for f in guest host-tools rust; do
	printf '%-12s %4s packages\n' "$f" "$(($(wc -l <"$out/$f.txt") - 1))"
done
