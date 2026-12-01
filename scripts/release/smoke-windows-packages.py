#!/usr/bin/env python3
"""Install the native NSIS candidate and start it and the portable candidate."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def start_desktop(executable, root):
    library = root / "library"
    (library / "shared-resources/models").mkdir(parents=True)
    user_data = root / "user-data"
    environment = {
        **os.environ,
        "APPDATA": str(root / "config"),
        "XDG_CONFIG_HOME": str(root / "config"),
        "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"),
        "PUMAS_LAUNCHER_ROOT": str(library),
        "PUMAS_RELEASE_SMOKE": "1",
    }
    log_path = root / "desktop.log"
    with log_path.open("wb") as log:
        process = subprocess.Popen(
            [str(executable), "--user-data-dir=" + str(user_data)],
            env=environment,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            process.wait(timeout=90)
            if process.returncode != 0:
                raise RuntimeError(f"Desktop exited with {process.returncode}")
        finally:
            if process.poll() is None:
                subprocess.run(
                    ["taskkill", "/PID", str(process.pid), "/T", "/F"],
                    check=False,
                    timeout=15,
                )
                process.wait(timeout=10)
            print(log_path.read_text(errors="replace"))
    # Windows GUI executables may log only to electron-log's file transport.
    logs = [log_path, *user_data.glob("logs/*.log")]
    if not any(
        "Release smoke startup succeeded" in path.read_text(errors="replace") for path in logs
    ):
        raise RuntimeError("Desktop did not report successful backend initialization")


def verify(directory, variant="full"):
    if sys.platform != "win32":
        raise RuntimeError("Windows installer verification requires native Windows")
    version = json.loads((ROOT / "electron/package.json").read_text())["version"]
    inference_disabled = variant == "no-inference"
    if inference_disabled:
        installer = directory / f"PumasLibrary_{version}_Setup_Windows_x86_64_NoInference.exe"
        portable = directory / f"PumasLibrary_{version}_Portable_Windows_x86_64_NoInference.exe"
    else:
        installer = directory / f"PumasLibrary_{version}_Setup_Windows_x86_64.exe"
        portable = directory / f"PumasLibrary_{version}_Portable_Windows_x86_64.exe"
    with tempfile.TemporaryDirectory(prefix="pumas-windows-smoke-") as temporary:
        root = Path(temporary)
        installed = root / "installed"
        try:
            # NSIS requires /D last, with its value unquoted even when it has spaces.
            # Popen receives a native command line directly; no shell is involved.
            subprocess.run(f'"{installer}" /S /D={installed}', check=True, timeout=120)
            resources = installed / "resources"
            for bundled, source in [
                ("pumas-rpc.exe", ROOT / "electron/resources/bin/pumas-rpc.exe"),
                ("app.asar", directory / "win-unpacked/resources/app.asar"),
                ("LICENSE.txt", ROOT / "LICENSE"),
                (
                    "THIRD-PARTY-NOTICES.txt",
                    ROOT / f"docs/release-attribution/{version}/THIRD-PARTY-NOTICES.txt",
                ),
                ("frontend/index.html", ROOT / "frontend/dist/index.html"),
            ]:
                if digest(resources / bundled) != digest(source):
                    raise RuntimeError(f"Installed resource differs: {bundled}")
            # ONNX Runtime is downloaded by the desktop at runtime, never packaged.
            if any(resources.glob("onnxruntime*.dll")):
                raise RuntimeError("Desktop package must not bundle ONNX Runtime")
            command = [
                sys.executable,
                str(ROOT / "scripts/release/smoke-rpc.py"),
                str(resources),
            ]
            if inference_disabled:
                command.append("--inference-disabled")
            subprocess.run(command, check=True, timeout=75)
            start_desktop(installed / "Pumas Library.exe", root / "nsis-smoke")
            start_desktop(portable, root / "portable-smoke")
        finally:
            uninstallers = list(installed.glob("Uninstall*.exe"))
            if len(uninstallers) == 1:
                # Run in place and wait instead of NSIS's detached temporary copy.
                subprocess.run(
                    f'"{uninstallers[0]}" /S _?={installed}',
                    check=True,
                    timeout=90,
                )
        print("NSIS installation, resource identity, RPC and both desktop startups passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--variant", choices=("full", "no-inference"), default="full")
    args = parser.parse_args()
    verify(args.directory.resolve(), args.variant)
