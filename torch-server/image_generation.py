"""Generic Diffusers image adapter; Pumas holds no per-model code.

A package declares what this adapter needs. ``model_index.json`` names the
pipeline and component classes, each component's ``config.json`` its
quantization, and the pipeline's ``__call__`` signature its inputs and
defaults. A package is refused, with the missing declaration named, when any
of these cannot be read. The shared declaration checks live in
``diffusers_package``.

One package can serve three kinds of request: from text, from an image, and
from an image with a mask of what may change. Which pipeline runs each is read
from the pipelines' own calls (``image``, ``mask_image``, ``strength``) and from
the counterparts diffusers' AutoPipeline mappings give the declared class. A
counterpart is built from the loaded components, so it holds the same weights.
The slot reports what was found; a request for the rest is refused.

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
import logging
import struct
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping

from diffusers_package import (
    _import_library,
    _public_class,
    declared_variant,
    prepare_declared_quantization,
    read_pipeline_index,
    require_safetensors_components,
    unshared_components,
    validate_pipeline_index,
)
from diffusion import GenerationCancelled, SharedOffload, finish_device_work
from image_input import fit_mask, fit_source
from validation import ModelLoadRefusal

logger = logging.getLogger(__name__)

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
# Call parameters an edit passes when the pipeline takes them. A pipeline that
# takes no width and height generates at its source image's size.
EDIT_CALL_PARAMETERS = ("image", "mask_image", "strength", "max_area", "guidance_scale")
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


def _declares_no_default(parameters: Mapping, name: str) -> bool:
    parameter = parameters.get(name)
    return parameter is not None and parameter.default is inspect.Parameter.empty


def _counterpart(pipeline: Any, task: str) -> Any | None:
    """The pipeline diffusers' ``task`` mapping gives ``pipeline``, over its loaded components.

    ``pipeline`` itself when the mapping gives its own class, and None when
    there is no mapping or the counterpart would not share the components.
    ``AutoPipeline*.from_pipe`` constructs the class and casts nothing, unlike
    ``DiffusionPipeline.from_pipe``.
    """
    auto_pipeline = getattr(_import_library("diffusers"), task, None)
    if auto_pipeline is None:
        return None
    scheduler = getattr(pipeline, "scheduler", None)
    config = getattr(scheduler, "_internal_dict", None)
    try:
        counterpart = auto_pipeline.from_pipe(pipeline)
    except ValueError as error:
        # What diffusers raises for a class it does not map.
        logger.info("%s has no %s counterpart (%s)", type(pipeline).__name__, task, error)
        return None
    except Exception:
        logger.warning(
            "Building the %s counterpart of %s failed; it stays unavailable",
            task,
            type(pipeline).__name__,
            exc_info=True,
        )
        return None
    finally:
        # A constructor may change the scheduler it is given (Stable Diffusion's
        # inpainting sets skip_prk_steps); the loaded one stays as declared.
        changed = getattr(scheduler, "_internal_dict", None)
        if changed is not config:
            scheduler._internal_dict = config
    if type(counterpart) is type(pipeline):
        return pipeline
    taken = getattr(counterpart, "components", {})
    loaded = {name: value for name, value in pipeline.components.items() if name in taken}
    unshared = unshared_components(loaded, counterpart)
    if unshared:
        logger.warning(
            "%s did not share components %s; it stays unavailable",
            type(counterpart).__name__,
            ", ".join(unshared),
        )
        return None
    if changed is not config:
        # It keeps its change on a scheduler of its own, which holds no weights.
        counterpart.scheduler = type(scheduler).from_config(changed)
    return counterpart


@dataclass(frozen=True)
class RequestPipelines:
    """The pipeline that runs each kind of request, or None where nothing can."""

    text: Any | None
    image: Any | None
    mask: Any | None


def request_pipelines(pipeline: Any) -> RequestPipelines:
    """Which pipelines over ``pipeline``'s components serve text, an image, and a mask.

    Diffusers declares ``image=None`` even where a call fails without one, so
    a default does not make an image optional. A call that takes ``mask_image``
    or ``strength`` starts from an image, and so does a class that is its own
    image-to-image counterpart but not its own text-to-image one.
    """
    parameters = _call_parameters(pipeline)
    if "layers" in parameters:
        raise ModelLoadRefusal(
            f"{type(pipeline).__name__} makes a set of layers, which this runtime cannot "
            "return as one image"
        )
    needs_image = _declares_no_default(parameters, "image")
    if "control_image" in parameters or getattr(pipeline, "controlnet", None) is not None:
        # Its image steers the layout; it is not one to edit.
        text = _counterpart(pipeline, "AutoPipelineForText2Image") if needs_image else pipeline
        return RequestPipelines(text=text, image=None, mask=None)
    if "mask_image" in parameters:
        # Inpainting weights: without a mask they are not what was published.
        return RequestPipelines(text=None, image=None, mask=pipeline)
    image = _counterpart(pipeline, "AutoPipelineForImage2Image")
    mask = _counterpart(pipeline, "AutoPipelineForInpainting")
    text = pipeline
    if "image" in parameters:
        if needs_image or image is pipeline or "strength" in parameters:
            text = _counterpart(pipeline, "AutoPipelineForText2Image")
        image = image or pipeline
    return RequestPipelines(text=text, image=image, mask=mask)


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
    # Found before offload, from modules that carry no hooks yet.
    return image_adapter(pipeline, device)


class ImageRefusal(Exception):
    """A request the loaded pipelines do not serve, with a caller-safe reason."""

    def __init__(self, code: str, message: str, **facts):
        super().__init__(message)
        self.code = code
        self.message = message
        self.facts = facts


@dataclass(frozen=True)
class ImageEdit:
    """A decoded source image, its optional mask of the same size, and how far it may change."""

    image: Any
    mask: Any | None = None
    strength: float | None = None


@dataclass(frozen=True)
class Variant:
    """One pipeline that serves a kind of request, and what its call declares."""

    pipeline: Any
    takes: frozenset[str]
    dimension_multiple: int
    steps: int
    # A pipeline whose call takes no guidance scale applies no classifier-free
    # guidance, which the result reports as 0.0.
    guidance: float
    strength: float | None

    @property
    def accepts_guidance(self) -> bool:
        return "guidance_scale" in self.takes

    @property
    def accepts_strength(self) -> bool:
        return "strength" in self.takes

    @property
    def takes_a_reference(self) -> bool:
        """Whether the image is looked at, rather than the picture the output starts from."""
        return not {"strength", "mask_image"} & self.takes and {"width", "height"} <= self.takes

    def edit_facts(self) -> dict:
        """What the slot reports about an edit this pipeline runs."""
        return {"accepts_strength": self.accepts_strength, "default_strength": self.strength}


def _number(value: Any) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return float(value)


def derive_variant(pipeline: Any, required: tuple[str, ...]) -> Variant:
    """What ``pipeline``'s call declares, or a refusal naming what it lacks."""
    name = type(pipeline).__name__
    parameters = _call_parameters(pipeline)
    missing = [param for param in required if param not in parameters]
    if missing:
        raise ModelLoadRefusal(f"{name} does not accept: {', '.join(missing)}")
    steps = _positive_int(_default(parameters, "num_inference_steps"))
    if steps is None:
        raise ModelLoadRefusal(f"{name} declares no default num_inference_steps")
    return Variant(
        pipeline=pipeline,
        takes=frozenset(parameters),
        dimension_multiple=_dimension_multiple(pipeline),
        steps=steps,
        guidance=_number(_default(parameters, "guidance_scale")) or 0.0,
        strength=_number(_default(parameters, "strength")),
    )


def _edit_variant(pipeline: Any | None, *images: str) -> Variant | None:
    """The variant that edits through ``pipeline``, or None when it cannot be driven."""
    if pipeline is None:
        return None
    size = ("height", "width")
    required = tuple(param for param in REQUIRED_CALL_PARAMETERS if param not in size) + images
    passed = {*REQUIRED_CALL_PARAMETERS, *EDIT_CALL_PARAMETERS}
    parameters = _call_parameters(pipeline)
    try:
        unknown = [
            name
            for name, parameter in parameters.items()
            if name not in passed
            and parameter.default is inspect.Parameter.empty
            and parameter.kind
            not in (inspect.Parameter.VAR_POSITIONAL, inspect.Parameter.VAR_KEYWORD)
        ]
        if unknown:
            raise ModelLoadRefusal(f"{type(pipeline).__name__} also needs: {', '.join(unknown)}")
        return derive_variant(pipeline, required)
    except ModelLoadRefusal as refusal:
        logger.warning("Edits stay unavailable: %s", refusal)
        return None


def image_adapter(pipeline: Any, device: Any) -> "DiffusersImageAdapter":
    """The adapter over everything ``pipeline``'s loaded components can serve."""
    found = request_pipelines(pipeline)
    image = _edit_variant(found.image, "image")
    mask = _edit_variant(found.mask, "image", "mask_image")
    try:
        text = found.text and derive_variant(found.text, REQUIRED_CALL_PARAMETERS)
    except ModelLoadRefusal as refusal:
        if image is None and mask is None:
            raise
        logger.warning("Text requests stay unavailable: %s", refusal)
        text = None
    offload = SharedOffload(device, armed=None)
    # Each edit pipeline arms offload once here, so one that cannot is dropped
    # at load rather than failing a request.
    image, mask = (_offloadable(variant, offload) for variant in (image, mask))
    if text is None and image is None and mask is None:
        raise ModelLoadRefusal(
            f"{type(pipeline).__name__} needs an input image, diffusers maps it to no "
            "text-to-image pipeline, and this runtime cannot drive it with an image"
        )
    offload.arm(next(variant for variant in (text, image, mask) if variant is not None).pipeline)
    return DiffusersImageAdapter(text, image, mask, offload)


def _offloadable(variant: Variant | None, offload: SharedOffload) -> Variant | None:
    if variant is None:
        return None
    try:
        offload.arm(variant.pipeline)
    except Exception:
        logger.warning(
            "%s cannot use model CPU offload; its edits stay unavailable",
            type(variant.pipeline).__name__,
            exc_info=True,
        )
        return None
    return variant


class DiffusersImageAdapter:
    """One loaded image package, driven only by what its pipelines declare.

    ``text``, ``image`` and ``mask`` run a request without an image, with one,
    and with one and its mask; None marks what the package does not serve.
    """

    max_pixels = None
    peak_bytes_per_pixel = None

    def __init__(
        self,
        text: Variant | None,
        image: Variant | None,
        mask: Variant | None,
        offload: SharedOffload,
    ):
        self._text = text
        self._image = image
        self._mask = mask
        self._offload = offload
        self.device = offload.device
        self.memory_policy = (
            CPU_MEMORY_POLICY if getattr(self.device, "type", None) == "cpu" else MEMORY_POLICY
        )

    def slot_facts(self) -> dict:
        """The slot's ``image_generation`` facts as the provider protocol reports them."""
        facts: dict[str, Any] = {"accepts_text": self._text is not None}
        if self._image is not None:
            facts["image"] = self._image.edit_facts()
        if self._mask is not None:
            facts["mask"] = self._mask.edit_facts()
        return facts

    def variant(self, edit: ImageEdit | None) -> Variant:
        """The variant that runs a request, or an :class:`ImageRefusal`."""
        if edit is None:
            if self._text is None:
                raise ImageRefusal(
                    "unsupported_input",
                    "This model edits an image; send one with the prompt",
                    input="text",
                )
            return self._text
        if edit.mask is not None:
            if self._mask is None:
                raise ImageRefusal(
                    "unsupported_input",
                    "This model's pipelines take no mask; send the image without one",
                    input="mask",
                )
            variant = self._mask
        elif self._image is None:
            raise ImageRefusal(
                "unsupported_input",
                "This model edits only where a mask says; add a mask"
                if self._mask is not None
                else "This model's pipelines take no input image",
                input="image",
            )
        else:
            variant = self._image
        if edit.strength is not None and not variant.accepts_strength:
            raise ImageRefusal(
                "unsupported_option",
                "This model takes the image as a reference and has no strength",
                option="strength",
            )
        return variant

    def generate(
        self,
        prompt: str,
        width: int,
        height: int,
        seed: int,
        cancel: threading.Event,
        steps: int | None = None,
        guidance: float | None = None,
        edit: ImageEdit | None = None,
    ):
        """Generate one image; omitted sampling uses the running pipeline's own defaults."""
        import torch

        variant = self.variant(edit)
        if guidance is not None and not variant.accepts_guidance:
            raise ValueError("this pipeline takes no guidance_scale")
        steps = steps if steps is not None else variant.steps
        sampling = {"num_inference_steps": steps}
        if guidance is not None:
            sampling["guidance_scale"] = guidance
        denoised = False

        def checkpoint(_pipeline, _step, _timestep, callback_kwargs):
            nonlocal denoised
            denoised = True
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            return callback_kwargs

        if cancel.is_set():
            raise GenerationCancelled("Generation cancelled")
        multiple = variant.dimension_multiple
        canvas = (
            (width + multiple - 1) // multiple * multiple,
            (height + multiple - 1) // multiple * multiple,
        )
        arguments = {"prompt": prompt, "width": canvas[0], "height": canvas[1]}
        if edit is not None:
            arguments = _edit_arguments(variant, edit, arguments, (width, height), canvas)
            if edit.mask is not None and not _marks_a_latent(
                variant.pipeline, arguments["mask_image"]
            ):
                raise ImageRefusal(
                    "mask_too_small",
                    "The mask's white is too thin for this model to see; paint a larger area",
                )
        self._offload.arm(variant.pipeline)
        failure = None
        try:
            with torch.inference_mode():
                result = variant.pipeline(
                    **arguments,
                    **sampling,
                    generator=torch.Generator(device="cpu").manual_seed(seed),
                    callback_on_step_end=checkpoint,
                ).images[0]
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            if edit is not None and result.size != canvas:
                # Some edit pipelines choose their own size for the shape they
                # are given (QwenImageEditInpaintPipeline: about a megapixel).
                result = result.resize(canvas)
            if canvas != (width, height) and result.size == canvas:
                left = (canvas[0] - width) // 2
                top = (canvas[1] - height) // 2
                result = result.crop((left, top, left + width, top + height))
            return result
        except BaseException as error:
            failure = error
            strength = None
            if edit is not None:
                strength = edit.strength if edit.strength is not None else variant.strength
            if (
                isinstance(error, (ValueError, IndexError))
                and not denoised
                and strength is not None
                and int(steps * strength) < 1
            ):
                # Diffusers skips the steps before the strength's noise level.
                raise ImageRefusal(
                    "strength_too_low",
                    f"strength {strength:g} leaves none of the {steps} steps to run; "
                    "raise the strength or the steps",
                    steps=steps,
                ) from error
            raise
        finally:
            # Kernels and offload hooks finish before the caller releases the
            # device lease, even on cancellation or out-of-memory.
            try:
                finish_device_work(self.device, failure)
            finally:
                free = getattr(variant.pipeline, "maybe_free_model_hooks", None)
                if callable(free):
                    free()


def _marks_a_latent(pipeline: Any, mask: Any) -> bool:
    """Whether a fitted mask still marks something at the size the model works in.

    The inpainting pipelines shrink the mask to one value per latent cell by
    reading every ``vae_scale_factor``-th pixel, so thinner marks can vanish
    and the whole run would return the source.
    """
    import numpy as np

    cell = _positive_int(getattr(pipeline, "vae_scale_factor", None)) or 1
    return bool(np.asarray(mask)[::cell, ::cell].any())


def _edit_arguments(
    variant: Variant,
    edit: ImageEdit,
    arguments: dict,
    size: tuple[int, int],
    canvas: tuple[int, int],
) -> dict:
    """The call arguments of an edit: ``arguments`` the pipeline takes, and its images.

    An image the output starts from is fitted to the output. A reference is
    handed over whole, as it is not a picture of the output's own frame.
    """
    arguments = {name: value for name, value in arguments.items() if name in variant.takes}
    if variant.takes_a_reference:
        arguments["image"] = edit.image
    else:
        arguments["image"] = fit_source(edit.image, size, canvas)
    if edit.mask is not None:
        arguments["mask_image"] = fit_mask(edit.mask, size, canvas)
    if edit.strength is not None:
        arguments["strength"] = edit.strength
    if "max_area" in variant.takes:
        # FLUX.1 Kontext scales the requested size to this many pixels, about
        # one megapixel unless told otherwise.
        arguments["max_area"] = canvas[0] * canvas[1]
    return arguments
