"""Private image provider request contract: explicit model_id and dimensions.

`model_id`, `width` and `height` are required with no defaults and no
allowlist. The removed OpenAI-shaped fields (`model`, `n`,
`response_format`, `size`) are rejected, not ignored. `owned_generation`
returns the private provider result, never the public OpenAI shape.
"""

import asyncio
import base64
import io
import random
import sys
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


TORCH_SERVER_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TORCH_SERVER_ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))

# Reuse the canonical unit-suite dependency stubs so this module never shadows
# them with a competing partial set under unittest discovery.
from test_validation_and_app import (  # noqa: E402
    _install_optional_dependency_stubs as _install_dependency_stubs,
)

_install_dependency_stubs()

from PIL import Image  # noqa: E402
from pydantic import ValidationError  # noqa: E402

from image_api import ImageRequest, generate_image, max_png_bytes, owned_generation  # noqa: E402
from image_generation import ImageRefusal  # noqa: E402
from validation import MODEL_NAME_MAX_LENGTH  # noqa: E402


def _request():
    async def connected():
        return False

    return SimpleNamespace(is_disconnected=connected)


def _image(size, content=b"fake-png-bytes"):
    image = SimpleNamespace(size=size)
    image.save = lambda output, format="PNG": output.write(content)
    return image


def _adapter(generate, steps=8, guidance=0, memory_policy="fixture"):
    adapter = SimpleNamespace(
        generate=generate, steps=steps, guidance=guidance, memory_policy=memory_policy
    )
    adapter.variant = lambda _edit: adapter
    return adapter


def _run_generation(coroutine):
    """Own the worker pool used by ``asyncio.to_thread`` in these tests."""
    with ThreadPoolExecutor(max_workers=1) as executor:
        loop = asyncio.new_event_loop()
        try:
            loop.set_default_executor(executor)
            return loop.run_until_complete(coroutine)
        finally:
            loop.run_until_complete(loop.shutdown_asyncgens())
            loop.close()


class ImageRequestDimensionsTests(unittest.TestCase):
    def test_explicit_dimensions_reach_adapter_unchanged(self):
        seen = {}

        def generate(prompt, width, height, seed, cancel):
            seen.update(prompt=prompt, width=width, height=height, seed=seed)
            self.assertFalse(cancel.is_set())
            return _image((1280, 720))

        payload = ImageRequest(
            model_id="fixture", prompt="kingfisher", width=1280, height=720, seed=7
        )

        async def run():
            result = await owned_generation(_adapter(generate), payload, _request())
            self.assertEqual(
                set(result),
                {"png_base64", "seed", "steps", "guidance", "memory_policy", "duration_seconds"},
            )
            self.assertNotIn("data", result)
            self.assertEqual(base64.b64decode(result["png_base64"]), b"fake-png-bytes")
            self.assertEqual(result["seed"], 7)
            self.assertEqual(
                (result["steps"], result["guidance"], result["memory_policy"]),
                (8, 0, "fixture"),
            )
            self.assertGreaterEqual(result["duration_seconds"], 0)

        _run_generation(run())
        self.assertEqual(
            (seen["width"], seen["height"], seen["prompt"], seen["seed"]),
            (1280, 720, "kingfisher", 7),
        )

    def test_saved_sampling_reaches_the_adapter_and_is_reported(self):
        seen = {}

        def generate(_prompt, _width, _height, _seed, _cancel, **sampling):
            seen.update(sampling)
            return _image((64, 64))

        payload = ImageRequest(
            model_id="fixture", prompt="kingfisher", width=64, height=64, steps=12, guidance=3
        )
        result = _run_generation(owned_generation(_adapter(generate), payload, _request()))
        self.assertEqual(seen, {"steps": 12, "guidance": 3.0})
        self.assertEqual((result["steps"], result["guidance"]), (12, 3.0))

    def test_guidance_for_a_pipeline_without_it_is_refused_with_its_reason(self):
        from fastapi import HTTPException

        from image_api import admit_sampling

        payload = ImageRequest(
            model_id="fixture", prompt="kingfisher", width=64, height=64, guidance=3.0
        )
        with self.assertRaises(HTTPException) as refused:
            admit_sampling(SimpleNamespace(accepts_guidance=False), payload)
        self.assertEqual(refused.exception.status_code, 400)
        self.assertEqual(refused.exception.detail["code"], "unsupported_option")
        self.assertEqual(refused.exception.detail["option"], "guidance")
        admit_sampling(SimpleNamespace(accepts_guidance=True), payload)
        with self.assertRaises(ValidationError):
            ImageRequest(model_id="fixture", prompt="k", width=64, height=64, steps=0)

    def test_absent_seed_is_randomized_within_u32(self):
        seen = {}

        def generate(_prompt, _width, _height, seed, _cancel):
            seen["seed"] = seed
            return _image((64, 64))

        payload = ImageRequest(model_id="fixture", prompt="kingfisher", width=64, height=64)

        async def run():
            with patch("secrets.randbits", return_value=12345) as randbits:
                result = await owned_generation(_adapter(generate), payload, _request())
            randbits.assert_called_once_with(32)
            self.assertEqual(result["seed"], 12345)
            return result

        _run_generation(run())
        self.assertEqual(seen["seed"], 12345)

    def test_elapsed_time_beyond_former_deadline_does_not_cancel(self):
        samples = iter((10.0, 611.0))

        def generate(_prompt, _width, _height, _seed, cancel):
            self.assertFalse(cancel.is_set())
            return _image((64, 64))

        payload = ImageRequest(model_id="fixture", prompt="kingfisher", width=64, height=64)
        result = _run_generation(
            owned_generation(_adapter(generate), payload, _request(), clock=lambda: next(samples))
        )

        self.assertEqual(result["duration_seconds"], 601.0)

    def test_removed_openai_fields_are_rejected_not_ignored(self):
        with self.assertRaises(ValidationError):
            ImageRequest(model_id="fixture", prompt="kingfisher", size="1024x1024")
        with self.assertRaises(ValidationError):
            ImageRequest(model_id="fixture", prompt="kingfisher", width=64, height=64, n=1)
        with self.assertRaises(ValidationError):
            ImageRequest(
                model_id="fixture",
                prompt="kingfisher",
                width=64,
                height=64,
                response_format="b64_json",
            )
        with self.assertRaises(ValidationError):
            ImageRequest(model="fixture", prompt="kingfisher", width=64, height=64)

    def test_numeric_strings_are_rejected_under_strict_typing(self):
        for field in ("width", "height"):
            with self.subTest(field=field):
                dimensions = {"width": 1280, "height": 720, field: "1280"}
                with self.assertRaises(ValidationError):
                    ImageRequest(model_id="fixture", prompt="kingfisher", **dimensions)

    def test_missing_or_non_positive_dimensions_fail(self):
        with self.assertRaises(ValidationError):
            ImageRequest(model_id="fixture", prompt="kingfisher", height=720)
        with self.assertRaises(ValidationError):
            ImageRequest(model_id="fixture", prompt="kingfisher", width=1280)
        for width, height in ((0, 720), (1280, 0), (-1, 720), (1280, -1)):
            with self.subTest(width=width, height=height):
                with self.assertRaises(ValidationError):
                    ImageRequest(
                        model_id="fixture", prompt="kingfisher", width=width, height=height
                    )

    def test_blank_model_id_or_prompt_fails(self):
        for kwargs in (
            {"model_id": "", "prompt": "kingfisher"},
            {"model_id": "   ", "prompt": "kingfisher"},
            {"model_id": "m" * (MODEL_NAME_MAX_LENGTH + 1), "prompt": "kingfisher"},
            {"model_id": "fixture", "prompt": ""},
            {"model_id": "fixture", "prompt": "   "},
            {"model_id": "fixture", "prompt": "p" * 4001},
        ):
            with self.subTest(kwargs={k: v[:8] for k, v in kwargs.items()}):
                with self.assertRaises(ValidationError):
                    ImageRequest(width=64, height=64, **kwargs)

    def test_seed_bounds(self):
        for seed in (0, 4294967295):
            with self.subTest(seed=seed):
                payload = ImageRequest(
                    model_id="fixture",
                    prompt="kingfisher",
                    width=64,
                    height=64,
                    seed=seed,
                )
                self.assertEqual(payload.seed, seed)
        for seed in (-1, 4294967296, "7"):
            with self.subTest(seed=seed):
                with self.assertRaises(ValidationError):
                    ImageRequest(
                        model_id="fixture",
                        prompt="kingfisher",
                        width=64,
                        height=64,
                        seed=seed,
                    )

    def test_backend_dimension_mismatch_is_not_false_success(self):
        from fastapi import HTTPException

        def generate(_prompt, _width, _height, _seed, _cancel):
            return _image((640, 480))

        payload = ImageRequest(model_id="fixture", prompt="kingfisher", width=1280, height=720)

        async def run():
            with self.assertRaises(HTTPException) as caught:
                await owned_generation(_adapter(generate), payload, _request())
            self.assertEqual(caught.exception.status_code, 502)
            detail = caught.exception.detail
            self.assertEqual(detail["code"], "invalid_backend_response")
            self.assertEqual((detail["made_width"], detail["made_height"]), (640, 480))
            self.assertIn("640x480", detail["message"])

        _run_generation(run())

    def test_a_large_picture_that_does_not_compress_is_returned_whole(self):
        pixels = random.Random(1).randbytes(2048 * 2048 * 3)
        picture = Image.frombytes("RGB", (2048, 2048), pixels)

        def generate(_prompt, _width, _height, _seed, _cancel):
            return picture

        payload = ImageRequest(model_id="fixture", prompt="kingfisher", width=2048, height=2048)
        result = _run_generation(owned_generation(_adapter(generate), payload, _request()))
        content = base64.b64decode(result["png_base64"])
        self.assertGreater(len(content), 2048 * 2048 * 3)
        self.assertEqual(Image.open(io.BytesIO(content)).tobytes(), pixels)

    def test_the_bound_holds_any_picture_of_the_size(self):
        for size in ((1, 1), (3, 700), (64, 64), (700, 3)):
            with self.subTest(size=size):
                pixels = random.Random(1).randbytes(size[0] * size[1] * 4)
                output = io.BytesIO()
                Image.frombytes("RGBA", size, pixels).save(output, format="PNG")
                self.assertLessEqual(len(output.getvalue()), max_png_bytes(*size))

    def test_oversized_png_is_rejected_with_its_size_and_the_limit(self):
        from fastapi import HTTPException

        limit = max_png_bytes(64, 64)

        def generate(_prompt, _width, _height, _seed, _cancel):
            return _image((64, 64), content=b"x" * (limit + 1))

        payload = ImageRequest(model_id="fixture", prompt="kingfisher", width=64, height=64)

        async def run():
            with self.assertRaises(HTTPException) as caught:
                await owned_generation(_adapter(generate), payload, _request())
            self.assertEqual(caught.exception.status_code, 502)
            detail = caught.exception.detail
            self.assertEqual(detail["code"], "invalid_backend_response")
            self.assertEqual((detail["png_bytes"], detail["max_png_bytes"]), (limit + 1, limit))

        _run_generation(run())


def _part(size, colour="white"):
    output = io.BytesIO()
    Image.new("RGB", size, colour).save(output, format="PNG")
    return {"encoding": "png", "data_base64": base64.b64encode(output.getvalue()).decode("ascii")}


class ImageEditRequestTests(unittest.TestCase):
    """A source image, its mask and a strength; each refusal says why."""

    def payload(self, **fields):
        fields = {"width": 64, "height": 64, **fields}
        return ImageRequest(model_id="fixture", prompt="kingfisher", **fields)

    def generate(self, adapter, payload):
        @asynccontextmanager
        async def lease(_model_id):
            yield adapter

        manager = SimpleNamespace(image_lease=lease)
        request = _request()
        request.app = SimpleNamespace(state=SimpleNamespace(model_manager=manager))
        return _run_generation(generate_image(payload, request))

    def refused(self, adapter, payload):
        from fastapi import HTTPException

        with self.assertRaises(HTTPException) as caught:
            self.generate(adapter, payload)
        self.assertEqual(caught.exception.status_code, 400)
        return caught.exception.detail

    def test_an_edit_reaches_the_adapter_decoded_and_reports_its_pipelines_defaults(self):
        seen = {}

        def generate(_prompt, _width, _height, _seed, _cancel, edit):
            seen["edit"] = edit
            return _image((64, 64))

        adapter = _adapter(generate)
        edits = SimpleNamespace(steps=40, guidance=6.0, accepts_guidance=True)
        adapter.variant = lambda edit: edits if edit is not None else adapter
        result = self.generate(
            adapter, self.payload(image=_part((8, 4), "red"), mask=_part((8, 4)), strength=0.5)
        )
        edit = seen["edit"]
        self.assertEqual((edit.image.size, edit.image.getpixel((0, 0))), ((8, 4), (255, 0, 0)))
        self.assertEqual((edit.mask.getpixel((0, 0)), edit.strength), ((255, 255, 255), 0.5))
        self.assertEqual((result["steps"], result["guidance"]), (40, 6.0))

    def test_an_edit_that_means_nothing_is_refused_before_the_model_is_leased(self):
        for fields, code, reason in (
            ({"mask": _part((8, 4))}, "invalid_request", "mask needs an image"),
            ({"strength": 0.5}, "invalid_request", "strength needs an image"),
            (
                {"image": _part((8, 4)), "mask": _part((4, 8))},
                "unusable_image",
                "size of its image",
            ),
            (
                {"image": {"encoding": "jpeg", **_encoded_png()}},
                "unusable_image",
                "image is not a decodable JPEG",
            ),
            (
                {"image": _part((8, 4)), "width": 100_000, "height": 100_000},
                "dimensions_exceed_limit",
                "100000x100000",
            ),
        ):
            with self.subTest(reason):
                detail = self.refused(None, self.payload(**fields))
                self.assertEqual(detail["code"], code)
                self.assertIn(reason, detail["message"])

    def test_what_the_loaded_pipelines_do_not_take_is_refused_not_ignored(self):
        def text_only(edit):
            if edit is not None:
                raise ImageRefusal("unsupported_input", "takes no mask", input="mask")
            return adapter

        adapter = _adapter(None)
        adapter.variant = text_only
        detail = self.refused(adapter, self.payload(image=_part((8, 4)), mask=_part((8, 4))))
        self.assertEqual(
            detail, {"code": "unsupported_input", "message": "takes no mask", "input": "mask"}
        )

    def test_a_refusal_found_while_running_keeps_its_reason(self):
        def generate(*_args, edit):
            raise ImageRefusal("strength_too_low", "no step to run")

        detail = self.refused(_adapter(generate), self.payload(image=_part((8, 4)), strength=0.01))
        self.assertEqual(detail, {"code": "strength_too_low", "message": "no step to run"})

    def test_strength_is_bounded(self):
        for strength in (-0.1, 1.1, float("nan"), "0.5"):
            with self.subTest(strength), self.assertRaises(ValidationError):
                self.payload(image=_part((8, 4)), strength=strength)


def _encoded_png():
    return {"data_base64": _part((8, 4))["data_base64"]}


if __name__ == "__main__":
    unittest.main()
