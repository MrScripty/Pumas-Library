"""Private speech operations for the Pumas gateway.

Mounted under ``/api`` beside the image operation:

- ``/audio/transcriptions`` names the loaded ``model_id`` and carries one PCM
  recording as the typed model-operations contract describes it; the sidecar
  normalizes it to 16 kHz mono and returns the transcript with its finish
  reason.
- ``/audio/speech`` names the loaded ``model_id`` and the text to speak; it
  returns the audio primitive (float PCM at the model's own sample rate).

As with image generation, a disconnect requests worker cancellation, but the
device lease stays held until the worker thread has actually stopped.
"""

import asyncio
import base64
import logging
import threading
from contextlib import AsyncExitStack

import torch
from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel, ConfigDict, Field
from validation import MODEL_NAME_MAX_LENGTH

from audio_contract import LANGUAGES
from audio_input import AudioInputError, normalize_audio

logger = logging.getLogger(__name__)

router = APIRouter()

SPEECH_RECOGNITION = "speech-recognition"
SPEECH_SYNTHESIS = "speech-synthesis"
# A voice name is a runtime label; it is never a path or a URL.
VOICE_MAX_LENGTH = 128


class TranscriptionRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    model_id: str = Field(min_length=1, max_length=MODEL_NAME_MAX_LENGTH)
    audio: dict
    language: str = Field(default="en", min_length=2, max_length=8)


class SpeechRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    model_id: str = Field(min_length=1, max_length=MODEL_NAME_MAX_LENGTH)
    text: str = Field(min_length=1)
    voice: str | None = Field(default=None, min_length=1, max_length=VOICE_MAX_LENGTH)
    # A speaker the package declares in a speaker-id map; Pumas resolves the
    # caller's voice name to it.
    speaker_id: int | None = Field(default=None, ge=0)


def failure(status: int, code: str, message: str):
    """A refusal with a stable code and a caller-safe reason."""
    return HTTPException(status_code=status, detail={"code": code, "message": message})


def _defer_current_cancellation() -> None:
    task = asyncio.current_task()
    if task is not None:
        task.uncancel()


async def owned_inference(request: Request, work, *args):
    """Run one speech worker, holding the caller's lease until it stops.

    ``work`` receives ``*args`` and a cancellation event as its last argument.
    """
    from loaders.speech_loader import SpeechCancelled

    cancel = threading.Event()
    worker = asyncio.create_task(asyncio.to_thread(work, *args, cancel))
    owner_cancellation = None
    try:
        while not worker.done():
            if await request.is_disconnected():
                cancel.set()
            # Poll the worker: awaiting it would let request cancellation mark
            # the wrapper done while its executor thread kept running.
            await asyncio.sleep(0.05)
        try:
            result = worker.result()
        except SpeechCancelled:
            raise failure(499, "cancelled", "Speech inference stopped") from None
        if cancel.is_set():
            raise failure(499, "cancelled", "Speech inference stopped")
        return result
    except asyncio.CancelledError as error:
        cancel.set()
        _defer_current_cancellation()
        owner_cancellation = error
    finally:
        cancel.set()
        while not worker.done():
            try:
                await asyncio.sleep(0.01)
            except asyncio.CancelledError:
                _defer_current_cancellation()
        if not worker.cancelled():
            worker.exception()
    if owner_cancellation is not None:
        raise owner_cancellation


async def _leased(request: Request, model_id: str, task: str, run):
    """Lease the model's slot for ``task`` and map refusals to stable codes."""
    from loaders.speech_loader import SpeechCallRefused, SpeechModelFailed
    from model_manager import SlotConflict

    async with AsyncExitStack() as lease:
        try:
            loaded = await lease.enter_async_context(
                request.app.state.model_manager.audio_lease(model_id, task)
            )
        except KeyError:
            raise failure(
                503, "model_unavailable", "Load the speech model in Pumas first"
            ) from None
        except ValueError as error:
            raise failure(400, "unsupported_model", str(error)) from None
        except SlotConflict as error:
            raise failure(409, error.code, str(error)) from None
        try:
            return await run(loaded.model)
        except HTTPException:
            raise
        except torch.cuda.OutOfMemoryError as error:
            logger.warning("Speech inference ran out of GPU memory", exc_info=True)
            raise failure(
                507, "out_of_memory", "Insufficient GPU memory; free memory before retrying"
            ) from error
        except ValueError as error:
            raise failure(400, "invalid_request", str(error)) from error
        except SpeechCallRefused as error:
            # Nothing ran. The gateway passes this message on, and the next.
            raise failure(503, "package_unavailable", str(error)) from error
        except SpeechModelFailed as error:
            raise failure(502, "model_failure", str(error)) from error
        except Exception as error:
            logger.exception("Speech inference failed")
            raise failure(
                502, "backend_failure", "Speech runtime failed; inspect the Pumas runtime log"
            ) from error


@router.post("/audio/transcriptions")
async def transcribe_audio(payload: TranscriptionRequest, request: Request):
    if payload.language not in LANGUAGES:
        raise failure(
            400,
            "invalid_request",
            f"language must be one of: {', '.join(sorted(LANGUAGES))}",
        )
    try:
        # Resampling a 30 s clip is CPU work; keep it off the event loop.
        normalized = await asyncio.to_thread(normalize_audio, payload.audio)
    except AudioInputError as error:
        raise failure(400, "invalid_request", str(error)) from None
    pcm16le = base64.b64decode(normalized["data_base64"])

    async def run(speech_model):
        from loaders.speech_loader import transcribe

        text, finish_reason = await owned_inference(
            request, transcribe, speech_model, pcm16le, payload.language
        )
        return {"text": text, "finish_reason": finish_reason}

    return await _leased(request, payload.model_id, SPEECH_RECOGNITION, run)


@router.post("/audio/speech")
async def synthesize_speech(payload: SpeechRequest, request: Request):
    if not payload.text.strip():
        raise failure(400, "invalid_request", "text must not be blank")
    if payload.voice is not None:
        # Voices reach Torch as declared speaker ids, never as names.
        raise failure(
            400,
            "invalid_request",
            "Torch selects voices by speaker_id; omit voice",
        )

    async def run(speech_model):
        from loaders.speech_loader import synthesize

        return await owned_inference(
            request, synthesize, speech_model, payload.text, payload.speaker_id
        )

    return await _leased(request, payload.model_id, SPEECH_SYNTHESIS, run)
