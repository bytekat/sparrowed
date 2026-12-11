# Icons

Generated from the Sparrowed logo set in `docs/brand/`:

- `AppIcon.icns`: Finder and Dock icon (16–1024 px): the rust bird
  (`sparrowed_logo_icon.svg`) at 80% on a `#F5F4EE` rounded square on the
  macOS icon grid (824/1024 body). `release/package-app.sh` copies it into
  the bundle and sets `CFBundleIconFile`.
- `icon.png`: the same artwork at 256 px (Tauri window icon).
- `tray.png`: menu-bar template image, 44 px (22 pt @2x), from
  `sparrowed_logo_icon_dark.svg`. macOS uses only its alpha channel, so it
  follows the light/dark menu bar.

To regenerate, render the SVGs with any tool that keeps transparency, then
`iconutil -c icns AppIcon.iconset`.
