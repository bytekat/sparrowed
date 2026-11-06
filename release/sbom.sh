#!/bin/sh
# SBOMs (SPDX JSON) for everything sparrowed ships:
#   build/sbom/guest.spdx.json       guest root filesystem (Alpine packages, Docker static binaries, kernel modules)
#   build/sbom/host-tools.spdx.json  bundled gvproxy, docker CLI, compose, buildx, credential helper
#   build/sbom/kernel.spdx.json      the guest kernel package (linux-virt)
#   build/sbom/rust.spdx.json        Rust dependencies of sparrowedd / sparrowed / agent (Cargo.lock)
#   build/sbom/app.spdx.json         Rust dependencies of the menu-bar app (app/src-tauri/Cargo.lock)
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
mkdir -p "$out/kernel"
tar -xf build/guest/kernel-apkdb.tar -C "$out/kernel"
syft scan "dir:$out/kernel" -q --source-name sparrowed-guest-kernel \
	-o "spdx-json=$out/kernel.spdx.json" -o "table=$out/kernel.txt"
[ "$(ls build/host-tools 2>/dev/null | wc -l)" -gt 0 ] || { echo "sbom: build/host-tools is empty (run make host-tools)" >&2; exit 1; }
syft scan dir:build/host-tools -q --source-name sparrowed-host-tools \
	-o "spdx-json=$out/host-tools.spdx.json" -o "table=$out/host-tools.txt"
syft scan file:Cargo.lock -q --source-name sparrowed-rust \
	-o "spdx-json=$out/rust.spdx.json" -o "table=$out/rust.txt"
syft scan file:app/src-tauri/Cargo.lock -q --source-name sparrowed-app \
	-o "spdx-json=$out/app.spdx.json" -o "table=$out/app.txt"
rm -rf "$out/rootfs" "$out/kernel"
for f in guest kernel host-tools rust app; do
	printf '%-12s %4s packages\n' "$f" "$(($(wc -l <"$out/$f.txt") - 1))"
done
