# source: archAIc printed-docs pipeline, runners/bne/gpu_wait.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Wait until the GPU has room for a vLLM engine of gpu_memory_utilization `frac` (+ margin) before starting it (parallel redo drivers)."""
import subprocess, time


def wait_free(frac, margin_gb=1.5, timeout_s=1800, poll_s=10):
    t0 = time.time()
    while True:
        out = subprocess.run(['nvidia-smi', '--query-gpu=memory.total,memory.used', '--format=csv,noheader,nounits'], capture_output=True, text=True).stdout.split('\n')[0]
        tot, used = (float(x) for x in out.split(','))
        if tot - used >= frac * tot + margin_gb * 1024 or time.time() - t0 > timeout_s: return round((tot - used) / 1024, 1)
        time.sleep(poll_s)
