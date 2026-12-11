#!/usr/bin/env python3
"""Import the selected animations from hunmer/aboutme-pets/pets/gpt.

The upstream repository stores every performance as one large WebP sprite
sheet.  This script downloads only the animations the app uses, crops each
640x360 frame to the pet area, scales it for pet's 340x360 canvas, and writes a
small random-access pack that the Rust renderer can decode one frame at a time.

Each output file uses this little-endian layout::

    magic      8 bytes  b"GPTPK001"
    fps        u16
    frames     u16
    width      u16
    height     u16
    table      frames * (u32 offset, u32 length), relative to payload_start
    payload    frames * WebP bytes

Run with the repository checkout, or let it fetch from raw.githubusercontent.com:

    python3 scripts/import_gpt_animations.py
    python3 scripts/import_gpt_animations.py --source-dir /path/to/aboutme-pets/pets/gpt

Requires Pillow.  See pet-render/assets/gpt/NOTICE.md for the asset licence.
"""

from __future__ import annotations

import argparse
import io
import json
import struct
import sys
import urllib.parse
import urllib.request
from pathlib import Path

from PIL import Image

MAGIC = b"GPTPK001"
UPSTREAM = "https://raw.githubusercontent.com/hunmer/aboutme-pets/main/pets/gpt"
# Crop the landscape source around the character, including the widest action
# effects (x=120..520 in the 640px source frame), then scale to a size that
# leaves room for the alert bubble and nameplate on pet's 340x360 canvas.
CROP = (120, 0, 520, 360)
SIZE = (280, 252)
# Forgejo's HTTPS reverse proxy rejects uploads over 1 MiB with HTTP 413, so
# keep each pack below that limit.  The quality search only affects the lossy
# WebP compression, not the frame count or animation speed.
MAX_PACK_BYTES = 950_000
QUALITY_STEPS = (85, 80, 75, 70, 65, 60, 55, 50, 45, 40, 35, 30)

ANIMATIONS = {
    "idle": "待机呼吸休闲",
    "sleep": "原地小憩沉眠",
    "feed": "大口吃零食",
    "play": "开心跃动",
    "cuddle": "元气挥手",
    "dance": "可爱宅舞",
    "clean": "晨间刷牙",
    "wake": "超大伸懒腰",
    "grumpy": "傲娇生气",
    "alert": "被吓一跳",
}


def fetch(url: str) -> bytes:
    print(f"fetch {url}", file=sys.stderr)
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read()


def encoded_filename(name: str) -> str:
    """GitHub archive exports CJK names as #Uxxxx escape sequences."""
    return "".join(f"#U{ord(ch):04x}" for ch in name)


def local_sheet(source_dir: Path, source: str) -> bytes:
    path = source_dir / source
    if not path.exists():
        # The archive uses #U escapes, while a normal git checkout uses UTF-8.
        source_path = Path(source)
        path = source_dir / source_path.parent / (
            encoded_filename(source_path.stem) + source_path.suffix
        )
    if not path.exists():
        raise FileNotFoundError(path)
    return path.read_bytes()


def trim_blank_frames(frames: list[Image.Image]) -> list[Image.Image]:
    """Drop transparent padding cells at either end of a source sheet.

    The upstream metadata reports a 120-frame grid for every clip, but several
    of the current sheets only contain 64 real frames and leave the remaining
    cells fully transparent.  Those cells make the pet vanish for seconds when
    a clip loops or holds its last frame, so never encode them into a pack.
    """
    def visible(frame: Image.Image) -> bool:
        return frame.getchannel("A").getbbox() is not None

    first = next((index for index, frame in enumerate(frames) if visible(frame)), None)
    if first is None:
        raise ValueError("animation has no visible frames")
    last = next(
        index
        for index in range(len(frames) - 1, first - 1, -1)
        if visible(frames[index])
    )
    return frames[first : last + 1]


def make_pack(
    sheet: bytes, fps: int, frame_count: int, columns: int, rows: int
) -> bytes:
    image = Image.open(io.BytesIO(sheet)).convert("RGBA")
    frame_width = image.width // columns
    frame_height = image.height // rows
    if frame_width * columns != image.width or frame_height * rows != image.height:
        raise ValueError("sprite sheet size is not a multiple of its grid")

    resized = []
    for index in range(frame_count):
        column, row = divmod(index, columns)
        box = (
            column * frame_width,
            row * frame_height,
            (column + 1) * frame_width,
            (row + 1) * frame_height,
        )
        resized.append(
            image.crop(box).crop(CROP).resize(SIZE, Image.Resampling.LANCZOS)
        )
    resized = trim_blank_frames(resized)
    frame_count = len(resized)

    frames = []
    chosen_quality = QUALITY_STEPS[-1]
    for quality in QUALITY_STEPS:
        frames = []
        for frame in resized:
            output = io.BytesIO()
            frame.save(output, format="WEBP", quality=quality, method=4)
            frames.append(output.getvalue())
        table_size = len(frames) * 8
        total = 16 + table_size + sum(len(frame) for frame in frames)
        if total <= MAX_PACK_BYTES:
            chosen_quality = quality
            break
    else:
        raise ValueError(
            f"animation {frame_count} frames still exceeds {MAX_PACK_BYTES} bytes"
        )

    table_size = len(frames) * 8
    offset = 0
    table = []
    for frame in frames:
        table.append((offset, len(frame)))
        offset += len(frame)

    payload_start = 16 + table_size
    output = bytearray(struct.pack("<8sHHHH", MAGIC, fps, frame_count, *SIZE))
    for frame_offset, frame_length in table:
        output += struct.pack("<II", frame_offset, frame_length)
    for frame in frames:
        output += frame
    assert len(output) == payload_start + offset
    print(
        f"  quality {chosen_quality}, {len(output)} bytes",
        file=sys.stderr,
    )
    return bytes(output)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-dir", type=Path)
    parser.add_argument(
        "--out-dir", type=Path, default=Path("pet-render/assets/gpt")
    )
    args = parser.parse_args()

    if args.source_dir:
        actions = json.loads((args.source_dir / "actions.json").read_text("utf-8"))
        manifest = json.loads((args.source_dir / "manifest.json").read_text("utf-8"))
    else:
        actions = json.loads(fetch(f"{UPSTREAM}/actions.json"))
        manifest = json.loads(fetch(f"{UPSTREAM}/manifest.json"))

    entries = {entry["id"]: entry for entry in actions["animations"]}
    entries.update({entry["id"]: entry for entry in manifest["animations"]})

    args.out_dir.mkdir(parents=True, exist_ok=True)
    total = 0
    for key, animation_id in ANIMATIONS.items():
        entry = entries.get(animation_id)
        if entry is None:
            raise SystemExit(f"animation not found upstream: {animation_id}")
        source = entry["sources"]["webp"]
        if args.source_dir:
            sheet = local_sheet(args.source_dir, source)
        else:
            sheet = fetch(f"{UPSTREAM}/{urllib.parse.quote(source)}")
        spec = entry["spritesheet"]
        pack = make_pack(
            sheet,
            spec["fps"],
            spec["frameCount"],
            spec["columns"],
            spec["rows"],
        )
        path = args.out_dir / f"{key}.petpack"
        path.write_bytes(pack)
        total += len(pack)
        print(f"{path}: {len(pack) / 1e6:.2f} MB", file=sys.stderr)
    print(f"wrote {len(ANIMATIONS)} packs, {total / 1e6:.2f} MB total", file=sys.stderr)


if __name__ == "__main__":
    main()
