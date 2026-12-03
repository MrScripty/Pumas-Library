#!/usr/bin/env python3
"""Strata looped-adapter acceptance (ADR 0012) through Pumas RPC.

Runs a debug `pumas-rpc` on an isolated launcher root. Phases:

  install   list the Strata source head and build it through `install_version`,
            then activate it and report BUILD.json.
  link      hard-link a base model's GGUF files and the loop adapter from the
            real library into the scratch library (real files are only read).
  declare   record the base model's Strata components and check that the
            adapter is refused when served alone, with the reason.
  serve     serve the base model without the loop and with `loop_passes`,
            chat through the gateway, and record tokens/s, prompt time, peak
            VRAM/RAM and SSD reads per mode. Run it under gpu.sh.

  strata_acceptance.py ROOT install
  strata_acceptance.py ROOT link BASE_MODEL_DIR BASE_MODEL_ID ADAPTER_DIR ADAPTER_ID
  strata_acceptance.py ROOT declare BASE_MODEL_ID NATIVE_FILE ADAPTER_ID [PLE_FILE]
  strata_acceptance.py ROOT serve BASE_MODEL_ID PASSES...   (0 = without the loop)

Every result is printed as one JSON line.
"""
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
BINARY = REPO / "rust/target/debug/pumas-rpc"
APP = "strata"
PROFILE_ID = "strata-acceptance"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
PROMPT = (
    "A farmer has 17 sheep. All but 9 run away. He then buys twice as many sheep as he has left, "
    "and sells a third of the total. How many sheep does he have now? Reason step by step, then "
    "give the final number on its own line."
)


def emit(phase, **fields):
    print(json.dumps({"phase": phase, **fields}), flush=True)


def require(condition, label, value=None):
    if not condition:
        raise RuntimeError(f"{label}: {json.dumps(value)[:3000] if value is not None else ''}")


def request(base, path, body=None, timeout=1800):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method="POST" if data else "GET",
                                 headers={"content-type": "application/json"})
    try:
        with HTTP.open(req, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def rpc(base, method, params=None, timeout=900, allow_error=False):
    status, body = request(base, "/rpc", {"jsonrpc": "2.0", "id": 1, "method": method,
                                          "params": params or {}}, timeout=timeout)
    reply = json.loads(body)
    if not allow_error:
        require(status == 200 and "error" not in reply, f"RPC {method}", reply)
    return reply.get("result", reply)


class Rpc:
    """A `pumas-rpc` process on ROOT, stopped on exit."""

    def __init__(self, root, label):
        self.root = root
        env = {**os.environ, "XDG_CONFIG_HOME": str(root / "config"),
               "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config")}
        self.log_path = root / f"rpc-strata-{label}.log"
        with self.log_path.open("wb") as log:
            self.process = subprocess.Popen([str(BINARY), "--launcher-root", str(root), "--port", "0"],
                                            cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                            start_new_session=True)
        self.base = None
        deadline = time.monotonic() + 180
        while self.base is None and time.monotonic() < deadline:
            ports = re.findall(r"RPC_PORT=(\d+)", self.log_path.read_text(errors="replace"))
            self.base = f"http://127.0.0.1:{ports[-1]}" if ports else None
            require(self.process.poll() is None, "RPC exited",
                    self.log_path.read_text(errors="replace")[-3000:])
            time.sleep(0.2)
        require(self.base is not None, "RPC port")

    def __enter__(self):
        return self

    def __exit__(self, *_):
        try:
            rpc(self.base, "stop_runtime_profile", {"profile_id": PROFILE_ID}, timeout=120,
                allow_error=True)
        finally:
            os.killpg(self.process.pid, signal.SIGTERM)
            self.process.wait(timeout=120)


def install(root):
    with Rpc(root, "install") as server:
        base = server.base
        versions = rpc(base, "get_available_versions", {"appId": APP, "forceRefresh": True})
        listed = versions if isinstance(versions, list) else versions.get("versions", versions)
        emit("listing", releases=[{k: r.get(k) for k in ("tagName", "name", "unavailableReason")}
                                  for r in listed])
        require(listed and not listed[0].get("unavailableReason"), "an installable Strata version", listed)
        tag = listed[0]["tagName"]
        started = time.monotonic()
        emit("install_started", tag=tag, result=rpc(base, "install_version", {"appId": APP, "tag": tag}))
        last = None
        while True:
            time.sleep(30)
            progress = rpc(base, "get_installation_progress", {"appId": APP})
            summary = {k: (progress or {}).get(k) for k in
                       ("stage", "stageProgress", "downloadedBytes", "totalSize", "message", "error")}
            if summary != last:
                emit("progress", seconds=round(time.monotonic() - started), **summary)
                last = summary
            if progress is None or progress.get("completedAt") or progress.get("error") \
                    or progress.get("success") is not None:
                emit("install_finished", seconds=round(time.monotonic() - started, 1), progress=progress)
                break
        installed = rpc(base, "get_installed_versions", {"appId": APP})
        emit("installed", versions=installed)
        require(tag in json.dumps(installed), "installed", installed)
        emit("switched", result=rpc(base, "switch_version", {"appId": APP, "tag": tag}))
        record = root / "strata-versions" / tag / "BUILD.json"
        emit("build_record", record=json.loads(record.read_text()))


def link(root, model_dir, model_id, suffixes):
    target = root / "shared-resources" / "models" / model_id
    target.mkdir(parents=True, exist_ok=True)
    linked = []
    for source in sorted(Path(model_dir).rglob("*")):
        relative = source.relative_to(model_dir)
        destination = target / relative
        if source.is_dir():
            destination.mkdir(parents=True, exist_ok=True)
        elif source.name in ("metadata.json", "README.md"):
            # Copied, never linked: the scratch owner may rewrite its metadata.
            destination.write_bytes(source.read_bytes())
        elif source.suffix in suffixes:
            if not destination.exists():
                os.link(source, destination)
            require(destination.stat().st_ino == source.stat().st_ino, "hard link", str(relative))
            linked.append(str(relative))
    emit("linked", model_id=model_id, files=linked)


def declare(root, base_id, native, adapter_id, ple=None):
    with Rpc(root, "declare") as server:
        base = server.base
        rpc(base, "refresh_model_index", {})
        slots = [{"slot": "native", "file": native},
                 {"slot": "loop_adapter", "model_id": adapter_id, "file": "ckpt_final.safetensors"}]
        if ple:
            slots.append({"slot": "ple", "file": ple})
        recorded = rpc(base, "set_model_components",
                       {"model_id": base_id, "components": {"runtime": "strata", "slots": slots}})
        emit("declared", result=recorded)
        models = rpc(base, "get_models", {})
        catalog = models.get("models", models)
        emit("adapter_flag", adapter=catalog.get(adapter_id, {}).get("adapter"))
        options = rpc(base, "get_model_run_options", {"model_id": adapter_id})
        options = options.get("options", options)
        refusals = {p["provider"]: (p.get("refusal") or {}).get("message") for p in options["providers"]}
        emit("adapter_run_options", runnable=[p["provider"] for p in options["providers"] if p["runnable"]],
             refusal=next(iter(refusals.values())))
        require(not any(p["runnable"] for p in options["providers"]), "adapter is not runnable", options)


def gpu_sample():
    out = subprocess.run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
                         capture_output=True, text=True).stdout.split()
    return int(out[0]) if out else 0


def process_tree(pid):
    pids, frontier = {pid}, [pid]
    while frontier:
        children = subprocess.run(["pgrep", "-P", str(frontier.pop())], capture_output=True,
                                  text=True).stdout.split()
        for child in map(int, children):
            if child not in pids:
                pids.add(child)
                frontier.append(child)
    return pids


def tree_rss_and_reads(pid):
    rss = reads = 0
    for member in process_tree(pid):
        try:
            status = Path(f"/proc/{member}/status").read_text()
            rss += int(re.search(r"VmRSS:\s+(\d+)", status)[1]) * 1024
            io = Path(f"/proc/{member}/io").read_text()
            reads += int(re.search(r"read_bytes:\s+(\d+)", io)[1])
        except (OSError, TypeError):
            pass
    return rss, reads


class Sampler(threading.Thread):
    def __init__(self, pid):
        super().__init__(daemon=True)
        self.pid, self.stop, self.peak_vram, self.peak_rss = pid, threading.Event(), 0, 0

    def run(self):
        while not self.stop.is_set():
            self.peak_vram = max(self.peak_vram, gpu_sample())
            self.peak_rss = max(self.peak_rss, tree_rss_and_reads(self.pid)[0])
            time.sleep(1)


def serve(root, base_id, passes_list):
    with Rpc(root, "serve") as server:
        base = server.base
        profile = rpc(base, "upsert_runtime_profile", {"profile": {
            "profile_id": PROFILE_ID, "provider": "strata", "provider_mode": "strata_serve",
            "management_mode": "managed", "name": "Strata acceptance", "enabled": True,
            "device": {"mode": "gpu"}}})
        require(profile.get("success") is True, "profile", profile)
        for passes in passes_list:
            config = {"provider": "strata", "profile_id": PROFILE_ID, "device_mode": "gpu",
                      "keep_loaded": True, "context_size": 32768}
            if passes:
                config["loop_passes"] = passes
            started = time.monotonic()
            served = rpc(base, "serve_model", {"request": {"model_id": base_id, "config": config}},
                         timeout=7200)
            load_seconds = round(time.monotonic() - started, 1)
            require(served.get("loaded") is True, "served", served)
            status = served["status"]
            snapshot = rpc(base, "get_runtime_profiles_snapshot", {})
            statuses = snapshot.get("snapshot", snapshot).get("statuses", [])
            pid = next((s.get("pid") for s in statuses if s.get("profile_id") == PROFILE_ID), None)
            sampler = Sampler(pid) if pid else None
            if sampler:
                sampler.start()
            reads_before = tree_rss_and_reads(pid)[1] if pid else 0
            chat_started = time.monotonic()
            code, body = request(base, "/v1/chat/completions", {
                "model": status["model_alias"], "temperature": 0, "max_tokens": 512,
                "messages": [{"role": "user", "content": PROMPT}]}, timeout=7200)
            chat_seconds = time.monotonic() - chat_started
            reads_after = tree_rss_and_reads(pid)[1] if pid else 0
            if sampler:
                sampler.stop.set()
                sampler.join()
            reply = json.loads(body)
            require(code == 200, "chat", reply)
            usage = reply.get("usage", {})
            timings = reply.get("timings") or {}
            emit("served", loop_passes=passes or None, load_seconds=load_seconds,
                 context=status.get("context_size"), chat_seconds=round(chat_seconds, 1),
                 usage=usage, timings=timings,
                 completion_tokens_per_second=round(usage.get("completion_tokens", 0) / chat_seconds, 2),
                 peak_vram_mib=sampler.peak_vram if sampler else None,
                 peak_process_rss_bytes=sampler.peak_rss if sampler else None,
                 ssd_read_bytes=reads_after - reads_before,
                 answer=reply["choices"][0]["message"].get("content"),
                 reasoning=(reply["choices"][0]["message"].get("reasoning_content") or "")[:4000])
            rpc(base, "unserve_model", {"request": {"model_id": base_id, "profile_id": PROFILE_ID}},
                timeout=600, allow_error=True)


def main():
    root, phase, *rest = sys.argv[1:]
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    if phase == "install":
        install(root)
    elif phase == "link":
        base_dir, base_id, adapter_dir, adapter_id = rest
        link(root, base_dir, base_id, {".gguf"})
        link(root, adapter_dir, adapter_id, {".safetensors", ".json"})
    elif phase == "declare":
        declare(root, *rest)
    elif phase == "serve":
        serve(root, rest[0], [int(passes) for passes in rest[1:]])
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
