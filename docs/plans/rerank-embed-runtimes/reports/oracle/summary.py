"""One line per comparison report in results/."""
import json
from pathlib import Path

R = Path(__file__).resolve().parent / "results"
for path in sorted(R.glob("cmp-*.json")):
    d = json.loads(path.read_text())
    keep = {k: v for k, v in d.items() if k not in ("ref", "subject", "sets", "cosines")}
    print(path.stem, keep)
