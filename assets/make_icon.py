"""Draws the Livre app icon (no dependencies). Writes livre.png (256px) and livre.ico.

Usage: python make_icon.py <out_dir>
Design: warm orange rounded square, an open white book with a soft spine shadow.
"""
import math, struct, sys, zlib, os

def render(size):
    ss = 4  # supersampling for anti-aliasing
    n = size * ss
    px = []
    def rr(x, y, x0, y0, x1, y1, r):  # inside rounded rect?
        cx = min(max(x, x0 + r), x1 - r); cy = min(max(y, y0 + r), y1 - r)
        return (x - cx) ** 2 + (y - cy) ** 2 <= r * r
    for y in range(size):
        row = []
        for x in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(ss):
                for sx in range(ss):
                    u = (x * ss + sx + 0.5) / n  # 0..1
                    v = (y * ss + sy + 0.5) / n
                    if not rr(u, v, 0.03, 0.03, 0.97, 0.97, 0.22):
                        continue
                    # background gradient
                    t = v
                    col = (243 - 20 * t, 154 - 50 * t, 60 - 35 * t)
                    # open book: two pages bending down toward the spine
                    du = abs(u - 0.5)
                    top = 0.30 + 0.06 * (1 - du / 0.30) ** 2      # pages dip at the spine
                    bot = 0.72 + 0.05 * (1 - du / 0.30) ** 2
                    if du <= 0.30 and top <= v <= bot and du >= 0.012:
                        shade = 0.86 + 0.14 * min(1.0, du / 0.12)  # shadow near spine
                        col = (255 * shade, 250 * shade, 240 * shade)
                        # text lines on pages
                        line_v = (v - top) / (bot - top)
                        if 0.18 < line_v < 0.82 and 0.06 < du < 0.24:
                            k = (line_v - 0.18) / 0.64 * 5
                            if (k % 1.0) < 0.28:
                                col = (225 * shade, 205 * shade, 180 * shade)
                    # page edge under the book
                    elif du <= 0.31 and bot < v <= bot + 0.025:
                        col = (200, 110, 40)
                    acc[0] += col[0]; acc[1] += col[1]; acc[2] += col[2]; acc[3] += 255
            k = ss * ss
            a = acc[3] / k
            if a:
                row.append((int(acc[0] / (acc[3] / 255)), int(acc[1] / (acc[3] / 255)), int(acc[2] / (acc[3] / 255)), int(a)))
            else:
                row.append((0, 0, 0, 0))
        px.append(row)
    return px

def png(px):
    h = len(px); w = len(px[0])
    raw = b"".join(b"\x00" + bytes(c for p in row for c in p) for row in px)
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

def ico(images):  # list of (size, png_bytes); PNG-in-ICO (Vista+)
    head = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""; data = b""
    for size, blob in images:
        s = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", s, s, 0, 0, 1, 32, len(blob), offset + len(data))
        data += blob
    return head + entries + data

out = sys.argv[1]
sizes = [256, 64, 48, 32, 24, 16]
images = [(s, png(render(s))) for s in sizes]
open(os.path.join(out, "livre.png"), "wb").write(images[0][1])
open(os.path.join(out, "livre.ico"), "wb").write(ico(images))
print("wrote", [s for s, _ in images])
