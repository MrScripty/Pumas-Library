#!/usr/bin/env python3
"""Live image-to-3D acceptance through Pumas and trellis.cpp (ADR 0010, A7).

Runs a debug `pumas-rpc` on an isolated launcher root. Three phases:

    mesh_generation_acceptance.py ROOT link MODEL_DIR MODEL_ID
        Make ROOT's library hold the model: copies of its `metadata.json`
        and `README.md`, and hard links of its GGUF files (same filesystem;
        the source library is only read).

    mesh_generation_acceptance.py ROOT install
        Install the current trellis.cpp release through Pumas's version
        manager, choosing the build the listing recommends for this GPU.

    mesh_generation_acceptance.py ROOT generate IMAGE
        Run under `~/.cache/pumas-agents/gpu.sh`. Serves the model on a
        managed trellis.cpp profile and, through the public HTTP routes:
        - discovery: `mesh_generation` available, image in, mesh out, the
          option bounds and the model's license;
        - A7: a streamed generation reports progress, then `completed` with a
          mesh artifact whose bytes match its digest; the GLB is glTF 2.0 with a
          mesh, its vertex and face counts match the result, it is one
          connected component without boundary edges, and it carries PBR
          textures;
        - the memory restart policy (`PUMAS_TRELLIS_MAX_RSS_BYTES`, set low
          here) restarts the server after a generation;
        - cancel: dropping a streamed request publishes nothing, the server is
          restarted (new PID) and the next request succeeds;
        - retention: a second `pumas-rpc` with a small
          `PUMAS_GENERATED_ARTIFACTS_MAX_BYTES` evicts by size at startup and
          lists the eviction with its reason.

Every process this script starts is stopped before it exits.
"""

import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
from array import array

REPO = Path(__file__).resolve().parents[2]
BINARY = REPO / "rust/target/debug/pumas-rpc"
PROFILE_ID = "mesh-generation-acceptance"
ALIAS = "trellis"
APP = "trellis-cpp"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
# Low enough that the proof's post-generation resident memory (several GB)
# exceeds it, so the restart policy is exercised.
RSS_LIMIT_FOR_ACCEPTANCE = 3_000_000_000
# Below two published meshes (about 12 MB each in the proof), above one.
RETENTION_LIMIT_FOR_ACCEPTANCE = 20_000_000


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


class Rpc:
    """A `pumas-rpc` process on ROOT, stopped on exit."""

    def __init__(self, root, label, extra_env=None):
        self.root, self.label = root, label
        env = {**os.environ, "XDG_CONFIG_HOME": str(root / "config"),
               "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"), "APPDATA": str(root / "config"),
               **(extra_env or {})}
        env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
        # The backend reads saved tokens from the OS keychain at startup: never the
        # caller's Secret Service (ADR 0016).
        if sys.platform.startswith("linux"):
            env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
        if sys.platform == "darwin":  # dirs::config_dir() there ignores XDG_CONFIG_HOME
            env["HOME"] = str(root / "home")
        self.log_path = root / f"rpc-mesh-{label}.log"
        with self.log_path.open("wb") as log:
            self.process = subprocess.Popen([str(BINARY), "--launcher-root", str(root), "--port", "0"],
                                            cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT,
                                            start_new_session=True)
        self.base = None
        deadline = time.monotonic() + 180
        while self.base is None and time.monotonic() < deadline:
            match = re.search(r"RPC_PORT=(\d+)", self.log_path.read_text(errors="replace"))
            self.base = f"http://127.0.0.1:{match[1]}" if match else None
            require(self.process.poll() is None, "RPC exited",
                    self.log_path.read_text(errors="replace")[-3000:])
            time.sleep(0.2)
        require(self.base is not None, "RPC port")

    def __enter__(self):
        return self

    def __exit__(self, *_):
        try:
            rpc(self.base, "stop_runtime_profile", {"profile_id": PROFILE_ID}, timeout=120)
        except Exception as error:  # noqa: BLE001 - report and still stop the process
            emit("stop_profile", label=self.label, error=str(error)[:300])
        os.killpg(self.process.pid, signal.SIGTERM)
        self.process.wait(timeout=60)


def link(root, model_dir, model_id):
    target = root / "shared-resources" / "models" / model_id
    target.mkdir(parents=True, exist_ok=True)
    linked = []
    for source in sorted(model_dir.rglob("*")):
        relative = source.relative_to(model_dir)
        destination = target / relative
        if source.is_dir():
            destination.mkdir(parents=True, exist_ok=True)
        elif source.suffix == ".gguf":
            if not destination.exists():
                os.link(source, destination)
            require(destination.stat().st_ino == source.stat().st_ino, "hard link", str(relative))
            linked.append(str(relative))
        elif source.name in ("metadata.json", "README.md"):
            # Never linked: the scratch owner may rewrite its own metadata.
            shutil.copyfile(source, destination)
    emit("linked", model_id=model_id, files=linked)


def install(root):
    with Rpc(root, "install") as server:
        base = server.base
        versions = rpc(base, "get_available_versions", {"appId": APP, "forceRefresh": True})
        listed = versions if isinstance(versions, list) else versions.get("versions", versions)
        emit("listing", releases=[(r["tagName"], r["name"]) for r in listed[:8]])
        recommended = next(r for r in listed if "recommended" in r["name"])
        tag = recommended["tagName"]
        started = time.monotonic()
        emit("install_started", tag=tag, result=rpc(base, "install_version", {"appId": APP, "tag": tag}))
        while True:
            time.sleep(10)
            progress = rpc(base, "get_installation_progress", {"appId": APP})
            if progress is None or progress.get("completedAt") or progress.get("error") \
                    or progress.get("success") is not None:
                emit("install_finished", seconds=round(time.monotonic() - started, 1),
                     progress=progress)
                break
        installed = rpc(base, "get_installed_versions", {"appId": APP})
        emit("installed", versions=installed)
        require(tag in json.dumps(installed), "installed", installed)
        emit("switched", result=rpc(base, "switch_version", {"appId": APP, "tag": tag}))
        (root / "trellis-tag").write_text(tag)


# --- GLB checks (stdlib only) ----------------------------------------------

COMPONENT_FORMATS = {5121: "B", 5123: "H", 5125: "I", 5126: "f"}


def glb_check(data):
    magic, version, length = struct.unpack_from("<4sII", data, 0)
    require(magic == b"glTF" and version == 2 and length == len(data), "GLB header")
    json_length, json_type = struct.unpack_from("<II", data, 12)
    require(json_type == 0x4E4F534A, "GLB JSON chunk")
    document = json.loads(data[20:20 + json_length])
    offset = 20 + json_length
    bin_length, bin_type = struct.unpack_from("<II", data, offset)
    require(bin_type == 0x004E4942, "GLB BIN chunk")
    binary = data[offset + 8:offset + 8 + bin_length]

    def accessor(index):
        acc = document["accessors"][index]
        view = document["bufferViews"][acc["bufferView"]]
        width = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}[acc["type"]]
        values = array(COMPONENT_FORMATS[acc["componentType"]])
        start = view.get("byteOffset", 0) + acc.get("byteOffset", 0)
        size = values.itemsize * width * acc["count"]
        require(view.get("byteStride", values.itemsize * width) == values.itemsize * width,
                "tightly packed accessor")
        values.frombytes(binary[start:start + size])
        return values, width

    vertices = faces = 0
    welded, edges, parent = {}, {}, []

    def find(node):
        while parent[node] != node:
            parent[node] = parent[parent[node]]
            node = parent[node]
        return node

    for mesh in document["meshes"]:
        for primitive in mesh["primitives"]:
            positions, _ = accessor(primitive["attributes"]["POSITION"])
            count = len(positions) // 3
            vertices += count
            ids = []
            for i in range(count):
                key = tuple(round(positions[3 * i + k], 6) for k in range(3))
                if key not in welded:
                    welded[key] = len(parent)
                    parent.append(len(parent))
                ids.append(welded[key])
            indices, _ = accessor(primitive["indices"]) if "indices" in primitive else (range(count), 1)
            require(primitive.get("mode", 4) == 4, "triangle list")
            for t in range(len(indices) // 3):
                a, b, c = (ids[indices[3 * t + k]] for k in range(3))
                faces += 1
                for u, v in ((a, b), (b, c), (c, a)):
                    edge = (u, v) if u < v else (v, u)
                    edges[edge] = edges.get(edge, 0) + 1
                    ru, rv = find(u), find(v)
                    if ru != rv:
                        parent[ru] = rv
    used = {find(v) for edge in edges for v in edge}
    material = document.get("materials", [{}])[0].get("pbrMetallicRoughness", {})
    return {
        "bytes": len(data),
        "asset_version": document["asset"]["version"],
        "meshes": len(document["meshes"]),
        "vertices": vertices,
        "faces": faces,
        "welded_vertices": len(parent),
        "components": len(used),
        "boundary_edges": sum(1 for n in edges.values() if n == 1),
        "base_color_texture": "baseColorTexture" in material,
        "metallic_roughness_texture": "metallicRoughnessTexture" in material,
        "image_types": sorted({image.get("mimeType", "") for image in document.get("images", [])}),
        "extensions_used": document.get("extensionsUsed", []),
    }


# --- generation --------------------------------------------------------------

def operation(image_b64, stream, seed=None, resolution=None):
    options = {"kind": "mesh_generation"}
    if seed is not None:
        options["seed"] = seed
    if resolution is not None:
        options["resolution"] = resolution
    return {"contract_version": 1, "request_id": f"mesh-{seed}", "model": ALIAS,
            "input": {"kind": "image", "encoding": "png", "data_base64": image_b64},
            "output": "mesh_artifact", "options": options, "stream": stream}


def sse_events(base, body, stop_after=None):
    host, port = base.removeprefix("http://").split(":")
    connection = http.client.HTTPConnection(host, int(port), timeout=1800)
    connection.request("POST", "/v1/model-operations", json.dumps(body),
                       {"content-type": "application/json"})
    response = connection.getresponse()
    if response.status != 200:
        require(False, "stream status", response.read()[:2000].decode(errors="replace"))
    emit("stream_opened", content_type=response.getheader("content-type"))
    events, name, raw = [], None, []
    while True:
        line = response.readline()
        if not line:
            break
        if len(raw) < 3:
            raw.append(line[:300].decode(errors="replace"))
        line = line.decode().rstrip("\n")
        if line.startswith("event: "):
            name = line[7:]
        elif line.startswith("data: "):
            data = json.loads(line[6:])
            events.append((name, data, round(time.monotonic(), 1)))
            if name == "progress":
                emit("progress", stage=data["phase"], step=data["step"], total=data["total_steps"])
            if stop_after is not None and stop_after(name, data):
                connection.sock.shutdown(2)
                connection.close()
                return events
            if name in ("completed", "failed"):
                break
    connection.close()
    if not events:
        emit("stream_without_events", first_lines=raw)
    return events


def mesh_descriptor(base):
    status, _, body = request(base, "/v1/served-models")
    models = json.loads(body).get("models", []) if status == 200 else []
    entry = next((m for m in models if m["model"] == ALIAS), None)
    if entry is None:
        return None, None
    return entry, next(c for c in entry["capabilities"] if c["capability"] == "mesh_generation")


def wait_available(base, since, label, budget=300):
    while True:
        entry, mesh = mesh_descriptor(base)
        if mesh is not None and mesh["availability"]["state"] == "available":
            return entry, mesh
        require(time.monotonic() - since < budget, f"{label}: runtime available again", mesh)
        time.sleep(1)


def runtime_pid(base):
    snapshot = rpc(base, "get_runtime_profiles_snapshot")
    statuses = snapshot.get("snapshot", snapshot).get("statuses", [])
    status = next((s for s in statuses if s["profile_id"] == PROFILE_ID), {})
    return status.get("pid"), status.get("state")


def generate(root, image_path):
    image_b64 = base64.b64encode(image_path.read_bytes()).decode()
    tag = (root / "trellis-tag").read_text().strip()
    model_id = next(p.parent.relative_to(root / "shared-resources/models").as_posix()
                    for p in (root / "shared-resources/models").rglob("metadata.json"))
    extra = {"PUMAS_TRELLIS_MAX_RSS_BYTES": str(RSS_LIMIT_FOR_ACCEPTANCE)}
    with Rpc(root, "generate", extra) as server:
        base = server.base
        profile = rpc(base, "upsert_runtime_profile", {"profile": {
            "profile_id": PROFILE_ID, "provider": "trellis_cpp", "provider_mode": "trellis_serve",
            "management_mode": "managed", "name": "Mesh generation acceptance", "enabled": True,
            "device": {"mode": "gpu"}, "runtime_version": tag}})
        require(profile.get("success") is True, "profile", profile)
        started = time.monotonic()
        served = rpc(base, "serve_model", {"request": {"model_id": model_id, "config": {
            "provider": "trellis_cpp", "profile_id": PROFILE_ID, "device_mode": "gpu",
            "keep_loaded": True, "model_alias": ALIAS}}}, timeout=600)
        emit("served", seconds=round(time.monotonic() - started, 1), loaded=served.get("loaded"),
             error=served.get("load_error") or served.get("error"))
        require(served.get("loaded") is True, "serve", served)
        entry, mesh = mesh_descriptor(base)
        emit("discovery", modalities=entry["modalities"], license=entry.get("license"),
             descriptor=mesh)
        require(mesh["availability"]["state"] == "available" and mesh["input_modalities"] == ["image"]
                and mesh["output_modalities"] == ["mesh"] and mesh["streaming"], "A7 discovery", mesh)
        pid_before, _ = runtime_pid(base)

        # A7: a streamed generation at the runtime's default resolution.
        started = time.monotonic()
        events = sse_events(base, operation(image_b64, True, seed=42))
        names = [name for name, _, _ in events]
        terminal = events[-1][1]
        emit("generated", seconds=round(time.monotonic() - started, 1), terminal=terminal,
             progress_events=names.count("progress"))
        require(names[0] == "started" and names[-1] == "completed" and "progress" in names,
                "A7 stream", names)
        stages = [d["step"] for n, d, _ in events if n == "progress" and not d["phase"].endswith("sampling")]
        require(stages == sorted(stages) and stages, "A7 stage progress monotonic", stages)
        result = terminal["result"]
        artifact = result["artifact"]
        status, headers, data = request(base, f"/v1/artifacts/{artifact['id']}")
        require(status == 200 and hashlib.sha256(data).hexdigest() == artifact["sha256"]
                and len(data) == artifact["bytes"] and artifact["media_type"] == "model/gltf-binary",
                "A7 artifact read", headers)
        (root / "mesh-1.glb").write_bytes(data)
        check = glb_check(data)
        emit("glb", result=result, check=check)
        require((check["vertices"], check["faces"]) == (result["vertices"], result["faces"])
                and check["faces"] > 0 and result["seed"] == 42, "A7 counts", check)
        require(check["components"] == 1 and check["boundary_edges"] == 0
                and check["base_color_texture"] and check["metallic_roughness_texture"],
                "A7 topology and PBR", check)

        # The restart policy: above the low limit, the server restarts.
        since = time.monotonic()
        wait_available(base, since, "after the memory restart")
        pid_after, _ = runtime_pid(base)
        emit("memory_restart", pid_before=pid_before, pid_after=pid_after,
             seconds=round(time.monotonic() - since, 1))
        restart_lines = [line for line in server.log_path.read_text(errors="replace").splitlines()
                         if "restarting trellis.cpp" in line]
        emit("memory_restart_log", lines=restart_lines[-2:])

        # Cancel: drop the stream once the shape flow starts.
        _, _, body = request(base, "/v1/artifacts")
        before = json.loads(body)
        pid_cancelled, _ = runtime_pid(base)
        partial = sse_events(base, operation(image_b64, True, seed=7),
                             stop_after=lambda name, data: name == "progress"
                             and data["phase"].startswith("shape SLAT"))
        dropped = time.monotonic()
        emit("cancelled", events=[name for name, _, _ in partial])
        # While the runtime restarts, a request is refused (busy, or the model
        # is briefly not served). A short timeout keeps an admitted request
        # from running: closing it would only cancel it again.
        try:
            busy_status, _, busy_body = request(base, "/v1/model-operations",
                                                operation(image_b64, False, seed=8), timeout=5)
            emit("during_restart", status=busy_status, body=json.loads(busy_body))
        except OSError as error:
            emit("during_restart", admitted_and_closed=str(error))
        wait_available(base, dropped, "after cancel")
        pid_restarted, _ = runtime_pid(base)
        restart_seconds = round(time.monotonic() - dropped, 1)
        _, _, body = request(base, "/v1/artifacts")
        after = json.loads(body)
        emit("cancel_restart", pid_cancelled=pid_cancelled, pid_restarted=pid_restarted,
             seconds=restart_seconds, artifacts_before=len(before["artifacts"]),
             artifacts_after=len(after["artifacts"]))
        require(pid_restarted != pid_cancelled and len(after["artifacts"]) == len(before["artifacts"]),
                "cancel restarts and publishes nothing", after)

        # The next request succeeds on the restarted runtime.
        started = time.monotonic()
        status, _, body = request(base, "/v1/model-operations", operation(image_b64, False, resolution=1024))
        reply = json.loads(body)
        emit("after_cancel", status=status, seconds=round(time.monotonic() - started, 1), body=reply)
        require(status == 200 and reply["result"]["kind"] == "mesh", "next request", reply)
        _, _, data = request(base, f"/v1/artifacts/{reply['result']['artifact']['id']}")
        (root / "mesh-2.glb").write_bytes(data)
        emit("glb_2", check=glb_check(data))
        wait_available(base, time.monotonic(), "before stop")

    # Retention: a size limit below the two published meshes evicts the oldest
    # at startup, with its reason.
    with Rpc(root, "retention", {"PUMAS_GENERATED_ARTIFACTS_MAX_BYTES": str(RETENTION_LIMIT_FOR_ACCEPTANCE)}) as server:
        _, _, body = request(server.base, "/v1/artifacts")
        listing = json.loads(body)
        emit("retention", total_bytes=listing["total_bytes"], retention=listing["retention"],
             recent_evictions=listing["recent_evictions"][:3],
             remaining=[a["id"] for a in listing["artifacts"]])
        require(any(e["reason"] == "size" for e in listing["recent_evictions"])
                and listing["total_bytes"] <= RETENTION_LIMIT_FOR_ACCEPTANCE, "eviction by size", listing)
    emit("accepted")


def main():
    root, phase = Path(sys.argv[1]), sys.argv[2]
    root.mkdir(parents=True, exist_ok=True)
    if phase == "link":
        link(root, Path(sys.argv[3]), sys.argv[4])
    elif phase == "install":
        install(root)
    elif phase == "generate":
        generate(root, Path(sys.argv[3]))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
