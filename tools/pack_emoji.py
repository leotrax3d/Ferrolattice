#!/usr/bin/env python3
"""Packs the Twemoji graphics (CC-BY 4.0) used by Ferrolattice into one file.

Usage: tools/pack_emoji.py <twemoji>/assets/72x72 crates/ferrolattice-app/data/emoji.tsv \
           crates/ferrolattice-app/data/emoji.pack [size]

Every emoji of emoji.tsv that has a graphic is scaled to `size` px (default 40),
stored as 8-bit palette PNG and appended to the pack. Layout (little endian):
  b"FLEM", u32 count, count * (u16 key_len, key utf-8, u32 offset, u32 len), payloads.
The key is the emoji with U+FE0F removed; offsets are relative to the payload start.
"""
import io
import struct
import sys

from PIL import Image


def codepoints(emoji, keep_fe0f):
    return "-".join(f"{ord(c):x}" for c in emoji if keep_fe0f or ord(c) != 0xFE0F)


def main():
    src, tsv, out = sys.argv[1:4]
    size = int(sys.argv[4]) if len(sys.argv) > 4 else 40
    entries = {}
    for line in open(tsv, encoding="utf-8"):
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 2:
            continue
        emoji = parts[1]
        key = emoji.replace("️", "")
        if key in entries:
            continue
        for keep in (False, True):
            path = f"{src}/{codepoints(emoji, keep)}.png"
            try:
                img = Image.open(path).convert("RGBA")
            except FileNotFoundError:
                continue
            img = img.resize((size, size), Image.LANCZOS)
            img = img.quantize(colors=64, method=Image.FASTOCTREE, dither=Image.NONE)
            # The quantizer turns opaque colors into alpha 254; make them opaque.
            palette = bytearray(img.getpalette(rawmode="RGBA"))
            for i in range(3, len(palette), 4):
                if palette[i] >= 250:
                    palette[i] = 255
            img.putpalette(bytes(palette), rawmode="RGBA")
            buf = io.BytesIO()
            img.save(buf, "PNG", optimize=True)
            entries[key] = buf.getvalue()
            break
    # Quick reactions and category icons must exist.
    for needed in "👍❤😂😮😢🙏":
        assert needed in entries, needed
    keys = sorted(entries)
    index = b""
    offset = 0
    payload = b""
    for key in keys:
        raw = key.encode()
        data = entries[key]
        index += struct.pack("<H", len(raw)) + raw + struct.pack("<II", offset, len(data))
        payload += data
        offset += len(data)
    with open(out, "wb") as f:
        f.write(b"FLEM" + struct.pack("<I", len(keys)) + index + payload)
    print(len(keys), "emojis,", len(index) + len(payload), "bytes")


main()
