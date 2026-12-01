"""Assemble a sentence-transformers view of the library's Prism-0.8B package.

The package's own files are symlinked; the three sentence-transformers
configuration files (KB) come from the model repo at the revision Pumas
recorded its declarations from.
"""

import os
import shutil

from huggingface_hub import hf_hub_download

import sys

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
from paths import MODELS, WORK  # noqa: E402

PKG = MODELS / "reranker/qwen3_5_text/infgrad--prism-qwen3_5-reranker-0_8b__files_1aebe2f41b52"
OUT = WORK / "prism-st"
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
        cache_dir=str(WORK / "hfcache"),
    )
    shutil.copy(path, OUT / name)
print(sorted(p.name for p in OUT.iterdir()))
print((OUT / "config_sentence_transformers.json").read_text())
