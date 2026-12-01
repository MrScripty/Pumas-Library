"""Assemble a sentence-transformers view of the library's Prism-0.8B package.

The package's own files are symlinked; the three sentence-transformers
configuration files (KB) come from the model repo at the revision Pumas
recorded its declarations from.
"""
import os
import shutil
from pathlib import Path

from huggingface_hub import hf_hub_download

ROOT = Path(__file__).resolve().parent
PKG = Path(
    "/media/jeremy/OrangeCream/Linux Software/repos/owned/ai-systems/Pumas-Library/"
    "shared-resources/models/reranker/qwen3_5_text/infgrad--prism-qwen3_5-reranker-0_8b__files_1aebe2f41b52"
)
OUT = ROOT / "prism-st"
OUT.mkdir(exist_ok=True)
for entry in PKG.iterdir():
    if entry.name.startswith(("metadata", ".")) or entry.suffix == ".png":
        continue
    link = OUT / entry.name
    if not link.exists():
        os.symlink(entry, link)
for name in ["modules.json", "config_sentence_transformers.json", "sentence_bert_config.json"]:
    path = hf_hub_download(
        "infgrad/Prism-Qwen3.5-Reranker-0.8B",
        name,
        revision="c60729783cb2f0662c0b054a02964402a211e3f4",
        cache_dir=str(ROOT / "hfcache"),
    )
    shutil.copy(path, OUT / name)
print(sorted(p.name for p in OUT.iterdir()))
print((OUT / "config_sentence_transformers.json").read_text())
