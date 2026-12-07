# sparrowed — developer entry points. Keep in sync with CLAUDE.md "Commands".
#
#   make build        host crates (debug) + ad-hoc codesign sparrowed-daemon
#   make release      host crates (release) + codesign
#   make agent        cross-compile sparrowed-agent (aarch64-unknown-linux-musl)
#   make third-party  build dockerd, containerd, runc, busybox (in a Linux container) and the docker
#                     CLI, buildx, compose, gvproxy (on this Mac) from pinned sources with security fixes
#   make guest        build kernel Image, initramfs, root.erofs (needs a Linux container runtime)
#   make lock-guest   re-resolve exact Alpine package versions into components.lock.toml
#   make fetch-guest  download a CI-built guest image instead of building it
#   make host-tools   docker CLI, compose, buildx, gvproxy (built from source) plus the credential
#                     helper (pinned download) into build/host-tools
#   make install-dev  install the dev build into ~/.sparrowed (bin, image slot)
#   make test         unit tests
#   make lint         fmt, clippy -D warnings, cargo-deny, cargo-audit, lockfile pin check
#   make e2e          Mac-only end-to-end suite (tests/e2e/run.sh: core, update, fresh-install, app-update, repair-disk, split-dns)
#   make sbom scan    syft SBOM + grype scan of guest image and bundled binaries

SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c

PROFILE ?= debug
CARGO_PROFILE_FLAG := $(if $(filter release,$(PROFILE)),--release,)
TARGET_DIR := target/$(PROFILE)
AGENT_TARGET := aarch64-unknown-linux-musl
AGENT_BIN := target/$(AGENT_TARGET)/release-agent/sparrowed-agent
ENTITLEMENTS := entitlements/sparrowed-daemon.entitlements
GUEST_VERSION ?= $(shell cat guest/VERSION)
# Container CLI used for `make guest` (docker, or sparrowed's own docker from M2 on).
CONTAINER ?= docker
CONTAINER_CONTEXT ?= $(shell docker context inspect sparrowed >/dev/null 2>&1 && echo sparrowed)
CTR := $(CONTAINER) $(if $(CONTAINER_CONTEXT),--context $(CONTAINER_CONTEXT),)

.PHONY: build release codesign agent guest lock-guest fetch-guest host-tools install-dev \
        test lint e2e sbom scan clean lock-env third-party third-party-linux third-party-darwin

build:
	cargo build $(CARGO_PROFILE_FLAG) -p sparrowed-daemon -p sparrowed-cli
	$(MAKE) codesign PROFILE=$(PROFILE)

release:
	$(MAKE) build PROFILE=release

# sparrowed-daemon needs com.apple.security.virtualization; never ship it unsigned.
codesign:
	codesign -s - --force --entitlements $(ENTITLEMENTS) $(TARGET_DIR)/sparrowed-daemon
	@codesign -d --entitlements - $(TARGET_DIR)/sparrowed-daemon 2>/dev/null | grep -q com.apple.security.virtualization \
		&& echo "codesign: $(TARGET_DIR)/sparrowed-daemon has the virtualization entitlement"

# Native musl build on arm64 Linux (CI); zig-based cross build on macOS.
AGENT_CARGO := $(if $(filter Linux-aarch64,$(shell uname -s)-$(shell uname -m)),cargo build,cargo zigbuild)
agent:
	$(AGENT_CARGO) --target $(AGENT_TARGET) -p sparrowed-agent --profile release-agent

build/lock.env: components.lock.toml
	@mkdir -p build
	cargo xtask lock-env > $@

lock-env: build/lock.env

lock-guest: build/lock.env
	$(CTR) run --rm --platform linux/arm64 -v "$(CURDIR):/src" \
		"$$(cargo xtask lock-get build_image.image)" sh /src/guest/resolve.sh > build/alpine-packages.txt
	cargo xtask set-alpine-packages build/alpine-packages.txt
	$(MAKE) build/lock.env

# Third-party components built from source (third_party/README.md). Rebuilt
# when the lockfile, a patch or a build script changes.
TP_LINUX_SRC := build/third_party/src/go-linux-arm64.tar.gz build/third_party/src/moby.tar.gz \
	build/third_party/src/containerd.tar.gz build/third_party/src/runc.tar.gz
TP_DARWIN_SRC := build/third_party/src/go-darwin-arm64.tar.gz build/third_party/src/cli.tar.gz \
	build/third_party/src/buildx.tar.gz build/third_party/src/compose.tar.gz build/third_party/src/gvproxy.tar.gz

third-party: third-party-linux third-party-darwin

TP_LINUX_INPUTS := components.lock.toml third_party/common.sh third_party/build-linux.sh \
	$(wildcard third_party/patches/moby/* third_party/patches/containerd/* third_party/patches/runc/* third_party/patches/busybox/*)
TP_DARWIN_INPUTS := components.lock.toml third_party/common.sh third_party/build-darwin.sh \
	$(wildcard third_party/patches/cli/* third_party/patches/buildx/* third_party/patches/compose/* third_party/patches/gvproxy/*)

third-party-linux: build/third_party/linux-arm64/.stamp
# The container writes the stamp as its last step (on Linux hosts its files
# belong to root until build-linux.sh hands them back).
build/third_party/linux-arm64/.stamp: $(TP_LINUX_INPUTS) build/lock.env
	@mkdir -p build/third_party/src
	cargo xtask fetch go_toolchain.linux_arm64 build/third_party/src/go-linux-arm64.tar.gz
	for c in moby containerd runc; do cargo xtask fetch src.$$c build/third_party/src/$$c.tar.gz; done
	cargo xtask fetch src.busybox build/third_party/src/busybox-APKBUILD
	$(CTR) run --rm --platform linux/arm64 -v "$(CURDIR):/src" -e THIRD_PARTY_KEEP_CACHE \
		"$$(cargo xtask lock-get build_image.image)" sh /src/third_party/build-linux.sh
	rm -f $(TP_LINUX_SRC)
	@test -f $@ || { echo "third-party-linux: the build did not finish"; exit 1; }

third-party-darwin: build/third_party/darwin-arm64/.stamp
build/third_party/darwin-arm64/.stamp: $(TP_DARWIN_INPUTS) build/lock.env
	@mkdir -p build/third_party/src
	cargo xtask fetch go_toolchain.darwin_arm64 build/third_party/src/go-darwin-arm64.tar.gz
	for c in cli buildx compose gvproxy; do cargo xtask fetch src.$$c build/third_party/src/$$c.tar.gz; done
	./third_party/build-darwin.sh
	rm -f $(TP_DARWIN_SRC)
	touch $@

guest: agent build/lock.env third-party-linux
	$(CTR) run --rm --platform linux/arm64 -v "$(CURDIR):/src" \
		-e GUEST_VERSION=$(GUEST_VERSION) -e KEEP_ROOTFS=$(KEEP_ROOTFS) \
		"$$(cargo xtask lock-get build_image.image)" sh /src/guest/build.sh
	@cat build/guest/manifest.json

# Negative test for the kernel feature check: it must fail on a config with a
# required option removed.
check-kernel-selftest:
	@test -f build/guest/kernel.config || { echo "run 'make guest' first"; exit 1; }
	sh guest/check-kernel.sh build/guest/kernel.config
	@sed 's/^CONFIG_VIRTIO_VSOCKETS=.*/# CONFIG_VIRTIO_VSOCKETS is not set/' build/guest/kernel.config > build/kernel.config.broken
	@if sh guest/check-kernel.sh build/kernel.config.broken; then \
		echo "check-kernel accepted a kernel without vsock"; exit 1; \
	else echo "check-kernel correctly rejected a kernel without vsock"; fi

fetch-guest:
	@echo "fetch-guest: download the CI artifact 'guest-image' for the current commit:"
	gh run download --repo bytekat/sparrowed --name guest-image --dir build/guest
	@# The artifact has no dist/: make the compressed copies the update e2e tests use.
	@mkdir -p build/guest/dist
	for f in Image initramfs root.erofs; do zstd -19 -T0 -q -f build/guest/$$f -o build/guest/dist/$$f.zst; done

host-tools: build/lock.env third-party-darwin
	@mkdir -p build/host-tools
	cp build/third_party/darwin-arm64/docker build/third_party/darwin-arm64/gvproxy \
		build/third_party/darwin-arm64/docker-compose build/third_party/darwin-arm64/docker-buildx build/host-tools/
	cargo xtask fetch docker_credential_osxkeychain build/host-tools/docker-credential-osxkeychain
	chmod +x build/host-tools/gvproxy build/host-tools/docker build/host-tools/docker-compose \
		build/host-tools/docker-buildx build/host-tools/docker-credential-osxkeychain

# Install the dev build into $SPARROWED_HOME (default ~/.sparrowed): binaries,
# host tools and the freshly built guest image as slot $(GUEST_VERSION).
install-dev: build host-tools
	./tests/e2e/install-dev.sh "$(TARGET_DIR)" "$(GUEST_VERSION)"

test:
	cargo test --workspace
	cargo test -p sparrowed-update --features test-keys

lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo clippy -p sparrowed-agent --target $(AGENT_TARGET) -- -D warnings
	cargo deny check
	cargo audit
	cargo xtask check-pins

e2e:
	./tests/e2e/run.sh

sbom:
	./release/sbom.sh

scan: sbom
	./release/scan.sh

clean:
	cargo clean
	chmod -R u+w build 2>/dev/null || true
	rm -rf build

# Boot the freshly built guest image with the sparrowed-vm example (M1 bring-up).
boot-example:
	cargo build -p sparrowed-vm --example boot
	codesign -s - --force --entitlements $(ENTITLEMENTS) target/debug/examples/boot
	mkdir -p build/vm
	./target/debug/examples/boot build/guest build/vm/data.img build/vm/console.log
