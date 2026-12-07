#!/usr/bin/env python3
"""Render a truecolor ANSI frame (from `rpai-render --example dump`) to PNG for inspection."""
import re, sys
from PIL import Image, ImageDraw, ImageFont

src, out = sys.argv[1], sys.argv[2]
font_path = "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-Regular.ttf"
size = 14
font = ImageFont.truetype(font_path, size)
cw = int(font.getlength("M")); ch = size + 4
lines = open(src, encoding="utf-8").read().split("\n")
lines = [l for l in lines if l]
cols = 0
rows = []
tok = re.compile(r"\x1b\[(38|48);2;(\d+);(\d+);(\d+)m|\x1b\[0m|(.)")
for l in lines:
    fg = (200, 200, 200); bg = (4, 6, 10); row = []
    for m in tok.finditer(l):
        if m.group(1) == "38": fg = tuple(map(int, m.group(2, 3, 4)))
        elif m.group(1) == "48": bg = tuple(map(int, m.group(2, 3, 4)))
        elif m.group(5): row.append((m.group(5), fg, bg))
    rows.append(row); cols = max(cols, len(row))
img = Image.new("RGB", (cols * cw, len(rows) * ch), (4, 6, 10))
d = ImageDraw.Draw(img)
for y, row in enumerate(rows):
    for x, (c, fg, bg) in enumerate(row):
        if c != " ": d.text((x * cw, y * ch), c, font=font, fill=fg)
img.save(out)
