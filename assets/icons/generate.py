#!/usr/bin/env python3
"""Regenerate Whim's platform icon assets from whim-1024.png.

The SVG is the editable source. Render it to a 1024x1024 PNG with a transparent
background after changing the artwork, then run this script. Pillow is the only
dependency (``python -m pip install Pillow``).
"""

from __future__ import annotations

import struct
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "whim-1024.png"

# icns type -> pixel size. The second group supplies Retina representations.
ICNS_ENTRIES = [
    (b"icp4", 16),
    (b"icp5", 32),
    (b"icp6", 64),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
]


def resized(source: Image.Image, size: int) -> Image.Image:
    return source.resize((size, size), Image.Resampling.LANCZOS)


def write_pngs(source: Image.Image) -> None:
    resized(source, 512).save(HERE / "whim-512.png", format="PNG", optimize=True)
    resized(source, 256).save(HERE / "whim-256.png", format="PNG", optimize=True)


def write_eframe_rgba(source: Image.Image) -> None:
    rgba = resized(source, 128).tobytes()
    assert len(rgba) == 128 * 128 * 4
    (HERE / "whim-128.rgba").write_bytes(rgba)


def write_windows_ico(source: Image.Image) -> None:
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    frames = [source.resize(size, Image.Resampling.LANCZOS) for size in sizes]
    frames[-1].save(
        HERE / "whim.ico", format="ICO", sizes=sizes, append_images=frames[:-1]
    )


def write_macos_icns(source: Image.Image) -> None:
    payload = bytearray()
    for kind, size in ICNS_ENTRIES:
        tmp = HERE / f".tmp-{kind.decode()}-{size}.png"
        resized(source, size).save(tmp, format="PNG", optimize=True)
        png = tmp.read_bytes()
        tmp.unlink()
        payload += kind + struct.pack(">I", len(png) + 8) + png
    (HERE / "whim.icns").write_bytes(
        b"icns" + struct.pack(">I", len(payload) + 8) + payload
    )


def main() -> None:
    source = Image.open(SOURCE).convert("RGBA")
    if source.size != (1024, 1024):
        raise SystemExit(f"{SOURCE} must be 1024x1024, got {source.size}")
    write_pngs(source)
    write_eframe_rgba(source)
    write_windows_ico(source)
    write_macos_icns(source)
    print("Regenerated PNG, raw RGBA, ICO, and ICNS assets.")


if __name__ == "__main__":
    main()
