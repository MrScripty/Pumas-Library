#!/usr/bin/env bash
# Derive ranking heads with this branch's script (scaled one-token layout) into
# the scratch directory. Sources are read from the library and never modified.
set -euo pipefail
source "$(dirname "$0")/paths.sh"
O="$HERE"
M="$MODELS/reranker/qwen3"
# The converter venv Pumas sets up (gguf, jinja2); the script is this checkout's.
PY=${ORACLE_CONVERTER_PYTHON:-$PUMAS_ROOT/launcher-data/converter-venv/bin/python}
SCRIPT="$(cd "$HERE/../../../../.." && pwd)/rust/crates/pumas-core/src/conversion/ranking_head_script.py"
D="$ORACLE_WORK/derived"
mkdir -p "$D"
cd /tmp
derive() { # name source-gguf metadata [--true-only]
  local name=$1 src=$2 meta=$3; shift 3
  [ -f "$D/$name.gguf" ] && { echo "exists: $name"; return; }
  python3 -I "$O/make_contract.py" "$meta" "$D/$name.contract.json" "$@"
  "$PY" -I "$SCRIPT" --input "$src" --contract "$D/$name.contract.json" --output "$D/$name.gguf" --report "$D/$name.report.json" | grep -v converting
}
Q06=$(ls -d "$M"/mradermacher--qwen3-reranker-0_6b-gguf__files_c827ac36f2e2__*-ranking)
Q06SRC=$(ls -d "$M"/mradermacher--qwen3-reranker-0_6b-gguf__files_c827ac36f2e2__c827ac36f2e2__revision_6727da811d2cc45b078b744bffaaab122a0691da)
derive qwen06-true-only "$Q06SRC/Qwen3-Reranker-0.6B.Q8_0.gguf" "$Q06/metadata.json" --true-only
ZR=$(ls -d "$M"/mradermacher--zerank-2-gguf__files_41ae7f172344__*-ranking)
for src in "$M"/mradermacher--zerank-2-gguf__files_*/zerank-2.*.gguf; do
  case "$src" in *-ranking/*) continue;; esac
  q=$(basename "$src" .gguf); q=${q#zerank-2.}
  derive "zerank2-$q-scaled" "$src" "$ZR/metadata.json"
done
ls -la "$D"
