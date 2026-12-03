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
pipeline's transformer class. Each backend's hardware needs come from the
declared weight format, so a refusal names the requirement, never a model.

Placement follows the preset: on a GPU the pipeline uses model CPU offload,
on the CPU it lives in system memory and runs there, slowly.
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

    The kernels each declared weight format needs, as CUDA compute
    capabilities; a format outside this table is refused by name.
    """

    method = "svdquant"
    module = "nunchaku"
    # Declared weight dtype -> (minimum CUDA compute capability, requirement).
    weights = {
        "fp4_e2m1_all": ((12, 0), "FP4 SVDQ kernels need a CUDA sm_120 GPU"),
        "int4": ((7, 5), "INT4 SVDQ kernels need a CUDA GPU of compute capability 7.5 or newer"),
    }

    @classmethod
    def requirement(cls, declaration: Mapping, device: Any) -> str | None:
        """Why ``device`` cannot run this checkpoint, or None when it can."""
        dtype = declaration["quantization"].get("weight", {}).get("dtype")
        known = cls.weights.get(dtype)
        if known is None:
            return (
                f"This checkpoint declares SVDQuant {dtype!r} weights, which this adapter "
                f"does not load (supported: {', '.join(sorted(cls.weights))})"
            )
        minimum, requirement = known
        if getattr(device, "type", None) != "cuda":
            return f"{requirement}; this preset does not run on a CUDA GPU"
        import torch

        if tuple(torch.cuda.get_device_capability(device)) < minimum:
            return f"{requirement}; this GPU is older"
        return None

    @classmethod
    def load(cls, path: Path, declaration: Mapping) -> Any:
        import torch

        try:
            library = _import_library(cls.module)
        except ModelLoadRefusal:
            raise ModelLoadRefusal(
                f"{path.name} declares {cls.method} quantization, which loads through the "
                f"{cls.module} extra; this Torch runtime was installed without it"
            ) from None
        name = declaration["model_class"]
        transformer_class = _public_class(library, name)
        if transformer_class is None or not issubclass(transformer_class, torch.nn.Module):
            raise ModelLoadRefusal(
                f"This checkpoint names {name!r}, which the installed {cls.module} does not export"
            )
        from nunchaku_compat import declared_class

        return declared_class(name, transformer_class).from_pretrained(
            str(path), torch_dtype=torch.bfloat16
        )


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

    Among the package's declared checkpoints the device supports, the first
    weight format in its backend's table and then the highest declared rank
    is taken. With none, the refusal names every requirement.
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
    for declaration in declared:
        backend = SINGLE_FILE_BACKENDS.get(declaration["method"])
        if backend is None:
            reasons.append(
                f"{declaration['path'].name} declares {declaration['method']} quantization, "
                f"which the Torch runtime does not load as a single file"
            )
            continue
        reason = backend.requirement(declaration, device)
        if reason is None:
            usable.append((backend, declaration))
        elif reason not in reasons:
            reasons.append(reason)
    if not usable:
        raise ModelLoadRefusal("; ".join(reasons))

    def order(item):
        backend, declaration = item
        formats = list(backend.weights)
        dtype = declaration["quantization"].get("weight", {}).get("dtype")
        return (formats.index(dtype), -declaration["rank"], declaration["path"].name)

    backend, declaration = min(usable, key=order)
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
        overrides["transformer"] = declaration["backend"].load(declaration["path"], declaration)
        index = {name: value for name, value in index.items() if name != "transformer"}
    require_safetensors_components(base, index)
    methods = prepare_declared_quantization(base, index)
    variant = declared_variant(base, index)
    import torch

    try:
        pipeline = pipeline_class.from_pretrained(
            str(base),
            torch_dtype=torch.bfloat16,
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
        guidance = _default(parameters, "guidance_scale")
        self.guidance = (
            float(guidance)
            if isinstance(guidance, (int, float)) and not isinstance(guidance, bool)
            else 0.0
        )
        self.memory_policy = (
            CPU_MEMORY_POLICY if getattr(device, "type", None) == "cpu" else MEMORY_POLICY
        )

    def generate(self, prompt: str, width: int, height: int, seed: int, cancel: threading.Event):
        import torch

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
                    num_inference_steps=self.steps,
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
