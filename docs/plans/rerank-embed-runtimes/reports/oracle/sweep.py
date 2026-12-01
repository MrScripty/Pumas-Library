"""A6 sweep: every rerank/embedding library model against the runtime that suits its format.

Uses validate_model_serving_config only (no load). Prints one line per model:
valid, or the refusal codes and messages.
"""

import json
import sys

sys.path.insert(0, __file__.rsplit("/", 1)[0])
import rpc  # noqa: E402

PROFILE_FOR_FORMAT = {
    "gguf": ("llama_cpp", "v080-live-eg2", "gpu"),
    "safetensors": ("torch", "torch-image-acceptance", "gpu"),
    "onnx": ("onnx_runtime", "onnx-text-live", "cpu"),
}

models = rpc.call("get_models")["models"]
rows = []
for model_id, model in sorted(models.items()):
    if model.get("modelType") not in ("reranker", "embedding"):
        continue
    fmt = model.get("format")
    if fmt is None:
        # Derived ranking GGUFs are listed without a format; they are GGUFs.
        fmt = "gguf"
    provider, profile, device = PROFILE_FOR_FORMAT.get(fmt, (None, None, None))
    row = {
        "model_id": model_id,
        "type": model.get("modelType"),
        "format": fmt,
        "artifact": model.get("artifact", {}).get("state"),
    }
    if provider is None:
        row["result"] = f"no runtime for format {fmt}"
    else:
        reply = rpc.call(
            "validate_model_serving_config",
            {
                "request": {
                    "model_id": model_id,
                    "config": {
                        "provider": provider,
                        "profile_id": profile,
                        "device_mode": device,
                        "keep_loaded": False,
                    },
                }
            },
        )
        row["provider"] = provider
        row["valid"] = reply.get("valid")
        row["errors"] = [
            {"code": e.get("code"), "message": e.get("message")} for e in reply.get("errors", [])
        ]
        row["warnings"] = [e.get("message") for e in reply.get("warnings", [])]
    rows.append(row)

json.dump(rows, open(sys.argv[1], "w"), indent=1)
for row in rows:
    verdict = (
        "VALID"
        if row.get("valid")
        else "; ".join(f"{e['code']}: {e['message']}" for e in row.get("errors", []))
        or row.get("result")
    )
    print(f"{row['type']:9} {row['format']:11} {row['model_id'][:90]}\n    -> {verdict}")
