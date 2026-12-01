"""Print served scores, in logit space, for subjects without a local reference.

Old derived one-token heads serve sigmoid(l); scaled ones serve sigmoid(l / 4).
"""

import json
import math

import sys

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
from paths import RESULTS as R  # noqa: E402


def to_logit(p, factor):
    p = min(max(p, 1e-30), 1 - 1e-7)
    return factor * math.log(p / (1 - p))


for name, factor in [
    ("sub-zerank2-q4km-derived-gguf", 1),
    ("sub-zerank2-q4km-scaled-gguf", 4),
    ("sub-zerank2-q8-scaled-gguf", 4),
    ("sub-qwen4b-derived-q8-gguf", 1),
    ("sub-qwen4b-voodisss-gguf", 1),
]:
    path = R / f"{name}.json"
    if not path.exists():
        continue
    d = json.loads(path.read_text())
    print(name, [[round(to_logit(x, factor), 2) for x in s] for s in d["sets"]])
    print("   raw", [[f"{x:.9g}" for x in s] for s in d["sets"]][:2])
