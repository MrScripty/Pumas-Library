#!/usr/bin/env bash
# Compare every subject that exists with its sentence-transformers reference.
O=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-oracle
R="$O/results"
cd /tmp
cmp() { # claim ref subject scale
  [ -f "$R/$3.json" ] || return 0
  echo "== $1: $3"
  python3 -I "$O/oracle.py" compare --ref "$R/$2.json" --subject "$R/$3.json" --scale "$4" --out "$R/cmp-$1-$3.json"
}
cmp A1 ref-qwen06 sub-qwen06-derived-gguf sigmoid
cmp A2 ref-qwen06-true-only sub-qwen06-true-only-gguf sigmoid4
cmp A3 ref-qwen06 sub-qwen06-torch logit
cmp A3 ref-bge sub-bge-torch logit
cmp A3 ref-prism08 sub-prism08-torch sigmoid
cmp A4 ref-harrier sub-harrier-gguf logit
cmp A4 ref-harrier sub-harrier-torch logit
cmp A4 ref-harrier sub-harrier-onnx logit
cmp A5 ref-bge sub-bge-gguf logit
cmp A5 ref-bge sub-bge-onnx logit
python3 -I "$O/show_raw.py"
