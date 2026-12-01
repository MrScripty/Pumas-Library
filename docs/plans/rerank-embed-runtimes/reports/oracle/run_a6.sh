#!/usr/bin/env bash
# A6: serve every remaining rerank/embedding library model that passes validation,
# run one typed operation through /v1/model-operations, unserve, stop the profile.
set -uo pipefail
O=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-oracle
R="$O/results/a6"
mkdir -p "$R"
cd /tmp
LL="--provider llama_cpp --profile-id v080-live-eg2 --device-mode gpu"
TO="--provider torch --profile-id torch-image-acceptance --device-mode gpu"
run() { # kind provider-args name model-id
  local kind=$1 prov=$2 name=$3 id=$4
  echo "== $name"
  python3 -I "$O/oracle.py" pumas --kind "$kind" $prov --model-id "$id" --out "$R/$name.json" 2>&1 | tail -3
}
run embed "$LL" embeddinggemma-2-gguf "embedding/gemma-embedding2/unsloth--embeddinggemma-2-gguf__files_555e3f992f30__555e3f992f30__revision_031f0d4b35536f69ab3509d4893c923264fcf253"
run embed "$LL" qwen3-embedding-06b-gguf "embedding/qwen3/qwen3-embedding-06b-gguf"
run embed "$LL" qwen3-embedding-4b-gguf "embedding/qwen3/qwen3-embedding-4b-gguf"
run embed "$LL" qwen3-embedding-8b-gguf-q4km "embedding/qwen3/qwen--qwen3-embedding-8b-gguf__q4_k_m"
run embed "$LL" qwen3-embedding-8b-gguf "embedding/qwen3/qwen3-embedding-8b-gguf"
run rerank "$LL" qwen3-reranker-0_6b-q8_0-gguf "reranker/qwen3/qwen3-reranker-0_6b-q8_0-gguf"
run embed "$TO" qwen3-embedding-06b-torch "embedding/qwen/qwen3-embedding-06b"
run embed "$TO" qwen3-vl-embedding-2b-torch "embedding/vit/qwen3-vl-embedding-2b"
run embed "$TO" qwen3-embedding-8b-nvfp4-torch "embedding/alexliap/qwen3-embedding-8b-nvfp4"
run rerank "$TO" qwen3-reranker-4b-nvfp4-torch "reranker/forturne/qwen3-reranker-4b-nvfp4"
nvidia-smi --query-gpu=memory.used --format=csv,noheader
