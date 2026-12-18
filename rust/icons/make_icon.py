"""Генерує icons/icon.ico та icons/icon.png (логотип Unwired) без сторонніх бібліотек.

python icons/make_icon.py   (запускати з теки rust/)
Малюнок: майже чорний скруглений квадрат і світла «U» з ніжками — той самий знак, що
в шапці вікна (ui/app/index.html) і в docs/images/logo.svg.
"""
import struct
import zlib
from pathlib import Path

INK = (0x0F, 0x0F, 0x0E)
RULE = (0x2A, 0x29, 0x26)
PAPER = (0xEE, 0xEA, 0xE2)


def mark(mx: float, my: float, w: float) -> bool:
    """Знак у координатах SVG 18×18: штрихи товщиною 2w, кінці «butt», як у SVG."""
    if 3 <= my <= 9.5 and (abs(mx - 4) <= w or abs(mx - 14) <= w):  # стійки «U»
        return True
    if my >= 9.5 and abs(((mx - 9) ** 2 + (my - 9.5) ** 2) ** 0.5 - 5) <= w:  # дно «U»
        return True
    return abs(my - 15.5) <= w and (1 <= mx <= 6 or 12 <= mx <= 17)  # ніжки


def render(n: int) -> bytes:
    ss = 4  # згладжування: 4×4 вибірки на піксель
    # на 16–32 px знак більший у квадраті й штрих товщий, щоб у треї не розсипався
    small = n <= 32
    w = 1.25 if small else 1.1
    k3 = 4.1 if small else 3.0
    out = bytearray()
    for y in range(n):
        out.append(0)  # PNG: фільтр рядка «none»
        for x in range(n):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(ss):
                for sx in range(ss):
                    fx = (x + (sx + 0.5) / ss) / n * 96
                    fy = (y + (sy + 0.5) / ss) / n * 96
                    r = 16.0 if small else 21.0
                    cx = min(max(fx, r), 96 - r)
                    cy = min(max(fy, r), 96 - r)
                    d = ((fx - cx) ** 2 + (fy - cy) ** 2) ** 0.5
                    if d > r:
                        continue
                    # як у logo.svg: translate(48 48) scale(3) translate(-9 -9.6); дрібні — scale(4.1)
                    c = PAPER if mark((fx - 48) / k3 + 9, (fy - 48) / k3 + 9.6, w) else (RULE if r - d < 96 / n else INK)
                    acc[0] += c[0]
                    acc[1] += c[1]
                    acc[2] += c[2]
                    acc[3] += 255
            a = acc[3] / (ss * ss)
            if a > 0:
                out += bytes([int(acc[0] / (acc[3] / 255)), int(acc[1] / (acc[3] / 255)), int(acc[2] / (acc[3] / 255)), int(a)])
            else:
                out += b"\0\0\0\0"
    return bytes(out)


def png(n: int) -> bytes:
    def chunk(t: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + t + data + struct.pack(">I", zlib.crc32(t + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(render(n), 9)) + chunk(b"IEND", b"")


here = Path(__file__).parent
sizes = [16, 24, 32, 48, 64, 256]
images = [png(n) for n in sizes]
ico = struct.pack("<HHH", 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
for n, data in zip(sizes, images):
    ico += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
for data in images:
    ico += data
(here / "icon.ico").write_bytes(ico)
(here / "icon.png").write_bytes(images[-1])
print("icon.ico:", len(ico), "bytes")
