"""The environment the pass service exposes at GET /_env and the recorder checks: an allowlist, nothing else leaves the process."""
# every env var the Python passes read, with its default (None = unset); a recording must run on these. TG_*, TM_*, BG_* beyond this list must be unset.
KNOBS = dict(
    ABBR_BLOCK='10', ABBR_CHUNK_PAGES='25', ABBR_COUNT_TOKENS='0', ABBR_DUMP=None, ABBR_INFLIGHT='3', ABBR_LANGS=None, ABBR_LORA_DIR='', ABBR_MIN_WC='0.5',
    ABBR_PROMPT_LAYOUT='r5', ABBR_SCHEMA='r5', ABBR_YIELD_OFF_HOURS='0-7', ABBR_YIELD_TO='', BC_BETWEEN_MAX='1', BC_CONT_GAP='1.8', BC_LEFT_FRAC='0.12',
    BC_MIN_AFTER='4', BC_MIN_GAP='300', BC_NEED='3', BC_RULE_BACK='3', BC_SPAN='0.5', BC_WIN='3', BG_CHAIN_ONLY='1', BG_INK_TOKENS='0', BG_OVERRIDE=None,
    BG_PEN_CC='1', BOOK_GATE_FREE='0.5', BOOK_GATE_LPR='8', BOOK_GATE_MULTI='0.5', BOOK_GRID='1', BOOK_GRID_PAD='0.12', BOOK_HRULE='0.5', BOOK_PAD='1.1',
    BOOK_ROW_RULES='1', BOOK_SPLIT='1', BOOK_VLM='1', CELL_FAIL_MAX='0.02', COMP_TITLE=None, CONT_DEBUG=None, CROP='polygon', DESC_LANGS=None,
    DESC_MAX_LEN='49152', DESC_MAX_SEQS='32', DESC_WC=None, EDGE_QUOTE_CONF='0.5', LINE_PROMPT='current', MIN_ZONE_CHARS='150', PAGES_ONLY=None,
    QUOTE_MIDDLE_FRAC='0.5', QWEN_MAX_SEQS='64', REFLAG=None, RESCORE=None, REUSE_RT=None, TABLE_BOOK_FRAME='1', TABLE_BOOK_K=None,
    TABLE_DEBUG=None, TABLE_GRID='matrix', TABLE_IMAGES_ARE_SAUVOLA=None, TABLE_INFO_OUT=None, TABLE_PER_LINE=None, TABLE_QWEN_PRIOR='1', TABLE_SAUVOLA=None,
    TABLE_TEXT='line', TABLE_TIGHT='1', TALL_LINE='2.0', TALL_WIDEN='1.0', T_MIN_LINES='20', TM_DEBUG_ROWS=None, TM_TPL_BTOL='0.06', TM_TPL_WIN='0.03',
    VLM_CACHE='', VLM_MODEL='Qwen/Qwen3-VL-8B-Instruct', VLM_SIDE='1280', VLM_WORKERS='4', YIELD_ONLY_WHILE_TRAINING='1', ZONES=None, ZONES_ONLY=None,
)
PREFIXES = ('TG_', 'TM_', 'BG_')
RECORD = ('VLLM_URL', 'TATR_URL', 'PAGES', 'SETS', 'PASS_CONCURRENCY', 'SERVICE_CONC')   # written to the manifest, not guarded (they do not change what the passes compute)
REQUIRED = ('PRINTAIC_ROOT', 'TATR_URL', 'VLLM_URL', 'PASS_PYTHON')   # what the recorder needs the service to have
EXPOSED = set(KNOBS) | set(RECORD) | set(REQUIRED) | {'LAYOUT_URL'}


def visible(env):
    return {k: v for k, v in env.items() if k in EXPOSED or k.startswith(PREFIXES)}
