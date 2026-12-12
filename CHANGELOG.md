# Changelog

## Unreleased

`describe` is a Rust transform (describe_shard.py for one page, prompt `illus-desc-v1`, with `grounding.py` and `grounding2.py` as `describe_grounding`), needing the `vllm` service; the `describe` entry of `services.example.yaml` is gone, which leaves `layout`, `pero` and `vllm`. Parity: every record of the 12 fixture pages equals the recording but `seconds` and `generated_at`, the requests match the recorded ones (images within the decode tolerance), the ALTO is passed through, and the grounding functions and the hand-made pages (caption pairing, lettering cleaning, the page-text cap, a downscaled crop, a page without illustrations) equal the real Python (`oracle/describe_vectors.py`, `oracle/describe_cases.py`). Params: `model_revision` (the HF snapshot the records name), `max_len` (`DESC_MAX_LEN`), `ctx_cap`, `now`; `zones`, `desc_wc`, `rescore`, `reflag`, `desc_langs` and any other key are rejected, and the `ZONES`, `DESC_*`, `PAGES_ONLY`, `REFLAG` and `RESCORE` process environment variables are ignored. The title of the prompt is the theme of the page id and its date is empty, as in the Python's image-directory mode. The keys of each `descriptions.jsonl` record are written in alphabetical order, as the old `pass_service` path did. `descriptions_stats.json` is not written (the transform returns the stats to its caller). The Python pass stays in the tree until the live check.

`tables` is a Rust transform (table_pass.py with the matrix grid and `TABLE_TEXT=line`, then table_comillas.py), needing the `vllm` service for the Qwen column-count prior; the `tables` entry of `services.example.yaml` is gone. Every table block becomes `table_cell` blocks holding the page's own Strings. Parity (target OpenCV 5.0.0.93, the production stack; see `oracle/tables_cases.py` for the versions): on Pillow's pixels the ALTO and stats are byte-equal to the original recording (`recorded/<pid>.pass.tables.json`) on all 12 pages, to a local run of the Python passes (`fixtures/bne/oracle/<pid>.tables.reproducible.*`), and to the ALTO a live run shipped for one more page (`fixtures/bne/live`). Known limit: with this stack's own JPEG decode, 11 of 508 cells of p0016 move against the recording (box numbers by a few px, a handful of seam points by up to 4 px); words, ids, counts and stats stay equal. Not ported and rejected as params: book templates, `ENTRY_NUMBERS`, the polynomial dewarp, the TATR grid, `TABLE_TEXT=cell`, `TABLE_PER_LINE`, `TG_*`; a block with a `book_table_` id is an error, and so is a String claimed by two tables. The sidecar files the Python wrote beside the ALTO are not produced. The `TG_*`, `TM_*`, `TABLE_*`, `T_MIN_LINES`, `CELL_FAIL_MAX`, `QUOTE_MIDDLE_FRAC` and `EDGE_QUOTE_CONF` process environment variables are ignored (the node's `params` set them: `tm_<name>` for `TM_<NAME>`). These matrix knobs cannot be set any more because nothing in the recipe path reads them: `ROW_INK_REL`, `DW_DEG_X`, `DW_DEG_Y`, `DW_MAX_LH`, `PANEL_MID`, `PANEL_HEAD_REP`, `ENTRY_BLOB_H`, `FREE_SEPS`, `SLIVER_LH`, `DOUBLE_MAX_PX`, `DW_LINES`, `DW_LINE_MIN_LH` and the `TM_TPL_*` template knobs. A table frame that is empty or larger than the page image fails the page (the Python raises in cv2 on an empty one). The page image is decoded only when a page has a table block (as in the Python, a bad JPEG fails only a page that reads it), and `abbr` likewise only for a page with a candidate line. Paths not ported are a typed `NotPorted` error, never a counted fallback. Reached only by the live check, with no hand-made oracle: `fallback_matrix_error`, `fallback_no_body`, `hyp_dropped` over a real HYP, `cells_proc_pero` and duplicate cell ids. `TATR_URL` is no longer part of this recipe.

Text primitives (difflib `ratio` and opcodes, Unicode category and name) and the Qwen tokenizer in `archaic-recipes-transforms`. The tokenizer uses the `tokenizers` crate with its fancy-regex backend, so the build stays pure Rust (no onig). CI checks the passes with recorded pieces; the QwenPieces / fancy-regex parity run is manual, with QWEN_TOKENIZER set.

`read_lines` is a Rust transform (exact parity with the Python pass on the 12 fixture pages: ALTO, sidecar and stats). It sends one batch of chat requests per page to the `vllm` service and needs the model's `tokenizer.json` (the node's `tokenizer` param or QWEN_TOKENIZER). Its research cells (`LINE_PROMPT` other than `current`, `CROP=band`) are not ported and are rejected. The Pillow-compatible polygon mask now follows Pillow 11.2 and later (the version `services/uv.lock` pins is 12.3.0; the corner joining of 11.1 differs on some polygons), and `resize` shrinks very tall images vertically first, as Pillow 12 does.

`abbr` is a Rust transform (exact parity with the Python pass on the 12 fixture pages: ALTO and stats; images matched within the decode tolerance). It sends one batch of chat requests per page to the `vllm` service and needs the model's `tokenizer.json`, like `read_lines`. Not ported, and rejected by `from_json`: the research prompt layouts (`prompt_layout` other than `r5`, block, sysfirst, sysrepeat, dialog, ...), `schema` other than `r5`, `ABBR_LANGS`, the GPU yield knobs and the `abbr_expansions.jsonl` sidecar. The Python pass stays in the tree until the live check.

The grid stage of the table pass (`tables::{cv, prep, geom}` in `archaic-recipes-transforms`; the pass itself is swapped in later): OpenCV's adaptiveThreshold, erode, dilate, open, close, getRotationMatrix2D, warpAffine (nearest), resize (area) and remap (linear, float32) in pure Rust, bit-identical to OpenCV 5.0.0.93 on the vectors of `oracle/cvvec.py`. The float Gaussian blur under adaptiveThreshold follows the x86-64 wheel's AVX2 and FMA3 code, including the contraction pattern of its scalar tails. Not ported: `_rule_slant` (HoughLinesP, only with a Gipuzkoa book template).

The matrix stage of the table pass (`tables::{fit, dewarp}`): the straight-line matrix fit of a table frame (ruled lattice, rule and whitespace columns with Qwen's count as a prior, rows and groups, key columns, header phrases and spans, minimum-ink seams and rule snapping), the panel split (facing pages, two-column indexes) and the chain or drift dewarp with the grid mapped back. Cells and every key of the `info` dict equal the Python's on the nine tables of the fixture page and on synthetic crops that reach the other branches. Adds the uint8 bilinear `warpAffine` and `remap` (bit-identical to OpenCV 5.0.0.93 on the vectors). Not ported: the Gipuzkoa book-template branches (`ENTRY_NUMBERS`, `BOOK`, `WBOX_INK` are errors) and the polynomial dewarp (`DW_MODE` other than `chain` or `drift`).

Known limits of the matrix stage: the target is OpenCV 5.0.0.93 (Python 3.12, numpy 2.3.5, OpenBLAS), the stack the production table pass runs on; its uint8 bilinear and nearest warps and its float32 remap are float kernels with exact ties rounded to even, which the Rust follows (4.x is not supported). The Rust is deterministic on any CPU; the vector kernels' scalar tails are matched to the AVX2 build (16 pixels per step), so a wider CPU dispatch may move a tail pixel by one grey level. On Pillow's pixels the Rust tables output is byte-equal to the recorded Python output on the 12 fixture pages and on a live page (`fixtures/bne/live`). Connected-component label order is pinned against `cv2.connectedComponentsWithStats` by vectors. New large fixtures should store a hash plus a small sample, or a generator, rather than the full data.

## 0.2.0

Renamed from quadruple to archaic-recipes. Behaviour, recipes and output are unchanged. The licence changes.

Licence: from 0.2.0 the project is under the PolyForm Noncommercial License 1.0.0 (free for non-commercial use; commercial use needs a licence from Transkriptorium). Versions up to 0.1.0 were released under FSL-1.1-Apache-2.0 and keep that licence.

| Old | New |
|---|---|
| quadruple-core | archaic-recipes-core |
| quadruple-run | archaic-recipes-run |
| quadruple-transforms | archaic-recipes-transforms |
| quadruple-cli | archaic-recipes-cli |
| `quadruple` (binary) | `archaic-recipes` |

Rust paths change from `quadruple_*` to `archaic_recipes_*`. The command is now `archaic-recipes run|check`.

## 0.1.0

First release.

### quadruple-core

- Recipe graph: parsing, validation, node and service types.

### quadruple-run

- The runner: executes a recipe per page, calls services over HTTP, reports usage through `UsageSink`, writes `summary.json`.

### quadruple-transforms

- `alto_merge`: PERO lines plus layout regions.
- `alto_to_v4`: re-namespace to ALTO 4.4 (schema-checked).
- `finalise`: text engine in the header, PERO fallback marks.
- `layout_fix`: relabel, gutter split, orphan lines; tier 2 calls the layout service.

### quadruple-cli

- `quadruple check` and `quadruple run` (image directory or BNE parquet shard).

### Services and recipe

- `services/pass_service.py`: HTTP wrapper for the Python passes.
- `recipes/printed-docs`: recipe, `services.example.yaml`, README with the live check.
- Fixtures: twelve pre-1900 BNE pages. Imágenes procedentes de los fondos de la Biblioteca Nacional de España, CC BY 4.0.

### Known limits

- `abbr` ignores the `ABBR_*` process environment variables the Python pass read (`ABBR_MIN_WC`, `ABBR_PROMPT_LAYOUT`, ...); behaviour is set only by the node's params, and unknown or unported params are rejected.
- `read_lines`, `abbr`, `tables`, `watermark` and `describe` are Rust transforms; only `layout` and `pero` are services of their own.
- The Rust tier-2 layout call sends its crops as 4:4:4 JPEG, where the Python pass (PIL) sends 4:2:0; on the 50-page live check this changed no block or line.
- The error types of `quadruple-run` are `String` for now; typed errors are a planned API change.
- The gutter clip in `layout_fix` is a shortcut: ring start and winding may differ from shapely, and invalid polygons are not repaired as buffer(0) does. None of the 12 fixture pages splits a line.
