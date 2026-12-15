# PERO page, v2

`POST /page/v2`: body is the image bytes, header `X-Page-Id`. Optional headers: `X-Detail: lines` (drop per-char data) and `X-Logits: true` (add the recognition matrix as a binary part; default off, so replies without it are plain JSON, unchanged) and `X-Logits-K` (classes kept per frame, default 3, at most 8). The reply is JSON, validated by `pero-v2.schema.json`; the Rust types are `archaic_recipes_run::pero`. `/page` (v1: the whole ALTO plus `raw`, `ids`) is unchanged and is read through `PeroPage::from_value`, which converts it.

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

With `X-Logits: true` the reply carries `alphabet` (the classes, once) and, per line, a `logits` object, so a later step can run CTC forced alignment in Rust (word boxes and confidences for PERO's text or for a corrected text). Default off: replies without the header are unchanged.

**Wire format.** With `X-Logits: true` the reply is `Content-Type: application/x-pero-v2` instead of JSON: `u32` little endian JSON length, the JSON, then one binary blob. Base64 inside the JSON made the reply 3.5 times the ALTO's on a 50-line page, so the numbers travel as bytes. Without the header the reply is plain JSON with no `logits`. A client reads it with `split_binary` and `Logits::matrix` (`archaic_recipes_run::pero`).

`logits`: `frames` (T), `k`, `fx`, `fy`, `off`, `len`. `off`, `len` locate the line's bytes in the blob (`len` = 3 * T * k): the `idx` array, then the `lp` array.

- `idx`: `T * k` u16 little endian, frame-major, each frame's `k` best classes first (the blank is always kept: when it is not in the top k it replaces the k-th). Values index `alphabet`; the CTC blank is the last index (`len(characters)`): pero-ocr `pytorch_ocr_engine.py:12` ("blank is last class") and `greedy_decode_ctc`, lines 13-33, which decodes class `c` as `chars[c]` and drops the last one.
- `lp`: `T * k` u8, `q = min(255, round(-ln(p) * 16))`, `p = exp(-q/16)`. `p` is the softmax of the dense network output (`run_ocr`, `pytorch_ocr_engine.py:59-74`), taken before PERO's own thresholding (`line_ocr_engine.py:168-171` zeroes probabilities under 1e-4 when `sparse_logits` is true: call `process_lines` with `sparse_logits=False`). The mass outside the top k is not renormalised away: `1 - sum p` is what pruning dropped. The byte saturates at 255, meaning `p <= e^-15.9` (about 1.2e-7); anything less likely reads as that floor.
- `fx`, `fy`: T integers each, the page pixel of frame `t`'s centre on the baseline. The service computes them; Rust never reimplements the cropper. The crop is not a rigid transform: `crop_engine.py:54-100` (`get_crop_inputs`) resamples along arc length of a fitted baseline curve (polynomial or cubic spline), with the vertical axis along the baseline normals, so one affine map cannot describe it. The cropper's sampling map gives the page `(x, y)` of every crop pixel; take the baseline row of it. The line engine pastes the crop into a padded batch at x = 32 (`line_padding_px`, `line_ocr_engine.py:54`, `121-123`) and the network subsamples width by 4 (`net_subsampling`, `pytorch_ocr_engine.py:41`), so padded frame `t` covers input px `[4t, 4t+4)`, crop column `4t + 2 - 32` at its centre, which the service maps back through the cropper to page coordinates.
- The matrix is tight-sliced: only the frames covering `[32, 32 + crop_width)` of the padded input, i.e. `process_lines(..., tight_crop_logits=True)` (`line_ocr_engine.py:151-155`, rows `32//4 .. (32+W)//4`), so no padding frames are sent and frame `t` of the reply is padded frame `t + 8`. Exception: when PERO's greedy reading of the row has a non-blank frame past `(32+W)//4` (a final `.` often does, since PERO reads its text from the whole padded row), the slice runs on to that frame, at most the line's own 8 frames of right padding, and `fx`/`fy` continue along the baseline at the frame spacing for those frames; the v2 word boxes align on the same frames.
- CTC only. The transformer engine (`model_type == "transformer"`, `line_ocr_engine.py:18`, `transformer_ocr_engine.py:14`) gives per-character logits, not per-frame, which cannot be aligned. For such a model the service sends no `logits` on any line and sets the page field `logits_unavailable: "model_type transformer"`.
- Size: about 3 bytes per entry plus about 12 bytes per frame for `fx`, `fy` as JSON. A 500-frame line at k = 3 is 4.5 KB of bytes plus 6 KB of coordinates as JSON.

**In a recipe.** A service node asks for the matrix with `headers: {X-Logits: "true"}` (and `X-Logits-K`). The runner turns the binary reply into one `PeroResult`: the page JSON with the blob base64 under `logits_blob`; `pero::blob` gives the bytes back for `Logits::matrix`.

**Alignment** (`archaic_recipes_run::align`). `viterbi` runs CTC forced alignment of a text on one line's matrix (a class outside a frame's top k, or a character outside `alphabet`, costs the floor `255/16`); `peaks` is pero-ocr's `align_text` and `confidences` its `get_line_confidence`, both with pero's tie-breaking (`tests/align_parity.rs` checks them against pero-ocr 0.7.0 on synthetic matrices; `tests/data/align_parity.py` records them). PERO keeps one peak frame per character, and its word box runs from the first letter's peak to the last letter's, so a word's right edge stops inside its last letter. `spans` gives each character its frames up to the next character instead, splitting the blank runs before and after a word at their midpoint, the letter's share capped at half a mean character (a word before a wide gap). `ink::snap_line` straightens the line along `fx`/`fy` (frame position `f` is straightened column `4f`; frame `t`'s centre is column `4t + 2`, the crop column the service mapped to `fx[t]`) keeping each frame's column only within the line's band (`band[t]`, the polygon's reach above and below the baseline along the normal), and moves each word's edges to its ink: each edge moves at most half a mean character either way (it grows or trims, never more) and never past the middle of the gap to the next word. Components below a speckle area or wider than three mean characters (rules, underlines) are not ink; one lying mostly outside the word that touches the band's edge without reaching the x-height zone (a neighbour line's descender) is not this word's ink, while one mostly inside it (an accented or tall capital, a parenthesis) always is.

## Service notes

- `services/models/pipeline/pero_compact.py` builds the reply from the `PageLayout`; no ALTO, no file, no lxml. Word boxes run the same code as `to_altoxml` (`align_text`, `get_line_confidence`, the 16-pixel-high cropper map), so they are equal to the v1 ALTO's; `tests/test_pero_compact.py` checks that on a synthetic page.
- `baseline` is the two-point line `[[x, by], [x + w, by]]` over the line box, with `by` the ALTO `BASELINE` (the mean y of PERO's baseline, truncated and clamped): the ALTO reads the first point's y, so the curve itself is not sent. The frame coordinates `fx`, `fy` carry the real geometry.
- `region.id` is the ALTO `TextBlock` ID (`block_<id>`). A line whose alignment fails keeps `to_altoxml`'s fallback (equal-width words) with `wc` 0 and `conf` 0; the ALTO writes no `WC` there.
- `alphabet` is the engine's `characters`, whose last entry is the placeholder for the CTC blank: the blank index is `len(alphabet) - 1`.
- The matrix is taken by wrapping the engine's `process_lines` (`DenseTap`): the network runs once, the dense output is kept before PERO's own sparse conversion, so the words are the ones the page gets without the header.
- A word `wc` of 0 with line `conf` 0 can mean the forced alignment failed and the words are equal-width guesses (`to_altoxml`'s fallback); a real confidence of exactly 0 is rare. `x_end` is clamped to `[0, w-1]`, as `_clamp_box` clamps the `SP` position.
- `logits_unavailable` is `"model_type transformer"` (no per-frame logits), `"no line cropper"` (the parser has no cropper to map frames) or `"line/slice count mismatch"` (the lines and the captured matrices disagree, so none is sent). A non-integer `X-Logits-K` is a 400.
- `X-Logits: true` on a transformer model answers `logits_unavailable`; a line whose crop failed gets no `logits`. `X-Logits-K` sets k (default 3, 1 to 8).
- `/health`: `{"ok", "pages", "port", "api": [1, 2], "trim_every"}`. `gc.collect()` and `malloc_trim` run every `PERO_TRIM_EVERY` pages (default 8; 1 is the old every-page) and whenever RSS is over `PERO_RSS_MAX_GB`. `/page/v2` writes no file; `/page` makes its scratch directory on first use.
