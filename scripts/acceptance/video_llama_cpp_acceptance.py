#!/usr/bin/env python3
"""Live video-understanding acceptance through Pumas (ADR 0010, A1-A3).

Runs a debug `pumas-rpc` on an isolated launcher root whose library holds a
GGUF vision model with its projector (hard links of library files, so no copy
is made) and whose `llama-cpp-versions` points at an installed llama.cpp. It
serves the model on a dedicated GPU llama.cpp profile, then checks through the
public HTTP routes:

- A1: `/v1/served-models` reports `video` for the model, and `chat_generation`
  accepts it; with `ffmpeg`/`ffprobe` hidden from the runtime's PATH, `video`
  is listed unavailable with the reason and a video part is refused with it.
- A2: the model answers a question about a synthetic clip of a red square
  moving left to right (generated with ffmpeg's lavfi sources).
- A3: a clip whose bytes do not match its declared container is refused
  with `invalid_request`.

Run it under `~/.cache/pumas-agents/gpu.sh`. Usage:

    video_llama_cpp_acceptance.py ROOT MODEL_DIR LLAMA_VERSIONS_DIR VERSION
"""

import base64
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

REPO = Path(__file__).resolve().parents[2]
BINARY = REPO / "rust/target/debug/pumas-rpc"
PROFILE_ID = "video-acceptance"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
QUESTION = (
    "In this video, what colour is the moving square, and in which direction does it "
    "move: left to right, or right to left? Answer in one sentence."
)


def emit(phase, **fields):
    print(json.dumps({"phase": phase, **fields}), flush=True)


def require(condition, label, value=None):
    if not condition:
        raise RuntimeError(f"{label}: {json.dumps(value)[:2000] if value is not None else ''}")


def request_json(base, path, body=None, timeout=60):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(base + path, data=data, method="POST" if data else "GET",
                                     headers={"content-type": "application/json"})
    try:
        with HTTP.open(request, timeout=timeout) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as error:
        return error.code, json.loads(error.read() or b"null")


def rpc(base, method, params=None, timeout=60):
    status, reply = request_json(base, "/rpc", {"jsonrpc": "2.0", "id": 1, "method": method,
                                                "params": params or {}}, timeout)
    require(status == 200 and "error" not in reply, f"RPC {method}", reply)
    return reply["result"]


def synthetic_clip(directory):
    clip = Path(directory) / "moving_red_square.mp4"
    subprocess.run([
        "ffmpeg", "-loglevel", "error", "-y",
        "-f", "lavfi", "-i", "color=c=white:s=320x240:d=3:r=12",
        "-f", "lavfi", "-i", "color=c=red:s=60x60:d=3:r=12",
        "-filter_complex", "[0][1]overlay=x='10+t*80':y=90:shortest=1",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", str(clip),
    ], check=True)
    return base64.b64encode(clip.read_bytes()).decode()


def operation(base, alias, clip_base64, encoding="mp4"):
    return request_json(base, "/v1/model-operations", {
        "contract_version": 1, "request_id": "video-acceptance", "model": alias,
        "input": {"kind": "messages", "messages": [{"role": "user", "content": [
            {"kind": "text", "text": QUESTION},
            {"kind": "video", "encoding": encoding, "data_base64": clip_base64},
        ]}]},
        "output": "text", "options": {"kind": "text_generation", "max_tokens": 64, "temperature": 0},
    }, timeout=600)


def run(root, model_dir, versions, version, path_value, label):
    env = {**os.environ, "PATH": path_value, "XDG_CONFIG_HOME": str(root / "config"),
           "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config")}
    env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
    # The backend reads saved tokens from the OS keychain at startup: never the
    # caller's Secret Service (ADR 0016).
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
    if sys.platform == "darwin":  # dirs::config_dir() there ignores XDG_CONFIG_HOME
        env["HOME"] = str(root / "home")
    log_path = root / f"rpc-{label}.log"
    with log_path.open("wb") as log:
        process = subprocess.Popen([str(BINARY), "--launcher-root", str(root), "--port", "0"],
                                   cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True)
    base = None
    try:
        deadline = time.monotonic() + 120
        while base is None and time.monotonic() < deadline:
            match = re.search(r"RPC_PORT=(\d+)", log_path.read_text(errors="replace"))
            if match:
                base = f"http://127.0.0.1:{match[1]}"
            require(process.poll() is None, "RPC exited", log_path.read_text(errors="replace")[-3000:])
            time.sleep(0.2)
        require(base is not None, "RPC port")
        imported = rpc(base, "import_model_in_place", {
            "model_dir": str(model_dir), "official_name": "Qwen3-VL-2B-Instruct-GGUF",
            "family": "qwen3_vl", "model_type": "vlm"}, timeout=600)
        require(imported.get("success") is True or imported.get("model_id"), "import", imported)
        model_id = imported["model_id"]
        profile = rpc(base, "upsert_runtime_profile", {"profile": {
            "profile_id": PROFILE_ID, "provider": "llama_cpp",
            "provider_mode": "llama_cpp_dedicated", "management_mode": "managed",
            "name": "Video acceptance", "enabled": True,
            "device": {"mode": "gpu", "gpu_layers": -1},
            "scheduler": {"auto_load": True, "max_concurrent_models": 1},
            **({"runtime_version": version} if version else {})}})
        require(profile.get("success") is True, "profile", profile)
        served = rpc(base, "serve_model", {"request": {"model_id": model_id, "config": {
            "provider": "llama_cpp", "profile_id": PROFILE_ID, "device_mode": "gpu",
            "keep_loaded": True, "model_alias": "video-vl"}}}, timeout=600)
        require(served.get("loaded") is True, "serve", served)
        _, models = request_json(base, "/v1/served-models")
        entry = next(m for m in models["models"] if m["model"] == "video-vl")
        chat = next(c for c in entry["capabilities"] if c["capability"] == "chat_generation")
        emit(f"{label}:discovery", modalities=entry["modalities"],
             chat_input_modalities=chat["input_modalities"], chat_availability=chat["availability"])
        with tempfile.TemporaryDirectory() as scratch:
            clip = synthetic_clip(scratch)
        status, answer = operation(base, "video-vl", clip)
        emit(f"{label}:answer", status=status, body=answer)
        status, refused = operation(base, "video-vl", clip, encoding="webm")
        emit(f"{label}:mismatched_container", status=status, body=refused)
        require(status == 400 and refused.get("error", {}).get("code") == "invalid_request",
                "A3 mismatched container refusal", refused)
        return entry, chat, answer
    finally:
        if base is not None:
            try:
                rpc(base, "stop_runtime_profile", {"profile_id": PROFILE_ID}, timeout=120)
            except Exception as error:  # noqa: BLE001 - report and still stop the process
                emit("stop_failed", error=str(error))
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=60)


def main():
    root, model_dir, versions, version = (Path(sys.argv[1]), Path(sys.argv[2]),
                                          Path(sys.argv[3]), sys.argv[4])
    root.mkdir(parents=True, exist_ok=True)
    link = root / "llama-cpp-versions"
    if not link.exists():
        link.symlink_to(versions)
    # A1/A2 with the host's PATH (ffmpeg present).
    entry, chat, answer = run(root, model_dir, versions, version, os.environ["PATH"], "with-ffmpeg")
    require("video" in entry["modalities"]["input"] and "video" in chat["input_modalities"],
            "A1 video declared and accepted", entry)
    text = answer["result"]["text"].lower()
    require("red" in text and "left to right" in text, "A2 answer", answer)
    # A1 negative: a PATH with only the tools the runtime wrapper needs.
    tools = root / "path-without-ffmpeg"
    tools.mkdir(exist_ok=True)
    for name in ("dirname", "readlink", "realpath", "basename", "sh"):
        target = tools / name
        if not target.exists():
            target.symlink_to(f"/usr/bin/{name}")
    entry, chat, answer = run(root, model_dir, versions, version, str(tools), "without-ffmpeg")
    unavailable = entry["modalities"].get("unavailable", [])
    require(any(u["modality"] == "video" and "ffmpeg" in u["reason"] for u in unavailable)
            and "video" not in chat["input_modalities"], "A1 unavailable reason", entry)
    require(answer.get("error", {}).get("code") == "capability_unavailable", "A1 refusal", answer)
    emit("accepted")


if __name__ == "__main__":
    main()
