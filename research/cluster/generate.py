"""Generate offline raster fixtures using the observed RNS 850 P0824 CombiStyles layout."""

from pathlib import Path
import struct
import zlib

WIDTH, HEIGHT = 500, 248
SCALE = 5
BACKGROUND = bytes.fromhex("00ffffff")
FOREGROUND = bytes.fromhex("ffffffff")
HEADER = bytes.fromhex("000100000000") + struct.pack(">HH", WIDTH, HEIGHT)

GLYPHS = {
    "2": ("111", "001", "111", "100", "111"),
    "3": ("111", "001", "111", "001", "111"),
    "4": ("101", "101", "111", "001", "001"),
}


def render(number: str, x: int, y: int) -> bytes:
    pixels = bytearray(BACKGROUND * (WIDTH * HEIGHT))
    for digit in number:
        for row, pattern in enumerate(GLYPHS[digit]):
            for column, bit in enumerate(pattern):
                if bit == "1":
                    left = x + column * SCALE
                    top = y + row * SCALE
                    for line in range(top, top + SCALE):
                        start = (line * WIDTH + left) * 4
                        pixels[start:start + SCALE * 4] = FOREGROUND * SCALE
        x += 4 * SCALE
    return HEADER + zlib.compress(pixels, level=9)


if __name__ == "__main__":
    directory = Path(__file__).resolve().parent
    for number, x, y in (("42", 32, 24), ("43", 32, 24), ("43", 72, 48)):
        path = directory / f"{number}_x{x}_y{y}.precomp"
        path.write_bytes(render(number, x, y))
