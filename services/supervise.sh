#!/bin/bash
# source: archAIc printed-docs pipeline, runners/bne/services/supervise.sh (rev 10e62efad8d085015b6aedbd1046fae564d40895); parameterised: R, SERVICES_DIR, ENV_SH come from env (no private default paths)
# edited: private default paths replaced by env
# Watchdog for the persistent BNE services: start each, health-check every 15 s, restart on failure; logs in $R/logs/svc_*.log
# Usage: supervise.sh            (runs forever; start it with nohup)
# Config via env: TATR_PORT (unset = no table-structure service), VLLM_MNBT (max-num-batched-tokens), VLLM_EXTRA (extra vllm serve flags), ADOPT (1: keep services already up), VLLM_UTIL (0.55), VLLM_SEQS (256), VLLM_PORT (8300), PERO_PORTS ("8401 8402 8403"), LAYOUT_PORT (8501), BATCH_INVARIANT (0/1)
R=${R:?R: the printaic data root (venvs, models, logs)}; D=${SERVICES_DIR:?SERVICES_DIR: dir holding layout_service.py, tatr_service.py, pero_service.py}
[ -f "${ENV_SH:-$R/tools/env.sh}" ] && source "${ENV_SH:-$R/tools/env.sh}" >/dev/null 2>&1; unset LD_LIBRARY_PATH
VLLM_UTIL=${VLLM_UTIL:-0.55}; VLLM_SEQS=${VLLM_SEQS:-256}; VLLM_PORT=${VLLM_PORT:-8300}; PERO_PORTS=${PERO_PORTS:-"8401 8402 8403"}; LAYOUT_PORT=${LAYOUT_PORT:-8501}
declare -A PID
start() { case $1 in
  vllm) VLLM_BATCH_INVARIANT=${BATCH_INVARIANT:-0} nohup $R/venvs/qwen_vllm/bin/vllm serve Qwen/Qwen3-VL-8B-Instruct --host 127.0.0.1 --port $VLLM_PORT \
          --max-model-len 49152 --gpu-memory-utilization $VLLM_UTIL --max-num-seqs $VLLM_SEQS ${VLLM_MNBT:+--max-num-batched-tokens $VLLM_MNBT} ${VLLM_EXTRA} --limit-mm-per-prompt '{"image":1}' \
          --generation-config vllm >> $R/logs/svc_vllm.log 2>&1 & PID[vllm]=$!;;
  layout) PADDLE_PDX_CACHE_HOME=$R/models/paddlex HOME=$R/home nohup $R/venvs/paddleocr/bin/python -I $D/layout_service.py $LAYOUT_PORT >> $R/logs/svc_layout.log 2>&1 & PID[layout]=$!;;
  tatr) HF_HOME=$R/models/hf HF_HUB_OFFLINE=1 HOME=$R/home nohup $R/venvs/tables/bin/python -I $D/tatr_service.py $TATR_PORT >> $R/logs/svc_tatr.log 2>&1 & PID[tatr]=$!;;   # 21 Nov: table structure (TABLES=1 only)
  pero*) p=${1#pero}; nohup $R/venvs/pero/bin/python -I $D/pero_service.py $p >> $R/logs/svc_pero$p.log 2>&1 & PID[$1]=$!;;
esac; echo "$(date +%T) started $1 pid ${PID[$1]}" >> $R/logs/svc_supervisor.log; }
url() { case $1 in vllm) echo http://127.0.0.1:$VLLM_PORT/health;; tatr) echo http://127.0.0.1:$TATR_PORT/health;; layout) echo http://127.0.0.1:$LAYOUT_PORT/health;; pero*) echo http://127.0.0.1:${1#pero}/health;; esac; }
SVCS="vllm layout"; for p in $PERO_PORTS; do SVCS="$SVCS pero$p"; done; [ -n "$TATR_PORT" ] && SVCS="$SVCS tatr"   # TATR_PORT unset -> no TATR service
port_of() { case $1 in vllm) echo $VLLM_PORT;; tatr) echo $TATR_PORT;; layout) echo $LAYOUT_PORT;; pero*) echo ${1#pero};; esac; }
for s in $SVCS; do
  # ADOPT=1: a service already up on its port is adopted (its PID from the listening socket), not started again
  if [ "${ADOPT:-0}" = 1 ] && curl -sf -m 10 $(url $s) > /dev/null; then
    PID[$s]=$(ss -ltnp 2>/dev/null | grep ":$(port_of $s) " | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2); echo "$(date +%T) adopted $s pid ${PID[$s]}" >> $R/logs/svc_supervisor.log
  else start $s; fi
done
declare -A BAD; for s in $SVCS; do BAD[$s]=0; done
while true; do
  sleep 15
  for s in $SVCS; do
    if ! kill -0 ${PID[$s]} 2>/dev/null; then echo "$(date +%T) $s died, restarting" >> $R/logs/svc_supervisor.log; start $s; BAD[$s]=0; continue; fi
    if curl -sf -m 10 $(url $s) > /dev/null; then BAD[$s]=0; else BAD[$s]=$((BAD[$s]+1)); fi
    if [ ${BAD[$s]} -ge 40 ]; then echo "$(date +%T) $s unhealthy 10 min, restarting" >> $R/logs/svc_supervisor.log; kill ${PID[$s]}; sleep 10; kill -9 ${PID[$s]} 2>/dev/null; start $s; BAD[$s]=0; fi
  done
  echo "$(date +%T) $(for s in $SVCS; do curl -sf -m 5 $(url $s) >/dev/null && echo -n "$s:up " || echo -n "$s:down "; done)" > $R/logs/svc_status.txt
done
