# Glue functions

A glue function is one plain Rust function that works as a step of a recipe: it takes what flows on the wires, does something small with it and gives it on. It lives in a crate of its own. The same crate runs in two ways, with the same output to the last byte:

- **linked**: the host has it in its own program and calls it there;
- **as a service**: a small image that answers `POST /run`.

A recipe names the function and its version and never says which of the two it is.

## Writing one

```
glue new reading_vote
```

makes `glue/reading-vote/` with three files that already work, and adds the crate to `crates/glue-registry/Cargo.toml` between the lines `# glue:begin` and `# glue:end`.

```rust
use archaic_glue::GlueError;
use archaic_ports::Lines;

archaic_glue::params!();

#[archaic_glue::function(name = "reading_vote", output = "page")]
pub fn run(page: Lines, params: &Params) -> Result<Lines, GlueError> {
    // ...
    Ok(page)
}
```

- Every argument but the last is an input port, by its name. The last one is the params.
- `output` is the name of the output port, `out` without it.
- The version is the crate's, `MAJOR.MINOR.PATCH`.
- An error is `GlueError::failed("why")`. A panic is caught and becomes an error too.

### Ports

The types are in `archaic-ports`: `Lines`, `Regions`, `PageRef`, `Table`, `ImageRef` and `Inline`, a `Vec` of them, or a `serde_json::Value`. An `Option` is an input that need not be there. A recipe may leave it unwired: a function with an `Option<ImageRef>` also fits a recipe that starts from a document and has no image. One with an `ImageRef` is refused there when the recipe is checked. An input that is wired and gets no value is `None` too, but a step that skips its own optional output makes the step that reads it be skipped as well, and an output of the recipe that then has no value fails the page.

An image is a link in JSON, and its file comes beside it: whoever calls the function hands over the bytes, and `image.bytes()` gives them. A function never fetches anything and has no network. Only an input that is an `ImageRef` has its bytes, not one inside another value. An image that comes with the call has the link `https://call.invalid/<port>`, the same linked and as a service. `Inline` holds at most 64 KiB, and the whole body of a call 1 MiB.

Make values with `new` and change the fields after it:

```rust
let mut reading = Reading::new(0, "word", 0.98);
reading.source = Some("engine".into());
```

Change the values you got and give them back: what your version of the crate does not know of a page stays in them that way. A `Line` made with `new` has only what you put into it, so in the place of an old one it loses what that had.

Numbers are exact. A `wc` outside 0 to 1, or a whole number that 64 bits can't hold, is an error. A program that reads these types with serde_json and without `archaic-ports` must switch on serde_json's feature `float_roundtrip`, or the last digit of some floats changes; Python's `json` is exact.

### Params

`params.schema.json` declares them, and `params!` makes the type `Params` from it:

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "weight": {"type": "number", "minimum": 0, "maximum": 1, "default": 0.5},
    "mode": {"type": "string", "enum": ["plain", "strict"], "default": "plain"},
    "seed": {"type": "integer"}
  },
  "required": []
}
```

There are `number`, `integer`, `string` (any text, or one of an `enum`) and `boolean`. A param with a default, or a required one, is a plain field; any other is an `Option`. Every call is held against this file, and an error names the field. For people the file can have a `title` and a `description`, in English and again in Spanish under `x-es`: beside `properties` for the function itself, and in each param, where a number can also say what it counts (`x-unit`) and an `enum` have a word for each value (`x-values`). `x-for`, beside `properties`, is one word for what the function is for, such as `reading`, by which a host puts it beside other steps. Anything else in the file is refused when the function is compiled.

### Rules of the crate

`glue check <dir>` says what is wrong:

- no build script, and in `Cargo.toml` only `[package]`, `[dependencies]`, `[dev-dependencies]` and `[lints.rust]` with `unsafe_code = "forbid"`: a function has no unsafe code;
- dependencies only as `name.workspace = true`;
- one `#[archaic_glue::function]`, named like the crate;
- no links in the crate.

After compiling, `glue build` also says what else went into the program: a file the compiler read that is none of the crate's, something of the environment, or a library it was linked with. That is an error, however the source asks for it. So the fingerprint is whole: `sha256:` over `Cargo.toml`, `params.schema.json` and `src/**/*.rs`. Two crates with the same name, version and fingerprint are the same function.

## In the host's own program

The host depends on the crates and lists their functions:

```rust
let functions = Registry::new(&[ReadingVoteFunction::ENTRY])?;
let f = functions.find("reading_vote", "0.1.0");
```

`Registry::new` is an error when one function is there twice. `call_json` takes the inputs as one JSON object and the params as JSON, and gives one JSON object with the output, the same bytes as the service. The host hands an image over with `archaic_ports::with_images`, by the link `archaic_glue::sent_with_the_call(port)`.

A host calls a function through `archaic_glue::call_here` and not by `call_json` alone. It holds the function to what it may have as a service: 60 s, 8 MiB of JSON in, 64 KiB of params, 64 MiB of images and 8 MiB out. Four of its calls run at once, two when it takes an image, and the others wait 20 s for their turn. The errors are the same to the letter. So a recipe does the same wherever its functions run, with these exceptions, for which a person has to read a function before it is linked:

- **What a call leaves behind is there in the next one.** A service starts the function's program anew for each call. Linked, a `static` keeps its value, so a page could depend on one of another client, and a thread that the function starts goes on. `glue check` refuses a `static` that can change (`Mutex`, `RwLock`, `Cell`, `RefCell`, `OnceCell`, `OnceLock`, `Atomic*`) and `thread::spawn`; `thread::scope` and a `LazyLock` of something fixed are fine. It sees names only, not another name for one of these types, and it takes tests in a file of their own (`#[cfg(test)] mod tests;`) for the function's code. So a person has to look too.
- **What ends a program ends the host.** `std::process::exit`, `abort`, a panic in the destructor of a `thread_local!` and a stack that is used up end a service's program, and the page hears that the function failed. Linked, they end the host with all it does.
- **Memory is not held.** A function that is linked may use what the host has. One that needs more than 512 MiB (2 GiB with images) works linked and fails as a service.
- **A thread can't be ended.** A call that takes too long ends the page, but its thread goes on, keeps a processor busy and keeps its turn. When all turns of a function are lost, calls say so, at the latest 20 s after the last one was lost, until one ends or the program starts anew. `archaic_glue::never_ended` says which functions have such calls and how many.
- **What it prints** goes where the host prints, and can be a page's words. As a service it counts towards what the function gives. `glue check` refuses `println!`, `eprintln!`, `print!`, `eprint!` and `dbg!`, but not in the function's own tests.

`cargo test` runs the `#[test]`s of a function without walls, so also in the CI of a repository that takes functions from a website. Give that CI no secrets and only the right to read, and let a person approve what is merged.

## As a service

```
glue build glue/reading-vote --registry registry.example/archaic --registry-auth-file auth --catalogue entry.yaml
```

checks the crate, runs its tests, compiles it and pushes the image `registry.example/archaic/glue-reading-vote:<version>`. It prints the digest and writes the catalogue entry for archaic-deploy. No Docker is needed: the image is a pinned base, the program `glue` and the function's own program, put together here and pushed over the registry's API. The same function gives the same digest. A version that is in the registry with another fingerprint is refused: give the function a new version. Without `--registry` nothing is pushed.

The service listens on the port of its first argument, 8000 without one.

| | |
|---|---|
| `POST /run` | body: the inputs, one JSON object by port; header `X-Params`: the params as JSON. Answers the output, one JSON object by port |
| `GET /health` | the function, its version and its fingerprint |
| `GET /openapi.json` | OpenAPI 3.1 |

An error is JSON too: `{"error": "params", "field": "/weight", "message": "..."}` with 422, the same with `input`, `failed` with 422 when the function could not do its work, crashed or took more than a call may have, and `too_large` with 413, also for more than 64 KiB of params. A second try would give the same, so the engine makes none. From 500 on it does: `busy` with 503, and `service` with 500, when the service itself could not do it.

`glue serve <program>` answers. It has nothing of the function in it: for every call it starts the function's own program, which can open no file and no connection, start no other program and see no other call, and gets its input and gives its output through pipes. A call that takes more than 60 s is ended. It may give 8 MiB. It may use 512 MiB, or 2 GiB when the function takes an image; four or two run at once and eight times as many wait. One more, or one that gets no turn within 20 s, is answered with 503 and `busy`. So a host waits 120 s for an answer and gives up none that would have come. It fetches nothing. A function that takes an image is called with `multipart/form-data`: a part `params` first, then a part for each input, the image as its file and anything else as JSON. A part the function has no input for, or one that comes twice, is a 422 that names it. All images of a call together may have 64 MiB, and the JSON of a call 8 MiB, with images or without. In the engine that is a contract with `request: multipart`. It needs Linux 6.2 or newer and a user that is not root, and does not start without them.

## Functions from a website

Two services let people write functions on a page.

`glue builder` compiles and replays them. What people can use is the `[workspace.dependencies]` of one `Cargo.toml`. `glue vendor` gathers all of it in one folder beforehand, and a build sees nothing else:

```
glue vendor --workspace /opt/glue/workspace --out /opt/glue/vendor
glue builder --vendor /opt/glue/vendor --work /work --key-file /run/key 8000
```

| | |
|---|---|
| `POST /build` `{"files": {"Cargo.toml": "...", "params.schema.json": "...", "src/lib.rs": "..."}}` | events: `line` for each line of the compiler, `problem` for what is wrong with its place, then one `result` with `ok`, `fingerprint`, `signature` and `sha256`, or with `error` and a `reason` (`check`, `compile`, `timeout`, `refused`, `cancelled`, `builder`) |
| `POST /check` with the same | at once, also while something is built: `fingerprint`, `name`, `version` and `problems` |
| `POST /replay` `{"files": {...}, "captures": [{"inputs": {...}, "images": {"image": "<base64>"}, "params": {...}, "output": {...}}]}` | the same, and before `result` an event `page` for each capture: its `index`, the `output`, whether it is `equal` to the one it had and where not (`diff`), or the `error`. Without an old `output` there is only the new one |
| `DELETE /job/{name}` | ends the build or replay that was asked for with this name in `X-Job`, also while its body is still coming (that one is answered with 409) |
| `GET /program/{fingerprint}` | the program, with a receipt in `X-Receipt` |

A problem is of the compiler (`source: compiler`, with its `code` and its words) or of `glue check` (`source: gateway`, with a stable `code` and the `values` its sentence needs). Lines and columns count from 1, a column is a character. A `fix` is there only when the compiler is sure of it, and never for the head of the function, up to the line that opens its body.

`glue vendor` does not offer a crate with a macro that could write unsafe code around what a function gives it, and names the macro.

A body that is not `Content-Type: application/json` is a 415. It does one job at a time and answers 429 meanwhile, before it reads what is asked. A replay may have 160 MiB with its images, everything else 2 MiB; more is a 413. Run it in a container of its own, without network, with a user of its own, a read-only root and limits on memory and processes, and give it no secret but the key.

`glue publisher` turns a program into an image and pushes it. It has the account of the registry and the same key, and takes only a program with a receipt of the last hour:

```
glue publisher --registry registry.example/archaic --registry-auth-file /run/auth --key-file /run/key 8000
```

`POST /publish` with the program as the body and its `X-Receipt` answers `{"image": "<repository>@sha256:...", "catalogue": "...", "fingerprint": "..."}`. It does one at a time and answers 429 meanwhile, and 504 when the registry takes longer than three minutes.

Both have an image, built from this repository:

```
docker build -f images/glue/Dockerfile --target builder -t glue-builder .
docker build -f images/glue/Dockerfile --target publisher -t glue-publisher .
```

A compiler can read whatever is in its image, so the builder's holds Debian, the toolchain, `glue` and the sources a function can use, and `images/tests/glue.sh` fails on any other file. What a function can use is in `images/glue/offered/Cargo.toml`. Start each with `--read-only`, `--cap-drop ALL`, `--security-opt no-new-privileges`, a user of its own, `--memory-swap` the same as `--memory`, and

| | memory | processes | processors | writes to | network |
|---|---|---|---|---|---|
| builder | 18944 MiB | 2048 | 4 | `/work`, a tmpfs of 2 GiB that is its user's and mounted `exec` | an internal one, with no way out |
| publisher | 512 MiB | 128 | 1 | nothing | the registry |
| a function | what its label says: 2304 MiB, with an image 4736 | 256 | 1 | nothing | an internal one |

The images have `--closed` in their entry point: started without one of these walls they name it and end, also under a deployer that knows nothing of them. The builder, and a function without images, end on a network that leads out. They look once, when they start: a network that is added to a running container is not noticed. The limits are read from cgroup v2, and a machine without it can't run them. Outside of a container `glue serve` and `glue builder` run without `--closed`.

The machine itself is on its internal networks too. A function can open no connection at all, but the builder's own process could reach whatever listens on every address of the machine. A rule closes that, for the subnet `docker network inspect` shows:

```
iptables -I INPUT -s <subnet> -j DROP
iptables -I INPUT -s <subnet> -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
```

`/work` keeps the last 16 programs. It may outlive the container: an image with another compiler or other sources begins anew. When it is full, a build says so.
