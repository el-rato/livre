"""Sample books for click-testing: EPUBs with and without PNG covers, and a stub PDF.
Usage: python tools/make_samples.py <outdir>. Standard library only."""
import sys, zipfile, zlib, struct, os
out = sys.argv[1]

def png(w, h, top, bottom):
    rows = b""
    for y in range(h):
        t = y / (h - 1)
        c = bytes(int(top[i] + (bottom[i] - top[i]) * t) for i in range(3))
        # light band in the middle third, like a title block
        band = h // 3 <= y <= h // 3 + h // 8
        row = (bytes((245, 238, 220)) * (w // 8) + c * (w - 2 * (w // 8)) + bytes((245, 238, 220)) * (w // 8)) if band else c * w
        rows += b"\x00" + row
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")

def epub(name, title, author, cover=None, w=400, h=600):
    path = os.path.join(out, name)
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>')
        item = '<item id="cov" href="images/cover.png" media-type="image/png" properties="cover-image"/>' if cover else ""
        z.writestr("OEBPS/content.opf", f'<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator><dc:language>en</dc:language></metadata><manifest>{item}<item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>')
        z.writestr("OEBPS/ch1.xhtml", f"<html xmlns='http://www.w3.org/1999/xhtml'><body><h1>{title}</h1><p>Sample text.</p></body></html>")
        if cover:
            z.writestr("OEBPS/images/cover.png", png(w, h, *cover))

epub("pride.epub", "Pride and Prejudice", "Jane Austen", ((122, 46, 58), (60, 20, 30)))
epub("moby.epub", "Moby-Dick", "Herman Melville", ((30, 70, 110), (10, 25, 45)))
epub("frankenstein.epub", "Frankenstein", "Mary Shelley", ((40, 40, 40), (90, 110, 80)), 400, 560)
epub("odyssey.epub", "The Odyssey", "Homer", ((190, 140, 60), (120, 70, 30)), 420, 640)
epub("walden.epub", "Walden", "Henry David Thoreau")
epub("alice.epub", "Alice's Adventures in Wonderland", "Lewis Carroll")
epub("meditations.epub", "Meditations", "Marcus Aurelius", ((70, 60, 90), (30, 25, 40)))

pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n"
open(os.path.join(out, "rust_programming_notes.pdf"), "wb").write(pdf)
print("ok", len(os.listdir(out)))
