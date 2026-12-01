#!/usr/bin/env bash
# One scratch Pumas owner session (this branch's build) for the ONNX halves of A4/A5.
# Starts the owner on a scratch launcher root, prepares it, runs the subjects,
# compares them with the committed references, and stops the owner gracefully.
set -uo pipefail
WT="/media/jeremy/OrangeCream/Linux Software/repos/owned/ai-systems/Pumas-Library/.claude/worktrees/agent-abd8c7f680a1aef57"
ORACLE="$WT/docs/plans/rerank-embed-runtimes/reports/oracle"
REFS="$WT/docs/plans/rerank-embed-runtimes/reports/results"
S=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-onnx
ROOT="$S/root"
OUT="$S/results"
BIN="$WT/rust/target/debug/pumas-rpc"
PORT=18961
export PUMAS_RPC="http://127.0.0.1:$PORT"
mkdir -p "$OUT"
cd /tmp
"$BIN" --launcher-root "$ROOT" --port "$PORT" > "$S/owner.log" 2>&1 &
OWNER=$!
trap 'kill -TERM $OWNER 2>/dev/null; wait $OWNER' EXIT
for _ in $(seq 1 120); do
  python3 -I "$ORACLE/rpc.py" get_runtime_profiles_snapshot > /dev/null 2>&1 && break
  sleep 1
done
python3 -I "$S/setup_scratch.py" "$ORACLE" "$OUT/setup.json" || exit 1
IDS=$(python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1]))["model_ids"]; print(d["harrier"]); print(d["bge"])' "$OUT/setup.json")
HARRIER=$(echo "$IDS" | sed -n 1p); BGE=$(echo "$IDS" | sed -n 2p)
ON="--provider onnx_runtime --profile-id onnx-cpu-1320 --device-mode cpu --launch-profile"
python3 -I "$ORACLE/oracle.py" pumas --kind embed $ON --model-id "$HARRIER" --out "$OUT/sub-harrier-onnx.json" 2>&1 | tail -3
python3 -I "$ORACLE/oracle.py" pumas --kind rerank $ON --model-id "$BGE" --out "$OUT/sub-bge-onnx.json" 2>&1 | tail -3
python3 -I "$ORACLE/oracle.py" compare --ref "$REFS/ref-harrier.json" --subject "$OUT/sub-harrier-onnx.json" --out "$OUT/cmp-A4-sub-harrier-onnx.json"
python3 -I "$ORACLE/oracle.py" compare --ref "$REFS/ref-bge.json" --subject "$OUT/sub-bge-onnx.json" --scale logit --out "$OUT/cmp-A5-sub-bge-onnx.json"
