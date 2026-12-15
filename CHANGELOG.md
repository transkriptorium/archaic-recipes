# Changelog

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
