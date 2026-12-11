#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow", "lxml", "numpy", "shapely"]
# ///
"""A synthetic two-column page whose one line crosses the gutter: the 12 fixture pages never split a line, so this is the only gutter-split oracle.
  uv run oracle/record_layoutfix_gutter.py   -> crates/archaic-recipes-transforms/tests/data/gutter.{in.alto.xml,jpg,out.alto.xml,stats.json}"""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from PIL import Image, ImageDraw
from layoutfix_oracle import run_parts, load_image
D = 'crates/archaic-recipes-transforms/tests/data'

def line(i, x0, x1, y, words):
    ss = ''.join(f'<String CONTENT="{t}" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="20" WC="0.9"/>' for t, x, w in words)
    return f'<TextLine ID="l{i}" HPOS="{x0}" VPOS="{y}" WIDTH="{x1-x0}" HEIGHT="20"><Shape><Polygon POINTS="{x0},{y} {x1},{y} {x1},{y+20} {x0},{y+20}"/></Shape>{ss}</TextLine>'

lines_l = ''.join(line(i, 20, 300, 20 + 30 * i, [('aaaa', 20, 120), ('bbbb', 160, 140)]) for i in range(8) if i != 4)
lines_r = ''.join(line(10 + i, 310, 580, 20 + 30 * i, [('cccc', 310, 120), ('dddd', 450, 130)]) for i in range(8))
cross = line(99, 20, 580, 140, [('left', 20, 120), ('words', 160, 130), ('right', 330, 110), ('words', 460, 120)])
alto = f'''<?xml version="1.0" encoding="UTF-8"?>
<alto xmlns="http://www.loc.gov/standards/alto/ns-v4#"><Description><MeasurementUnit>pixel</MeasurementUnit></Description><Layout><Page ID="p" WIDTH="600" HEIGHT="400"><PrintSpace HPOS="0" VPOS="0" WIDTH="600" HEIGHT="400">
<TextBlock ID="bl" TYPE="text" HPOS="20" VPOS="20" WIDTH="280" HEIGHT="360">{lines_l}{cross}</TextBlock>
<TextBlock ID="br" TYPE="text" HPOS="310" VPOS="20" WIDTH="270" HEIGHT="360">{lines_r}</TextBlock>
</PrintSpace></Page></Layout></alto>'''
im = Image.new('RGB', (600, 400), 'white'); d = ImageDraw.Draw(im)
for y in [20 + 30 * i for i in range(8)]:
    d.rectangle([20, y + 5, 299, y + 15], fill='black'); d.rectangle([311, y + 5, 579, y + 15], fill='black')
im.save(f'{D}/gutter.jpg', quality=100, subsampling=0)
open(f'{D}/gutter.in.alto.xml', 'w').write(alto)
final, stats, halves, _ = run_parts('services/passes/bne', f'{D}/gutter.in.alto.xml', load_image(f'{D}/gutter.jpg'))
open(f'{D}/gutter.out.alto.xml', 'wb').write(final)
json.dump(dict(stats=stats, halves=halves), open(f'{D}/gutter.stats.json', 'w'), indent=1)
print(stats, halves)
