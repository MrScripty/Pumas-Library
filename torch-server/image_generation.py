"""Generic Diffusers image adapter; Pumas holds no per-model code.

A package declares what this adapter needs. ``model_index.json`` names the
pipeline and component classes, each component's ``config.json`` its
quantization, and the pipeline's ``__call__`` signature its inputs and
defaults. A package is refused, with the missing declaration named, when any
of these cannot be read. The shared declaration checks live in
``diffusers_package``.

A package whose declared pipeline needs an input image (an image-to-image or
edit pipeline) generates from text through the text-to-image pipeline
diffusers maps it to, built from the already loaded components; with none,
it is refused, because image requests carry no input image.

A transformer published as a single safetensors file over a base pipeline
package (for example Nunchaku's SVDQuant checkpoints) is loaded only from
what that file declares in its own header: ``quantization_config.method``
selects the backend, ``model_class`` the backend class that reads it, and
``config._class_name`` the diffusers architecture, which must be the base
pipeline's transformer class. The backend says which precision the device
runs and which one each checkpoint holds, so a refusal names that, never a
model.

Placement follows the preset: on a GPU the pipeline uses model CPU offload,
on the CPU it lives in system memory and runs there, slowly. Weights load in
bfloat16 where the device computes it natively, else float16.
"""

from __future__ import annotations

import inspect
import json
import struct
import threading
from pathlib import Path
from typing import Any, Mapping

from diffusers_package import (
    _import_library,
    _public_class,
    declared_variant,
    prepare_declared_quantization,
    read_pipeline_index,
    require_safetensors_components,
    validate_pipeline_index,
)
from diffusion import GenerationCancelled, finish_device_work
from validation import ModelLoadRefusal

DIFFUSERS_IMAGE = "diffusers-image"
MEMORY_POLICY = "model_cpu_offload"
# On a CPU device the pipeline lives in system memory; there is nothing to offload.
CPU_MEMORY_POLICY = "cpu"
# Call parameters this adapter passes; a pipeline without one cannot be driven.
REQUIRED_CALL_PARAMETERS = (
    "prompt",
    "height",
    "width",
    "num_inference_steps",
    "generator",
    "callback_on_step_end",
)
# Largest safetensors header read while looking for a declaration.
MAX_HEADER_BYTES = 64 * 1024 * 1024


# --- Single-file transformers declared by their own header -----------------


class SvdQuant:
    """Nunchaku's SVDQuant (``quantization_config.method == "svdquant"``).

    Which precision a GPU runs, and which precision a checkpoint holds, come
    from the backend itself (``nunchaku.utils``), not from a table here.
    """

    method = "svdquant"
    module = "nunchaku"

    @classmethod
    def _utils(cls, path: Path) -> Any:
        try:
            _import_library(cls.module)
            return _import_library(f"{cls.module}.utils")
        except ModelLoadRefusal:
            raise ModelLoadRefusal(
                f"{path.name} declares {cls.method} quantization, which loads through the "
                f"{cls.module} extra; this Torch runtime was installed without it"
            ) from None

    @classmethod
    def device_precision(cls, path: Path, device: Any) -> str:
        """The SVDQ precision the backend runs on ``device`` ("fp4" or "int4")."""
        if getattr(device, "type", None) != "cuda":
            raise ModelLoadRefusal(
                "SVDQ kernels run only on an NVIDIA CUDA GPU; this preset does not run on one"
            )
        import torch

        if getattr(getattr(torch, "version", None), "hip", None):
            raise ModelLoadRefusal(
                "SVDQ kernels run only on an NVIDIA CUDA GPU; this Torch build runs ROCm"
            )
        return cls._utils(path).get_precision("auto", device)

    @classmethod
    def checkpoint_precision(cls, declaration: Mapping) -> str:
        """The precision ``declaration`` holds, as the backend reads it."""
        path = declaration["path"]
        try:
            precision = cls._utils(path).get_precision_from_quantization_config(
                declaration["quantization"]
            )
        except ModelLoadRefusal:
            raise
        except Exception as error:
            raise ModelLoadRefusal(
                f"{path.name} declares SVDQuant weights the installed {cls.module} does not "
                f"load ({error})"
            ) from None
        # nunchaku names FP4 checkpoints "nvfp4" and the FP4 device "fp4".
        return "fp4" if precision == "nvfp4" else precision

    @classmethod
    def load(cls, path: Path, declaration: Mapping, dtype: Any) -> Any:
        import torch

        cls._utils(path)
        library = _import_library(cls.module)
        name = declaration["model_class"]
        transformer_class = _public_class(library, name)
        if transformer_class is None or not issubclass(transformer_class, torch.nn.Module):
            raise ModelLoadRefusal(
                f"This checkpoint names {name!r}, which the installed {cls.module} does not export"
            )
        from nunchaku_compat import declared_class

        return declared_class(name, transformer_class).from_pretrained(str(path), torch_dtype=dtype)


# Declared quantization methods of single-file transformers, and their backends.
SINGLE_FILE_BACKENDS = {SvdQuant.method: SvdQuant}


def read_safetensors_metadata(path: Path) -> dict:
    """The ``__metadata__`` of a safetensors file's header; no tensor is read."""
    try:
        with path.open("rb") as source:
            (length,) = struct.unpack("<Q", source.read(8))
            if length > MAX_HEADER_BYTES:
                raise ModelLoadRefusal(f"{path.name} has an oversized safetensors header")
            header = json.loads(source.read(length))
    except (OSError, struct.error, UnicodeDecodeError, json.JSONDecodeError):
        raise ModelLoadRefusal(f"{path.name} is not a readable safetensors file") from None
    metadata = header.get("__metadata__") if isinstance(header, dict) else None
    return metadata if isinstance(metadata, dict) else {}


def transformer_declaration(path: Path) -> dict | None:
    """What a single-file transformer declares, or None when it declares nothing.

    The header must name ``model_class``, carry a JSON ``quantization_config``
    with a ``method``, and a JSON ``config`` with the diffusers
    ``_class_name``.
    """
    metadata = read_safetensors_metadata(path)
    try:
        quantization = json.loads(metadata.get("quantization_config", "null"))
        config = json.loads(metadata.get("config", "null"))
    except (TypeError, json.JSONDecodeError):
        raise ModelLoadRefusal(f"{path.name} declares unreadable JSON metadata") from None
    model_class = metadata.get("model_class")
    if not isinstance(quantization, dict) or not isinstance(model_class, str):
        return None
    method = quantization.get("method")
    architecture = config.get("_class_name") if isinstance(config, dict) else None
    if not isinstance(method, str) or not isinstance(architecture, str):
        return None
    weight = quantization.get("weight")
    if weight is not None and (
        not isinstance(weight, dict) or not isinstance(weight.get("dtype"), (str, type(None)))
    ):
        raise ModelLoadRefusal(f"{path.name} declares a malformed quantization weight format")
    return {
        "path": path,
        "method": method,
        "model_class": model_class,
        "architecture": architecture,
        "quantization": quantization,
        "rank": quantization.get("rank") if isinstance(quantization.get("rank"), int) else 0,
    }


def select_transformer(package: Path, device: Any) -> dict:
    """The declared single-file transformer of ``package`` that ``device`` runs.

    Among the package's declared checkpoints whose precision the backend
    runs on ``device``, the highest declared rank is taken. With none, the
    refusal names each checkpoint's precision and the device's.
    """
    declared = []
    for path in sorted(package.glob("*.safetensors")):
        declaration = transformer_declaration(path)
        if declaration is not None:
            declared.append(declaration)
    if not declared:
        raise ModelLoadRefusal(
            "This package has no model_index.json and no safetensors file that declares "
            "its quantization, model_class and config"
        )
    usable, reasons = [], []
    device_precisions: dict[type, str] = {}
    for declaration in declared:
        backend = SINGLE_FILE_BACKENDS.get(declaration["method"])
        if backend is None:
            reasons.append(
                f"{declaration['path'].name} declares {declaration['method']} quantization, "
                f"which the Torch runtime does not load as a single file"
            )
            continue
        if backend not in device_precisions:
            # A device the backend cannot run refuses every checkpoint alike.
            device_precisions[backend] = backend.device_precision(declaration["path"], device)
        try:
            precision = backend.checkpoint_precision(declaration)
        except ModelLoadRefusal as refusal:
            reasons.append(str(refusal))
            continue
        if precision == device_precisions[backend]:
            usable.append((backend, declaration))
        else:
            reasons.append(
                f"{declaration['path'].name} holds {precision} weights; this GPU runs "
                f"{device_precisions[backend]} SVDQ kernels"
            )
    if not usable:
        raise ModelLoadRefusal("; ".join(reasons))
    backend, declaration = min(usable, key=lambda item: (-item[1]["rank"], item[1]["path"].name))
    return {**declaration, "backend": backend}


# --- Pipeline declarations ------------------------------------------------


def _accepts_prompt(class_name: str, call_parameters: Mapping) -> None:
    if "prompt" not in call_parameters:
        raise ModelLoadRefusal(f"{class_name} is not an image pipeline: its call takes no prompt")


def validate_image_index(index: dict) -> type:
    """The declared pipeline class, once it is checked to take a prompt."""
    return validate_pipeline_index(index, _accepts_prompt)


def _call_parameters(pipeline: Any) -> Mapping:
    try:
        return inspect.signature(pipeline.__call__).parameters
    except (TypeError, ValueError):
        raise ModelLoadRefusal(f"{type(pipeline).__name__} does not declare its call parameters")


def _needs_input_image(parameters: Mapping) -> bool:
    image = parameters.get("image")
    return image is not None and image.default is inspect.Parameter.empty


def text_to_image(pipeline: Any) -> Any:
    """``pipeline`` itself, or the text-to-image pipeline its components map to."""
    if not _needs_input_image(_call_parameters(pipeline)):
        return pipeline
    diffusers = _import_library("diffusers")
    try:
        return diffusers.AutoPipelineForText2Image.from_pipe(pipeline)
    except (ValueError, KeyError, TypeError):
        raise ModelLoadRefusal(
            f"{type(pipeline).__name__} needs an input image, which image requests do not "
            "carry, and diffusers maps it to no text-to-image pipeline"
        ) from None


def _positive_int(value: Any) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        return None
    return value


def _dimension_multiple(pipeline: Any) -> int:
    """The output granularity the pipeline declares through its image processor.

    Pipelines that patchify latents declare it there (VAE factor times patch);
    otherwise the VAE factor. With neither, any size is passed through.
    """
    processor = getattr(pipeline, "image_processor", None)
    config = getattr(processor, "config", None)
    declared = getattr(config, "vae_scale_factor", None)
    if declared is None and isinstance(config, Mapping):
        declared = config.get("vae_scale_factor")
    return (
        _positive_int(declared) or _positive_int(getattr(pipeline, "vae_scale_factor", None)) or 1
    )


def _default(parameters: Mapping, name: str) -> Any:
    parameter = parameters.get(name)
    if parameter is None or parameter.default is inspect.Parameter.empty:
        return None
    return parameter.default


# --- Loading --------------------------------------------------------------


def device_dtype(device: Any) -> Any:
    """bfloat16 where the device computes it natively, else float16.

    The CPU and current NVIDIA GPUs compute bfloat16; older GPUs (Turing)
    do not, and their kernels run float16.
    """
    import torch

    if getattr(device, "type", None) != "cuda":
        return torch.bfloat16
    # Asked of the target device, and without emulation: Torch reports
    # emulated bfloat16 as supported on Turing, whose kernels run float16.
    with torch.cuda.device(device):
        native = torch.cuda.is_bf16_supported(including_emulation=False)
    return torch.bfloat16 if native else torch.float16


def load_image_pipeline(
    model_path: Path, device: Any, pipeline_path: Path | None = None
) -> "DiffusersImageAdapter":
    """Load a declared Diffusers image package, or refuse with the reason.

    ``model_path`` is a pipeline package, or, with ``pipeline_path`` naming
    the base pipeline package, a package of single-file transformers that
    declare themselves.
    """
    on_cpu = getattr(device, "type", None) == "cpu"
    if not model_path.is_dir():
        raise ModelLoadRefusal("An image model must be a library package directory")
    overrides: dict[str, Any] = {}
    if pipeline_path is None:
        base = model_path
    else:
        base = pipeline_path
        if (model_path / "model_index.json").is_file():
            raise ModelLoadRefusal(
                "This package is a whole pipeline; it is loaded on its own, not over a base"
            )
        declaration = select_transformer(model_path, device)
    if not base.is_dir():
        raise ModelLoadRefusal("The base pipeline package is missing")
    index = read_pipeline_index(base)
    pipeline_class = validate_image_index(index)
    if pipeline_path is not None:
        declared_architecture = (index.get("transformer") or [None, None])[1]
        if declaration["architecture"] != declared_architecture:
            raise ModelLoadRefusal(
                f"{declaration['path'].name} declares a {declaration['architecture']} "
                f"transformer; the base pipeline's transformer is {declared_architecture}"
            )
        index = {name: value for name, value in index.items() if name != "transformer"}
    # The base package's own checks run before any multi-GB transformer loads.
    require_safetensors_components(base, index)
    methods = prepare_declared_quantization(base, index)
    variant = declared_variant(base, index)
    dtype = device_dtype(device)
    if pipeline_path is not None:
        overrides["transformer"] = declaration["backend"].load(
            declaration["path"], declaration, dtype
        )

    try:
        pipeline = pipeline_class.from_pretrained(
            str(base),
            torch_dtype=dtype,
            local_files_only=True,
            use_safetensors=True,
            trust_remote_code=False,
            **({"variant": variant} if variant else {}),
            # A backend-loaded transformer is already materialized.
            **({"low_cpu_mem_usage": False, **overrides} if overrides else {}),
        )
        if on_cpu:
            pipeline.to(device)
    except ModelLoadRefusal:
        raise
    except Exception as error:
        if on_cpu and methods:
            # Quantizers such as bitsandbytes need a GPU and fail with their
            # own words on the CPU.
            raise ModelLoadRefusal(
                f"This package declares {', '.join(methods)} quantization, which did not load "
                f"on the CPU ({type(error).__name__}: {error}); this preset runs on the CPU, "
                "so choose a GPU preset"
            ) from error
        raise
    pipeline = text_to_image(pipeline)
    adapter = DiffusersImageAdapter(pipeline, device)
    if not on_cpu:
        pipeline.enable_model_cpu_offload(device=device)
    return adapter


class DiffusersImageAdapter:
    """One loaded text-to-image pipeline, driven only by what it declares."""

    max_pixels = None
    peak_bytes_per_pixel = None

    def __init__(self, pipeline: Any, device: Any):
        name = type(pipeline).__name__
        parameters = _call_parameters(pipeline)
        missing = [param for param in REQUIRED_CALL_PARAMETERS if param not in parameters]
        if missing:
            raise ModelLoadRefusal(f"{name} does not accept: {', '.join(missing)}")
        self.pipeline = pipeline
        self.device = device
        self.dimension_multiple = _dimension_multiple(pipeline)
        self.steps = _positive_int(_default(parameters, "num_inference_steps"))
        if self.steps is None:
            raise ModelLoadRefusal(f"{name} declares no default num_inference_steps")
        # A pipeline whose call takes no guidance scale applies no
        # classifier-free guidance, which the result reports as 0.0.
        self.accepts_guidance = "guidance_scale" in parameters
        guidance = _default(parameters, "guidance_scale")
        self.guidance = (
            float(guidance)
            if isinstance(guidance, (int, float)) and not isinstance(guidance, bool)
            else 0.0
        )
        self.memory_policy = (
            CPU_MEMORY_POLICY if getattr(device, "type", None) == "cpu" else MEMORY_POLICY
        )

    def generate(
        self,
        prompt: str,
        width: int,
        height: int,
        seed: int,
        cancel: threading.Event,
        steps: int | None = None,
        guidance: float | None = None,
    ):
        """Generate one image; ``steps``/``guidance`` omitted use the pipeline's defaults."""
        import torch

        if guidance is not None and not self.accepts_guidance:
            raise ValueError("this pipeline takes no guidance_scale")
        sampling = {"num_inference_steps": steps if steps is not None else self.steps}
        if guidance is not None:
            sampling["guidance_scale"] = guidance

        def checkpoint(_pipeline, _step, _timestep, callback_kwargs):
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            return callback_kwargs

        if cancel.is_set():
            raise GenerationCancelled("Generation cancelled")
        multiple = self.dimension_multiple
        pipeline_width = (width + multiple - 1) // multiple * multiple
        pipeline_height = (height + multiple - 1) // multiple * multiple
        failure = None
        try:
            with torch.inference_mode():
                result = self.pipeline(
                    prompt=prompt,
                    width=pipeline_width,
                    height=pipeline_height,
                    **sampling,
                    generator=torch.Generator(device="cpu").manual_seed(seed),
                    callback_on_step_end=checkpoint,
                ).images[0]
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            if (pipeline_width, pipeline_height) != (width, height) and result.size == (
                pipeline_width,
                pipeline_height,
            ):
                left = (pipeline_width - width) // 2
                top = (pipeline_height - height) // 2
                result = result.crop((left, top, left + width, top + height))
            return result
        except BaseException as error:
            failure = error
            raise
        finally:
            # Kernels and offload hooks finish before the caller releases the
            # device lease, even on cancellation or out-of-memory.
            try:
                finish_device_work(self.device, failure)
            finally:
                free = getattr(self.pipeline, "maybe_free_model_hooks", None)
                if callable(free):
                    free()
