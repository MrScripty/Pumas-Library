#!/usr/bin/env python3
"""Import one model from a real S3-compatible prefix into a disposable Pumas root.

Starts the given `pumas-rpc` binary with an isolated launcher root, submits
`start_s3_prefix_import`, waits for the terminal result and checks that the
model is listed by `get_models`. Prints a JSON evidence record. It never
touches the real library and never prints credentials.

Examples (credentials come from the environment, never the command line):

  # Local MinIO, path-style, explicit keys from MINIO_ROOT_USER/PASSWORD
  qualify-s3-prefix-live.py --binary rust/target/release/pumas-rpc \
      --root /tmp/pumas-s3-test --uri s3://models/harrier/ \
      --endpoint http://127.0.0.1:9000 --addressing path --allow-loopback-http \
      --credentials explicit-env --access-key-env MINIO_ROOT_USER \
      --secret-key-env MINIO_ROOT_PASSWORD --family gemma3 --name harrier

  # AWS S3 with the standard credential chain (env, profile, SSO, IMDS)
  qualify-s3-prefix-live.py --binary ... --root ... --uri s3://BUCKET/PREFIX/ \
      --region eu-west-1 --credentials default_chain --family F --name N

  # Cloudflare R2 / Backblaze B2 / Wasabi: --endpoint https://... --addressing path
  #   --region auto|<region> --credentials profile:NAME (or explicit-env)
"""

import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import threading
import time
import urllib.request
import uuid


def credentials(args):
    mode = args.credentials
    if mode in ("anonymous", "default_chain"):
        return {"mode": mode}
    if mode.startswith("profile:"):
        return {"mode": "profile", "profile": mode.split(":", 1)[1]}
    if mode == "explicit-env":
        value = {
            "mode": "explicit",
            "access_key_id": os.environ[args.access_key_env],
            "secret_access_key": os.environ[args.secret_key_env],
            "session_token": os.environ.get(args.session_token_env)
            if args.session_token_env
            else None,
        }
        return value
    raise SystemExit(f"unknown credential mode {mode}")


class Rpc:
    def __init__(self, binary, root, inherit_aws_env):
        root.mkdir(parents=True, exist_ok=True)
        (root / "config").mkdir(exist_ok=True)
        env = dict(
            os.environ,
            XDG_CONFIG_HOME=str(root / "config"),
            XDG_CACHE_HOME=str(root / "cache"),
            HF_HOME=str(root / "hf"),
            ORT_SKIP_DOWNLOAD="1",
        )
        if not inherit_aws_env:
            for name in list(env):
                if name.startswith("AWS_"):
                    env.pop(name)
        env.pop("PUMAS_GITHUB_TOKEN", None)
        if os.name == "posix" and os.uname().sysname == "Linux":
            # The product binary reads saved tokens from the OS keychain (ADR
            # 0016); an unreachable session bus keeps it from the user's.
            env["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
            env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-qualification-bus"
        ready = queue.Queue()
        self.stderr = (root / "stderr.log").open("w")
        self.child = subprocess.Popen(
            [str(binary), "--launcher-root", str(root), "--port", "0"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
            text=True,
        )

        def capture():
            with (root / "stdout.log").open("w") as log:
                for line in self.child.stdout:
                    log.write(line)
                    log.flush()
                    if line.startswith("RPC_PORT="):
                        ready.put(int(line.split("=", 1)[1]))

        threading.Thread(target=capture, daemon=True).start()
        self.base = f"http://127.0.0.1:{ready.get(timeout=60)}/rpc"

    def call(self, method, params):
        request = urllib.request.Request(
            self.base,
            data=json.dumps(
                {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
            ).encode(),
            headers={"Content-Type": "application/json"},
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(request, timeout=30) as response:
            return json.load(response)

    def close(self):
        if self.child.poll() is None:
            try:
                self.call("shutdown", {})
                self.child.wait(timeout=60)
            except Exception:
                self.child.terminate()
                self.child.wait(timeout=30)
        self.stderr.close()


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--root", type=Path, required=True, help="disposable launcher root")
    parser.add_argument("--uri", required=True)
    parser.add_argument("--endpoint")
    parser.add_argument("--region")
    parser.add_argument("--addressing", choices=["path", "virtual_hosted"])
    parser.add_argument("--allow-loopback-http", action="store_true")
    parser.add_argument("--primary")
    parser.add_argument(
        "--credentials",
        default="anonymous",
        help="anonymous | default_chain | profile:NAME | explicit-env",
    )
    parser.add_argument("--access-key-env", default="AWS_ACCESS_KEY_ID")
    parser.add_argument("--secret-key-env", default="AWS_SECRET_ACCESS_KEY")
    parser.add_argument("--session-token-env")
    parser.add_argument("--family", required=True)
    parser.add_argument("--name", required=True)
    parser.add_argument("--model-type", help="optional model-type hint, e.g. embedding")
    parser.add_argument("--pipeline-tag", help="optional task hint, e.g. feature-extraction")
    parser.add_argument("--timeout", type=int, default=3600)
    parser.add_argument("--expect-failure", help="substring expected in the failure message")
    args = parser.parse_args()

    params = {
        "operation_id": str(uuid.uuid4()),
        "uri": args.uri,
        "family": args.family,
        "official_name": args.name,
        "credentials": credentials(args),
    }
    for key in ("endpoint", "region", "addressing", "primary", "model_type", "pipeline_tag"):
        if getattr(args, key):
            params[key] = getattr(args, key)
    if args.allow_loopback_http:
        params["allow_loopback_http"] = True

    rpc = Rpc(
        args.binary,
        args.root,
        inherit_aws_env=args.credentials in ("default_chain",)
        or args.credentials.startswith("profile:"),
    )
    started = time.monotonic()
    evidence = {
        "uri": args.uri,
        "endpoint": args.endpoint or "aws",
        "credential_mode": params["credentials"]["mode"],
    }
    try:
        admitted = rpc.call("start_s3_prefix_import", params)
        evidence["admission"] = admitted.get("result", admitted.get("error"))
        if admitted.get("result", {}).get("status") != "running":
            raise SystemExit(json.dumps(evidence, indent=2))
        last = None
        samples = []
        while time.monotonic() - started < args.timeout:
            observed = rpc.call(
                "get_s3_model_bundle_import", {"operation_id": params["operation_id"]}
            )["result"]
            last = observed
            progress = observed.get("bundle_progress")
            if progress:
                samples.append(
                    (round(time.monotonic() - started, 1), progress.get("total_bytes_observed"))
                )
            if observed["outcome"]["status"] == "finished":
                break
            time.sleep(1)
        evidence["elapsed_seconds"] = round(time.monotonic() - started, 1)
        evidence["result"] = last["outcome"].get("result") if last else None
        evidence["progress_samples"] = samples[:: max(1, len(samples) // 20)]
        result = evidence["result"] or {}
        if args.expect_failure:
            message = json.dumps(result)
            evidence["expected_failure_observed"] = (
                result.get("status") == "failed" and args.expect_failure in message
            )
        elif result.get("status") == "completed":
            models = rpc.call("get_models", {})["result"]
            listed = json.dumps(models)
            evidence["model_listed"] = result["model_id"] in listed
            model_dir = args.root / "shared-resources" / "models" / result["model_id"]
            metadata = model_dir / "metadata.json"
            if metadata.is_file():
                record = json.loads(metadata.read_text())
                evidence["record"] = {
                    key: record.get(key)
                    for key in (
                        "model_type",
                        "pipeline_tag",
                        "task_type_primary",
                        "model_type_resolution_source",
                        "model_type_resolution_confidence",
                        "pending_online_lookup",
                        "match_source",
                    )
                }
                hf = record.get("huggingface_evidence") or {}
                evidence["record"]["requested"] = {
                    "model_type": hf.get("requested_model_type"),
                    "pipeline_tag": hf.get("requested_pipeline_tag"),
                }
            if model_dir.is_dir():
                evidence["published_files"] = sorted(
                    (str(path.relative_to(model_dir)), path.stat().st_size)
                    for path in model_dir.rglob("*")
                    if path.is_file()
                )
    finally:
        rpc.close()
    print(json.dumps(evidence, indent=2))
    ok = (
        evidence.get("expected_failure_observed")
        if args.expect_failure
        else evidence.get("model_listed")
    )
    raise SystemExit(0 if ok else 1)


if __name__ == "__main__":
    main()
