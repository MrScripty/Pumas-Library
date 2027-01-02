#!/usr/bin/env python3
"""Install a Torch runtime through a debug `pumas-rpc` on an isolated root.

Used before live generation acceptance when the runtime must carry packages a
newer resolver adds (for example `sdnq` for declared SDNQ quantization). The
install goes through Pumas's own preview, install and probe RPCs; nothing is
installed by hand. Usage:

    torch_runtime_install.py ROOT TAG BUILD
"""

import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import urllib.request

REPO = Path(__file__).resolve().parents[2]
BINARY = REPO / "rust/target/debug/pumas-rpc"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def rpc(base, method, params=None, timeout=900):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode()
    request = urllib.request.Request(base + "/rpc", data=body, headers={"content-type": "application/json"})
    with HTTP.open(request, timeout=timeout) as response:
        reply = json.loads(response.read())
    if "error" in reply:
        raise RuntimeError(f"{method}: {json.dumps(reply)[:2000]}")
    return reply["result"]


def main():
    root, tag, build = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
    root.mkdir(parents=True, exist_ok=True)
    env = {**os.environ, "XDG_CONFIG_HOME": str(root / "config"),
           "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config")}
    env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
    # The backend reads saved tokens from the OS keychain at startup: never the
    # caller's Secret Service (ADR 0016).
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
    if sys.platform == "darwin":  # dirs::config_dir() there ignores XDG_CONFIG_HOME
        env["HOME"] = str(root / "home")
    log_path = root / "rpc-torch-install.log"
    with log_path.open("wb") as log:
        process = subprocess.Popen([str(BINARY), "--launcher-root", str(root), "--port", "0"],
                                   cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True)
    try:
        base = None
        while base is None:
            match = re.search(r"RPC_PORT=(\d+)", log_path.read_text(errors="replace"))
            base = f"http://127.0.0.1:{match[1]}" if match else None
            if process.poll() is not None:
                raise RuntimeError(log_path.read_text(errors="replace")[-3000:])
            time.sleep(0.2)
        options = rpc(base, "get_torch_release_options", {"tag": tag}, timeout=900)
        print(json.dumps({"phase": "options", "status": options.get("status")}), flush=True)
        preview = rpc(base, "preview_torch_runtime",
                      {"tag": tag, "build": build, "python": "auto", "adapter": "none"})
        if preview.get("status") != "ready":
            raise RuntimeError(f"preview: {json.dumps(preview)[:2000]}")
        started = rpc(base, "install_version", {"appId": "torch", "tag": tag,
                                                "previewId": preview["preview"]["previewId"]})
        print(json.dumps({"phase": "install_started", "result": started}), flush=True)
        while True:
            time.sleep(30)
            progress = rpc(base, "get_installation_progress", {"appId": "torch"})
            stage = progress.get("stage") if isinstance(progress, dict) else progress
            if progress is None or (isinstance(progress, dict) and (
                    progress.get("completedAt") or progress.get("error")
                    or progress.get("success") is not None)):
                print(json.dumps({"phase": "install_finished", "progress": progress})[:3000], flush=True)
                break
            print(json.dumps({"phase": "progress", "stage": stage}), flush=True)
        probe = rpc(base, "get_torch_runtime_probe", {"tag": tag}, timeout=300)
        print(json.dumps({"phase": "probe", "probe": probe})[:4000], flush=True)
    finally:
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=60)


if __name__ == "__main__":
    main()
