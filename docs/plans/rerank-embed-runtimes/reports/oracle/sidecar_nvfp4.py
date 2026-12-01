"""Run this branch's Torch sidecar standalone in the installed v2.15.0 runtime and
load the library's NVFP4 packages as text encoders. Records each /api/load reply.
Always stops the sidecar.

Usage: sidecar_nvfp4.py <torch-server dir> <out.json>
"""

import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from paths import MODELS as _MODELS, TORCH_PYTHON  # noqa: E402

PY = str(TORCH_PYTHON)
MODELS = str(_MODELS)
PORT = 18932
CASES = [
    ("reranker/forturne/qwen3-reranker-4b-nvfp4", "text-rerank"),
    ("embedding/alexliap/qwen3-embedding-8b-nvfp4", "text-embedding"),
]

server_dir, out = sys.argv[1], sys.argv[2]
env = dict(
    os.environ, PUMAS_TORCH_MODEL_ROOTS=MODELS, HF_HUB_OFFLINE="1", HF_HUB_DISABLE_TELEMETRY="1"
)
log = open(out + ".log", "w")
proc = subprocess.Popen(
    [PY, "serve.py", "--port", str(PORT)],
    cwd=server_dir,
    env=env,
    stdout=log,
    stderr=subprocess.STDOUT,
)
results = []
try:
    for _ in range(240):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=2):
                break
        except Exception:
            if proc.poll() is not None:
                sys.exit("sidecar exited; see log")
            time.sleep(0.5)
    for path, model_type in CASES:
        body = {
            "model_path": f"{MODELS}/{path}",
            "model_name": path,
            "device": "cpu",
            "model_type": model_type,
        }
        req = urllib.request.Request(
            f"http://127.0.0.1:{PORT}/api/load",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, timeout=600) as resp:
                status, reply = resp.status, json.loads(resp.read())
        except urllib.error.HTTPError as error:
            status, reply = error.code, json.loads(error.read())
        results.append({"model": path, "status": status, "reply": reply})
        print(status, json.dumps(reply))
    json.dump(results, open(out, "w"), indent=1)
finally:
    proc.terminate()
    try:
        proc.wait(timeout=30)
    except subprocess.TimeoutExpired:
        proc.kill()
