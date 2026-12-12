# printed-docs

Page image in, ALTO 4.4 and illustration descriptions out. This is the pipeline that reads the BNE newspaper collection, written as a recipe graph (`recipe.yaml`) that `archaic-recipes` runs.

```
archaic-recipes check recipes/printed-docs/recipe.yaml --services services.yaml
archaic-recipes run   recipes/printed-docs/recipe.yaml --input <dir of images | BNE parquet shard> --out <dir> --services services.yaml [--usage usage.jsonl] [--only N]
```

Running the recipe needs the environment variable `QWEN_TOKENIZER` set to the Qwen3-VL-8B `tokenizer.json`. Without it every page fails at `read_lines` with "the Qwen tokenizer is needed".

Input is a directory of `.jpg` or `.png` files (page id is the file name without extension) or a parquet shard with the columns `image` (struct with `bytes`), `issue_uuid` and `page`. For a shard the page id is `<theme>__<issue_uuid>__p<NNNN>`, where the theme is the shard name without its `-NNNNN-of-NNNNN` suffix.

Output in `--out`: `<page id>.alto.xml` per page, `descriptions.jsonl` (one record per illustration, in page order) and `summary.json` (pages ok, failed pages with their error, degenerate pages, truncated pages, milliseconds per node). The exit code is 1 when any page failed and 2 on a usage or recipe error.

## Graph

1. `layout` and `pero`: the layout service and the PERO service, both on the page image.
2. `merge` (`alto.merge`) and `v4` (`alto.to_v4`): PERO lines plus layout regions, re-namespaced to ALTO 4.4.
3. `layout_fix` (a Rust transform): relabels, splits gutter-crossing lines and gives orphan lines a block. Its second tier calls the layout service: the `layout` entry of the services file, or `LAYOUT_URL` in the CLI's environment when set (it overrides); with neither, one warning and tier 1 only. The node's `params` override the Python `layout_fix.params` keys (unknown keys are rejected).
4. In the shipped driver's order: `read_lines`, `watermark`, `finalise`, `abbr`, `tables` (Rust transforms); then `describe` (a Rust transform: one description call and one lettering call per `Illustration`, flags by the Spanish grounding filter; its node `params` take `model_revision`, `max_len`, `ctx_cap` and `now`, and the research modes are rejected). `tables` sends the Qwen column-count prior to the `vllm` service; its node `params` take `qwen_prior`, `tight`, `t_min_lines`, `quote_middle_frac`, `edge_quote_conf` and `tm_<name>` overrides of the matrix fit (unknown keys, book templates, the TATR grid, the per-cell read and the polynomial dewarp are rejected). It runs the ditto tagging (`table_comillas.py`) too.
5. `finalise` (after `watermark`): names the text engine in the ALTO header and marks the lines whose text fell back to PERO (`PROCESSINGREFS="proc_pero"`). Its date is the run time in UTC unless the node has `params: {date: ...}`.

`table_pass.py` imports `gipu/sauvola` in a branch the BNE recipe never takes (`TABLE_SAUVOLA`, off by default); that module is not shipped.

`services.example.yaml` maps each service node to a base URL. The `vllm` entry is the OpenAI-compatible model server the Rust transforms call. The model servers (layout and PERO) and `supervise.sh` are in `services/models/`.

## Behaviour on odd pages

- A page whose shorter side is below 32 pixels is degenerate: no service is called, the ALTO has an empty page with the real width and height, and the page is listed under `degenerate_pages`.
- A page the services could only decode tolerantly (truncated file) is processed normally and listed under `truncated_pages`; it is not a failure.
- A page whose service call fails is listed under `pages_failed` with the node and the error. The run continues.

## Differences from the shipped driver

- The truncated flag is read from the PERO response only. The shipped driver also reads the layout response, which carries the same flag for the same image.

## Recorded fixtures

`oracle/record_fixtures.py --passes <pass service URL>` records each pass response per fixture page and the Python final ALTO. `crates/archaic-recipes-cli/tests/e2e_recorded.rs` replays the layout and PERO responses and the model server's recorded calls, runs every transform for real, and compares the final ALTO with the Python's: exactly equal outside table cells, within pinned ceilings (45 cells, 12 px) inside them, and the descriptions with `seconds` and `generated_at` masked. It skips with a message until those files exist.

## Environment of the pass service (legacy, removed in 0.3.0)

No recipe node uses the pass service any more; this section stays until the Python passes are deleted.

`services/pass_service.py` needs `PRINTAIC_ROOT` (data root; `models/hf` and `bne/` under it; the service exits without it). It passes its environment on to the pass scripts and defaults `HOME` to `$PRINTAIC_ROOT/home` and `HF_HOME` to `$PRINTAIC_ROOT/models/hf`.

- `PASS_PYTHON`: the interpreter of the vLLM client venv that runs `read_lines`, `abbr`, `tables` and `describe` (the Rust transforms replace the first three in the recipe; the scripts stay until the live check). `PASS_PORT` (8700) and `PASS_CONCURRENCY` (2 per pass) are optional.
- `VLLM_URL`: the vLLM server. It becomes `SERVICE_URL` for the scripts. Required for `read_lines` (`qwen_lines_svc.py` exits without it), `abbr` and `describe`; without it those passes answer 503.
- Optional knobs, none needed for the recorded run: `ABBR_LANGS`, `ABBR_DUMP`, `ABBR_YIELD_OFF_HOURS`, `ABBR_YIELD_TO` (abbr), `DESC_LANGS`, `PAGES_ONLY`, `DESC_MAX_LEN`, `DESC_MAX_SEQS` (describe), and per-request `params.env` for any of them.

## Live check

Run on 11 Dec 2026 on the GPU host: shard cultura-00045, first 50 pages (year 1876), archaic-recipes d12f1ab, compared with the shipped ALTO of 4 Dec 2026 (`oracle/run_e2e_gpu_host.sh`, `oracle/compare_shipped.py`).

- 50 of 50 pages ok; every bounding box identical; 0 missing and 0 extra lines; mean line CER 0.0002 (limit 0.02).
- TextBlock and TextLine ids differ on 6 of the 50 pages. The cause is traced to PP-DocLayout: on 4 Dec, under GPU load, it answered differently from today for byte-identical images. Today's service is deterministic and gives exactly the regions archaic-recipes used, and layout_fix's synthetic blocks and PERO's region-based id prefixes follow from those regions.
- Conclusion: the recipe reproduces the pipeline when the services give identical answers, as the byte-exact recorded test shows on 12 pages.

Third run, 11 Dec 2026, same shard and pages, with `layout_fix` as the Rust transform (archaic-recipes fcc3967): ids and bounding boxes identical to the run with the Python `layout_fix` on 50 of 50 pages. Text differs only by run-to-run noise of the line reader.

Fourth run, 12 Dec 2026 on the GPU host, the all-Rust recipe (this branch) on 50 pages drawn at random (fixed seed) from three already-processed BNE shards (18 + 22 + 10 pages). It used the same layout, PERO and vLLM services as the shipped Python pipeline, at concurrency 1, and was compared with the shipped Python output using `oracle/compare_shipped.py --subset`.

- 50 of 50 pages ok. 6,360 matched lines, mean line CER 0.0025 (limit 0.02); the remainder is the line reader's run-to-run noise. `description_es` records equal in count, `ungrounded` flags equal (1 of 1).
- Ids: 20 of 50 pages differ only in the watermark block id suffix. The shipped batch runner numbers watermarks across a whole shard (`_wmN`); the recipe numbers them per page (`_wm0`), so a page gets the same ids however it is batched. The other 30 are identical.
- Bounding boxes identical outside table cells on all 50. Table cells differ on 2 pages: 1 px on one; on the other, one row seam is placed differently (worst 41 px).
- The seam page was traced. The difference came from OpenCV 5.0's tie rounding in interpolation: exact ties round to even in its uint8 bilinear and nearest-neighbour warps, where 4.x rounded them up, and the production table pass runs OpenCV 5.0.0.93. The Rust port now follows OpenCV 5.0, and the page is a fixture (`fixtures/bne/live`) whose Rust output matches the shipped output byte for byte.
- Qwen tokenizer parity test: 2 passed.
- Wall time: 12.9 s/page at concurrency 1 beside a running production batch. Not comparable to the batched pipeline's throughput.
