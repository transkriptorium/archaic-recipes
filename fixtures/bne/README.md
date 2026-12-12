# BNE fixtures

Twelve pre-1900 newspaper pages from the Biblioteca Nacional de España, taken from the Hugging Face dataset
`ferjorosa/bne-hemeroteca-ocr-xix`, filtered to `date < 1900-01-01` (public domain, CC BY 4.0). Three issues of
different titles; the mix covers an advert page, a table, a figure and a tiny page. `selection.json` pins the pages
(page id `<theme>__<issue_uuid>__p<NNNN>`) and carries each issue's title (all issues are dated before 1900-01-01 by the recorder filter).

Layout (in `pages/`, `recorded/`, `oracle/`, `shipped/`) is described in `oracle/record_fixtures.py`, which produced it
against the live layout and PERO services. No client data.

Imágenes procedentes de los fondos de la Biblioteca Nacional de España

Model calls (`recorded/<pid>.<pass>.model_calls.json`, `.pieces.json`, and the per-part dumps in `oracle/`) are recorded by
`oracle/record_fixtures.py --models` through `oracle/record_proxy.py`, which logs each request to the model server
(images reduced to size, pixel hash and a 16x16 thumbnail) and its response verbatim.

JPEG decode versus Pillow (`oracle/decode.json`, `oracle/pilvec.py`, `tests/decode_probe.rs`): the `image` crate's decoder
(zune-jpeg 0.5.15) is not bit-exact with Pillow 11.1.0's libjpeg-turbo on these 4:2:0 pages. None of the 12 decoded RGB
hashes match. Measured: at most 4 levels per RGB channel on 2.4% to 4.6% of pixels (mean 0.02 to 0.04), at most 1 level on
luma (about 0.4% of pixels), at most 1 on the 16x16 thumbnails. zune-jpeg, jpeg-decoder 0.3.2 (image 0.24) and `ImageReader`
give the same or larger differences, and the crate has no upsampling or IDCT option. Image comparisons therefore use
`PixelTol::Thumb(2.0)` plus equal size; everything else, including the PIL primitives on shared inputs, stays exact.
The probe test pins these bounds. `oracle/pil_vectors.json` holds the Pillow outputs of the primitives in `pil`.

Tokenizer slice (`tokenizer.min.json`): a decode-only cut of the `tokenizer.json` of Qwen/Qwen3-VL-8B-Instruct (Copyright Alibaba Cloud / Qwen
team, licensed under Apache-2.0, https://huggingface.co/Qwen/Qwen3-VL-8B-Instruct). `oracle/min_tokenizer.py <path to the full tokenizer.json>`
makes it: the BPE vocabulary is cut to the 2,449 token ids the recorded answers use, the merges and added tokens are dropped (the end-of-turn
token becomes an empty vocabulary entry), the byte-level decoder is kept. It decodes those ids to the same pieces as the full tokenizer
(`tests/tokenizer.rs`); encoding with it is meaningless and any other id is an error in `QwenPieces`. The full 11 MB file is not committed.

`live/`: one more page of the same kind (`medicina__abb86aa1-4d64-4c5a-a256-f1c5f380ea27__p0019`, a table page of the same dataset and filter) from a live run of the table pass on the production stack: its JPEG, the tables input ALTO, the ALTO the pass shipped, the recorded column-prior reply
(`.prior.json`) and `.tables.png` (Pillow's decode with everything outside the table frames blacked out). `oracle/live_fixture.py` builds them.
