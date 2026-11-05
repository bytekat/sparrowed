# Milestone evidence

Measured on the reference machine: Apple M1, 8 GB RAM, macOS 26.5.2 (25F84),
Rust 1.95.0. Raw logs are reproducible with the commands shown; selected
excerpts are pasted verbatim.

## M0 — skeleton, lockfile, guest image, kernel feature check

**Gate:** `make lint test` green; `make guest` produces `Image`, `initramfs`,
`root.erofs`; the kernel check passes and rejects a broken config; download
size < 80 MB.

### `make lint test`

```
cargo fmt --all --check                                  ok
cargo clippy --workspace --all-targets -- -D warnings    ok
cargo clippy -p sparrowed-agent --target aarch64-unknown-linux-musl -- -D warnings   ok
cargo deny check     advisories ok, bans ok, licenses ok, sources ok
cargo audit          Loaded 1409 security advisories ... 0 vulnerabilities
cargo xtask check-pins                                   check-pins: ok
cargo test --workspace
  sparrowed-core   12 passed   (config defaults on 8 GB M1 = 4 CPUs / 3 GiB, clamping, parsing, rotation, 0700 run dir)
  sparrowed-proto   7 passed   (control wire format, oversized/garbage lines rejected)
  sparrowed-agent   5 passed   (docker inspect -> published ports, /proc parsers)
  xtask             2 passed   (lockfile flattening, quoting)
```

### `make guest` (Alpine 3.24.4, linux-virt 6.18.60-r0, Docker Engine 29.9.3 static)

Built with the existing Docker Desktop on this Mac (`CONTAINER=docker`), in 91 s:

```
==> kernel linux-virt=6.18.60-r0 (scratch root; keeps mkinitfs/apk out of the image)
==> kernel 6.18.60-0-virt: Image 26685440 bytes (full 36306944)
==> prune kernel modules
==> modules kept: 267 of 887
==> kernel feature check
check-kernel: OK — all 57 required features present
==> docker engine 29.9.3 (static)
...
file                    raw     download
Image              26685440      8649764
initramfs           1174486      1174526
root.erofs         75698176     59886617
total                           69710907 (66 MiB; target < 80 MB)
```

### Kernel feature check, negative test (`make check-kernel-selftest`)

```
check-kernel: OK — all 57 required features present
check-kernel: MISSING CONFIG_VIRTIO_VSOCKETS (value: not set)
check-kernel: FAIL — 1 required feature(s) missing, 56 present
check-kernel correctly rejected a kernel without vsock
```

### Findings that changed the design (recorded in ARCHITECTURE.md)

1. Alpine's aarch64 `vmlinuz-virt` is an **EFI zboot** image; VZ refuses it
   ("Internal Virtualization error"). The build extracts the raw `Image`
   from the zboot payload and checks the `ARMd` magic.
2. `linux-virt` depends on `mkinitfs` → `apk-tools`, so installing it in the
   root image would ship apk. The kernel is installed into a scratch root
   instead and only the pruned module tree is copied.
3. The data-disk/virtiofs design needs mount points at arbitrary absolute
   paths on a read-only image, so the tmpfs overlay covers the whole root
   (still never modifying the EROFS image) rather than only `/etc`.
4. gvproxy exposes its forwarder API *inside* the VM at 192.168.127.1:80;
   M3 must use `-api-token-file`.
