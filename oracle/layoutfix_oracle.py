"""layout_fix run part by part, for the oracle dumps. Mirrors layout_fix.fix_page_file step for step (relabel, gutter split, orphans, cleanup),
serialising the tree after each part. `layout` may be None (tier 1) or a callable crop -> regions."""
import collections, io, os, sys

PARTS = ['relabel', 'gutter', 'orphans', 'cleanup']


def run_parts(src, alto_path, image, layout=None):
    """-> (final_bytes, stats, halves, {part: bytes}); `src` holds layout_fix.py and layout_cleanup.py."""
    sys.path.insert(0, src)
    import layout_fix as LF, layout_cleanup as LC
    from lxml import etree as ET
    P = LF.params(); tree = ET.parse(alto_path); root = tree.getroot()
    pg = next(e for e in root.iter() if LF.qn(e) == 'Page'); W, H = float(pg.get('WIDTH')), float(pg.get('HEIGHT'))
    dumps = {}
    def dump(part):
        b = io.BytesIO(); tree.write(b, encoding='utf-8', xml_declaration=True); dumps[part] = b.getvalue()
    rc = LF.relabel_content(root, P); dump('relabel')
    s, halves = LF.split_gutter_lines(root, W, H, P, image=image); dump('gutter')
    o = LF.fix_orphans(root, W, H, P, image=image, layout=layout); dump('orphans')
    cl = LC.cleanup(root, W, H, image=image); dump('cleanup')
    out = collections.Counter({k: v for k, v in list(s.items()) + list(o.items()) + list(rc.items()) + list(cl.items()) if isinstance(v, int)})
    out['content_relabelled'] += 0
    for k, v in o.get('tier2_labels', {}).items(): out[f'tier2_label:{k}'] += v
    out['pages'] += 1; out['pages_with_orphans'] += o.get('orphan_lines', 0) > 0
    return dumps['cleanup'], dict(out), [h.get('ID') for h in halves], dumps


def load_image(path):
    from PIL import Image
    return Image.open(path).convert('RGB')  # as pass_service.run_pass


class RecImage:
    """Wraps the page image: `crop(box)` remembers the box, so a layout wrapper can record where its crop came from."""
    def __init__(self, im): self.im, self.box = im, None
    def crop(self, box): self.box = tuple(int(v) for v in box); return self.im.crop(box)
    def __getattr__(self, k): return getattr(self.im, k)


def recording(im, layout):
    """-> (image, layout wrapper, calls). Each call: {box, size, regions} (or {box, size, error, regions: []}), in call order."""
    calls = []; rim = RecImage(im)
    def call(crop):
        c = dict(box=list(rim.box), size=list(crop.size))
        try: c['regions'] = layout(crop)
        except Exception as e:
            c.update(error=str(e), regions=[]); calls.append(c); raise
        calls.append(c); return c['regions']
    return rim, call, calls
