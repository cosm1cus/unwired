"""Генерує icons/icon.ico та icons/icon.png (логотип DS5 Bridge) без сторонніх бібліотек.

python icons/make_icon.py   (запускати з теки rust/)
Малюнок: синій скруглений квадрат, біле кільце й крапка (як іконка у вікні).
"""
import struct
import zlib
from pathlib import Path


def render(n: int) -> bytes:
    ss = 4  # згладжування: 4×4 вибірки на піксель
    out = bytearray()
    for y in range(n):
        out.append(0)  # PNG: фільтр рядка «none»
        for x in range(n):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(ss):
                for sx in range(ss):
                    fx = (x + (sx + 0.5) / ss) / n * 64
                    fy = (y + (sy + 0.5) / ss) / n * 64
                    r = 14.0
                    cx = min(max(fx, r), 64 - r)
                    cy = min(max(fy, r), 64 - r)
                    if (fx - cx) ** 2 + (fy - cy) ** 2 > r * r:
                        continue
                    d = ((fx - 32) ** 2 + (fy - 32) ** 2) ** 0.5
                    ring = abs(d - 17) < 3.2
                    dot = ((fx - 36) ** 2 + (fy - 28) ** 2) ** 0.5 < 7
                    # вертикальний градієнт фону
                    t = fy / 64
                    bg = (int(0x5B + (0x2A - 0x5B) * t), int(0x93 + (0x5C - 0x93) * t), 0xFF)
                    c = (255, 255, 255) if ring or dot else bg
                    acc[0] += c[0]
                    acc[1] += c[1]
                    acc[2] += c[2]
                    acc[3] += 255
            k = ss * ss
            a = acc[3] / k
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
