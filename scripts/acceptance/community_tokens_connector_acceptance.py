#!/usr/bin/env python3
"""Qualify the Community Tokens connector on this host, end to end through RPC.

Usage:

    community_tokens_connector_acceptance.py PUMAS_RPC ROOT [--evidence FILE]
        [--session-bus ADDRESS] [--host-credential-store]
        [--ready-made COMMIT [--first-binary PUMAS_RPC]]
    community_tokens_connector_acceptance.py --add-source-fixture-variant

The shipped manifest installs the ready-made ct-agent from the network's own
site, and offers a source build of upstream `main` on Linux x86_64. This
script uses the source build unless told otherwise, so CI never downloads a
real binary. To check Pumas's side on a host with no source variant
(Windows), CI first runs `--add-source-fixture-variant`, which adds a qualified source-build variant
for this host to the manifest in this checkout, citing the evidence record
of Pumas's connector support there, and then builds pumas-rpc. That variant
is a test fixture: it is never committed or shipped.

On a fresh scratch launcher root ROOT, a real `pumas-rpc` and the shipped
connector manifest (launcher-data/plugins/community-tokens.json):

1. installs ct-agent through Pumas's own connector install, which builds the
   manifest's git source (upstream `main`) with the Go and git on PATH, or
   with `--ready-made` downloads the network's program with neither on PATH;
2. checks every flag the manifest's commands, secrets, controls and events
   use against the built ct-agent's `enroll`, `configure` and `run -h`;
3. builds `ct-gateway` from the same upstream commit and runs it on
   loopback with a fresh database;
4. serves a model on an external llama.cpp router profile whose endpoint is a
   stub engine in this script (a GGUF header only: no model is downloaded),
   and shares it;
5. sees an invite code named before it is sent, and what a refused code may
   mean; then enrols with the gateway's whole command and the confirmation
   code Pumas shows, the steps the network's page takes, and finds the pages
   Pumas links to on that gateway;
6. turns sharing on and checks ct-agent's command line and environment: its
   secrets arrive only on the inherited descriptors or handles that
   `--token-fd` and `--engine-key-fd` name, never in argv or the
   environment, and the box token is in the OS keychain only;
7. makes a chat call and a streamed call through the gateway;
8. turns sharing off during a streamed call: the drain (SIGTERM, or
   CTRL_BREAK_EVENT on Windows) lets it finish, and ct-agent exits;
9. restarts Pumas: no model is loaded and sharing is not started at
   startup, and sharing then comes online with the box token read back from
   the OS keychain;
10. aborts sharing during a streamed call: ct-agent's whole process tree
    ends, well inside the stop bound;
11. removes the enrolment, which deletes the keychain entry, and finds no
    box token in any file under ROOT.

`--ready-made COMMIT` (never under CI) installs from the real download site.
COMMIT is the full upstream commit of the version offered there, for the
gateway. ct-agent runs against the local gateway alone. With `--first-binary`, an earlier Pumas
makes the install (from source) and the enrolment, this Pumas shares with
them, and after its restart it switches to the ready-made program, back and forward again, and shares with
each on the same enrolment.

The box token is kept in the OS keychain only, never in a file (ADR 0016).
On Linux pass `--session-bus` with a scratch D-Bus session that runs its own
Secret Service; this script never uses the caller's session bus. On Windows
the entry goes to the Credential Manager of the account running this
script, keyed by the scratch gateway's origin, and is removed at the end;
it runs only under CI or with `--host-credential-store`.

Evidence is printed as JSON lines and written to `--evidence`. No secret
value is printed or written.
"""

import argparse
import http.client
import io
import json
import os
from pathlib import Path
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import urllib.error
import urllib.request

HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
WINDOWS = os.name == "nt"
EXE = ".exe" if WINDOWS else ""
REPO_ROOT = Path(__file__).resolve().parents[2]
MANIFEST_PATH = REPO_ROOT / "launcher-data" / "plugins" / "community-tokens.json"
CONNECTOR = "community-tokens"
PROFILE = "ct-acceptance-stub"
MODEL_NAME = "CT Acceptance Stub"
ALIAS = "stub-model"
BOX = "pumasbox"
DOMAIN = "communitytokens.localhost"
# A box token as the gateway mints it (`ctt_` and 32 base32 characters).
TOKEN_VALUE = re.compile(rb"ctt_[A-Za-z2-7]{16,}")
# Pumas's stop bound: a drained connector that has not exited by then is
# stopped (STOP_GRACE in the connector supervisor).
STOP_BOUND_SECONDS = 10
# Seconds between the stub engine's streamed chunks.
CHUNK_DELAY = 0.1
EVIDENCE: dict = {"host": sys.platform, "steps": []}
# What is running, for cleanup on any exit.
RUNNING: dict = {}


def redact(text):
    """Text with every box-token-shaped value replaced: log tails and
    failure details reach CI logs and artifacts."""
    return TOKEN_VALUE.sub(b"ctt_<redacted>", text.encode()).decode()


def emit(step, **fields):
    record = {"step": step, **fields}
    EVIDENCE["steps"].append(record)
    print(redact(json.dumps(record, default=str)), flush=True)


def require(condition, what, detail=None):
    if not condition:
        raise RuntimeError(redact(f"{what}: {json.dumps(detail, default=str)[:3000]}"))


def wait_until(what, condition, seconds=60, every=0.25):
    deadline = time.monotonic() + seconds
    while True:
        value = condition()
        if value:
            return value
        require(time.monotonic() < deadline, f"timed out: {what}")
        time.sleep(every)


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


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
            raw, status = response.read(), response.status
    except urllib.error.HTTPError as error:
        raw, status = error.read(), error.code
    except (urllib.error.URLError, OSError) as error:
        return 0, str(error)
    try:
        return status, json.loads(raw or b"null")
    except json.JSONDecodeError:
        return status, raw.decode(errors="replace")


# ------------------------------------------------------------------ engine


class StubEngine:
    """An external llama.cpp router stand-in: the calls Pumas makes to serve a
    model, and `/v1/chat/completions` with a fixed answer. A streamed answer
    sends one chunk per `max_tokens`, CHUNK_DELAY apart, so a stop can land
    during it."""

    TEXT = "A community token network shares spare model capacity between its members."

    def __init__(self):
        self.requests = []
        self.state = "unloaded"
        engine = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def _json(self, code, body):
                data = json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def _body(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                try:
                    return json.loads(raw) if raw else {}
                except ValueError:
                    return {}

            def do_HEAD(self):
                engine.requests.append(f"HEAD {self.path}")
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def do_GET(self):
                engine.requests.append(f"GET {self.path}")
                if self.path == "/v1/models":
                    model = {"id": EVIDENCE.get("model_id"), "status": {"value": engine.state}}
                    return self._json(200, {"object": "list", "data": [model]})
                return self._json(404, {"error": "not found"})

            def do_POST(self):
                body = self._body()
                engine.requests.append(f"POST {self.path} stream={body.get('stream')}")
                if self.path in ("/models/load", "/models/unload"):
                    engine.state = "loaded" if self.path == "/models/load" else "unloaded"
                    return self._json(200, {"success": True})
                if self.path != "/v1/chat/completions":
                    return self._json(404, {"error": "not found"})
                if body.get("stream"):
                    return self._stream(max(1, min(int(body.get("max_tokens") or 8), 400)))
                usage = {"prompt_tokens": 12, "completion_tokens": 13, "total_tokens": 25}
                message = {"role": "assistant", "content": engine.TEXT}
                choice = {"index": 0, "message": message, "finish_reason": "stop"}
                return self._json(
                    200,
                    {
                        "id": "stub",
                        "object": "chat.completion",
                        "created": 0,
                        "model": ALIAS,
                        "choices": [choice],
                        "usage": usage,
                    },
                )

            def _stream(self, chunks):
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()
                self.close_connection = True
                try:
                    for index in range(chunks):
                        delta = {"content": f"w{index} "}
                        if index == 0:
                            delta["role"] = "assistant"
                        self._chunk({"choices": [{"index": 0, "delta": delta}]})
                        time.sleep(CHUNK_DELAY)
                    usage = {"prompt_tokens": 9, "completion_tokens": chunks}
                    usage["total_tokens"] = 9 + chunks
                    done = {"index": 0, "delta": {}, "finish_reason": "stop"}
                    self._chunk({"choices": [done], "usage": usage})
                    self.wfile.write(b"data: [DONE]\n\n")
                    self.wfile.flush()
                except OSError:
                    engine.requests.append("stream cut off by the caller")

            def _chunk(self, chunk):
                chunk.update(
                    {"id": "stub", "object": "chat.completion.chunk", "created": 0, "model": ALIAS}
                )
                self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
                self.wfile.flush()

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def write_gguf(path):
    """A GGUF v3 header with no tensors (general.architecture=llama), for
    import only: the stub engine answers for it."""
    key, value = b"general.architecture", b"llama"
    data = b"GGUF" + struct.pack("<IQQ", 3, 0, 1)
    data += struct.pack("<Q", len(key)) + key + struct.pack("<I", 8)
    data += struct.pack("<Q", len(value)) + value + b"\0" * 512
    path.write_bytes(data)


# ------------------------------------------------------------------ pumas


def backend_environment(root, session_bus, tools=True):
    """The host's environment minus interpreter selectors and tokens, homed
    in ROOT. Go and git stay on PATH for the connector's source build, unless
    `tools` is false: PATH then names an empty directory."""
    blocked = ("PYTHON", "VIRTUAL_ENV", "CONDA", "LD_LIBRARY_PATH", "DYLD_")
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(blocked)}
    for name in list(env):
        if re.search(r"TOKEN|SECRET|PASSWORD|CREDENTIAL", name, re.IGNORECASE):
            env.pop(name)
    env.update(
        HOME=str(root / "home"),
        USERPROFILE=str(root / "home"),
        APPDATA=str(root / "home" / "config"),
        LOCALAPPDATA=str(root / "home" / "local-config"),
        XDG_CONFIG_HOME=str(root / "home" / "config"),
        XDG_CACHE_HOME=str(root / "home" / "cache"),
        XDG_DATA_HOME=str(root / "home" / "data"),
        XDG_STATE_HOME=str(root / "home" / "state"),
        PUMAS_REGISTRY_DB_PATH=str(root / "registry.db"),
        PUMAS_LAUNCHER_ROOT=str(root),
        PUMAS_VOLUME_ROOTS="",  # looks at, and marks, no real drive
        TMPDIR=str(root / "tmp"),
        TMP=str(root / "tmp"),
        TEMP=str(root / "tmp"),
        NO_PROXY="127.0.0.1,localhost,.localhost",
        no_proxy="127.0.0.1,localhost,.localhost",
    )
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = session_bus
    for directory in ("home", "tmp", "no-programs"):
        (root / directory).mkdir(parents=True, exist_ok=True)
    if not tools:
        env["PATH"] = str(root / "no-programs")
    return env


class Backend:
    def __init__(self, binary, root, label, session_bus, tools=True):
        self.env = backend_environment(root, session_bus, tools)
        self.log_path = root / f"pumas-rpc-{label}.log"
        # On Windows the backend gets a console of its own with no window,
        # as it has under the desktop app; ct-agent inherits that console,
        # which the Ctrl-Break drain needs.
        flags = subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW if WINDOWS else 0
        with self.log_path.open("wb") as log:
            self.process = subprocess.Popen(
                [str(binary), "--launcher-root", str(root), "--port", "0"],
                cwd=root,
                env=self.env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=not WINDOWS,
                creationflags=flags,
            )
        self.base = None

        def announced():
            match = re.search(r"RPC_PORT=(\d+)", self.log_path.read_text(errors="replace"))
            if match:
                return f"http://127.0.0.1:{match[1]}"
            require(self.process.poll() is None, "pumas-rpc exited", self.log_tail())
            return None

        self.base = wait_until("pumas-rpc announces its port", announced, seconds=180)

    def log_tail(self):
        return self.log_path.read_text(errors="replace")[-4000:]

    def rpc(self, method, params=None, timeout=120):
        body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}
        status, reply = request_json(self.base + "/rpc", body, timeout)
        require(status == 200 and isinstance(reply, dict) and "error" not in reply, method, reply)
        return reply["result"]

    def status(self):
        reply = self.rpc("get_connector_status", {"connector_id": CONNECTOR})
        return reply["connectors"][0]

    def wait_state(self, what, predicate, seconds=60):
        last = {}

        def check():
            last["status"] = self.status()
            return predicate(last["status"]) and last["status"]

        try:
            return wait_until(what, check, seconds=seconds, every=0.2)
        except RuntimeError:
            require(False, what, {"status": last.get("status"), "log": self.log_tail()[-1500:]})

    def shutdown(self):
        try:
            self.rpc("shutdown", timeout=60)
        except Exception as error:  # noqa: BLE001 - the backend may close the socket first
            emit("shutdown_reply", error=str(error)[:300])
        try:
            self.process.wait(timeout=120)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=60)
            raise RuntimeError("pumas-rpc did not exit after shutdown") from None


def state_of(status):
    return status["state"]["state"]


# ------------------------------------------------------------------ processes


def processes():
    """Every process: pid, ppid, creation time, executable and command line."""
    found = []
    if WINDOWS:
        script = (
            "Get-CimInstance Win32_Process | ForEach-Object { [pscustomobject]@{"
            "pid=$_.ProcessId; ppid=$_.ParentProcessId; exe=$_.ExecutablePath;"
            "created=if ($_.CreationDate) { $_.CreationDate.ToFileTimeUtc() } else { 0 };"
            "cmd=$_.CommandLine } } | ConvertTo-Json -Compress"
        )
        output = subprocess.run(
            ["powershell", "-NoProfile", "-Command", script],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        for row in json.loads(output or "[]"):
            found.append(row)
        return found
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text()
            if stat.rsplit(")", 1)[1].split()[0] == "Z":
                continue
            ppid = int(stat.rsplit(")", 1)[1].split()[1])
            created = int(stat.rsplit(")", 1)[1].split()[19])
            argv = (entry / "cmdline").read_bytes().split(b"\0")
            exe = os.readlink(entry / "exe")
        except (OSError, IndexError, ValueError):
            continue
        command = " ".join(arg.decode(errors="replace") for arg in argv if arg)
        found.append(
            {
                "pid": int(entry.name),
                "ppid": ppid,
                "created": created,
                "exe": exe,
                "cmd": command,
            }
        )
    return found


def agents(root, command=None):
    """ct-agent processes started from ROOT, optionally of one command."""
    marker = str(root.resolve()).lower()
    rows = []
    for row in processes():
        exe = (row.get("exe") or "").lower()
        if not exe.endswith("ct-agent" + EXE) or marker not in exe:
            continue
        if command and f" {command} " not in f" {row.get('cmd') or ''} ":
            continue
        rows.append(row)
    return rows


def tree(pid, rows=None):
    """PID and its descendants, from one process listing.

    Windows keeps the parent's PID of a process whose parent has ended, and
    gives that PID to a new process. Such a process is older than its supposed
    parent and does not belong to the tree."""
    rows = processes() if rows is None else rows
    members = [row for row in rows if row["pid"] == pid]
    for parent in members:
        members += [
            row
            for row in rows
            if row["ppid"] == parent["pid"]
            and row["created"] >= parent["created"]
            and row not in members
        ]
    return members


def alive(members, rows=None):
    """The MEMBERS that still run. A new process with the PID of one is not it."""
    rows = processes() if rows is None else rows
    running = {(row["pid"], row["created"]) for row in rows}
    return [row for row in members if (row["pid"], row["created"]) in running]


def wait_ended(what, members, seconds=30):
    deadline = time.monotonic() + seconds
    while left := alive(members):
        require(time.monotonic() < deadline, f"timed out: {what}", left)
        time.sleep(0.25)


def process_environment(pid):
    """Process PID's command line and environment, read from the process
    itself: /proc on Linux; on Windows its PEB's process parameters
    (x64 offsets), the command line cross-checked against the CIM one."""
    if not WINDOWS:
        raw = Path(f"/proc/{pid}/environ").read_bytes().split(b"\0")
        argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        env = dict(entry.decode(errors="replace").split("=", 1) for entry in raw if b"=" in entry)
        return " ".join(a.decode(errors="replace") for a in argv if a), env
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    ntdll = ctypes.WinDLL("ntdll")
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.ReadProcessMemory.restype = wintypes.BOOL
    kernel32.ReadProcessMemory.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

    class BasicInformation(ctypes.Structure):
        _fields_ = [
            ("ExitStatus", ctypes.c_void_p),
            ("PebBaseAddress", ctypes.c_void_p),
            ("AffinityMask", ctypes.c_void_p),
            ("BasePriority", ctypes.c_void_p),
            ("UniqueProcessId", ctypes.c_void_p),
            ("InheritedFromUniqueProcessId", ctypes.c_void_p),
        ]

    ntdll.NtQueryInformationProcess.restype = ctypes.c_long
    ntdll.NtQueryInformationProcess.argtypes = [
        wintypes.HANDLE,
        ctypes.c_ulong,
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.POINTER(ctypes.c_ulong),
    ]
    require(struct.calcsize("P") == 8, "a 64-bit Python reads a 64-bit PEB")
    query_information, vm_read = 0x0400, 0x0010
    handle = kernel32.OpenProcess(query_information | vm_read, False, pid)
    require(handle, "OpenProcess", ctypes.get_last_error())
    try:
        info = BasicInformation()
        status = ntdll.NtQueryInformationProcess(
            handle, 0, ctypes.byref(info), ctypes.sizeof(info), None
        )
        require(status == 0, "NtQueryInformationProcess", status)

        def read(address, size):
            buffer = ctypes.create_string_buffer(size)
            done = ctypes.c_size_t()
            ok = kernel32.ReadProcessMemory(
                handle, ctypes.c_void_p(address), buffer, size, ctypes.byref(done)
            )
            require(ok and done.value == size, "ReadProcessMemory", ctypes.get_last_error())
            return buffer.raw

        (parameters,) = struct.unpack("<Q", read(info.PebBaseAddress + 0x20, 8))
        length, _, buffer = struct.unpack("<HH4xQ", read(parameters + 0x70, 16))
        command_line = read(buffer, length).decode("utf-16-le")
        (environment,) = struct.unpack("<Q", read(parameters + 0x80, 8))
        (size,) = struct.unpack("<Q", read(parameters + 0x3F0, 8))
        require(0 < size < 4 << 20, "the environment block's size", size)
        block = read(environment, size).decode("utf-16-le", errors="replace")
    finally:
        kernel32.CloseHandle(handle)
    env = {}
    for entry in block.split("\0"):
        # `=C:=C:\...` entries are the per-drive working directories.
        if "=" in entry[1:]:
            name, value = entry.split("=", 1) if not entry.startswith("=") else (entry, "")
            if name and not name.startswith("="):
                env[name] = value
    require(any(name.upper() == "PATH" for name in env), "a readable environment block", list(env))
    return command_line, env


def credential_entries(marker, delete=False):
    """Windows Credential Manager entries naming MARKER: names and sizes only.
    With DELETE, each is also deleted."""
    import ctypes
    from ctypes import wintypes

    class Credential(ctypes.Structure):
        _fields_ = [
            ("Flags", wintypes.DWORD),
            ("Type", wintypes.DWORD),
            ("TargetName", wintypes.LPWSTR),
            ("Comment", wintypes.LPWSTR),
            ("LastWritten", wintypes.FILETIME),
            ("CredentialBlobSize", wintypes.DWORD),
            ("CredentialBlob", ctypes.c_void_p),
            ("Persist", wintypes.DWORD),
            ("AttributeCount", wintypes.DWORD),
            ("Attributes", ctypes.c_void_p),
            ("TargetAlias", wintypes.LPWSTR),
            ("UserName", wintypes.LPWSTR),
        ]

    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    advapi32.CredEnumerateW.restype = wintypes.BOOL
    advapi32.CredEnumerateW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.POINTER(ctypes.POINTER(ctypes.POINTER(Credential))),
    ]
    advapi32.CredFree.argtypes = [ctypes.c_void_p]
    advapi32.CredDeleteW.restype = wintypes.BOOL
    advapi32.CredDeleteW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD]
    count = wintypes.DWORD()
    found = ctypes.POINTER(ctypes.POINTER(Credential))()
    if not advapi32.CredEnumerateW(None, 0, ctypes.byref(count), ctypes.byref(found)):
        error = ctypes.get_last_error()
        require(error == 1168, "CredEnumerateW", error)  # ERROR_NOT_FOUND: none at all
        return []
    entries = []
    try:
        for index in range(count.value):
            credential = found[index].contents
            names = [credential.TargetName, credential.UserName, credential.Comment]
            if any(marker in (name or "") for name in names):
                entries.append(
                    {"target": credential.TargetName, "bytes": credential.CredentialBlobSize}
                )
                if delete and not advapi32.CredDeleteW(credential.TargetName, credential.Type, 0):
                    entries[-1]["delete_error"] = ctypes.get_last_error()
    finally:
        advapi32.CredFree(found)
    return entries


# ------------------------------------------------------------------ gateway


def go_environment(root):
    env = dict(os.environ)
    env.update(
        GOTOOLCHAIN="local",
        GOFLAGS="-mod=readonly",
        CGO_ENABLED="0",
        GOPATH=str(root / "gateway" / "gopath"),
        GOMODCACHE=str(root / "gateway" / "gomodcache"),
        GOCACHE=str(root / "gateway" / "gocache"),
    )
    return env


def executable(entry):
    entry.mode = 0o755
    entry.uid = entry.gid = 0
    entry.uname = entry.gname = "root"
    return entry


class Gateway:
    """A local ct-gateway built from the upstream commit Pumas installed,
    with a fresh database, on loopback. Every secret it hands out stays in
    this object.

    Upstream ships ct-gateway for macOS and Linux only: on Windows its
    private-file code refuses every file (Windows reports every writable
    file as mode 0666) and cannot sync a directory, so it stops at its
    receipt key. On Windows it is therefore built for Linux and run in a
    WSL 1 distribution of its own, which holds only that binary; WSL 1
    shares the host's loopback, so ct-agent and this script reach it at
    127.0.0.1 as on the other hosts. The gateway is the network's side;
    the connector under test runs natively."""

    def __init__(self, root, repo, commit):
        RUNNING["gateway"] = self
        self.process, self.distro = None, None
        self.dir = root / "gateway"
        self.log_path = self.dir / "gateway.log"
        source = self.dir / "src"
        source.mkdir(parents=True, exist_ok=True)
        # The gateway looks for "</title>\n" in its pages, so Git for Windows
        # must not write them with CRLF.
        git = ["git", "-c", "core.hooksPath=", "-c", "core.autocrlf=false", "-C", str(source)]
        for args in (
            ["init", "-q"],
            ["fetch", "-q", "--depth", "1", f"https://github.com/{repo}.git", commit],
            ["checkout", "-q", "--detach", "FETCH_HEAD"],
        ):
            subprocess.run(git + args, check=True, timeout=600)
        head = subprocess.run(
            git + ["rev-parse", "HEAD"], capture_output=True, text=True, check=True
        ).stdout.strip()
        require(head == commit, "the gateway source is the installed commit", [head, commit])
        env = go_environment(root)
        if WINDOWS:
            env.update(GOOS="linux", GOARCH="amd64")
            self.binary = self.dir / "ct-gateway"
        else:
            self.binary = self.dir / f"ct-gateway{EXE}"
        started = time.monotonic()
        subprocess.run(
            ["go", "build", "-o", str(self.binary), "./cmd/ct-gateway"],
            cwd=source,
            env=env,
            check=True,
            timeout=1800,
        )
        emit("gateway_built", commit=commit, seconds=round(time.monotonic() - started, 1))
        if WINDOWS:
            self.distro = self.wsl_distribution()
            self.command = ["wsl.exe", "-d", self.distro, "--exec", "/ct-gateway"]
            self.db = "/data/ct.db"
        else:
            self.command = [str(self.binary)]
            self.db = str(self.dir / "ct.db")
        self.secrets = {}
        self.port, self.internal = free_port(), free_port()
        self.origin = f"http://{DOMAIN}:{self.port}"
        self.server = f"http://127.0.0.1:{self.port}"
        # `admin` needs the database `serve` creates, and one process at a
        # time opens it (WSL 1 does not share file locks between the
        # processes it runs): serve once to create it, stop, make the
        # invite, then serve for the run.
        self.serve()
        self.halt()
        self.invite()
        self.serve()

    def serve(self):
        with self.log_path.open("ab") as log:
            self.process = subprocess.Popen(
                self.command
                + [
                    "serve",
                    "--db",
                    self.db,
                    "--listen",
                    f"127.0.0.1:{self.port}",
                    "--internal-listen",
                    f"127.0.0.1:{self.internal}",
                    "--domain",
                    DOMAIN,
                    "--origin",
                    self.origin,
                ],
                cwd=self.dir,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )

        def answers():
            require(self.process.poll() is None, "ct-gateway exited", self.log_tail())
            # Any HTTP answer means it is listening.
            return request_json(f"{self.server}/", timeout=5)[0] != 0

        wait_until("ct-gateway answers", answers, seconds=60)

    def halt(self):
        """Stop the serving gateway, keeping its database."""
        if self.distro:
            subprocess.run(
                ["wsl.exe", "--terminate", self.distro], capture_output=True, timeout=120
            )
        if self.process.poll() is None:
            self.process.terminate()
        self.process.wait(timeout=60)
        wait_until(
            "ct-gateway stops listening",
            lambda: request_json(f"{self.server}/", timeout=2)[0] == 0,
            seconds=30,
        )

    def wsl_distribution(self):
        """Import a WSL 1 distribution whose root holds only the gateway."""
        import tarfile

        rootfs = self.dir / "rootfs.tar"
        with tarfile.open(rootfs, "w") as archive:
            for name in ("data", "etc", "tmp", "root", "mnt", "proc", "sys", "dev", "run"):
                entry = tarfile.TarInfo(name)
                entry.type, entry.mode = tarfile.DIRTYPE, 0o755
                archive.addfile(entry)
            for name, text in (
                ("etc/passwd", "root:x:0:0:root:/root:/ct-gateway\n"),
                ("etc/group", "root:x:0:\n"),
            ):
                data = text.encode()
                entry = tarfile.TarInfo(name)
                entry.size, entry.mode = len(data), 0o644
                archive.addfile(entry, io.BytesIO(data))
            archive.add(self.binary, arcname="ct-gateway", filter=executable)
        distro = f"pumas-ct-gateway-{os.getpid()}"
        imported = subprocess.run(
            ["wsl.exe", "--import", distro, str(self.dir / "wsl"), str(rootfs), "--version", "1"],
            capture_output=True,
            timeout=600,
        )
        output = (imported.stdout + imported.stderr).replace(b"\0", b"").decode(errors="replace")
        require(imported.returncode == 0, "import the gateway's WSL 1 distribution", output)
        emit("gateway_wsl_imported", distribution=distro)
        return distro

    def log_tail(self):
        if not self.log_path.is_file():
            return ""
        return self.log_path.read_text(errors="replace")[-3000:]

    def request(self, method, path, body=None, headers=None, host=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=300)
        sent = {"Content-Type": "application/json"} if body is not None else {}
        sent.update(headers or {})
        if host:
            sent["Host"] = host
        data = None if body is None else json.dumps(body).encode()
        connection.request(method, path, body=data, headers=sent)
        response = connection.getresponse()
        raw = response.read()
        connection.close()
        try:
            payload = json.loads(raw or b"null")
        except json.JSONDecodeError:
            payload = raw.decode(errors="replace")[:500]
        return response.status, payload, {k.lower(): v for k, v in response.getheaders()}

    def invite(self):
        made = subprocess.run(
            self.command + ["admin", "--db", self.db, "invite", "pumas acceptance"],
            capture_output=True,
            text=True,
            timeout=60,
        )
        require(made.returncode == 0, "ct-gateway admin invite", made.stderr[-1500:])
        self.secrets["invite"] = made.stdout.strip()
        require(self.secrets["invite"], "an invite", made.stderr[-500:])

    def start_enrolment(self):
        body = {"invite": self.secrets["invite"], "box": BOX, "display_name": "Pumas acceptance"}
        status, reply, _ = self.request("POST", "/api/enroll/start", body)
        require(status == 200, "enrolment start", {"status": status, "keys": sorted(reply)})
        self.secrets["code"], self.secrets["browser"] = reply["code"], reply["browser_secret"]
        # The command names the gateway's own host, which this run reaches by
        # its address.
        self.secrets["command"], named = re.subn(
            r"https?://[^\s/]+", self.server, reply["command"]
        )
        require(named, "a server in the gateway's command")
        return self.secrets["code"]

    def enrolment_status(self):
        headers = {
            "X-Enroll-Code": self.secrets["code"],
            "X-Browser-Secret": self.secrets["browser"],
        }
        status, reply, _ = self.request("GET", "/api/enroll/status", headers=headers)
        require(status == 200, "enrolment status", status)
        return reply

    def confirm(self, confirm_code):
        body = {"code": self.secrets["code"], "confirm_code": confirm_code}
        headers = {"X-Browser-Secret": self.secrets["browser"]}
        status, reply, _ = self.request("POST", "/api/enroll/confirm", body, headers)
        require(status == 200, "confirm", {"status": status, "reply": str(reply)[:200]})
        return {"address": reply.get("address")}

    def consumer_key(self):
        status, reply, _ = self.request(
            "POST", "/api/keys", {"accept": True, "label": "pumas acceptance"}
        )
        require(status == 200 and reply.get("key"), "a consumer key", status)
        self.secrets["key"] = reply["key"]

    def consumer_headers(self):
        return {"Authorization": f"Bearer {self.secrets['key']}"}

    def chat(self, max_tokens=32):
        body = {
            "model": ALIAS,
            "messages": [{"role": "user", "content": "What is a community token network?"}],
            "max_tokens": max_tokens,
        }
        started = time.monotonic()
        status, reply, headers = self.request(
            "POST",
            "/v1/chat/completions",
            body,
            self.consumer_headers(),
            host=f"gateway.{DOMAIN}:{self.port}",
        )
        return status, reply, headers, round(time.monotonic() - started, 3)

    def stream(self, max_tokens, result, first_chunk=None):
        """A streamed chat call; fills RESULT with what arrived."""
        result.update(chunks=0, done=False, finish=None, status=None, error=None)
        body = {
            "model": ALIAS,
            "messages": [{"role": "user", "content": "Count."}],
            "max_tokens": max_tokens,
            "stream": True,
        }
        started = time.monotonic()
        try:
            connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=300)
            headers = {"Content-Type": "application/json", "Host": f"gateway.{DOMAIN}:{self.port}"}
            headers.update(self.consumer_headers())
            connection.request(
                "POST", "/v1/chat/completions", body=json.dumps(body).encode(), headers=headers
            )
            response = connection.getresponse()
            result["status"] = response.status
            result["box"] = response.getheader("x-ct-box")
            while True:
                line = response.readline()
                if not line:
                    break
                line = line.strip()
                if not line.startswith(b"data:"):
                    continue
                data = line[5:].strip()
                if data == b"[DONE]":
                    result["done"] = True
                    break
                chunk = json.loads(data)
                for choice in chunk.get("choices") or []:
                    if (choice.get("delta") or {}).get("content"):
                        result["chunks"] += 1
                        if result["chunks"] == 1:
                            result["first_after"] = round(time.monotonic() - started, 3)
                            if first_chunk:
                                first_chunk.set()
                    if choice.get("finish_reason"):
                        result["finish"] = choice["finish_reason"]
                if chunk.get("usage"):
                    result["usage"] = chunk["usage"]
            connection.close()
        except (OSError, http.client.HTTPException, ValueError) as error:
            result["error"] = f"{type(error).__name__}: {error}"[:300]
        result["seconds"] = round(time.monotonic() - started, 3)
        if first_chunk:
            first_chunk.set()

    def stop(self):
        if self.distro:
            for args in (["--terminate", self.distro], ["--unregister", self.distro]):
                subprocess.run(["wsl.exe", *args], capture_output=True, timeout=120)
        if self.process and self.process.poll() is None:
            self.process.kill()
            self.process.wait(timeout=60)


# ------------------------------------------------------------------ checks


def manifest_flags(manifest):
    """The flags Pumas renders into each command, from the manifest."""
    connector = manifest["connector"]
    secrets = {secret["id"]: secret for secret in connector["secrets"]}
    expected = {}
    for name, command in connector["commands"].items():
        flags = {arg for arg in command["args"] if arg.startswith("--")}
        for secret in command.get("secrets", []):
            flags |= {arg for arg in secrets[secret]["deliver"]["fd"] if arg.startswith("--")}
        expected[name] = flags
    extra = set(a for a in connector["events"]["args"] if a.startswith("--"))
    for control in connector["controls"].values():
        extra |= {arg for arg in control["args"] if arg.startswith("--")}
    expected["run"] = expected["run"] | extra
    return expected


def check_flags(agent, manifest):
    """Every manifest flag against the built ct-agent's own help."""
    checked = {}
    for command, flags in manifest_flags(manifest).items():
        shown = subprocess.run(
            [str(agent), command, "-h"], capture_output=True, text=True, timeout=60
        )
        text = shown.stdout + shown.stderr
        offered = {match.lstrip("-") for match in re.findall(r"(?m)^\s+(-{1,2}[a-z][a-z-]*)", text)}
        missing = sorted(flag for flag in flags if flag.lstrip("-") not in offered)
        require(not missing, f"ct-agent {command} lacks manifest flags", missing)
        checked[command] = sorted(flags)
    emit("flags_checked", against="the built ct-agent's -h", flags=checked)
    return checked


def check_secret_delivery(pid, root, manifest, backend_env):
    """ct-agent's secrets came on the descriptors or handles its command
    line names: its argv holds only flags, numbers, paths under ROOT and
    endpoint names, and its environment only what Pumas passes every
    child, with no box token anywhere."""
    command_line, env = process_environment(pid)
    if WINDOWS:
        cim = next(row["cmd"] for row in processes() if row["pid"] == pid)
        require(cim == command_line, "the PEB command line is the CIM one", [cim, command_line])
    flags = set().union(*manifest_flags(manifest).values())
    connector = manifest["connector"]
    # Literal values the manifest's templates write, such as `--model all`.
    literals = {
        arg
        for args in [command["args"] for command in connector["commands"].values()]
        + [connector["events"]["args"]]
        + [control["args"] for control in connector["controls"].values()]
        for arg in args
        if "{" not in arg
    }
    endpoints = set(connector["endpoints"])
    marker = str(root.resolve()).lower()
    args = command_line.split()
    numbers = {}
    unexpected = []
    for index, arg in enumerate(args[1:], start=1):
        value = arg.strip('"')
        previous = args[index - 1]
        if value in flags or value in literals or value in connector["commands"]:
            continue
        if value.isdigit():
            numbers[previous] = int(value)
            continue
        if marker in value.lower() or set(value.split(",")) <= endpoints:
            continue
        unexpected.append(arg)
    require(not unexpected, "ct-agent's argv holds only expected arguments", unexpected)
    fd_flags = [secret["deliver"]["fd"][0] for secret in connector["secrets"]]
    require(all(flag in numbers for flag in fd_flags), "each secret's flag names a number", numbers)
    require(not TOKEN_VALUE.search(command_line.encode()), "no box token in argv")
    inherited = {name.upper(): value for name, value in backend_env.items()}
    added = {}
    for name, value in env.items():
        require(not TOKEN_VALUE.search(value.encode()), "no box token in the environment", name)
        if inherited.get(name.upper()) == value:
            continue
        # Pumas adds only its telemetry and offline switches ("1", "off").
        require(len(value) <= 8, "a variable Pumas added holds no secret", name)
        added[name] = value
    secret_names = [n for n in env if re.search(r"^CT_|TOKEN|SECRET|ENGINE_KEY", n, re.I)]
    require(not secret_names, "no secret-named variable", secret_names)
    shown = command_line.replace(str(root.resolve()), "$ROOT").replace(str(root), "$ROOT")
    emit(
        "secret_delivery",
        argv=shown,
        handles={flag: numbers[flag] for flag in fd_flags},
        environment_names=len(env),
        added_by_pumas=sorted(added),
    )


def scan_for_tokens(root):
    """No file of Pumas's under ROOT holds a box token."""
    hits = []
    for path in root.rglob("*"):
        parts = path.relative_to(root).parts
        # The gateway is the network's side, which holds the token by design.
        if not path.is_file() or parts[0] == "gateway":
            continue
        if path.name == f"ct-agent{EXE}":
            continue
        try:
            if path.stat().st_size > 64 << 20:
                continue
            if TOKEN_VALUE.search(path.read_bytes()):
                hits.append(str(path.relative_to(root)))
        except OSError:
            continue
    require(not hits, "no box token in any file under the scratch root", hits)
    emit("no_token_in_files")


def run_credential_marker():
    """What names this run's box token entry: its gateway and its box, so
    an enrolment the host already had is neither counted nor touched."""
    return (
        f"{CONNECTOR}:http://127.0.0.1:{RUNNING['gateway'].port}:{BOX}"
        ".pumas-library.connector-token"
    )


def keychain_entries():
    return credential_entries(run_credential_marker()) if WINDOWS else None


def refuse_other_codes(backend, gateway):
    """An invite code is named before it is sent, and a code that the gateway
    does not know leaves its words and what to do."""
    enrol = {"connector_id": CONNECTOR, "server": gateway.server}
    reply = backend.rpc(
        "start_connector_enrollment", {**enrol, "invite_code": gateway.secrets["invite"]}
    )
    reason = reply.get("reason") or ""
    require(
        reply.get("success") is False and "invite code" in reason,
        "the invite code is not taken for the enrolment code",
    )
    require(gateway.secrets["invite"] not in reason, "the reason does not repeat the code")
    reply = backend.rpc("start_connector_enrollment", {**enrol, "invite_code": "EXAMPLE1"})
    require(reply.get("success") is True, "an unknown code is sent", reply)
    error = backend.wait_state("the refusal", lambda s: s.get("last_error"), 60)["last_error"]
    require(
        error.get("code") == "gateway_refused" and "another gateway" in error["message"],
        "what the refusal may mean",
        error,
    )
    emit("codes_refused", invite=reason, unknown=error["message"])


def check_links(backend, gateway):
    """The pages Pumas links to are there, on the gateway of the enrolment."""
    links = {link["label"]: link["url"] for link in backend.status()["links"]}
    require(sorted(links) == ["Live network", "This computer", "Website"], "the links", links)
    for label, url in links.items():
        require(url.startswith(gateway.server + "/"), "a page on this gateway", links)
        with urllib.request.urlopen(url, timeout=30) as page:
            require(page.status == 200, label, page.status)
    emit("links", **{label.lower().replace(" ", "_"): url for label, url in links.items()})


def release_enrolment(backend):
    """After a failure: remove this run's enrolment, and on Windows delete a
    Credential Manager entry for it that is left (say, the backend had
    exited). Linux runs use a scratch keyring that goes with the root.
    Never raises: the run's own failure is the one to report."""
    try:
        if backend.process.poll() is None:
            backend.rpc("remove_connector_enrollment", {"connector_id": CONNECTOR}, timeout=30)
    except Exception as error:  # cleanup goes on
        emit("cleanup_enrolment_not_removed", error=str(error)[:300])
    try:
        # A gateway that failed before it listened has no enrolment.
        if WINDOWS and getattr(RUNNING.get("gateway"), "port", None):
            left = credential_entries(run_credential_marker(), delete=True)
            if left:
                emit("cleanup_credentials_deleted", entries=left)
    except Exception as error:  # cleanup goes on
        emit("cleanup_credentials_not_deleted", error=str(error)[:300])


# ------------------------------------------------------------------ flow


def serve(backend):
    served = backend.rpc(
        "serve_model",
        {
            "request": {
                "model_id": EVIDENCE["model_id"],
                "config": {
                    "provider": "llama_cpp",
                    "profile_id": PROFILE,
                    "device_mode": "auto",
                    "keep_loaded": True,
                    "model_alias": ALIAS,
                },
            }
        },
        timeout=300,
    )
    require(served.get("loaded") is True, "serve the stub model", served)


def share_on(backend, label):
    started = time.monotonic()
    reply = backend.rpc(
        "set_connector_sharing", {"connector_id": CONNECTOR, "enabled": True, "abort": False}
    )
    require(reply.get("success") is True, "sharing on", reply)
    status = backend.wait_state(f"online ({label})", lambda s: state_of(s) == "online", 120)
    seconds = round(time.monotonic() - started, 2)
    rows = wait_until("the running ct-agent", lambda: agents(backend_root(backend), "run"), 30)
    require(len(rows) == 1, "one ct-agent run", rows)
    emit("online", label=label, seconds=seconds, pid=rows[0]["pid"], engine=status.get("engine"))
    return rows[0]["pid"]


def backend_root(backend):
    return Path(backend.env["PUMAS_LAUNCHER_ROOT"])


def stop_sharing(backend, abort):
    reply = backend.rpc(
        "set_connector_sharing", {"connector_id": CONNECTOR, "enabled": False, "abort": abort}
    )
    require(reply.get("success") is True, "sharing off", reply)


def source_of_kind(manifest, kind):
    return next(source for source in manifest["release"]["sources"] if source["kind"] == kind)


def install(backend, method, params):
    """Install or go back through RPC, and return the status that follows."""
    started = time.monotonic()
    reply = backend.rpc(method, {"connector_id": CONNECTOR, **params})
    require(reply.get("success") is True, method, reply)
    status = backend.wait_state(
        "ct-agent installed",
        lambda s: s["install"]["state"] in ("installed", "failed"),
        seconds=1800,
    )
    require(status["install"]["state"] == "installed", method, status["install"])
    emit(
        "installed",
        method=method,
        params=params,
        seconds=round(time.monotonic() - started, 1),
        receipt=status["install"],
        previous=status.get("previous_install"),
    )
    return status


def switch_and_return(backend, gateway, manifest):
    """From an earlier Pumas's build to the ready-made program, back, and
    forward again, sharing with each on the enrolment that Pumas made."""
    ready_made = {"source": source_of_kind(manifest, "direct_download")["id"]}
    before = backend.status()
    require(before["install"]["source"] == "development", "the earlier build", before["install"])
    offered = backend.rpc("list_connector_versions", {"connector_id": CONNECTOR})
    require(
        offered.get("success") is True and offered["offered"]["installed"] is False,
        "the site offers another program",
        offered,
    )
    emit("offered", offered=offered["offered"])
    steps = (
        ("the ready-made program", "install_connector", ready_made, "download"),
        ("the build gone back to", "restore_connector_install", {}, "development"),
        ("the ready-made program again", "restore_connector_install", {}, "download"),
    )
    for label, method, params, source in steps:
        status = install(backend, method, params)
        require(status["install"]["source"] == source, label, status["install"])
        require(status["enrolment"] == before["enrolment"], "the same enrolment", status)
        share_on(backend, label)
        code, reply, _, seconds = gateway.chat()
        text = (reply.get("choices") or [{}])[0].get("message", {}).get("content")
        require(code == 200 and text == StubEngine.TEXT, f"a chat call with {label}", reply)
        emit("chat", program=label, status=code, seconds=seconds)
        stop_sharing(backend, abort=False)
        backend.wait_state("stopped", lambda s: state_of(s) in ("stopped", "failed"), 60)
    offered = backend.rpc("list_connector_versions", {"connector_id": CONNECTOR})
    require(offered["offered"]["installed"] is True, "the offered program runs", offered)


def first_run(binary, root, args, manifest, engine):
    # An earlier Pumas builds from source; the ready-made program needs no
    # program on PATH.
    from_source = not args.ready_made or args.first_binary
    first = args.first_binary or binary
    backend = Backend(first, root, "first", args.session_bus, tools=from_source)
    EVIDENCE["backend_log_first"] = backend.log_path.name
    try:
        reply = backend.rpc(
            "upsert_runtime_profile",
            {
                "profile": {
                    "profile_id": PROFILE,
                    "provider": "llama_cpp",
                    "provider_mode": "llama_cpp_router",
                    "management_mode": "external",
                    "name": "CT acceptance stub engine",
                    "enabled": True,
                    "endpoint_url": f"http://127.0.0.1:{engine.port}",
                }
            },
        )
        require(reply.get("success") is True, "the stub engine profile", reply)
        gguf = root / "inputs" / "stub.gguf"
        gguf.parent.mkdir(parents=True, exist_ok=True)
        write_gguf(gguf)
        imported = backend.rpc(
            "import_model",
            {
                "local_path": str(gguf),
                "family": "llama",
                "official_name": MODEL_NAME,
                "model_type": "llm",
            },
        )
        require(imported.get("success") is True and imported.get("model_id"), "import", imported)
        EVIDENCE["model_id"] = imported["model_id"]
        if not args.first_binary:
            serve(backend)
        emit("imported", model_id=imported["model_id"], engine_port=engine.port)

        # Pumas's own connector install.
        git_source = source_of_kind(manifest, "git_source")
        if args.first_binary:
            params = {}
        elif args.ready_made:
            params = {"source": source_of_kind(manifest, "direct_download")["id"]}
        else:
            params = {"source": git_source["id"]}
        status = install(backend, "install_connector", params)
        receipt = status["install"]
        EVIDENCE["receipt"] = receipt
        agent = next(root.glob(f"launcher-data/connectors/{CONNECTOR}/installs/*/ct-agent{EXE}"))
        EVIDENCE["flags"] = check_flags(agent, manifest)
        if args.ready_made:
            beside = sorted(path.name for path in agent.parent.iterdir())
            emit("install_directory", files=beside)
        gateway = Gateway(root, git_source["repo"], args.ready_made or receipt["commit"])
        notice = status["policy"]["notice_version"]
        backend.rpc("accept_connector_notice", {"connector_id": CONNECTOR, "version": notice})
        reply = backend.rpc(
            "set_connector_policy",
            {
                "connector_id": CONNECTOR,
                "picked_models": [{"model_id": EVIDENCE["model_id"], "alias": ALIAS}],
                "allowed_endpoints": ["chat"],
                "allow_tools": False,
                "vouched_only": False,
            },
        )
        require(reply.get("success") is True, "the sharing policy", reply)

        # Enrolment: the page's steps, then the confirmation code Pumas shows.
        if not args.first_binary:
            refuse_other_codes(backend, gateway)
        code = gateway.start_enrolment()
        if not args.first_binary:
            code = gateway.secrets["command"]
        started = time.monotonic()
        reply = backend.rpc(
            "start_connector_enrollment",
            {"connector_id": CONNECTOR, "invite_code": code, "server": gateway.server},
        )
        require(reply.get("success") is True, "start_connector_enrollment", reply)

        def confirm_code(s):
            return s["state"].get("confirm_code") or s["enrolment"].get("confirm_code")

        status = backend.wait_state("a confirmation code", confirm_code, seconds=120)
        require("last_error" not in status, "the refused code is over", status.get("last_error"))
        shown = gateway.enrolment_status()
        confirmed = gateway.confirm(confirm_code(status))
        status = backend.wait_state(
            "enrolled", lambda s: s["enrolment"]["state"] in ("enrolled", "failed"), 120
        )
        enrolment = status["enrolment"]
        require(
            enrolment["state"] == "enrolled" and enrolment["token"] == "keychain",
            "enrolled with the box token in the keychain",
            enrolment,
        )
        emit(
            "enrolled",
            seconds=round(time.monotonic() - started, 2),
            page_saw={k: shown.get(k) for k in ("state", "box")},
            address=confirmed["address"],
            token=enrolment["token"],
            keychain=keychain_entries(),
        )
        if WINDOWS:
            require(keychain_entries(), "a Credential Manager entry for the box token")

        if args.first_binary:
            # This Pumas takes over the earlier one's build and enrolment.
            backend.shutdown()
            emit("backend_shut_down", label="earlier")
            backend = Backend(binary, root, "taken-over", args.session_bus, tools=False)
            taken_over = backend.status()
            require(
                taken_over["enrolment"] == enrolment
                and taken_over["install"]["sha256"] == receipt["sha256"],
                "the earlier Pumas's build and enrolment",
                taken_over,
            )
            emit("taken_over", install=taken_over["install"], enrolment=enrolment["state"])
            serve(backend)
        pid = share_on(backend, "first")
        check_secret_delivery(pid, root, manifest, backend.env)

        check_links(backend, gateway)
        gateway.consumer_key()
        status_code, reply, headers, seconds = gateway.chat()
        text = (reply.get("choices") or [{}])[0].get("message", {}).get("content")
        require(status_code == 200 and text == StubEngine.TEXT, "a chat call", [status_code, reply])
        emit(
            "chat",
            status=status_code,
            seconds=seconds,
            box=headers.get("x-ct-box"),
            model=headers.get("x-ct-model"),
            usage=reply.get("usage"),
        )
        streamed = {}
        gateway.stream(8, streamed)
        require(
            streamed["status"] == 200 and streamed["done"] and streamed["chunks"] == 8,
            "a streamed call",
            streamed,
        )
        emit("stream", **streamed)

        # Sharing off during a stream: the drain lets it finish.
        draining, first_chunk = {}, threading.Event()
        caller = threading.Thread(target=gateway.stream, args=(40, draining, first_chunk))
        caller.start()
        # The event is also set when the call ends, so ask for content too.
        require(
            first_chunk.wait(60) and draining["status"] == 200 and draining["chunks"] >= 1,
            "the drained stream's first chunk",
            draining,
        )
        agent = tree(pid)
        require(agent, "the ct-agent that drains", pid)
        started = time.monotonic()
        stop_sharing(backend, abort=False)
        status = backend.wait_state(
            "stopped after the drain", lambda s: state_of(s) in ("stopped", "failed"), 60
        )
        stopped_after = round(time.monotonic() - started, 2)
        caller.join(120)
        require(
            status["state"] == {"state": "stopped", "reason": "drained", "complete": True},
            "a complete drain",
            status["state"],
        )
        require(
            draining["done"] and draining["chunks"] == 40 and draining["finish"] == "stop",
            "the stream finished during the drain",
            draining,
        )
        require(stopped_after < STOP_BOUND_SECONDS, "drained inside the stop bound", stopped_after)
        wait_ended("ct-agent exited after the drain", agent)
        emit(
            "drained",
            signal="CTRL_BREAK_EVENT" if WINDOWS else "SIGTERM",
            stopped_after=stopped_after,
            state=status["state"],
            stream=draining,
            session=status.get("session"),
        )
        require(not agents(root), "no ct-agent left after the drain", agents(root))
        backend.shutdown()
        emit("backend_shut_down", label="first")
        return gateway
    except BaseException:
        EVIDENCE["backend_log"] = backend.log_tail()
        release_enrolment(backend)
        if backend.process.poll() is None:
            backend.process.kill()
        raise


def second_run(binary, root, args, manifest, gateway):
    backend = Backend(binary, root, "second", args.session_bus, tools=not args.ready_made)
    try:
        status = backend.status()
        picked = status["policy"]["picked_models"]
        require(
            state_of(status) == "off" and not status["policy"]["sharing"],
            "sharing is not started at startup",
            status["state"],
        )
        require(
            picked and not any(model["served"] for model in picked),
            "no model is loaded at startup",
            picked,
        )
        require(status["enrolment"]["state"] == "enrolled", "still enrolled", status["enrolment"])
        emit(
            "restarted",
            state=status["state"],
            picked_served=[m["served"] for m in picked],
            keychain=keychain_entries(),
        )
        serve(backend)
        if args.first_binary:
            switch_and_return(backend, gateway, manifest)
        pid = share_on(backend, "after restart, token from the keychain")

        # An abort during a stream: the whole tree ends at once.
        aborted, first_chunk = {}, threading.Event()
        caller = threading.Thread(target=gateway.stream, args=(300, aborted, first_chunk))
        caller.start()
        require(
            first_chunk.wait(60) and aborted["status"] == 200 and aborted["chunks"] >= 1,
            "the aborted stream's first chunk",
            aborted,
        )
        members = tree(pid)
        require(members, "the ct-agent that is aborted", pid)
        started = time.monotonic()
        stop_sharing(backend, abort=True)
        status = backend.wait_state(
            "stopped after the abort", lambda s: state_of(s) in ("stopped", "failed"), 60
        )
        stopped_after = round(time.monotonic() - started, 2)
        wait_ended("ct-agent's tree ended", members)
        ended_after = round(time.monotonic() - started, 2)
        caller.join(120)
        require(status["state"].get("reason") == "aborted", "an abort", status["state"])
        require(
            ended_after < STOP_BOUND_SECONDS, "the abort ended inside the stop bound", ended_after
        )
        require(1 <= aborted["chunks"] < 300 and not aborted["done"], "the stream was cut", aborted)
        emit(
            "aborted",
            tree=[row["pid"] for row in members],
            stopped_after=stopped_after,
            tree_ended_after=ended_after,
            state=status["state"],
            stream=aborted,
            left=[],
        )
        require(not agents(root), "no ct-agent left after the abort", agents(root))

        reply = backend.rpc("remove_connector_enrollment", {"connector_id": CONNECTOR})
        require(reply.get("success") is True, "remove the enrolment", reply)
        status = backend.status()
        require(status["enrolment"]["state"] == "not_enrolled", "not enrolled", status["enrolment"])
        if WINDOWS:
            require(not keychain_entries(), "the Credential Manager entry is gone")
        emit("enrolment_removed", keychain=keychain_entries())
        backend.shutdown()
        emit("backend_shut_down", label="second")
    except BaseException:
        EVIDENCE["backend_log"] = backend.log_tail()
        release_enrolment(backend)
        if backend.process.poll() is None:
            backend.process.kill()
        raise


FIXTURE_EVIDENCE = {"windows": "community-tokens-windows-x86_64-connector"}


def add_source_fixture_variant():
    """Put a qualified source-build variant for this host first in the
    manifest of this checkout (CI only)."""
    require(os.environ.get("CI"), "the fixture variant is added under CI only")
    system = "windows" if WINDOWS else sys.platform
    require(system in FIXTURE_EVIDENCE, "a host with fixture evidence", system)
    manifest = json.loads(MANIFEST_PATH.read_text())
    source = next(s for s in manifest["release"]["sources"] if s["installer"] == "source_build")
    variant = {
        "id": f"{system}-x86_64-ci-fixture",
        "os": system,
        "arch": "x86_64",
        "source": source["id"],
        "qualification": "qualified",
        "evidence": FIXTURE_EVIDENCE[system],
    }
    manifest["variants"].insert(0, variant)
    MANIFEST_PATH.write_text(json.dumps(manifest, indent=2) + "\n")
    emit("fixture_variant_added", variant=variant)


def main():
    if sys.argv[1:] == ["--add-source-fixture-variant"]:
        add_source_fixture_variant()
        return
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", type=Path)
    parser.add_argument("root", type=Path)
    parser.add_argument("--evidence", type=Path)
    parser.add_argument(
        "--session-bus", help="Linux: a scratch D-Bus session with a Secret Service"
    )
    parser.add_argument("--host-credential-store", action="store_true")
    parser.add_argument(
        "--ready-made",
        metavar="COMMIT",
        help="install the network's own download; COMMIT is the full commit of its version",
    )
    parser.add_argument(
        "--first-binary",
        type=Path,
        help="with --ready-made: an earlier pumas-rpc that builds, enrols and is replaced",
    )
    args = parser.parse_args()
    if sys.platform.startswith("linux"):
        require(
            args.session_bus and args.session_bus != os.environ.get("DBUS_SESSION_BUS_ADDRESS"),
            "pass --session-bus with a scratch session bus, never the caller's",
        )
    if WINDOWS:
        require(
            os.environ.get("CI") or args.host_credential_store,
            "on Windows this writes a Credential Manager entry: run it under CI or pass "
            "--host-credential-store",
        )
    require(not (args.ready_made and os.environ.get("CI")), "CI downloads no real ct-agent")
    require(not args.first_binary or args.ready_made, "--first-binary needs --ready-made")
    if args.first_binary:
        args.first_binary = args.first_binary.resolve()
        require(args.first_binary.is_file(), "the earlier pumas-rpc", str(args.first_binary))
    for tool in ("go", "git"):
        require(shutil.which(tool), f"{tool} on PATH")
    root = args.root.resolve()
    require(not root.exists() or not any(root.iterdir()), "ROOT is new or empty", str(root))
    root.mkdir(parents=True, exist_ok=True)
    binary = args.binary.resolve()
    if WINDOWS and binary.suffix != ".exe":
        binary = binary.with_name(binary.name + ".exe")
    require(binary.is_file(), "pumas-rpc binary", str(binary))
    manifest = json.loads(MANIFEST_PATH.read_text())
    go = subprocess.run(["go", "version"], capture_output=True, text=True, check=True)
    run = None
    if os.environ.get("GITHUB_RUN_ID"):
        run = "{}/{}/actions/runs/{}".format(
            os.environ.get("GITHUB_SERVER_URL", "https://github.com"),
            os.environ.get("GITHUB_REPOSITORY", ""),
            os.environ["GITHUB_RUN_ID"],
        )
    host_os = "windows" if WINDOWS else sys.platform.replace("darwin", "macos")
    EVIDENCE.update(
        pumas_commit=os.environ.get("GITHUB_SHA"),
        run=run,
        go=go.stdout.strip(),
        variant=[v["id"] for v in manifest["variants"] if v["os"] == host_os],
    )
    engine = StubEngine()
    try:
        gateway = first_run(binary, root, args, manifest, engine)
        second_run(binary, root, args, manifest, gateway)
        scan_for_tokens(root)
        EVIDENCE["engine_requests"] = len(engine.requests)
        EVIDENCE["result"] = "passed"
    except BaseException as error:
        EVIDENCE["result"] = f"failed: {error}"[:4000]
        EVIDENCE["engine_log"] = engine.requests[-40:]
        if RUNNING.get("gateway"):
            EVIDENCE["gateway_log"] = RUNNING["gateway"].log_tail()
        raise
    finally:
        if RUNNING.get("gateway"):
            RUNNING["gateway"].stop()
        engine.close()
        for row in agents(root):
            emit("left_running", row=row)
        if args.evidence:
            args.evidence.parent.mkdir(parents=True, exist_ok=True)
            args.evidence.write_text(redact(json.dumps(EVIDENCE, indent=2, default=str)))


if __name__ == "__main__":
    main()
