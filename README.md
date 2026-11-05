# sparrowed

A minimal, open-source container engine for Apple-silicon Macs. One Rust
daemon (`sparrowedd`) boots a small Alpine Linux VM through Apple's
Virtualization framework and runs the upstream Docker Engine inside it. You
keep using the normal `docker` and `docker compose` commands.

> Status: under active development. See `docs/ARCHITECTURE.md` for the design
> and `docs/EVIDENCE.md` for measured results per milestone.

## Requirements

- Apple silicon (M1 or later), macOS 14 Sonoma or later
- For development: Xcode Command Line Tools, Rust stable with the
  `aarch64-unknown-linux-musl` target, `zig` + `cargo-zigbuild`, `minisign`,
  `syft`, `grype`, `cargo-deny`, `cargo-audit` (all from Homebrew)

## Building

```sh
make build          # host binaries (+ ad-hoc codesign of sparrowedd with the virtualization entitlement)
make agent          # guest agent (static musl)
make guest          # guest image: kernel Image, initramfs, root.erofs (needs a Linux container runtime)
make test lint
```

Every third-party artifact version and sha256 lives in `components.lock.toml`.

## License

Apache-2.0 (proposed; see the open decisions table).
