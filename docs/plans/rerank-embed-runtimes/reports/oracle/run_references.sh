#!/usr/bin/env bash
# sentence-transformers references for every rerank/embedding acceptance claim (fp32, GPU).
set -euo pipefail
O=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-oracle
M="/media/jeremy/OrangeCream/Linux Software/repos/owned/ai-systems/Pumas-Library/shared-resources/models"
PY="$O/venv/bin/python -I $O/oracle.py"
export HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1 TRANSFORMERS_OFFLINE=1
mkdir -p "$O/results"
cd /tmp
QWEN=$(ls -d "$M"/reranker/qwen3/qwen--qwen3-reranker-0_6b__files_cfda16f7a480__*)
BGE=$(ls -d "$M"/decision/xlm-roberta/baai--bge-reranker-v2-m3__files_*)
HARRIER=$(ls -d "$M"/embedding/gemma3_text/microsoft--harrier-oss-v1-270m__files_*)
$PY reference --kind rerank --model-dir "$QWEN" --out "$O/results/ref-qwen06.json"
$PY reference --kind rerank --model-dir "$QWEN" --true-only --out "$O/results/ref-qwen06-true-only.json"
$PY reference --kind rerank --model-dir "$BGE" --out "$O/results/ref-bge.json"
$PY reference --kind rerank --model-dir "$O/prism-st" --out "$O/results/ref-prism08.json"
$PY reference --kind embed --model-dir "$HARRIER" --out "$O/results/ref-harrier.json"
nvidia-smi --query-gpu=name,driver_version --format=csv,noheader
