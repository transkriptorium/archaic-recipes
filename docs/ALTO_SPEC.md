# BNE ALTO: PERO + PP-DocLayout_plus-L (from shard ciencias-00003 onward)

Producer: `run_bne3.py` (pero_eu_cz_print_newspapers_2022-09-26 + PP-DocLayout_plus-L layout model only, no PP-OCR).
File name unchanged: `<theme>/<theme>__<issue_uuid>__pNNNN.alto.xml` inside `bne-<theme>-NNNNN.alto.tar.gz`, plus `<theme>.rows.tsv`,
`<theme>.failures.tsv`, `<theme>.summary.json`.

## Format
* **ALTO v4.4**, namespace `http://www.loc.gov/standards/alto/ns-v4#`, `xsi:schemaLocation` = alto-4-4.xsd.
  (Earlier shards were ns-v2; v2.1 does not allow `<Shape>` inside `<TextLine>`, v4.4 does.)
* Validates against alto-4-4.xsd except for one deliberate extension: `TYPE` on `<TextBlock>` (see below).
  The same label is also given in a schema-valid form via `TAGREFS` → `<LayoutTag>`.
* All coordinates are image pixels, clamped to the image (no negatives / wrapped values).

## Lines (unchanged PERO content)
* `<TextLine ID="rNNN-lNNN">`: PERO's own line id (same as its PAGE XML), `HPOS/VPOS/WIDTH/HEIGHT`, `BASELINE`,
  `<Shape><Polygon POINTS="x,y x,y …"/></Shape>` = PERO's real line polygon (≥ 4 points), then PERO's `String`/`SP` with `WC`.
* PERO's text, polygons and baselines are unchanged; no line is ever dropped.

## Blocks
* **Reading order = PERO's.** TextBlocks appear in the order of their first PERO line; lines inside a block keep PERO order.
* **One `<TextBlock>` per PP-DocLayout box that receives lines**, `TYPE="<class>"` verbatim:
  `doc_title, paragraph_title, text, header, footer, number, figure_title, table, footnote, aside_text, abstract, content,
  reference, reference_content, formula, formula_number, algorithm`. ID `block_dlN`. `<Shape><Polygon>` = the layout box.
  `TAGREFS="LT_<class> DLS_<n>"`.
* Each PERO line goes to the box its **line polygon overlaps most (by area)**; image/chart boxes never take lines.
* Lines in no box stay in their **original PERO TextBlock** (ID `block_rNNN`), **no TYPE**.
* **Tables**: `TextBlock TYPE="table"` (not ComposedBlock), lines inside as normal TextLines.
* **Stamps**: a line whose case/accent-folded text fuzzy-matches "biblioteca nacional de espana" (rapidfuzz ratio ≥ 80)
  gets its own `TextBlock TYPE="stamp"`; PP-DocLayout `seal` boxes are `TextBlock TYPE="stamp"`.
* Layout boxes of text classes that receive **no** PERO line are written after the others as **empty** `<TextBlock TYPE="<class>">`
  (ID `DL_…`), so a region PERO missed (e.g. a masthead) is not lost. They contain no TextLine.

## Non-text regions
* `image`, `chart` → `<Illustration ID="DL_<idx>_<class>_<x0>_<y0>_<x1>_<y1>" TYPE="<class>" HPOS VPOS WIDTH HEIGHT TAGREFS="LT_<class> DLS_<n>">`
  with `<Shape><Polygon>` = box. The ID is **explicit and stable**: index in PP-DocLayout order + class + bbox rounded to 10 px
  (the illustration-description sidecar joins on it).

## Tags (in `<Tags>`, before `<Layout>`)
* `<LayoutTag ID="LT_<class>" TYPE="pp_doclayout_plus_l" LABEL="<class>"/>` for every class used on the page.
* `<OtherTag ID="DLS_<n>" TYPE="pp_doclayout_score" LABEL="score" DESCRIPTION="0.8731"/>` per layout region (detector score).

## Label set
PP-DocLayout_plus-L classes: paragraph_title, image, text, number, abstract, content, figure_title, formula, table, reference,
doc_title, footnote, header, algorithm, footer, seal(→stamp), chart, formula_number, aside_text, reference_content; plus `stamp`.
