#!/bin/bash
# Step 6: run archaic-recipes on the first 50 pages of one pre-1900 shard and compare with the shipped pipeline's ALTO for the same pages.
# Starts nothing: layout, PERO, vLLM, TATR and pass_service must be up, and SERVICES must map them (see recipes/printed-docs/services.example.yaml).
# Model servers: services/models/ (supervise.sh starts layout, PERO and TATR).
#
#   SHARD=<shard>.parquet SERVICES=<services.yaml> [SHIPPED=<dir|tar>] [BNE_OUT=<dir>] [OUT=/tmp/q-e2e] [PAGES=50] oracle/run_e2e_gpu_host.sh
#
# Where the shipped ALTO of a shard is (run_bne5.py): its per-shard output dir <OUTB>/<theme>-<NNNNN>/<pid>.alto.xml (OUTB = $BNE_BASE/out3, or
# $BNE_BASE/dry/<theme>-<NNNNN> for a DRY_PAGES run), and the shipped tar bne-<theme>-<NNNNN>.alto.tar.gz (kept under $BNE_BASE/held or
# held_desc when held; otherwise uploaded, fetch it with the handoff skill by its key from links.jsonl). <theme>-<NNNNN> is the shard file name
# without "-of-NNNNN.parquet" (e.g. theme-00003-of-00040.parquet -> theme-00003). With SHIPPED unset this script looks for either under BNE_OUT
# (set it to $BNE_BASE); a tar holds the whole shard, so only the pages archaic-recipes processed are compared (--subset).
# QWEN_TOKENIZER: the Qwen3-VL-8B tokenizer.json. read_lines needs it; without it every page fails.
set -euo pipefail
: "${QWEN_TOKENIZER:?QWEN_TOKENIZER: path to the Qwen3-VL-8B tokenizer.json (without it every page fails at read_lines: the Qwen tokenizer is needed)}"
: "${SHARD:?SHARD: the pre-1900 parquet shard}" "${SERVICES:?SERVICES: services.yaml}"
OUT=${OUT:-/tmp/q-e2e}; PAGES=${PAGES:-50}
cd "$(dirname "$0")/.."
cargo build --release -p archaic-recipes-cli
BIN=${CARGO_TARGET_DIR:-target}/release/archaic-recipes
rm -rf "$OUT"
"$BIN" run recipes/printed-docs/recipe.yaml --input "$SHARD" --only "$PAGES" --out "$OUT" --services "$SERVICES" --usage "$OUT.usage.jsonl" || echo "archaic-recipes run reported failed pages, see $OUT/summary.json"
if [ -z "${SHIPPED:-}" ]; then
  tag=$(basename "$SHARD" .parquet); tag=${tag%-of-*}
  : "${BNE_OUT:?SHIPPED unset: set SHIPPED, or BNE_OUT to the run_bne5 base dir to search}"
  SHIPPED=$(find "$BNE_OUT" \( -name "bne-$tag.alto.tar.gz" -o -name "bne-$tag-v44.alto.tar.gz" -o -type d -name "$tag" \) 2>/dev/null | head -1)
  : "${SHIPPED:?no shipped ALTO for $tag under $BNE_OUT: fetch the tar with handoff and pass SHIPPED=}"
fi
echo "shipped: $SHIPPED"
uv run oracle/compare_shipped.py --ours "$OUT" --shipped "$SHIPPED" --subset | tee "$OUT/compare.txt"
