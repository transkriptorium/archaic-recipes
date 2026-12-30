# Changelog

## Unreleased

### archaic-recipes-core (an output that comes from outside)

- **`Recipe::given(&[(step, port)])`** turns each named output into an input of the recipe, `given.<step>.<port>`, of the same type. What read the output reads the input; the step is left out, and so is every step that only fed it (a step nobody reads calls no service). The host puts a value in each such input for each page, as for any input; a page without it fails and names it. Refused, by name: an unknown step (`UnknownNode`), an unknown port (`UnknownPort`), a pool, files or file output (`WrongType`), another output of the step that a staying step still reads (`StillRead`), an input of that name already there (`Taken`). With nothing given the recipe is returned as it is. Use it on a resolved or composed recipe: a step of a recipe used as a step has the id `<step>--<inner id>`, for example `read--find`.
- **`gives` and `needs` on a step**: lists of words (lower-case letters, digits, `_`) that the engine carries and does not understand, for a host that stands in for steps. Left out of the written recipe when empty, so recipes written before read and write the same bytes.

### archaic-recipes-core (a choice that nobody made is named by the parameter a person can set)

- **`Recipe::not_chosen()` of a composed recipe names the outermost parameter.** A step that is a recipe gives its inner parameter from an outer one (`model: ${params.words_model}`); what waits for a choice is now said as `words_model`, over any depth, not as the inner `model`. A parameter that has a value of its own in the step is not waiting. One that no outer recipe hands up is named with its step, `model in step `join``, so that a refusal says where it is.
- Two steps of one inner recipe that wait on different outer parameters are one entry that waits for both: both names come back. One chosen and the other not is "not chosen", not a clash of two models; two different chosen models under one key are refused as before.

### archaic-recipes-core (a parameter that chooses a model of a service)

- **`values_from: {models_for: <service>}`** on an `enum` parameter, in place of `values`: the value is one word, `<source>:<name>@<version>`, that the host checks against its catalogue. The engine takes any word without spaces or control characters. Written with `values`, or on another type, it is refused (`BadDecl`).
- **`${params.<name>}` in an entry of `models:`**, for `model`, `version` and `source`. A recipe that is used as a step gets it from the step's `params`, so the choice passes up to the outer recipe like `model` of any step. A name that is not declared is `ParamError::Undeclared`.
- **`task`**, optional, in `values_from`: the choice is among the models of one task of the service (one service may serve more than one). Any other key is refused.
- **Nobody has chosen yet.** With `values_from` the default may be `null`: a recipe of a public pack need not name a model. It reads, is listed, composes (also as a step whose outer recipe passes `null` on) and passes `check`. An entry of `models:` that a step names keeps the text `${params.<name>}` where the choice would stand. `Recipe::not_chosen()` names the parameters that wait, of a resolved or composed recipe; a host refuses a run with `ParamError::NotChosen` ("choose a model for `<name>`"), and `archaic-recipes run` does so. A mistake is an `Err` of `resolve`, as before, so a host tells "waiting" (`resolve` is Ok, `not_chosen` is not empty) from a mistake. A host that plans from the defaults alone must leave out entries that are not chosen (`ModelReq::model` still reading `${params.`).
- Recipes written before read and write as before: the new fields are left out when they are not set. `ParamDecl` has a new field, `values_from`.

### archaic-recipes-run and archaic-recipes-core (a service can take and give a page document)

A contract service may now declare `tsdo` as an input (for `request: json` and `multipart`) and as an output. The engine carries the document as JSON and does not read it; `TransformSet::read_tsdo` (default: reads nothing) is the host's reader, called where the answer arrives, so that an answer that is no page document fails the step of the service, named in the error, and not the step that opens it later. The size limit of a service's answer applies as to any other. A service input called `params` is refused by the check (the settings go under that name). `docs/service-block.md` says how to make such a service.

### archaic-recipes-core (what the editor connects by itself)

`fits::between_while` and the new `fits::input_for`, `fits::pick` and `fits::apart` decide what a step added to a recipe is connected to, by three rules and no other.

- The input that takes the wire a step is added after is the one of that type called as the wire is called (`find-blocks.regions` goes into `regions`), else the first, as before. A step with two inputs of one type could be given the wrong one.
- A wire that is called as another input of the step is called is kept for that input, unless it is all there is.
- Of page documents (`tsdo`) only: when more than one wire called as the input fits, those that are an older state of another are left out. A step that takes a wire and gives it on under the same name and type (`read` takes `page` and gives `page`) makes what it took an older state when its own output is one of the wires. It goes by who takes what, not by where the steps stand: two pages that do not come from each other stay both, and the choice stays open. Two inputs that would both be given one wire by this rule are given neither.

Over the recipes we run the connections change in 139 places of 5 945: 134 are the first rule (two inputs of one type: a wire goes to the input called as it is), 5 are the third (a page document that has a newer state).

## 0.20.0

A step can be another recipe, and a page can give one whole file, such as a spreadsheet. A recipe that uses neither does what it did.

### Breaking

For recipes, one thing: the command line refuses an output called `composition`, as this is the name of the file in which a page of a composed recipe says how it was made. The others are for programs that use the crates.

- `NodeKind` has `Recipe`, `PortType` and `Value` have `File`, and `CheckError` has `NotComposed`: a `match` over all of them needs one arm more.
- `PortDecl` has the field `internal`: a program that writes one out in full has to name it. `false` is what there was.
- A host that wants recipes as steps calls `Recipe::compose` before `check`. One that doesn't goes on as before, and `check` refuses a recipe with such a step, naming the step.

### archaic-recipes-core, archaic-recipes-run, archaic-recipes-cli (a file output)

- A new port type `file`: one file of a page made whole in memory (`Value::File(FileData)`: bytes and an extension from the fixed list `FILE_TYPES`, at most `MAX_FILE_BYTES`, 256 MiB). A recipe output of this type is written as `<page>.<output>.<ext>` by the outermost recipe only, like any other output: atomically, before the page's marker, counted by resume and `--force`. The extension never comes from the data. A service cannot return one. Beside it the page writes `<page>.<output>.file.json`, which names the file: `--force` and a second try remove an old file of this output only by that name, never by a pattern, so a file of the same output with another extension that somebody put there stays.

### archaic-recipes-core

- A step may be another recipe, in its exact version (`recipe:` and `version:`). `Recipe::compose` puts its steps into the graph, leaves out what nobody asks for and returns the `Part`s for showing it as one step. An output may be `internal: true`: only a recipe that composes this one can take it; run itself, the recipe leaves it out with the steps that only fed it. **Only `Recipe::compose` drops an internal output; `resolve` does not.** So `check` refuses an internal output that it sees (`NotAnOutput`), and a program that calls `resolve` and `check` is told to use `compose` instead of writing the output for every page. A recipe may declare an internal output only when every caller (the gateway, the CLI, any host) calls `compose`. `CheckError::NotComposed` for a recipe step that was not put together. A recipe without such a step is what `resolve` gives, as before. A recipe step refuses what it has no use for (`concurrency`, `retries`, `model`, `uses`, headers and the like), ids with `--` are refused in recipes that are put together, an inner recipe that is half written is an error and never a panic, and the size limit (500) is counted while recipes are put together, not after.

### archaic-recipes-cli

- Composed recipes in `run`, `check` and `requirements`; `--recipes <dir>`; `composition.json` and `summary.json` name the inner recipes with their versions and values, and each page writes `<page>.composition.json` with the fingerprint of the steps and values it was made with: a page is done only with today's, and finished pages without it are refused unless `--force`. A step's id is refused after composing as `check` refuses it (`input`, `output`, empty), and with a `-` at its start or end.
- Each composed recipe wants an `--out` of its own. A recipe written flat that shares the folder takes the stamp `<page>.composition.json` from the pages it writes, but only when the file is such a stamp and never by its name alone.
- `--force` does not write over a file that has the very name of a `file` output and that no note of ours names. The page fails and says so: remove the file, or choose another `--out`.

### archaic-recipes-run, archaic-glue

- The words for the types of data tell the two pages apart: "page (ALTO)" and "page (TSDO)". The limit of `lines.policy`, a number from 0 to 1, has no unit any more. It says with `x-when` that it counts only when `mode` is `below`.
- `params.schema.json` of a glue function may say in one word what the function is for (`x-for`), beside its `title`, so that a host can put it beside other steps of its kind.

## 0.19.0

### archaic-recipes-run

- A host that watches the calls to a service (`CallWatch`) can also hear which server each call went to and how it ended: answered, failed or given up. `started_at` has the address and a `CallEnd`; a host that has only `started` works as before.

## 0.18.0

- `params.schema.json` of a glue function may say what a number counts (`x-unit`) and have a word for each value of an `enum` (`x-values`), in English and again under `x-es`. A form can show them beside the field.
- The public transforms `pero.lm`, `lines.policy` and `pero.to_doc` have a title and one sentence on what they do, in both languages, their options such units and words, and `x-for` says what a step is for.

## 0.17.0

### Breaking

- A step's `id` has letters without accents, digits, `-` and `_`: `check` refuses others. The id stands in front of everything a step says, and one with a colon in it could pass for more of that.

### archaic-recipes-run

- **What a service answers has a limit.** It is read up to 64 MiB, and not further: "the answer of `reader` is larger than 64 MiB". Until now a server that never stopped sending, or one that was broken, filled the memory of the host. Such an answer is not asked for a second time. When the client unpacks answers (gzip), the unpacked size counts. In the services file `max_answer_mib` sets it for one service; in a host, `Pool::answer`.
- An answer that would take more than eight times this limit as values is refused before it is parsed: 64 MiB of `0,0,0,` would take some 2.5 GB.
- `service::call` takes the limit as its last argument.

## 0.16.1

### archaic-recipes-core

- `fits` is quicker with long recipes: `sources` takes 2 ms with 500 steps where it took 110, and `between` 0.1 to 0.6 s where it took 2 to 2.6. For every wire that was tried the whole recipe had been copied.
- `fits::between_while` is `between` with an end: it asks before each step it tries whether to go on, and says whether it tried them all.
- Fixed: `fits::sources` and `between` did not look at steps that the default settings switch off. A wire from such a step fitted that has nothing to pass on, or passes on one that leads nowhere. `Source` has `by_default` for what comes up then, beside `problems`, and `fits()` asks for both. A program that makes a `Source` or a `Between` itself has to name the new fields.
- `fits::Between` has `needs`: the options that the step can't do without.
- `check` refuses a step with the id `input` or `output`, as wires and errors call the recipe's own ends so.

### archaic-recipes-run

- `pairs`: which page image goes with which page document, by name. It was in the command line, which works as before; a host that takes both can now use the same rules.
- Fixed: a service could not be called with a param that has a letter outside ASCII, such as `ñ`. In the header `X-Params` it is now written as `\u00f1`; no service has to change for it.
- `TransformSet::why_unknown`: a set can say more of a transform it does not have, such as which versions there are. The command line shows it; until now it printed only the engine's own word for the error.
- Params of more than 64 KiB are refused before a service is called, with words. Until now a server broke the connection or said nothing.
- `UsageEvent` says in its documentation how to add up `ms`: a call that a transform makes of a service is in the transform's own time already.

### archaic-glue

- `call_here` calls a function that is linked into a host and holds it to what it may have as a service: 60 s, 8 MiB of JSON in, 64 KiB of params, 64 MiB of images, 8 MiB out, and four calls at once, two with images (`TIME_MAX`, `JSON_MAX`, `PARAMS_MAX`, `IMAGES_MAX`, `OUTPUT_MAX`, `at_once`). The errors are the same to the letter. What can't be the same is in `docs/glue.md`: **`process::exit`, `abort` and a stack that is used up end the host**, a `static` keeps its value from call to call, its memory is not held, a call that never ends keeps a thread, a processor and its turn, and what it prints is in the host's log. When all turns of a function are lost, calls say so, at the latest 20 s after the last turn was lost; `never_ended` says which these are.
- An output that is nested more than 120 levels deep is an error of the function in both tiers, found before anything reads or drops it. Params have a limit of 64 KiB in both.

### archaic-glue-cli

- **`glue serve` answers what the function itself did with 422 and no longer with 500** (`failed`: its own error, a panic, a crash, more time or output than it may have). The engine tried such a call again, and it gave the same. 500 (`service`) is left for what is the service's fault.
- A call may bring 8 MiB of JSON, 1 MiB until now. The memory of the container stays as it is.
- `glue check` refuses a function that prints (`print_not_allowed`), or that leaves something behind for the next call: a `static` that can change, or a thread (`state_not_allowed`). Its own tests may do both.
- A call that gets no turn within 20 s is answered with 503, `busy`. Until now it could wait longer than anybody waits for an answer.
- `serve::BODY_MAX`, `IMAGES_MAX` and `CALL_TIME` are gone; `archaic-glue` has them.

## 0.16.0

**Update archaic-deploy to 0.6.0 first**, then use the images of this version: an older one starts none of them.

### Breaking

- `GlueFn::inputs` is a list of `Input { name, kind, optional }` and no longer of pairs.
- The catalogue entry of a function says `closed`, and has `params_schema` and `optional`: an archaic-deploy that does not know these refuses it, and one that does refuses an entry without `closed`.
- `Request` of a contract has the new variant `Multipart`.
- `glue serve` fetches no images any more, and has no `--images-from` and `--image-max-mib` (`GLUE_IMAGES_FROM`, `GLUE_IMAGE_MAX_MIB`): the image comes with the call. So no function needs a way out of its network, and with `--closed` none starts with one.
- Recipes that passed until now can be refused by `check`: a wrong option of `pero.lm`, `lines.policy` or `pero.to_doc`, and a `json` parameter whose `schema` has references, patterns or more than it may (see archaic-recipes-core).

### archaic-recipes-core, archaic-recipes-run

- A set can say which inputs of a transform a recipe may leave unwired (`TransformSet::optional`, `Catalogue::optional`). A step that also works without the page's image then fits a recipe that starts from a document; one that needs the image is refused by `check`, as before.
- A contract service can take an image and JSON in one request: `request: multipart` posts a form with the params first and a part for each input.
- `fits` answers what a program that draws a recipe asks: which source fits an input and what is wrong with the others (`sources`), which steps give a type (`gives`), which turn one type into another (`turns`), and which could stand between a wire and an input, with the sources of their other inputs (`between`). Each source is tried with `check`, so there is no second set of rules. For each input of a step between, `Feed` says which wire it gets, how many fit (none is not the same as several) and whether it may stay unwired.
- `Recipe::resolve_all` tells everything that is wrong with a run's parameters, the defaults among them, where `resolve` stops at the first. `resolve` is as before.
- A `json` parameter's `schema` may have no `$ref`, `$dynamicRef`, `$recursiveRef`, `pattern` or `patternProperties`, no `format` `regex` or `uri-template`, at most 32 levels and 5,000 values, and fewer with a large default. With references that double at each level 1 KB of recipe text took seconds and gigabytes, and patterns can do the same.
- `check` of a recipe with hundreds of steps one behind the other is faster; what it says is the same.
- The public transforms `pero.lm`, `lines.policy` and `pero.to_doc` declare their options, so that `check` finds a wrong one before the run. The words in Spanish are under `x-es`.

### archaic-glue

- An input that is an `Option` says so in `GlueFn::inputs`, in the signature and in the image's label (`optional`).

### archaic-glue-cli

- The catalogue entry of a function says `closed`, without which archaic-deploy starts no such image, and has the schema of its params.
- A kept input of a replay brings the page's images (`images`, base64), as the builder has no network. The builder refuses what is too large, and whoever comes while a job is on, before it reads the body. Its container needs 18944 MiB, 512 more than before.
- `glue serve` refuses a form that can be read in two ways: a part without its empty line, a part with two names, anything behind the last mark. The JSON of a call has its limit of 1 MiB also beside images.
- `glue builder` reads only bodies that are `application/json`, and ends a job by its name also while its body is still coming (409).
- `glue check` refuses a name that leaves no room for the version behind it in the name of its service (58 characters in all).
- The lines of a build show no folder of the builder, neither the job's nor that of the offered sources.

## 0.15.0

### Breaking

- `CheckError` has the new variant `ModelName`: a host that matches on all of them has to name it (see archaic-recipes-core).
- `glue check` asks for `edition = "2024"`: a function of an older one has to change its `Cargo.toml`.
- `glue builder`: the `result` of a replay has no `results` any more, each capture comes as an event `page`.

### archaic-recipes-core

- `check` refuses a `models:` entry with the name of another service also when no step names the entry. Once per entry, as the new variant `CheckError::ModelName`; until now it was `ModelService`, once per step.

### Images

- `images/glue/Dockerfile` makes two images: `builder`, which compiles functions and has nothing in it that is not public, and `publisher`. `images/tests/glue.sh` runs both closed, from the source of a function to its image answering a call.

### archaic-glue-cli

- As process 1 of a container `glue` collects what ends there. Compilers that were cut off stayed in the container's list of processes until it was full.
- `glue publisher` reads the receipt before the program, takes one publication at a time (429 meanwhile) and ends it after 180 s (504). A failure of the registry is a 502 that does not name it; the log does.
- The images start only closed (`--closed`): without a read-only root, without limits (swap among them, and where cgroup v2 doesn't show them), as root, with capabilities, or on a network that leads out where none is needed, they name what is missing and end.
- `glue builder` says when its folder is full, does not start on one mounted `noexec`, and keeps no program of another compiler or other sources.
- `glue check` asks for `edition = "2024"`, and refuses the attributes `link`, `path`, `crate_name` and `crate_type`. In an older edition a block for the linker needs no `unsafe`, so the ban on unsafe code did not cover it.
- The step that compiles a function writes only in the function's own folder. A macro of an offered crate runs in that step and could change the compiled dependencies, which the last step reads.
- A program that would load a library beside the C library and those that belong to it, from another place or by another loader, is refused: when it is built, when it is pushed and when `glue serve` starts it.
- `glue vendor` also refuses crates with macros that write one of the attributes above, and names the procedural macros that use files, programs, connections or the environment.
- `glue builder` says what is wrong with a place (`problem`), why nothing came of a build (`reason`), what a function gives now for each capture (`page`), and answers `POST /check` at once. A build or replay can be ended by its name. `result` of a replay has no `results` any more.
- Fixed: `glue build` without `--registry` builds and pushes nothing, as documented; it ended with an error.
- `glue check` reads `params.schema.json` as the macro does. No function can be called `builder` or `publisher`.

### archaic-glue-macros

- `params.schema.json` may have `x-es` with a `title` and a `description` in Spanish, for the whole and for each param, as the steps of a recipe have them. Titles and descriptions are texts of 200 and 2000 characters at most.

## 0.14.0

### archaic-recipes-cli

- Two recipes on one `--out`: a page that the first was killed on, and that a recipe with a single output then finished, counted as done for the first, though its other files were old or missing. It no longer counts as done, and is run again. If the second recipe's result differs from the first's, as is normal with two recipes, the page then does all its work and fails with "... is already there with other content", in every run, until you remove that file or use `--force`. Nothing is overwritten. Pages that an older version finished in this way still count as done. To find them, look **before the first run with this version**, for a recipe that writes `<page>.alto.xml` and, say, `<page>.regions.json`:
  - A page with an ALTO and no JSON is one of them: `for f in *.alto.xml; do [ -e "${f%.alto.xml}.regions.json" ] || echo "$f"; done` in the output folder.
  - A page with a record in `.archaic-open/` and an ALTO may be one, with a JSON of an older run. The next run removes these records, so note the names first. Such a JSON is much older than its ALTO: one run writes both within seconds.
  - Delete the ALTO of these pages, and their old JSON, and run the recipe again; `--force` would run every page again.

### archaic-recipes-core

- A service step can name the model it works with (`model:`), as a model-calling transform does. The `models:` entry says for which `service` it is and, for the deployer, its `source` and `version`. Two models of one service are two servers, each under the entry's name in the services file. Recipes without it read, check, run and serialise as before.
- `check` refuses a `models:` entry that has the name of another service, as its server would be looked up as that service's. An empty `version` is refused when the recipe is read.

API changes: `ModelReq` has the fields `service`, `source` and `version`, `CheckError` the variant `ModelService`. A service step with `model:` was accepted and the model ignored until now; its entry needs `service:`.

### archaic-recipes-run

- An error of a service quotes the start of what it answered, up to 512 bytes: `service returned 422 Unprocessable Entity: {"error": ...`. The text is the service's own and can quote a page, so a host that shows errors to others must not pass it on.
- Floats in JSON are read with every digit (serde_json's `float_roundtrip`): one of many digits could change in its last one. It holds for the whole program that links this crate.

### archaic-ports, archaic-glue and archaic-glue-cli

Glue functions: a step of a recipe written as one plain Rust function. New crates; the engine does not depend on them. `docs/glue.md` describes them.

- `archaic-ports` has the types such a function takes and gives (`Lines`, `Regions`, `PageRef`, `Table`, `ImageRef`, `Inline`). An image travels as an https link; the host fetches it and hands the function its bytes. They can grow: each is made with `new`, and a function that changes the values it got gives back the fields it does not know.
- `archaic-glue` has the attribute: `#[archaic_glue::function]` registers a function under its name and the version of its crate; a host lists its functions in a `Registry`, where the same name twice is an error. (A build of main between #41 and #44 had `find`, `registry` and `check_registry` instead, and linked `linkme`: list the functions in `Registry::new`.) `params!` makes the type of its params from `params.schema.json`, which may declare numbers, whole numbers, texts, one of some texts, and yes or no; every call is held against it. An error names the field, and the function describes itself as OpenAPI 3.1. A host in the same process and a service call it with the same bytes and get the same, every digit and the order of keys included.
- `archaic-glue-cli` is the program `glue`: `new`, `sync`, `check`, `vendor` and `build`, and three services. `serve` answers for one function: it starts the function's own program for each call, behind walls, with nothing but its input and its output, and fetches the images it needs from the places it was told. `builder` compiles and replays functions that people type on a website behind the same walls: no network, no files but its own, limits on time, memory, output and size. `publisher` takes only a program with the builder's receipt and pushes it as an image over the registry's API; no Docker is needed anywhere. Needs Linux 6.2 or newer, and does not start without it.

## 0.13.0

A host can see the page as it was after each step. Off by default; without it nothing changes, and with it no result does.

- New: `RunOptions::steps`, a `StepSink` that is told of every step of every page: how it ended, what it gave, the page after it, and the wire it worked on, which is what its changes are measured against. It is asked on a thread of its own. A slow host loses steps: at most 256 wait for it, and about 256 MiB of them. They hold no images, no recognition matrix and no requests made ahead. The run never waits for the host, and does not fail when it does.
- `StepSink::end` names every step the host did not get, and why: it was too slow, it panicked, or the run was dropped, which drops at once what still waits. It is also told when no thread could be had.
- A step that works line by line or region by region (`each:`) also tells how many of its units are done, and every two seconds the page half way with the ids that are still open. When it streams from another such step, that one is told first, as it was at the same moment.
- New: `TransformSet::shown` and `TransformSet::page_state`. The set that knows a type says whether a value of it is shown as a page or beside one, and makes the page, with the ids the step gave and the ids they came from. `steps::check` names every output of a recipe whose type nobody can show, `steps::one_of_many` the steps that give several pages and which one is shown.
- `run --steps <dir>` writes the pages to an empty or new folder. The run and its `summary.json` are finished first; then it waits for the last pages, a minute at most without a new one, and names those that are missing. `check --steps` refuses a recipe they can't be written for.

API changes: `RunOptions` has the field `steps`, `CheckError` the variant `NoState`, and `AnyPool` the method `without_requests`.

## 0.12.0

A recipe can say what travels between its steps and which models its services run. All new fields are optional and change no run and no output; a recipe without them serialises as before.

- Every port type has words in English and Spanish: what it is, its format, how many there are and what one item holds. `Recipe::about` gives them; a recipe that means something narrower says so in `types:`.
- `service_models:` lists the models a service runs by itself, with an optional `licence` and `when`. It is only a statement: no run, check or deployer asks for them, unlike `models:`.
- An input or output may have a `title`, and an entry of `models:` a `licence`.
- A node may name `layout` in `uses:`.
- `check` refuses bad texts in all of these, a service model without a name or title, with an empty one or with a `when` that is no condition, and words for a type that does not exist.

A recipe with a `licence` under `models:` or with `uses: [layout]` needs this version or a newer one: an older one refuses it. That includes the `archaic-recipes` binary that archaic-deploy calls: update it before such a recipe reaches it.

API changes: new types `TypeWords`, `Field` and `ServiceModel`, new methods `Recipe::about` and `PortType::name`. `Recipe`, `PortDecl` and `ModelReq` have new fields, so code that builds them field by field needs them. `CheckError` has the variants `BadServiceModel` and `UnknownType`.

A host program can count calls:

- New: `Pool::watch`, an optional `CallWatch` that is told when each call to a service or a model starts and ends, for a host that counts them. It also hears the calls that go to `VLLM_URL` or `LAYOUT_URL` in the place of its service. Without one nothing changes.

## 0.11.1

- The memory budget also covers the reading of a page's document. A step that has to read one in `needs` says beforehand what that takes, with `TransformSet::reading`; it is reserved before `needs` is asked and then changed to what the page needs. A document that is too large for the budget is refused before it is read.
- One page at a time reads its document, for at most the time of a service call (`timeout_secs`, `--timeout-secs`), counted from when it asks for a thread; then its page fails. Its thread cannot be stopped and keeps its memory until it ends. Pages that read none have no such limit, and do not wait for it if they fit.
- New: `TransformSet::reading`, with a default of 0 that leaves a host as it was, and `TsdoDoc::name` and `TsdoDoc::bytes`. A `TransformSet` that wraps another must pass `reading` on.

## 0.11.0

A recipe can explain itself to people. All new fields are optional and change no run and no output; a recipe without them serialises as before.

- A text is a string, or a map from language code to string.
- A recipe may have a `title`, a `doc` and `stages`; a node a `title`, a `doc` and a `stage`; a parameter a `title`, a `when` (when it counts; no run reads it) and, for an enum, `value_titles`. A parameter's `doc` may now be in several languages too.
- Texts are plain text; whoever shows them must escape them.
- `check` refuses empty and overlong texts, hidden characters, bad language codes, stages that are not declared or declared twice, and titles for unknown values, and a parameter's `when` that is no condition or uses an unknown parameter or its own.

A recipe that already had one of these keys with another meaning, which older versions ignored, can now fail to load or to pass `check`.

API changes:

- New types `Text` and `Stage`. `Recipe`, `Node` and `ParamDecl` have new fields, so code that builds them field by field needs them.
- `ParamDecl::doc` is a `Text` instead of a `String`; `doc.get("en")` gives the string.
- `CheckError` has the variants `BadText`, `UnknownStage`, `DuplicateStage`, `UnknownValue` and `BadParamWhen`, and `RecipeError` has `Text`, for a text of the wrong kind.
- `Recipe::values` gives the values of a run with its defaults; `Node::active` and `ParamDecl::active` say whether a step or a parameter counts with them, as `resolve` decides it.

## 0.10.0

One page to many files, page images with their documents, and one transform without a recipe. The README describes each.

- A transform can make many images of a page. They go to an output of type `files`: `<page>/<name>.png` each, and a list `<page>.<output>.jsonl` with a row per item in page order. One failed item does not fail its page.
- A memory budget, one per process: a page of such a step waits until what it says it needs is free. By default half of the machine's memory or of the container's limit; `--memory-budget` sets it. The engine counts the input files itself. `summary.json` gets `items` and `memory` for these recipes, and the last lines of a run compare the budget with what the process used.
- A run that was killed is finished by the next one, whatever has changed in between: a small record per unfinished page in `--out/.archaic-open/` says which files are a run's own. This holds for all recipes. After a change of the recipe's outputs a page can fail because an older result is in the way; the README says what to do.
- A recipe may take a page document (`tsdo` or `alto`) beside the page image. Documents are found by name beside the images or where `--tsdo` says. Names are all that is compared, so two books with the same page names pair without a word; a run therefore starts with one pair as an example. Pages without a partner are named and not run.
- `archaic-recipes block <name>` runs one transform by its name, or prints its ports and options, how to run it and what it writes. Without a name it lists the transforms.
- Outputs of type `text` and `tsdo` are written too. A recipe without the output `alto` resumes by its last `files`, `text` or `tsdo` output.
- `check` holds a step's `params` against the options its transform declares.
- A run stops before it writes anything if a name it would write or delete is one of its input files.
- `--services` is only needed by a recipe that calls services.

Changed for existing recipes:

- A run in which no page was run ends with exit code 1, unless all pages were already done. An empty input folder is such a case; it ended with 0.
- Only one run at a time may write to a local `--out`; a second one stops at once with exit code 2. For S3 and SFTP the README says what to watch.
- A file in `--out` that has the name of a result and other content, and that no record or list shows to be a run's, is not overwritten without `--force`: its page fails and names it. Older versions wrote over it.
- A `summary.json` in `--out` that is not from a run stops the run with exit code 2, unless `--force` is given. Older versions wrote over it.
- With `--force`, a page whose old results cannot be removed fails; before, a line was printed and the page was run. So does a page with a side under 32 pixels whose empty ALTO cannot be written.
- A local `--out` holds a lock file, `.archaic-tmp/lock`, also after the run. It is empty and may show up in a listing or a backup.
- A page that comes twice in a parquet shard is run once, and the second row counts as a failed page.
- The last line says `N already done` where it said `N skipped`. `summary.json` still has `skipped`.
- In a recipe without the output `alto`: a page with a side under 32 pixels is run like any other, instead of getting an empty ALTO; `--force` leaves a `<page>.alto.xml` alone; and an ALTO in `--out` no longer marks a page as done.

API changes:

- New variants: `PortType::{Tsdo, Files}`, `Value::Tsdo`, `CheckError::{Many, BadParams}`. A `match` that lists all variants needs them. `CheckError::BadContract` can name the field `outputs`.
- `Catalogue` has the fields `many` and `options`, `RunSummary` the fields `items`, `waited_ms` and `items_in_flight_peak`.
- `TransformSet` has the methods `many`, `options`, `needs` and `start`, and `OutputWriter` the methods `begin_files`, `write_file` and `discard`, all with defaults. A transform that declares options or a many port gets `{}` instead of null when its node has no params.
- `run_with` takes `RunOptions` (timeout, budget, most items per page); `run_with_timeout` is as before, on `Budget::process()`.
- New: `Budget`, `Item`, `Items`, `Needs`, `End`, `Ledger`, `AnyTsdo`, `TsdoDoc`, `safe_name`, `file_names`, and `main_from` in the CLI crate.

## 0.9.3

`jpeg::decode` and `jpeg::decode_gray` decode a JPEG to the pixels Pillow 13.0.0 gives (`Image.open(..).convert("RGB")` and `.convert("L")`): libjpeg defaults (ISLOW IDCT, fancy upsampling), through the `mozjpeg` crate (MozJPEG 4, a libjpeg-turbo 3.x fork; Pillow's wheel bundles libjpeg-turbo 3.2.0), built statically from C with no cmake or nasm. Bit-identical to Pillow on the synthetic fixtures (4:2:0, 4:2:2, 4:4:4, progressive, grey, odd sizes; `tests/data/jpeg`) and on real pages. The `image` crate's decoder (zune-jpeg) differs by up to 4 levels on a few percent of pixels; use `jpeg::decode` wherever pixels feed a threshold.

## 0.9.2

- A transform's service-call usage record names the service it called: `service` (`"service": "segmenter"` in `--usage`); a node's own record has none.
- `run` leaves no extra output of a page that fails: `--force` drops a page's old `<page>.<output>.json(l)` with its ALTO before reprocessing it, and a page whose ALTO cannot be written after its extras were has those extras removed.
- API changes: `UsageEvent` has a `service` field.

## 0.9.1

- JPEG crops sent to a service are encoded with 4:2:0 chroma subsampling, as Pillow writes them and as the served models were trained and evaluated (the `image` crate wrote 4:4:4, so a layout service answered differently on some pages). The layout client was the only call site that encodes a JPEG: chat images are lossless PNG, and a contract service image body is the input file's own bytes. Quality and subsampling are one setting, `jpeg::QUALITY` (92, unchanged: the layout call's explicit `quality=92`, not Pillow's default 75) and `jpeg::SAMPLING`, encoded with `jpeg-encoder`.

## 0.9.0

- A transform's `Deps::service(name)?.call(&inputs)` sends the node's resolved params as `X-Params`, as a service node does (it sent `{}`).
- Each service call a transform makes is a usage record (`--usage`, and any `UsageSink`) on the transform's node and page, as a service node's call: `kind: service`, the `url` that served it, its time, its tokens and its failure. A transform's raw chat calls already counted toward its own record's tokens, as its typed ones do; a test now holds it.
- The CLI takes declared outputs besides `alto` and `source` when they are `json`, `layout` or `pero_result`, and `run` writes each beside the ALTO: `<page>.<output>.jsonl` (one value per line) when the value is a list, else `<page>.<output>.json`, before the ALTO.
- A malformed contract declaration is a `check` error, `CheckError::BadContract { service, field, why }`, instead of a panic in `catalogue()`; a contract named `layout` or `pero` no longer replaces the engine's own.
- API changes: `CheckError` has a variant.

## 0.8.0

- A transform calls contract services: its node lists them (`uses: [name]`) and the transform calls `Deps::service(name)?.call(&inputs)` in `apply` or `apply_unit`, through the same client as a service node (URL pool, fewest-in-flight spread, failover, the contract's headers and timeout, the node's `headers`, `timeout_secs` and `retries`). `check` refuses a `uses` entry that is not a declared contract service (`CheckError::UnknownUses`), and `Recipe::service_requirements` (so `archaic-recipes requirements`) lists it with the node's `concurrency`. `service::ServiceClient` is the client; service nodes now call through it too.
- Region selections: `AnyPool::with_region_selection` and `region_selection` keep named sets of regions on a pool, never rendered. An `each: region` node's `select` names one when the pool has it, else a region kind or class as before.
- API changes: `Deps` has a `services` field, `Node` a `uses` field, `CheckError` a variant, `AnyPool` two methods.

## 0.7.0

- A `json` parameter type: any JSON value, with an optional JSON Schema declared inline (`schema:`) that the engine validates the value against before any page runs (`ParamError::Schema` names the param and the failing path, e.g. `/book1/k`). The default is `null` (nothing given) or an object, and an object default must satisfy the schema; the schema itself must be valid. On the CLI, `--param name=@file.json` reads a file and `--param name='{...}'` takes inline JSON. A node's `${params.name}` carries the value whole, so a transform reads it as a `serde_json::Value`. `ParamDecl::schema` lists the schema beside `type: json`.

## 0.6.0

- Raw chat calls: `ChatClient::chat_raw`, `chat_raw_many` and `chat_raw_many_priority` send a whole chat-completions body (only `model` and `priority` set by the engine) and return the reply JSON whole, through the typed path's pool, failover, retries and timeout. Its `usage` counts toward the node's tokens. A prefetching client passes raw calls on. Clients that do not implement them answer an error.
- Several models per recipe: a node's `model:` names the `models:` entry its calls go to (`vllm` when absent); each entry is served by the services entry of the same name, with its own pool and `served_as`. `check` refuses a node naming an undeclared model (`CheckError::UndeclaredModel`), and `run` a model node whose services entry is missing. `transform::chats` builds one client per model, and `Deps::chat` is the node's.

## 0.5.0

- Contract services: a transform set declares services as data (`TransformSet::services()`, a `Contract` each: `path`, `request: image | json`, `inputs`, `outputs`, optional `headers` and `timeout_secs`), and the engine calls them through its one generic client, with the base URLs, the fewest-in-flight spread, retries and timeouts of every service. `catalogue()` lists them (`Catalogue::contracts`), so `check` types their nodes; a malformed declaration panics there. A service node's `path` may be left out when its service declares one; a node with no path for any other service is `CheckError::NoPath`. `service::call` takes a `json` flag (API change).

- `archaic_recipes_run::ctc_lm`: CTC prefix beam search with a character n-gram LM fused in (an ARPA file, gzipped or not, read once per process), the same algorithm and arithmetic as the decoder the fast tier was measured with; `relabel` gives every line of a PERO v2 result its decode as text, the words cut from the CTC alignment of that text. Each word's WC is its posterior over the final beam (scores softmaxed, summed over the hypotheses with that word at its place by a word-level alignment), and the beam's other words there become `ALTERNATIVE`s (`lm WC=x`): PERO `Word` has `alternatives`, which `pero_to_tree` writes. A class the LM lacks is logged once per LM and scored as `<unk>`, except the `neutral` ones (no LM cost, context unchanged). N-gram keys are packed into a u64 while the vocabulary fits a byte (heap of the 6,757-n-gram test LM: 428 KB to 179 KB). The public transform `pero.lm` (`params: {name, map?, neutral?}`, the LM at `$CHAR_LM_DIR/<name>.arpa.gz` or `.arpa`; `map` turns PERO classes into LM tokens) runs it on a PERO result and names the LM in the ALTO header (`Engine::lm`, a `processingStepSettings`).
- `headers_when` also takes `{if: <condition>, then: "<value>"}`: the value is sent when the condition holds, no header otherwise. `when` also takes `{any: [<condition>, ...]}`.

- PERO v2 service: a line's matrix and word alignment reach PERO's last greedy character when it falls past `logit_coords[1]` (2.5% of lines on a 500-page set, nearly always a final `.`), at most the line's 8 frames of right padding; `fx`/`fy` continue along the baseline. Same file as archaic-deploy's image copy.

- `archaic_recipes_run::align`: CTC forced alignment on the PERO v2 matrix (Viterbi over the blank-interleaved states), PERO's peak frame per character and `get_line_confidence`, equal to pero-ocr 0.7.0 on recorded synthetic cases (`tests/data/align_parity.py`), and full frame spans per character for word boxes that cover their last letter.
- `archaic_recipes_run::ink`: a line straightened along `fx`/`fy` within a per-frame band (the line polygon along the normal), binarised (Sauvola or Otsu); speckles, rules and components entering from a neighbour line are dropped; word spans snapped to the ink in frame space.
- A service node may send `headers` (e.g. `X-Logits: "true"`); a binary `application/x-pero-v2` reply becomes one `PeroResult` with its blob under `logits_blob` (`pero::read_binary`, `pero::blob`). `service::call` takes the headers (API change).
- `when` also takes `{ne: [a, b]}`.
- A service node may send `headers_when: {Name: <when condition>}`: the header is `true` or `false` after the run's params are resolved. A 404 on `/page/v2` fails the page with a message naming the PERO image fix, without a retry. The CLI reads a PERO result's `truncated` flag through `PeroPage`, so a v2 reply counts as well as a v1 one. A node may list `optional: [port, ...]`: those output ports may be left out of a transform's answer. A node that reads an omitted optional output is skipped for that page (no call, no error) and passes on the inputs that share a name with its outputs; what reads a skipped node's other outputs is skipped too. Any other output a transform leaves out still fails the page (`no value on <node>.<port>`). A name in `optional` that is not one of the node's `outputs` is a check error, and a declared recipe output left without a value by a skip fails the page. A header named in both `headers` and `headers_when` is an error.

## 0.4.4

- PERO v2 recognition matrix reworked after reading pero-ocr: per-frame page coordinates `fx`, `fy` (the crop is not rigid) replace `transform`, `stride`, `crop_w`; `logits_unavailable` for transformer models; `engine.model` required. Docs cite the pero-ocr lines.

## 0.4.3

- `archaic_recipes_run::pero`: the compact PERO page (`PeroPage`, v2 contract in `docs/PERO_V2.md` and `docs/pero-v2.schema.json`, with an opt-in pruned recognition matrix), its conversion from the v1 reply and `pero_to_tree`, which rebuilds the ALTO v2 tree PERO wrote. `archaic_recipes_run::tree`: the ALTO element tree with its parse and serialise. No behaviour change.

## 0.4.2

- `requirements` also lists every service called and the recipe name.

## 0.4.1

- Fix: the chat client sent the model name `default`, which a real vLLM answers with 404. A recipe now declares `models: vllm: {model: ...}` (checked; `archaic-recipes requirements <recipe>` and `Recipe::model_requirements()` expose it), the run sends that name, and a services entry `vllm: {url, served_as}` maps it to the name the server uses.

## 0.4.0

First public release of the recipe engine.

- Recipe model: a versioned graph of nodes (service calls and transforms) with typed ports, run parameters and conditional nodes, checked before any page runs.
- Runner: concurrent per-node execution with retries, per-call timeouts, several servers per service with least-in-flight balancing, usage and stats logs.
- Service clients: PERO, PP-DocLayout and an OpenAI-compatible chat client (vLLM).
- CLI: `check` and `run`, with local, S3 and SFTP input and output, resumable runs and a summary.
- A host adds its own transforms through the `TransformSet` seam (`archaic_recipes_cli::main_with`).
- `examples/pero-basic`: an end-to-end recipe with the public transform `pero.to_doc`, tested against a recorded PERO reply.
- Model-server scripts for PERO and layout, and a supervisor, under `services/models`.
