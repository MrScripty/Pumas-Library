#!/usr/bin/env python3
"""Qualify llama.cpp as a Pumas-managed runtime on this host, through RPC only.

Usage:

    llama_cpp_managed_acceptance.py PUMAS_RPC ROOT --variant cpu [--device cpu]
        [--install-only VARIANT ...] [--evidence FILE] [--installed-tag TAG]

On a fresh scratch launcher root ROOT, a real `pumas-rpc`:

1. lists today's llama.cpp releases (no tag is pinned) and installs the newest
   `+VARIANT` build through Pumas, unless `--installed-tag` names a build
   already installed under ROOT;
2. downloads a tiny GGUF (`ggml-org/tiny-llamas`, stories15M Q4_0, 19 MB)
   through Pumas into the scratch library;
3. serves it on a dedicated llama.cpp profile and on a router profile, and
   checks `/health` and a completion through the gateway on each;
4. restarts both (stop, then serve again): each gets a new process;
5. stops both: no llama.cpp process started from ROOT is left, and both
   ports are free;
6. serves both again, then kills `pumas-rpc` outright, as a crash would:
   every llama.cpp process started from ROOT must end with it;
7. starts a second `pumas-rpc` on ROOT, serves from the persisted install and
   profiles, and shuts the backend down through RPC: nothing is left.

Each `--install-only VARIANT` also installs the newest `+VARIANT` build and
records the files it placed beside `llama-server` (for example the CUDA
runtime DLLs of a Windows CUDA build). Evidence is printed as JSON lines and
written to `--evidence`.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
WINDOWS = os.name == "nt"
SERVER = "llama-server.exe" if WINDOWS else "llama-server"
MODEL = {
    "repo_id": "ggml-org/tiny-llamas",
    "family": "llama",
    "official_name": "stories15M",
    "model_type": "llm",
    "filenames": ["stories15M-q4_0.gguf"],
}
PROFILES = {
    "dedicated": ("llama-cpp-acceptance-dedicated", "llama_cpp_dedicated"),
    "router": ("llama-cpp-acceptance-router", "llama_cpp_router"),
}
EVIDENCE: dict = {"host": sys.platform, "steps": []}


def emit(step, **fields):
    record = {"step": step, **fields}
    EVIDENCE["steps"].append(record)
    print(json.dumps(record, default=str), flush=True)


def require(condition, what, detail=None):
    if not condition:
        raise RuntimeError(f"{what}: {json.dumps(detail, default=str)[:3000]}")


def request_json(url, body=None, timeout=60):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url,
        data=data,
        method="POST" if data is not None else "GET",
        headers={"content-type": "application/json"},
    )
    try:
        with HTTP.open(request, timeout=timeout) as response:
            raw = response.read()
            status = response.status
    except urllib.error.HTTPError as error:
        raw, status = error.read(), error.code
    try:
        return status, json.loads(raw or b"null")
    except json.JSONDecodeError:
        return status, raw.decode(errors="replace")


def rpc(base, method, params=None, timeout=120):
    body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}
    status, reply = request_json(base + "/rpc", body, timeout)
    require(status == 200 and isinstance(reply, dict) and "error" not in reply, method, reply)
    return reply["result"]


def backend_environment(root):
    """The host's environment minus interpreter selectors, homed in ROOT."""
    blocked = ("PYTHON", "VIRTUAL_ENV", "CONDA", "LD_LIBRARY_PATH", "DYLD_")
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(blocked)}
    env.pop("GITHUB_TOKEN", None)
    env.update(
        HOME=str(root),
        USERPROFILE=str(root),
        APPDATA=str(root / "config"),
        LOCALAPPDATA=str(root / "local-config"),
        XDG_CONFIG_HOME=str(root / "config"),
        XDG_CACHE_HOME=str(root / "cache"),
        PUMAS_REGISTRY_DB_PATH=str(root / "registry.db"),
        TMPDIR=str(root / "tmp"),
        TMP=str(root / "tmp"),
        TEMP=str(root / "tmp"),
    )
    env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
    # The backend reads saved tokens from the OS keychain at startup: never the
    # caller's Secret Service (ADR 0016).
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
    (root / "tmp").mkdir(parents=True, exist_ok=True)
    return env


class Backend:
    def __init__(self, binary, root, label, killed_pid=None):
        self.log_path = root / f"pumas-rpc-{label}.log"
        self.start(binary, root)
        failure = re.search(r"PUMAS_STARTUP_FAILURE=(\{.*\})", self.log_tail())
        if self.base is None and failure and killed_pid is not None:
            # A killed backend leaves its registry entry. Release exactly the
            # entry of the process this script killed, as the GUI offers to.
            stale = json.loads(failure[1]).get("stale_instance") or {}
            require(
                stale.get("pid") == killed_pid and stale.get("surviving_processes") == [],
                "stale entry of the killed backend",
                stale,
            )
            released = subprocess.run(
                [
                    str(binary),
                    "--release-stale-instance",
                    "--launcher-root",
                    str(root),
                    "--expected-pid",
                    str(stale["pid"]),
                    "--expected-started-at",
                    stale["started_at"],
                ],
                env=backend_environment(root),
                capture_output=True,
                text=True,
                timeout=120,
            )
            emit("released_stale_entry", pid=stale["pid"], status=released.returncode)
            require(released.returncode == 0, "release the stale entry", released.stderr[-2000:])
            self.start(binary, root)
        require(self.base is not None, "pumas-rpc did not start", self.log_tail())

    def start(self, binary, root):
        flags = subprocess.CREATE_NEW_PROCESS_GROUP if WINDOWS else 0
        with self.log_path.open("wb") as log:
            self.process = subprocess.Popen(
                [str(binary), "--launcher-root", str(root), "--port", "0"],
                cwd=root,
                env=backend_environment(root),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=not WINDOWS,
                creationflags=flags,
            )
        deadline = time.monotonic() + 120
        self.base = None
        while self.base is None:
            match = re.search(r"RPC_PORT=(\d+)", self.log_path.read_text(errors="replace"))
            if match:
                self.base = f"http://127.0.0.1:{match[1]}"
                return
            if self.process.poll() is not None:
                return
            require(
                time.monotonic() < deadline, "pumas-rpc did not announce a port", self.log_tail()
            )
            time.sleep(0.2)

    def log_tail(self):
        return self.log_path.read_text(errors="replace")[-4000:]

    def rpc(self, method, params=None, timeout=120):
        return rpc(self.base, method, params, timeout)

    def kill(self):
        """End the backend outright, as a crash would: no cleanup runs."""
        if WINDOWS:
            self.process.kill()  # TerminateProcess
        else:
            os.kill(self.process.pid, signal.SIGKILL)
        self.process.wait(timeout=60)

    def shutdown(self):
        try:
            self.rpc("shutdown", timeout=60)
        except Exception as error:  # noqa: BLE001 - the backend may close the socket first
            emit("shutdown_reply", error=str(error)[:300])
        try:
            self.process.wait(timeout=120)
        except subprocess.TimeoutExpired:
            self.kill()
            raise RuntimeError("pumas-rpc did not exit after shutdown") from None


def runtime_processes(root):
    """PIDs of llama.cpp processes whose executable lies under ROOT."""
    marker = str(root.resolve()).lower()
    found = []
    if WINDOWS:
        script = (
            "Get-CimInstance Win32_Process -Filter \"Name='llama-server.exe'\" | "
            'ForEach-Object { "$($_.ProcessId)`t$($_.ExecutablePath)" }'
        )
        output = subprocess.run(
            ["powershell", "-NoProfile", "-Command", script],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        for line in output.splitlines():
            pid, _, path = line.partition("\t")
            if pid.strip().isdigit() and marker in path.lower():
                found.append(int(pid))
    else:
        output = subprocess.run(
            ["ps", "-A", "-o", "pid=,stat=,args="], capture_output=True, text=True, check=True
        ).stdout
        for line in output.splitlines():
            fields = line.split(None, 2)
            if len(fields) < 3 or fields[1].startswith("Z"):
                continue
            if SERVER in fields[2] and marker in fields[2].lower():
                found.append(int(fields[0]))
    return found


def wait_until(what, condition, seconds=30):
    deadline = time.monotonic() + seconds
    while True:
        value = condition()
        if value:
            return value
        require(time.monotonic() < deadline, f"timed out: {what}")
        time.sleep(0.25)


def port_is_free(port):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        if not WINDOWS:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            probe.bind(("127.0.0.1", port))
            return True
        except OSError:
            return False


def newest_tag(backend, variant):
    listing = backend.rpc(
        "get_available_versions", {"app_id": "llama-cpp", "force_refresh": True}, timeout=600
    )
    versions = listing.get("versions") or []
    tags = [v.get("tagName") or v.get("tag_name") for v in versions]
    wanted = [tag for tag in tags if isinstance(tag, str) and tag.endswith(f"+{variant}")]
    emit(
        "listing",
        variants=sorted({t.rsplit("+", 1)[-1] for t in tags if t and "+" in t}),
        newest=wanted[:3],
    )
    require(wanted, f"no +{variant} build listed", tags[:40])
    return wanted[0]


def install(backend, root, tag):
    started = backend.rpc("install_version", {"app_id": "llama-cpp", "tag": tag}, timeout=600)
    emit("install_started", tag=tag, reply=started)
    deadline = time.monotonic() + 3600
    while True:
        progress = backend.rpc("get_installation_progress", {"app_id": "llama-cpp"})
        if isinstance(progress, dict):
            if progress.get("success") is False or progress.get("error"):
                raise RuntimeError(f"install of {tag} failed: {json.dumps(progress)[:3000]}")
            if progress.get("success") is True and progress.get("completedAt"):
                break
        installed = backend.rpc("get_installed_versions", {"app_id": "llama-cpp"})
        names = installed.get("versions") if isinstance(installed, dict) else installed
        if isinstance(names, list) and tag in [
            n if isinstance(n, str) else n.get("tag") for n in names
        ]:
            break
        require(time.monotonic() < deadline, f"install of {tag} timed out", progress)
        time.sleep(3)
    version_dir = root / "llama-cpp-versions" / tag
    servers = sorted(version_dir.rglob(SERVER))
    require(servers, f"{SERVER} not installed", [str(p) for p in version_dir.rglob("*")][:50])
    # The build's own server sits beside its libraries; a `bin/` entry point
    # may sit alone.
    listing = {
        str(server.relative_to(root)): sorted(
            p.name for p in server.parent.iterdir() if p.is_file()
        )
        for server in servers
    }
    emit("installed", tag=tag, servers=listing)
    return listing


def download_model(backend):
    # A rerun on the same scratch root serves the copy already downloaded.
    models = backend.rpc("get_models").get("models", {})
    for model_id, record in models.items():
        if (
            "ggml-org--tiny-llamas" in model_id
            and record.get("artifact", {}).get("state") == "complete"
        ):
            emit("model_present", model_id=model_id)
            return model_id
    started = backend.rpc("start_model_download_from_hf", MODEL, timeout=300)
    require(
        started.get("success") is True and started.get("download_id"), "download start", started
    )
    deadline = time.monotonic() + 1200
    status, model_id = {}, None
    while time.monotonic() < deadline:
        status = backend.rpc("get_model_download_status", {"download_id": started["download_id"]})
        model_id = status.get("libraryModelId") or model_id
        if status.get("status") in {"completed", "error", "cancelled"}:
            break
        time.sleep(2)
    require(status.get("status") == "completed" and model_id, "model download", status)
    emit("model_downloaded", model_id=model_id, repo=MODEL["repo_id"], files=MODEL["filenames"])
    return model_id


def upsert_profiles(backend, tag, device):
    gpu_layers = 0 if device == "cpu" else -1
    for profile_id, mode in PROFILES.values():
        reply = backend.rpc(
            "upsert_runtime_profile",
            {
                "profile": {
                    "profile_id": profile_id,
                    "provider": "llama_cpp",
                    "provider_mode": mode,
                    "management_mode": "managed",
                    "name": profile_id,
                    "enabled": True,
                    "device": {"mode": device, "gpu_layers": gpu_layers},
                    "scheduler": {"auto_load": True, "max_concurrent_models": 1},
                    "runtime_version": tag,
                }
            },
        )
        require(reply.get("success") is True, f"upsert {profile_id}", reply)


def profile_status(backend, profile_id):
    snapshot = backend.rpc("get_runtime_profiles_snapshot")["snapshot"]
    status = next((s for s in snapshot["statuses"] if s["profile_id"] == profile_id), None)
    profile = next(p for p in snapshot["profiles"] if p["profile_id"] == profile_id)
    return status or {}, profile


def serve(backend, root, kind, model_id, device):
    profile_id, _ = PROFILES[kind]
    alias = f"stories-{kind}"
    served = backend.rpc(
        "serve_model",
        {
            "request": {
                "model_id": model_id,
                "config": {
                    "provider": "llama_cpp",
                    "profile_id": profile_id,
                    "device_mode": device if kind == "dedicated" else "auto",
                    "keep_loaded": True,
                    "model_alias": alias,
                },
            }
        },
        timeout=600,
    )
    if served.get("loaded") is not True:
        log = root / "launcher-data"
        tails = {
            str(p.relative_to(root)): p.read_text(errors="replace")[-3000:]
            for p in log.rglob("*.log")
            if "llama" in p.name or "server" in p.name
        }
        require(False, f"serve on the {kind} profile", {"reply": served, "logs": tails})
    status, profile = profile_status(backend, profile_id)
    endpoint = status.get("endpoint_url") or profile.get("endpoint_url")
    pid = status.get("pid")
    require(status.get("state") == "running" and pid and endpoint, f"{kind} status", status)
    health_status, health = request_json(endpoint.rstrip("/") + "/health", timeout=30)
    require(health_status == 200, f"{kind} /health", health)
    if kind == "router":
        # The gateway routes to a router model once Pumas observes the router.
        def observed():
            serving = backend.rpc("get_serving_status")
            rows = (serving.get("snapshot") or serving).get("router_profiles") or []
            row = next((r for r in rows if r.get("profile_id") == profile_id), None)
            observed.last = row
            return row and row.get("observation_state") == "current"

        observed.last = None
        try:
            wait_until("router observation current", observed, seconds=60)
        except RuntimeError:
            require(False, "router observation", observed.last)
        emit("router_observed", sync=observed.last)
    started = time.monotonic()
    code, completion = request_json(
        backend.base + "/v1/completions",
        {"model": alias, "prompt": "Once upon a time", "max_tokens": 24, "temperature": 0},
        timeout=300,
    )
    text = (
        (completion.get("choices") or [{}])[0].get("text") if isinstance(completion, dict) else None
    )
    require(
        code == 200 and isinstance(text, str) and text.strip(), f"{kind} completion", completion
    )
    log = root / "launcher-data" / "runtime-profiles" / "llama-cpp" / profile_id / "runtime.log"
    devices = [
        line.strip()[:240]
        for line in (log.read_text(errors="replace") if log.is_file() else "").splitlines()
        if re.search(r"device|offload|Metal|MTL|CUDA|Vulkan", line)
    ]
    emit(
        "served",
        kind=kind,
        pid=pid,
        endpoint=endpoint,
        health=health,
        completion=text,
        seconds=round(time.monotonic() - started, 2),
        processes=runtime_processes(root),
        device_log=devices[:8],
    )
    return pid, int(endpoint.rsplit(":", 1)[1].split("/")[0])


def stop(backend, root, kind, pid, port):
    profile_id, _ = PROFILES[kind]
    reply = backend.rpc("stop_runtime_profile", {"profile_id": profile_id}, timeout=120)
    wait_until(f"{kind} process {pid} gone", lambda: pid not in runtime_processes(root))
    wait_until(f"{kind} port {port} free", lambda: port_is_free(port))
    status, _ = profile_status(backend, profile_id)
    require(status.get("state") in {"stopped", None}, f"{kind} stopped", status)
    emit("stopped", kind=kind, pid=pid, port=port, reply=reply)


def no_orphans(root, after):
    left = wait_until(
        f"no llama.cpp process from the scratch root after {after}",
        lambda: not runtime_processes(root) and ["none"],
        seconds=30,
    )
    emit("no_orphans", after=after, left=left == ["none"] and [])


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", type=Path)
    parser.add_argument("root", type=Path)
    parser.add_argument("--variant", required=True)
    parser.add_argument("--device", default="cpu", choices=["cpu", "gpu", "auto"])
    parser.add_argument("--install-only", action="append", default=[])
    parser.add_argument("--installed-tag")
    parser.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    root.mkdir(parents=True, exist_ok=True)
    binary = args.binary.resolve()
    if WINDOWS and binary.suffix != ".exe":
        binary = binary.with_name(binary.name + ".exe")
    require(binary.is_file(), "pumas-rpc binary", str(binary))
    EVIDENCE.update(variant=args.variant, device=args.device)
    backend = Backend(binary, root, "first")
    try:
        tag = args.installed_tag or newest_tag(backend, args.variant)
        if args.installed_tag:
            emit("preinstalled", tag=tag)
        else:
            install(backend, root, tag)
        for variant in args.install_only:
            listing = install(backend, root, newest_tag(backend, variant))
            if WINDOWS and variant.startswith("cuda"):
                # The CUDA runtime comes with the build, beside its CUDA backend.
                cuda_dirs = [files for files in listing.values() if "ggml-cuda.dll" in files]
                prefixes = ("cudart64_", "cublas64_", "cublaslt64_")
                require(
                    cuda_dirs
                    and all(
                        any(name.lower().startswith(prefix) for name in files)
                        for files in cuda_dirs
                        for prefix in prefixes
                    ),
                    "CUDA runtime DLLs beside ggml-cuda.dll",
                    listing,
                )
                emit("cuda_runtime_placed", variant=variant)
        model_id = download_model(backend)
        upsert_profiles(backend, tag, args.device)

        first = {kind: serve(backend, root, kind, model_id, args.device) for kind in PROFILES}
        for kind, (pid, port) in first.items():
            stop(backend, root, kind, pid, port)
        restarted = {kind: serve(backend, root, kind, model_id, args.device) for kind in PROFILES}
        for kind in PROFILES:
            require(
                restarted[kind][0] != first[kind][0],
                f"{kind} restart owns a new process",
                [first[kind], restarted[kind]],
            )
            emit("restarted", kind=kind, before=first[kind][0], after=restarted[kind][0])
        for kind, (pid, port) in restarted.items():
            stop(backend, root, kind, pid, port)
        no_orphans(root, "stop")

        for kind in PROFILES:
            serve(backend, root, kind, model_id, args.device)
        running = runtime_processes(root)
        require(len(running) >= 2, "both profiles running before the crash", running)
        killed = backend.process.pid
        backend.kill()
        emit("backend_killed", pid=killed, running_before=running)
        no_orphans(root, "a killed backend")

        backend = Backend(binary, root, "second", killed_pid=killed)
        again = {kind: serve(backend, root, kind, model_id, args.device) for kind in PROFILES}
        backend.shutdown()
        emit("backend_shut_down", served=again)
        no_orphans(root, "backend shutdown")
        EVIDENCE["result"] = "passed"
    except BaseException as error:
        EVIDENCE["result"] = f"failed: {error}"[:4000]
        EVIDENCE["backend_log"] = backend.log_tail()
        raise
    finally:
        if backend.process.poll() is None:
            try:
                backend.shutdown()
            except Exception:  # noqa: BLE001 - already failing; end it outright
                backend.kill()
        if args.evidence:
            args.evidence.parent.mkdir(parents=True, exist_ok=True)
            args.evidence.write_text(json.dumps(EVIDENCE, indent=2, default=str))
        if EVIDENCE.get("result") == "passed" and os.environ.get("CI"):
            shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
