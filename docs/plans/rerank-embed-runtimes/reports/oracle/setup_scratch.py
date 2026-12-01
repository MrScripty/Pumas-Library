"""Prepare the scratch Pumas owner: import the staged ONNX packages in place,
resolve harrier's declarations, install ONNX Runtime v1.32.0+cpu and add a
CPU ONNX profile pinned to it. Every step goes through Pumas RPC."""

import json
import sys
import time

sys.path.insert(0, sys.argv[1])  # the oracle scripts (rpc.py)
import rpc  # noqa: E402

ROOT = "/media/jeremy/OrangeCream/pumas-agent-targets/rerank-onnx/root/shared-resources/models"
TAG = "v1.32.0+cpu"
PROFILE = "onnx-cpu-1320"
record = {}

imports = [
    (
        "harrier",
        f"{ROOT}/embedding/gemma3_text/harrier-oss-v1-270m-onnx-fp16",
        "harrier-oss-v1-270m-ONNX",
        "gemma3_text",
        "embedding",
        "onnx-community/harrier-oss-v1-270m-ONNX",
    ),
    (
        "bge",
        f"{ROOT}/reranker/xlm-roberta/bge-reranker-v2-m3-onnx-int8",
        "bge-reranker-v2-m3-ONNX",
        "xlm-roberta",
        "reranker",
        "onnx-community/bge-reranker-v2-m3-ONNX",
    ),
]
for key, path, name, family, model_type, repo in imports:
    result = rpc.call(
        "import_model_in_place",
        {
            "model_dir": path,
            "official_name": name,
            "family": family,
            "model_type": model_type,
            "repo_id": repo,
            "compute_hashes": False,
        },
    )
    record[f"import_{key}"] = result
    print(key, json.dumps(result)[:400])

models = rpc.call("get_models")["models"]
ids = {}
for model_id, model in models.items():
    if "harrier" in model_id:
        ids["harrier"] = model_id
    elif "bge" in model_id:
        ids["bge"] = model_id
print("model ids", ids)
record["model_ids"] = ids

record["declarations_harrier"] = rpc.call(
    "resolve_model_declarations",
    {"model_id": ids["harrier"], "repo_id": "microsoft/harrier-oss-v1-270m"},
)
print("declarations", json.dumps(record["declarations_harrier"])[:400])

listing = rpc.call("get_available_versions", {"app_id": "onnx-runtime", "force_refresh": True})
tags = [
    v.get("tag_name") or v.get("tag")
    for v in (listing.get("versions") or listing.get("releases") or [])
]
print("listed", len(tags), tags[:4])
record["listed"] = tags[:10]
record["install"] = rpc.call("install_version", {"app_id": "onnx-runtime", "tag": TAG})
print("install", json.dumps(record["install"])[:300])
for _ in range(240):
    progress = rpc.call("get_installation_progress", {"app_id": "onnx-runtime"})
    installed = rpc.call("get_installed_versions", {"app_id": "onnx-runtime"})
    if TAG in json.dumps(installed):
        break
    time.sleep(5)
record["installed"] = installed
print("installed", json.dumps(installed)[:300])

profile = {
    "profile_id": PROFILE,
    "provider": "onnx_runtime",
    "provider_mode": "onnx_serve",
    "management_mode": "managed",
    "name": "ONNX CPU 1.32.0 (rerank/embed acceptance)",
    "device": {"mode": "cpu"},
    "runtime_version": TAG,
}
record["profile"] = rpc.call("upsert_runtime_profile", {"profile": profile})
print("profile", json.dumps(record["profile"])[:300])
json.dump(record, open(sys.argv[2], "w"), indent=1)
