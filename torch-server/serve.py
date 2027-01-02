"""Torch Inference Server - Entry Point.

Starts a FastAPI server that provides:
  - /v1/*   a private, OpenAI-shaped text subset (models, chat and
            completions, whole or streamed); clients use the Pumas /v1
            gateway, not this server
  - /api/*  Pumas control endpoints (load/unload/status/devices)
            plus the private image, speech and video provider operations
  - /health Health check endpoint

When the launcher sets PUMAS_TORCH_API_TOKEN, every route except /health
requires it. When it sets PUMAS_TORCH_PARENT_PID, the server exits once that
process is gone, so a crashed launcher never leaves a GPU-holding orphan.
"""

import argparse
import logging
import os
import signal
import sys
import threading
import time

import psutil
import uvicorn
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse

from audio_api import router as audio_router
from text_api import router as text_router
from control_api import router as control_router
from device_manager import DeviceManager
from model_manager import ModelManager
from image_api import router as image_router
from openai_api import router as openai_router
from video_api import router as video_router
from validation import (
    configured_api_token,
    configured_parent_pid,
    extract_bearer_token,
    is_loopback_host,
    token_matches,
    validate_api_port,
    validate_bind_host,
    validate_max_loaded_models,
)

logger = logging.getLogger(__name__)
TORCH_PROTOCOL = 3
# image_sampling: image requests take steps and guidance.
TORCH_CAPABILITIES = (
    "image_generation",
    "image_sampling",
    "audio_transcription",
    "speech_generation",
)
# Text models need only Transformers and Jinja; installs that carry them
# advertise embeddings, rerank and generation (probed once at startup).
TEXT_CAPABILITIES = ("text_embedding", "rerank", "text_generation")
# The generic video adapter needs Diffusers; installs that carry it advertise
# video generation. Encoding needs the host ffmpeg, checked per request.
VIDEO_CAPABILITIES = ("video_generation",)


def _installed(name: str) -> bool:
    import importlib.util

    if name in sys.modules:
        return True
    try:
        return importlib.util.find_spec(name) is not None
    except (ImportError, ValueError):
        return False


def torch_capabilities() -> tuple[str, ...]:
    text = all(_installed(name) for name in ("transformers", "jinja2"))
    video = _installed("diffusers")
    return (
        TORCH_CAPABILITIES
        + (TEXT_CAPABILITIES if text else ())
        + (VIDEO_CAPABILITIES if video else ())
    )


PARENT_POLL_SECONDS = 1.0
# After asking uvicorn to stop, wait this long for in-flight workers to observe
# their disconnect before forcing exit.
ORPHAN_SHUTDOWN_GRACE_SECONDS = 10.0


def create_app(host: str = "127.0.0.1", port: int = 8400, max_models: int = 4) -> FastAPI:
    """Create and configure the FastAPI application."""
    lan_access = not is_loopback_host(host)
    host = validate_bind_host(host, lan_access=lan_access)
    port = validate_api_port(port)
    max_models = validate_max_loaded_models(max_models)
    api_token = configured_api_token()

    device_manager = DeviceManager()
    model_manager = ModelManager(
        device_manager=device_manager,
        max_loaded_models=max_models,
    )
    app = FastAPI(title="Torch Inference Server", version="0.1.0")

    # Store managers in app state for access by route handlers
    app.state.model_manager = model_manager
    app.state.device_manager = device_manager
    app.state.config = {
        "host": host,
        "api_port": port,
        "max_loaded_models": max_models,
        "lan_access": lan_access,
    }

    if lan_access:
        logger.warning("Torch server LAN access enabled on %s:%s", host, port)

    if api_token:
        app.add_middleware(TokenAuth, api_token=api_token)

    app.include_router(openai_router, prefix="/v1")
    app.include_router(control_router, prefix="/api")
    app.include_router(image_router, prefix="/api")
    app.include_router(audio_router, prefix="/api")
    app.include_router(text_router, prefix="/api")
    app.include_router(video_router, prefix="/api")
    capabilities = list(torch_capabilities())

    @app.get("/health")
    async def health_check():
        return {
            "status": "ok",
            "protocol": TORCH_PROTOCOL,
            "capabilities": capabilities,
        }

    return app


class TokenAuth:
    """Requires the launcher's token on every route but /health.

    Plain ASGI: behind Starlette's ``BaseHTTPMiddleware`` a route's
    ``request.is_disconnected()`` is never true, and work goes on for a caller
    that has left.
    """

    def __init__(self, app, api_token: str):
        self.app = app
        self.api_token = api_token

    async def __call__(self, scope, receive, send) -> None:
        # The path the router matches.
        if scope["type"] == "http" and scope["path"] != "/health":
            headers = Request(scope).headers
            provided_token = headers.get("x-pumas-torch-token")
            if provided_token is None:
                provided_token = extract_bearer_token(headers.get("authorization"))
            if not token_matches(provided_token, self.api_token):
                refusal = JSONResponse(
                    status_code=401,
                    content={
                        "detail": {
                            "code": "unauthorized",
                            "message": "Missing or invalid x-pumas-torch-token header",
                        }
                    },
                )
                await refusal(scope, receive, send)
                return
        await self.app(scope, receive, send)


class ParentWatch:
    """Identity of the launcher process: its pid plus its start time.

    The start time guards against pid reuse after the launcher has exited.
    """

    def __init__(self, pid: int):
        self.pid = pid
        self.direct_parent = os.getppid() == pid
        self.create_time = psutil.Process(pid).create_time()

    def alive(self) -> bool:
        # A reparented child sees a different getppid() immediately on POSIX.
        if self.direct_parent and os.name != "nt" and os.getppid() != self.pid:
            return False
        try:
            return psutil.Process(self.pid).create_time() == self.create_time
        except psutil.Error:
            return False


def _stop_orphaned_server() -> None:
    logger.warning("Launcher process exited; stopping the Torch server")
    os.kill(os.getpid(), signal.SIGTERM)
    time.sleep(ORPHAN_SHUTDOWN_GRACE_SECONDS)
    logger.error("Torch server did not stop after its launcher exited; forcing exit")
    os._exit(1)


def start_parent_watchdog(
    parent_pid: int,
    *,
    interval: float = PARENT_POLL_SECONDS,
    on_orphaned=_stop_orphaned_server,
) -> threading.Thread:
    """Poll the launcher's identity and call ``on_orphaned`` once it is gone.

    Polling is used instead of PR_SET_PDEATHSIG because that signal follows
    the launcher thread that spawned us, and the Rust runtime may retire that
    thread while the launcher process lives on.
    """
    try:
        watch = ParentWatch(parent_pid)
    except psutil.Error:
        watch = None

    def run() -> None:
        while watch is not None and watch.alive():
            time.sleep(interval)
        on_orphaned()

    thread = threading.Thread(target=run, name="pumas-parent-watchdog", daemon=True)
    thread.start()
    return thread


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Torch Inference Server")
    parser.add_argument("--host", default="127.0.0.1", help="Bind address")
    parser.add_argument("--port", type=int, default=8400, help="Listen port")
    parser.add_argument("--max-models", type=int, default=4, help="Max concurrent loaded models")
    return parser.parse_args()


if __name__ == "__main__":
    args = parse_args()
    try:
        parent_pid = configured_parent_pid()
        application = create_app(host=args.host, port=args.port, max_models=args.max_models)
    except ValueError as exc:
        print(f"Invalid Torch server configuration: {exc}", file=sys.stderr)
        sys.exit(2)
    if parent_pid is not None:
        start_parent_watchdog(parent_pid)
    uvicorn.run(application, host=args.host, port=args.port, log_level="info")
