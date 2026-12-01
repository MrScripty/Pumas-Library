"""Condense the A6 serve results (without vectors) into one JSON for the plan report."""

import json
import sys
from pathlib import Path

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))
from paths import RESULTS as R  # noqa: E402

rows = []
for path in sorted((R / "a6").glob("*.json")):
    if path.name.startswith("sidecar-"):
        continue
    d = json.loads(path.read_text())
    served = "vectors" in d or "sets" in d
    load_error = (d.get("serve") or {}).get("load_error") or {}
    rows.append(
        {
            "model_id": d["model_id"],
            "provider": d["config"]["provider"],
            "outcome": "served" if served else "refused",
            "dimensions": len(d["vectors"][0]) if "vectors" in d else None,
            "load_seconds": d.get("load_seconds"),
            "reason": None if served else load_error.get("message"),
            "unserved": (d.get("unserve") or {}).get("success"),
            "profile_stopped": (d.get("stop") or {}).get("success"),
        }
    )
out = {
    "validation_sweep": json.loads((R / "a6-sweep.json").read_text()),
    "served": rows,
    "branch_sidecar_nvfp4": json.loads((R / "a6" / "sidecar-nvfp4-branch.json").read_text()),
}
Path(sys.argv[1]).write_text(json.dumps(out, indent=1))
print(len(rows), "served rows")
