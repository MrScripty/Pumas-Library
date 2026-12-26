"""Private speech operations: mounting, refusals and leasing."""

import asyncio
import base64
import sys
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_validation_and_app import (  # noqa: E402
    _install_optional_dependency_stubs as _install_dependency_stubs,
    mounted_routes,
)

_install_dependency_stubs()

import audio_api  # noqa: E402
import serve  # noqa: E402
from audio_api import (  # noqa: E402
    SpeechRequest,
    TranscriptionRequest,
    synthesize_speech,
    transcribe_audio,
)
from fastapi import HTTPException  # noqa: E402
from model_manager import LoadedModel, ModelManager, ModelSlot, SlotConflict, SlotState  # noqa: E402
from test_model_manager import _FakeDeviceManager  # noqa: E402


def pcm(samples=1600):
    return {
        "encoding": "pcm_s16le",
        "sample_rate_hz": 16000,
        "channels": 1,
        "sample_count": samples,
        "data_base64": base64.b64encode(b"\x00\x00" * samples).decode("ascii"),
    }


def request(lease, disconnected=False):
    async def is_disconnected():
        return disconnected

    return SimpleNamespace(
        app=SimpleNamespace(
            state=SimpleNamespace(model_manager=SimpleNamespace(audio_lease=lease))
        ),
        is_disconnected=is_disconnected,
    )


def loaded():
    return SimpleNamespace(model="speech-model", tokenizer=None)


LEASED = []


@asynccontextmanager
async def ready_lease(_model_id, task):
    LEASED.append(task)
    yield loaded()


class AudioRouteTests(unittest.TestCase):
    def test_route_is_private_and_advertised(self):
        app = serve.create_app()
        paths = [route.path for route in mounted_routes(app)]
        self.assertIn("/api/audio/transcriptions", paths)
        self.assertIn("/api/audio/speech", paths)
        self.assertIn("audio_transcription", serve.TORCH_CAPABILITIES)
        self.assertIn("speech_generation", serve.TORCH_CAPABILITIES)

    def test_transcribes_with_the_leased_model(self):
        seen = {}

        def fake_transcribe(model, data, language, cancel):
            seen.update(model=model, bytes=len(data), language=language)
            return "ask not", "stop"

        LEASED.clear()
        payload = TranscriptionRequest(model_id="asr", audio=pcm(), language="en")
        with patch("loaders.speech_loader.transcribe", fake_transcribe):
            result = asyncio.run(transcribe_audio(payload, request(ready_lease)))
        self.assertEqual(result, {"text": "ask not", "finish_reason": "stop"})
        self.assertEqual(seen, {"model": "speech-model", "bytes": 3200, "language": "en"})
        self.assertEqual(LEASED, ["speech-recognition"])

    def test_audio_conversion_runs_off_the_event_loop(self):
        offloaded = []
        real_to_thread = asyncio.to_thread

        async def to_thread(func, *args, **kwargs):
            offloaded.append(getattr(func, "__name__", ""))
            return await real_to_thread(func, *args, **kwargs)

        payload = TranscriptionRequest(model_id="asr", audio=pcm())
        with (
            patch("loaders.speech_loader.transcribe", lambda *a: ("x", "stop")),
            patch.object(asyncio, "to_thread", to_thread),
        ):
            asyncio.run(transcribe_audio(payload, request(ready_lease)))
        self.assertIn("normalize_audio", offloaded)

    def test_refusals_carry_codes_and_reasons(self):
        @asynccontextmanager
        async def missing(*_):
            raise KeyError("asr")
            yield  # pragma: no cover

        @asynccontextmanager
        async def wrong(*_):
            raise ValueError("not audio")
            yield  # pragma: no cover

        @asynccontextmanager
        async def busy(*_):
            raise SlotConflict("runtime_busy", "Audio runtime is busy")
            yield  # pragma: no cover

        cases = (
            (
                TranscriptionRequest(model_id="asr", audio=pcm(), language="xx"),
                ready_lease,
                400,
                "invalid_request",
            ),
            (
                TranscriptionRequest(model_id="asr", audio={"encoding": "mp3"}),
                ready_lease,
                400,
                "invalid_request",
            ),
            (TranscriptionRequest(model_id="asr", audio=pcm()), missing, 503, "model_unavailable"),
            (TranscriptionRequest(model_id="asr", audio=pcm()), wrong, 400, "unsupported_model"),
            (TranscriptionRequest(model_id="asr", audio=pcm()), busy, 409, "runtime_busy"),
        )
        for payload, lease, status, code in cases:
            with self.subTest(code=code, status=status), self.assertRaises(HTTPException) as failed:
                asyncio.run(transcribe_audio(payload, request(lease)))
            self.assertEqual(failed.exception.status_code, status)
            self.assertEqual(failed.exception.detail["code"], code)
            self.assertTrue(failed.exception.detail["message"])

    def test_a_call_the_model_does_not_take_is_answered_with_its_reason(self):
        from loaders.speech_loader import SpeechCallRefused, SpeechModelFailed

        payload = TranscriptionRequest(model_id="asr", audio=pcm())
        for error, status, code in (
            (SpeechCallRefused("the reason"), 503, "package_unavailable"),
            (SpeechModelFailed("the reason"), 502, "model_failure"),
        ):
            with (
                self.subTest(code=code),
                patch("loaders.speech_loader.transcribe", side_effect=error),
                patch.object(audio_api.torch.cuda, "OutOfMemoryError", MemoryError, create=True),
                self.assertRaises(HTTPException) as failed,
            ):
                asyncio.run(transcribe_audio(payload, request(ready_lease)))
            self.assertEqual(failed.exception.status_code, status)
            self.assertEqual(failed.exception.detail, {"code": code, "message": "the reason"})

    def test_disconnect_cancels_and_discards_the_late_result(self):
        def slow(model, data, language, cancel):
            cancel.wait(5)
            return "late", "stop"

        payload = TranscriptionRequest(model_id="asr", audio=pcm())
        with patch("loaders.speech_loader.transcribe", slow):
            with self.assertRaises(HTTPException) as failed:
                asyncio.run(transcribe_audio(payload, request(ready_lease, disconnected=True)))
        self.assertEqual(failed.exception.status_code, 499)


class SpeechRouteTests(unittest.TestCase):
    def test_synthesizes_with_the_leased_model(self):
        audio = {"encoding": "pcm_f32le", "sample_rate_hz": 16000, "channels": 1}

        def fake_synthesize(model, text, speaker_id, cancel):
            return {**audio, "model": model, "text": text}

        LEASED.clear()
        payload = SpeechRequest(model_id="tts", text="hello there")
        with patch("loaders.speech_loader.synthesize", fake_synthesize):
            result = asyncio.run(synthesize_speech(payload, request(ready_lease)))
        self.assertEqual(result, {**audio, "model": "speech-model", "text": "hello there"})
        self.assertEqual(LEASED, ["speech-synthesis"])

    def test_a_model_that_fails_on_the_text_is_answered_with_the_reason(self):
        from loaders.speech_loader import SpeechModelFailed

        payload = SpeechRequest(model_id="tts", text="hello there")
        with (
            patch("loaders.speech_loader.synthesize", side_effect=SpeechModelFailed("the reason")),
            patch.object(audio_api.torch.cuda, "OutOfMemoryError", MemoryError, create=True),
            self.assertRaises(HTTPException) as failed,
        ):
            asyncio.run(synthesize_speech(payload, request(ready_lease)))
        self.assertEqual(failed.exception.status_code, 502)
        self.assertEqual(
            failed.exception.detail, {"code": "model_failure", "message": "the reason"}
        )

    def test_blank_text_and_voices_are_refused_with_reasons(self):
        for payload in (
            SpeechRequest(model_id="tts", text="   "),
            SpeechRequest(model_id="tts", text="hi", voice="female"),
        ):
            with self.subTest(payload=payload), self.assertRaises(HTTPException) as failed:
                asyncio.run(synthesize_speech(payload, request(ready_lease)))
            self.assertEqual(failed.exception.status_code, 400)
            self.assertEqual(failed.exception.detail["code"], "invalid_request")

    def test_requests_are_closed(self):
        with self.assertRaises(Exception):
            SpeechRequest(model_id="tts", text="hi", speed=1.0)


class AudioLeaseTests(unittest.IsolatedAsyncioTestCase):
    def manager_with(self, model_type):
        manager = ModelManager(device_manager=_FakeDeviceManager())
        slot = ModelSlot(
            "s1", "asr", "/models/asr", "cpu", state=SlotState.READY, model_type=model_type
        )
        slot._loaded = LoadedModel("model", None, "cpu", model_type)
        manager.slots[slot.slot_id] = slot
        return manager

    async def test_lease_admits_only_ready_slots_of_the_task_and_refuses_queued_work(self):
        manager = self.manager_with("speech-recognition")
        async with manager.audio_lease("asr", "speech-recognition") as held:
            self.assertEqual(held.model, "model")
            with self.assertRaises(SlotConflict):
                async with manager.audio_lease("asr", "speech-recognition"):
                    pass
        with self.assertRaises(KeyError):
            async with manager.audio_lease("other", "speech-recognition"):
                pass
        with self.assertRaisesRegex(ValueError, "does not generate speech"):
            async with manager.audio_lease("asr", "speech-synthesis"):
                pass
        with self.assertRaises(ValueError):
            async with self.manager_with("text-generation").audio_lease(
                "asr", "speech-recognition"
            ):
                pass
        for task in ("speech-recognition", "speech-synthesis"):
            with self.assertRaises(ValueError):
                async with self.manager_with(task).text_lease("asr"):
                    pass


if __name__ == "__main__":
    unittest.main()
