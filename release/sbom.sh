#!/bin/sh
# SBOMs (SPDX JSON) for everything sparrowed ships:
#   build/sbom/guest.spdx.json       guest root filesystem (Alpine packages, Docker engine binaries, kernel modules)
#   build/sbom/host-tools.spdx.json  bundled gvproxy, docker CLI, compose, buildx, credential helper
#   build/sbom/extras.spdx.json      shipped packages outside the root image's apk database: the kernel
#                                    (linux-virt), the initramfs busybox-static, and the static C
#                                    libraries linked into dockerd, runc and busybox (musl, libseccomp, ...)
#   build/sbom/rust.spdx.json        Rust crates built into sparrowed-daemon / sparrowed (macOS) and the agent (Linux musl)
#   build/sbom/app.spdx.json         Rust crates built into the menu-bar app (macOS)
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
mkdir -p "$out/extras"
tar -xf build/guest/extras-apkdb.tar -C "$out/extras"
syft scan "dir:$out/extras" -q --source-name sparrowed-guest-extras \
	-o "spdx-json=$out/extras.spdx.json" -o "table=$out/extras.txt"
[ "$(ls build/host-tools 2>/dev/null | wc -l)" -gt 0 ] || { echo "sbom: build/host-tools is empty (run make host-tools)" >&2; exit 1; }
syft scan dir:build/host-tools -q --source-name sparrowed-host-tools \
	-o "spdx-json=$out/host-tools.spdx.json" -o "table=$out/host-tools.txt"

# Cargo.lock lists crates for every platform (e.g. gtk/glib, which Tauri needs
# only on Linux). Keep the entries that are compiled for the targets we ship
# (normal and build dependencies), so the SBOM describes the shipped binaries.
lock_for_targets() { # <dir with Cargo.lock> <output Cargo.lock> <target>...
	dir=$1
	dst=$2
	shift 2
	mkdir -p "$(dirname "$dst")"
	: >"$dst.tree"
	for t in "$@"; do
		# Not in a pipeline, so that a failing cargo tree stops the script.
		(cd "$dir" && cargo tree --locked --target "$t" -e normal,build --prefix none --no-dedupe) >>"$dst.tree" ||
			{ echo "sbom: cargo tree failed for $dir ($t)" >&2; exit 1; }
	done
	awk 'NF >= 2 { sub(/^v/, "", $2); print $1 " " $2 }' "$dst.tree" | sort -u >"$dst.keep"
	[ "$(wc -l <"$dst.keep" | tr -d ' ')" -ge 10 ] || { echo "sbom: cargo tree of $dir looks empty" >&2; exit 1; }
	awk 'NR == FNR { keep[$0] = 1; next }
		function flush() { if (inpkg && ((name " " ver) in keep)) printf "%s", buf; inpkg = 0; buf = "" }
		/^\[\[package\]\]$/ { flush(); inpkg = 1; buf = $0 "\n"; name = ""; ver = ""; next }
		inpkg { buf = buf $0 "\n"
			if ($1 == "name") { name = $3; gsub(/"/, "", name) }
			if ($1 == "version") { ver = $3; gsub(/"/, "", ver) }
			next }
		{ print }
		END { flush() }' "$dst.keep" "$dir/Cargo.lock" >"$dst"
	[ "$(grep -c '^\[\[package\]\]' "$dst")" -eq "$(wc -l <"$dst.keep" | tr -d ' ')" ] ||
		{ echo "sbom: $dst does not match the cargo tree of $dir" >&2; exit 1; }
	rm -f "$dst.keep" "$dst.tree"
}
lock_for_targets . "$out/rust-lock/Cargo.lock" aarch64-apple-darwin aarch64-unknown-linux-musl
syft scan "dir:$out/rust-lock" -q --source-name sparrowed-rust \
	-o "spdx-json=$out/rust.spdx.json" -o "table=$out/rust.txt"
lock_for_targets app/src-tauri "$out/app-lock/Cargo.lock" aarch64-apple-darwin
syft scan "dir:$out/app-lock" -q --source-name sparrowed-app \
	-o "spdx-json=$out/app.spdx.json" -o "table=$out/app.txt"
rm -rf "$out/rootfs" "$out/extras"
for f in guest extras host-tools rust app; do
	printf '%-12s %4s packages\n' "$f" "$(($(wc -l <"$out/$f.txt") - 1))"
done
