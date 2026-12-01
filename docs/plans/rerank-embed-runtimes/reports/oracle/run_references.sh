#!/usr/bin/env bash
# sentence-transformers references for every rerank/embedding acceptance claim (fp32, GPU).
set -euo pipefail
source "$(dirname "$0")/paths.sh"
O="$HERE"
M="$MODELS"
PY="$ORACLE_WORK/venv/bin/python -I $O/oracle.py"
export HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1 TRANSFORMERS_OFFLINE=1
cd /tmp
QWEN=$(ls -d "$M"/reranker/qwen3/qwen--qwen3-reranker-0_6b__files_cfda16f7a480__*)
BGE=$(ls -d "$M"/decision/xlm-roberta/baai--bge-reranker-v2-m3__files_*)
HARRIER=$(ls -d "$M"/embedding/gemma3_text/microsoft--harrier-oss-v1-270m__files_*)
$PY reference --kind rerank --model-dir "$QWEN" --out "$ORACLE_RESULTS/ref-qwen06.json"
$PY reference --kind rerank --model-dir "$QWEN" --true-only --out "$ORACLE_RESULTS/ref-qwen06-true-only.json"
$PY reference --kind rerank --model-dir "$BGE" --out "$ORACLE_RESULTS/ref-bge.json"
$PY reference --kind rerank --model-dir "$ORACLE_WORK/prism-st" --out "$ORACLE_RESULTS/ref-prism08.json"
$PY reference --kind embed --model-dir "$HARRIER" --out "$ORACLE_RESULTS/ref-harrier.json"
nvidia-smi --query-gpu=name,driver_version --format=csv,noheader
