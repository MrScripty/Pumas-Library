"""One line per comparison report in results/."""

import json

import sys

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
from paths import RESULTS as R  # noqa: E402

for path in sorted(R.glob("cmp-*.json")):
    d = json.loads(path.read_text())
    keep = {k: v for k, v in d.items() if k not in ("ref", "subject", "sets", "cosines")}
    print(path.stem, keep)
