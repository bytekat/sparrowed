# Ideas for later (not in v1 scope)

- Build `erofs-utils` with zstd/lzma: the kernel already supports EROFS zstd
  and lzma, which would shrink `root.erofs` well below the lz4hc size.
- Ship `git` in the guest for BuildKit git contexts (`docker build https://…git`);
  left out of v1 to keep the image small.
- Custom kernel with the needed drivers built in (no initramfs module loading)
  for faster boot; v2 candidate per the kernel table.
- Native nftables firewall backend for dockerd (`"firewall-backend": "nftables"`)
  once the DOCKER-USER chain gap is acceptable.
