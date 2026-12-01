"""Serve one derived GGUF with llama-server b12099 (the version Pumas uses) and
score the oracle sets through its /v1/rerank route. Always stops the server.

Usage: direct_llama.py <gguf> <out.json>
"""

import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from oracle import RERANK_SETS  # noqa: E402
from paths import LLAMA_SERVER  # noqa: E402

SERVER = str(LLAMA_SERVER)
PORT = 18931


def post(path, payload):
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}{path}",
        data=json.dumps(payload).encode(),
        headers={"content-type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=300) as resp:
        return json.loads(resp.read())


gguf, out = sys.argv[1], sys.argv[2]
log = open(out + ".log", "w")
proc = subprocess.Popen(
    [
        SERVER,
        "-m",
        gguf,
        "--reranking",
        "-ngl",
        "99",
        "-c",
        "4096",
        "-ub",
        "2048",
        "-b",
        "2048",
        "--host",
        "127.0.0.1",
        "--port",
        str(PORT),
        "--no-webui",
    ],
    stdout=log,
    stderr=subprocess.STDOUT,
)
try:
    for _ in range(240):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=2) as r:
                if r.status == 200:
                    break
        except Exception:
            pass
        if proc.poll() is not None:
            sys.exit("llama-server exited; see log")
        time.sleep(0.5)
    sets = []
    for item in RERANK_SETS:
        body = post("/v1/rerank", {"query": item["query"], "documents": item["documents"]})
        scores = [None] * len(item["documents"])
        for r in body["results"]:
            scores[r["index"]] = r["relevance_score"]
        sets.append(scores)
    json.dump({"kind": "rerank", "gguf": gguf, "server": SERVER, "sets": sets}, open(out, "w"))
    print("written", out)
finally:
    proc.terminate()
    try:
        proc.wait(timeout=30)
    except subprocess.TimeoutExpired:
        proc.kill()
