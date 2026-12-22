# archaic-recipes

Open recipe runner for document processing. A recipe is a versioned graph of steps (calls to processing services and models, built-in Rust transforms, and later sandboxed WebAssembly plug-ins) that turns page images into structured output such as ALTO 4.4. The runner executes a recipe standalone on your own machines.

This repository is the engine: the recipe model, the runner, the service clients and the CLI. The recipes and the transforms they use live in a private pack available to archAIc customers; to ask for it, write to info@transkriptorium.com. The public example `examples/pero-basic` runs end to end with nothing private. Its transform `pero.to_doc` is a shortcut that passes PERO's own ALTO through unchanged; the example's e2e test proves the engine path (service call, transform, writer, summary), not the pack's recipes.

Status: v0.4.0.

## Install

You need a Rust toolchain (edition 2024).

```
cargo install --git https://github.com/transkriptorium/archaic-recipes archaic-recipes-cli
```

The installed binary runs recipes made of services and the public transforms `pero.to_doc` and `pero.lm` (line text from PERO's matrix with a character LM, `CHAR_LM_DIR`). A host that brings more transforms calls `archaic_recipes_cli::main_with(set)` with its `TransformSet`.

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
  request: image          # the one image input as the raw body; `json`: the inputs as one JSON object keyed by port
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

On an `each: region` node, `select` names a region selection when the pool has one of that name (a transform sets it with `pool.with_region_selection("todo", ids)`; it is never rendered, so the output carries no trace of it), and otherwise a region kind or class.

A run has no overall time limit, but each service call does: 600 s by default (`--timeout-secs`, or `timeout_secs` on a recipe node). A call that times out is retried like any transient failure, up to the node's `retries`.

`--usage <file>` appends one JSON line per node call and one per service call a transform makes (timing, tokens, and for a service call the `url` that served it). A transform's chat calls, typed or raw, count toward its own line's tokens. `--stats <file>` appends one line per page per transform that reports counters: `{"page_id", "node", "stats"}`. Both files are appended to, never truncated.

`run` writes the `alto` output as `<page>.alto.xml`. Every other declared output but `source` must be `json`, `layout` or `pero_result`, and is written beside it: `<page>.<output>.jsonl`, one JSON value per line, when the output's value is a list (rows), else `<page>.<output>.json`. They are written before the ALTO, which marks the page done.

A run interrupted with Ctrl-C keeps the pages already written but writes no `summary.json`.

### Model requirements

A recipe whose transforms call a model server declares the model it needs, keyed by service:

```yaml
models:
  vllm: {model: org/model-name, kind: openai-chat, min_context: 32768}
```

`model` is required; `kind` and `min_context` are optional and informational. `check` rejects a model-calling transform in a recipe with no `models: vllm`. The run sends the declared name in every chat request. If the server serves the model under another name, say so in the services file: `vllm: {url: http://host:8000, served_as: local-name}` (`urls:` works too). `archaic-recipes requirements <recipe>` prints the declared models as JSON (`Recipe::model_requirements()` in the library), so a deployer can provision or verify them. A recipe that only calls PERO and layout, like `examples/pero-basic`, declares none.

A recipe may declare more than one model, each keyed by the services entry that serves it, and a model-calling node names the one it calls with `model:` (without it, `vllm`). For a second fine-tuned model `reader`:

```yaml
models:
  vllm: {model: org/base-model}
  reader: {model: org/reader-model}
nodes:
  - {id: read, name: my.read_line, model: reader, each: line, concurrency: 16, inputs: {page: prev.page}, outputs: {page: pool}}
```

with `reader: {urls: [...], served_as: ...}` beside `vllm` in the services file. Each model has its own servers, spread, failover, retries and request gate. `check` refuses a node naming a model the recipe does not declare.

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

`--out` may be the input folder or a folder inside it: the listing takes only `.jpg`, `.jpeg` and `.png` files directly in the folder, so ALTO files, `summary.json`, the temp directory and an output subfolder are never read as pages.

Each storage operation times out after 120 s (30 s for a single read or write chunk) and is retried by OpenDAL's retry layer; a request that keeps failing fails that page, not the run. Without `AWS_ENDPOINT_URL` the bucket is addressed virtual-host style, as AWS wants; with it, path-style. The endpoint may be `http://` for a local store (the scheme decides, `AWS_ALLOW_HTTP` is not needed). `AWS_REGION` falls back to `us-east-1`, so a real AWS bucket in another region needs it set.

Output layout, local or S3: a page writes one file, `<pid>.alto.xml`, only when the page succeeded, so a failed or interrupted page never leaves one. Every write is all-or-nothing: an S3 PUT is atomic, and a local write goes through a temp file in `--out/.archaic-tmp` and a rename, so a killed run cannot leave a truncated ALTO that resume would trust. `summary.json` is written at the end of the run. An interrupted run therefore loses no page that finished; rerun the same command to finish the rest. There is no `descriptions.jsonl`: illustration descriptions are inside each ALTO.

Resume: a page whose `<pid>.alto.xml` already exists in `--out` is skipped and counted as `skipped` in `summary.json` (the other counts describe this run only). `--force` reprocesses every page and first removes that page's old ALTO and extra outputs, so a page that now fails leaves nothing stale; a page whose write fails after its extras were written has them removed. `--only N` counts pages that are not skipped. In `summary.json`, `pages_ok`, `pages_failed`, `degenerate_pages` and the timings describe this run only; `skipped` is the number of pages that already had an ALTO and were left alone; `pages_done` is `pages_ok` + `skipped` + degenerate pages, the number of pages that have an ALTO after the run. A rerun that skips everything therefore reports `pages_ok` 0, `skipped` N, `pages_done` N.

Fixture images: Imágenes procedentes de los fondos de la Biblioteca Nacional de España, CC BY 4.0.

## Licence

archaic-recipes is licensed under the PolyForm Noncommercial License 1.0.0; see LICENSE.md.

- Non-commercial use is free: research, the non-commercial work of archives and libraries, and personal use.
- Any commercial use needs a commercial licence from Transkriptorium. That includes offering services built on it and building competing products.
