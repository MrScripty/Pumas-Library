"""Private video generation operation for the Pumas gateway.

Mounted under ``/api`` beside the image and audio operations. The request
names the loaded ``model_id``, the clip's size, frame count, optional frame
rate, steps and guidance, and a staging directory Pumas created inside ``PUMAS_TORCH_OUTPUT_ROOT``.
The sidecar writes one encoded clip there and streams NDJSON: one ``progress``
line per denoising step, then exactly one terminal ``result`` or ``error`` line.

Every refusal found before the worker starts is an ordinary HTTP error with
``detail: {code, message}``. Once the stream has begun, failures arrive as the
terminal ``error`` line.

Ownership: an operation task, not the response stream, holds the device lease.
A disconnect (or a closed stream) requests cancellation; the worker stops at
its next step checkpoint, and the operation task releases the lease only after
the worker thread has actually finished. The lease is released before the
terminal line is queued, so a caller that sends its next request on receiving
the result does not find the device still busy.
"""

import asyncio
import base64
import binascii
import io
import json
import logging
import os
import secrets
import threading
import time
from contextlib import AsyncExitStack
from pathlib import Path
from typing import Literal

import torch
from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import StreamingResponse
from pydantic import BaseModel, ConfigDict, Field, field_validator
from validation import MODEL_NAME_MAX_LENGTH

from diffusion import GenerationCancelled
from video_generation import InvalidVideoOutput, VideoRefusal, select_encoder

logger = logging.getLogger(__name__)

router = APIRouter()

OUTPUT_ROOT_ENV = "PUMAS_TORCH_OUTPUT_ROOT"
# Request-body bound on one conditioning image, matching the audio input bound.
MAX_IMAGE_BASE64_CHARS = 32 * 1024 * 1024
OUTPUT_DIR_MAX_LENGTH = 4096
POLL_SECONDS = 0.05
NDJSON = "application/x-ndjson"
# Pre-start refusal codes and their HTTP status.
REFUSAL_STATUS = {
    "invalid_request": 400,
    "unsupported_model": 400,
    "model_unavailable": 503,
    "output_unavailable": 503,
    "encoder_unavailable": 503,
    "runtime_busy": 409,
}

# Operation tasks that still hold (or are releasing) a device lease.
_operations: set[asyncio.Task] = set()


class VideoImage(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    encoding: Literal["png", "jpeg"]
    data_base64: str = Field(min_length=1, max_length=MAX_IMAGE_BASE64_CHARS)


class VideoRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    model_id: str = Field(min_length=1, max_length=MODEL_NAME_MAX_LENGTH)
    prompt: str = Field(min_length=1, max_length=4000)
    image: VideoImage | None = None
    width: int = Field(gt=0)
    height: int = Field(gt=0)
    frames: int = Field(gt=0)
    fps: int | None = Field(default=None, gt=0)
    seed: int | None = Field(default=None, ge=0, le=4294967295)
    # Sampling settings the package does not declare; omitted, the pipeline's
    # own call defaults apply. No model-specific upper bound is invented.
    steps: int | None = Field(default=None, ge=1, le=4294967295)
    guidance: float | None = Field(default=None, ge=0, allow_inf_nan=False)
    output_dir: str = Field(min_length=1, max_length=OUTPUT_DIR_MAX_LENGTH)

    @field_validator("prompt", "model_id")
    @classmethod
    def nonblank(cls, value):
        if not value.strip():
            raise ValueError("Value must not be blank")
        return value


def failure(status: int, code: str, message: str):
    """A refusal with a stable code and a caller-safe reason."""
    return HTTPException(status_code=status, detail={"code": code, "message": message})


def refusal(error: VideoRefusal) -> HTTPException:
    return failure(REFUSAL_STATUS.get(error.code, 400), error.code, error.message)


def resolve_output_dir(raw: str) -> Path:
    """Resolve the staging directory and prove it is an empty directory inside the root.

    The root and the candidate are both resolved (symlinks followed), and
    containment is a component-wise comparison of the resolved paths. The
    output root is Pumas-owned; no other actor is expected to replace its
    components while an operation runs.
    """
    configured = os.environ.get(OUTPUT_ROOT_ENV, "").strip()
    if not configured:
        raise VideoRefusal(
            "output_unavailable",
            f"This Torch runtime has no output root ({OUTPUT_ROOT_ENV}); restart it from Pumas",
        )
    try:
        root = Path(configured).resolve(strict=True)
    except (OSError, RuntimeError):
        raise VideoRefusal(
            "output_unavailable", "The configured output root does not exist"
        ) from None
    if not root.is_dir():
        raise VideoRefusal("output_unavailable", "The configured output root is not a directory")
    candidate = Path(raw)
    if not candidate.is_absolute():
        raise VideoRefusal("invalid_request", "output_dir must be an absolute path")
    try:
        resolved = candidate.resolve(strict=True)
    except (OSError, RuntimeError):
        raise VideoRefusal("invalid_request", "output_dir does not exist") from None
    if resolved == root or not resolved.is_relative_to(root):
        raise VideoRefusal(
            "invalid_request", "output_dir must be a directory inside the output root"
        )
    if not resolved.is_dir():
        raise VideoRefusal("invalid_request", "output_dir is not a directory")
    with os.scandir(resolved) as entries:
        if next(entries, None) is not None:
            raise VideoRefusal("invalid_request", "output_dir must be empty")
    return resolved


def decode_image(image: VideoImage):
    """Decode the conditioning image as the format it declares, within PIL's pixel bound."""
    try:
        data = base64.b64decode(image.data_base64, validate=True)
    except (ValueError, binascii.Error):
        raise VideoRefusal("invalid_request", "image.data_base64 is not valid base64") from None
    if base64.b64encode(data).decode("ascii") != image.data_base64:
        raise VideoRefusal("invalid_request", "image.data_base64 is not canonical base64")
    try:
        from PIL import Image, UnidentifiedImageError
    except ImportError:
        raise VideoRefusal(
            "invalid_request", "This Torch runtime cannot decode images (Pillow is missing)"
        ) from None
    expected = "PNG" if image.encoding == "png" else "JPEG"
    try:
        decoded = Image.open(io.BytesIO(data), formats=[expected])
        width, height = decoded.size
        limit = Image.MAX_IMAGE_PIXELS
        if limit is not None and width * height > limit:
            raise VideoRefusal(
                "invalid_request",
                f"image is {width}x{height}; at most {limit} pixels are decoded",
            )
        return decoded.convert("RGB")
    except VideoRefusal:
        raise
    except (UnidentifiedImageError, OSError, ValueError, Image.DecompressionBombError):
        raise VideoRefusal(
            "invalid_request", f"image is not a decodable {image.encoding.upper()} image"
        ) from None


def _is_cuda_oom(error: BaseException) -> bool:
    oom = getattr(getattr(torch, "cuda", None), "OutOfMemoryError", None)
    return isinstance(oom, type) and isinstance(error, oom)


def _line(event: dict) -> str:
    return json.dumps(event, separators=(",", ":")) + "\n"


def _defer_current_cancellation() -> None:
    task = asyncio.current_task()
    if task is not None:
        task.uncancel()


class VideoOperation:
    """One admitted generation: its worker, its lease, and its event queue."""

    def __init__(self, adapter, payload: VideoRequest, image, fps, encoder, output_dir: Path):
        self.adapter = adapter
        self.payload = payload
        self.image = image
        self.fps = fps
        self.encoder = encoder
        self.output_dir = output_dir
        self.seed = payload.seed if payload.seed is not None else secrets.randbits(32)
        self.cancel = threading.Event()
        self.events: asyncio.Queue = asyncio.Queue()
        self.task: asyncio.Task | None = None

    def start(self, lease: AsyncExitStack, clock=time.monotonic) -> None:
        loop = asyncio.get_running_loop()

        def progress(step: int, total: int) -> None:
            event = {"event": "progress", "phase": "denoising", "step": step, "total_steps": total}
            loop.call_soon_threadsafe(self.events.put_nowait, event)

        payload = self.payload
        started = clock()
        worker = asyncio.create_task(
            asyncio.to_thread(
                self.adapter.generate,
                payload.prompt,
                self.image,
                payload.width,
                payload.height,
                payload.frames,
                self.fps,
                self.seed,
                self.cancel,
                progress,
                self.encoder,
                self.output_dir,
                steps=payload.steps,
                guidance=payload.guidance,
            )
        )
        self.task = asyncio.create_task(self._own(worker, lease, started, clock))
        _operations.add(self.task)
        self.task.add_done_callback(_operations.discard)

    async def _own(self, worker: asyncio.Task, lease: AsyncExitStack, started, clock):
        owner_cancellation = None
        terminal = None
        try:
            # Poll rather than await: awaiting would let a cancellation mark the
            # wrapper done while its executor thread kept running.
            while not worker.done():
                await asyncio.sleep(POLL_SECONDS)
            terminal = self._terminal(worker, round(clock() - started, 3))
        except asyncio.CancelledError as error:
            owner_cancellation = error
            _defer_current_cancellation()
        finally:
            self.cancel.set()
            while not worker.done():
                try:
                    await asyncio.sleep(0.01)
                except asyncio.CancelledError as error:
                    owner_cancellation = owner_cancellation or error
                    _defer_current_cancellation()
            if not worker.cancelled():
                worker.exception()  # retrieve a failure nobody else observes
            # Release before publishing the terminal line (see module docstring).
            await lease.aclose()
            if terminal is None:
                terminal = {"event": "error", "code": "cancelled", "message": "Video stopped"}
            self.events.put_nowait(terminal)
        if owner_cancellation is not None:
            raise owner_cancellation

    def _terminal(self, worker: asyncio.Task, duration: float) -> dict:
        try:
            output = worker.result()
        except GenerationCancelled:
            return {"event": "error", "code": "cancelled", "message": "Video generation stopped"}
        except VideoRefusal as error:
            return {"event": "error", "code": error.code, "message": error.message}
        except ImportError as error:
            # A pipeline imported an optional package at call time that this
            # runtime lacks; name it instead of an opaque failure.
            missing = getattr(error, "name", None) or "a package the pipeline needs"
            logger.warning("Video pipeline needs a missing package", exc_info=True)
            return {
                "event": "error",
                "code": "package_unavailable",
                "message": (
                    f"The video pipeline needs {missing}, which this Torch runtime lacks; "
                    "reinstall or repair the runtime"
                ),
            }
        except InvalidVideoOutput:
            logger.warning("Video pipeline returned unusable frames", exc_info=True)
            return {
                "event": "error",
                "code": "invalid_backend_response",
                "message": "Video runtime returned unusable frames",
            }
        except Exception as error:
            if _is_cuda_oom(error):
                logger.warning("Video generation ran out of GPU memory", exc_info=True)
                torch.cuda.empty_cache()
                return {
                    "event": "error",
                    "code": "out_of_memory",
                    "message": "Insufficient GPU memory; lower the size or frames, or free memory",
                }
            logger.exception("Video generation failed")
            return {
                "event": "error",
                "code": "backend_failure",
                "message": "Video runtime failed; inspect the Pumas runtime log",
            }
        if self.cancel.is_set():
            # A late result after cancellation is discarded, not published.
            try:
                (self.output_dir / output.file).unlink()
            except FileNotFoundError:
                pass
            return {"event": "error", "code": "cancelled", "message": "Video generation stopped"}
        payload = self.payload
        return {
            "event": "result",
            "file": output.file,
            "media_type": output.media_type,
            "width": payload.width,
            "height": payload.height,
            "frames": payload.frames,
            "fps": self.fps,
            "seed": self.seed,
            "duration_seconds": duration,
            "memory_policy": self.adapter.memory_policy,
        }

    async def stream(self, request: Request):
        """NDJSON lines until the terminal one; stopping early requests cancellation."""
        terminal_sent = False
        try:
            while True:
                while self.events.empty():
                    if await request.is_disconnected():
                        self.cancel.set()
                        return
                    await asyncio.sleep(POLL_SECONDS)
                event = self.events.get_nowait()
                terminal = event["event"] != "progress"
                yield _line(event)
                if terminal:
                    terminal_sent = True
                    return
        finally:
            if not terminal_sent:
                self.cancel.set()


@router.post("/videos/generate")
async def generate_video(payload: VideoRequest, request: Request):
    try:
        output_dir = resolve_output_dir(payload.output_dir)
        image = None
        if payload.image is not None:
            image = await asyncio.to_thread(decode_image, payload.image)
        encoder = await asyncio.to_thread(select_encoder)
    except VideoRefusal as error:
        raise refusal(error) from None

    from model_manager import SlotConflict

    lease = AsyncExitStack()
    try:
        adapter = await lease.enter_async_context(
            request.app.state.model_manager.video_lease(payload.model_id)
        )
    except KeyError:
        raise failure(503, "model_unavailable", "Load the video model in Pumas first") from None
    except ValueError:
        raise failure(
            400, "unsupported_model", "Selected model does not support video generation"
        ) from None
    except SlotConflict as error:
        raise failure(409, error.code, str(error)) from None

    try:
        fps = adapter.check(
            payload.width,
            payload.height,
            payload.frames,
            payload.fps,
            image is not None,
            payload.steps,
            payload.guidance,
        )
        operation = VideoOperation(adapter, payload, image, fps, encoder, output_dir)
        operation.start(lease)
    except VideoRefusal as error:
        await lease.aclose()
        raise refusal(error) from None
    except BaseException:
        await lease.aclose()
        raise
    return StreamingResponse(operation.stream(request), media_type=NDJSON)
