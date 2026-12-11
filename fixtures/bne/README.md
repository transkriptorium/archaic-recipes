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
