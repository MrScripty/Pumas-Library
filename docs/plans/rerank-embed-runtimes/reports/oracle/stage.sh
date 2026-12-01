#!/usr/bin/env bash
# Copy (read-only from the real library) the files the ONNX checks need into a
# scratch launcher root's library, laid out as Pumas stores them.
set -euo pipefail
REAL="/media/jeremy/OrangeCream/Linux Software/repos/owned/ai-systems/Pumas-Library/shared-resources/models"
ROOT=/media/jeremy/OrangeCream/pumas-agent-targets/rerank-onnx/root
H_SRC="$REAL/embedding/gemma3_text/onnx-community--harrier-oss-v1-270m-onnx__files_907ba86a0345__907ba86a0345__revision_d59c919d0159aea2c19ed7d04288fcdd048d0f9c"
B_SRC="$REAL/decision/xlm-roberta/onnx-community--bge-reranker-v2-m3-onnx__files_54bb4a0734b3__54bb4a0734b3__revision_6f5ff65298512715a1e669753bc754d2bc8f367b"
H="$ROOT/shared-resources/models/embedding/gemma3_text/harrier-oss-v1-270m-onnx-fp16"
B="$ROOT/shared-resources/models/reranker/xlm-roberta/bge-reranker-v2-m3-onnx-int8"
mkdir -p "$H/onnx" "$B/onnx"
for f in config.json tokenizer.json tokenizer_config.json; do cp "$H_SRC/$f" "$H/$f"; done
cp "$H_SRC/onnx/model_fp16.onnx" "$H_SRC/onnx/model_fp16.onnx_data" "$H/onnx/"
for f in config.json tokenizer.json tokenizer_config.json special_tokens_map.json; do cp "$B_SRC/$f" "$B/$f"; done
cp "$B_SRC/onnx/model_int8.onnx" "$B/onnx/"
du -sh "$H" "$B"
