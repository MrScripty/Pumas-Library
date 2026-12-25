#!/usr/bin/env python3
"""Strata acceptance (ADR 0012) through Pumas RPC.

Runs a debug `pumas-rpc` on an isolated launcher root. Phases:

  install   list Strata's releases and install the newest installable one
            through `install_version`, then activate it and report
            STRATA.json and the bytes its packages downloaded.
  link      hard-link a model's GGUF files from the real library into the
            scratch library (real files are only read; their size and
            modification time are checked again after serving).
  serve     serve the model, chat through the gateway once without and once
            with streaming, and record tokens/s, prompt time, peak VRAM/RAM
            and SSD reads. Run it under gpu.sh.

  strata_acceptance.py ROOT install
  strata_acceptance.py ROOT link MODEL_DIR MODEL_ID
  strata_acceptance.py ROOT serve MODEL_ID [DEVICE_ID]   (DEVICE_ID: the profile's GPU, nvidia-smi's number)

VRAM is the served process tree's own (nvidia-smi compute apps), so other
programs sharing the GPU are not counted; the GPU's free memory before each
load is reported beside it.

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
# A build elsewhere (CARGO_TARGET_DIR) is named with PUMAS_RPC_BINARY.
BINARY = Path(os.environ.get("PUMAS_RPC_BINARY") or REPO / "rust/target/debug/pumas-rpc")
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
               "XDG_DATA_HOME": str(root / "data"), "XDG_STATE_HOME": str(root / "state"),
               "XDG_CACHE_HOME": str(root / "cache"), "HOME": str(root / "home"),
               "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config")}
        env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
        # The backend reads saved tokens from the OS keychain at startup: never the
        # caller's Secret Service (ADR 0016).
        if sys.platform.startswith("linux"):
            env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
        (root / "home").mkdir(parents=True, exist_ok=True)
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
        record = json.loads((root / "strata-versions" / tag / "STRATA.json").read_text())
        downloaded = record["control"]["size"] + sum(engine["size"] for engine in record["engines"])
        emit("install_record", record=record, downloaded_bytes=downloaded)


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


def gpu_free_mib():
    out = subprocess.run(["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits"],
                         capture_output=True, text=True).stdout.split()
    return int(out[0]) if out else None


def gpu_sample(pids):
    """MiB of GPU memory the given processes hold."""
    out = subprocess.run(["nvidia-smi", "--query-compute-apps=pid,used_memory",
                          "--format=csv,noheader,nounits"], capture_output=True, text=True).stdout
    used = 0
    for line in out.splitlines():
        fields = [field.strip() for field in line.split(",")]
        if len(fields) == 2 and fields[0].isdigit() and int(fields[0]) in pids:
            used += int(fields[1]) if fields[1].isdigit() else 0
    return used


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
            self.peak_vram = max(self.peak_vram, gpu_sample(process_tree(self.pid)))
            self.peak_rss = max(self.peak_rss, tree_rss_and_reads(self.pid)[0])
            time.sleep(1)


def chat(base, alias):
    """One chat without streaming; returns (reply text, reasoning, usage, seconds)."""
    body = {"model": alias, "temperature": 0, "max_tokens": 1024,
            "messages": [{"role": "user", "content": PROMPT}]}
    started = time.monotonic()
    status, reply = request(base, "/v1/chat/completions", body, timeout=7200)
    require(status == 200, "chat status", reply.decode(errors="replace")[:3000])
    reply = json.loads(reply)
    message = reply["choices"][0]["message"]
    return (message.get("content") or "", message.get("reasoning_content") or "",
            reply.get("usage") or {}, time.monotonic() - started)


def file_identity(root, model_id):
    """Size, modification time and inode of every model file: the files are
    the real library's, hard-linked, so Strata must not have written them."""
    folder = root / "shared-resources" / "models" / model_id
    return {str(path.relative_to(folder)): (path.stat().st_size, path.stat().st_mtime_ns,
                                            path.stat().st_ino)
            for path in sorted(folder.rglob("*.gguf"))}


def stream_chat(base, alias):
    """Stream one chat; returns (reply text, reasoning, usage, first-token s, total s, chunks)."""
    body = {"model": alias, "temperature": 0, "max_tokens": 1024, "stream": True,
            "stream_options": {"include_usage": True},
            "messages": [{"role": "user", "content": PROMPT}]}
    req = urllib.request.Request(base + "/v1/chat/completions", data=json.dumps(body).encode(),
                                 method="POST", headers={"content-type": "application/json"})
    started = time.monotonic()
    first = None
    content, reasoning, usage, chunks = [], [], {}, 0
    with HTTP.open(req, timeout=7200) as response:
        require(response.status == 200, "chat status", response.status)
        for raw in response:
            line = raw.decode(errors="replace").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                break
            event = json.loads(data)
            usage = event.get("usage") or usage
            for choice in event.get("choices") or []:
                delta = choice.get("delta") or {}
                text = delta.get("content") or ""
                thought = delta.get("reasoning_content") or delta.get("reasoning") or ""
                if text or thought:
                    chunks += 1
                    first = first if first is not None else time.monotonic() - started
                content.append(text)
                reasoning.append(thought)
    return "".join(content), "".join(reasoning), usage, first, time.monotonic() - started, chunks


def serve(root, model_id, device_id=None):
    before = file_identity(root, model_id)
    with Rpc(root, "serve") as server:
        base = server.base
        profile = rpc(base, "upsert_runtime_profile", {"profile": {
            "profile_id": PROFILE_ID, "provider": "strata", "provider_mode": "strata_serve",
            "management_mode": "managed", "name": "Strata acceptance", "enabled": True,
            "device": {"mode": "gpu", **({"device_id": device_id} if device_id else {})}}})
        require(profile.get("success") is True, "profile", profile)
        config = {"provider": "strata", "profile_id": PROFILE_ID, "device_mode": "gpu",
                  "keep_loaded": True}
        free_before = gpu_free_mib()
        started = time.monotonic()
        served = rpc(base, "serve_model", {"request": {"model_id": model_id, "config": config}},
                     timeout=7200, allow_error=True)
        load_seconds = round(time.monotonic() - started, 1)
        if served.get("loaded") is not True:
            emit("refused", gpu_free_mib=free_before, load_seconds=load_seconds, result=served)
            return
        try:
            status = served["status"]
            snapshot = rpc(base, "get_runtime_profiles_snapshot", {})
            statuses = snapshot.get("snapshot", snapshot).get("statuses", [])
            pid = next((s.get("pid") for s in statuses if s.get("profile_id") == PROFILE_ID), None)
            loaded_rss, load_reads = tree_rss_and_reads(pid) if pid else (0, 0)
            loaded_vram = gpu_sample(process_tree(pid)) if pid else None
            emit("served", gpu_free_mib_before=free_before, load_seconds=load_seconds,
                 alias=status["model_alias"], context=status.get("context_size"),
                 loaded_vram_mib=loaded_vram, loaded_rss_bytes=loaded_rss, load_read_bytes=load_reads)
            text, reasoning, usage, seconds = chat(base, status["model_alias"])
            tokens = usage.get("completion_tokens")
            emit("chat", streamed=False, prompt_tokens=usage.get("prompt_tokens"),
                 completion_tokens=tokens, chat_seconds=round(seconds, 1),
                 tokens_per_second=round(tokens / seconds, 2) if tokens and seconds > 0 else None,
                 answer=text[-1500:], reasoning=reasoning[:1500])
            require(text.strip() or reasoning.strip(), "a non-streamed reply", usage)
            sampler = Sampler(pid) if pid else None
            if sampler:
                sampler.start()
            # The streamed chat's own reads, after the non-streamed chat's.
            reads_before = tree_rss_and_reads(pid)[1] if pid else 0
            text, reasoning, usage, first, total, chunks = stream_chat(base, status["model_alias"])
            reads_after = tree_rss_and_reads(pid)[1] if pid else 0
            if sampler:
                sampler.stop.set()
                sampler.join()
            tokens = usage.get("completion_tokens") or chunks
            decode = total - (first or 0)
            emit("chat", streamed=True, prompt_tokens=usage.get("prompt_tokens"),
                 completion_tokens=tokens, chunks=chunks,
                 time_to_first_token_s=round(first, 2) if first is not None else None,
                 chat_seconds=round(total, 1),
                 decode_tokens_per_second=round(tokens / decode, 2) if decode > 0 else None,
                 peak_vram_mib=sampler.peak_vram if sampler else None,
                 peak_process_rss_bytes=sampler.peak_rss if sampler else None,
                 chat_read_bytes=reads_after - reads_before,
                 answer=text[-1500:], reasoning=reasoning[:1500])
            require(chunks > 1, "a streamed reply in several chunks", chunks)
        finally:
            rpc(base, "unserve_model", {"request": {"model_id": model_id, "profile_id": PROFILE_ID}},
                timeout=600, allow_error=True)
    after = file_identity(root, model_id)
    emit("model_files_unchanged", unchanged=before == after, files=after)
    require(before == after, "the model files are unchanged", {"before": before, "after": after})


def main():
    root, phase, *rest = sys.argv[1:]
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    if phase == "install":
        install(root)
    elif phase == "link":
        model_dir, model_id = rest
        link(root, model_dir, model_id, {".gguf"})
    elif phase == "serve":
        serve(root, *rest[:2])
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
