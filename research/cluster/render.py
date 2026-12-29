"""Render one recorded numeric measurement into the P0824 static raster format."""
import argparse
import json
from pathlib import Path
import struct
import zlib

from PIL import Image, ImageDraw, ImageFont

parser = argparse.ArgumentParser()
parser.add_argument("log", type=Path)
parser.add_argument("--font", default="/Library/Fonts/Arial Unicode.ttf")
parser.add_argument("--example", action="store_true", help="accept only synthetic samples")
parser.add_argument("parameter")
parser.add_argument("output", type=Path)
parser.add_argument("--x", type=int, default=32)
parser.add_argument("--y", type=int, default=24)
args = parser.parse_args()
if args.output.suffix != ".precomp":
    parser.error("output must end with .precomp")
if args.output.exists() or args.output.with_suffix(".png").exists():
    parser.error("choose a new output name")
with args.log.open(encoding="utf-8") as stream:
    for line in stream:
        sample = json.loads(line)
        if sample.get("parameter") == args.parameter and sample.get("status") == "ok" and sample.get("origin") == ("synthetic" if args.example else "vehicle"):
            break
    else:
        parser.error("no matching successful sample for this parameter")
mask = Image.new("L", (500, 248))
draw = ImageDraw.Draw(mask)
for offset, size, text in [(0, 23, sample["label"]), (40, 54, f'{sample["value"]:g} {sample["unit"]}')]:
    font = ImageFont.truetype(args.font, size)
    xy = args.x, args.y + offset
    left, top, right, bottom = draw.textbbox(xy, text, font=font, anchor="lt")
    if min(left, top) < 0 or right > mask.width or bottom > mask.height:
        parser.error("text exceeds image bounds")
    draw.text(xy, text, 255, font=font, anchor="lt")
channel = mask.tobytes()
raster = bytearray(b'\xff' * (4 * len(channel)))
raster[::4] = channel
packet = bytes.fromhex("000100000000") + struct.pack(">HH", *mask.size) + zlib.compress(raster, 9)
args.output.write_bytes(packet)
preview = Image.new("RGB", mask.size, "#12171c")
preview.paste("white", (0, 0, *mask.size), mask)
preview.save(args.output.with_suffix(".png"))
assert zlib.decompress(args.output.read_bytes()[10:]) == raster
print(text, mask.getbbox(), len(packet))
