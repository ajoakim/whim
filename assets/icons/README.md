# Whim icons

`whim.svg` is the editable 512×512 source artwork. The other files in this
directory are generated from it:

| File | Consumer |
|---|---|
| `whim-128.rgba` | Raw RGBA for `egui::IconData` in `src/icon.rs` (window/taskbar icon) |
| `whim.ico` | Windows executable resource, embedded by `build.rs` |
| `whim.icns` | macOS `Whim.app` bundle, copied by `cargo xtask bundle-macos` |
| `whim-512.png`, `whim-256.png` | Linux desktop launcher icon and general-purpose artwork |
| `whim-1024.png` | Canonical rendered raster used to derive the sizes above |

## Regenerate

Render `render.html` at 1024×1024 with a transparent background. For example,
with Chrome/Chromium:

```sh
chrome --headless=new --disable-gpu --hide-scrollbars \
  --default-background-color=00000000 --force-device-scale-factor=1 \
  --window-size=1024,1024 --screenshot=assets/icons/whim-1024.png \
  "file://$PWD/assets/icons/render.html"
```

Then regenerate the derived assets (requires Pillow):

```sh
python assets/icons/generate.py
```

The script writes the 512/256 PNGs, the 128 px raw RGBA used by the app, the
multi-size Windows ICO, and the PNG-backed macOS ICNS. It checks that the input
raster is 1024×1024.

## Linux launcher

Wayland does not support per-window icons. Install the desktop entry and an icon
in the user's hicolor theme so launchers and docks can resolve `Icon=whim`:

```sh
install -Dm644 assets/whim.desktop ~/.local/share/applications/whim.desktop
install -Dm644 assets/icons/whim-256.png \
  ~/.local/share/icons/hicolor/256x256/apps/whim.png
install -Dm644 assets/icons/whim-512.png \
  ~/.local/share/icons/hicolor/512x512/apps/whim.png
update-desktop-database ~/.local/share/applications 2>/dev/null || true
gtk-update-icon-cache -f -t ~/.local/share/icons/hicolor 2>/dev/null || true
```

`StartupWMClass=whim` covers X11; the app also sets its Wayland `app_id` to
`whim` in `src/main.rs`.
