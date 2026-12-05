"""Draw AstraDock release artwork. Run from anywhere with Python and Pillow."""
from pathlib import Path
from math import cos, sin, pi
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / "poc/src/assets"
SCALE = 4
SEGMENTS = [
    ((0, 0), (30, 0)), ((30, 0), (30, 30)), ((30, 30), (30, 60)),
    ((0, 60), (30, 60)), ((0, 30), (0, 60)), ((0, 0), (0, 30)),
    ((0, 30), (30, 30)),
]
DIGITS = ("abcdef", "bc", "abged", "abgcd", "fgbc", "afgcd",
          "afgecd", "abc", "abcdefg", "abfgcd")


def ring(number):
    image = Image.new("L", (360 * SCALE, 360 * SCALE))
    pen = ImageDraw.Draw(image)
    pen.ellipse(tuple(v * SCALE for v in (34, 34, 302, 302)), outline=255, width=8 * SCALE)
    digits = str(number)
    for index, digit in enumerate(digits):
        segments = [SEGMENTS[ord(c) - ord("a")] for c in DIGITS[int(digit)]]
        xs = [x for segment in segments for x, _ in segment]
        offset = 168 + (index - (len(digits) - 1) / 2) * 50 - (min(xs) + max(xs)) / 2
        for segment in segments:
            points = [(round((offset + x) * SCALE), (138 + y) * SCALE) for x, y in segment]
            pen.line(points, fill=255, width=6 * SCALE)
    image.resize((360, 360), Image.Resampling.LANCZOS).save(ASSETS / f"placeholders/p{number}.png")


def brand():
    image = Image.new("RGBA", (1024, 1024))
    pen = ImageDraw.Draw(image)
    for x, y, outer, inner in [(486, 540, 406, 93), (795, 238, 115, 31)]:
        points = []
        for i in range(8):
            angle = i * pi / 4
            radius = inner if i % 2 else outer
            points.append((x + cos(angle) * radius, y + sin(angle) * radius))
        pen.polygon(points, fill="white")
    image.resize((160, 160), Image.Resampling.LANCZOS).save(ASSETS / "brand/astradock-star.png")
    image.resize((256, 256), Image.Resampling.LANCZOS).save(ROOT / "AstraDock.ico",
        sizes=[(v, v) for v in (16, 24, 32, 48, 64, 128, 256)])


if __name__ == "__main__":
    for number in range(1, 18):
        ring(number)
    brand()
