"""A realistic test PDF: 3 chapters of wrapped Times text, headings, a colour
figure, page numbers, an outline and Info metadata. Standard library only."""
import sys, zlib, random

random.seed(7)
W, H = 612, 792
words = ("the lighthouse keeper kept a careful log of every ship that passed the point "
         "in fog and in fair weather and she wrote down the colour of the sea the hour "
         "of the tide and the names painted on the hulls of boats that came too close "
         "to the rocks below the lamp room where the brass shone").split()

def para(n):
    w = [random.choice(words) for _ in range(n)]
    w[0] = w[0].capitalize()
    return " ".join(w) + "."

def esc(t):
    return t.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")

def wrap(text, size, width):
    lines, line = [], ""
    for word in text.split():
        cand = (line + " " + word).strip()
        if len(cand) * size * 0.46 > width:
            lines.append(line); line = word
        else:
            line = cand
    if line: lines.append(line)
    return lines

pages, outline = [], []
def new_page():
    pages.append([])
    return pages[-1]

chapters = ["The Lamp Room", "Fog Signals", "The Supply Boat"]
for ci, title in enumerate(chapters):
    ops = new_page(); y = H - 160
    outline.append((title, len(pages) - 1, []))
    ops.append(f"BT /F2 26 Tf 72 {y} Td ({esc(f'Chapter {ci+1}')}) Tj ET"); y -= 40
    ops.append(f"BT /F2 20 Tf 72 {y} Td ({esc(title)}) Tj ET"); y -= 50
    for k in range(14):
        if k == 4:
            if y < 300: ops = new_page(); y = H - 72
            ops.append(f"0.20 0.45 0.70 rg 72 {y-150} 468 150 re f")
            ops.append(f"0.95 0.70 0.20 rg 150 {y-120} 90 90 re f")
            ops.append(f"0.85 0.25 0.25 rg 320 {y-110} 160 60 re f")
            ops.append(f"0 g BT /F3 10 Tf 72 {y-168} Td (Figure {ci+1}. The point at dusk, in three colours.) Tj ET")
            y -= 200
            outline[-1][2].append((f"Figure {ci+1}", len(pages) - 1))
        for line in wrap(para(random.randint(40, 90)), 11, 468):
            if y < 90:
                ops = new_page(); y = H - 72
            ops.append(f"0 g BT /F1 11 Tf 72 {y} Td ({esc(line)}) Tj ET"); y -= 15
        y -= 9

objs = []
def add(body):
    objs.append(body); return len(objs)

font1 = add("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>")
font2 = add("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold >>")
font3 = add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique >>")
pages_id = add(None)
page_ids = []
for i, ops in enumerate(pages):
    ops = ops + [f"0.5 g BT /F1 9 Tf {W/2-6} 40 Td ({i+1}) Tj ET"]
    data = zlib.compress("\n".join(ops).encode("latin-1"))
    cid = add(f"<< /Length {len(data)} /Filter /FlateDecode >>\nstream\n".encode("latin-1") + data + b"\nendstream")
    page_ids.append(add(f"<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {W} {H}] "
                        f"/Resources << /Font << /F1 {font1} 0 R /F2 {font2} 0 R /F3 {font3} 0 R >> >> /Contents {cid} 0 R >>"))
objs[pages_id - 1] = f"<< /Type /Pages /Kids [{' '.join(f'{p} 0 R' for p in page_ids)}] /Count {len(page_ids)} >>"

outlines_id = add(None)
items = []
for title, page, kids in outline:
    iid = add(None); items.append((iid, title, page, kids))
first_items = []
for n, (iid, title, page, kids) in enumerate(items):
    kid_ids = [add(None) for _ in kids]
    for k, (kid, (ktitle, kpage)) in enumerate(zip(kid_ids, kids)):
        nxt = f"/Next {kid_ids[k+1]} 0 R " if k + 1 < len(kid_ids) else ""
        objs[kid - 1] = f"<< /Title ({esc(ktitle)}) /Parent {iid} 0 R {nxt}/Dest [{page_ids[kpage]} 0 R /XYZ 0 {H} 0] >>"
    nxt = f"/Next {items[n+1][0]} 0 R " if n + 1 < len(items) else ""
    child = f"/First {kid_ids[0]} 0 R /Last {kid_ids[-1]} 0 R /Count {len(kid_ids)} " if kid_ids else ""
    objs[iid - 1] = f"<< /Title ({esc(title)}) /Parent {outlines_id} 0 R {nxt}{child}/Dest [{page_ids[page]} 0 R /Fit] >>"
objs[outlines_id - 1] = f"<< /Type /Outlines /First {items[0][0]} 0 R /Last {items[-1][0]} 0 R /Count {len(items)} >>"
catalog = add(f"<< /Type /Catalog /Pages {pages_id} 0 R /Outlines {outlines_id} 0 R /PageMode /UseOutlines >>")
info = add("<< /Title (The Keeper's Log) /Author (A. Sample) >>")

out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"); offs = []
for i, body in enumerate(objs, 1):
    offs.append(len(out))
    if isinstance(body, str): body = body.encode("latin-1")
    out += f"{i} 0 obj\n".encode() + body + b"\nendobj\n"
x = len(out)
out += f"xref\n0 {len(objs)+1}\n0000000000 65535 f \n".encode()
out += b"".join(f"{o:010} 00000 n \n".encode() for o in offs)
out += f"trailer\n<< /Size {len(objs)+1} /Root {catalog} 0 R /Info {info} 0 R >>\nstartxref\n{x}\n%%EOF\n".encode()
open(sys.argv[1], "wb").write(out)
print(len(pages), "pages,", len(out), "bytes")
