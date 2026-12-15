# PERO page, v2

`POST /page/v2`: body is the image bytes, header `X-Page-Id`. Optional headers: `X-Detail: lines` (drop per-char data) and `X-Logits: true` (add the recognition matrix; default off, so replies without it are unchanged). The reply is JSON, validated by `pero-v2.schema.json`; the Rust types are `archaic_recipes_run::pero`. `/page` (v1: the whole ALTO plus `raw`, `ids`) is unchanged and is read through `PeroPage::from_value`, which converts it.

## Fields

- `version`: 2. Any other number is refused with that number.
- `page`: `id`, `w`, `h`, `format`, `truncated`.
- `engine`: `creator`, `name`, `version` (written to the ALTO `OCRProcessing`), `model`, `processed_at`.
- `print_space`: `x, y, w, h`. The four ALTO margins are derived from it.
- `regions[]`: `id`, `order`, `polygon`, `bbox`, `lines[]`. `bbox` is what the ALTO `TextBlock` carries.
- `lines[]`: `id`, `order`, `baseline` (polyline), `polygon`, `bbox`, `text`, `conf`, `words[]`, `char_conf[]` (one per character of `text`, spaces included), `logits` (opt-in). A line with blank `text` is present with no words; it is not in `ids()` or `raw()` and gets no ALTO `TextLine`.
- `words[]`: `text`, `x, y, w, h`, `wc`, `chars` (per-char confidences, 3 decimals), `x_end`.

## Rules

- Coordinates are integer image pixels already clamped to the image (the service's `_clamp_box`). Rust clamps again only the boxes it derives (margins, `SP`), with the same rule.
- ALTO `BASELINE` is the first baseline point's y, clamped to `[0, h-1]`.
- `wc` formats as the ALTO `WC` does today: a JSON integer writes `WC="1"`, a JSON float writes `WC="1.0"` or `WC="0.83"` (Python `str`). The service must emit the same number kinds as today.
- `x_end` is where the ALTO `SP` after the word starts: the unrounded right edge, rounded, which differs from `x + w` by one pixel about half the time. Absent means `x + w`. The last word of a line has no `SP`.
- The `SP` is `WIDTH 4`, `HEIGHT 0`, `VPOS` the previous word's `y`.
- v1 mapping: `alto` gives regions, lines, words, `print_space`, `engine`; `raw` gives `text`; `ids` gives line ids in `TextLine` order; `W`, `H`, `truncated` map to `page`. v1 has no `conf`, `chars`, `char_conf` or `logits`, and its region polygon is the `TextBlock` rectangle.

## The recognition matrix (opt-in)

With `X-Logits: true` the reply carries `alphabet` (the classes, once; the CTC blank is the last index) and, per line, a `logits` object, so a later step can run CTC forced alignment in Rust (word boxes and confidences for PERO's text or for a corrected text).

`logits`: `frames` (T), `k`, `stride` (crop pixels per frame), `crop_w`, `crop_h`, `transform`, `idx`, `lp`.

- `idx`: base64 of `T * k` u16 little endian, frame-major, each frame's `k` best classes first (the blank is always kept: when it is not in the top k it replaces the k-th). Values index `alphabet`.
- `lp`: base64 of `T * k` u8, `q = min(255, round(-ln(p) * 16))`, `p = exp(-q/16)`, the softmax probability (not renormalised after pruning; the mass outside the top k is `1 - sum p`).
- Frame `t` sits at crop x `(t + 0.5) * stride`. `transform = [a, b, c, d, e, f]` maps crop pixels to page pixels: `X = a*x + b*y + c`, `Y = d*x + e*y + f`; use `y = crop_h / 2` for the line centre.
- Size: 3 bytes per entry, base64 adds a third. A 500-frame line at k = 4 is 6 KB raw (8 KB base64); a page of 100 lines is about 0.6 MB raw, 0.8 MB base64. k = 8 doubles it.

Service side, to confirm when the endpoint is written (the pero-ocr source is not in this repo, so none of this was checked in code): the line OCR engine runs the network on the cropped, height-normalised line and holds the per-frame output before its CTC decoder, and the page OCR step keeps it on the line, so the matrix should be available without a second pass. The frame to crop-x factor is the network's width downsampling (believed 4 on the resized crop) and the crop to page mapping is the line cropper's transform; both are unclear from here, so `stride` and `transform` must be read from the cropper at run time, not assumed.
