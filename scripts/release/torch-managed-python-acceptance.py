#!/usr/bin/env python3
"""Exercise a native Torch install through a real, isolated pumas-rpc binary.

Usage: torch-managed-python-acceptance.py /path/to/pumas-rpc [--build cu130 --device gpu]
This downloads a managed Python, Torch wheels and a small embedder into a
disposable launcher root, through three backend sessions on that root:

1. a CUDA selection gets the host-driver answer this host owes (a refusal
   with the driver's download page and no install attempt where no driver
   exists); then install from scratch, probe, trial, download the embedder
   through Pumas and serve it through the Torch sidecar;
2. restart: the persisted install, profile and interpreter serve again;
3. repair: a damaged install refuses to start with its repair, and removing
   and reinstalling it restores serving.
"""

import argparse
import errno
import hashlib
import io
import json
import ntpath
import os
from pathlib import Path
import platform
import re
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import unquote, urlsplit
import urllib.error
import urllib.request
import unittest
from unittest.mock import patch


TAG = "v2.14.0"
PROFILE_ID = "torch-managed-python-acceptance"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
RELEASE_OPTIONS_RPC_TIMEOUT_SECONDS = 900
VERSION_PREFLIGHT_MAX_ATTEMPTS = 3
VERSION_PREFLIGHT_BUDGET_SECONDS = 1800
# The selected build and device. CPU on every hosted runner; a local GPU run
# passes an explicit CUDA build and the GPU device (see --build/--device).
SETTINGS = {"build": "cpu", "device": "cpu", "host_driver": "auto"}


def backend_environment(root: Path) -> dict[str, str]:
    """Remove ambient interpreter selectors before launching the backend."""
    blocked = ("PYTHON", "PIP_", "UV_", "VIRTUAL_ENV", "CONDA", "PYENV", "PDM_")
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith(blocked)
        and key.upper() not in {"PUMAS_RELEASE_API_TOKEN", "GITHUB_TOKEN"}
    }
    env["PATH"] = (
        str(Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32")
        if os.name == "nt"
        else ""
    )
    env["HOME"] = str(root)
    env["USERPROFILE"] = str(root)
    env["APPDATA"] = str(root / "config")
    env["LOCALAPPDATA"] = str(root / "local-config")
    env["XDG_CONFIG_HOME"] = str(root / "config")
    env["XDG_CACHE_HOME"] = str(root / "cache")
    env["PUMAS_REGISTRY_DB_PATH"] = str(root / "registry.db")
    env["TMPDIR"] = str(root / "tmp")
    env["TMP"] = str(root / "tmp")
    env["TEMP"] = str(root / "tmp")
    env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
    # The backend reads saved tokens from the OS keychain at startup: never the
    # caller's Secret Service (ADR 0016).
    if sys.platform.startswith("linux"):
        env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
    return env


def wait_for_backend(process: subprocess.Popen[bytes], log_path: Path) -> str:
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        log = log_path.read_text(errors="replace", encoding="utf-8")
        match = re.search(r"RPC_PORT=(\d+)", log)
        if process.poll() is not None:
            raise RuntimeError(f"Backend exited with {process.returncode}: {log[-3000:]}")
        if match:
            return f"http://127.0.0.1:{match[1]}"
        time.sleep(0.1)
    raise RuntimeError(
        f"Backend did not announce a port: {log_path.read_text(errors='replace', encoding='utf-8')[-3000:]}"
    )


def rpc(base: str, method: str, params: dict | None = None, timeout: float = 120):
    request = urllib.request.Request(
        base + "/rpc",
        data=json.dumps(
            {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}
        ).encode(),
        headers={"Content-Type": "application/json"},
    )
    with HTTP.open(request, timeout=timeout) as response:
        payload = json.load(response)
    if "error" in payload:
        raise RuntimeError(f"{method}: {payload['error']}")
    return payload["result"]


def require(condition: bool, step: str, result) -> None:
    if not condition:
        if isinstance(result, dict):
            priority = ("error", "reason", "code", "status", "completeScan", "tag", "issues")
            summary = {}
            for key in priority:
                if key not in result:
                    continue
                value = result[key]
                if key == "issues" and isinstance(value, list):
                    value = {
                        "sample": [
                            issue[:300] if isinstance(issue, str) else "<non-string issue>"
                            for issue in value[:3]
                        ],
                        "omitted": max(0, len(value) - 3),
                    }
                elif isinstance(value, str):
                    value = value[:300]
                summary[key] = value
            result = {
                **summary,
                **{key: value for key, value in result.items() if key not in priority},
            }
        raise RuntimeError(f"{step} failed: {json.dumps(result, default=str)[:1200]}")


def preflight_torch_release(
    base: str,
    evidence: dict,
    *,
    rpc_call=None,
    clock=time.monotonic,
    sleep=time.sleep,
) -> None:
    """Wait only for an explicit release-list rate limit before scanning assets."""
    if rpc_call is None:
        rpc_call = rpc
    started = clock()
    attempts = []
    evidence["version_preflight"] = {"attempts": attempts, "elapsed_seconds": 0}

    def finish(status: str) -> None:
        evidence["version_preflight"]["elapsed_seconds"] = round(clock() - started, 3)
        evidence["version_preflight"]["status"] = status

    def fail(reason: str) -> None:
        finish(reason)
        raise RuntimeError(
            "Torch version preflight failed: "
            + json.dumps(evidence["version_preflight"], sort_keys=True)
        )

    for number in range(1, VERSION_PREFLIGHT_MAX_ATTEMPTS + 1):
        elapsed = clock() - started
        if elapsed >= VERSION_PREFLIGHT_BUDGET_SECONDS:
            fail("time_budget_exhausted")
        # The per-call timeout cannot exceed the remaining preflight budget.
        timeout = min(120, VERSION_PREFLIGHT_BUDGET_SECONDS - elapsed)
        attempt = {"number": number}
        attempts.append(attempt)
        try:
            result = rpc_call(
                base,
                "get_available_versions",
                {"app_id": "torch", "force_refresh": False},
                timeout=timeout,
            )
        except Exception:
            attempt["status"] = "rpc_failure"
            fail("rpc_failure")
        if clock() - started > VERSION_PREFLIGHT_BUDGET_SECONDS:
            attempt["status"] = "time_budget_exhausted"
            fail("time_budget_exhausted")
        if (
            isinstance(result, dict)
            and result.get("success") is True
            and "rate_limited" not in result
            and "retry_after_secs" not in result
        ):
            versions = result.get("versions")
            if not isinstance(versions, list) or not all(
                isinstance(item, dict) and isinstance(item.get("tagName"), str) for item in versions
            ):
                attempt["status"] = "malformed_listing"
                fail("malformed_listing")
            if not any(item["tagName"] == TAG for item in versions):
                attempt["status"] = "requested_tag_missing"
                fail("requested_tag_missing")
            attempt["status"] = "requested_tag_found"
            finish("passed")
            return
        if not (
            isinstance(result, dict)
            and result.get("success") is False
            and result.get("rate_limited") is True
        ):
            attempt["status"] = "unexpected_outcome"
            fail("unexpected_outcome")
        delay = result.get("retry_after_secs")
        if type(delay) is not int or delay < 0:
            attempt["status"] = "invalid_retry_delay"
            fail("invalid_retry_delay")
        attempt.update(status="rate_limited", retry_after_secs=delay)
        if (
            delay >= VERSION_PREFLIGHT_BUDGET_SECONDS
            or clock() - started + delay >= VERSION_PREFLIGHT_BUDGET_SECONDS
        ):
            fail("time_budget_exhausted")
        if number == VERSION_PREFLIGHT_MAX_ATTEMPTS:
            fail("attempts_exhausted")
        try:
            sleep(delay)
        except Exception:
            attempt["status"] = "sleep_failure"
            fail("sleep_failure")


def canonical_path_key(path: str, *, windows: bool) -> str:
    """Compare canonical Windows paths with or without the verbatim prefix."""
    if not windows:
        return path
    if path.startswith("\\\\?\\UNC\\"):
        path = "\\\\" + path[8:]
    elif path.startswith("\\\\?\\"):
        path = path[4:]
    return ntpath.normcase(ntpath.normpath(path))


def path_is_within(path: Path | str, root: Path | str, *, windows: bool) -> bool:
    if not windows:
        return Path(path).is_relative_to(Path(root))
    child_key = canonical_path_key(str(path), windows=True)
    root_key = canonical_path_key(str(root), windows=True)
    try:
        return ntpath.commonpath((child_key, root_key)) == root_key
    except ValueError:
        return False


class WindowsCanonicalPathFixture(unittest.TestCase):
    def test_verbatim_drive_path_matches_plain_drive_path(self) -> None:
        verbatim = r"\\?\C:\managed\python\python.exe"
        plain = r"C:\managed\python\python.exe"
        self.assertEqual(
            canonical_path_key(verbatim, windows=True),
            canonical_path_key(plain, windows=True),
        )

    def test_verbatim_child_is_within_plain_depot(self) -> None:
        depot = r"C:\managed\python"
        child = r"\\?\C:\managed\python\cpython-3.14\python.exe"
        sibling = r"\\?\C:\managed\python-other\python.exe"
        self.assertTrue(path_is_within(child, depot, windows=True))
        self.assertFalse(path_is_within(sibling, depot, windows=True))
        self.assertFalse(path_is_within(r"\\?\D:\managed\python\python.exe", depot, windows=True))


class FailureSummaryFixture(unittest.TestCase):
    def test_top_level_error_is_visible_before_bulky_release_options(self) -> None:
        result = {
            "checkedChannels": [{"channel": "cpu", "detail": "x" * 3000}],
            "combinations": [{"build": "cpu", "detail": "y" * 3000}],
            "status": "error",
            "code": "release_discovery_failed",
            "reason": "rate_limited",
            "error": "GitHub release discovery rate limited",
            "completeScan": False,
            "tag": TAG,
            "issues": ["GitHub release asset scan stopped before all channels were checked"],
        }
        with self.assertRaises(RuntimeError) as failure:
            require(False, "release options", result)
        message = str(failure.exception)
        self.assertIn("GitHub release discovery rate limited", message)
        self.assertIn("release_discovery_failed", message)
        self.assertIn("rate_limited", message)
        self.assertIn('"completeScan": false', message)
        self.assertIn(TAG, message)
        self.assertIn("GitHub release asset scan stopped", message)
        self.assertLess(message.index('"error"'), message.index('"checkedChannels"'))
        self.assertLessEqual(len(message), len("release options failed: ") + 1200)


class InstallSelectionFixture(unittest.TestCase):
    def test_advisory_options_and_ready_token_start_install_without_premature_resolution(self):
        calls = []

        def fake_rpc(base, method, params, timeout):
            calls.append((base, method, params, timeout))
            if method == "get_torch_release_options":
                return {
                    "tag": TAG,
                    "status": "inconclusive",
                    "completeScan": False,
                    "combinations": [],
                }
            return {
                "status": "ready",
                "preview": {
                    "tag": TAG,
                    "build": "cpu",
                    "python": "auto",
                    "adapter": "none",
                    "qualification": "qualified",
                    "artifacts": [],
                    "previewId": "selection-token",
                    "expiresInSeconds": 300,
                },
            }

        preview = request_install_selection("http://127.0.0.1:1", rpc_call=fake_rpc)
        self.assertEqual(preview["previewId"], "selection-token")
        self.assertEqual(
            [call[1] for call in calls], ["get_torch_release_options", "preview_torch_runtime"]
        )
        self.assertEqual(
            calls[1][2], {"tag": TAG, "build": "cpu", "python": "auto", "adapter": "none"}
        )

    def test_old_resolved_preview_cannot_stand_in_for_a_ready_selection(self):
        def fake_rpc(_base, method, _params, timeout):
            if method == "get_torch_release_options":
                return {
                    "tag": TAG,
                    "status": "inconclusive",
                    "completeScan": False,
                    "combinations": [],
                }
            return {"status": "resolved", "preview": {"previewId": "old-token"}}

        with self.assertRaisesRegex(RuntimeError, "Torch selection failed"):
            request_install_selection("http://127.0.0.1:1", rpc_call=fake_rpc)

    def test_installed_resolution_counts_only_validated_persisted_artifacts(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "torch-versions" / TAG
            runtime.mkdir(parents=True)
            resolution = {
                "release": TAG.removeprefix("v"),
                "build": "cpu",
                "modalities": ["text", "image", "audio"],
                "omitted_modalities": {},
                "extras": [],
                "python": "3.14",
                "artifacts": [
                    {
                        "name": "torch",
                        "version": "2.14.0",
                        "url": "https://download.pytorch.org/whl/cpu/torch.whl",
                        "sha256": "a" * 64,
                    }
                ],
            }
            path = runtime / "resolution.json"
            path.write_text(json.dumps(resolution), encoding="utf-8")
            self.assertEqual(
                installed_resolution_evidence(root, "python3.14"),
                {"artifact_count": 1, "installed_build": "cpu", "omitted_packages": {}},
            )
            resolution["artifacts"][0]["sha256"] = "invalid"
            path.write_text(json.dumps(resolution), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "installed Torch resolution failed"):
                installed_resolution_evidence(root, "python3.14")
            # Extras, or a modality neither resolved nor omitted, are not the
            # general install this acceptance runs.
            resolution["artifacts"][0]["sha256"] = "a" * 64
            for change in (
                {"extras": ["nunchaku"]},
                {"modalities": ["text", "image"]},
                {"modalities": ["text", "image"], "omitted_modalities": {"audio": ""}},
            ):
                path.write_text(json.dumps({**resolution, **change}), encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, "installed Torch resolution failed"):
                    installed_resolution_evidence(root, "python3.14")
            path.write_text(
                json.dumps(
                    {
                        **resolution,
                        "modalities": ["text", "image"],
                        "omitted_modalities": {"audio": "no compatible wheel"},
                    }
                ),
                encoding="utf-8",
            )
            self.assertEqual(
                installed_resolution_evidence(root, "python3.14"),
                {"artifact_count": 1, "installed_build": "cpu", "omitted_packages": {}},
            )

    def test_install_failure_log_capture_is_bounded_to_launcher_logs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "launcher"
            logs = root / "launcher-data" / "logs"
            logs.mkdir(parents=True)
            log = logs / "install.log"
            log.write_text(
                "earlier\n" + "x" * 20000 + "\nInvalid wheel resolution: bad record\n",
                encoding="utf-8",
            )
            capture_install_failure_log(root, {"logPath": str(log)})
            retained = (root / "install-failure-tail.txt").read_bytes()
            self.assertLessEqual(len(retained), 16384)
            self.assertIn(b"Invalid wheel resolution: bad record", retained)
            outside = Path(directory) / "outside.log"
            outside.write_text("private", encoding="utf-8")
            capture_install_failure_log(root, {"logPath": str(outside)})
            self.assertEqual((root / "install-failure-tail.txt").read_bytes(), retained)


class VersionPreflightFixture(unittest.TestCase):
    @staticmethod
    def listing(tag: str = TAG) -> dict:
        return {"success": True, "versions": [{"tagName": tag}]}

    @staticmethod
    def limited(delay) -> dict:
        return {
            "success": False,
            "rate_limited": True,
            "retry_after_secs": delay,
            "error": "untrusted detail must not appear in diagnostics",
        }

    def run_preflight(self, responses: list) -> tuple[dict, list, list]:
        now = [0]
        sleeps = []
        calls = []
        state = {}
        responses = iter(responses)

        def fake_rpc(base, method, params, timeout):
            calls.append((base, method, params, timeout))
            return next(responses)

        def fake_sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds

        preflight_torch_release(
            "http://127.0.0.1:1",
            state,
            rpc_call=fake_rpc,
            clock=lambda: now[0],
            sleep=fake_sleep,
        )
        return state["version_preflight"], sleeps, calls

    def test_success_first_attempt(self) -> None:
        evidence, sleeps, calls = self.run_preflight([self.listing()])
        self.assertEqual(evidence["status"], "passed")
        self.assertEqual(evidence["elapsed_seconds"], 0)
        self.assertEqual(evidence["attempts"], [{"number": 1, "status": "requested_tag_found"}])
        self.assertEqual(sleeps, [])
        self.assertEqual(
            [(method, params) for _, method, params, _ in calls],
            [("get_available_versions", {"app_id": "torch", "force_refresh": False})],
        )

    def test_advertised_687_second_delay_is_used_in_full(self) -> None:
        evidence, sleeps, calls = self.run_preflight([self.limited(687), self.listing()])
        self.assertEqual(sleeps, [687])
        self.assertEqual(len(calls), 2)
        self.assertEqual(evidence["elapsed_seconds"], 687)
        self.assertEqual(evidence["status"], "passed")
        self.assertEqual(evidence["attempts"][0]["retry_after_secs"], 687)
        self.assertNotIn("untrusted detail", str(evidence))

    def test_advertised_1411_second_delay_is_used_in_full(self) -> None:
        evidence, sleeps, calls = self.run_preflight([self.limited(1411), self.listing()])
        self.assertEqual(sleeps, [1411])
        self.assertEqual(len(calls), 2)
        self.assertEqual(evidence["elapsed_seconds"], 1411)
        self.assertEqual(evidence["status"], "passed")
        self.assertEqual(evidence["attempts"][0]["retry_after_secs"], 1411)

    def test_invalid_delays_fail_without_sleep(self) -> None:
        for delay in (None, "687", True, -1):
            with self.subTest(delay=delay):
                with self.assertRaisesRegex(RuntimeError, "invalid_retry_delay"):
                    self.run_preflight([self.limited(delay)])

    def test_advertised_delay_at_or_above_total_budget_is_exhausted(self) -> None:
        for delay in (1800, 1801, 10**1000):
            with self.subTest(delay=delay):
                sleeps = []
                with self.assertRaisesRegex(RuntimeError, "time_budget_exhausted"):
                    preflight_torch_release(
                        "base",
                        {},
                        rpc_call=lambda *_args, **_kwargs: self.limited(delay),
                        clock=lambda: 0,
                        sleep=sleeps.append,
                    )
                self.assertEqual(sleeps, [])

    def test_delay_cannot_consume_remaining_budget(self) -> None:
        state = {}
        calls = []

        def fake_rpc(_base, method, _params, timeout):
            calls.append(method)
            return self.limited(900)

        with self.assertRaisesRegex(RuntimeError, "time_budget_exhausted"):
            preflight_torch_release(
                "base",
                state,
                rpc_call=fake_rpc,
                clock=lambda: 1000 if calls else 0,
                sleep=lambda _seconds: self.fail("must not sleep past budget"),
            )
        self.assertEqual(calls, ["get_available_versions"])
        self.assertEqual(state["version_preflight"]["elapsed_seconds"], 1000)

    def test_final_attempt_reports_exhausted_budget_before_attempt_limit(self) -> None:
        now = [0]
        sleeps = []
        delays = iter((1, 1, 1798))
        state = {}

        def fake_rpc(_base, _method, _params, timeout):
            return self.limited(next(delays))

        def fake_sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds

        with self.assertRaisesRegex(RuntimeError, "time_budget_exhausted"):
            preflight_torch_release(
                "base", state, rpc_call=fake_rpc, clock=lambda: now[0], sleep=fake_sleep
            )
        self.assertEqual(sleeps, [1, 1])
        self.assertEqual(state["version_preflight"]["elapsed_seconds"], 2)
        self.assertEqual(len(state["version_preflight"]["attempts"]), 3)

    def test_rpc_timeout_does_not_exceed_subsecond_remaining_budget(self) -> None:
        clock_calls = [0]
        timeouts = []

        def fake_clock():
            return clock_calls.pop(0) if clock_calls else 1799.75

        def fake_rpc(_base, _method, _params, timeout):
            timeouts.append(timeout)
            return self.listing()

        evidence = {}
        preflight_torch_release("base", evidence, rpc_call=fake_rpc, clock=fake_clock)
        self.assertEqual(timeouts, [0.25])
        self.assertEqual(evidence["version_preflight"]["status"], "passed")

    def test_malformed_listing_and_conflicting_success_fail(self) -> None:
        for response, expected in (
            ({"success": True, "versions": "not a list"}, "malformed_listing"),
            ({"success": True, "versions": [{"tag_name": TAG}]}, "malformed_listing"),
            ({"success": True, "versions": [], "rate_limited": True}, "unexpected_outcome"),
        ):
            with self.subTest(expected=expected):
                with self.assertRaisesRegex(RuntimeError, expected):
                    self.run_preflight([response])

    def test_attempts_exhausted_without_final_sleep(self) -> None:
        now = [0]
        sleeps = []
        state = {}

        def fake_rpc(_base, _method, _params, timeout):
            return self.limited(1)

        def fake_sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds

        with self.assertRaisesRegex(RuntimeError, "attempts_exhausted"):
            preflight_torch_release(
                "base", state, rpc_call=fake_rpc, clock=lambda: now[0], sleep=fake_sleep
            )
        self.assertEqual(sleeps, [1, 1])
        self.assertEqual(state["version_preflight"]["elapsed_seconds"], 2)
        self.assertEqual(len(state["version_preflight"]["attempts"]), 3)

    def test_generic_failure_and_missing_tag_stop_before_options_or_install(self) -> None:
        for response, expected in (
            ({"success": False, "error": "private failure"}, "unexpected_outcome"),
            (self.listing("v2.14.0-rc1"), "requested_tag_missing"),
            (self.limited(None), "invalid_retry_delay"),
        ):
            with self.subTest(expected=expected):
                calls = []

                def fake_rpc(_base, method, _params=None, timeout=120):
                    calls.append(method)
                    return response

                with patch.object(sys.modules[__name__], "rpc", side_effect=fake_rpc):
                    with self.assertRaisesRegex(RuntimeError, expected) as failure:
                        exercise("base", Path("unused"), {"install_succeeded": False})
                self.assertEqual(calls, ["get_available_versions"])
                self.assertNotIn("private failure", str(failure.exception))


class EvidenceCollectionFixture(unittest.TestCase):
    def test_copies_only_selected_install_reports_and_log(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "launcher"
            output = Path(temporary) / "evidence"
            runtime = root / "torch-versions" / TAG
            runtime.mkdir(parents=True)
            (runtime / "runtime.json").write_text("fixture runtime", encoding="utf-8")
            (root / "rpc.log").write_text("backend log", encoding="utf-8")
            (root / "rpc-restart.log").write_text("restart log", encoding="utf-8")
            for name in INSTALL_REPORTS:
                if name != "runtime.json":
                    (runtime / name).write_text(name, encoding="utf-8")
            (runtime / "wheel.whl").write_text("excluded", encoding="utf-8")
            (runtime / "venv").mkdir()
            result = {"success": True, "cpython_version": "3.14.0"}
            collect_evidence(root, output, result, install_succeeded=True)
            # Pumas downloads CPython at run time and does not redistribute it,
            # so acceptance collects no CPython license evidence.
            self.assertEqual(
                {item.name for item in output.iterdir()},
                {
                    "initial-backend-session.txt",
                    "restart-backend-session.txt",
                    "acceptance.json",
                    *INSTALL_REPORTS,
                },
            )
            self.assertEqual(
                json.loads((output / "acceptance.json").read_text(encoding="utf-8")), result
            )
            self.assertEqual(
                (output / "initial-backend-session.txt").read_text(encoding="utf-8"), "backend log"
            )
            self.assertEqual(
                (output / "restart-backend-session.txt").read_text(encoding="utf-8"), "restart log"
            )

    def test_failure_retains_log_without_install_reports(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "launcher"
            output = Path(temporary) / "evidence"
            runtime = root / "torch-versions" / TAG
            runtime.mkdir(parents=True)
            (root / "rpc.log").write_text("failure log", encoding="utf-8")
            (root / "rpc-restart.log").write_text("restart failure", encoding="utf-8")
            (root / "restart-cpu-operation-failure.json").write_text(
                '{"failure_type":"CalledProcessError"}', encoding="utf-8"
            )
            (runtime / "runtime.json").write_text("partial", encoding="utf-8")
            collect_evidence(root, output, {"success": False}, install_succeeded=False)
            self.assertEqual(
                {item.name for item in output.iterdir()},
                {
                    "initial-backend-session.txt",
                    "restart-backend-session.txt",
                    "restart-cpu-operation-failure.json",
                    "acceptance.json",
                },
            )
            self.assertEqual(
                json.loads(
                    (output / "restart-cpu-operation-failure.json").read_text(encoding="utf-8")
                )["failure_type"],
                "CalledProcessError",
            )

    def test_existing_destination_is_not_modified(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "launcher"
            output = Path(temporary) / "evidence"
            root.mkdir()
            output.mkdir()
            sentinel = output / "acceptance.json"
            sentinel.write_text("previous run", encoding="utf-8")
            with self.assertRaises(FileExistsError):
                collect_evidence(root, output, {"success": False}, install_succeeded=False)
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "previous run")


class LauncherRootFinalizationFixture(unittest.TestCase):
    def test_removes_root_only_after_safe_completion(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            parent = Path(temporary)
            for label, cleanup_safe in (("success", True), ("failure", False), ("forced", False)):
                root = parent / label
                root.mkdir()
                (root / "rpc.log").write_text(label, encoding="utf-8")
                finalize_launcher_root(root, cleanup_safe=cleanup_safe)
                self.assertEqual(root.exists(), not cleanup_safe, label)


class RestartAcceptanceFixture(unittest.TestCase):
    @unittest.skipIf(os.name == "nt", "POSIX process group fixture")
    def test_permission_denied_rechecks_group_liveness(self) -> None:
        observations = iter((True, False))
        signals = []

        def denied(group, requested_signal):
            signals.append((group, requested_signal))
            raise PermissionError(errno.EPERM, "denied")

        self.assertFalse(
            signal_posix_group_once(42, observe=lambda _group: next(observations), send=denied)
        )
        self.assertEqual(signals, [(42, signal.SIGKILL)])

        observations = iter((True, True))
        with self.assertRaises(PermissionError):
            signal_posix_group_once(42, observe=lambda _group: next(observations), send=denied)

    @unittest.skipIf(os.name == "nt", "POSIX process group fixture")
    def test_bounded_runner_does_not_signal_drained_group(self) -> None:
        with patch.object(os, "killpg", side_effect=PermissionError(errno.EPERM, "denied")) as kill:
            result = run_bounded_posix_subprocess(
                [sys.executable, "-c", "pass"],
                cwd=Path.cwd(),
                env=os.environ.copy(),
                timeout=5,
            )
        self.assertEqual(result.returncode, 0)
        kill.assert_not_called()

    @unittest.skipIf(os.name == "nt", "POSIX process group fixture")
    def test_cleanup_reaps_leader_and_descendant_after_observer_failure(self) -> None:
        real_observe = posix_group_has_live_members
        observations = 0

        def fail_once(group):
            nonlocal observations
            observations += 1
            if observations == 1:
                raise RuntimeError("group observation failed")
            return real_observe(group)

        with patch.object(
            sys.modules[__name__],
            "posix_group_has_live_members",
            side_effect=fail_once,
        ):
            group = self.assert_failed_posix_cleanup(RuntimeError, "group observation failed")
        self.assertFalse(posix_group_has_live_members(group))

    @unittest.skipIf(os.name == "nt", "POSIX process group fixture")
    def test_cleanup_reaps_leader_and_descendant_after_live_eperm(self) -> None:
        real_killpg = os.killpg
        signals = []

        def deny_once(group, requested_signal):
            signals.append((group, requested_signal))
            if len(signals) == 1:
                raise PermissionError(errno.EPERM, "denied")
            return real_killpg(group, requested_signal)

        with patch.object(os, "killpg", side_effect=deny_once):
            group = self.assert_failed_posix_cleanup(PermissionError, "denied")
        self.assertGreaterEqual(len(signals), 2)
        self.assertLess(len(signals), 100)
        self.assertFalse(posix_group_has_live_members(group))

    @unittest.skipIf(os.name == "nt", "POSIX process group fixture")
    def test_persistent_group_eperm_retains_custody_until_explicit_drain(self) -> None:
        real_killpg = os.killpg
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            leader_path = root / "leader.pid"
            marker = root / "descendant-escaped"
            descendant = (
                "import pathlib,sys,time; time.sleep(2); "
                "pathlib.Path(sys.argv[1]).write_text('escaped')"
            )
            parent = (
                "import os,pathlib,subprocess,sys,time; "
                "pathlib.Path(sys.argv[2]).write_text(str(os.getpid())); "
                "subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[3]],"
                "stdout=sys.stdout,stderr=sys.stderr); time.sleep(10)"
            )
            retained = None
            try:
                with patch.object(os, "killpg", side_effect=PermissionError(errno.EPERM, "denied")):
                    with self.assertRaises(PermissionError):
                        run_bounded_posix_subprocess(
                            [
                                sys.executable,
                                "-c",
                                parent,
                                descendant,
                                str(leader_path),
                                str(marker),
                            ],
                            cwd=root,
                            env=os.environ.copy(),
                            timeout=0.25,
                        )
                group = int(leader_path.read_text(encoding="utf-8"))
                retained = next(child for child in UN_DRAINED_POSIX_CHILDREN if child.pid == group)
                self.assertIsNone(retained.returncode, "leader was reaped before group drain")
                self.assertTrue(posix_group_has_live_members(group))
            finally:
                if retained is not None:
                    deadline = time.monotonic() + 5
                    while posix_group_has_live_members(retained.pid):
                        real_killpg(retained.pid, signal.SIGKILL)
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(0.02)
                    retained.wait()
                    UN_DRAINED_POSIX_CHILDREN.remove(retained)
            self.assertFalse(posix_group_has_live_members(group))
            time.sleep(2.2)
            self.assertFalse(marker.exists())

    def assert_failed_posix_cleanup(self, failure_type: type[Exception], message: str) -> int:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            leader_path = root / "leader.pid"
            descendant_marker = root / "descendant-escaped"
            descendant = (
                "import pathlib,sys,time; time.sleep(1); "
                "pathlib.Path(sys.argv[1]).write_text('escaped')"
            )
            parent = (
                "import os,pathlib,subprocess,sys,time; "
                "pathlib.Path(sys.argv[2]).write_text(str(os.getpid())); "
                "subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[3]],"
                "stdout=sys.stdout,stderr=sys.stderr); "
                "os.write(1,b'partial-out'); time.sleep(10)"
            )
            with self.assertRaises(failure_type) as raised:
                run_bounded_posix_subprocess(
                    [
                        sys.executable,
                        "-c",
                        parent,
                        descendant,
                        str(leader_path),
                        str(descendant_marker),
                    ],
                    cwd=root,
                    env=os.environ.copy(),
                    timeout=0.25,
                )
            self.assertIn(message, str(raised.exception))
            leader = int(leader_path.read_text(encoding="utf-8"))
            with self.assertRaises(ProcessLookupError):
                os.kill(leader, 0)
            time.sleep(1.2)
            self.assertFalse(descendant_marker.exists())
            return leader

    def test_session_preserves_original_failure_when_stop_fails(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            log_path = root / "rpc-restart.log"
            with (
                patch.object(subprocess, "Popen"),
                patch.object(
                    sys.modules[__name__],
                    "wait_for_backend",
                    side_effect=ValueError("startup failed"),
                ),
                patch.object(
                    sys.modules[__name__], "stop_backend", side_effect=RuntimeError("stop failed")
                ),
            ):
                with self.assertRaisesRegex(ValueError, "startup failed") as raised:
                    run_backend_session(Path("/binary"), root, log_path, lambda _: None)
            self.assertIn("stop failed", raised.exception.__notes__[0])
            self.assertTrue(log_path.is_file())

    def test_restart_checks_persisted_identity_and_repeats_runtime_trial(self) -> None:
        first = {
            "python": "python3.14",
            "cpython_version": "3.14.7",
            "provider": "uv",
            "provider_version": "0.8.1",
            "provider_archive_sha256": "a" * 64,
            "target": "x86_64-unknown-linux-gnu",
            "distribution_implementation": "CPython",
            "distribution_catalog_key": "cpython-3.14.7-linux-x86_64-gnu",
            "distribution_source_url": self.source_url(),
            "executable_path": "/launcher/launcher-data/managed-python/python/one/python3.14",
            "executable_sha256": "c" * 64,
        }
        calls = []

        def fake_rpc(_base, method, params=None, timeout=120):
            calls.append((method, params))
            if method == "get_active_version":
                return {"success": True, "version": TAG}
            if method == "get_runtime_profiles_snapshot":
                return {
                    "success": True,
                    "snapshot": {
                        "profiles": [
                            {
                                "profile_id": PROFILE_ID,
                                "provider": "torch",
                                "provider_mode": "torch_serve",
                                "management_mode": "managed",
                                "enabled": True,
                                "device": {"mode": "cpu"},
                            }
                        ]
                    },
                }
            if method == "get_torch_runtime_probe":
                return {
                    "status": "passed",
                    "core_status": "passed",
                    "stale": False,
                    "capabilities": {
                        "torch_import": {"status": "passed", "version": "2.14.0+cpu"},
                        "cpu_tensor": {"status": "passed"},
                        "sidecar_app": {"status": "passed"},
                    },
                }
            if method == "trial_torch_runtime":
                return {
                    "success": True,
                    "startupStatus": "passed",
                    "healthStatus": "passed",
                    "protocol": 3,
                    "startedByTrial": True,
                    "generation": "2",
                }
            if method == "stop_runtime_profile_if_generation":
                return {"success": True, "stopped": True}
            self.fail(method)

        with (
            patch.object(sys.modules[__name__], "rpc", side_effect=fake_rpc),
            patch.object(
                sys.modules[__name__],
                "run_restart_cpu_operation",
                side_effect=lambda _root: (
                    calls.append(("cpu_operation", None))
                    or {"version": "2.14.0+cpu", "device": "cpu", "result": 14}
                ),
            ) as cpu_operation,
            patch.object(
                sys.modules[__name__],
                "managed_python_evidence",
                return_value={
                    key: first[key]
                    for key in (
                        "cpython_version",
                        "provider",
                        "provider_version",
                        "provider_archive_sha256",
                        "target",
                        "distribution_implementation",
                        "distribution_catalog_key",
                        "distribution_source_url",
                        "executable_path",
                        "executable_sha256",
                    )
                },
            ) as evidence,
        ):
            restart = exercise_restart("http://second", Path("/launcher"), first)
        evidence.assert_called_once_with(Path("/launcher"), "python3.14")
        cpu_operation.assert_called_once_with(Path("/launcher"))
        self.assertEqual(restart["active_version"], TAG)
        self.assertEqual(restart["profile_id"], PROFILE_ID)
        self.assertEqual(restart["sidecar_generation"], "2")
        self.assertEqual(restart["interpreter"], "persisted")
        self.assertEqual(
            restart["cpu_operation"], {"version": "2.14.0+cpu", "device": "cpu", "result": 14}
        )
        self.assertEqual(
            [method for method, _ in calls],
            [
                "get_active_version",
                "get_runtime_profiles_snapshot",
                "cpu_operation",
                "get_torch_runtime_probe",
                "trial_torch_runtime",
                "stop_runtime_profile_if_generation",
            ],
        )

    def test_fresh_cpu_operation_uses_isolated_persisted_venv(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = (
                root / "torch-versions" / TAG / "venv" / "Scripts" / "python.exe"
                if os.name == "nt"
                else root / "torch-versions" / TAG / "venv" / "bin" / "python"
            )
            executable.parent.mkdir(parents=True)
            executable.touch()
            response = subprocess.CompletedProcess(
                args=[],
                returncode=0,
                stdout='{"version":"2.14.0+cpu","device":"cpu","result":14}',
                stderr="",
            )
            with patch.object(
                sys.modules[__name__], "run_bounded_subprocess", return_value=response
            ) as run:
                proof = run_restart_cpu_operation(root)
            self.assertEqual(proof, {"version": "2.14.0+cpu", "device": "cpu", "result": 14})
            args, kwargs = run.call_args
            self.assertEqual(args[0][:2], [str(executable), "-I"])
            self.assertEqual(kwargs["cwd"], root)
            self.assertEqual(kwargs["env"], backend_environment(root))
            self.assertLessEqual(kwargs["timeout"], 60)

    def test_fresh_cpu_operation_rejects_wrong_result(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = (
                root / "torch-versions" / TAG / "venv" / "Scripts" / "python.exe"
                if os.name == "nt"
                else root / "torch-versions" / TAG / "venv" / "bin" / "python"
            )
            executable.parent.mkdir(parents=True)
            executable.touch()
            for output in (
                {"version": "2.13.0", "device": "cpu", "result": 14},
                {"version": "2.14.0+cpu", "device": "cuda:0", "result": 14},
                {"version": "2.14.0+cpu", "device": "cpu", "result": 13},
            ):
                with (
                    self.subTest(output=output),
                    patch.object(
                        sys.modules[__name__],
                        "run_bounded_subprocess",
                        return_value=subprocess.CompletedProcess(
                            args=[], returncode=0, stdout=json.dumps(output), stderr=""
                        ),
                    ),
                ):
                    with self.assertRaisesRegex(RuntimeError, "fresh CPU tensor operation"):
                        run_restart_cpu_operation(root)
                    report = json.loads(
                        (root / "restart-cpu-operation-failure.json").read_text(encoding="utf-8")
                    )
                    self.assertEqual(report["failure_type"], "RuntimeError")
                    self.assertEqual(json.loads(report["stdout_tail"]), output)

    def test_fresh_cpu_operation_retains_bounded_subprocess_failure(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = (
                root / "torch-versions" / TAG / "venv" / "Scripts" / "python.exe"
                if os.name == "nt"
                else root / "torch-versions" / TAG / "venv" / "bin" / "python"
            )
            executable.parent.mkdir(parents=True)
            executable.touch()
            failure = subprocess.CalledProcessError(
                1,
                [str(executable)],
                output=b"x" * 5000 + b"stdout-end",
                stderr=b"y" * 5000 + b"ImportError: missing DLL",
            )
            with patch.object(sys.modules[__name__], "run_bounded_subprocess", side_effect=failure):
                with self.assertRaises(subprocess.CalledProcessError) as raised:
                    run_restart_cpu_operation(root)
            report = json.loads(
                (root / "restart-cpu-operation-failure.json").read_text(encoding="utf-8")
            )
            self.assertEqual(report["failure_type"], "CalledProcessError")
            self.assertEqual(report["returncode"], 1)
            self.assertLessEqual(len(report["stdout_tail"]), 2048)
            self.assertLessEqual(len(report["stderr_tail"]), 2048)
            self.assertTrue(report["stdout_tail"].endswith("stdout-end"))
            self.assertTrue(report["stderr_tail"].endswith("ImportError: missing DLL"))
            self.assertIn("restart-cpu-operation-failure.json", raised.exception.__notes__[0])

    def test_fresh_cpu_operation_retains_timeout_output(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = (
                root / "torch-versions" / TAG / "venv" / "Scripts" / "python.exe"
                if os.name == "nt"
                else root / "torch-versions" / TAG / "venv" / "bin" / "python"
            )
            executable.parent.mkdir(parents=True)
            executable.touch()
            failure = subprocess.TimeoutExpired(
                [str(executable)], 60, output=b"partial stdout", stderr=b"partial stderr"
            )
            with patch.object(sys.modules[__name__], "run_bounded_subprocess", side_effect=failure):
                with self.assertRaises(subprocess.TimeoutExpired):
                    run_restart_cpu_operation(root)
            report = json.loads(
                (root / "restart-cpu-operation-failure.json").read_text(encoding="utf-8")
            )
            self.assertEqual(report["failure_type"], "TimeoutExpired")
            self.assertEqual(report["timeout_seconds"], 60)
            self.assertEqual(report["stdout_tail"], "partial stdout")
            self.assertEqual(report["stderr_tail"], "partial stderr")

    def test_bounded_runner_drains_large_output_and_preserves_tails(self) -> None:
        command = [
            sys.executable,
            "-c",
            "import os; os.write(1,b'a'*131072+b'STDOUT_END'); "
            "os.write(2,b'b'*131072+b'STDERR_END')",
        ]
        result = run_bounded_subprocess(command, cwd=Path.cwd(), env=os.environ.copy(), timeout=5)
        self.assertIsInstance(result, subprocess.CompletedProcess)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(len(result.stdout), 2048)
        self.assertEqual(len(result.stderr), 2048)
        self.assertTrue(result.stdout.endswith(b"STDOUT_END"))
        self.assertTrue(result.stderr.endswith(b"STDERR_END"))

        with self.assertRaises(subprocess.CalledProcessError) as raised:
            run_bounded_subprocess(
                [sys.executable, "-c", "import os,sys; os.write(2,b'failure'); sys.exit(7)"],
                cwd=Path.cwd(),
                env=os.environ.copy(),
                timeout=5,
            )
        self.assertEqual(raised.exception.returncode, 7)
        self.assertEqual(raised.exception.stderr, b"failure")

    def test_bounded_runner_kills_and_reaps_on_timeout(self) -> None:
        start = time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired) as raised:
            run_bounded_subprocess(
                [
                    sys.executable,
                    "-c",
                    "import os,time; os.write(1,b'partial stdout'); "
                    "os.write(2,b'partial stderr'); time.sleep(10)",
                ],
                cwd=Path.cwd(),
                env=os.environ.copy(),
                timeout=0.25,
            )
        self.assertLess(time.monotonic() - start, 3)
        self.assertEqual(raised.exception.stdout, b"partial stdout")
        self.assertEqual(raised.exception.stderr, b"partial stderr")

    def test_bounded_runner_owns_descendant_with_inherited_pipes(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / "escaped-child.txt"
            descendant = (
                "import pathlib,sys,time; time.sleep(1); "
                "pathlib.Path(sys.argv[1]).write_text('escaped')"
            )
            parent = (
                "import os,subprocess,sys; "
                "subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[2]],"
                "stdout=sys.stdout,stderr=sys.stderr); "
                "os.write(1,b'parent-tail'); os.write(2,b'parent-error')"
            )
            before = {thread.ident for thread in threading.enumerate()}
            result = run_bounded_subprocess(
                [sys.executable, "-c", parent, descendant, str(marker)],
                cwd=Path(temporary),
                env=os.environ.copy(),
                timeout=3,
            )
            self.assertEqual(result.stdout, b"parent-tail")
            self.assertEqual(result.stderr, b"parent-error")
            self.assertEqual({thread.ident for thread in threading.enumerate()} - before, set())
            time.sleep(1.2)
            self.assertFalse(marker.exists(), "descendant outlived bounded subprocess")

    def test_bounded_runner_timeout_kills_descendant_and_retains_partial_output(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / "timed-out-child.txt"
            descendant = (
                "import pathlib,sys,time; time.sleep(1); "
                "pathlib.Path(sys.argv[1]).write_text('escaped')"
            )
            parent = (
                "import os,subprocess,sys,time; "
                "subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[2]],"
                "stdout=sys.stdout,stderr=sys.stderr); "
                "os.write(1,b'partial-out'); os.write(2,b'partial-err'); time.sleep(10)"
            )
            before = {thread.ident for thread in threading.enumerate()}
            with self.assertRaises(subprocess.TimeoutExpired) as raised:
                run_bounded_subprocess(
                    [sys.executable, "-c", parent, descendant, str(marker)],
                    cwd=Path(temporary),
                    env=os.environ.copy(),
                    timeout=0.25,
                )
            self.assertEqual(raised.exception.stdout, b"partial-out")
            self.assertEqual(raised.exception.stderr, b"partial-err")
            self.assertEqual({thread.ident for thread in threading.enumerate()} - before, set())
            time.sleep(1.2)
            self.assertFalse(marker.exists(), "timed-out descendant outlived bounded subprocess")

    @unittest.skipIf(os.name == "nt", "POSIX detached process group fixture")
    def test_bounded_runner_returns_promptly_when_descendant_escapes_group(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            pid_path = Path(temporary) / "detached.pid"
            completion_path = Path(temporary) / "detached-completed"
            descendant = (
                "import pathlib,sys,time; time.sleep(2); "
                "pathlib.Path(sys.argv[1]).write_text('completed')"
            )
            parent = (
                "import os,pathlib,subprocess,sys,time; "
                "child=subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[3]],"
                "stdout=sys.stdout,stderr=sys.stderr,start_new_session=True); "
                "pathlib.Path(sys.argv[2]).write_text(str(child.pid)); "
                "os.write(1,b'parent-tail'); os.write(2,b'parent-error'); time.sleep(10)"
            )
            before = {thread.ident for thread in threading.enumerate()}
            start = time.monotonic()
            try:
                with self.assertRaises(subprocess.TimeoutExpired) as raised:
                    run_bounded_subprocess(
                        [
                            sys.executable,
                            "-c",
                            parent,
                            descendant,
                            str(pid_path),
                            str(completion_path),
                        ],
                        cwd=Path(temporary),
                        env=os.environ.copy(),
                        timeout=0.25,
                    )
                self.assertLess(time.monotonic() - start, 1.5)
                self.assertIn(b"parent-tail", raised.exception.stdout)
                self.assertIn(b"parent-error", raised.exception.stderr)
                self.assertEqual({thread.ident for thread in threading.enumerate()} - before, set())
                self.assertTrue(
                    posix_group_has_live_members(int(pid_path.read_text(encoding="utf-8")))
                )
                self.assertFalse(completion_path.exists())
            finally:
                if pid_path.exists():
                    deadline = time.monotonic() + 5
                    while not completion_path.exists() and time.monotonic() < deadline:
                        time.sleep(0.05)
                    self.assertTrue(completion_path.exists(), "detached descendant did not exit")
                    detached_group = int(pid_path.read_text(encoding="utf-8"))
                    while (
                        posix_group_has_live_members(detached_group) and time.monotonic() < deadline
                    ):
                        time.sleep(0.05)
                    self.assertFalse(posix_group_has_live_members(detached_group))

    def test_bounded_runner_cleans_up_if_reader_thread_cannot_start(self) -> None:
        spawned = []
        real_popen = subprocess.Popen
        real_start = threading.Thread.start
        starts = 0

        def track_process(*args, **kwargs):
            kwargs["creationflags"] = 0
            kwargs["start_new_session"] = os.name != "nt"
            process = real_popen(*args, **kwargs)
            spawned.append(process)
            return process

        def fail_second_start(reader):
            nonlocal starts
            starts += 1
            if starts == 2:
                raise RuntimeError("reader start failed")
            return real_start(reader)

        class FakeJob:
            def admit_and_resume(self, _process):
                pass

            def close(self):
                if spawned and spawned[0].poll() is None:
                    spawned[0].kill()

        with (
            patch.object(sys.modules[__name__], "native_windows", return_value=True),
            patch.object(sys.modules[__name__], "windows_kill_job", return_value=FakeJob()),
            patch.object(subprocess, "Popen", side_effect=track_process),
            patch.object(threading.Thread, "start", fail_second_start),
        ):
            with self.assertRaisesRegex(RuntimeError, "reader start failed"):
                run_bounded_subprocess(
                    [sys.executable, "-c", "import time; time.sleep(10)"],
                    cwd=Path.cwd(),
                    env=os.environ.copy(),
                    timeout=5,
                )
        self.assertEqual(len(spawned), 1)
        self.assertIsNotNone(spawned[0].poll())
        self.assertTrue(spawned[0].stdout.closed)
        self.assertTrue(spawned[0].stderr.closed)

    def test_windows_admission_precedes_resume_and_reader_start(self) -> None:
        events = []

        class FakeProcess:
            pid = 123
            returncode = 0

            def __init__(self):
                self.stdout = io.BytesIO(b"output")
                self.stderr = io.BytesIO(b"")

            def wait(self, timeout=None):
                events.append("wait")
                return 0

            def poll(self):
                return 0

        class FakeJob:
            def admit_and_resume(self, _process):
                events.append("admit_resume")

            def close(self):
                events.append("job_close")

        def fake_job():
            events.append("job_create")
            return FakeJob()

        def fake_spawn(*_args, **kwargs):
            events.append("spawn")
            self.assertEqual(kwargs["creationflags"], 0x4)
            self.assertFalse(kwargs["start_new_session"])
            return FakeProcess()

        with (
            patch.object(sys.modules[__name__], "native_windows", return_value=True),
            patch.object(sys.modules[__name__], "windows_kill_job", side_effect=fake_job),
            patch.object(subprocess, "Popen", side_effect=fake_spawn),
        ):
            result = run_bounded_subprocess(["fake-python"], cwd=Path.cwd(), env={}, timeout=1)
        self.assertEqual(result.stdout, b"output")
        self.assertEqual(events[:4], ["job_create", "spawn", "admit_resume", "wait"])
        self.assertIn("job_close", events[4:])

    def test_windows_admission_failure_reaps_suspended_child(self) -> None:
        events = []

        class FakeProcess:
            pid = 123

            def __init__(self):
                self.returncode = None
                self.stdout = io.BytesIO()
                self.stderr = io.BytesIO()

            def poll(self):
                return self.returncode

            def kill(self):
                events.append("kill")
                self.returncode = -9

            def wait(self, timeout=None):
                events.append("reap")
                return self.returncode

        class FakeJob:
            def admit_and_resume(self, _process):
                events.append("admit")
                raise RuntimeError("admission failed")

            def close(self):
                events.append("job_close")

        process = FakeProcess()
        with (
            patch.object(sys.modules[__name__], "native_windows", return_value=True),
            patch.object(sys.modules[__name__], "windows_kill_job", return_value=FakeJob()),
            patch.object(subprocess, "Popen", return_value=process),
        ):
            with self.assertRaisesRegex(RuntimeError, "admission failed"):
                run_bounded_subprocess(["fake-python"], cwd=Path.cwd(), env={}, timeout=1)
        self.assertEqual(events, ["admit", "job_close", "kill", "reap"])
        self.assertTrue(process.stdout.closed)
        self.assertTrue(process.stderr.closed)

    def test_failed_fresh_cpu_operation_prevents_probe_and_trial(self) -> None:
        first = {
            "python": "python3.14",
            "cpython_version": "3.14.7",
            "provider": "uv",
            "provider_version": "0.8.1",
            "provider_archive_sha256": "a" * 64,
            "target": "x86_64-unknown-linux-gnu",
            "distribution_implementation": "CPython",
            "distribution_catalog_key": "cpython-3.14.7-linux-x86_64-gnu",
            "distribution_source_url": self.source_url(),
            "executable_path": "/launcher/launcher-data/managed-python/python/one/python3.14",
            "executable_sha256": "c" * 64,
        }
        responses = {
            "get_active_version": {"success": True, "version": TAG},
            "get_runtime_profiles_snapshot": {
                "success": True,
                "snapshot": {
                    "profiles": [
                        {
                            "profile_id": PROFILE_ID,
                            "provider": "torch",
                            "provider_mode": "torch_serve",
                            "management_mode": "managed",
                            "enabled": True,
                            "device": {"mode": "cpu"},
                        }
                    ]
                },
            },
        }
        with (
            patch.object(
                sys.modules[__name__],
                "rpc",
                side_effect=lambda _, method, *args, **kwargs: responses[method],
            ) as rpc_mock,
            patch.object(
                sys.modules[__name__],
                "managed_python_evidence",
                return_value={key: value for key, value in first.items() if key != "python"},
            ),
            patch.object(
                sys.modules[__name__],
                "run_restart_cpu_operation",
                side_effect=RuntimeError("fresh CPU tensor operation failed"),
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "fresh CPU tensor operation"):
                exercise_restart("http://second", Path("/launcher"), first)
        self.assertEqual(rpc_mock.call_count, 2)

    def test_restart_rejects_interpreter_drift_before_runtime_trial(self) -> None:
        first = {
            "python": "python3.14",
            "cpython_version": "3.14.7",
            "provider": "uv",
            "provider_version": "0.8.1",
            "provider_archive_sha256": "a" * 64,
            "target": "x86_64-unknown-linux-gnu",
            "distribution_implementation": "CPython",
            "distribution_catalog_key": "cpython-3.14.7-linux-x86_64-gnu",
            "distribution_source_url": self.source_url(),
            "executable_path": "/launcher/launcher-data/managed-python/python/one/python3.14",
            "executable_sha256": "c" * 64,
        }
        responses = {
            "get_active_version": {"success": True, "version": TAG},
            "get_runtime_profiles_snapshot": {
                "success": True,
                "snapshot": {
                    "profiles": [
                        {
                            "profile_id": PROFILE_ID,
                            "provider": "torch",
                            "provider_mode": "torch_serve",
                            "management_mode": "managed",
                            "enabled": True,
                            "device": {"mode": "cpu"},
                        }
                    ]
                },
            },
        }
        changes = {
            "provider_archive_sha256": "b" * 64,
            "executable_sha256": "d" * 64,
            "executable_path": "/launcher/launcher-data/managed-python/python/two/python3.14",
            "distribution_source_url": self.source_url().replace("20260901", "20260902"),
            "distribution_catalog_key": "cpython-3.14.7-linux-aarch64-gnu",
        }
        for key, changed in changes.items():
            with (
                self.subTest(key=key),
                patch.object(
                    sys.modules[__name__],
                    "rpc",
                    side_effect=lambda _, method, *args, **kwargs: responses[method],
                ) as rpc_mock,
                patch.object(
                    sys.modules[__name__],
                    "managed_python_evidence",
                    return_value={
                        **{key: value for key, value in first.items() if key != "python"},
                        key: changed,
                    },
                ),
            ):
                with self.assertRaisesRegex(RuntimeError, "persisted managed Python identity"):
                    exercise_restart("http://second", Path("/launcher"), first)
                self.assertEqual(rpc_mock.call_count, 2)

    @staticmethod
    def source_url() -> str:
        return (
            "https://releases.astral.sh/github/python-build-standalone/releases/download/"
            "20260901/cpython-3.14.7%2B20260901-x86_64-unknown-linux-gnu-"
            "install_only_stripped.tar.gz"
        )


INSTALL_REPORTS = (
    "runtime.json",
    "resolution.json",
    "pip-resolution.json",
    "probe-results.json",
)


def collect_evidence(root: Path, output: Path, result: dict, *, install_succeeded: bool) -> None:
    output.mkdir(parents=True, exist_ok=False)
    for source_name, evidence_name in (
        ("rpc.log", "initial-backend-session.txt"),
        ("rpc-restart.log", "restart-backend-session.txt"),
        ("rpc-repair.log", "repair-backend-session.txt"),
    ):
        log = root / source_name
        if log.is_file():
            shutil.copyfile(log, output / evidence_name)
    cpu_failure = root / "restart-cpu-operation-failure.json"
    if cpu_failure.is_file():
        shutil.copyfile(cpu_failure, output / cpu_failure.name)
    native_tests = root / "native-sidecar-tests.txt"
    if native_tests.is_file():
        shutil.copyfile(native_tests, output / native_tests.name)
    install_failure = root / "install-failure-tail.txt"
    if install_failure.is_file():
        shutil.copyfile(install_failure, output / install_failure.name)
    if install_succeeded:
        runtime = root / "torch-versions" / TAG
        for name in INSTALL_REPORTS:
            report = runtime / name
            if report.is_file():
                shutil.copyfile(report, output / name)
    (output / "acceptance.json").write_text(
        json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def finalize_launcher_root(root: Path, *, cleanup_safe: bool) -> None:
    if cleanup_safe:
        shutil.rmtree(root)


def capture_install_failure_log(root: Path, progress: dict) -> None:
    """Retain a bounded tail only from the launcher's own installation logs."""
    raw_path = progress.get("logPath")
    if not isinstance(raw_path, str):
        return
    try:
        candidate = Path(raw_path).resolve(strict=True)
        logs = (root / "launcher-data" / "logs").resolve(strict=True)
        if not candidate.is_file() or not path_is_within(candidate, logs, windows=native_windows()):
            return
        with candidate.open("rb") as log:
            log.seek(max(0, candidate.stat().st_size - 16384))
            (root / "install-failure-tail.txt").write_bytes(log.read(16384))
    except OSError:
        pass


def wait_for_install(base: str, root: Path, deadline_seconds: int = 2700) -> dict:
    deadline = time.monotonic() + deadline_seconds
    last = None
    while time.monotonic() < deadline:
        progress = rpc(base, "get_installation_progress", {"appId": "torch"})
        if isinstance(progress, dict):
            last = progress
            require(progress.get("tag") == TAG, "installation tag", progress)
            if progress.get("success") is False or progress.get("error"):
                capture_install_failure_log(root, progress)
                raise RuntimeError(f"Torch installation failed: {json.dumps(progress)[:1200]}")
            if progress.get("success") is True and progress.get("completedAt"):
                return progress
        time.sleep(2)
    raise RuntimeError(f"Torch installation timed out: {json.dumps(last)[:1200]}")


def managed_python_evidence(root: Path, expected_python: str | None) -> dict:
    recipe_path = root / "torch-versions" / TAG / "runtime.json"
    with recipe_path.open(encoding="utf-8") as recipe_file:
        recipe = json.load(recipe_file)
    managed = recipe.get("managed_python", {})
    provider = managed.get("provider", {})
    distribution = managed.get("distribution", {})
    executable = managed.get("executable", {})
    version = provider.get("version")
    archive_hash = provider.get("archiveSha256")
    require(
        provider.get("name") == "uv"
        and isinstance(version, str)
        and re.fullmatch(r"\d+\.\d+\.\d+", version) is not None
        and isinstance(archive_hash, str)
        and re.fullmatch(r"[0-9a-f]{64}", archive_hash) is not None,
        "managed Python provider",
        provider,
    )
    python_version = distribution.get("version")
    target = distribution.get("targetTriple")
    source_url = distribution.get("sourceUrl")
    catalog_key = distribution.get("catalogKey")
    require(
        distribution.get("implementation") == "CPython"
        and isinstance(python_version, str)
        and re.fullmatch(r"\d+\.\d+\.\d+", python_version) is not None
        and (
            expected_python is None
            or "python" + ".".join(python_version.split(".")[:2]) == expected_python
        )
        and isinstance(target, str)
        and bool(target)
        and isinstance(source_url, str)
        and isinstance(catalog_key, str)
        and re.fullmatch(rf"cpython-{re.escape(python_version)}-[a-z0-9_-]+", catalog_key)
        is not None,
        "managed CPython distribution",
        distribution,
    )
    # The selected install-only archive is a python-build-standalone asset for
    # this exact CPython version and target; its release is resolved, not pinned.
    selected = urlsplit(source_url)
    selected_name = unquote(selected.path.rsplit("/", 1)[-1])
    require(
        selected.scheme == "https"
        and selected_name.startswith(f"cpython-{python_version}+")
        and f"-{target}-install_only" in selected_name,
        "managed CPython install-only source",
        source_url,
    )
    path_value = executable.get("path")
    recorded_hash = executable.get("sha256")
    require(
        isinstance(path_value, str)
        and isinstance(recorded_hash, str)
        and re.fullmatch(r"[0-9a-f]{64}", recorded_hash) is not None,
        "managed Python executable record",
        executable,
    )
    path = Path(path_value)
    managed_root = (root / "launcher-data" / "managed-python" / "python").resolve(strict=True)
    canonical = path.resolve(strict=True)
    require(
        path.is_absolute()
        and canonical_path_key(str(path), windows=os.name == "nt")
        == canonical_path_key(str(canonical), windows=os.name == "nt")
        and canonical.is_file()
        and path_is_within(canonical, managed_root, windows=os.name == "nt"),
        "managed Python executable location",
        executable,
    )
    digest = hashlib.sha256()
    with canonical.open("rb") as python_file:
        for chunk in iter(lambda: python_file.read(1024 * 1024), b""):
            digest.update(chunk)
    require(digest.hexdigest() == recorded_hash, "managed Python executable hash", executable)
    runtime = root / "torch-versions" / TAG
    venv_python = (
        runtime / "venv" / "Scripts" / "python.exe"
        if os.name == "nt"
        else runtime / "venv" / "bin" / "python"
    )
    require(venv_python.is_file(), "installed venv Python", str(venv_python))
    identity = subprocess.run(
        [
            str(venv_python),
            "-I",
            "-c",
            "import json,platform,sys; print(json.dumps({"
            "'implementation':platform.python_implementation(),"
            "'version':platform.python_version(),"
            "'base_executable':sys._base_executable}))",
        ],
        cwd=root,
        env=backend_environment(root),
        capture_output=True,
        text=True,
        timeout=30,
        check=True,
        encoding="utf-8",
    )
    observed = json.loads(identity.stdout)
    base_path = Path(observed["base_executable"])
    require(
        observed.get("implementation") == "CPython"
        and observed.get("version") == python_version
        and base_path.is_absolute()
        and canonical_path_key(str(base_path.resolve(strict=True)), windows=os.name == "nt")
        == canonical_path_key(str(canonical), windows=os.name == "nt"),
        "installed venv interpreter identity",
        observed,
    )
    return {
        "cpython_version": python_version,
        "provider": "uv",
        "provider_version": version,
        "provider_archive_sha256": archive_hash,
        "target": target,
        "distribution_implementation": "CPython",
        "distribution_catalog_key": catalog_key,
        "distribution_source_url": source_url,
        "executable_path": str(canonical),
        "executable_sha256": recorded_hash,
    }


def native_windows() -> bool:
    return os.name == "nt"


def windows_kill_job():
    """Create a kill-on-close Job before starting a suspended Windows child."""
    import ctypes
    from ctypes import wintypes

    class IoCounters(ctypes.Structure):
        _fields_ = [
            ("read_operations", ctypes.c_ulonglong),
            ("write_operations", ctypes.c_ulonglong),
            ("other_operations", ctypes.c_ulonglong),
            ("read_bytes", ctypes.c_ulonglong),
            ("write_bytes", ctypes.c_ulonglong),
            ("other_bytes", ctypes.c_ulonglong),
        ]

    class BasicLimitInformation(ctypes.Structure):
        _fields_ = [
            ("per_process_user_time", ctypes.c_longlong),
            ("per_job_user_time", ctypes.c_longlong),
            ("limit_flags", wintypes.DWORD),
            ("minimum_working_set_size", ctypes.c_size_t),
            ("maximum_working_set_size", ctypes.c_size_t),
            ("active_process_limit", wintypes.DWORD),
            ("affinity", ctypes.c_size_t),
            ("priority_class", wintypes.DWORD),
            ("scheduling_class", wintypes.DWORD),
        ]

    class ExtendedLimitInformation(ctypes.Structure):
        _fields_ = [
            ("basic", BasicLimitInformation),
            ("io", IoCounters),
            ("process_memory_limit", ctypes.c_size_t),
            ("job_memory_limit", ctypes.c_size_t),
            ("peak_process_memory_used", ctypes.c_size_t),
            ("peak_job_memory_used", ctypes.c_size_t),
        ]

    class ThreadEntry(ctypes.Structure):
        _fields_ = [
            ("dw_size", wintypes.DWORD),
            ("usage", wintypes.DWORD),
            ("thread_id", wintypes.DWORD),
            ("owner_process_id", wintypes.DWORD),
            ("base_priority", wintypes.LONG),
            ("delta_priority", wintypes.LONG),
            ("flags", wintypes.DWORD),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    kernel.SetInformationJobObject.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.DWORD,
    ]
    kernel.SetInformationJobObject.restype = wintypes.BOOL
    kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    kernel.AssignProcessToJobObject.restype = wintypes.BOOL
    kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel.Thread32First.argtypes = [wintypes.HANDLE, ctypes.POINTER(ThreadEntry)]
    kernel.Thread32First.restype = wintypes.BOOL
    kernel.Thread32Next.argtypes = [wintypes.HANDLE, ctypes.POINTER(ThreadEntry)]
    kernel.Thread32Next.restype = wintypes.BOOL
    kernel.OpenThread.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenThread.restype = wintypes.HANDLE
    kernel.ResumeThread.argtypes = [wintypes.HANDLE]
    kernel.ResumeThread.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CloseHandle.restype = wintypes.BOOL
    handle = kernel.CreateJobObjectW(None, None)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        limits = ExtendedLimitInformation()
        limits.basic.limit_flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel.SetInformationJobObject(
            handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)
        ):
            raise ctypes.WinError(ctypes.get_last_error())
    except BaseException:
        kernel.CloseHandle(handle)
        raise

    class Job:
        def __init__(self):
            self.closed = False

        def admit_and_resume(self, process: subprocess.Popen[bytes]) -> None:
            if not kernel.AssignProcessToJobObject(handle, wintypes.HANDLE(int(process._handle))):
                raise ctypes.WinError(ctypes.get_last_error())
            snapshot = kernel.CreateToolhelp32Snapshot(0x4, 0)  # TH32CS_SNAPTHREAD
            if snapshot == ctypes.c_void_p(-1).value:
                raise ctypes.WinError(ctypes.get_last_error())
            try:
                entry = ThreadEntry()
                entry.dw_size = ctypes.sizeof(ThreadEntry)
                found = []
                has_entry = kernel.Thread32First(snapshot, ctypes.byref(entry))
                while has_entry:
                    if entry.owner_process_id == process.pid:
                        found.append(entry.thread_id)
                    has_entry = kernel.Thread32Next(snapshot, ctypes.byref(entry))
            finally:
                kernel.CloseHandle(snapshot)
            if len(found) != 1:
                raise RuntimeError("Suspended Windows child did not have one initial thread")
            thread = kernel.OpenThread(0x2, False, found[0])  # THREAD_SUSPEND_RESUME
            if not thread:
                raise ctypes.WinError(ctypes.get_last_error())
            try:
                previous_count = kernel.ResumeThread(thread)
                if previous_count != 1:
                    raise RuntimeError("Could not resume the suspended Windows child")
            finally:
                kernel.CloseHandle(thread)

        def close(self) -> None:
            if not self.closed:
                self.closed = True
                if not kernel.CloseHandle(handle):
                    raise ctypes.WinError(ctypes.get_last_error())

    return Job()


def posix_group_has_live_members(group: int) -> bool:
    observed = subprocess.run(
        ["/bin/ps", "-A", "-o", "pgid=,stat="],
        capture_output=True,
        check=True,
        timeout=5,
    )
    for line in observed.stdout.decode("utf-8", errors="replace").splitlines():
        fields = line.split()
        if fields and fields[0] == str(group):
            if len(fields) < 2:
                raise RuntimeError("Incomplete POSIX process-group state")
            if not fields[1].startswith("Z"):
                return True
    return False


def signal_posix_group_once(group: int, *, observe=None, send=None) -> bool:
    """Signal only observed live members; retain EPERM if any remain live."""
    if observe is None:
        observe = posix_group_has_live_members
    if send is None:
        send = os.killpg
    if not observe(group):
        return False
    try:
        send(group, signal.SIGKILL)
    except ProcessLookupError:
        pass
    except PermissionError as error:
        if error.errno != errno.EPERM or observe(group):
            raise
        return False
    return observe(group)


def drain_posix_group(group: int) -> None:
    deadline = time.monotonic() + 5
    while signal_posix_group_once(group):
        if time.monotonic() >= deadline:
            raise RuntimeError("Owned POSIX process group did not drain")
        time.sleep(0.02)


def emergency_drain_posix_group(group: int) -> None:
    """Retry only the owned group while its unreaped leader pins the PGID."""
    deadline = time.monotonic() + 0.5
    last_error = None
    while True:
        try:
            os.killpg(group, signal.SIGKILL)
        except OSError as error:
            last_error = error
        if not posix_group_has_live_members(group):
            return
        if time.monotonic() >= deadline:
            raise RuntimeError("Owned POSIX process group did not drain") from last_error
        time.sleep(0.02)


UN_DRAINED_POSIX_CHILDREN: list[subprocess.Popen[bytes]] = []


def run_bounded_posix_subprocess(
    args: list[str], *, cwd: Path, env: dict[str, str], timeout: float
) -> subprocess.CompletedProcess[bytes]:
    """Drain POSIX pipes without reader threads or unbounded buffering."""
    process = subprocess.Popen(
        args,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    stdout_tail = bytearray()
    stderr_tail = bytearray()
    streams = ((process.stdout, stdout_tail), (process.stderr, stderr_tail))
    selector = None
    timed_out = False
    open_pipes = False
    group_drained = False

    def drain_ready(wait_seconds: float) -> None:
        for key, _ in selector.select(wait_seconds):
            retained = key.data
            try:
                chunk = os.read(key.fd, 2048)
            except BlockingIOError:
                continue
            if chunk:
                retained[:] = (retained + chunk)[-2048:]
            else:
                selector.unregister(key.fileobj)

    try:
        selector = selectors.DefaultSelector()
        for stream, retained in streams:
            os.set_blocking(stream.fileno(), False)
            selector.register(stream, selectors.EVENT_READ, retained)
        deadline = time.monotonic() + timeout
        while os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                timed_out = True
                break
            drain_ready(min(remaining, 0.05))
        # WNOWAIT keeps the leader present until descendants have drained,
        # preventing its process-group ID from being reused before signaling.
        drain_posix_group(process.pid)
        group_drained = True
        process.wait()
        grace_deadline = time.monotonic() + 0.25
        while selector.get_map() and time.monotonic() < grace_deadline:
            drain_ready(max(0, grace_deadline - time.monotonic()))
        open_pipes = bool(selector.get_map())
    finally:
        primary_error = sys.exc_info()[1]
        cleanup_errors = []
        try:
            if not group_drained:
                # The leader is still unreaped, so its PGID remains ours even
                # if the normal observer or group signal failed.
                try:
                    emergency_drain_posix_group(process.pid)
                    group_drained = True
                except Exception as error:
                    cleanup_errors.append(f"emergency group drain: {error}")
                    try:
                        os.kill(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    except OSError as leader_error:
                        cleanup_errors.append(f"direct leader kill: {leader_error}")
                    # Keep the unreaped leader alive as a custody pin if
                    # descendants cannot be proven drained.
                    UN_DRAINED_POSIX_CHILDREN.append(process)
            if group_drained:
                try:
                    process.wait(timeout=5)
                except Exception as error:
                    cleanup_errors.append(f"leader reap: {error}")
        finally:
            if selector is not None:
                selector.close()
            for stream, _ in streams:
                if stream is not None:
                    stream.close()
        if cleanup_errors:
            if primary_error is not None:
                primary_error.add_note("POSIX cleanup also failed: " + "; ".join(cleanup_errors))
            else:
                raise RuntimeError("POSIX cleanup failed: " + "; ".join(cleanup_errors))
    stdout = bytes(stdout_tail)
    stderr = bytes(stderr_tail)
    if timed_out:
        raise subprocess.TimeoutExpired(args, timeout, output=stdout, stderr=stderr)
    if open_pipes:
        error = RuntimeError("Owned subprocess exited but output pipes remained open")
        error.stdout = stdout
        error.stderr = stderr
        raise error
    if process.returncode != 0:
        raise subprocess.CalledProcessError(process.returncode, args, output=stdout, stderr=stderr)
    return subprocess.CompletedProcess(args, process.returncode, stdout=stdout, stderr=stderr)


def run_bounded_subprocess(
    args: list[str], *, cwd: Path, env: dict[str, str], timeout: float
) -> subprocess.CompletedProcess[bytes]:
    """Drain both child pipes, retaining only their last 2048 bytes."""
    windows = native_windows()
    if not windows:
        return run_bounded_posix_subprocess(args, cwd=cwd, env=env, timeout=timeout)
    job = windows_kill_job() if windows else None
    try:
        process = subprocess.Popen(
            args,
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=not windows,
            creationflags=0x4 if windows else 0,  # CREATE_SUSPENDED before Job admission
        )
    except BaseException:
        if job is not None:
            job.close()
        raise
    stdout_tail = bytearray()
    stderr_tail = bytearray()

    def drain(stream, retained: bytearray) -> None:
        with stream:
            read_partial = getattr(stream, "read1", stream.read)
            while chunk := read_partial(2048):
                retained[:] = (retained + chunk)[-2048:]

    readers = [
        threading.Thread(target=drain, args=(process.stdout, stdout_tail), daemon=True),
        threading.Thread(target=drain, args=(process.stderr, stderr_tail), daemon=True),
    ]
    started_readers = []
    timed_out = False
    try:
        if job is not None:
            job.admit_and_resume(process)
        for reader in readers:
            reader.start()
            started_readers.append(reader)
        try:
            process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
    finally:
        try:
            if job is not None:
                job.close()
            else:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        finally:
            try:
                if process.poll() is None:
                    process.kill()
            except ProcessLookupError:
                pass
            process.wait()
            for reader in started_readers:
                reader.join(timeout=2)
            for stream in (process.stdout, process.stderr):
                if stream is not None and not stream.closed:
                    stream.close()
    stdout = bytes(stdout_tail)
    stderr = bytes(stderr_tail)
    if timed_out:
        raise subprocess.TimeoutExpired(args, timeout, output=stdout, stderr=stderr)
    if any(reader.is_alive() for reader in started_readers):
        raise RuntimeError("Bounded subprocess output readers did not finish")
    if process.returncode != 0:
        raise subprocess.CalledProcessError(process.returncode, args, output=stdout, stderr=stderr)
    return subprocess.CompletedProcess(args, process.returncode, stdout=stdout, stderr=stderr)


def run_restart_cpu_operation(root: Path) -> dict:
    runtime = root / "torch-versions" / TAG
    venv_python = (
        runtime / "venv" / "Scripts" / "python.exe"
        if os.name == "nt"
        else runtime / "venv" / "bin" / "python"
    )
    require(venv_python.is_file(), "persisted Torch venv Python", str(venv_python))
    operation = None
    try:
        operation = run_bounded_subprocess(
            [
                str(venv_python),
                "-I",
                "-c",
                "import json,torch; "
                "tensor=torch.arange(1,4,dtype=torch.int64,device='cpu'); "
                "print(json.dumps({'version':torch.__version__,'device':str(tensor.device),"
                "'result':int((tensor*tensor).sum().item())}))",
            ],
            cwd=root,
            env=backend_environment(root),
            timeout=60,
        )
        proof = json.loads(operation.stdout)
        require(
            isinstance(proof, dict)
            and isinstance(proof.get("version"), str)
            and proof["version"].split("+")[0] == "2.14.0"
            and proof.get("device") == "cpu"
            and type(proof.get("result")) is int
            and proof["result"] == 14,
            "fresh CPU tensor operation after restart",
            proof,
        )
        return {"version": proof["version"], "device": proof["device"], "result": proof["result"]}
    except Exception as error:

        def tail(value) -> str:
            if value is None:
                return ""
            if isinstance(value, bytes):
                value = value.decode("utf-8", errors="replace")
            return str(value)[-2048:]

        stdout = getattr(error, "stdout", None)
        stderr = getattr(error, "stderr", None)
        if operation is not None:
            stdout = operation.stdout
            stderr = operation.stderr
        report = {
            "failure_type": type(error).__name__,
            "message": tail(error)[-512:],
            "returncode": getattr(error, "returncode", None),
            "timeout_seconds": error.timeout
            if isinstance(error, subprocess.TimeoutExpired)
            else None,
            "stdout_tail": tail(stdout),
            "stderr_tail": tail(stderr),
        }
        report_path = root / "restart-cpu-operation-failure.json"
        try:
            report_path.write_text(
                json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
            error.add_note(
                f"Fresh CPU operation diagnostics: {report_path}; "
                f"stderr tail: {report['stderr_tail'][-512:]}"
            )
        except OSError as report_error:
            error.add_note(f"Could not retain CPU operation diagnostics: {report_error}")
        raise


def request_install_selection(base: str, *, rpc_call=None) -> dict:
    """Confirm the advisory response and obtain an install-time selection token."""
    if rpc_call is None:
        rpc_call = rpc
    options = rpc_call(
        base,
        "get_torch_release_options",
        {"tag": TAG},
        timeout=RELEASE_OPTIONS_RPC_TIMEOUT_SECONDS,
    )
    require(
        options.get("tag") == TAG
        and options.get("status") == "inconclusive"
        and options.get("completeScan") is False
        and options.get("combinations") == [],
        "advisory release options",
        options,
    )

    preview_result = rpc_call(
        base,
        "preview_torch_runtime",
        {"tag": TAG, "build": SETTINGS["build"], "python": "auto", "adapter": "none"},
        timeout=900,
    )
    require(preview_result.get("status") == "ready", "Torch selection", preview_result)
    preview = preview_result["preview"]
    require(
        preview.get("tag") == TAG
        and preview.get("build") == SETTINGS["build"]
        and preview.get("adapter") == "none"
        and preview.get("python") == "auto"
        and preview.get("qualification") == "qualified"
        and preview.get("artifacts") == []
        and isinstance(preview.get("previewId"), str)
        and bool(preview["previewId"])
        and type(preview.get("expiresInSeconds")) is int
        and preview["expiresInSeconds"] > 0,
        "ready Torch selection",
        preview,
    )
    if SETTINGS["build"] == "auto":
        SETTINGS["automatic"] = check_automatic_builds(preview.get("automatic"))
    return preview


def check_automatic_builds(automatic) -> dict:
    """The builds an automatic selection tries must follow this host's driver.

    Without a usable NVIDIA driver (hosted Linux and Windows) only the CPU
    build is tried, with the reason and NVIDIA's download page; macOS tries
    the CPU build with its Metal reason; a working driver puts CUDA channels
    it runs first, then the CPU build.
    """
    expectation = SETTINGS["host_driver"]
    if expectation == "auto":
        expectation = "macos" if sys.platform == "darwin" else "missing"
    automatic = automatic if isinstance(automatic, dict) else {}
    candidates = automatic.get("candidates")
    reason = automatic.get("cpuOnlyReason") or ""
    if expectation == "missing":
        ok = (
            candidates == ["cpu"]
            and automatic.get("driverState") in {"missing", "unreported", "too_old"}
            and automatic.get("downloadUrl") == NVIDIA_DRIVER_DOWNLOAD_URL
            and NVIDIA_DRIVER_DOWNLOAD_URL in reason
            and "does not install" in reason
        )
    elif expectation == "macos":
        ok = candidates == ["cpu"] and "MPS" in reason and automatic.get("downloadUrl") is None
    else:
        ok = (
            isinstance(candidates, list)
            and len(candidates) >= 2
            and all(build.startswith("cu") for build in candidates[:-1])
            and candidates[-1] == "cpu"
            and automatic.get("cpuOnlyReason") is None
        )
    require(ok, "automatic build candidates for this host", automatic)
    return {
        "candidates": candidates,
        "cpu_only_reason": automatic.get("cpuOnlyReason"),
        "driver_state": automatic.get("driverState"),
        "download_url": automatic.get("downloadUrl"),
    }


GENERAL_MODALITIES = frozenset({"text", "image", "audio"})


def general_install_resolution(resolution: dict) -> bool:
    """Whether a resolution records the general install without extras.

    Every Torch install resolves all general modalities, each resolved or
    omitted with a reason, and records the optional extras it carries.
    """
    modalities = resolution.get("modalities")
    omitted = resolution.get("omitted_modalities", {})
    return (
        isinstance(modalities, list)
        and isinstance(omitted, dict)
        and all(isinstance(reason, str) and reason for reason in omitted.values())
        and set(modalities).isdisjoint(omitted)
        and set(modalities) | set(omitted) == GENERAL_MODALITIES
        and resolution.get("extras") == []
    )


def installed_resolution_evidence(root: Path, python: str) -> dict:
    resolution_path = root / "torch-versions" / TAG / "resolution.json"
    with resolution_path.open(encoding="utf-8") as resolution_file:
        resolution = json.load(resolution_file)
    artifacts = resolution.get("artifacts")
    require(
        resolution.get("release") == TAG.removeprefix("v")
        and (
            resolution.get("build") in SETTINGS["automatic"]["candidates"]
            if SETTINGS["build"] == "auto"
            else resolution.get("build") == SETTINGS["build"]
        )
        and general_install_resolution(resolution)
        and resolution.get("python") == python.removeprefix("python")
        and isinstance(artifacts, list)
        and bool(artifacts)
        and all(
            isinstance(item, dict)
            and isinstance(item.get("name"), str)
            and isinstance(item.get("version"), str)
            and isinstance(item.get("url"), str)
            and isinstance(item.get("sha256"), str)
            and re.fullmatch(r"[0-9a-fA-F]{64}", item["sha256"]) is not None
            for item in artifacts
        ),
        "installed Torch resolution",
        resolution,
    )
    return {
        "artifact_count": len(artifacts),
        "installed_build": resolution["build"],
        "omitted_packages": resolution.get("omitted_packages", {}),
    }


def check_preset_device_modes(base: str, root: Path, capabilities: dict, *, rpc_call=None) -> list:
    """Torch presets offer the device modes the installed build runs.

    Every build runs on the CPU. A CUDA or ROCm build adds the GPU modes; a
    CPU build, the automatic choice without an NVIDIA driver, adds the GPU
    only where the probe ran Metal.
    """
    if rpc_call is None:
        rpc_call = rpc
    recipe = json.loads(
        (root / "torch-versions" / TAG / "runtime.json").read_text(encoding="utf-8")
    )
    build = recipe.get("build")
    providers = rpc_call(base, "get_runtime_providers").get("providers", [])
    torch = next((entry for entry in providers if entry.get("provider") == "torch"), {})
    modes = torch.get("device_modes")
    accelerated = isinstance(build, str) and build.startswith(("cu", "rocm"))
    metal = capabilities.get("mps_tensor", {}).get("status") == "passed"
    expected = (["gpu", "hybrid"] if accelerated else ["gpu"] if metal else []) + ["cpu"]
    require(
        modes == expected and (SETTINGS["device"] == "auto" or SETTINGS["device"] in modes),
        "Torch presets offer the device modes the installed build runs",
        {"build": build, "device_modes": modes, "expected": expected},
    )
    return modes


def exercise(base: str, root: Path, state: dict) -> dict:
    preflight_torch_release(base, state)
    preview = request_install_selection(base)
    started = rpc(
        base,
        "install_version",
        {"appId": "torch", "tag": TAG, "previewId": preview["previewId"]},
    )
    require(started.get("success") is True, "installation start", started)
    wait_for_install(base, root)
    state["install_succeeded"] = True
    python_evidence = managed_python_evidence(root, None)
    selected_python = "python" + ".".join(python_evidence["cpython_version"].split(".")[:2])
    resolution_evidence = installed_resolution_evidence(root, selected_python)

    probe = rpc(base, "get_torch_runtime_probe", {"tag": TAG}, timeout=60)
    capabilities = probe.get("capabilities", {})
    require(
        probe.get("status") == "passed"
        and probe.get("core_status") == "passed"
        and probe.get("stale") is False
        and capabilities.get("torch_import", {}).get("status") == "passed"
        and capabilities.get("torch_import", {}).get("version", "").split("+")[0] == "2.14.0"
        and capabilities.get("cpu_tensor", {}).get("status") == "passed",
        "installed Torch identity and CPU probe",
        probe,
    )
    require(
        capabilities.get("sidecar_app", {}).get("status") == "passed",
        "installed sidecar dependencies",
        probe,
    )
    if SETTINGS["device"] == "gpu" and sys.platform != "darwin":
        require(
            capabilities.get("cuda_tensor", {}).get("status") == "passed",
            "installed Torch CUDA tensor probe",
            probe,
        )
    state["gpu_probe"] = gpu_probe_evidence(probe)
    state["device_modes"] = check_preset_device_modes(base, root, capabilities)
    # Every install carries the text stack, compressed-tensors included; each
    # component imports or names why the install left it out.
    # The text modality's import probe covers compressed_tensors; the lock
    # records the package itself.
    locked = json.loads(
        (root / "torch-versions" / TAG / "resolution.json").read_text(encoding="utf-8")
    )
    require(
        capabilities.get("text_modality", {}).get("status") in {"passed", "inconclusive"}
        and any(item.get("name") == "compressed-tensors" for item in locked.get("artifacts", [])),
        "text modality with compressed-tensors",
        {"text_modality": capabilities.get("text_modality")},
    )
    components = {
        name: capabilities.get(name, {})
        for name in ("sdnq_backend", "video_io", "torchaudio_backend", "mistral_backend")
    }
    require(
        all(
            entry.get("status") in {"passed", "inconclusive"}
            or (entry.get("status") == "unavailable" and entry.get("reason"))
            for entry in components.values()
        ),
        "modality components import or name why they were left out",
        components,
    )
    state["components"] = {name: entry.get("status") for name, entry in components.items()}

    selected = rpc(base, "switch_version", {"appId": "torch", "tag": TAG})
    require(selected.get("success") is True, "Torch selection", selected)
    profile = {
        "profile_id": PROFILE_ID,
        "provider": "torch",
        "provider_mode": "torch_serve",
        "management_mode": "managed",
        "name": "Native CPU acceptance",
        "enabled": True,
        "device": {"mode": SETTINGS["device"]},
    }
    upserted = rpc(base, "upsert_runtime_profile", {"profile": profile})
    require(upserted.get("success") is True, "managed CPU profile", upserted)
    trial = rpc(base, "trial_torch_runtime", {"tag": TAG, "profileId": PROFILE_ID}, timeout=100)
    require(
        trial.get("success") is True
        and trial.get("startupStatus") == "passed"
        and trial.get("healthStatus") == "passed"
        and trial.get("protocol") == 3
        and trial.get("startedByTrial") is True
        and isinstance(trial.get("generation"), str)
        and trial["generation"].isdigit(),
        "Torch sidecar trial",
        trial,
    )
    stopped = rpc(
        base,
        "stop_runtime_profile_if_generation",
        {"profileId": PROFILE_ID, "generation": trial["generation"]},
    )
    require(
        stopped.get("success") is True and stopped.get("stopped") is True,
        "generation stop",
        stopped,
    )
    return {
        "version_preflight": state["version_preflight"],
        "release": TAG,
        "build": SETTINGS["build"],
        **({"automatic": SETTINGS["automatic"]} if "automatic" in SETTINGS else {}),
        "python": selected_python,
        **python_evidence,
        **resolution_evidence,
        "platform": sys.platform,
        "architecture": platform.machine(),
        "probe": "passed",
        "trial": "passed",
        "sidecar_protocol": trial["protocol"],
        "sidecar_generation": trial["generation"],
        "stop_result": stopped["stopped"],
        "stopped": True,
        "device_modes": state["device_modes"],
    }


def exercise_restart(base: str, root: Path, first: dict) -> dict:
    active = rpc(base, "get_active_version", {"appId": "torch"})
    require(
        active.get("success") is True and active.get("version") == TAG,
        "persisted active Torch version after restart",
        active,
    )
    snapshot = rpc(base, "get_runtime_profiles_snapshot")
    profiles = snapshot.get("snapshot", {}).get("profiles", [])
    matching = [profile for profile in profiles if profile.get("profile_id") == PROFILE_ID]
    require(
        snapshot.get("success") is True
        and len(matching) == 1
        and matching[0].get("provider") == "torch"
        and matching[0].get("provider_mode") == "torch_serve"
        and matching[0].get("management_mode") == "managed"
        and matching[0].get("enabled") is True
        and matching[0].get("device", {}).get("mode") == SETTINGS["device"],
        "persisted managed CPU profile after restart",
        snapshot,
    )
    python_evidence = managed_python_evidence(root, first["python"])
    identity_keys = (
        "cpython_version",
        "provider",
        "provider_version",
        "provider_archive_sha256",
        "target",
        "distribution_implementation",
        "distribution_catalog_key",
        "distribution_source_url",
        "executable_path",
        "executable_sha256",
    )
    require(
        all(python_evidence[key] == first[key] for key in identity_keys),
        "persisted managed Python identity after restart",
        python_evidence,
    )
    cpu_operation = run_restart_cpu_operation(root)
    probe = rpc(base, "get_torch_runtime_probe", {"tag": TAG}, timeout=60)
    capabilities = probe.get("capabilities", {})
    require(
        probe.get("status") == "passed"
        and probe.get("core_status") == "passed"
        and probe.get("stale") is False
        and capabilities.get("torch_import", {}).get("status") == "passed"
        and capabilities.get("torch_import", {}).get("version", "").split("+")[0] == "2.14.0"
        and capabilities.get("cpu_tensor", {}).get("status") == "passed"
        and capabilities.get("sidecar_app", {}).get("status") == "passed",
        "Torch identity and CPU probe after restart",
        probe,
    )
    trial = rpc(base, "trial_torch_runtime", {"tag": TAG, "profileId": PROFILE_ID}, timeout=100)
    require(
        trial.get("success") is True
        and trial.get("startupStatus") == "passed"
        and trial.get("healthStatus") == "passed"
        and trial.get("protocol") == 3
        and trial.get("startedByTrial") is True
        and isinstance(trial.get("generation"), str)
        and trial["generation"].isdigit(),
        "Torch sidecar trial after restart",
        trial,
    )
    stopped = rpc(
        base,
        "stop_runtime_profile_if_generation",
        {"profileId": PROFILE_ID, "generation": trial["generation"]},
    )
    require(
        stopped.get("success") is True and stopped.get("stopped") is True,
        "generation stop after restart",
        stopped,
    )
    return {
        "active_version": active["version"],
        "profile_id": matching[0]["profile_id"],
        "interpreter": "persisted",
        "managed_python": python_evidence,
        "cpu_operation": cpu_operation,
        "probe": "passed",
        "trial": "passed",
        "sidecar_protocol": trial["protocol"],
        "sidecar_generation": trial["generation"],
        "stop_result": stopped["stopped"],
    }


NVIDIA_DRIVER_DOWNLOAD_URL = "https://www.nvidia.com/en-us/drivers/"
# A CUDA build requested only to observe the host-driver answer; nothing installs.
DRIVER_CHECK_BUILD = "cu130"
# A small real embedder, acquired through Pumas with its sentence-transformers
# module files, so serving applies the declarations Pumas records for it.
EMBEDDER_REQUEST = {
    "repo_id": "sentence-transformers/all-MiniLM-L6-v2",
    "family": "bert",
    "official_name": "all-MiniLM-L6-v2",
    "pipeline_tag": "sentence-similarity",
    "filenames": [
        "config.json",
        "model.safetensors",
        "tokenizer.json",
        "tokenizer_config.json",
        "special_tokens_map.json",
        "vocab.txt",
        "modules.json",
        "sentence_bert_config.json",
        "config_sentence_transformers.json",
        "1_Pooling/config.json",
    ],
}
EMBEDDER_DIMENSIONS = 384
EMBEDDER_ALIAS = "torch-acceptance-embedder"
EMBEDDER_SENTENCES = (
    "A man is playing a guitar.",
    "Someone plays the guitar on a stage.",
    "The central bank raised interest rates again.",
)
TAMPER_MARKER = "# truncated by the Torch acceptance repair check\n"


def post_json(base: str, path: str, body: dict, timeout: float = 300) -> dict:
    request = urllib.request.Request(
        base + path,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json"},
    )
    try:
        with HTTP.open(request, timeout=timeout) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        detail = error.read(4096).decode("utf-8", errors="replace")
        raise RuntimeError(f"POST {path} returned {error.code}: {detail}") from error


def installed_runtime_dirs(root: Path) -> list[str]:
    versions = root / "torch-versions"
    if not versions.is_dir():
        return []
    return sorted(entry.name for entry in versions.iterdir() if not entry.name.startswith("."))


def check_host_driver_answer(base: str, root: Path, *, rpc_call=None) -> dict:
    """Request a CUDA build and require the host-driver answer this host owes.

    Hosts without an NVIDIA driver (every hosted runner) must refuse with the
    driver named and NVIDIA's download page, before anything is provisioned.
    macOS refuses every CUDA build with its reason. A host with a working
    driver admits the selection; its token is left to expire unused.
    """
    if rpc_call is None:
        rpc_call = rpc
    before = installed_runtime_dirs(root)
    answer = rpc_call(
        base,
        "preview_torch_runtime",
        {"tag": TAG, "build": DRIVER_CHECK_BUILD, "python": "auto", "adapter": "none"},
        timeout=120,
    )
    expectation = SETTINGS["host_driver"]
    if expectation == "auto":
        expectation = "macos" if sys.platform == "darwin" else "missing"
    if expectation == "macos":
        require(
            answer.get("status") == "rejected"
            and answer.get("reason") == "unsupported"
            and "macOS" in answer.get("message", "")
            and "MPS" in answer.get("message", "")
            and "hostDriver" not in answer,
            "macOS CUDA refusal with its reason",
            answer,
        )
        observed = "refused_on_macos"
    elif expectation == "missing":
        driver = answer.get("hostDriver") or {}
        message = answer.get("message", "")
        require(
            answer.get("status") == "rejected"
            and answer.get("reason") == "host_driver"
            and driver.get("vendor") == "nvidia"
            and driver.get("state") in {"missing", "unreported", "too_old"}
            and driver.get("build") == DRIVER_CHECK_BUILD
            and driver.get("downloadUrl") == NVIDIA_DRIVER_DOWNLOAD_URL
            and NVIDIA_DRIVER_DOWNLOAD_URL in message
            and "does not install" in message,
            "host driver refusal with reason and download link",
            answer,
        )
        observed = "refused_host_driver"
    else:
        require(
            answer.get("status") == "ready"
            and answer.get("preview", {}).get("build") == DRIVER_CHECK_BUILD,
            "CUDA selection admitted by a working host driver",
            answer,
        )
        observed = "admitted"
    # A refusal is not an install attempt: no Python, no runtime, no task.
    if observed != "admitted":
        progress = rpc_call(base, "get_installation_progress", {"appId": "torch"})
        require(
            not (root / "launcher-data" / "managed-python").exists()
            and installed_runtime_dirs(root) == before
            and not (isinstance(progress, dict) and progress.get("tag")),
            "no install attempt after a refused CUDA selection",
            {"runtimes": installed_runtime_dirs(root), "progress": progress},
        )
    return {
        "build": DRIVER_CHECK_BUILD,
        "outcome": observed,
        "reason": answer.get("reason"),
        "state": (answer.get("hostDriver") or {}).get("state"),
        "download_url": (answer.get("hostDriver") or {}).get("downloadUrl"),
        "message": answer.get("message"),
    }


def acquire_embedder(base: str, *, rpc_call=None, deadline_seconds: int = 900) -> dict:
    """Download the small embedder through Pumas into the isolated library."""
    if rpc_call is None:
        rpc_call = rpc
    started = rpc_call(base, "start_model_download_from_hf", EMBEDDER_REQUEST)
    require(
        started.get("success") is True and isinstance(started.get("download_id"), str),
        "embedder download start",
        started,
    )
    deadline = time.monotonic() + deadline_seconds
    model_id = None
    status = {}
    while time.monotonic() < deadline:
        status = rpc_call(
            base, "get_model_download_status", {"download_id": started["download_id"]}
        )
        model_id = status.get("libraryModelId") or model_id
        if status.get("status") in {"completed", "error", "cancelled"}:
            break
        time.sleep(2)
    require(
        status.get("status") == "completed" and isinstance(model_id, str),
        "embedder download through Pumas",
        status,
    )
    models = rpc_call(base, "get_models").get("models", {})
    record = models.get(model_id, {})
    require(
        record.get("modelType") == "embedding"
        and record.get("artifact", {}).get("state") == "complete"
        and record.get("integrity", {}).get("state") == "clean",
        "embedder library record",
        record,
    )
    return {
        "model_id": model_id,
        "repo_id": EMBEDDER_REQUEST["repo_id"],
        "size_bytes": record.get("sizeBytes"),
    }


def cosine(left: list, right: list) -> float:
    dot = sum(a * b for a, b in zip(left, right, strict=True))
    norm = (sum(a * a for a in left) * sum(b * b for b in right)) ** 0.5
    return dot / norm


def serve_and_embed(base: str, model_id: str, *, rpc_call=None, post=None) -> dict:
    """Serve the embedder through the Torch sidecar, embed, check meaning, unload."""
    if rpc_call is None:
        rpc_call = rpc
    if post is None:
        post = post_json
    config = {
        "provider": "torch",
        "profile_id": PROFILE_ID,
        "device_mode": SETTINGS["device"],
        "keep_loaded": True,
        "model_alias": EMBEDDER_ALIAS,
    }
    loaded = rpc_call(
        base, "serve_model", {"request": {"model_id": model_id, "config": config}}, timeout=300
    )
    require(loaded.get("loaded") is True, "embedder served by the Torch sidecar", loaded)
    try:
        response = post(
            base,
            "/v1/embeddings",
            {"model": EMBEDDER_ALIAS, "input": list(EMBEDDER_SENTENCES)},
        )
        vectors = [item.get("embedding") for item in response.get("data", [])]
        require(
            len(vectors) == len(EMBEDDER_SENTENCES)
            and all(
                isinstance(vector, list)
                and len(vector) == EMBEDDER_DIMENSIONS
                and all(
                    type(x) in (int, float) and x == x and abs(x) != float("inf") for x in vector
                )
                for vector in vectors
            ),
            "finite embeddings of the declared width",
            {"count": len(vectors), "widths": [len(v or []) for v in vectors]},
        )
        similar = cosine(vectors[0], vectors[1])
        unrelated = cosine(vectors[0], vectors[2])
        norms = [sum(x * x for x in vector) ** 0.5 for vector in vectors]
        require(
            similar > unrelated + 0.2 and all(abs(norm - 1.0) < 1e-3 for norm in norms),
            "embeddings rank the paraphrase above the unrelated sentence",
            {"similar": similar, "unrelated": unrelated, "norms": norms},
        )
    finally:
        unloaded = rpc_call(
            base,
            "unserve_model",
            {
                "request": {
                    "model_id": model_id,
                    "provider": "torch",
                    "profile_id": PROFILE_ID,
                    "model_alias": EMBEDDER_ALIAS,
                }
            },
        )
    require(unloaded.get("unloaded") is True, "embedder unloaded", unloaded)
    return {
        "device_mode": SETTINGS["device"],
        "dimensions": EMBEDDER_DIMENSIONS,
        "cosine_paraphrase": round(similar, 4),
        "cosine_unrelated": round(unrelated, 4),
        "unloaded": True,
    }


def tamper_installed_runtime(root: Path) -> Path:
    """Truncate one installed Torch file, as a damaged install would.

    Pumas checks an installed runtime's identity (Torch imports as its
    resolved version) before it starts; it does not rehash every file.
    """
    runtime = root / "torch-versions" / TAG / "venv"
    candidates = sorted(runtime.glob("**/site-packages/torch/version.py"))
    require(len(candidates) == 1, "installed torch/version.py", [str(p) for p in candidates])
    target = candidates[0]
    target.write_text(TAMPER_MARKER, encoding="utf-8")
    return target


def wait_for_reinstall(base: str, root: Path, started_at: float) -> None:
    """Wait for the new install, not a progress record left by the first one."""
    resolution = root / "torch-versions" / TAG / "resolution.json"
    deadline = time.monotonic() + 2700
    while time.monotonic() < deadline:
        if resolution.is_file() and resolution.stat().st_mtime >= started_at:
            wait_for_install(base, root)
            return
        progress = rpc(base, "get_installation_progress", {"appId": "torch"})
        if isinstance(progress, dict) and (
            progress.get("success") is False or progress.get("error")
        ):
            capture_install_failure_log(root, progress)
            raise RuntimeError(f"Torch reinstall failed: {json.dumps(progress)[:1200]}")
        time.sleep(2)
    raise RuntimeError("Torch reinstall timed out")


def exercise_repair(base: str, root: Path, model_id: str) -> dict:
    """A damaged runtime refuses to start with its repair; remove and reinstall repairs it."""
    target = tamper_installed_runtime(root)
    trial = rpc(base, "trial_torch_runtime", {"tag": TAG, "profileId": PROFILE_ID}, timeout=100)
    require(
        trial.get("success") is False
        and "install it again" in (trial.get("error") or "")
        and trial.get("generation") is None,
        "damaged runtime refuses to start, naming the repair",
        trial,
    )
    refused = rpc(
        base,
        "serve_model",
        {
            "request": {
                "model_id": model_id,
                "config": {
                    "provider": "torch",
                    "profile_id": PROFILE_ID,
                    "device_mode": SETTINGS["device"],
                    "keep_loaded": True,
                    "model_alias": EMBEDDER_ALIAS,
                },
            }
        },
        timeout=120,
    )
    require(
        refused.get("loaded") is False
        and "install it again" in json.dumps(refused.get("load_error")),
        "damaged runtime does not serve, naming the repair",
        refused,
    )
    removed = rpc(base, "remove_version", {"appId": "torch", "tag": TAG}, timeout=300)
    require(removed.get("success") is True, "damaged runtime removal", removed)
    require(not target.exists(), "damaged runtime files removed", str(target))
    started_at = time.time()
    began = time.monotonic()
    preview = request_install_selection(base)
    started = rpc(
        base,
        "install_version",
        {"appId": "torch", "tag": TAG, "previewId": preview["previewId"]},
    )
    require(started.get("success") is True, "reinstallation start", started)
    wait_for_reinstall(base, root, started_at)
    reinstall_seconds = round(time.monotonic() - began, 1)
    restored = sorted(
        (root / "torch-versions" / TAG / "venv").glob("**/site-packages/torch/version.py")
    )
    require(
        len(restored) == 1 and "__version__" in restored[0].read_text(encoding="utf-8"),
        "reinstalled runtime files",
        [str(p) for p in restored],
    )
    selected = rpc(base, "switch_version", {"appId": "torch", "tag": TAG})
    require(selected.get("success") is True, "repaired Torch selection", selected)
    served = serve_and_embed(base, model_id)
    return {
        "damaged": "torch/version.py truncated",
        "trial_refusal": trial.get("error"),
        "serve_refused": True,
        "removed": True,
        "reinstall_seconds": reinstall_seconds,
        "served_after_repair": served,
    }


def run_native_sidecar_tests(root: Path) -> dict:
    """Run torch-server/tests_native in the installed runtime and keep its summary."""
    runtime = root / "torch-versions" / TAG
    python = (
        runtime / "venv" / "Scripts" / "python.exe"
        if os.name == "nt"
        else runtime / "venv" / "bin" / "python"
    )
    tests = Path(__file__).resolve().parents[2] / "torch-server" / "tests_native"
    require(python.is_file() and tests.is_dir(), "native sidecar test inputs", str(tests))
    try:
        completed = run_bounded_subprocess(
            [str(python), "-I", "-B", "-m", "unittest", "discover", "-s", str(tests), "-v"],
            cwd=root,
            env=backend_environment(root),
            timeout=900,
        )
        returncode = completed.returncode
        tail = completed.stderr
    except subprocess.CalledProcessError as error:
        returncode = error.returncode
        tail = error.stderr or b""
    tail = tail.decode("utf-8", errors="replace") if isinstance(tail, bytes) else str(tail)
    (root / "native-sidecar-tests.txt").write_text(tail, encoding="utf-8")
    summary = re.search(r"Ran (\d+) tests?", tail)
    return {
        "returncode": returncode,
        "ran": int(summary[1]) if summary else None,
        "result": tail.strip().splitlines()[-1] if tail.strip() else "",
    }


def gpu_probe_evidence(probe: dict) -> dict:
    """What the installed runtime's probe found about the GPU (CUDA or MPS)."""
    capabilities = probe.get("capabilities", {})
    environment = probe.get("environment", {})
    return {
        "cuda_tensor": capabilities.get("cuda_tensor"),
        "mps_tensor": capabilities.get("mps_tensor"),
        "build": environment.get("build"),
    }


class PresetDeviceModesFixture(unittest.TestCase):
    def check(self, build: str, modes: list, capabilities: dict | None = None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runtime = root / "torch-versions" / TAG
            runtime.mkdir(parents=True)
            (runtime / "runtime.json").write_text(json.dumps({"build": build}), encoding="utf-8")

            def fake_rpc(_base, method, _params=None, timeout=120):
                self.assertEqual(method, "get_runtime_providers")
                return {"providers": [{"provider": "torch", "device_modes": modes}]}

            return check_preset_device_modes(
                "http://fixture", root, capabilities or {}, rpc_call=fake_rpc
            )

    def test_a_cpu_build_offers_only_the_cpu(self) -> None:
        with patch.dict(SETTINGS, {"device": "cpu"}):
            self.assertEqual(self.check("cpu", ["cpu"]), ["cpu"])
            with self.assertRaisesRegex(RuntimeError, "device modes the installed build"):
                self.check("cpu", ["gpu", "hybrid", "cpu"])

    def test_a_cuda_build_offers_the_gpu_modes_and_the_cpu(self) -> None:
        with patch.dict(SETTINGS, {"device": "gpu"}):
            self.assertEqual(
                self.check("cu130", ["gpu", "hybrid", "cpu"]), ["gpu", "hybrid", "cpu"]
            )

    def test_a_mac_cpu_build_offers_the_gpu_where_metal_ran(self) -> None:
        metal = {"mps_tensor": {"status": "passed"}}
        with patch.dict(SETTINGS, {"device": "cpu"}):
            self.assertEqual(self.check("cpu", ["gpu", "cpu"], metal), ["gpu", "cpu"])


class HostDriverAndServingFixture(unittest.TestCase):
    def setUp(self):
        self.saved = dict(SETTINGS)

    def tearDown(self):
        SETTINGS.clear()
        SETTINGS.update(self.saved)

    def refusal(self):
        return {
            "status": "rejected",
            "reason": "host_driver",
            "message": "The Torch cu130 build needs an NVIDIA driver that supports CUDA 13, but "
            "no NVIDIA driver is installed. The driver is part of the operating system and "
            f"Pumas does not install it: install or update it from {NVIDIA_DRIVER_DOWNLOAD_URL}, "
            "or choose the CPU build.",
            "hostDriver": {
                "vendor": "nvidia",
                "state": "missing",
                "build": "cu130",
                "requiredCuda": "13",
                "driverCuda": None,
                "downloadUrl": NVIDIA_DRIVER_DOWNLOAD_URL,
            },
        }

    def test_a_missing_driver_is_refused_with_its_link_and_nothing_installs(self):
        SETTINGS["host_driver"] = "missing"
        answers = {
            "preview_torch_runtime": self.refusal(),
            "get_installation_progress": None,
        }
        with tempfile.TemporaryDirectory() as directory:
            evidence = check_host_driver_answer(
                "http://backend",
                Path(directory),
                rpc_call=lambda _base, method, _params=None, timeout=120: answers[method],
            )
        self.assertEqual(evidence["outcome"], "refused_host_driver")
        self.assertEqual(evidence["download_url"], NVIDIA_DRIVER_DOWNLOAD_URL)

    def test_a_refusal_without_the_download_link_fails(self):
        SETTINGS["host_driver"] = "missing"
        answer = self.refusal()
        answer["message"] = "no driver"
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(RuntimeError):
            check_host_driver_answer(
                "http://backend",
                Path(directory),
                rpc_call=lambda _base, method, _params=None, timeout=120: answer,
            )

    def test_an_install_task_after_a_refusal_fails(self):
        SETTINGS["host_driver"] = "missing"
        answers = {
            "preview_torch_runtime": self.refusal(),
            "get_installation_progress": {"tag": TAG, "stage": "download"},
        }
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(RuntimeError):
            check_host_driver_answer(
                "http://backend",
                Path(directory),
                rpc_call=lambda _base, method, _params=None, timeout=120: answers[method],
            )

    def test_macos_refuses_cuda_with_its_reason(self):
        SETTINGS["host_driver"] = "macos"
        answers = {
            "preview_torch_runtime": {
                "status": "rejected",
                "reason": "unsupported",
                "message": "CUDA builds of Torch are not published for macOS. On Apple silicon, "
                "Torch runs on the CPU build and uses Metal (MPS), which macOS provides; "
                "choose the CPU build.",
            },
            "get_installation_progress": None,
        }
        with tempfile.TemporaryDirectory() as directory:
            evidence = check_host_driver_answer(
                "http://backend",
                Path(directory),
                rpc_call=lambda _base, method, _params=None, timeout=120: answers[method],
            )
        self.assertEqual(evidence["outcome"], "refused_on_macos")

    def embed(self, vectors):
        calls = []

        def fake_rpc(_base, method, params=None, timeout=120):
            calls.append((method, params))
            return {"serve_model": {"loaded": True}, "unserve_model": {"unloaded": True}}[method]

        def fake_post(_base, path, body):
            calls.append((path, body))
            return {"data": [{"embedding": vector} for vector in vectors]}

        return calls, serve_and_embed(
            "http://backend", "embedding/m", rpc_call=fake_rpc, post=fake_post
        )

    @staticmethod
    def unit(index, other=0.0):
        vector = [0.0] * EMBEDDER_DIMENSIONS
        vector[index] = (1.0 - other * other) ** 0.5
        vector[index + 1] = other
        return vector

    def test_automatic_builds_follow_the_hosts_driver(self):
        SETTINGS["host_driver"] = "missing"
        reason = (
            "Automatic selection uses the CPU build: no NVIDIA driver is installed. To use an "
            f"NVIDIA GPU, install or update the driver from {NVIDIA_DRIVER_DOWNLOAD_URL}; it is "
            "part of the operating system and Pumas does not install it."
        )
        cpu = {
            "candidates": ["cpu"],
            "cpuOnlyReason": reason,
            "driverState": "missing",
            "driverCuda": None,
            "downloadUrl": NVIDIA_DRIVER_DOWNLOAD_URL,
        }
        self.assertEqual(check_automatic_builds(cpu)["candidates"], ["cpu"])
        with self.assertRaises(RuntimeError):
            check_automatic_builds({**cpu, "candidates": ["cu130", "cpu"]})
        with self.assertRaises(RuntimeError):
            check_automatic_builds({**cpu, "cpuOnlyReason": "CPU"})
        SETTINGS["host_driver"] = "present"
        gpu = {"candidates": ["cu134", "cu132", "cu130", "cu129", "cpu"], "cpuOnlyReason": None}
        self.assertEqual(check_automatic_builds(gpu)["candidates"][0], "cu134")
        with self.assertRaises(RuntimeError):
            check_automatic_builds(cpu)
        SETTINGS["host_driver"] = "macos"
        mac = {"candidates": ["cpu"], "cpuOnlyReason": "Torch uses Metal (MPS)"}
        self.assertEqual(check_automatic_builds(mac)["candidates"], ["cpu"])
        with self.assertRaises(RuntimeError):
            check_automatic_builds(None)

    def test_embeddings_must_rank_the_paraphrase_first(self):
        calls, evidence = self.embed([self.unit(0), self.unit(0, 0.5), self.unit(10)])
        self.assertGreater(evidence["cosine_paraphrase"], evidence["cosine_unrelated"])
        self.assertEqual(
            [call[0] for call in calls], ["serve_model", "/v1/embeddings", "unserve_model"]
        )
        self.assertEqual(calls[0][1]["request"]["config"]["provider"], "torch")
        with self.assertRaises(RuntimeError):
            self.embed([self.unit(0), self.unit(10), self.unit(0, 0.5)])

    def test_a_failed_embedding_still_unloads(self):
        calls = []

        def fake_rpc(_base, method, params=None, timeout=120):
            calls.append(method)
            return {"serve_model": {"loaded": True}, "unserve_model": {"unloaded": True}}[method]

        with self.assertRaises(RuntimeError):
            serve_and_embed(
                "http://backend",
                "embedding/m",
                rpc_call=fake_rpc,
                post=lambda *_args: {"data": [{"embedding": [0.0, 1.0]}]},
            )
        self.assertEqual(calls, ["serve_model", "unserve_model"])


def stop_backend(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        require(process.returncode == 0, "backend exit", {"returncode": process.returncode})
        return
    if os.name == "nt":
        process.send_signal(signal.CTRL_BREAK_EVENT)
    else:
        process.send_signal(signal.SIGINT)
    try:
        process.wait(timeout=30)
    except subprocess.TimeoutExpired as error:
        process.kill()
        process.wait(timeout=10)
        raise RuntimeError("Backend required forced shutdown") from error
    require(process.returncode == 0, "backend shutdown", {"returncode": process.returncode})


def run_backend_session(binary: Path, root: Path, log_path: Path, action):
    creationflags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
    with log_path.open("wb") as log:
        process = subprocess.Popen(
            [str(binary), "--launcher-root", str(root), "--port", "0"],
            cwd=root,
            env=backend_environment(root),
            stdout=log,
            stderr=subprocess.STDOUT,
            creationflags=creationflags,
        )
        base = None
        try:
            base = wait_for_backend(process, log_path)
            return action(base)
        finally:
            primary_error = sys.exc_info()[1]
            shutdown_error = None
            try:
                if base is not None:
                    require(
                        process.poll() is None,
                        "backend remained live before shutdown",
                        {"returncode": process.returncode},
                    )
                    shutdown = rpc(base, "shutdown", timeout=60)
                    require(
                        shutdown.get("status") == "shutting_down" and not shutdown.get("errors"),
                        "managed profile shutdown",
                        shutdown,
                    )
            except BaseException as error:
                shutdown_error = error
            try:
                stop_backend(process)
            except BaseException as error:
                if primary_error is not None:
                    primary_error.add_note(f"Backend stop also failed: {error}")
                elif shutdown_error is not None:
                    shutdown_error.add_note(f"Backend stop also failed: {error}")
                else:
                    raise
            if shutdown_error is not None:
                if primary_error is not None:
                    primary_error.add_note(f"Backend shutdown also failed: {shutdown_error}")
                else:
                    raise shutdown_error


def main() -> None:
    # The POSIX bounded runner waits with os.waitid, which CPython provides on
    # macOS only from 3.13 (scripts/release/acceptance.python-version pins it).
    require(
        hasattr(os, "waitid") or os.name == "nt",
        "acceptance-tool CPython with os.waitid (3.13+ on macOS)",
        sys.version,
    )
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path)
    parser.add_argument("--evidence-dir", type=Path, help="retain concise acceptance reports")
    parser.add_argument("--self-test", action="store_true", help="run script fixtures")
    parser.add_argument(
        "--build",
        default="auto",
        help="Torch build to install: auto (default; the host driver decides), cpu, or an "
        "explicit CUDA build such as cu130",
    )
    parser.add_argument(
        "--device",
        choices=("cpu", "gpu", "auto"),
        default="cpu",
        help="profile and serving device (gpu is CUDA on Linux/Windows, MPS on macOS)",
    )
    parser.add_argument(
        "--native-tests",
        action="store_true",
        help="also run torch-server/tests_native in the repaired runtime (recorded, not gating)",
    )
    parser.add_argument(
        "--host-driver",
        choices=("auto", "missing", "present", "macos"),
        default="auto",
        help="what this host's NVIDIA driver must answer for a CUDA selection "
        "(auto: macOS refuses CUDA, other hosts have no driver)",
    )
    args = parser.parse_args()
    if args.self_test:
        suite = unittest.TestSuite(
            unittest.defaultTestLoader.loadTestsFromTestCase(fixture)
            for fixture in (
                WindowsCanonicalPathFixture,
                FailureSummaryFixture,
                InstallSelectionFixture,
                VersionPreflightFixture,
                EvidenceCollectionFixture,
                LauncherRootFinalizationFixture,
                RestartAcceptanceFixture,
                PresetDeviceModesFixture,
                HostDriverAndServingFixture,
            )
        )
        result = unittest.TestResult()
        suite.run(result)
        require(result.wasSuccessful(), "script fixtures", result.errors + result.failures)
        print(f"{result.testsRun} script fixtures passed")
        return
    if args.binary is None:
        parser.error("a pumas-rpc binary is required")
    SETTINGS.update(build=args.build, device=args.device, host_driver=args.host_driver)
    binary = args.binary.resolve()
    if binary.is_dir():
        binary /= "pumas-rpc.exe" if os.name == "nt" else "pumas-rpc"
    if not binary.is_file():
        parser.error(f"Backend binary does not exist: {binary}")

    evidence_dir = args.evidence_dir.absolute() if args.evidence_dir is not None else None
    if evidence_dir is not None and os.path.lexists(evidence_dir):
        parser.error(f"Evidence directory already exists: {evidence_dir}")
    root = Path(tempfile.mkdtemp(prefix="pumas-torch-native-cpu-"))
    state = {"install_succeeded": False}
    acceptance = {"success": False}
    success_ready = False
    try:
        (root / "tmp").mkdir()

        def first_session(base: str) -> dict:
            host_driver = check_host_driver_answer(base, root)
            installed = exercise(base, root, state)
            embedder = acquire_embedder(base)
            served = serve_and_embed(base, embedder["model_id"])
            return {
                **installed,
                "host_driver": host_driver,
                "gpu_probe": state.get("gpu_probe"),
                "components": state.get("components"),
                "embedder": embedder,
                "served": served,
            }

        def restart_session(base: str) -> dict:
            restarted = exercise_restart(base, root, result)
            return {**restarted, "served": serve_and_embed(base, result["embedder"]["model_id"])}

        result = run_backend_session(binary, root, root / "rpc.log", first_session)
        restart = run_backend_session(binary, root, root / "rpc-restart.log", restart_session)
        repair = run_backend_session(
            binary,
            root,
            root / "rpc-repair.log",
            lambda base: exercise_repair(base, root, result["embedder"]["model_id"]),
        )
        native_tests = run_native_sidecar_tests(root) if args.native_tests else None
        acceptance = {
            "success": True,
            "cleanup_safe": True,
            "device": SETTINGS["device"],
            **({"native_sidecar_tests": native_tests} if native_tests else {}),
            **result,
            "restart": {"same_launcher_root": True, "shutdown": "graceful", **restart},
            "repair": {"same_launcher_root": True, "shutdown": "graceful", **repair},
        }
        success_ready = True
    finally:
        if not success_ready:
            acceptance = {
                "success": False,
                "cleanup_safe": False,
                "retained_root": str(root),
            }
            if "version_preflight" in state:
                acceptance["version_preflight"] = state["version_preflight"]
        try:
            if evidence_dir is not None:
                collect_evidence(
                    root,
                    evidence_dir,
                    acceptance,
                    install_succeeded=state["install_succeeded"],
                )
            if success_ready:
                print(json.dumps(acceptance), flush=True)
        except BaseException:
            success_ready = False
            if evidence_dir is not None and evidence_dir.is_dir():
                try:
                    (evidence_dir / "acceptance.json").write_text(
                        json.dumps(
                            {
                                "success": False,
                                "cleanup_safe": False,
                                "retained_root": str(root),
                                **(
                                    {"version_preflight": state["version_preflight"]}
                                    if "version_preflight" in state
                                    else {}
                                ),
                            },
                            indent=2,
                            sort_keys=True,
                        )
                        + "\n",
                        encoding="utf-8",
                    )
                except OSError:
                    pass
            raise
        finally:
            if not success_ready:
                if "version_preflight" in state:
                    print(
                        "Torch version preflight: "
                        + json.dumps(state["version_preflight"], sort_keys=True),
                        file=sys.stderr,
                        flush=True,
                    )
                print(f"Retained launcher root: {root}", file=sys.stderr, flush=True)
            finalize_launcher_root(root, cleanup_safe=success_ready)


if __name__ == "__main__":
    main()
