#!/usr/bin/env bash
# Serve each subject through the attached Pumas owner and record its scores/vectors.
# Each run unserves its model and stops its profile, even on failure.
set -uo pipefail
O=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-oracle
R="$O/results"
cd /tmp
run() { python3 -I "$O/oracle.py" pumas "$@" 2>&1 | tail -4; }
LL="--provider llama_cpp --profile-id v080-live-eg2 --device-mode gpu"
TO="--provider torch --profile-id torch-image-acceptance --device-mode gpu"
case "${1:-all}" in
llama|all)
run --kind rerank $LL --model-id "reranker/qwen3/mradermacher--qwen3-reranker-0_6b-gguf__files_c827ac36f2e2__c827ac36f2e2__revision_6727da811d2cc45b078b744bffaaab122a0691da-ranking" --out "$R/sub-qwen06-derived-gguf.json"
run --kind rerank $LL --model-id "reranker/qwen3/mradermacher--zerank-2-gguf__files_41ae7f172344__41ae7f172344__revision_6886178557c58b375fcb79c8751673b97baeb633-ranking" --out "$R/sub-zerank2-q4km-derived-gguf.json"
run --kind rerank $LL --model-id "decision/bert/gpustack--bge-reranker-v2-m3-gguf__files_3f74a8c721f5__3f74a8c721f5__revision_3093af03b1a635e67b084b1d8c03c5f5e020fd05" --out "$R/sub-bge-gguf.json"
run --kind embed $LL --model-id "embedding/gemma3/mykor--harrier-oss-v1-270m-gguf__files_37110b08b041__37110b08b041__revision_fe07a2a15994730f1b8f13943927bc8198bd7fa7" --out "$R/sub-harrier-gguf.json"
run --kind rerank $LL --model-id "reranker/qwen3/qwen3-reranker-4b-gguf-ranking" --out "$R/sub-qwen4b-derived-q8-gguf.json"
run --kind rerank $LL --model-id "reranker/qwen3/voodisss--qwen3-reranker-4b-gguf-llama_cpp__files_c855c90e800b__c855c90e800b__revision_1b452c803342e73ac3644551b727dfd51a09fd5b" --out "$R/sub-qwen4b-voodisss-gguf.json"
;;&
torch|all)
run --kind rerank $TO --model-id "reranker/qwen3/qwen--qwen3-reranker-0_6b__files_cfda16f7a480__cfda16f7a480__revision_e61197ed45024b0ed8a2d74b80b4d909f1255473" --out "$R/sub-qwen06-torch.json"
run --kind rerank $TO --model-id "decision/xlm-roberta/baai--bge-reranker-v2-m3__files_3f23b401ffcf__3f23b401ffcf__revision_953dc6f6f85a1b2dbfca4c34a2796e7dde08d41e" --out "$R/sub-bge-torch.json"
run --kind rerank $TO --model-id "reranker/qwen3_5_text/infgrad--prism-qwen3_5-reranker-0_8b__files_1aebe2f41b52" --out "$R/sub-prism08-torch.json"
run --kind embed $TO --model-id "embedding/gemma3_text/microsoft--harrier-oss-v1-270m__files_eaa0469ae991__eaa0469ae991__revision_31de22b673913c7d658c0f03f792d77c2dcf8ebd" --out "$R/sub-harrier-torch.json"
;;
esac
nvidia-smi --query-gpu=memory.used --format=csv,noheader
