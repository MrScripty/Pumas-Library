"""The generic Diffusers image adapter loads only what a package declares."""

import contextlib
import json
import struct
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

import diffusers_package  # noqa: E402
import image_generation  # noqa: E402
from image_generation import (  # noqa: E402
    DiffusersImageAdapter,
    load_image_pipeline,
    select_transformer,
    text_to_image,
    transformer_declaration,
    validate_image_index,
)
from validation import ModelLoadRefusal  # noqa: E402


class FakeCuda:
    """``torch.cuda``'s bfloat16 question, recording the device and arguments."""

    def __init__(self, native: bool):
        self.native = native
        self.current = None
        self.asked = []

    @contextlib.contextmanager
    def device(self, device):
        previous, self.current = self.current, device
        try:
            yield
        finally:
            self.current = previous

    def is_bf16_supported(self, including_emulation=True):
        self.asked.append((self.current, including_emulation))
        # Torch 2.15 reports emulated bfloat16 as supported on Turing.
        return self.native or including_emulation


class FakeGenerator:
    def __init__(self, device=None):
        self.device = device

    def manual_seed(self, seed):
        self.seed = seed
        return self


def setUpModule():
    """The stub torch gains the attributes the adapter reads, for this module only."""
    import contextlib

    stack = contextlib.ExitStack()
    stack.enter_context(patch.object(torch, "Generator", FakeGenerator, create=True))
    stack.enter_context(patch.object(torch, "inference_mode", contextlib.nullcontext, create=True))
    stack.enter_context(patch.object(torch, "bfloat16", "bfloat16", create=True))
    globals()["_TORCH_ATTRIBUTES"] = stack


def tearDownModule():
    globals().pop("_TORCH_ATTRIBUTES").close()


class FakeImage:
    """The PIL surface the adapter uses: size and a centered crop."""

    def __init__(self, size, box=None):
        self.size = size
        self.box = box or (0, 0, *size)

    def crop(self, box):
        left, top, right, bottom = box
        return FakeImage((right - left, bottom - top), box)


class StableDiffusionLike:
    """A text-to-image pipeline's declared call and image processor."""

    vae_scale_factor = 8
    image_processor = SimpleNamespace(config=SimpleNamespace(vae_scale_factor=16))

    def __init__(self, seen=None):
        self.seen = seen if seen is not None else {}

    def __call__(
        self,
        prompt=None,
        height=None,
        width=None,
        num_inference_steps=50,
        guidance_scale=7.5,
        generator=None,
        callback_on_step_end=None,
    ):
        self.seen.update(
            width=width, height=height, steps=num_inference_steps, guidance=guidance_scale
        )
        return SimpleNamespace(images=[FakeImage((width, height))])

    def maybe_free_model_hooks(self):
        self.seen["freed"] = True


def fake_diffusers():
    diffusers = types.ModuleType("diffusers")
    transformers = types.ModuleType("transformers")

    class DiffusionPipeline:
        pass

    class StableDiffusionPipeline(DiffusionPipeline):
        __call__ = StableDiffusionLike.__call__

    class WanPipeline(DiffusionPipeline):
        def __call__(self, num_frames=81):
            raise AssertionError("not called")

    for cls in (DiffusionPipeline, StableDiffusionPipeline, WanPipeline):
        setattr(diffusers, cls.__name__, cls)
    for name in ("UNet2DConditionModel", "AutoencoderKL", "EulerDiscreteScheduler"):
        setattr(diffusers, name, type(name, (), {}))
    for name in ("CLIPTextModel", "CLIPTokenizer"):
        setattr(transformers, name, type(name, (), {}))
    return {"diffusers": diffusers, "transformers": transformers}


def sd_index(**overrides):
    index = {
        "_class_name": "StableDiffusionPipeline",
        "requires_safety_checker": True,
        "safety_checker": [None, None],
        "scheduler": ["diffusers", "EulerDiscreteScheduler"],
        "text_encoder": ["transformers", "CLIPTextModel"],
        "tokenizer": ["transformers", "CLIPTokenizer"],
        "unet": ["diffusers", "UNet2DConditionModel"],
        "vae": ["diffusers", "AutoencoderKL"],
    }
    index.update(overrides)
    return index


def write_safetensors(path: Path, metadata: dict) -> None:
    header = json.dumps({"__metadata__": metadata}).encode()
    path.write_bytes(struct.pack("<Q", len(header)) + header)


def svdquant(path: Path, dtype: str, rank: int, architecture="ZImageTransformer2DModel"):
    write_safetensors(
        path,
        {
            "model_class": "NunchakuZImageTransformer2DModel",
            "config": json.dumps({"_class_name": architecture}),
            "quantization_config": json.dumps(
                {
                    "method": "svdquant",
                    "weight": {"dtype": dtype, "group_size": 16 if dtype.startswith("fp4") else 64},
                    "rank": rank,
                }
            ),
        },
    )


class IndexTests(unittest.TestCase):
    def test_a_text_to_image_pipeline_is_accepted_and_others_are_refused(self):
        with patch.dict(sys.modules, fake_diffusers()):
            self.assertEqual(validate_image_index(sd_index()).__name__, "StableDiffusionPipeline")
            with self.assertRaisesRegex(ModelLoadRefusal, "takes no prompt"):
                validate_image_index(sd_index(_class_name="WanPipeline"))
            with self.assertRaisesRegex(ModelLoadRefusal, "only diffusers and transformers"):
                validate_image_index(sd_index(vae=["repo_code", "AutoencoderKL"]))


class AdapterTests(unittest.TestCase):
    def test_defaults_come_from_the_pipeline_call(self):
        adapter = DiffusersImageAdapter(StableDiffusionLike(), SimpleNamespace(type="cuda"))
        self.assertEqual((adapter.steps, adapter.guidance), (50, 7.5))
        self.assertEqual(adapter.dimension_multiple, 16)
        self.assertEqual(adapter.memory_policy, "model_cpu_offload")
        # No flat output limit is declared.
        self.assertIsNone(adapter.max_pixels)
        cpu = DiffusersImageAdapter(StableDiffusionLike(), SimpleNamespace(type="cpu"))
        self.assertEqual(cpu.memory_policy, "cpu")

    def test_requested_dimensions_round_up_then_center_crop(self):
        seen = {}
        adapter = DiffusersImageAdapter(StableDiffusionLike(seen), SimpleNamespace(type="cpu"))
        image = adapter.generate("test", 1920, 1080, 7, threading.Event())
        self.assertEqual((seen["width"], seen["height"]), (1920, 1088))
        self.assertEqual(image.size, (1920, 1080))
        # Centered: four rows are cut from the top and four from the bottom.
        self.assertEqual(image.box, (0, 4, 1920, 1084))
        self.assertTrue(seen["freed"])

    def test_saved_steps_and_guidance_reach_the_pipeline(self):
        seen = {}
        adapter = DiffusersImageAdapter(StableDiffusionLike(seen), SimpleNamespace(type="cpu"))
        self.assertTrue(adapter.accepts_guidance)
        adapter.generate("test", 64, 64, 7, threading.Event(), steps=12, guidance=3.5)
        self.assertEqual((seen["steps"], seen["guidance"]), (12, 3.5))
        # Omitted, the pipeline's own defaults apply.
        adapter.generate("test", 64, 64, 7, threading.Event())
        self.assertEqual((seen["steps"], seen["guidance"]), (50, 7.5))

    def test_a_pipeline_without_guidance_reports_none_applied(self):
        class Distilled:
            image_processor = None

            def __call__(
                self,
                prompt=None,
                height=None,
                width=None,
                num_inference_steps=4,
                generator=None,
                callback_on_step_end=None,
            ):
                raise AssertionError("not called")

        adapter = DiffusersImageAdapter(Distilled(), SimpleNamespace(type="cpu"))
        self.assertEqual((adapter.steps, adapter.guidance), (4, 0.0))
        self.assertFalse(adapter.accepts_guidance)
        with self.assertRaisesRegex(ValueError, "no guidance_scale"):
            adapter.generate("test", 64, 64, 7, threading.Event(), guidance=2.0)
        # No declared granularity: the requested size is passed through.
        self.assertEqual(adapter.dimension_multiple, 1)

    def test_a_pipeline_that_cannot_be_driven_is_refused_by_parameter(self):
        class NoCallback:
            def __call__(self, prompt=None, height=None, width=None, num_inference_steps=4):
                raise AssertionError("not called")

        with self.assertRaisesRegex(ModelLoadRefusal, "generator, callback_on_step_end"):
            DiffusersImageAdapter(NoCallback(), SimpleNamespace(type="cpu"))


class TextToImageTests(unittest.TestCase):
    def test_an_image_to_image_pipeline_generates_through_its_text_to_image_pipeline(self):
        class Img2Img:
            def __call__(self, prompt=None, image=None, strength=0.8):
                raise AssertionError("not called")

        class Edit:
            def __call__(self, image, prompt=None):
                raise AssertionError("not called")

        diffusers = types.ModuleType("diffusers")
        mapped = StableDiffusionLike()
        diffusers.AutoPipelineForText2Image = SimpleNamespace(from_pipe=lambda pipe: mapped)
        with patch.dict(sys.modules, {"diffusers": diffusers}):
            # An optional image keeps the pipeline itself.
            optional = Img2Img()
            self.assertIs(text_to_image(optional), optional)
            self.assertIs(text_to_image(Edit()), mapped)

            def unmapped(_pipe):
                raise ValueError("no mapping")

            diffusers.AutoPipelineForText2Image = SimpleNamespace(from_pipe=unmapped)
            with self.assertRaisesRegex(ModelLoadRefusal, "needs an input image"):
                text_to_image(Edit())


class LoadTests(unittest.TestCase):
    def load(self, device, pipeline_class, methods=()):
        directory = self.enterContext(tempfile.TemporaryDirectory())
        root = Path(directory)
        (root / "model_index.json").write_text(json.dumps(sd_index()))
        with (
            patch.object(image_generation, "validate_image_index", return_value=pipeline_class),
            patch.object(image_generation, "require_safetensors_components"),
            patch.object(
                image_generation, "prepare_declared_quantization", return_value=list(methods)
            ),
        ):
            return load_image_pipeline(root, device)

    def test_placement_follows_the_preset(self):
        calls = {}

        class Loaded(StableDiffusionLike):
            def to(self, device):
                calls["to"] = device
                return self

            def enable_model_cpu_offload(self, device=None):
                calls["offload"] = device

        class Pipeline:
            @classmethod
            def from_pretrained(cls, path, **kwargs):
                calls["kwargs"] = kwargs
                return Loaded()

        cpu = SimpleNamespace(type="cpu")
        adapter = self.load(cpu, Pipeline)
        self.assertIs(calls.pop("to"), cpu)
        self.assertNotIn("offload", calls)
        self.assertEqual(adapter.memory_policy, "cpu")
        self.assertEqual(
            calls["kwargs"],
            {
                "torch_dtype": "bfloat16",
                "local_files_only": True,
                "use_safetensors": True,
                "trust_remote_code": False,
            },
        )
        gpu = SimpleNamespace(type="cuda")
        cuda = FakeCuda(native=True)
        with patch.object(torch, "cuda", cuda, create=True):
            self.load(gpu, Pipeline)
        self.assertEqual(cuda.asked, [(gpu, False)])
        self.assertEqual(calls["kwargs"]["torch_dtype"], "bfloat16")
        self.assertIs(calls["offload"], gpu)
        self.assertNotIn("to", calls)

    def test_a_quantized_package_that_needs_a_gpu_is_refused_on_the_cpu_by_method(self):
        class Pipeline:
            @classmethod
            def from_pretrained(cls, path, **kwargs):
                raise RuntimeError("No GPU found. A GPU is needed for quantization.")

        with self.assertRaisesRegex(
            ModelLoadRefusal, "declares bitsandbytes quantization.*runs on the CPU"
        ):
            self.load(SimpleNamespace(type="cpu"), Pipeline, ["bitsandbytes"])
        with (
            patch.object(torch, "cuda", FakeCuda(native=True), create=True),
            self.assertRaisesRegex(RuntimeError, "No GPU found"),
        ):
            self.load(SimpleNamespace(type="cuda"), Pipeline, ["bitsandbytes"])


def fake_nunchaku(device_precision="fp4", order=None):
    """A ``nunchaku`` backend: its utils answer as the released ones do."""
    nunchaku = types.ModuleType("nunchaku")
    utils = types.ModuleType("nunchaku.utils")

    def get_precision(precision="auto", device="cuda", pretrained_model_name_or_path=None):
        if order is not None:
            order.append("device precision")
        return device_precision

    def get_precision_from_quantization_config(quantization_config):
        # nunchaku v1.2.1's own rule.
        if quantization_config["weight"]["dtype"] == "fp4_e2m1_all":
            if quantization_config["weight"]["group_size"] == 16:
                return "nvfp4"
            raise ValueError("Currently, nunchaku only supports nvfp4.")
        if quantization_config["weight"]["dtype"] == "int4":
            return "int4"
        raise ValueError(
            f"Unsupported quantization dtype: {quantization_config['weight']['dtype']}"
        )

    utils.get_precision = get_precision
    utils.get_precision_from_quantization_config = get_precision_from_quantization_config
    nunchaku.utils = utils
    return {"nunchaku": nunchaku, "nunchaku.utils": utils}


class SingleFileTransformerTests(unittest.TestCase):
    def package(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        svdquant(root / "svdq-fp4_r32.safetensors", "fp4_e2m1_all", 32)
        svdquant(root / "svdq-fp4_r128.safetensors", "fp4_e2m1_all", 128)
        svdquant(root / "svdq-int4_r256.safetensors", "int4", 256)
        write_safetensors(root / "undeclared.safetensors", {"format": "pt"})
        return root

    def test_the_header_declares_backend_class_and_architecture(self):
        root = self.package()
        declared = transformer_declaration(root / "svdq-fp4_r128.safetensors")
        self.assertEqual(declared["method"], "svdquant")
        self.assertEqual(declared["model_class"], "NunchakuZImageTransformer2DModel")
        self.assertEqual(declared["architecture"], "ZImageTransformer2DModel")
        self.assertEqual(declared["rank"], 128)
        self.assertIsNone(transformer_declaration(root / "undeclared.safetensors"))

    def test_malformed_headers_are_refused_by_file_name(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for weight in ("int4", None, ["int4"], {"dtype": 4}):
            path = root / "bad-weight.safetensors"
            write_safetensors(
                path,
                {
                    "model_class": "NunchakuZImageTransformer2DModel",
                    "config": json.dumps({"_class_name": "ZImageTransformer2DModel"}),
                    "quantization_config": json.dumps({"method": "svdquant", "weight": weight}),
                },
            )
            with self.subTest(weight=weight):
                if weight is None:
                    # An absent format is left to the backend, which names it.
                    self.assertIsNotNone(transformer_declaration(path))
                    continue
                with self.assertRaisesRegex(ModelLoadRefusal, "bad-weight.safetensors.*malformed"):
                    transformer_declaration(path)
        not_json = root / "not-json.safetensors"
        header = b"not json"
        not_json.write_bytes(struct.pack("<Q", len(header)) + header)
        with self.assertRaisesRegex(ModelLoadRefusal, "not-json.safetensors is not a readable"):
            transformer_declaration(not_json)
        oversized = root / "oversized.safetensors"
        oversized.write_bytes(struct.pack("<Q", image_generation.MAX_HEADER_BYTES + 1))
        with self.assertRaisesRegex(ModelLoadRefusal, "oversized safetensors header"):
            transformer_declaration(oversized)
        bad_config = root / "bad-config.safetensors"
        write_safetensors(
            bad_config,
            {"model_class": "X", "quantization_config": "{", "config": "{}"},
        )
        with self.assertRaisesRegex(ModelLoadRefusal, "unreadable JSON metadata"):
            transformer_declaration(bad_config)

    def test_the_backend_picks_the_checkpoint_for_the_device(self):
        root = self.package()
        cuda = SimpleNamespace(type="cuda")
        with patch.dict(sys.modules, fake_nunchaku("fp4")):
            self.assertEqual(
                select_transformer(root, cuda)["path"].name, "svdq-fp4_r128.safetensors"
            )
        with patch.dict(sys.modules, fake_nunchaku("int4")):
            self.assertEqual(
                select_transformer(root, cuda)["path"].name, "svdq-int4_r256.safetensors"
            )

    def test_a_package_without_the_devices_precision_names_both(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        svdquant(root / "svdq-int4_r128.safetensors", "int4", 128)
        with patch.dict(sys.modules, fake_nunchaku("fp4")):
            with self.assertRaisesRegex(
                ModelLoadRefusal, "holds int4 weights; this GPU runs fp4 SVDQ kernels"
            ):
                select_transformer(root, SimpleNamespace(type="cuda"))

    def test_unknown_methods_and_formats_are_refused_by_name(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        svdquant(root / "svdq-int8.safetensors", "int8", 64)
        write_safetensors(
            root / "other.safetensors",
            {
                "model_class": "Other",
                "config": json.dumps({"_class_name": "ZImageTransformer2DModel"}),
                "quantization_config": json.dumps({"method": "hqq"}),
            },
        )
        with patch.dict(sys.modules, fake_nunchaku("int4")):
            with self.assertRaises(ModelLoadRefusal) as refused:
                select_transformer(root, SimpleNamespace(type="cuda"))
        reason = str(refused.exception)
        self.assertIn("other.safetensors declares hqq quantization", reason)
        self.assertIn("svdq-int8.safetensors declares SVDQuant weights the installed", reason)
        self.assertIn("Unsupported quantization dtype: int8", reason)

    def test_a_device_the_kernels_do_not_run_on_is_refused_before_the_backend_loads(self):
        root = self.package()
        with self.assertRaisesRegex(ModelLoadRefusal, "only on an NVIDIA CUDA GPU; this preset"):
            select_transformer(root, SimpleNamespace(type="cpu"))
        version = SimpleNamespace(hip="6.4", cuda=None)
        with patch.object(torch, "version", version, create=True):
            with self.assertRaisesRegex(ModelLoadRefusal, "this Torch build runs ROCm"):
                select_transformer(root, SimpleNamespace(type="cuda"))

    def test_a_package_with_no_declaration_is_refused(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        write_safetensors(root / "weights.safetensors", {})
        with self.assertRaisesRegex(ModelLoadRefusal, "declares its quantization"):
            select_transformer(root, SimpleNamespace(type="cuda"))

    def base(self, transformer="ZImageTransformer2DModel"):
        base = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (base / "model_index.json").write_text(
            json.dumps(
                sd_index(_class_name="ZImagePipeline", transformer=["diffusers", transformer])
            )
        )
        return base

    def test_the_base_pipeline_must_declare_the_same_transformer(self):
        transformers = self.package()
        base = self.base("OtherModel")
        with (
            patch.dict(sys.modules, fake_nunchaku("fp4")),
            patch.object(image_generation, "validate_image_index", return_value=object),
        ):
            with self.assertRaisesRegex(
                ModelLoadRefusal, "base pipeline's transformer is OtherModel"
            ):
                load_image_pipeline(transformers, SimpleNamespace(type="cuda"), base)

    def test_the_declared_transformer_replaces_the_base_one(self):
        transformers = self.package()
        base = self.base()
        loaded_transformer = object()
        calls = {}

        class Loaded(StableDiffusionLike):
            def enable_model_cpu_offload(self, device=None):
                calls["offload"] = device

        class Pipeline:
            @classmethod
            def from_pretrained(cls, path, **kwargs):
                calls["kwargs"] = kwargs
                return Loaded()

        def required(_base, index):
            calls["checked"] = sorted(index)

        cuda = FakeCuda(native=False)
        device = SimpleNamespace(type="cuda", index=1)
        with (
            patch.dict(sys.modules, fake_nunchaku("fp4")),
            patch.object(torch, "cuda", cuda, create=True),
            patch.object(torch, "float16", "float16", create=True),
            patch.object(image_generation, "validate_image_index", return_value=Pipeline),
            patch.object(image_generation, "require_safetensors_components", required),
            patch.object(image_generation, "prepare_declared_quantization", return_value=[]),
            patch.object(
                image_generation.SvdQuant, "load", return_value=loaded_transformer
            ) as backend,
        ):
            load_image_pipeline(transformers, device, base)
        self.assertEqual(backend.call_args.args[0].name, "svdq-fp4_r128.safetensors")
        # A GPU without native bfloat16 (Turing) loads float16: asked of the
        # target device, without counting emulation.
        self.assertEqual(cuda.asked, [(device, False)])
        self.assertEqual(backend.call_args.args[2], "float16")
        self.assertEqual(calls["kwargs"]["torch_dtype"], "float16")
        self.assertIs(calls["kwargs"]["transformer"], loaded_transformer)
        self.assertIs(calls["kwargs"]["low_cpu_mem_usage"], False)
        # The base package's own transformer is neither checked nor loaded.
        self.assertNotIn("transformer", calls["checked"])

    def test_a_base_package_that_is_refused_never_loads_the_transformer(self):
        transformers = self.package()
        base = self.base()

        def refused(_base, _index):
            raise ModelLoadRefusal("Component vae is missing")

        with (
            patch.dict(sys.modules, fake_nunchaku("fp4")),
            patch.object(image_generation, "validate_image_index", return_value=object),
            patch.object(image_generation, "require_safetensors_components", refused),
            patch.object(image_generation.SvdQuant, "load") as backend,
        ):
            with self.assertRaisesRegex(ModelLoadRefusal, "vae is missing"):
                load_image_pipeline(transformers, SimpleNamespace(type="cuda"), base)
        backend.assert_not_called()

    def test_a_runtime_without_the_backend_extra_names_it(self):
        root = self.package()

        def missing(name):
            raise ModelLoadRefusal(f"{name} is not installed in this Torch runtime")

        with patch.object(image_generation, "_import_library", missing):
            with self.assertRaisesRegex(
                ModelLoadRefusal, "declares svdquant quantization.*nunchaku extra"
            ):
                select_transformer(root, SimpleNamespace(type="cuda"))

    def test_a_bridge_that_no_longer_imports_refuses_only_its_class(self):
        import nunchaku_compat

        def broken(_declared):
            raise ImportError("cannot import name 'ZImageTransformer2DModel'")

        class Declared:
            pass

        with patch.dict(nunchaku_compat.BRIDGES, {"NunchakuZImageTransformer2DModel": broken}):
            with self.assertRaisesRegex(
                ModelLoadRefusal, "NunchakuZImageTransformer2DModel needs a compatibility bridge"
            ):
                nunchaku_compat.declared_class("NunchakuZImageTransformer2DModel", Declared)
            # Any other declared class loads as declared, without importing a bridge.
            self.assertIs(
                nunchaku_compat.declared_class("NunchakuFluxTransformer2dModel", Declared), Declared
            )

    def test_a_whole_pipeline_is_not_loaded_over_a_base(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "model_index.json").write_text(json.dumps(sd_index()))
        with self.assertRaisesRegex(ModelLoadRefusal, "loaded on its own"):
            load_image_pipeline(root, SimpleNamespace(type="cuda"), root)


class PackageFileTests(unittest.TestCase):
    """What a package's file names declare: its weight variant and shards."""

    def package(self, files):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for relative in files:
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"")
        return root

    def test_a_package_published_only_as_a_variant_requests_that_variant(self):
        root = self.package(
            [
                "text_encoder/model.fp16.safetensors",
                "unet/diffusion_pytorch_model.fp16-00001-of-00002.safetensors",
                "unet/diffusion_pytorch_model.fp16-00002-of-00002.safetensors",
                "unet/diffusion_pytorch_model.safetensors.index.fp16.json",
                "vae/diffusion_pytorch_model.safetensors",
                "scheduler/scheduler_config.json",
            ]
        )
        self.assertEqual(diffusers_package.declared_variant(root, sd_index()), "fp16")
        default = self.package(
            ["text_encoder/model.safetensors", "unet/diffusion_pytorch_model.safetensors"]
        )
        self.assertIsNone(diffusers_package.declared_variant(default, sd_index()))
        mixed = self.package(
            ["text_encoder/model.fp16.safetensors", "unet/diffusion_pytorch_model.bf16.safetensors"]
        )
        with self.assertRaisesRegex(ModelLoadRefusal, "different weight variants"):
            diffusers_package.declared_variant(mixed, sd_index())

    def test_sharded_weights_without_their_index_are_refused(self):
        index = {"_class_name": "ZImagePipeline", "transformer": ["diffusers", "Model"]}
        broken = self.package(
            [
                "transformer/diffusion_pytorch_model-00001-of-00002.safetensors",
                "transformer/diffusion_pytorch_model-00002-of-00002.safetensors",
            ]
        )
        with self.assertRaisesRegex(ModelLoadRefusal, "without their .safetensors.index.json"):
            diffusers_package.require_safetensors_components(broken, index)
        (broken / "transformer/diffusion_pytorch_model.safetensors.index.json").write_text("{}")
        diffusers_package.require_safetensors_components(broken, index)


if __name__ == "__main__":
    unittest.main()
