"""Copy the comparison reports and the served scores without a local reference
into the plan's reports directory (no embedding vectors)."""

import json
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
from paths import RESULTS  # noqa: E402

HERE = Path(__file__).resolve().parent
D = Path(sys.argv[1])
(D / "results").mkdir(parents=True, exist_ok=True)
for path in RESULTS.glob("cmp-*.json"):
    shutil.copy(path, D / "results" / path.name)
out = {}
for name in [
    "sub-zerank2-q4km-derived-gguf",
    "sub-zerank2-q4km-scaled-gguf",
    "sub-zerank2-q8-scaled-gguf",
    "sub-qwen4b-derived-q8-gguf",
    "sub-qwen4b-voodisss-gguf",
]:
    d = json.loads((RESULTS / f"{name}.json").read_text())
    out[name] = {"model_id": d.get("model_id"), "gguf": d.get("gguf"), "sets": d["sets"]}
(D / "results" / "served-without-reference.json").write_text(json.dumps(out, indent=1))
for script in ["show_raw.py", "summary.py", "export_reports.py"]:
    shutil.copy(HERE / script, D / "oracle" / script)
print(sorted(p.name for p in (D / "results").iterdir()))
