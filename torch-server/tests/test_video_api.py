"""Private video operation: request closure, staging containment, load path and stream.

The adapter is a fake with the generation facts a video slot declares; no GPU,
model, Diffusers or ffmpeg is used. Workers run on real threads owned by the
test so lease custody across a disconnect is observed, not assumed.
"""

import asyncio
import base64
import contextvars
import functools
import io
import json
import os
import sys
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_validation_and_app import (  # noqa: E402
    _install_optional_dependency_stubs as _install_dependency_stubs,
)

_install_dependency_stubs()

import torch  # noqa: E402
from pydantic import ValidationError  # noqa: E402

import serve  # noqa: E402
import video_api  # noqa: E402
from control_api import LoadModelRequest  # noqa: E402
from diffusion import GenerationCancelled  # noqa: E402
from fastapi import HTTPException  # noqa: E402
from model_manager import LoadedModel, ModelManager, ModelSlot, SlotState  # noqa: E402
from test_model_manager import _FakeDeviceManager  # noqa: E402
from video_api import VideoRequest, decode_image, generate_video, resolve_output_dir  # noqa: E402
from video_generation import (  # noqa: E402
    DIFFUSERS_VIDEO,
    GenerationFacts,
    VideoEncoder,
    VideoOutput,
    VideoRefusal,
    check_request,
)

try:
    from PIL import Image
except ModuleNotFoundError:
    Image = None


def _run_with_test_executor(coroutine):
    """Keep real generation threads owned by the test, outside Runner teardown."""
    with ThreadPoolExecutor(max_workers=4) as executor:

        async def to_thread(func, *args, **kwargs):
            context = contextvars.copy_context()
            call = functools.partial(context.run, func, *args, **kwargs)
            return await asyncio.get_running_loop().run_in_executor(executor, call)

        with patch.object(asyncio, "to_thread", new=to_thread):
            return asyncio.run(coroutine)


FACTS = GenerationFacts(
    dimension_multiple=32,
    frame_multiple=4,
    accepts_image=False,
    default_fps=24,
    default_frames=81,
    default_width=832,
    default_height=480,
    default_steps=3,
    fps_parameter=None,
    sampling_parameters=frozenset({"num_inference_steps"}),
)
ENCODER = VideoEncoder("ffmpeg", (), "mp4", "video/mp4", "video.mp4")


class FakeAdapter:
    memory_policy = "model_cpu_offload"
    facts = FACTS

    def __init__(self, generate):
        self.generate = generate

    def check(self, width, height, frames, fps, has_image, steps=None, guidance=None):
        return check_request(self.facts, width, height, frames, fps, has_image, steps, guidance)


def three_steps(
    prompt, image, width, height, frames, fps, seed, cancel, progress, encoder, out, **_options
):
    for step in range(1, 4):
        progress(step, 3)
    (out / encoder.file_name).write_bytes(b"clip")
    return VideoOutput(file=encoder.file_name, media_type=encoder.media_type)


def body(**overrides):
    values = dict(model_id="video-model", prompt="a fox", width=64, height=32, frames=5, seed=9)
    values.update(overrides)
    return values


class Staging:
    """An output root in the environment plus one empty staging directory."""

    def __enter__(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name).resolve()
        self.staging = self.root / "stage-1"
        self.staging.mkdir()
        self.env = patch.dict(os.environ, {video_api.OUTPUT_ROOT_ENV: str(self.root)})
        self.env.start()
        return self

    def __exit__(self, *_exc):
        self.env.stop()
        self.directory.cleanup()


def manager_with(adapter, model_type=DIFFUSERS_VIDEO):
    manager = ModelManager(device_manager=_FakeDeviceManager(), max_loaded_models=2)
    manager.slots["fixture"] = ModelSlot(
        slot_id="fixture",
        model_name="video-model",
        model_path="/models/video",
        device="cpu",
        state=SlotState.READY,
        model_type=model_type,
        _loaded=LoadedModel(adapter, None, torch.device("cpu"), model_type),
    )
    return manager


def request_for(manager, disconnected=lambda: False):
    async def is_disconnected():
        return disconnected()

    return SimpleNamespace(
        app=SimpleNamespace(state=SimpleNamespace(model_manager=manager)),
        is_disconnected=is_disconnected,
    )


async def lines(response):
    return [json.loads(line) async for line in response.body_iterator]


class RequestClosureTests(unittest.TestCase):
    def test_valid_request_and_optional_fields(self):
        payload = VideoRequest(
            **body(output_dir="/tmp/x", fps=16, image={"encoding": "png", "data_base64": "AA=="})
        )
        self.assertEqual((payload.fps, payload.image.encoding), (16, "png"))
        self.assertIsNone(VideoRequest(**body(output_dir="/tmp/x", seed=None)).seed)
        sampled = VideoRequest(**body(output_dir="/tmp/x", steps=8, guidance=3.5))
        self.assertEqual((sampled.steps, sampled.guidance), (8, 3.5))
        self.assertEqual(VideoRequest(**body(output_dir="/tmp/x", guidance=0)).guidance, 0.0)
        omitted = VideoRequest(**body(output_dir="/tmp/x"))
        self.assertEqual((omitted.steps, omitted.guidance), (None, None))

    def test_steps_and_guidance_are_bounded_and_finite(self):
        cases = {
            "zero steps": body(output_dir="/x", steps=0),
            "steps above 32 bits": body(output_dir="/x", steps=2**32),
            "string steps": body(output_dir="/x", steps="8"),
            "fractional steps": body(output_dir="/x", steps=8.5),
            "negative guidance": body(output_dir="/x", guidance=-0.5),
            "nan guidance": body(output_dir="/x", guidance=float("nan")),
            "infinite guidance": body(output_dir="/x", guidance=float("inf")),
            "string guidance": body(output_dir="/x", guidance="3"),
        }
        for name, values in cases.items():
            with self.subTest(name), self.assertRaises(ValidationError):
                VideoRequest(**values)

    def test_closed_strict_fields_are_refused(self):
        cases = {
            "unknown field": body(output_dir="/x", cfg=4),
            "blank prompt": body(output_dir="/x", prompt="   "),
            "long prompt": body(output_dir="/x", prompt="x" * 4001),
            "seed above 32 bits": body(output_dir="/x", seed=2**32),
            "negative seed": body(output_dir="/x", seed=-1),
            "string number": body(output_dir="/x", width="64"),
            "zero frames": body(output_dir="/x", frames=0),
            "zero fps": body(output_dir="/x", fps=0),
            "missing output_dir": body(),
            "image encoding": body(output_dir="/x", image={"encoding": "gif", "data_base64": "A"}),
            "image extra": body(
                output_dir="/x", image={"encoding": "png", "data_base64": "A", "x": 1}
            ),
        }
        for name, values in cases.items():
            with self.subTest(name), self.assertRaises(ValidationError):
                VideoRequest(**values)


class OutputDirectoryTests(unittest.TestCase):
    def refused(self, raw):
        with self.assertRaises(VideoRefusal) as refused:
            resolve_output_dir(raw)
        return refused.exception

    def test_unset_root_is_output_unavailable(self):
        with patch.dict(os.environ, {video_api.OUTPUT_ROOT_ENV: ""}):
            self.assertEqual(self.refused("/tmp").code, "output_unavailable")

    def test_empty_directory_inside_the_root_is_accepted(self):
        with Staging() as staging:
            self.assertEqual(resolve_output_dir(str(staging.staging)), staging.staging)

    def test_escapes_and_unusable_directories_are_invalid(self):
        with Staging() as staging, tempfile.TemporaryDirectory() as outside:
            sibling = Path(str(staging.root) + "-backup")
            sibling.mkdir()
            self.addCleanup(sibling.rmdir)
            escape = staging.root / "escape"
            escape.symlink_to(outside, target_is_directory=True)
            full = staging.root / "full"
            full.mkdir()
            (full / "old.mp4").write_bytes(b"")
            cases = {
                "outside": outside,
                "sibling prefix": str(sibling),
                "symlink escape": str(escape),
                "traversal": f"{staging.staging}/../../{Path(outside).name}",
                "root itself": str(staging.root),
                "relative": "stage-1",
                "missing": str(staging.root / "absent"),
                "not empty": str(full),
                "file": str(full / "old.mp4"),
            }
            for name, raw in cases.items():
                with self.subTest(name):
                    self.assertEqual(self.refused(raw).code, "invalid_request")

    def test_symlink_that_stays_inside_the_root_resolves(self):
        with Staging() as staging:
            link = staging.root / "link"
            link.symlink_to(staging.staging, target_is_directory=True)
            self.assertEqual(resolve_output_dir(str(link)), staging.staging)


@unittest.skipIf(Image is None, "Pillow is not installed")
class ImageDecodingTests(unittest.TestCase):
    def encoded(self, fmt):
        output = io.BytesIO()
        Image.new("RGBA", (8, 4)).save(output, format=fmt)
        return base64.b64encode(output.getvalue()).decode("ascii")

    def test_declared_format_decodes_to_rgb(self):
        image = decode_image(video_api.VideoImage(encoding="png", data_base64=self.encoded("PNG")))
        self.assertEqual((image.mode, image.size), ("RGB", (8, 4)))

    def test_mismatched_or_noncanonical_data_is_invalid(self):
        for image in (
            video_api.VideoImage(encoding="jpeg", data_base64=self.encoded("PNG")),
            video_api.VideoImage(encoding="png", data_base64="not base64!"),
        ):
            with self.subTest(image.encoding), self.assertRaises(VideoRefusal) as refused:
                decode_image(image)
            self.assertEqual(refused.exception.code, "invalid_request")


class LoadPathTests(unittest.TestCase):
    def test_load_request_accepts_a_video_package_alone(self):
        with tempfile.TemporaryDirectory() as package:
            accepted = LoadModelRequest(
                model_path=package, model_name="video-model", model_type="diffusers-video"
            )
            self.assertEqual(accepted.model_type, DIFFUSERS_VIDEO)
            with self.assertRaises(ValidationError):
                LoadModelRequest(
                    model_path=package,
                    model_name="video-model",
                    model_type="diffusers-video",
                    pipeline_path=package,
                )

    def test_manager_loads_through_the_video_adapter_and_reports_its_facts(self):
        manager = ModelManager(device_manager=_FakeDeviceManager(), max_loaded_models=2)
        adapter = FakeAdapter(three_steps)
        seen = {}

        def load_video(model_path, device):
            seen["path"] = model_path
            return LoadedModel(adapter, None, device, DIFFUSERS_VIDEO)

        manager._load_video = load_video
        slot = asyncio.run(manager.load("/models/video", "video-model", model_type=DIFFUSERS_VIDEO))
        self.assertEqual(seen["path"], "/models/video")
        reported = slot.to_dict()
        self.assertEqual(reported["model_type"], DIFFUSERS_VIDEO)
        self.assertEqual(reported["generation"], FACTS.to_dict())
        self.assertEqual(reported["generation"]["memory_policy"], "model_cpu_offload")

    def test_other_slots_report_no_generation_facts(self):
        slot = ModelSlot("s", "text", "/m", "cpu", SlotState.READY, model_type="text-generation")
        self.assertNotIn("generation", slot.to_dict())

    def test_route_is_private_and_capability_follows_diffusers(self):
        app = serve.create_app()
        self.assertIn("/api/videos/generate", [route.path for route in app.routes])
        with patch.object(serve, "_installed", side_effect=lambda name: name == "diffusers"):
            self.assertIn("video_generation", serve.torch_capabilities())
        with patch.object(serve, "_installed", return_value=False):
            self.assertNotIn("video_generation", serve.torch_capabilities())


class PreStartRefusalTests(unittest.TestCase):
    def refusal(self, manager, payload, encoder=ENCODER):
        def select():
            if isinstance(encoder, VideoRefusal):
                raise encoder
            return encoder

        with patch.object(video_api, "select_encoder", select):
            with self.assertRaises(HTTPException) as refused:
                _run_with_test_executor(generate_video(payload, request_for(manager)))
        self.assertFalse(manager._get_device_lock("cpu").locked())
        return refused.exception.status_code, refused.exception.detail["code"]

    def test_refusals_are_http_errors_with_codes(self):
        with Staging() as staging:
            ok = dict(output_dir=str(staging.staging))
            video = manager_with(FakeAdapter(three_steps))
            text = manager_with(FakeAdapter(three_steps), model_type="text-generation")
            cases = (
                (video, body(**ok, model_id="absent"), ENCODER, (503, "model_unavailable")),
                (text, body(**ok), ENCODER, (400, "unsupported_model")),
                (video, body(**ok, width=60), ENCODER, (400, "invalid_request")),
                (video, body(**ok, frames=6), ENCODER, (400, "invalid_request")),
                # The fake pipeline takes num_inference_steps but no guidance_scale.
                (video, body(**ok, guidance=3.0), ENCODER, (400, "invalid_request")),
                (
                    video,
                    body(**ok),
                    VideoRefusal("encoder_unavailable", "no ffmpeg"),
                    (503, "encoder_unavailable"),
                ),
                (video, body(output_dir="/"), ENCODER, (400, "invalid_request")),
            )
            for manager, values, encoder, expected in cases:
                with self.subTest(expected=expected, values=values):
                    self.assertEqual(
                        self.refusal(manager, VideoRequest(**values), encoder), expected
                    )

    def test_busy_device_is_runtime_busy(self):
        manager = manager_with(FakeAdapter(three_steps))

        async def exercise(payload):
            async with manager._get_device_lock("cpu"):
                with patch.object(video_api, "select_encoder", lambda: ENCODER):
                    with self.assertRaises(HTTPException) as busy:
                        await generate_video(payload, request_for(manager))
            return busy.exception

        with Staging() as staging:
            error = _run_with_test_executor(
                exercise(VideoRequest(**body(output_dir=str(staging.staging))))
            )
        self.assertEqual((error.status_code, error.detail["code"]), (409, "runtime_busy"))

    def test_missing_output_root_is_output_unavailable(self):
        manager = manager_with(FakeAdapter(three_steps))
        with patch.dict(os.environ, {video_api.OUTPUT_ROOT_ENV: ""}):
            payload = VideoRequest(**body(output_dir="/tmp"))
            self.assertEqual(self.refusal(manager, payload), (503, "output_unavailable"))


class StreamTests(unittest.TestCase):
    def stream(self, generate, disconnected=lambda: False, **options):
        manager = manager_with(FakeAdapter(generate))

        async def exercise(payload):
            with patch.object(video_api, "select_encoder", lambda: ENCODER):
                response = await generate_video(payload, request_for(manager, disconnected))
            events = await lines(response)
            await asyncio.gather(*video_api._operations)
            return response, events

        with Staging() as staging:
            payload = VideoRequest(**body(output_dir=str(staging.staging), **options))
            response, events = _run_with_test_executor(exercise(payload))
            files = sorted(path.name for path in staging.staging.iterdir())
        self.assertFalse(manager._get_device_lock("cpu").locked())
        return response, events, files

    def test_requested_steps_reach_the_adapter_and_omitted_options_stay_unset(self):
        seen = []

        def record(*args, **options):
            seen.append(options)
            return three_steps(*args)

        self.stream(record, steps=8)
        self.stream(record)
        self.assertEqual(seen, [{"steps": 8, "guidance": None}, {"steps": None, "guidance": None}])

    def test_progress_then_exactly_one_result(self):
        response, events, files = self.stream(three_steps)
        self.assertEqual(response.media_type, "application/x-ndjson")
        self.assertEqual(
            events[:3],
            [
                {"event": "progress", "phase": "denoising", "step": step, "total_steps": 3}
                for step in (1, 2, 3)
            ],
        )
        result = events[3]
        duration = result.pop("duration_seconds")
        self.assertIsInstance(duration, float)
        self.assertEqual(
            result,
            {
                "event": "result",
                "file": "video.mp4",
                "media_type": "video/mp4",
                "width": 64,
                "height": 32,
                "frames": 5,
                "fps": 24,
                "seed": 9,
                "memory_policy": "model_cpu_offload",
            },
        )
        self.assertEqual(len(events), 4)
        self.assertEqual(files, ["video.mp4"])

    def test_failure_after_start_is_the_terminal_error_line(self):
        def fails(*args, **_options):
            args[8](1, 3)
            raise RuntimeError("/private/path exploded")

        _response, events, files = self.stream(fails)
        self.assertEqual(events[0]["event"], "progress")
        self.assertEqual(
            events[1],
            {
                "event": "error",
                "code": "backend_failure",
                "message": "Video runtime failed; inspect the Pumas runtime log",
            },
        )
        self.assertEqual(len(events), 2)
        self.assertEqual(files, [])

    def test_missing_call_time_package_is_named(self):
        def fails(*_args, **_options):
            raise ImportError("PyAV is required", name="av")

        _response, events, files = self.stream(fails)
        self.assertEqual(events[-1]["code"], "package_unavailable")
        self.assertIn("needs av", events[-1]["message"])
        self.assertEqual(files, [])

    def test_out_of_memory_after_start_is_typed(self):
        oom = type("OutOfMemoryError", (RuntimeError,), {})

        def fails(*_args, **_options):
            raise oom("CUDA out of memory")

        with (
            patch.object(torch.cuda, "OutOfMemoryError", oom, create=True),
            patch.object(torch.cuda, "empty_cache", lambda: None, create=True),
        ):
            _response, events, _files = self.stream(fails)
        self.assertEqual(events[-1]["code"], "out_of_memory")

    def test_disconnect_cancels_and_the_lease_waits_for_the_worker(self):
        first_step = threading.Event()
        release = threading.Event()
        observed = {}
        manager = manager_with(FakeAdapter(None))

        def blocked(
            prompt,
            image,
            width,
            height,
            frames,
            fps,
            seed,
            cancel,
            progress,
            encoder,
            out,
            **_options,
        ):
            progress(1, 3)
            first_step.set()
            release.wait(5)
            observed["cancel_seen"] = cancel.is_set()
            # A late result after cancellation must not be published.
            (out / encoder.file_name).write_bytes(b"late")
            return VideoOutput(file=encoder.file_name, media_type=encoder.media_type)

        manager.slots["fixture"]._loaded.model.generate = blocked
        gone = threading.Event()

        async def exercise(payload):
            with patch.object(video_api, "select_encoder", lambda: ENCODER):
                response = await generate_video(payload, request_for(manager, gone.is_set))
            stream = response.body_iterator
            first = json.loads(await stream.__anext__())
            self.assertTrue(await asyncio.to_thread(first_step.wait, 3))
            gone.set()
            with self.assertRaises(StopAsyncIteration):
                await stream.__anext__()
            (operation,) = video_api._operations
            await asyncio.sleep(0.2)
            # Disconnected and cancelled, but the worker has not stopped yet.
            self.assertTrue(manager._get_device_lock("cpu").locked())
            self.assertFalse(operation.done())
            release.set()
            await asyncio.wait_for(operation, 5)
            self.assertFalse(manager._get_device_lock("cpu").locked())
            return first

        with Staging() as staging:
            payload = VideoRequest(**body(output_dir=str(staging.staging)))
            first = _run_with_test_executor(exercise(payload))
            files = list(staging.staging.iterdir())
        self.assertEqual(first["event"], "progress")
        self.assertTrue(observed["cancel_seen"])
        self.assertEqual(files, [])

    def test_worker_cancellation_is_reported_as_cancelled(self):
        def cancelled(*_args, **_options):
            raise GenerationCancelled("Generation cancelled")

        _response, events, _files = self.stream(cancelled)
        self.assertEqual(
            events, [{"event": "error", "code": "cancelled", "message": "Video generation stopped"}]
        )

    def test_next_request_after_a_result_finds_the_device_free(self):
        manager = manager_with(FakeAdapter(three_steps))

        async def exercise(first_dir, second_dir):
            with patch.object(video_api, "select_encoder", lambda: ENCODER):
                first = await generate_video(
                    VideoRequest(**body(output_dir=first_dir)), request_for(manager)
                )
                events = await lines(first)
                # No wait on the operation task: the lease is already released.
                second = await generate_video(
                    VideoRequest(**body(output_dir=second_dir)), request_for(manager)
                )
                events += await lines(second)
            await asyncio.gather(*video_api._operations)
            return events

        with Staging() as staging:
            second_dir = staging.root / "stage-2"
            second_dir.mkdir()
            events = _run_with_test_executor(exercise(str(staging.staging), str(second_dir)))
        self.assertEqual([event["event"] for event in events].count("result"), 2)


if __name__ == "__main__":
    unittest.main()
