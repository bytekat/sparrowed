# Ideas for later (not in v1 scope)

- Build `erofs-utils` with zstd/lzma: the kernel already supports EROFS zstd
  and lzma, which would shrink `root.erofs` well below the lz4hc size.
- Ship `git` in the guest for BuildKit git contexts (`docker build https://…git`);
  left out of v1 to keep the image small (decision #14: +13.5 MB, about +5 MB
  download). If users ask, add `git` to guest/packages.txt, run the lock-guest
  workflow and delete the stand-in guest/rootfs/usr/bin/git.
- Custom kernel with the needed drivers built in (no initramfs module loading)
  for faster boot; v2 candidate per the kernel table.
- Native nftables firewall backend for dockerd (`"firewall-backend": "nftables"`)
  once the DOCKER-USER chain gap is acceptable.
- A third-party notices file shipped with the app (licenses and NOTICE texts of
  the bundled binaries and their modules), generated from the SBOMs.
- Match Docker Desktop's background monitors by code-signing identity (Team ID)
  instead of executable name, to survive renames (see decision #19).

- **Resync the guest clock on the macOS wake notification.** Today the daemon
  notices a wake on its 5 s tick, so for up to about 5 s after a wake the guest
  clock is behind by the sleep time (899.8 s after a 15 min sleep, measured
  7 Dec 2026). Listening for `NSWorkspaceDidWakeNotification` would resync
  immediately.

- **First start after a long idle.** Back-to-back cold starts take 1.5–2 s, but the first
  start after 24 min stopped took 8 s on 7 Dec 2026 (every boot stage about 5x slower,
  probably the VM's files leaving the page cache). Measure this case in the e2e suite
  (stop, purge the cache or wait, start) and consider reading the guest image ahead
  (`F_RDADVISE`) when the daemon expects a start.

## Deferred from the M7–M12 roadmap (11 Dec 2026)

- **Paid items, when donations allow:** Apple notarization and a Homebrew cask
  ($99/year Apple Developer Program), and the iPhone remote app (same account).
- **Containers on the phone itself (Android):** blocked while Android limits its
  virtualization framework to system apps; revisit if Google opens it, or as a
  developer-mode (adb/Shizuku) experiment outside Play.
- **Corporate certificate trust:** export the Mac keychain's trusted roots into
  the VM, BuildKit and optionally containers, for TLS-intercepting proxies
  (Zscaler-style).
- **A public conformance dashboard:** the moby integration suite, docker/cli and
  Compose e2e run against Sparrowed and other runtimes.
- **Agent sandboxes:** a separate VM per AI-agent session with an egress
  allow-list and phone approval.
- **Local HTTPS domains** for containers (`*.sparrowed.local` with a local CA).
- **Phone push notifications** (FCM for the Play build, UnifiedPush/ntfy for
  F-Droid), after the M12 app ships.
