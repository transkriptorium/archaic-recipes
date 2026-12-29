# archaic-recipes

Open recipe runner for document processing. A recipe is a versioned graph of steps (calls to processing services and models, built-in Rust transforms, and later sandboxed WebAssembly plug-ins) that turns page images into structured output such as ALTO 4.4. The runner executes a recipe standalone on your own machines.

This repository is the engine: the recipe model, the runner, the service clients and the CLI. The recipes and the transforms they use live in a private pack available to archAIc customers; to ask for it, write to info@transkriptorium.com. The public example `examples/pero-basic` runs end to end with nothing private. Its transform `pero.to_doc` is a shortcut that passes PERO's own ALTO through unchanged; the example's e2e test proves the engine path (service call, transform, writer, summary), not the pack's recipes.

Status: v0.20.0.

## Install

You need a Rust toolchain (edition 2024).

```
cargo install --git https://github.com/transkriptorium/archaic-recipes archaic-recipes-cli
```

The installed binary runs recipes made of services and the public transforms `pero.to_doc` and `pero.lm` (line text from PERO's matrix with a character LM, `CHAR_LM_DIR`). A host that brings more transforms calls `archaic_recipes_cli::main_with(set)` with its `TransformSet` (`main_from(set, args)` takes the arguments too).

### Services

Recipes call three built-in services, a vLLM server (any model the recipe's transforms expect), PERO and PP-DocLayout, plus any contract service the host declares (below). The PERO and layout servers (`services/models/`) are the only Python in the repository: they wrap models, not passes. `supervise.sh` starts and watches all three. It needs:

- `R`: a data root. Under it: `venvs/vllm` (vLLM; `VLLM_VENV` overrides), `venvs/paddleocr` (layout) and `venvs/pero` (PERO), each with `bin/python`; `logs/`; `home/`; optionally `tools/env.sh`, sourced first (for example to set CUDA paths).
- `VLLM_MODEL`: the model vLLM serves.
- `SERVICES_DIR=services/models/pipeline/services`.
- Model weights: vLLM fetches `VLLM_MODEL` from Hugging Face. PP-DocLayout_plus-L is fetched by PaddleOCR into `$R/models/paddlex` on first start. The PERO model `pero_eu_cz_print_newspapers_2022-09-26` comes from the PERO project (<https://github.com/DCGM/pero-ocr>) and goes in `$R/models/pero/pero_eu_cz_print_newspapers_2022-09-26` (`PERO_ROOT`, default `R`, is the directory above `models/`).
- The venvs: `uv venv $R/venvs/paddleocr && uv pip install -p $R/venvs/paddleocr/bin/python -r services/models/pyproject.toml --extra layout` (the same with `--extra pero` for `venvs/pero`, then pero-ocr from its repository), and vLLM in its own venv.

```
R=/srv/models VLLM_MODEL=<model> SERVICES_DIR=services/models/pipeline/services nohup services/models/supervise.sh &
```

Ports and vLLM settings are environment variables listed at the top of `supervise.sh`.

Request priorities: a transform that calls the model server may accept an optional integer node param `priority`, sent as `"priority": <n>` in its chat requests (lower is served first); run vLLM with `--scheduling-policy priority` for it to have an effect (vLLM rejects any value but 0 otherwise). Unset, nothing is sent, so any vLLM works.

A contract service may take and give a page document (`tsdo`): [docs/service-block.md](docs/service-block.md) says what a service has to do to be a block.

### Glue functions

A step can be one plain Rust function in a crate of its own, called in the host's process or as a small service, with the same output. [docs/glue.md](docs/glue.md) says how to write, build and publish one.

## Quick start

The recorded quick start is the end-to-end test: it starts a mock PERO service that replays a recorded reply and runs `examples/pero-basic` through the CLI.

```
cargo test -p archaic-recipes-cli --test e2e_example
```

To run for real, start PERO, copy `examples/pero-basic/services.example.yaml` to `services.yaml`, fix the URL, then:

```
archaic-recipes check examples/pero-basic/recipe.yaml --services services.yaml
archaic-recipes run examples/pero-basic/recipe.yaml --input <dir of images> --out out --services services.yaml
```

`--services` is only needed by a recipe that calls services.

Recipes take per-run parameters: `--param name=value` (repeatable), declared in the recipe's `params:` block and validated before any page runs; `archaic-recipes check recipe.yaml --services services.yaml --param ...` checks them without running.

A `json` parameter holds structured data, such as a column template, so it is a parameter and not an extra input. It may declare a JSON Schema, which a supplied value must satisfy (the error names the parameter and the failing path); the default is `null` or an object that conforms. Give it as `--param tpl=@template.json` (a file) or `--param tpl='{"a": {"k": 3}}'` (inline). `${params.tpl}` hands a node the value whole.

```yaml
params:
  - name: tpl
    type: json
    default: null
    schema: {type: object, additionalProperties: {type: object, required: [k], properties: {k: {type: integer}}}}
```

A service in `services.yaml` may be one URL or a list, `pero: {urls: [http://h:8401, http://h:8402]}`, for `layout`, `pero` and `vllm` alike. Each call goes to the server with the fewest calls in flight (round-robin on ties), and if that server fails the call goes to another before it counts as one of the node's `retries`. A node's `concurrency` is the total over all its servers, so raise it with the number of servers. The `--usage` lines of service calls carry the `url` that served them.

A host's transform set may also declare contract services: any HTTP service, named in recipes like `pero`, with no client code in the engine. `TransformSet::services()` returns them by name (a `Contract`, which deserialises from YAML):

```yaml
segmenter:                # a line segmenter at /page
  path: /page             # used when the node gives no `path`
  request: image          # the one image input as the raw body; `json`: the inputs as one JSON object keyed by port; `multipart`: a form with a part for each
  inputs: {image: image}
  outputs: {lines: json}  # the reply is a JSON object; each output is its field of that name
  headers: {X-Mode: fast} # optional, sent on every call (a node's own `headers` win)
  timeout_secs: 300       # optional, used when the node gives no `timeout_secs`
```

Every call is a POST to `<base url><path>` with the `X-Page-Id` header and the node's params as `X-Params`. The base URL comes from `services.yaml` like any other service (one URL or several, the fewest-in-flight spread and failover apply), and a 5xx, a transport error or a timeout is retried up to the node's `retries`. `check` refuses a node whose service is neither built in nor declared, wrong input or output port types, and a node with no `path` for a service that declares none. A malformed declaration (named `layout` or `pero`, `request: image` without exactly one image input, `request: json` with an image, pool or tsdo input, a tsdo or files output) fails every `check` with `CheckError::BadContract`, which names the service and the field. A recipe node then reads `- {id: seg, service: segmenter, retries: 2, inputs: {image: input.image}, outputs: {lines: json}}`, and a transform takes `seg.lines` as a `json` port.

A transform may call contract services too. Its node lists them, `uses: [segmenter]`, and the transform calls `deps.service("segmenter")?.call(&inputs)` (in `apply` or `apply_unit`), which posts the inputs as the contract says and returns every output it declares, with the same URLs, spread, failover, headers, timeout, the node's `retries` and the node's resolved params as `X-Params`, as a service node does. Each call is one usage record on the transform's node and page, as a service node's call is: `kind: service`, the `url` that served it, its time, the tokens of the reply's `usage`, the error when it failed, and `service`, the name it called (a node's own record has none). `check` refuses a `uses` entry that is not a declared contract service, and `archaic-recipes requirements` lists it under `services` with the node's `concurrency`. For example, a segmenter called once per region a page-level transform picked:

```yaml
- {id: pick, name: my.pick_regions, inputs: {page: prev.page}, outputs: {page: pool}}
- {id: seg, name: my.segment_region, each: region, select: todo, uses: [segmenter], retries: 2, concurrency: 8, inputs: {page: pick.page}, outputs: {page: pool}}
```

A transform that calls `layout`, which is no contract, may name it in `uses:` too, so that a reader sees it.

On an `each: region` node, `select` names a region selection when the pool has one of that name (a transform sets it with `pool.with_region_selection("todo", ids)`; it is never rendered, so the output carries no trace of it), and otherwise a region kind or class.

A run has no overall time limit, but each service call does: 600 s by default (`--timeout-secs`, or `timeout_secs` on a recipe node). A call that times out is retried like any transient failure, up to the node's `retries`.

`--usage <file>` appends one JSON line per node call and one per service call a transform makes (timing, tokens, and for a service call the `url` that served it). A transform's chat calls, typed or raw, count toward its own line's tokens. `--stats <file>` appends one line per page per transform that reports counters: `{"page_id", "node", "stats"}`. Both files are appended to, never truncated. `--steps <dir>` writes the page as it was after each step (below).

### The page after each step

`run --steps <dir>` writes the page as it was after each step. It changes no result. The folder must be empty or new: give each run its own.

| File in `<dir>/<page>/` | What it is |
| --- | --- |
| `<number>-<step>.tsdo.json` | the page after that step, numbered in the recipe's order |
| `<number>-<step>.half.tsdo.json` | the page of a step that works line by line or region by region and is not done: replaced every two seconds, deleted when the step is done. It stays when the step fails, which then has no page of its own |
| `steps.jsonl` | a line for each step, in the order they ended: how it ended (`open`, `done`, `skipped`, `failed`), the output that is shown, the wire it worked on (`base`), the file, the units that are `open`, and `came_from`, the ids it gave and the ids they came from |

It needs a transform set that can show every type of the recipe; `check --steps` says so, and which page is shown when a step gives several. The run writes its `summary.json` first and then waits for the last pages, a minute at most without a new one. Pages that are missing are named at the end and fail nothing.

### What a run writes

`run` writes each output a recipe declares by its type:

| Output | File |
| --- | --- |
| `alto` (that name, an ALTO) | `<page>.alto.xml` |
| `json`, `layout`, `pero_result` | `<page>.<output>.jsonl`, one JSON value per line, when the value is a list, else `<page>.<output>.json` |
| `text` | `<page>.<output>.txt` |
| `tsdo` | `<page>.<output>.tsdo.json` |
| `files` | the files in the folder `<page>/` and their list as `<page>.<output>.jsonl` (below) |
| `file` | `<page>.<output>.<ext>`: one file made whole in memory, by the step that gives it, with an extension from a fixed list (`pdf`, `xlsx`, `ods`, `csv`, `tsv`, `txt`, `json`, `xml`, `html`, `zip`) and at most 256 MiB |

A `file` output is written like the others: whole or not at all, after the page's other outputs and before its marker; it counts for resume and `--force` (an old file of the same output with another extension goes when the page is made again); the extension never comes from the data but from the list (`FileData::new` refuses any other), and the media type is the list's. Each page also writes `<page>.<output>.file.json`, a note that names the file; `--force` removes an old file of the output by that note and by nothing else, so a file of another extension that somebody put there stays, and so does one with the report's very name that no note of ours names: the page fails and says to remove it. A file up to 256 MiB is held in memory twice while it is written, and is not in the memory budget. The page is done by `alto`, else the last `files`, `text` or `tsdo` output, so give a recipe with a `file` output one of those too. The names `alto` and `source` are kept for an ALTO and the result it was made from; `source` is not written.

A run interrupted with Ctrl-C keeps the pages already written but writes no `summary.json`.

### Page images with their documents

A page document says what is on a page: its regions and lines, where they are, and their text. The type `alto` is an ALTO file. The type `tsdo` is a document in the host's own format, JSON or CBOR, which the host's transforms read and the engine only passes on.

A recipe may take one page image, one page document, or one of each:

```yaml
inputs:
  - {name: image, type: image}
  - {name: page, type: tsdo}
```

A folder of images with their documents in another folder, and one page alone:

```
archaic-recipes run recipe.yaml --input pages --tsdo documents --out out
archaic-recipes run recipe.yaml --input p0001.jpg --tsdo p0001.json --out out
```

Without `--tsdo`, the document is looked for beside the image, under the image's name with `.tsdo.json`, `.tsdo.cbor`, `.alto.xml` or `.page.xml`. If there are several, the first in this order is used and a warning names the rest. An input of type `alto` takes `.alto.xml` only. `--tsdo <file or folder>` names another place, local or remote, read with the credentials of the input side. There, plain `<page>.json` and `<page>.cbor` count too. One image with one `--tsdo` file is a pair whatever the two are called. A recipe that takes documents only reads them from `--input`.

**Names are all that is compared.** If two books both have a page `p0001` and you give the images of one with the documents of the other, every page pairs and nothing complains. That is why a run starts with one pair as an example. Look at it:

```
120 pages paired by name, for example p0001.jpg with p0001.json
```

Capitals in the extension make no difference (`p1.TSDO.JSON`), nor does the way a disk stores accents: a Mac often stores `á` as two characters. Two images whose names differ only in that are an error. Capitals in the page's own name do count.

An image without a document, or a document without an image, is not run. Standard error names the first 20, `unpaired` in `summary.json` has them all, and the last line gives the number. The run still ends with exit code 0. If nothing pairs at all, it is an error (exit code 2).

### One page, many files

A transform can make many images of one page, for example one of each line. In the recipe, that output goes to an output of type `files`. (`my.cut_lines` here and below is an example name. Such transforms come with a host's own set; the public binary has only the few that `archaic-recipes block` lists.)

```yaml
outputs:
  - {name: lines, type: files, wire: cut.lines}
nodes:
  - {id: cut, name: my.cut_lines, concurrency: 8, inputs: {image: input.image, page: input.page}, outputs: {lines: image}}
```

For page `p1` this gives `p1/<id>.png` for each item and the list `p1.lines.jsonl`, with one row per item in the order of the page, whatever was finished first. A row has the item's own fields, `order`, `status` (`done`, `left_out` or `failed`), and `file`, `width`, `height` and `bytes`, or `error`.

- In file and folder names, letters and digits of any script, `-`, `_` and `.` stay. Any other character becomes `%` and its code, as does a dot at the start. If two items of a page have the same name, capitals aside, the second gets `~2`. A name over 180 bytes is cut and ends in a code.
- One failed item does not fail its page. It is marked in the list and counted in the last line and in `summary.json`. A page of which nothing came has failed.
- Two pages whose folders would have the same name, capitals aside, cannot both be written: the second fails and names both.
- A recipe has at most one such step. It reads the recipe's inputs, not another step, and its files go to a `files` output and nowhere else.

### Memory

A step that makes many files keeps a page in memory while it works on it. So that many large pages do not fill the machine, each page says what it needs before it is decoded, and waits until that much of the **memory budget** is free. The budget is one for the whole process: half of the machine's memory, or of the container's limit if that is smaller, unless you say `--memory-budget 8G`.

The budget counts what pages say they need; the process can hold more, so leave room above it. glibc keeps memory that one thread gave back and takes new memory for another. Measured with pages read one after another, never two at once (24 Dec 2026, on a busy machine): with 312 MiB reserved the process took 396 MiB, and in 9 of 48 runs up to 777; with 3,874 MiB reserved it took 4,884 at most in 3 runs. `MALLOC_ARENA_MAX=2` does not prevent it (4 of 24 runs), `MALLOC_ARENA_MAX=1` did (none of 24), and what that costs in speed is not measured. Asking glibc to give memory back (`malloc_trim`) helped the small pages and changed nothing for the large ones, and takes 0.5 to 1.5 s with 8 GiB, so the engine does not do it.

- If a page does not fit with all its items at once (the step's `concurrency`), fewer are made at a time.
- A step may have to read a page's document, not only its size, to know what the page needs. Then the memory for the reading is reserved first, and changed to what the page needs afterwards. A document that the budget cannot hold while it is read is refused unread.
- Only one page at a time does this, over all runs of the process, so that two pages never wait for each other's memory. Until it has all it needs, every other page that reads a document first, or that does not fit at once, waits too. A page that reads none and fits starts right away.
- Reading a document may take as long as one service call (600 s unless you say `--timeout-secs`, or `timeout_secs` on the node). The time counts from when the page asks for a thread to read on, so waiting for a free thread is part of it. After that its page fails and the next has its turn. Only pages that read a document first have this limit. If many clients share a process, choose a much shorter time.
- **The reading itself cannot be stopped.** A reader that hangs keeps its memory and its thread until it ends, also after its page has failed. Enough of them stop all runs of the process. A program that serves others should watch for it: memory that stays reserved (`Budget::reserved`) while nothing runs.
- An item that would not fit even alone fails by itself. A page that would not fit is refused. Both messages give the need and the budget.

**What the budget does not cover.** It adds up the sizes of the input files, which the program knows, and what the steps say they need on top. It does not measure, and it cannot stop a step that says too little. Outside it are:

- the program itself, and every step of the recipe that does not make many files;
- the files of the one page that waits for its turn;
- with `--steps`, the pages that wait to be written: about 256 MiB at most;
- what the system keeps back after memory was freed.

So leave room above the budget, and look at the end of the run:

```
memory: 39.0 MiB reserved at most of 40.0 MiB, the whole process used 131.0 MiB at most, pages waited 2.6 s
```

This is a measured run: eight pages of 13 MiB of pixels, each file as large as that, cut into 300 files each. With a budget of 40 MiB the process used 119 to 131 MiB, so 80 to 90 MiB were outside it. With 120 MiB it used 157, so about 40. A budget of a few GiB leaves such a difference small. If the process used more than the budget, a warning says so. If the difference is much larger than here, a step needs more than it says: lower the budget, or correct the step's `needs`. The same figures are in `summary.json` under `memory`.

Recipes without such a step do not use the budget.

For a program that brings its own steps (`TransformSet`):

- A step that reads a document in `needs` says in `reading` what that takes. The default is 0, which means that `needs` reads only headers.
- A `TransformSet` that wraps another must pass `reading` on, like every other method. If it does not, documents are read outside the budget.
- `needs` must not start a run on the same budget and wait for it: that run could wait for the turn that `needs` holds. The time limit ends it, not before.

### One transform without a recipe

```
archaic-recipes block
archaic-recipes block my.cut_lines
archaic-recipes block my.cut_lines --input pages --tsdo documents --out lines --params '{"pad": 4}'
```

The first lists the transforms. The second prints one transform's inputs, outputs and options as JSON, the command that runs it, and the files it writes for a page; or, if it cannot be run this way, why it needs a recipe. The third runs it as a recipe with this one step would, and writes the same files. `--params` takes a JSON object or `@file.json`; `--concurrency` (8), `--force`, `--only` and `--memory-budget` work as in `run`. An ALTO is written as `<page>.alto.xml` whatever the port is called. A transform with a port that has no file form, such as a pool of lines, is refused by the name of the port, and one that calls a model server needs a recipe.

### Words for people

A recipe can say what it is and what each of its steps and parameters does, for a page that shows it to people. All of this is optional, and no run reads it:

```yaml
name: cut-lines
version: 1
title: {en: "Lines of a page", es: "Líneas de una página"}
doc: "Cuts every line out of the page image."
meter: page
stages:                      # in the order they are shown
  - {id: find, title: {en: "Find the lines", es: "Encontrar las líneas"}}
  - {id: save, title: {en: "Save", es: "Guardar"}, doc: {en: "What you get."}}
params:
  - name: edges
    type: enum
    default: straight
    values: [straight, "off"]
    title: {en: "Edges", es: "Bordes"}
    value_titles: {straight: {en: "Straight", es: "Rectos"}, "off": {en: "As they are", es: "Como están"}}
    doc: {en: "How the edges are drawn.", es: "Cómo se trazan los bordes."}
inputs: [{name: image, type: image}]
outputs: [{name: lines, type: files, wire: cut.lines}]
nodes:
  - id: cut
    name: my.cut_lines
    stage: find
    title: {en: "Cut them out", es: "Recortarlas"}
    doc: {en: "Makes one image of each line.", es: "Hace una imagen de cada línea."}
    params: {edges: "${params.edges}"}
    inputs: {image: input.image}
    outputs: {lines: image}
```

- A text is a string, which counts for every language, or a map from language code to string. `Text::get("es")` gives the Spanish one, else the English one, else the first.
- The steps of a stage are shown in the order of `nodes:`.
- An `enum` that writes no `values` but `values_from: {models_for: <service>}` is a choice among the models that fit that service, as the host that runs the recipe reads them from its catalogue. Its value is one word, `<source>:<name>@<version>` (for example `mlflow:name@3`); the engine takes any such word, the host says whether there is such a model. `model`, `version` and `source` of an entry of `models:` may be `"${params.<name>}"`, so a step that names that entry calls the model that was chosen. `task: <word>` limits the choice to one task of the service. The default may be `null`: nobody has chosen yet; the recipe reads and checks, and a run is refused until a model is chosen (`Recipe::not_chosen`). The choice goes up through recipes as any parameter does: a recipe step passes `params: {model: "${params.model}"}` to the one it uses.
- Texts are plain text, not HTML or Markdown. **Whoever shows them must escape them**, as anything else that comes from a file.
- A title has at most 200 characters, a `doc` 2,000, and a text 20 languages. Control characters are refused, except the line break and the tab, and so are the hidden ones that change the direction of the text.
- `check` refuses an empty text, a bad language code, a stage that is not declared or declared twice, and a title for a value that is not in `values`. A stage without steps is allowed.
- `${params.x}` inside a text stays as it is.
- A parameter may say when it counts: `when: "${params.guard}"`, or `{eq: [a, b]}`, `{ne: [a, b]}`, `{any: [...]}`, or a list of which all must hold, as on a node. For example, a threshold that only matters while its switch is on. It is only a statement: no run reads it, and the parameter can be set all the same. `check` refuses one that uses an unknown parameter or its own.
- An input or output may have a `title`: "The page as ALTO" for `alto`.
- `recipe.about(type)` says what a port type is: what it holds, its format and its fields, in the engine's words (`types.yaml`) or in the recipe's own, where it has some under `types:`.
- `service_models:` says which models the services run by themselves, for people to read. Nobody is asked for them; a model that a step needs from a model server belongs in `models:`. A `licence` can stand by either.

  ```yaml
  service_models:
    pero:
      - {model: ParseNet, doc: {en: "Finds the lines.", es: "Encuentra las líneas."}}
      - {title: {en: "Standard reader", es: "Lector estándar"}, when: {eq: ["${params.reader}", base]}}
  ```
- A program that shows a recipe can ask `node.active(&values)` and `param.active(&values)`, with `recipe.values(&run)` giving the values of a run, defaults included. A step is active just when the run has it. Each looks at one step or parameter alone, so call `recipe.resolve(&run)` too: it can refuse the values as a whole, for example because a step that is on reads one that is off.
- Put quotes around `on`, `off`, `yes` and `no`, also as keys: the engine reads them as text either way, but many other YAML readers take them for true and false.

### A recipe as one step of another

A step may be another recipe, in its exact version:

```yaml
nodes:
  - {id: read, recipe: reader, version: 3, params: {mode: "${params.mode}"}, inputs: {pages: input.image}, outputs: {alto: alto}}
```

`inputs` are the inner recipe's declared inputs and `outputs` its declared outputs, with their types; `params` are its parameters, a value or `${params.x}` of this recipe. `when` works as on any step. Before `check`, `Recipe::compose` (the CLI does it in `run`, `check` and `requirements`) puts the inner recipe's steps into this recipe's graph, with their ids behind the step's id (`read--pero`). So running, waiting, retries, usage and progress are the same as for any step, and the result of the inner recipe goes to the next step in memory: nothing of it is written, only the outermost recipe's outputs are. `--force`, resume and the existing-files rules look at those outputs only, and a page is metered once, by the outermost recipe.

- Only what is asked for runs. A step of the inner recipe that nothing outside reads, directly or through other kept steps, is left out: it calls no service and needs no model. An inner recipe may offer an intermediate result as an output (the page as `tsdo`); an output with `internal: true` can only be taken this way: a recipe that goes through `compose` and is run itself leaves it out, and the steps that only fed it. `resolve` alone does not, so `check` refuses such an output: always call `compose`.
- Services and models of the inner steps that are left are part of this recipe's requirements; a service named in both is one service. A `models:` entry named in both must be the same.
- An error names the step. A value that does not fit the inner parameter is told with this recipe's parameter it came from. A recipe that contains itself, also through others, nesting deeper than 4, more than 500 steps in all (counted while the recipes are put together), a step with `concurrency`, `retries`, `model`, `uses`, headers and the like, `--` in a step's id, an inner recipe with a wire to nothing, a wrong type, an unknown input, output or parameter and an id that two steps get are refused before any page runs.
- `compose` gives the `Part`s too: for each recipe step, the recipe, its version and values, and the steps that came from it, so that a program can show it as one step that opens. `RunParams::default()` gives them before anybody runs it.
- The CLI looks for inner recipes in `--recipes <dir>` (by default the folder that holds this recipe's folder): `<dir>/<name>/recipe.yaml` if it is that version, else `<dir>/<name>/v<N>/recipe.yaml`.
- A run of a composed recipe writes `composition.json` in `--out` (also in `summary.json`), for reading: each inner recipe with its version and values, and a fingerprint of all the steps that run. Each page of it also writes `<page>.composition.json` with that fingerprint, before its marker, and a page counts as done only if its own file has today's fingerprint. Another version or other values of an inner recipe give another fingerprint; a recipe written flat that shares the folder takes the stamp from the pages it writes, so each composed recipe wants a folder of its own; a folder with finished pages that lack it (made by another composition, by the recipe written flat, or by a `--force` that was cut short) is refused without `--force`, which runs every page again.
- `run --steps` shows the inner steps like any other, and writes where you say.

### Model requirements

A recipe whose transforms call a model server declares the model it needs, keyed by service:

```yaml
models:
  vllm: {model: org/model-name, kind: openai-chat, min_context: 32768}
```

`model` is required; `kind` and `min_context` are optional and informational. `check` rejects a model-calling transform in a recipe with no `models: vllm`. The run sends the declared name in every chat request. If the server serves the model under another name, say so in the services file: `vllm: {url: http://host:8000, served_as: local-name}` (`urls:` works too). Any service there can have `max_answer_mib`, the most it may answer; without it that is 64 MiB, some 80 times the largest answer that was measured (PERO's of a page with 539 lines). `archaic-recipes requirements <recipe>` prints the declared models as JSON (`Recipe::model_requirements()` in the library), so a deployer can provision or verify them. A recipe that only calls PERO and layout, like `examples/pero-basic`, declares none.

A recipe may declare more than one model, each keyed by the services entry that serves it, and a model-calling node names the one it calls with `model:` (without it, `vllm`). For a second fine-tuned model `reader`:

```yaml
models:
  vllm: {model: org/base-model}
  reader: {model: org/reader-model}
nodes:
  - {id: read, name: my.read_line, model: reader, each: line, concurrency: 16, inputs: {page: prev.page}, outputs: {page: pool}}
```

with `reader: {urls: [...], served_as: ...}` beside `vllm` in the services file. Each model has its own servers, spread, failover, retries and request gate. `check` refuses a node naming a model the recipe does not declare.

A service that serves one of several models works the same way. The entry says which service it is for, and the service step names the entry:

```yaml
models:
  old: {service: lines, source: mlflow, model: lines-htr, version: 3}
  new: {service: lines, source: mlflow, model: lines-htr, version: "@inference"}
nodes:
  - {id: first, service: lines, model: old, inputs: {image: input.page}, outputs: {lines: json}}
  - {id: second, service: lines, model: new, inputs: {image: input.page}, outputs: {lines: json}}
```

An entry may not have the name of another service. Each model is a server of its own, so the services file has `old` and `new`, not `lines`; a step never falls back to another model's server. `source` and `version` are for the deployer: the engine passes them on and reads neither. `requirements` lists such a service under `models` only.

### Raw chat calls

Besides the typed request (`ChatClient::chat`), a transform may send a whole OpenAI-compatible chat-completions body with `ChatClient::chat_raw` (or `chat_raw_many`) and gets the server's reply JSON back unchanged: image data URLs of any type, `logprobs`/`top_logprobs`, `response_format`, `seed`, `chat_template_kwargs` and anything else the server accepts. The engine only sets `model` (the node's model) and `priority` (when the node asks for one); the call goes through the same servers, failover, retries and timeout as the typed path, and its `usage` counts toward the node's tokens.

### S3 and resume

`--input` and `--out` take a local path, `s3://bucket/prefix` or `sftp://user@host[:port]/path`, in any combination, through Apache OpenDAL. `--input` may also be one image, a local file or `s3://bucket/key.jpg`, which runs as a single page with the same outputs. A folder or prefix input lists the image keys (`.jpg`, `.jpeg`, `.png`) directly under it; the listing is not recursive. Each image is fetched, a few pages ahead, when its page is scheduled; nothing is staged on disk. Two images with the same stem (`a.jpg`, `a.png`) are one page id: the first is run and a warning names the rest. A parquet shard must be a local file (`s3://` parquet input is not supported).

```
export AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... AWS_REGION=us-east-1
export AWS_ENDPOINT_URL=https://minio.example.org:9000   # S3-compatible stores; path-style addressing
archaic-recipes run examples/pero-basic/recipe.yaml --input s3://pages/issue-1 --out s3://alto/issue-1 --services services.yaml
```

Each side has its own credentials. For every setting below the run looks up `ARCHAIC_IN_<NAME>` (for `--input`) or `ARCHAIC_OUT_<NAME>` (for `--out`) first and falls back to the plain `<NAME>`, so input and output can be different servers or accounts:

| Setting | Meaning |
| --- | --- |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | S3 keys (unset: OpenDAL's own chain, profile or instance role) |
| `AWS_REGION` | region, default `us-east-1` |
| `AWS_ENDPOINT_URL` | S3-compatible store (MinIO), addressed path-style; unset means AWS, virtual-host style |
| `SFTP_KEY` | private key file for SFTP, no passphrase (key authentication only, never a password) |
| `SFTP_KNOWN_HOSTS` | known_hosts file holding the server's host key |

```
# SFTP in, S3 out
export ARCHAIC_IN_SFTP_KEY=~/.ssh/sftp_key ARCHAIC_IN_SFTP_KNOWN_HOSTS=~/sftp_known_hosts
export ARCHAIC_OUT_AWS_ACCESS_KEY_ID=... ARCHAIC_OUT_AWS_SECRET_ACCESS_KEY=... ARCHAIC_OUT_AWS_ENDPOINT_URL=https://minio.example.org:9000
archaic-recipes run examples/pero-basic/recipe.yaml --input sftp://reader@sftp.example.org:2222/pages --out s3://alto/issue-1 --services services.yaml
```

SFTP checks the server's host key strictly against `SFTP_KNOWN_HOSTS` (for a non-default port the line is `[host]:port ssh-ed25519 AAAA...`; get it with `ssh-keyscan -p 2222 host` and compare the fingerprint with the administrator). An unknown or changed key refuses the run; nothing is recorded and there is no trust on first use. The SFTP client reads only `~/.ssh/known_hosts` and the system `/etc/ssh/ssh_known_hosts`, so at start-up, before anything else runs, the known_hosts files of the SFTP sides are concatenated into a private `.ssh/known_hosts` (removed at exit) and `HOME` points there for the whole run; a host pinned in the system file is also trusted, and an S3 profile in `~/.aws` is not found in a run that uses SFTP (give S3 its keys in the environment). An SFTP write goes to `<name>.part` and is renamed to its final name, so a killed run leaves no truncated ALTO; a server without the `posix-rename` extension cannot replace an existing file in one step, so then the old file is deleted just before the rename.

`--out` may be the input folder or a folder inside it: the listing takes only `.jpg`, `.jpeg` and `.png` files directly in the folder, so ALTO files, `summary.json`, the temp directory and an output subfolder are never read as pages. Before a run writes anything, it compares every name it may write or delete, for all its pages, with the names of its input files. If one is the same, capitals aside, the run stops, names both and asks for another `--out`. Results of an earlier run are not taken for page documents. A recipe that reads documents only cannot tell the two apart, so it refuses its input folder as `--out` if a result would look like a document.

Each storage operation times out after 120 s (30 s for a single read or write chunk) and is retried by OpenDAL's retry layer; a request that keeps failing fails that page, not the run. Without `AWS_ENDPOINT_URL` the bucket is addressed virtual-host style, as AWS wants; with it, path-style. The endpoint may be `http://` for a local store (the scheme decides, `AWS_ALLOW_HTTP` is not needed). `AWS_REGION` falls back to `us-east-1`, so a real AWS bucket in another region needs it set.

Every write is all-or-nothing: an S3 PUT is atomic, and a local write goes through a temp file in `--out/.archaic-tmp` and a rename, so a killed run cannot leave a truncated file. A page that fails leaves none of its outputs. `summary.json` is written at the end of the run. There is no `descriptions.jsonl`: illustration descriptions are inside each ALTO.

Resume: a page that is already done in `--out` is skipped. What marks it is written last: `<page>.alto.xml`, or, for a recipe without the output `alto`, the file of its last `files`, `text` or `tsdo` output (the list, for `files`). A recipe without any of these runs every page again. The last line says how many pages were already done.

`--force` runs every page again and first removes that page's old outputs. In a page's folder it removes only the files that the page's old list names. `--only N` counts pages that are not already done.

In `summary.json`, `pages_ok`, `pages_failed`, `degenerate_pages` and the timings describe this run only; `skipped` is the number of pages that were already done; `pages_done` is `pages_ok` + `skipped` + degenerate pages. A degenerate page has a side under 32 pixels: it is not run and gets an empty ALTO, but only if the recipe has the output `alto`. In any other recipe it is run like the rest. A recipe with a `files` output adds `items` and `memory`.

Exit codes: 0 when no page failed, 1 when one did or when no page was run although not all were done (an empty folder, for example), 2 when the run could not start.

A page that was done with other parameters stays as it is and is skipped, so a folder can hold pages of two kinds. Use `--force` or another `--out` after a change.

#### After a killed run

Run the same command again. Pages that were finished are skipped, and the unfinished ones are done anew, also if you changed parameters or if a step gives another answer each time. Nothing has to be deleted for that. The last line says how many unfinished pages were taken over.

It works because a run writes down, before the first file of a page, which files the page will get. These records are in `--out/.archaic-open/`, one small file per unfinished page, and go when the page is complete. (A recipe with JSON outputs only keeps them: they show the next run which files are its own.) The next run replaces exactly what such a record or a finished list names.

If you also changed the recipe's outputs, a page that the other outputs left unfinished does not count as done, and is run again. That can end in a failed page, because a result of the older recipe is in the way and nothing shows any more whose it is. The message names the file:

- A text or JSON file with other content: remove it, or use `--force`.
- Another list of the page's files, such as `<page>.<other output>.jsonl`. It would be wrong once the files are replaced, and it may be your own, a copy with corrected text for example. So it is never deleted, not even with `--force`: move it away, or use another `--out`. The same holds when you run a finished page again with `--force`.

Any other file is somebody else's and is not overwritten: if a result has its name and other content, the page fails and names the file. Remove the file, or use `--force`, which replaces the outputs and runs every page again. Not even `--force` touches a file in a page's folder that no list or record names, or an input of the run. Versions before 0.10.0 left no records. If one of them was killed, some pages may have a JSON file and no ALTO; the run names one and gives the number before it starts. Remove those files to have the pages done.

`summary.json` is written over by every run. If there is one in `--out` that is not from a run, the run stops before it starts (exit code 2): choose another `--out`, or `--force` replaces it.

#### One run at a time in one `--out`

On a local folder the second run stops at once and says so. The lock is the operating system's and is gone when the process ends, even by a kill.

S3 and SFTP have no such lock, so **see to it yourself that only one run writes to one `--out`**. Two runs at once can mix their files there. The second takes the pages the first is working on for those of a dead run. The first notices only when it is about to mark the page as done; then it fails the page, but until then it has gone on writing files into the page's folder. So a page that counts as done can hold files of both runs.

Fixture images: Imágenes procedentes de los fondos de la Biblioteca Nacional de España, CC BY 4.0.

## Licence

archaic-recipes is licensed under the PolyForm Noncommercial License 1.0.0; see LICENSE.md.

- Non-commercial use is free: research, the non-commercial work of archives and libraries, and personal use.
- Any commercial use needs a commercial licence from Transkriptorium. That includes offering services built on it and building competing products.
