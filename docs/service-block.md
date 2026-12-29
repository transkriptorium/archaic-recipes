# How to make a service that is a block

A model that takes a page document and gives a page document back can be a step in any recipe with no code in the engine and none in a recipe pack. This is what such a service has to do, and one small example.

## What goes in

One HTTP `POST` to the path you choose, with the page document as JSON. The recipe says how it arrives, in the service's declaration (a `Contract`, in YAML):

```yaml
upper:
  path: /page
  request: multipart        # or `json`
  inputs: {page: tsdo}      # the page document; more inputs are possible (`spots: tsdo`, `hint: json`)
  outputs: {page: tsdo}
```

- `request: json`: the body is one JSON object keyed by input name, `{"page": {...the document...}}`. The settings of the step come in the header `X-Params`, as JSON.
- `request: multipart`: a form with a part named `params` (the settings, as JSON) first, then one part per input, named as the input, holding the document as JSON text.
- Always: the header `X-Page-Id` names the page the call is for. Use it in your logs.

An input may not be called `params`: that name belongs to the settings, and the check of a recipe refuses it.

## What comes out

A JSON object with one field for each output the declaration lists: `{"page": {...the document...}}`. Anything else in the object is ignored. Status 2xx is an answer; 5xx and network errors are tried again (the step's `retries`); any other status fails the step and its text is shown.

Give back the document you were sent with your result put in it, not a document made again from what your own code understood of it: a page carries tags, texts of other engines, annotations and tables that your model has no use for, and the steps after yours need them. The engine does not change what you send back. Where your code reads and writes the page through a library, take the result out of the library's page and put it into the JSON that came in.

## What is checked

When the answer arrives it must be a JSON object under the output's name, and the reader of the host that runs the recipe must be able to read it as a page document. If not, the step of your service fails, with the service's name and why, and no later step has to find out. The answer has a size limit (64 MiB unpacked unless `max_answer_mib` in the service's entry in `services.yaml` says another), and the page you are sent may be large too.

## An example

A service that puts the text of every line in capitals, as the smallest block there is (Python, `uv run --with fastapi --with uvicorn --with python-multipart upper.py`). It changes only the `text` of the lines, which every page document has (`text_regions`, then `text_lines`, then `text`); a field of your own that the page format does not know is not kept by the next step, so put your result in a field the format has.

```python
import json
from fastapi import FastAPI, Form, Request

app = FastAPI()

@app.get("/health")
def health():
    return {"ok": True}

@app.post("/page")
async def page(request: Request):
    form = await request.form()
    doc = json.loads(form["page"])            # the page document, whole
    for region in doc.get("text_regions", {}).values():
        for line in region.get("text_lines", {}).values():
            line["text"] = line.get("text", "").upper()
    return {"page": doc}                      # the same document, with the text of each line changed

# uvicorn upper:app --port 9100
```

Declare it and use it as a step:

```yaml
# the host's declaration of the service (a `Contract`)
upper: {path: /page, request: multipart, inputs: {page: tsdo}, outputs: {page: tsdo}}
```

```yaml
# services.yaml
upper: http://127.0.0.1:9100
```

```yaml
# in a recipe
nodes:
  - {id: caps, service: upper, inputs: {page: read.page}, outputs: {page: tsdo}}
```

The next step takes `caps.page`. The service runs on its own machine, with its own weights and libraries; the recipe only knows its name and the two ports.
