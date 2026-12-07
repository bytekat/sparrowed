# third_party: upstream components built from source

Sparrowed ships no library with a known vulnerability. As of 6 Nov 2026 every
upstream release we bundle still embeds vulnerable Go modules: Docker Engine
29.9.3, containerd 2.4.3, runc 1.5.2, the docker CLI 29.9.3, buildx 0.38.2,
compose 5.7.0 and gvproxy 0.9.1, the newest release of each. The CLI's release
binary is also built in GOPATH mode, which records no module versions, so
scanners could not even see its libraries. busybox's wget has a flaw that
neither busybox nor Alpine has fixed yet. So `make third-party` rebuilds those
components from their release tags:

| Component | Ships as | Built by | How |
| --- | --- | --- | --- |
| moby (Docker Engine) | `dockerd`, `docker-proxy` (guest) | `build-linux.sh` | static, cgo for dockerd; upstream's tags and ldflags except the `journald` tag (no systemd in the guest) and Docker's product name |
| containerd | `containerd`, `containerd-shim-runc-v2` (guest) | `build-linux.sh` | static, no cgo |
| runc | `runc` (guest) | `build-linux.sh` | static-pie, cgo + libseccomp (`make static`) |
| busybox | `busybox`, `busybox-static` (guest, initramfs) | `build-linux.sh` | Alpine's own APKBUILD (abuild) plus our patches |
| docker CLI | `docker` (host) | `build-darwin.sh` | module mode (`vendor.mod` as `go.mod`), so its libraries are visible; no cgo |
| buildx | `docker-buildx` (host) | `build-darwin.sh` | no cgo |
| compose | `docker-compose` (host) | `build-darwin.sh` | cgo (FSEvents file watching), `MACOSX_DEPLOYMENT_TARGET=11.0` as upstream |
| gvproxy | `gvproxy` (host) | `build-darwin.sh` | no cgo, arm64 only |

Everything else comes from pinned upstream downloads: the Alpine packages
(including `tini-static`, which is `docker-init`), the kernel, and
`docker-credential-osxkeychain` (built in module mode upstream, so it is
scanned properly).

## Inputs, all pinned in `components.lock.toml`

- `[go_toolchain]`: the official Go release (1.26.10, which also carries the
  standard-library fixes), its module proxy and checksum database. Builds use
  `GOTOOLCHAIN=local` and `GOENV=off`, so no other toolchain is downloaded
  and a developer's `go env -w` settings cannot weaken module checks.
- `[src.<name>]`: the release tag's source archive (url, sha256, commit) and
  `go_get`, the vulnerable modules to raise. Each entry is `module@version`:
  a version that has the fix, normally the first fixed release, or the fixing
  commit's pseudo-version where no release has it yet (golang.org/x/crypto).
  `third_party/common.sh` runs `go get` for each one and re-vendors. The build
  fails if an entry is stale, that is, if upstream already requires that
  version or newer (compared by Go's semver rules). So entries are dropped as
  soon as upstream catches up. Afterwards every built binary is checked with
  `go version -m`: the right module versions, and Go 1.26.10. Any binary that
  links `github.com/docker/distribution` must also contain our patch.
- `[src.busybox]`: Alpine's APKBUILD at a fixed aports commit. That file
  pins the busybox tarball and every Alpine patch by sha512, and `abuild
  verify` checks them; the install and trigger scripts, which sha512sums does
  not cover, are pinned in `scripts`. The rebuilt packages keep Alpine's
  version (1.37.0-r32) so scanners keep matching future advisories.
- `[alpine.source_build_tools]`: the C toolchain, libseccomp and abuild in
  the build container (`make lock-guest` resolves them). The static libraries
  that end up inside shipped binaries (musl, libseccomp, utmps, skalibs) are
  recorded for the "extras" SBOM.

## Patches (`patches/<name>/`)

Files are applied in name order with `patch -p1`. `vendor-*.patch` changes
vendored code and is applied after `go mod vendor`; the rest before it.

| Patch | Fixes | Upstream status |
| --- | --- | --- |
| `buildx/0001-vendor-namesgenerator-drop-docker-docker.patch` | buildx imported only `pkg/namesgenerator` from `github.com/docker/docker` v28.5.2, which drags in that module's unfixed daemon-side advisories (GHSA-rg2x-37c3-w2rh, GHSA-x86f-5xw2-fm2r, GO-2026-4887, GHSA-pxq6-2prw-chj9, GHSA-vp62-88p7-qqf5). The package is copied unchanged, with moby's NOTICE text, and the module drops out of the build. | The old module path gets no fixes; buildx master still imports it. |
| `moby/vendor-0001-distribution-verify-content-fetched-by-digest.patch`, and the same file in `cli/` | GHSA-685w-q87j-wqw3 (CVE-2026-85747): `github.com/docker/distribution`'s client did not check that content fetched by digest matches the digest. This is a backport of distribution/distribution v3.1.2's fix into the vendored copies in dockerd and the docker CLI. | No fixed release exists for the old module path, which both still use for their registry clients. |
| `busybox/0001-wget-refuse-control-characters-in-URLs.patch` | CVE-2025-60876: wget copied the URL into the request line as is, so CR/LF could inject headers. wget now refuses URLs with control characters or spaces, and a percent-decoded user:password with control characters (sent as FTP USER/PASS). | Reported upstream in Aug 2025; unfixed in 1.37.0 and 1.38.0. |

Scanners match by version, so they still report the busybox and
docker/distribution advisories after the patches. `security/triage.toml`
records each one with the patch that fixes it, narrowed to the exact patched
version and package type.

## Building

```
make third-party-linux    # in the pinned Alpine aarch64 container (sparrowed's own engine, or docker in CI)
make third-party-darwin   # on an Apple-silicon Mac (needs the Xcode Command Line Tools)
make third-party          # both
```

`make guest` and `make host-tools` depend on these, and rebuild only when the
lockfile, a patch or a build script changes. Outputs land in
`build/third_party/{linux-arm64,darwin-arm64}/`, each with a `components.txt`
summary, which the guest also ships as `/usr/share/sparrowed/third-party.txt`.
The Linux build takes about 15 minutes on an M1, and the macOS one about 7.
They need about 2 GB of free disk at peak. Go caches are dropped after each
component; set `THIRD_PARTY_KEEP_CACHE=1` to keep them, at a cost of a few GB.

## Updating

- **Renovate PRs** bump only `version`; `cargo xtask check-pins` fails until
  the rest of the entry matches. Finish them as below.
- **A component:** bump `version`, `commit`, `url` and `sha256` under
  `[src.<name>]`, then run `make third-party`. Stale `go_get` entries fail the
  build; remove them. Re-check each patch, and drop it once upstream has the
  fix.
- **busybox:** when Alpine releases a new busybox pkgrel, point `[src.busybox]`
  at the new aports commit (url, sha256, version). Update `scripts` if an
  install script changed, and the busybox triage entries' `version`.
  `make lock-guest` must agree: `[alpine.packages] busybox` has to be the same
  version.
- **Go:** bump `[go_toolchain]` (version and both archives' sha256 from
  https://go.dev/dl/?mode=json). Stay on the Go line the upstream projects
  build with.
- **Always** run `make guest KEEP_ROOTFS=1 && make host-tools && make sbom
  scan`. The gate fails on any untriaged finding of any severity; add a
  `go_get` fix for anything new. Then run `make e2e`.
