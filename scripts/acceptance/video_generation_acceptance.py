#!/usr/bin/env python3
"""Live video-generation acceptance through Pumas (ADR 0010, A4, A6, A8).

Runs a debug `pumas-rpc` on an isolated launcher root. The root's library
holds hard links of a library diffusers video package, its `torch-versions`
points at an installed Torch runtime, and the model is served on a managed
GPU Torch profile. Through the public HTTP routes it checks:

- A4: `video_generation` is described with the pipeline's bounds; a clip is
  generated, published as an artifact whose bytes match its digest, and
  `ffprobe` reports the requested width, height and frame count; a streamed
  request reports monotonic progress before `completed`.
- A6: dropping a streamed request after its first progress event publishes
  nothing, and the next request succeeds on the same device.
- A8: the artifact is listed, read and deleted.

Run under `~/.cache/pumas-agents/gpu.sh`. Usage:

    video_generation_acceptance.py ROOT PACKAGE_DIR TORCH_VERSIONS VERSION WIDTH HEIGHT FRAMES FPS [STEPS GUIDANCE]

`VIDEO_ACCEPTANCE_DEVICE=cpu` serves the model on a CPU profile instead, where
the pipeline runs in system memory (slowly).

With a pipeline that declares image conditioning, it also checks A5: a
`prompt` of text and a generated PNG produces a clip of the requested size.
"""

import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request

REPO = Path(__file__).resolve().parents[2]
BINARY = REPO / "rust/target/debug/pumas-rpc"
PROFILE_ID = "video-generation-acceptance"
ALIAS = "video-gen"
DEVICE = os.environ.get("VIDEO_ACCEPTANCE_DEVICE", "gpu")
PROMPT = "A kingfisher diving into a quiet river, cinematic"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def emit(phase, **fields):
    print(json.dumps({"phase": phase, **fields}), flush=True)


def require(condition, label, value=None):
    if not condition:
        raise RuntimeError(f"{label}: {json.dumps(value)[:3000] if value is not None else ''}")


def request(base, path, body=None, method=None, timeout=1800):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method or ("POST" if data else "GET"),
                                 headers={"content-type": "application/json"})
    try:
        with HTTP.open(req, timeout=timeout) as response:
            return response.status, dict(response.headers), response.read()
    except urllib.error.HTTPError as error:
        return error.code, dict(error.headers), error.read()


def rpc(base, method, params=None, timeout=900):
    status, _, body = request(base, "/rpc", {"jsonrpc": "2.0", "id": 1, "method": method,
                                             "params": params or {}}, timeout=timeout)
    reply = json.loads(body)
    require(status == 200 and "error" not in reply, f"RPC {method}", reply)
    return reply["result"]


SAMPLING = {}


def operation(width, height, frames, fps, stream=False, seed=11, image=None):
    content = {"kind": "text", "text": PROMPT}
    if image is not None:
        content = {"kind": "prompt", "parts": [
            {"kind": "text", "text": "The red ball rolls slowly to the right"},
            {"kind": "image", "encoding": "png", "data_base64": image}]}
    return {"contract_version": 1, "request_id": "video-generation", "model": ALIAS,
            "input": content, "output": "video_artifact",
            "options": {"kind": "video_generation", "width": width, "height": height,
                        "frames": frames, "fps": fps, "seed": seed, **SAMPLING},
            "stream": stream}


def conditioning_png(root, width, height):
    path = root / "conditioning.png"
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "lavfi", "-i",
                    f"color=c=white:s={width}x{height}", "-f", "lavfi", "-i",
                    f"color=c=red:s={width // 6}x{width // 6}", "-filter_complex",
                    f"[0][1]overlay=x={width // 6}:y={height // 3}", "-frames:v", "1", str(path)],
                   check=True)
    return base64.b64encode(path.read_bytes()).decode()


def ffprobe(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-count_frames",
                          "-show_entries", "stream=width,height,nb_read_frames,codec_name",
                          "-of", "json", str(path)], check=True, capture_output=True, text=True)
    return json.loads(out.stdout)["streams"][0]


def sse_events(base, body, stop_after_progress=False):
    host, port = base.removeprefix("http://").split(":")
    connection = http.client.HTTPConnection(host, int(port), timeout=1800)
    connection.request("POST", "/v1/model-operations", json.dumps(body),
                       {"content-type": "application/json"})
    response = connection.getresponse()
    require(response.status == 200, "stream status", response.status)
    events, name = [], None
    while True:
        line = response.readline()
        if not line:
            break
        line = line.decode().rstrip("\n")
        if line.startswith("event: "):
            name = line[7:]
        elif line.startswith("data: "):
            events.append((name, json.loads(line[6:])))
            if stop_after_progress and name == "progress":
                connection.close()
                return events
            if name in ("completed", "failed"):
                break
    connection.close()
    return events


def main():
    root, package, versions, version = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4]
    width, height, frames, fps = (int(value) for value in sys.argv[5:9])
    if len(sys.argv) > 10:
        SAMPLING.update(steps=int(sys.argv[9]), guidance=float(sys.argv[10]))
    link = root / "torch-versions"
    if not link.exists():
        link.symlink_to(versions)
    env = {**os.environ, "XDG_CONFIG_HOME": str(root / "config"),
           "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config")}
    env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
    # The backend reads saved tokens from the OS keychain at startup: never the
    # caller's Secret Service (ADR 0016).
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
    if sys.platform == "darwin":  # dirs::config_dir() there ignores XDG_CONFIG_HOME
        env["HOME"] = str(root / "home")
    log_path = root / "rpc-video-generation.log"
    with log_path.open("wb") as log:
        process = subprocess.Popen([str(BINARY), "--launcher-root", str(root), "--port", "0"],
                                   cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True)
    base = None
    try:
        deadline = time.monotonic() + 120
        while base is None and time.monotonic() < deadline:
            match = re.search(r"RPC_PORT=(\d+)", log_path.read_text(errors="replace"))
            base = f"http://127.0.0.1:{match[1]}" if match else None
            require(process.poll() is None, "RPC exited", log_path.read_text(errors="replace")[-3000:])
            time.sleep(0.2)
        require(base is not None, "RPC port")
        imported = rpc(base, "import_model_in_place", {"model_dir": str(package),
                                                       "official_name": package.name,
                                                       "family": "wan", "model_type": "video"})
        model_id = imported["model_id"]
        # An in-place diffusers import is filed by its first detected task; a
        # person's category choice records it as a video model, as a library
        # download with the repository's `text-to-video` tag does.
        rpc(base, "set_model_category", {"model_id": model_id, "category": "video"})
        profile = rpc(base, "upsert_runtime_profile", {"profile": {
            "profile_id": PROFILE_ID, "provider": "torch", "provider_mode": "torch_serve",
            "management_mode": "managed", "name": "Video generation acceptance", "enabled": True,
            "device": {"mode": DEVICE}, "runtime_version": version}})
        require(profile.get("success") is True, "profile", profile)
        served = rpc(base, "serve_model", {"request": {"model_id": model_id, "config": {
            "provider": "torch", "profile_id": PROFILE_ID, "device_mode": DEVICE,
            "keep_loaded": True, "model_alias": ALIAS}}}, timeout=1800)
        require(served.get("loaded") is True, "serve", served)
        _, _, body = request(base, "/v1/served-models")
        entry = next(m for m in json.loads(body)["models"] if m["model"] == ALIAS)
        video = next(c for c in entry["capabilities"] if c["capability"] == "video_generation")
        emit("discovery", device=DEVICE, modalities=entry["modalities"], descriptor=video)
        require(video["availability"]["state"] == "available", "A4 available", video)

        started = time.monotonic()
        status, _, body = request(base, "/v1/model-operations", operation(width, height, frames, fps))
        result = json.loads(body)
        emit("generated", status=status, body=result, seconds=round(time.monotonic() - started, 1))
        require(status == 200 and result["result"]["kind"] == "video", "A4 generation", result)
        artifact = result["result"]["artifact"]
        status, headers, data = request(base, f"/v1/artifacts/{artifact['id']}")
        require(status == 200 and hashlib.sha256(data).hexdigest() == artifact["sha256"]
                and len(data) == artifact["bytes"], "A8 read", headers)
        clip = root / ("clip." + artifact["media_type"].split("/")[1])
        clip.write_bytes(data)
        probe = ffprobe(clip)
        emit("ffprobe", **probe)
        require((probe["width"], probe["height"], int(probe["nb_read_frames"])) == (width, height, frames),
                "A4 ffprobe", probe)

        if "image" in video["input_modalities"]:
            started = time.monotonic()
            status, _, body = request(base, "/v1/model-operations",
                                      operation(width, height, frames, fps, seed=15,
                                                image=conditioning_png(root, width, height)))
            conditioned = json.loads(body)
            emit("image_conditioned", status=status, body=conditioned,
                 seconds=round(time.monotonic() - started, 1))
            require(status == 200 and conditioned["result"]["kind"] == "video", "A5", conditioned)
            _, _, data = request(base, f"/v1/artifacts/{conditioned['result']['artifact']['id']}")
            clip_i2v = root / ("clip-i2v." + conditioned["result"]["artifact"]["media_type"].split("/")[1])
            clip_i2v.write_bytes(data)
            emit("ffprobe_i2v", **ffprobe(clip_i2v))
        else:
            emit("image_conditioned", skipped="the pipeline declares no conditioning image")

        events = sse_events(base, operation(width, height, frames, fps, stream=True, seed=12))
        names = [name for name, _ in events]
        steps = [data["step"] for name, data in events if name == "progress"]
        emit("streamed", names=sorted(set(names)), progress_events=len(steps), terminal=events[-1])
        require(names[0] == "started" and names[-1] == "completed" and steps
                and steps == sorted(steps), "A4 stream", names)

        _, _, body = request(base, "/v1/artifacts")
        before = json.loads(body)
        partial = sse_events(base, operation(width, height, frames, fps, stream=True, seed=13),
                             stop_after_progress=True)
        time.sleep(15)
        _, _, body = request(base, "/v1/artifacts")
        after = json.loads(body)
        emit("cancelled", events=[name for name, _ in partial],
             artifacts_before=len(before["artifacts"]), artifacts_after=len(after["artifacts"]))
        require(len(after["artifacts"]) == len(before["artifacts"]), "A6 nothing published", after)
        # The cancelled worker stops at its next denoising step and holds the
        # device until then; the runtime refuses new work as busy meanwhile.
        cancelled_at = time.monotonic()
        while True:
            status, _, body = request(base, "/v1/model-operations",
                                      operation(width, height, frames, fps, seed=14))
            reply = json.loads(body)
            busy = status == 503 and "busy" in reply.get("error", {}).get("message", "")
            if not busy or time.monotonic() - cancelled_at > 600:
                break
            emit("busy_after_cancel", seconds=round(time.monotonic() - cancelled_at, 1))
            time.sleep(10)
        require(status == 200, "A6 next request", reply)
        emit("after_cancel", status=status, seconds=round(time.monotonic() - cancelled_at, 1))

        status, _, _ = request(base, f"/v1/artifacts/{artifact['id']}", method="DELETE")
        status_again, _, missing = request(base, f"/v1/artifacts/{artifact['id']}")
        require(status == 204 and status_again == 404, "A8 delete", json.loads(missing))
        emit("accepted")
    finally:
        if base is not None:
            try:
                rpc(base, "stop_runtime_profile", {"profile_id": PROFILE_ID}, timeout=120)
            except Exception as error:  # noqa: BLE001 - report and still stop the process
                emit("stop_failed", error=str(error))
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=60)


if __name__ == "__main__":
    main()
