# source: archAIc printed-docs pipeline, runners/bne/qwen_lines_svc.py, copied verbatim
"""qwen_lines.py, streamed (run_bne5.py). Same CLI, same prompts/sampling/logprobs/guards/ALTO rewrite/sidecar/stats: this file runs the
CURRENT qwen_lines.py source with two mechanical substitutions applied at load time (each anchor must match exactly once, else it exits 2):
  1) jobs = a list whose append() also submits the request to the persistent vLLM server (models/bne/services/vllm_client.ServiceLLM._one, the call
     ServiceLLM.chat makes per line), so lines are being read while later pages are still decoded and cropped;
  2) the results are consumed in job order as they arrive (generator over the futures) instead of after the whole batch, so the per-line
     post-processing overlaps the generation of later lines. Order of processing (and so every stat/sidecar/ALTO) is unchanged.
stats: wall_s = first request sent -> last line post-processed (the original measured the batch call only). Requires SERVICE_URL (no in-process engine)."""
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__)); SRC = os.path.join(HERE, 'qwen_lines.py')
if not os.environ.get('SERVICE_URL'): print('qwen_lines_svc: SERVICE_URL is required', file=sys.stderr); sys.exit(2)
src = open(SRC, encoding='utf-8').read()
PATCH = [
    ("jobs = []; N_TALL = [0]\n", "jobs = _SJobs(); N_TALL = [0]\n"),
    ("g = GpuPeak().start(); t = time.time(); outs = llm.chat([j[2] for j in jobs], [j[3] for j in jobs], use_tqdm=False); wall = time.time() - t; peak = g.stop()\n",
     "g = GpuPeak().start(); outs = jobs.stream()\n"),
    ("        st['wc_from_tokens'] += sum(1 for _ in l['wc'])\n\n\ndef rewrite(P, l):",
     "        st['wc_from_tokens'] += sum(1 for _ in l['wc'])\n    wall = time.time() - jobs.t0; peak = g.stop(); jobs.ex.shutdown()\n\n\ndef rewrite(P, l):"),
]
for a, b in PATCH:
    if src.count(a) != 1: print(f'qwen_lines_svc: anchor not found exactly once in qwen_lines.py: {a[:80]!r}', file=sys.stderr); sys.exit(2)
    src = src.replace(a, b)


class _SJobs(list):
    """list of (key, line, messages, SamplingParams); append() submits the request at once (same body as ServiceLLM.chat -> _one)"""
    def __init__(self):
        super().__init__(); self.ex = None; self.futs = []; self.t0 = None

    def append(self, j):
        super().append(j)
        if self.ex is None:
            import concurrent.futures as cf
            sys.path.insert(0, os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services')); from vllm_client import ServiceLLM
            self.cli = ServiceLLM(os.environ['SERVICE_URL'], 'Qwen/Qwen3-VL-8B-Instruct'); self.ex = cf.ThreadPoolExecutor(self.cli.conc); self.t0 = time.time()
        self.futs.append(self.ex.submit(self.cli._one, j[2], j[3]))

    def stream(self):
        for f_ in self.futs: yield f_.result()


__file__ = SRC   # HERE / sys.path inside the original resolve exactly as when it runs itself
exec(compile(src, SRC, 'exec'), {'__name__': '__main__', '__file__': SRC, '_SJobs': _SJobs, '__builtins__': __builtins__})
