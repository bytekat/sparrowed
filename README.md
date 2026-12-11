<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/sparrowed_horizontal_logo_dark_bg.svg">
    <img src="docs/brand/sparrowed_horizontal_logo_no_bg.svg" alt="Sparrowed" width="320">
  </picture>
</h1>

A minimal, open-source container engine for Apple-silicon Macs. One Rust
daemon (`sparrowed-daemon`) boots a small Alpine Linux VM through Apple's
Virtualization framework and runs the upstream Docker Engine inside it. You
keep using the normal `docker` and `docker compose` commands.

> Status: under active development. See `docs/ARCHITECTURE.md` for the design
> and `docs/EVIDENCE.md` for measured results per milestone.

## Requirements

- Apple silicon (M1 or later), macOS 14 Sonoma or later
- For development: Xcode Command Line Tools, Rust stable with the
  `aarch64-unknown-linux-musl` target, `zig` + `cargo-zigbuild`, `minisign`,
  `syft`, `grype`, `cargo-deny`, `cargo-audit` (all from Homebrew)

## Installing

Every release goes to the **beta** channel first and is promoted to
**stable** unchanged after at least 48 hours. To install the current beta:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/channels/beta/install.sh | sh
```

A beta install stays on the beta channel. To move to stable releases only:
`sparrowed config set update.channel stable`.

Once a release has been promoted to stable:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://downloads.sparrowed.com/install.sh | sh
```

It installs into `~/.sparrowed` and `~/Applications/Sparrowed.app` without
`sudo`, checks the archive's sha256 (and its minisign signature when `minisign`
is installed), sets up the `sparrowed` Docker context and downloads the guest
image. The `--proto '=https'` flag makes curl refuse any plain-http hop.

**Not notarized.** Sparrowed has no Apple Developer ID, so macOS cannot vouch
for it. Files downloaded with curl are not quarantined, so the installer route
just works. If you download the app archive in a browser instead, macOS blocks
it as from an unidentified developer; remove the quarantine flag after
checking the archive's sha256 against the release notes:
`xattr -dr com.apple.quarantine ~/Applications/Sparrowed.app`.

## Using it

```sh
sparrowed setup                     # Docker context `sparrowed`, CLI plugins, start at login, Rosetta check
docker --context sparrowed run --rm hello-world
docker context use sparrowed        # or make it your default
sparrowed status                    # state, versions, resources, published ports
sparrowed logs -f                   # daemon log  (-s console | gvproxy)
sparrowed config show               # effective settings (sized for your Mac)
sparrowed config set vm.memory 4GiB # every key: see `config show`
sparrowed stop | start | restart    # the VM also starts on the first docker command
sparrowed update | rollback         # signed guest/app updates, A/B slots
sparrowed doctor                    # checks and advice
sparrowed repair-disk               # fix a damaged data disk (keeps a copy first)
sparrowed reset                     # delete all images, containers, volumes
sparrowed uninstall                 # asks before deleting the data disk
```

- Published ports listen on `127.0.0.1` only; opt in to LAN access with
  `sparrowed config set network.expose_to_lan true`.
- `$HOME`, `/private/tmp` and `/private/var/folders` are shared at the same
  paths, so `-v $(pwd):/app` just works. Narrow it with `files.shares`.
- `--platform linux/amd64` images run through Rosetta.
- The VM stops after 15 minutes without containers or Docker activity and
  starts again on the next `docker` command.
- File-change events do not cross into containers: use polling for hot reload
  (`CHOKIDAR_USEPOLLING=true`, `WATCHPACK_POLLING=true`).

## Known limitations

- Apple silicon and macOS 14 or later only.
- Corporate VPNs with split DNS are untested: names that resolve only through
  the VPN may not resolve inside containers.
- File-change events do not reach containers (see above).
- No `git` inside the VM, to keep it small, so `docker build https://…/repo.git`
  (or a compose `build:` pointing at a git URL) stops with a message. Clone on
  your Mac and build the folder instead:
  `git clone https://github.com/someone/project.git && docker build project`.
- Not notarized (see Installing).

## Building

```sh
make build          # host binaries (+ ad-hoc codesign of sparrowed-daemon with the virtualization entitlement)
make agent          # guest agent (static musl)
make third-party    # dockerd, containerd, runc, busybox, docker CLI, buildx, compose, gvproxy from source, with fixes
make guest          # guest image: kernel Image, initramfs, root.erofs (needs a Linux container runtime)
make test lint
make install-dev    # install the dev build into ~/.sparrowed
make e2e            # Mac-only end-to-end suite (boots VMs)
make sbom scan      # SBOMs + vulnerability gate (fails on any untriaged finding)
```

Every third-party artifact version and sha256 lives in `components.lock.toml`.
Upstream components whose releases still carry vulnerable libraries are built
from their release tags with only those libraries raised to fixed versions;
see `third_party/README.md`. The source builds need a few GB of free disk.

## License

Apache-2.0 (see `LICENSE`).

## Data disk recovery

If the engine will not start and `sparrowed status` reports
"[data-disk] … errors e2fsck -p could not repair" (for example after a power
cut), your images and volumes are still on `~/.sparrowed/vm/data.img`. Run:

```sh
sparrowed repair-disk
```

It stops the engine, keeps a copy of the disk next to it
(`data.img.before-repair-<date>`, an instant APFS clone that uses no extra
space until something changes), runs a full `e2fsck -fy` and starts the engine
again. Once everything works, delete the copy with the `rm` command it prints.
If the repair fails, the copy is untouched; only then consider `sparrowed reset`
(this deletes all Docker data).
