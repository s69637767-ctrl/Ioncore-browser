#!/usr/bin/env python3
"""Generate the shell chrome font atlas consumed by crates/ioncore/build.rs.

The output is a deterministic little-endian binary:
  magic "ICFA", version u32, width u32, height u32, scale u32,
  line_height u32, ascent u32, glyph_count u32,
  glyph_count records of:
    codepoint u32, x u32, y u32, width u32, height u32,
    bearing_x i32, bearing_y i32, advance u32,
  followed by width * height bytes of alpha coverage.
All glyph metrics are in atlas pixels; `scale` is the supersampling factor
relative to the nominal 14 logical-pixel UI font size.
"""

import argparse
import os
import struct
import sys

from PIL import Image, ImageDraw, ImageFont

MAGIC = b"ICFA"
VERSION = 1
FONT_PIXELS = 28
LOGICAL_SCALE = 2
PADDING = 1


def charset():
    chars = [chr(code) for code in range(0x20, 0x7F)]
    chars += [chr(code) for code in range(0x0410, 0x0450)]
    chars += list("Ёё‹›⟳×★☆+…")
    return sorted(set(chars))


def default_font():
    candidates = [
        os.environ.get("IONCORE_FONT", ""),
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
    ]
    for candidate in candidates:
        if candidate and os.path.isfile(candidate):
            return candidate
    raise SystemExit(
        "DejaVuSans.ttf not found; pass --font or set IONCORE_FONT"
    )


def render(font_path):
    font = ImageFont.truetype(font_path, FONT_PIXELS)
    ascent, descent = font.getmetrics()
    line_height = ascent + descent + PADDING * 2
    records = []
    masks = []
    for ch in charset():
        advance = int(round(font.getlength(ch)))
        canvas_w = max(advance, 1) + PADDING * 2 + FONT_PIXELS
        canvas_h = line_height + PADDING * 2
        canvas = Image.new("L", (canvas_w, canvas_h), 0)
        ImageDraw.Draw(canvas).text(
            (PADDING, PADDING), ch, font=font, fill=255, anchor="la"
        )
        box = canvas.getbbox()
        if box is None:
            records.append((ord(ch), 0, 0, 0, 0, 0, 0, advance))
            masks.append(None)
            continue
        left, top, right, bottom = box
        glyph = canvas.crop(box)
        bearing_x = left - PADDING
        bearing_y = top - PADDING
        records.append(
            (
                ord(ch),
                0,
                0,
                right - left,
                bottom - top,
                bearing_x,
                bearing_y,
                advance,
            )
        )
        masks.append(glyph)

    atlas_width = 512
    x = PADDING
    y = PADDING
    row_height = 0
    placed = []
    for record, glyph in zip(records, masks):
        if glyph is None:
            placed.append(record)
            continue
        codepoint, _, _, width, height, bearing_x, bearing_y, advance = record
        if x + width + PADDING > atlas_width:
            x = PADDING
            y += row_height + PADDING
            row_height = 0
        placed.append(
            (
                codepoint,
                x,
                y,
                width,
                height,
                bearing_x,
                bearing_y,
                advance,
            )
        )
        x += width + PADDING
        row_height = max(row_height, height)
    atlas_height = 1
    while atlas_height < y + row_height + PADDING:
        atlas_height *= 2
    atlas = Image.new("L", (atlas_width, atlas_height), 0)
    for placed_record, glyph in zip(placed, masks):
        if glyph is not None:
            atlas.paste(glyph, (placed_record[1], placed_record[2]))

    header = MAGIC + struct.pack(
        "<7I",
        VERSION,
        atlas_width,
        atlas_height,
        LOGICAL_SCALE,
        line_height,
        ascent + PADDING,
        len(placed),
    )
    body = bytearray(header)
    for record in placed:
        body += struct.pack("<5IiiI", *record)
    body += atlas.tobytes()
    return bytes(body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--font", default=None)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    font_path = args.font or default_font()
    data = render(font_path)
    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "wb") as handle:
        handle.write(data)
    print(f"wrote {args.output} ({len(data)} bytes) from {font_path}")


if __name__ == "__main__":
    sys.exit(main())
