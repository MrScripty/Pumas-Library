"""Generic Diffusers video adapter: declarations, facts, request rules and encoding.

No GPU, model or Diffusers install: the libraries are fake modules standing in
for what the installed packages export, and pipelines are fake objects with the
attributes and call signatures Diffusers pipelines declare.
"""

import contextlib
import json
import shutil
import sys
import tempfile
import threading
import types
import unittest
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

import video_generation  # noqa: E402
from diffusion import GenerationCancelled  # noqa: E402
from validation import ModelLoadRefusal  # noqa: E402
from video_generation import (  # noqa: E402
    GenerationFacts,
    InvalidVideoOutput,
    VideoEncoder,
    VideoRefusal,
    check_request,
    derive_generation_facts,
    encode_frames,
    listed_encoders,
    load_video_pipeline,
    require_safetensors_components,
    select_encoder,
    to_uint8_frames,
    validate_video_index,
)

try:
    import numpy as np
except ModuleNotFoundError:  # pragma: no cover - numpy is in the dev lock
    np = None


def fake_libraries():
    diffusers = types.ModuleType("diffusers")
    transformers = types.ModuleType("transformers")

    class DiffusionPipeline:
        pass

    class WanPipeline(DiffusionPipeline):
        def __call__(
            self,
            prompt=None,
            height=480,
            width=832,
            num_frames=81,
            num_inference_steps=50,
            generator=None,
            output_type="np",
            callback_on_step_end=None,
        ):
            raise AssertionError("not called")

    class StableDiffusionPipeline(DiffusionPipeline):
        def __call__(self, prompt=None, height=512, width=512, num_inference_steps=50):
            raise AssertionError("not called")

    class VideoLookalike:
        def __call__(self, prompt=None, num_frames=81):
            raise AssertionError("not called")

    for cls in (DiffusionPipeline, WanPipeline, StableDiffusionPipeline, VideoLookalike):
        setattr(diffusers, cls.__name__, cls)
    for name in ("AutoencoderKLWan", "UniPCMultistepScheduler", "WanTransformer3DModel"):
        setattr(diffusers, name, type(name, (), {}))
    for name in ("UMT5EncoderModel", "T5TokenizerFast"):
        setattr(transformers, name, type(name, (), {}))
    return {"diffusers": diffusers, "transformers": transformers}


def wan_index(**overrides):
    index = {
        "_class_name": "WanPipeline",
        "_diffusers_version": "0.35.0",
        "boundary_ratio": None,
        "expand_timesteps": True,
        "scheduler": ["diffusers", "UniPCMultistepScheduler"],
        "text_encoder": ["transformers", "UMT5EncoderModel"],
        "tokenizer": ["transformers", "T5TokenizerFast"],
        "transformer": ["diffusers", "WanTransformer3DModel"],
        "transformer_2": [None, None],
        "vae": ["diffusers", "AutoencoderKLWan"],
    }
    index.update(overrides)
    return index


class PipelineIndexTests(unittest.TestCase):
    def refusal(self, index):
        with patch.dict(sys.modules, fake_libraries()):
            with self.assertRaises(ModelLoadRefusal) as refused:
                validate_video_index(index)
        return str(refused.exception)

    def test_declared_video_pipeline_and_components_are_accepted(self):
        with patch.dict(sys.modules, fake_libraries()):
            pipeline_class = validate_video_index(wan_index())
        self.assertEqual(pipeline_class.__name__, "WanPipeline")

    def test_component_from_another_library_is_refused(self):
        reason = self.refusal(wan_index(vae=["custom_vae", "AutoencoderKLWan"]))
        self.assertIn("custom_vae", reason)
        self.assertIn("only diffusers and transformers", reason)

    def test_component_class_the_library_does_not_export_is_refused(self):
        reason = self.refusal(wan_index(transformer=["diffusers", "RemoteTransformer"]))
        self.assertIn("RemoteTransformer", reason)
        self.assertIn("does not export", reason)

    def test_private_attribute_is_not_a_component_class(self):
        self.assertIn("__class__", self.refusal(wan_index(vae=["diffusers", "__class__"])))

    def test_image_pipeline_without_num_frames_is_refused(self):
        reason = self.refusal(wan_index(_class_name="StableDiffusionPipeline"))
        self.assertIn("not a video pipeline", reason)

    def test_class_that_is_not_a_diffusion_pipeline_is_refused(self):
        self.assertIn(
            "not a diffusers pipeline", self.refusal(wan_index(_class_name="VideoLookalike"))
        )

    def test_unknown_or_custom_pipeline_class_is_refused(self):
        self.assertIn("does not export", self.refusal(wan_index(_class_name="RepoPipeline")))
        self.assertIn("does not export", self.refusal(wan_index(_class_name=["repo", "Pipe"])))

    def test_malformed_component_entries_are_refused(self):
        self.assertIn("[library, class]", self.refusal(wan_index(vae=["diffusers"])))
        self.assertIn("not a supported value", self.refusal(wan_index(extra={"a": 1})))

    def test_index_file_must_exist_and_parse(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ModelLoadRefusal, "no model_index.json"):
                video_generation.read_pipeline_index(Path(directory))
            (Path(directory) / "model_index.json").write_text("{")
            with self.assertRaisesRegex(ModelLoadRefusal, "unreadable"):
                video_generation.read_pipeline_index(Path(directory))


class SafetensorsComponentTests(unittest.TestCase):
    def package(self, root: Path, transformer_weights: str):
        for name in ("scheduler", "text_encoder", "tokenizer", "transformer", "vae"):
            (root / name).mkdir()
        (root / "transformer" / transformer_weights).write_bytes(b"")
        (root / "vae" / "diffusion_pytorch_model.safetensors").write_bytes(b"")

    def test_pickle_only_component_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.package(root, "diffusion_pytorch_model.bin")
            with self.assertRaisesRegex(ModelLoadRefusal, "transformer must provide .safetensors"):
                require_safetensors_components(root, wan_index())

    def test_safetensors_components_pass_and_null_components_are_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.package(root, "diffusion_pytorch_model.safetensors")
            (root / "transformer" / "diffusion_pytorch_model.bin").write_bytes(b"")
            require_safetensors_components(root, wan_index())

    def test_missing_component_directory_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.package(root, "diffusion_pytorch_model.safetensors")
            shutil.rmtree(root / "vae")
            with self.assertRaisesRegex(ModelLoadRefusal, "missing: vae"):
                require_safetensors_components(root, wan_index())


class FakeWan:
    vae_scale_factor_spatial = 16
    vae_scale_factor_temporal = 4
    transformer = SimpleNamespace(config={"patch_size": (1, 2, 2)})

    def __call__(
        self,
        prompt=None,
        height=704,
        width=1280,
        num_frames=121,
        num_inference_steps=50,
        generator=None,
        output_type="np",
        callback_on_step_end=None,
        image=None,
        frame_rate=24.0,
    ):
        raise AssertionError("not called")


class FactDerivationTests(unittest.TestCase):
    def test_facts_come_from_the_pipeline_and_its_configs(self):
        facts = derive_generation_facts(FakeWan())
        self.assertEqual(
            facts.to_dict(),
            {
                "dimension_multiple": 32,
                "frame_multiple": 4,
                "accepts_image": True,
                "default_fps": 24,
                "default_frames": 121,
                "default_width": 1280,
                "default_height": 704,
                "memory_policy": "model_cpu_offload",
            },
        )
        self.assertEqual(facts.default_steps, 50)
        self.assertEqual(facts.fps_parameter, "frame_rate")

    def test_compression_ratio_names_and_integer_patch_are_read(self):
        class FakeLtx:
            vae_spatial_compression_ratio = 32
            vae_temporal_compression_ratio = 8
            transformer = SimpleNamespace(config=SimpleNamespace(patch_size=1))

            def __call__(
                self,
                prompt=None,
                height=None,
                width=None,
                num_frames=161,
                num_inference_steps=40,
                generator=None,
                output_type="pil",
                callback_on_step_end=None,
            ):
                raise AssertionError("not called")

        facts = derive_generation_facts(FakeLtx())
        self.assertEqual((facts.dimension_multiple, facts.frame_multiple), (32, 8))
        self.assertFalse(facts.accepts_image)
        self.assertIsNone(facts.default_fps)
        self.assertIsNone(facts.default_width)

    def test_underivable_facts_refuse_the_load(self):
        cases = (
            ("vae_scale_factor_temporal", "temporal compression"),
            ("vae_scale_factor_spatial", "spatial compression"),
            ("transformer", "patch_size"),
        )
        for attribute, reason in cases:
            with self.subTest(attribute=attribute):
                pipeline = type("Pipe", (FakeWan,), {attribute: None})()
                with self.assertRaisesRegex(ModelLoadRefusal, reason):
                    derive_generation_facts(pipeline)

    def test_pipeline_without_step_callback_is_refused(self):
        class NoCallback(FakeWan):
            def __call__(self, prompt=None, height=1, width=1, num_frames=1):
                raise AssertionError("not called")

        with self.assertRaisesRegex(ModelLoadRefusal, "callback_on_step_end"):
            derive_generation_facts(NoCallback())


def facts(**overrides):
    values = dict(
        dimension_multiple=32,
        frame_multiple=4,
        accepts_image=False,
        default_fps=None,
        default_frames=81,
        default_width=832,
        default_height=480,
        default_steps=3,
        fps_parameter=None,
    )
    values.update(overrides)
    return GenerationFacts(**values)


class RequestRuleTests(unittest.TestCase):
    def refusal(self, *args, **overrides):
        with self.assertRaises(VideoRefusal) as refused:
            check_request(facts(**overrides), *args)
        self.assertEqual(refused.exception.code, "invalid_request")
        return refused.exception.message

    def test_dimensions_must_be_declared_multiples(self):
        self.assertIn("multiples of 32", self.refusal(840, 480, 81, 16, False))

    def test_frames_must_follow_the_temporal_rule(self):
        message = self.refusal(832, 480, 80, 16, False)
        self.assertIn("4k+1", message)
        self.assertIn("77 or 81", message)

    def test_image_needs_a_pipeline_that_accepts_one(self):
        self.assertIn("does not accept an image", self.refusal(832, 480, 81, 16, True))

    def test_frame_rate_is_required_when_the_model_declares_none(self):
        self.assertIn("supply options.fps", self.refusal(832, 480, 81, None, False))

    def test_frame_rate_resolves_from_request_then_declaration(self):
        self.assertEqual(check_request(facts(default_fps=24), 832, 480, 81, None, False), 24)
        self.assertEqual(check_request(facts(default_fps=24), 832, 480, 81, 16, False), 16)


ENCODER_LISTING = """Encoders:
 V..... = Video
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC (codec h264)
 V....D libvpx-vp9           libvpx VP9 (codec vp9)
 A....D aac                  AAC (Advanced Audio Coding)
"""


class EncoderSelectionTests(unittest.TestCase):
    def select(self, listing, path="/usr/bin/ffmpeg"):
        calls = []

        def run(args, **kwargs):
            calls.append(args)
            return SimpleNamespace(stdout=listing)

        return select_encoder(which=lambda _name: path, run=run), calls

    def test_listing_rows_are_parsed_after_the_rule(self):
        self.assertEqual(listed_encoders(ENCODER_LISTING), {"libx264", "libvpx-vp9", "aac"})

    def test_h264_mp4_is_preferred(self):
        encoder, calls = self.select(ENCODER_LISTING)
        self.assertEqual(calls, [["/usr/bin/ffmpeg", "-hide_banner", "-encoders"]])
        self.assertEqual((encoder.media_type, encoder.file_name), ("video/mp4", "video.mp4"))
        self.assertIn("libx264", encoder.codec_arguments)
        self.assertIn("+faststart", encoder.codec_arguments)

    def test_vp9_webm_without_libx264(self):
        listing = ENCODER_LISTING.replace("libx264", "libopenh264")
        encoder, _ = self.select(listing)
        self.assertEqual((encoder.media_type, encoder.file_name), ("video/webm", "video.webm"))

    def test_missing_ffmpeg_or_encoders_are_named(self):
        with self.assertRaises(VideoRefusal) as missing:
            self.select(ENCODER_LISTING, path=None)
        self.assertEqual(missing.exception.code, "encoder_unavailable")
        self.assertIn("ffmpeg", missing.exception.message)
        with self.assertRaises(VideoRefusal) as neither:
            self.select("Encoders:\n ------\n A....D aac   AAC\n")
        self.assertEqual(neither.exception.code, "encoder_unavailable")
        self.assertIn("libx264", neither.exception.message)
        self.assertIn("libvpx-vp9", neither.exception.message)

    def test_unrunnable_ffmpeg_is_unavailable(self):
        def run(*_args, **_kwargs):
            raise OSError("exec format error")

        with self.assertRaises(VideoRefusal) as refused:
            select_encoder(which=lambda _name: "/bin/ffmpeg", run=run)
        self.assertEqual(refused.exception.code, "encoder_unavailable")


@unittest.skipIf(np is None, "numpy is not installed")
class EncodingTests(unittest.TestCase):
    def test_failed_encode_removes_its_temporary_file(self):
        class Failing:
            def __init__(self, args, **_kwargs):
                Path(args[-1]).write_bytes(b"partial")
                self.stdin = SimpleNamespace(write=lambda data: None, close=lambda: None)

            def wait(self):
                return 1

            def kill(self):
                pass

        encoder = VideoEncoder("ffmpeg", (), "mp4", "video/mp4", "video.mp4")
        with tempfile.TemporaryDirectory() as directory:
            frames = np.zeros((2, 4, 4, 3), dtype=np.uint8)
            with self.assertRaisesRegex(RuntimeError, "failed to encode"):
                encode_frames(encoder, frames, 8, Path(directory), threading.Event(), popen=Failing)
            self.assertEqual(list(Path(directory).iterdir()), [])

    @unittest.skipIf(shutil.which("ffmpeg") is None, "host ffmpeg is not installed")
    def test_host_ffmpeg_writes_the_declared_container(self):
        encoder = select_encoder()
        with tempfile.TemporaryDirectory() as directory:
            frames = np.zeros((5, 32, 48, 3), dtype=np.uint8)
            frames[:, :, :24, 0] = 255
            path = encode_frames(encoder, frames, 8, Path(directory), threading.Event())
            self.assertEqual(path.name, encoder.file_name)
            self.assertEqual([p.name for p in Path(directory).iterdir()], [encoder.file_name])
            head = path.read_bytes()[:12]
            if encoder.container == "mp4":
                self.assertEqual(head[4:8], b"ftyp")
            else:
                self.assertEqual(head[:4], b"\x1a\x45\xdf\xa3")

    @unittest.skipIf(shutil.which("ffmpeg") is None, "host ffmpeg is not installed")
    def test_cancelled_encode_publishes_nothing(self):
        cancel = threading.Event()
        cancel.set()
        with tempfile.TemporaryDirectory() as directory:
            frames = np.zeros((5, 32, 48, 3), dtype=np.uint8)
            with self.assertRaises(GenerationCancelled):
                encode_frames(select_encoder(), frames, 8, Path(directory), cancel)
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_frames_are_normalized_to_uint8_of_the_admitted_shape(self):
        video = np.full((1, 5, 4, 6, 3), 0.5, dtype=np.float32)
        frames = to_uint8_frames(video, 5, 4, 6)
        self.assertEqual(
            (frames.shape, frames.dtype, int(frames[0, 0, 0, 0])), ((5, 4, 6, 3), np.uint8, 128)
        )
        with self.assertRaises(InvalidVideoOutput):
            to_uint8_frames(video, 9, 4, 6)
        with self.assertRaises(InvalidVideoOutput):
            to_uint8_frames(np.full((5, 4, 6, 3), np.nan, dtype=np.float32), 5, 4, 6)


class FakeGenerator:
    def __init__(self, device):
        self.device = device

    def manual_seed(self, seed):
        self.seed = seed
        return self


@unittest.skipIf(np is None, "numpy is not installed")
class AdapterGenerationTests(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        stack.enter_context(patch.object(torch, "Generator", FakeGenerator, create=True))
        stack.enter_context(
            patch.object(torch, "inference_mode", contextlib.nullcontext, create=True)
        )
        stack.enter_context(patch.object(torch, "bfloat16", "bfloat16", create=True))
        self.addCleanup(stack.close)

    def pipeline(self, steps=3, on_step=None):
        test = self

        class Pipeline:
            num_timesteps = steps
            freed = 0

            def __call__(self, **kwargs):
                test.call = kwargs
                for step in range(steps):
                    if on_step is not None:
                        on_step(step)
                    kwargs["callback_on_step_end"](self, step, 1000 - step, {})
                count, height, width = kwargs["num_frames"], kwargs["height"], kwargs["width"]
                return SimpleNamespace(frames=np.zeros((1, count, height, width, 3), np.float32))

            def maybe_free_model_hooks(self):
                type(self).freed += 1

        return Pipeline()

    def generate(self, adapter, cancel, progress, fps=16):
        encoder = VideoEncoder("ffmpeg", (), "mp4", "video/mp4", "video.mp4")

        def encode(_encoder, frames, rate, output_dir, _cancel):
            self.encoded = (frames.shape, rate)
            return output_dir / "video.mp4"

        with patch.object(video_generation, "encode_frames", encode):
            return adapter.generate(
                "a fox", None, 64, 32, 5, fps, 7, cancel, progress, encoder, Path("/staging")
            )

    def test_steps_report_progress_and_pipeline_defaults_are_kept(self):
        pipeline = self.pipeline()
        adapter = video_generation.VideoPipelineAdapter(
            pipeline, facts(fps_parameter="frame_rate"), SimpleNamespace(type="cuda")
        )
        seen = []
        output = self.generate(adapter, threading.Event(), lambda *step: seen.append(step))
        self.assertEqual(seen, [(1, 3), (2, 3), (3, 3)])
        self.assertEqual((output.file, output.media_type), ("video.mp4", "video/mp4"))
        self.assertEqual(self.encoded, ((5, 32, 64, 3), 16))
        self.assertEqual(self.call["output_type"], "np")
        self.assertEqual(self.call["frame_rate"], 16)
        self.assertEqual(self.call["generator"].seed, 7)
        self.assertNotIn("num_inference_steps", self.call)
        self.assertNotIn("guidance_scale", self.call)
        self.assertEqual(type(pipeline).freed, 1)

    def test_cancellation_stops_at_the_next_step_checkpoint(self):
        cancel = threading.Event()
        pipeline = self.pipeline(on_step=lambda step: step == 1 and cancel.set())
        adapter = video_generation.VideoPipelineAdapter(
            pipeline, facts(), SimpleNamespace(type="cuda")
        )
        seen = []
        with self.assertRaises(GenerationCancelled):
            self.generate(adapter, cancel, lambda *step: seen.append(step))
        self.assertEqual(seen, [(1, 3)])
        self.assertEqual(type(pipeline).freed, 1)

    def test_load_reads_local_safetensors_without_remote_code(self):
        calls = {}

        class Loaded(FakeWan):
            vae = SimpleNamespace(enable_tiling=lambda: calls.setdefault("tiling", True))

            def enable_model_cpu_offload(self, device=None):
                calls["offload"] = device

        class WanPipeline:
            @classmethod
            def from_pretrained(cls, path, **kwargs):
                calls["from_pretrained"] = (path, kwargs)
                return Loaded()

        device = SimpleNamespace(type="cuda")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "model_index.json").write_text(json.dumps(wan_index()))
            with (
                patch.object(video_generation, "validate_video_index", return_value=WanPipeline),
                patch.object(video_generation, "require_safetensors_components"),
            ):
                adapter = load_video_pipeline(root, device)
        path, kwargs = calls["from_pretrained"]
        self.assertEqual(path, str(root))
        self.assertEqual(
            kwargs,
            {
                "torch_dtype": "bfloat16",
                "local_files_only": True,
                "use_safetensors": True,
                "trust_remote_code": False,
            },
        )
        self.assertIs(calls["offload"], device)
        self.assertTrue(calls["tiling"])
        self.assertEqual(adapter.facts.dimension_multiple, 32)

    def test_cpu_device_and_non_directory_are_refused(self):
        with self.assertRaisesRegex(ModelLoadRefusal, "needs a GPU"):
            load_video_pipeline(Path("/nonexistent"), SimpleNamespace(type="cpu"))
        with tempfile.NamedTemporaryFile() as file:
            with self.assertRaisesRegex(ModelLoadRefusal, "package directory"):
                load_video_pipeline(Path(file.name), SimpleNamespace(type="cuda"))


if __name__ == "__main__":
    unittest.main()
