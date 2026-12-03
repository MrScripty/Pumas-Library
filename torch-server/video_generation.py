"""Generic Diffusers video adapter; Pumas holds no per-model code.

The package declares everything this adapter needs. ``model_index.json``
names the pipeline class and its components, the loaded pipeline exposes its
VAE compression factors, the transformer config its patch size, and the
pipeline's ``__call__`` signature its inputs and defaults. A package is
refused, with the missing declaration named, when any of these cannot be read;
no value is guessed.

Nothing from the model repository is executed. Diffusers imports and
instantiates the classes ``model_index.json`` names, so each must be a class the
installed ``diffusers`` or ``transformers`` package exports, and the pipeline
must be a ``DiffusionPipeline`` that generates frames (its call takes
``num_frames``). Weights are read from safetensors only, from local files only.

Declared quantization is honoured: a component ``config.json`` whose
``quantization_config`` names a ``quant_method`` gets that method's backend
imported before loading, and the library that loads the component must then
recognize the method, so no component silently loads unquantized.

Image conditioning uses the declared pipeline's own call when it takes
``image``; otherwise the one diffusers pipeline class with the same components
whose call takes ``image`` and ``num_frames`` (for example LTX-2's
image-to-video class), built from the already loaded components.

Frames are encoded by the host's ``ffmpeg`` executable, a host-owned tool that
Pumas never installs: H.264 MP4 when it has ``libx264``, VP9 WebM otherwise.
"""

from __future__ import annotations

import importlib
import inspect
import json
import logging
import os
import secrets
import shutil
import subprocess
import tempfile
import threading
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any, Callable, Mapping

from diffusion import GenerationCancelled, finish_device_work
from validation import ModelLoadRefusal

logger = logging.getLogger(__name__)

DIFFUSERS_VIDEO = "diffusers-video"
MEMORY_POLICY = "model_cpu_offload"
# On a CPU device the pipeline lives in system memory; there is nothing to offload.
CPU_MEMORY_POLICY = "cpu"
COMPONENT_LIBRARIES = ("diffusers", "transformers")
# Weight formats a component directory may carry. Only safetensors is loaded.
WEIGHT_SUFFIXES = frozenset({".safetensors", ".bin", ".pt", ".pth", ".ckpt", ".pkl"})
# Names Diffusers pipelines use for their VAE compression factors.
SPATIAL_FACTOR_ATTRIBUTES = ("vae_scale_factor_spatial", "vae_spatial_compression_ratio")
TEMPORAL_FACTOR_ATTRIBUTES = ("vae_scale_factor_temporal", "vae_temporal_compression_ratio")
FPS_PARAMETERS = ("frame_rate", "fps")
# Call parameters this adapter passes; a pipeline without one cannot be driven.
REQUIRED_CALL_PARAMETERS = (
    "prompt",
    "height",
    "width",
    "num_frames",
    "num_inference_steps",
    "generator",
    "output_type",
    "callback_on_step_end",
)
# Request options the package does not declare, and the call parameter each
# drives. Omitted, the pipeline's own call default applies.
SAMPLING_OPTIONS = {"steps": "num_inference_steps", "guidance": "guidance_scale"}
# A declared ``quant_method`` and the module its backend must import as before
# the package loads, for the methods the installed diffusers implements.
# Importing ``sdnq`` is also what registers SDNQ with transformers; diffusers'
# ``DIFFUSERS_SDNQ_TRANSFORMERS`` switch only performs that import and is read
# once when diffusers is first imported, so it is not set here.
# Deliberately absent, so refused: ``gguf`` (GGUF components are not supported,
# ADR 0010) and ``nunchaku_lite`` (diffusers downloads and runs its kernels
# from the Hugging Face Hub).
QUANTIZATION_BACKENDS = {
    "sdnq": "sdnq",
    "bitsandbytes": "bitsandbytes",
    "torchao": "torchao",
    "quanto": "optimum.quanto",
    "modelopt": "modelopt",
    "auto-round": "auto_round",
    "bfl": "accelerate",
}
# Liveness bound on the host encoder listing, which answers immediately.
ENCODER_PROBE_SECONDS = 60


class VideoRefusal(Exception):
    """A caller-safe refusal with a stable code (``invalid_request``, ...)."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


class InvalidVideoOutput(RuntimeError):
    """The pipeline returned frames that do not match the admitted request."""


# --- Package declarations -------------------------------------------------


def _public_class(module: Any, name: str) -> type | None:
    if not isinstance(name, str) or not name or name.startswith("_"):
        return None
    value = getattr(module, name, None)
    return value if isinstance(value, type) else None


def _import_library(name: str) -> Any:
    try:
        return importlib.import_module(name)
    except ImportError:
        raise ModelLoadRefusal(f"{name} is not installed in this Torch runtime") from None


def read_pipeline_index(model_dir: Path) -> dict:
    try:
        index = json.loads((model_dir / "model_index.json").read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ModelLoadRefusal("This package has no model_index.json") from None
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        raise ModelLoadRefusal("The package's model_index.json is unreadable") from None
    if not isinstance(index, dict):
        raise ModelLoadRefusal("The package's model_index.json is not an object")
    return index


def _component_module(name: str, library: str) -> Any:
    """The module a component's declared library resolves to.

    diffusers and transformers are loaded by name. A library that names one of
    diffusers' own pipeline packages (``["ltx2", "LTX2TextConnectors"]``)
    resolves, as diffusers itself resolves it, to ``diffusers.pipelines.<name>``:
    still installed diffusers code, never repository code.
    """
    if library in COMPONENT_LIBRARIES:
        return _import_library(library)
    if library.isidentifier() and not library.startswith("_"):
        try:
            return importlib.import_module(f"diffusers.pipelines.{library}")
        except ImportError:
            pass
    raise ModelLoadRefusal(
        f"Component {name} names library {library!r}; only "
        f"{' and '.join(COMPONENT_LIBRARIES)} components and diffusers' own "
        "pipeline packages are loaded"
    )


def validate_video_index(index: dict) -> type:
    """Return the declared pipeline class once every declaration is checked.

    ``_class_name`` must be a ``DiffusionPipeline`` subclass exported by the
    installed diffusers whose call takes ``num_frames``. Each list-valued entry
    is a component ``[library, class]`` (or ``[null, null]`` for an absent
    optional one) naming a class its library exports. Other entries are
    pipeline configuration values and must be JSON scalars.
    """
    diffusers = _import_library("diffusers")
    class_name = index.get("_class_name")
    pipeline_class = _public_class(diffusers, class_name)
    base = getattr(diffusers, "DiffusionPipeline", None)
    if pipeline_class is None or not isinstance(base, type):
        raise ModelLoadRefusal(
            f"model_index.json names pipeline {class_name!r}, which the installed "
            "diffusers does not export"
        )
    if not issubclass(pipeline_class, base):
        raise ModelLoadRefusal(f"{class_name} is not a diffusers pipeline")
    try:
        call_parameters = inspect.signature(pipeline_class.__call__).parameters
    except (TypeError, ValueError):
        raise ModelLoadRefusal(f"{class_name} does not declare its call parameters") from None
    if "num_frames" not in call_parameters:
        raise ModelLoadRefusal(
            f"{class_name} is not a video pipeline: its call takes no num_frames"
        )
    for name, value in index.items():
        if name.startswith("_"):
            continue
        if not isinstance(value, list):
            if value is not None and not isinstance(value, (bool, int, float, str)):
                raise ModelLoadRefusal(f"model_index.json entry {name} is not a supported value")
            continue
        if value == [None, None]:
            continue
        if len(value) != 2 or not all(isinstance(part, str) for part in value):
            raise ModelLoadRefusal(f"Component {name} must name [library, class]")
        library, component_class = value
        module = _component_module(name, library)
        if _public_class(module, component_class) is None:
            raise ModelLoadRefusal(
                f"Component {name} names {component_class!r}, which the installed "
                f"{library} does not export"
            )
    return pipeline_class


def components(index: dict) -> list[str]:
    """Names of the components the package declares and diffusers will load."""
    return sorted(
        name
        for name, value in index.items()
        if not name.startswith("_") and isinstance(value, list) and value != [None, None]
    )


def require_safetensors_components(model_dir: Path, index: dict) -> None:
    """Refuse a component that is missing or carries only pickle weights."""
    for name in components(index):
        directory = model_dir / name
        if not directory.is_dir():
            raise ModelLoadRefusal(f"Component directory is missing: {name}")
        suffixes = {path.suffix for path in directory.iterdir() if path.suffix in WEIGHT_SUFFIXES}
        if suffixes and ".safetensors" not in suffixes:
            raise ModelLoadRefusal(
                f"Component {name} must provide .safetensors weights; "
                "pickle checkpoints (.bin, .pt) are not loaded"
            )


# --- Declared quantization ------------------------------------------------


def _registry_key(quantization: dict) -> str:
    """The key diffusers and transformers look a quantization config up by."""
    if quantization.get("load_in_4bit"):
        return "bitsandbytes_4bit"
    if quantization.get("load_in_8bit"):
        return "bitsandbytes_8bit"
    return quantization["quant_method"]


def declared_quantization(model_dir: Path, index: dict) -> dict[str, dict]:
    """``quantization_config`` of each component whose ``config.json`` declares one."""
    declared = {}
    for name in components(index):
        path = model_dir / name / "config.json"
        try:
            config = json.loads(path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            continue
        except (OSError, UnicodeDecodeError, json.JSONDecodeError):
            raise ModelLoadRefusal(f"Component {name}'s config.json is unreadable") from None
        quantization = config.get("quantization_config") if isinstance(config, dict) else None
        if quantization is None:
            continue
        method = quantization.get("quant_method") if isinstance(quantization, dict) else None
        if not isinstance(method, str) or not method:
            raise ModelLoadRefusal(
                f"Component {name} declares a quantization_config without a quant_method"
            )
        declared[name] = quantization
    return declared


def prepare_declared_quantization(model_dir: Path, index: dict) -> list[str]:
    """Import every declared quantization backend, or refuse naming what is missing.

    After the import, the library that loads each quantized component must
    recognize its method: transformers otherwise skips an unknown
    ``quantization_config`` with a warning and loads the weights as if they
    were not quantized. Returns the methods prepared.
    """
    declared = declared_quantization(model_dir, index)
    for method in sorted({config["quant_method"] for config in declared.values()}):
        module = QUANTIZATION_BACKENDS.get(method)
        if module is None:
            raise ModelLoadRefusal(
                f"This package declares {method} quantization, which the Torch runtime does "
                f"not load (supported: {', '.join(sorted(QUANTIZATION_BACKENDS))})"
            )
        try:
            importlib.import_module(module)
        except ImportError:
            raise ModelLoadRefusal(
                f"This package declares {method} quantization; the Torch runtime lacks the "
                f"{module} package — reinstall or repair it"
            ) from None
        except Exception:
            logger.warning("Importing quantization backend %s failed", module, exc_info=True)
            raise ModelLoadRefusal(
                f"This package declares {method} quantization; the Torch runtime's {module} "
                "package failed to import — reinstall or repair it"
            ) from None
    for name, config in sorted(declared.items()):
        library = index[name][0]
        try:
            registry = importlib.import_module(f"{library}.quantizers.auto")
            known = registry.AUTO_QUANTIZATION_CONFIG_MAPPING
        except (ImportError, AttributeError):
            known = {}
        if _registry_key(config) not in known:
            raise ModelLoadRefusal(
                f"Component {name} declares {config['quant_method']} quantization, which the "
                f"installed {library} does not recognize; it would load the weights unquantized"
            )
    return sorted({config["quant_method"] for config in declared.values()})


# --- Image-to-video sibling -----------------------------------------------


def _component_parameters(cls: type) -> dict[str, Any] | None:
    """Each ``__init__`` component name and the type it is declared as.

    Names alone do not identify a family: CogVideoX and LTX pipelines both take
    ``scheduler, vae, text_encoder, tokenizer, transformer``. The declared
    component types do.
    """
    try:
        parameters = inspect.signature(cls.__init__).parameters.values()
    except (TypeError, ValueError):
        return None
    return {
        parameter.name: parameter.annotation
        for parameter in parameters
        if parameter.name != "self"
        and parameter.kind not in (parameter.VAR_POSITIONAL, parameter.VAR_KEYWORD)
    }


def _call_parameter_names(cls: type) -> frozenset[str]:
    try:
        return frozenset(inspect.signature(cls.__call__).parameters)
    except (TypeError, ValueError):
        return frozenset()


def find_image_sibling(pipeline_class: type) -> type | None:
    """The one exported pipeline with the same components that takes ``image``.

    A pipeline class whose own call takes ``image`` needs no sibling. Several
    candidates are ambiguous and none is chosen; the slot then takes no image.
    """
    if "image" in _call_parameter_names(pipeline_class):
        return None
    diffusers = _import_library("diffusers")
    base = diffusers.DiffusionPipeline
    wanted = _component_parameters(pipeline_class)
    if not wanted:
        return None
    matches: dict[int, type] = {}
    for name in dir(diffusers):
        if name.startswith("_"):
            continue
        try:
            candidate = getattr(diffusers, name)
        except Exception:
            # An export whose optional dependency is absent cannot be a sibling.
            continue
        if (
            not isinstance(candidate, type)
            or candidate is pipeline_class
            or not issubclass(candidate, base)
            or _component_parameters(candidate) != wanted
            or not {"image", "num_frames"} <= _call_parameter_names(candidate)
        ):
            continue
        matches[id(candidate)] = candidate
    if len(matches) == 1:
        return next(iter(matches.values()))
    if matches:
        logger.warning(
            "%s has several image-to-video siblings (%s); image input stays unavailable",
            pipeline_class.__name__,
            ", ".join(sorted(cls.__name__ for cls in matches.values())),
        )
    return None


def _is_scalar(value: Any) -> bool:
    return value is None or isinstance(value, (bool, int, float, str))


def build_image_sibling(sibling_class: type, pipeline: Any) -> Any | None:
    """Build the sibling from the loaded pipeline's components, sharing every module.

    This is ``DiffusionPipeline.from_pipe`` without its final ``.to(dtype)``:
    that cast defaults to float32, and diffusers refuses any dtype cast of a
    quantized model, so ``from_pipe`` fails for exactly the quantized packages
    this adapter serves. Constructing the class from ``pipeline.components``
    shares the loaded modules and reads nothing from disk.
    """
    loaded = pipeline.components
    try:
        sibling = sibling_class(**loaded)
    except Exception:
        logger.warning(
            "Building %s from the loaded components failed; image input stays unavailable",
            sibling_class.__name__,
            exc_info=True,
        )
        return None
    unshared = [
        name
        for name, value in loaded.items()
        if not _is_scalar(value) and getattr(sibling, name, None) is not value
    ]
    if unshared:
        logger.warning(
            "%s did not share components %s; image input stays unavailable",
            sibling_class.__name__,
            ", ".join(sorted(unshared)),
        )
        return None
    return sibling


# --- Generation facts -----------------------------------------------------


@dataclass(frozen=True)
class GenerationFacts:
    dimension_multiple: int
    frame_multiple: int
    accepts_image: bool
    default_fps: int | float | None
    default_frames: int | None
    default_width: int | None
    default_height: int | None
    default_steps: int
    fps_parameter: str | None
    # Call parameters of SAMPLING_OPTIONS this pipeline takes.
    sampling_parameters: frozenset[str]
    memory_policy: str = MEMORY_POLICY

    def to_dict(self) -> dict:
        """The slot's ``generation`` facts as the provider protocol reports them."""
        return {
            "dimension_multiple": self.dimension_multiple,
            "frame_multiple": self.frame_multiple,
            "accepts_image": self.accepts_image,
            "default_fps": self.default_fps,
            "default_frames": self.default_frames,
            "default_width": self.default_width,
            "default_height": self.default_height,
            "memory_policy": self.memory_policy,
        }


def _positive_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, float) and value.is_integer():
        value = int(value)
    return value if isinstance(value, int) and value > 0 else None


def _declared_factor(pipeline: Any, names: tuple[str, ...]) -> int | None:
    for name in names:
        factor = _positive_int(getattr(pipeline, name, None))
        if factor is not None:
            return factor
    return None


def _config_value(config: Any, name: str) -> Any:
    if isinstance(config, Mapping):
        return config.get(name)
    return getattr(config, name, None)


def _spatial_patch(pipeline: Any) -> int | None:
    transformer = getattr(pipeline, "transformer", None)
    patch = _config_value(getattr(transformer, "config", None), "patch_size")
    if isinstance(patch, (list, tuple)):
        # (t, h, w) patches use h; (h, w) patches use h.
        if len(patch) == 3:
            patch = patch[1]
        elif len(patch) == 2:
            patch = patch[0]
        else:
            return None
    return _positive_int(patch)


def _int_default(parameter: inspect.Parameter | None) -> int | None:
    if parameter is None or parameter.default is inspect.Parameter.empty:
        return None
    return _positive_int(parameter.default)


def derive_generation_facts(pipeline: Any) -> GenerationFacts:
    """Read the facts the loaded pipeline and its configs declare, or refuse."""
    name = type(pipeline).__name__
    try:
        parameters = inspect.signature(pipeline.__call__).parameters
    except (TypeError, ValueError):
        raise ModelLoadRefusal(f"{name} does not declare its call parameters") from None
    missing = [param for param in REQUIRED_CALL_PARAMETERS if param not in parameters]
    if missing:
        raise ModelLoadRefusal(f"{name} does not accept: {', '.join(missing)}")
    spatial = _declared_factor(pipeline, SPATIAL_FACTOR_ATTRIBUTES)
    if spatial is None:
        raise ModelLoadRefusal(f"{name} declares no VAE spatial compression factor")
    temporal = _declared_factor(pipeline, TEMPORAL_FACTOR_ATTRIBUTES)
    if temporal is None:
        raise ModelLoadRefusal(f"{name} declares no VAE temporal compression factor")
    patch = _spatial_patch(pipeline)
    if patch is None:
        raise ModelLoadRefusal(f"{name}'s transformer config declares no patch_size")
    steps = _int_default(parameters["num_inference_steps"])
    if steps is None:
        raise ModelLoadRefusal(f"{name} declares no default num_inference_steps")
    fps_parameter = next((param for param in FPS_PARAMETERS if param in parameters), None)
    default_fps = None
    if fps_parameter is not None:
        declared = parameters[fps_parameter].default
        if isinstance(declared, (int, float)) and not isinstance(declared, bool) and declared > 0:
            default_fps = int(declared) if float(declared).is_integer() else declared
    return GenerationFacts(
        dimension_multiple=spatial * patch,
        frame_multiple=temporal,
        accepts_image="image" in parameters,
        default_fps=default_fps,
        default_frames=_int_default(parameters["num_frames"]),
        default_width=_int_default(parameters["width"]),
        default_height=_int_default(parameters["height"]),
        default_steps=steps,
        fps_parameter=fps_parameter,
        sampling_parameters=frozenset(
            param for param in SAMPLING_OPTIONS.values() if param in parameters
        ),
    )


def check_request(
    facts: GenerationFacts,
    width: int,
    height: int,
    frames: int,
    fps: int | None,
    has_image: bool,
    steps: int | None = None,
    guidance: float | None = None,
) -> int | float:
    """Return the frame rate to encode at, or refuse the request with its reason."""
    for option, value in (("steps", steps), ("guidance", guidance)):
        parameter = SAMPLING_OPTIONS[option]
        if value is not None and parameter not in facts.sampling_parameters:
            raise VideoRefusal(
                "invalid_request",
                f"This model's pipeline takes no {parameter}; omit options.{option}",
            )
    multiple = facts.dimension_multiple
    if width % multiple or height % multiple:
        raise VideoRefusal(
            "invalid_request",
            f"width and height must be multiples of {multiple}; got {width}x{height}",
        )
    if width % 2 or height % 2:
        raise VideoRefusal(
            "invalid_request",
            f"width and height must be even for 4:2:0 video encoding; got {width}x{height}",
        )
    frame_multiple = facts.frame_multiple
    if (frames - 1) % frame_multiple:
        lower = (frames - 1) // frame_multiple * frame_multiple + 1
        raise VideoRefusal(
            "invalid_request",
            f"frames must be {frame_multiple}k+1 for this model; {frames} is not "
            f"(nearest: {lower} or {lower + frame_multiple})",
        )
    if has_image and not facts.accepts_image:
        raise VideoRefusal("invalid_request", "This model does not accept an image")
    resolved = fps if fps is not None else facts.default_fps
    if resolved is None:
        raise VideoRefusal(
            "invalid_request", "This model declares no frame rate; supply options.fps"
        )
    return resolved


# --- Host encoder ---------------------------------------------------------


@dataclass(frozen=True)
class VideoEncoder:
    executable: str
    codec_arguments: tuple[str, ...]
    container: str
    media_type: str
    file_name: str


H264_MP4 = (
    "libx264",
    ("-c:v", "libx264", "-pix_fmt", "yuv420p", "-movflags", "+faststart"),
    "mp4",
    "video/mp4",
    "video.mp4",
)
VP9_WEBM = (
    "libvpx-vp9",
    ("-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-crf", "32", "-b:v", "0"),
    "webm",
    "video/webm",
    "video.webm",
)


def listed_encoders(listing: str) -> set[str]:
    """Encoder names from ``ffmpeg -encoders`` output (rows after the ``------`` rule)."""
    names = set()
    rows = False
    for line in listing.splitlines():
        if line.strip().startswith("------"):
            rows = True
            continue
        fields = line.split()
        if rows and len(fields) >= 2:
            names.add(fields[1])
    return names


def select_encoder(which=shutil.which, run=subprocess.run) -> VideoEncoder:
    """Pick H.264 MP4 or VP9 WebM from the host ffmpeg, or refuse naming what is missing."""
    executable = which("ffmpeg")
    if executable is None:
        raise VideoRefusal(
            "encoder_unavailable",
            "Video encoding needs the ffmpeg executable on the host PATH; it was not found",
        )
    try:
        listing = run(
            [executable, "-hide_banner", "-encoders"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=ENCODER_PROBE_SECONDS,
            check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        logger.warning("Listing the host ffmpeg encoders failed", exc_info=True)
        raise VideoRefusal(
            "encoder_unavailable", "The host ffmpeg did not list its encoders"
        ) from None
    available = listed_encoders(listing or "")
    for encoder, arguments, container, media_type, file_name in (H264_MP4, VP9_WEBM):
        if encoder in available:
            return VideoEncoder(executable, arguments, container, media_type, file_name)
    raise VideoRefusal(
        "encoder_unavailable",
        "The host ffmpeg has neither the libx264 (H.264) nor the libvpx-vp9 (VP9) encoder",
    )


def _remove(path: Path) -> None:
    try:
        path.unlink()
    except FileNotFoundError:
        pass


def encode_frames(
    encoder: VideoEncoder,
    frames: Any,
    fps: int | float,
    output_dir: Path,
    cancel: threading.Event,
    popen=subprocess.Popen,
) -> Path:
    """Pipe uint8 RGB frames (F, H, W, 3) to ffmpeg and publish the file atomically.

    The encoder writes a hidden temporary name in ``output_dir``; only a
    complete encode is renamed to ``encoder.file_name``. Cancellation or
    failure removes the temporary file.
    """
    count, height, width, _channels = frames.shape
    temporary = output_dir / f".{encoder.file_name}.{secrets.token_hex(8)}.partial"
    final = output_dir / encoder.file_name
    arguments = [
        encoder.executable,
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-framerate",
        str(fps),
        "-i",
        "pipe:0",
        "-an",
        *encoder.codec_arguments,
        "-f",
        encoder.container,
        "-n",
        str(temporary),
    ]
    with tempfile.TemporaryFile() as diagnostics:
        process = popen(
            arguments, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=diagnostics
        )
        try:
            try:
                for index in range(count):
                    if cancel.is_set():
                        raise GenerationCancelled("Generation cancelled")
                    process.stdin.write(frames[index].tobytes())
                process.stdin.close()
            except BrokenPipeError:
                # ffmpeg stopped reading; its exit status carries the failure.
                try:
                    process.stdin.close()
                except OSError:
                    pass
            status = process.wait()
        except BaseException:
            process.kill()
            process.wait()
            try:
                process.stdin.close()
            except OSError:
                pass
            _remove(temporary)
            raise
        if status != 0:
            _remove(temporary)
            diagnostics.seek(0)
            logger.warning(
                "ffmpeg exited with status %s: %s",
                status,
                diagnostics.read(4096).decode("utf-8", "replace"),
            )
            raise RuntimeError("The host ffmpeg failed to encode the video")
    if cancel.is_set():
        _remove(temporary)
        raise GenerationCancelled("Generation cancelled")
    os.replace(temporary, final)
    return final


# --- Pipeline frames ------------------------------------------------------


def to_uint8_frames(output_frames: Any, frames: int, height: int, width: int):
    """Normalize the pipeline's ``np`` output to uint8 RGB of the admitted shape."""
    import numpy as np

    video = np.asarray(output_frames)
    if video.ndim == 5:
        if video.shape[0] != 1:
            raise InvalidVideoOutput("Pipeline returned more than one video")
        video = video[0]
    if video.shape != (frames, height, width, 3):
        raise InvalidVideoOutput(
            f"Pipeline returned frames of shape {video.shape}; "
            f"expected {(frames, height, width, 3)}"
        )
    if video.dtype == np.uint8:
        return np.ascontiguousarray(video)
    if not np.issubdtype(video.dtype, np.floating) or not np.isfinite(video).all():
        raise InvalidVideoOutput("Pipeline returned non-finite or non-numeric frames")
    return np.ascontiguousarray((np.clip(video, 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8))


# --- Adapter --------------------------------------------------------------


@dataclass(frozen=True)
class VideoOutput:
    file: str
    media_type: str


class VideoPipelineAdapter:
    """One loaded video package: its declared pipeline and, when it has one, the
    image-to-video sibling sharing the same modules.

    ``facts`` are the slot's reported facts: the declared pipeline's, with
    ``accepts_image`` true when either pipeline takes an image. A request with
    an image runs the image pipeline; a text-only request the declared one.
    Model CPU offload hooks live on the shared modules, so the pipeline about
    to run installs its own hooks first when the other one ran last; each
    pipeline's ``maybe_free_model_hooks`` then re-arms its own after a call.
    """

    memory_policy = MEMORY_POLICY

    def __init__(
        self,
        pipeline: Any,
        facts: GenerationFacts,
        device: Any,
        image_pipeline: Any = None,
        image_facts: GenerationFacts | None = None,
    ):
        self.pipeline = pipeline
        self.device = device
        self._text = (pipeline, facts)
        if image_pipeline is None and facts.accepts_image:
            image_pipeline, image_facts = pipeline, facts
        self._image = (image_pipeline, image_facts) if image_pipeline is not None else None
        self.facts = replace(facts, accepts_image=self._image is not None)
        # The pipeline whose offload hooks are installed on the shared modules.
        self._offloaded = pipeline

    def _variant(self, has_image: bool) -> tuple[Any, GenerationFacts]:
        if has_image and self._image is not None:
            return self._image
        return self._text

    def check(self, width, height, frames, fps, has_image, steps=None, guidance=None):
        facts = self._variant(has_image)[1]
        return check_request(facts, width, height, frames, fps, has_image, steps, guidance)

    def _arm_offload(self, pipeline: Any) -> None:
        if getattr(self.device, "type", None) == "cpu":
            return
        if self._offloaded is not pipeline:
            pipeline.enable_model_cpu_offload(device=self.device)
            self._offloaded = pipeline

    def generate(
        self,
        prompt: str,
        image: Any,
        width: int,
        height: int,
        frames: int,
        fps: int | float,
        seed: int,
        cancel: threading.Event,
        progress: Callable[[int, int], None],
        encoder: VideoEncoder,
        output_dir: Path,
        *,
        steps: int | None = None,
        guidance: float | None = None,
    ) -> VideoOutput:
        """Denoise with the requested, else the pipeline's own, steps and guidance; encode."""
        import torch

        pipeline, facts = self._variant(image is not None)
        check_request(facts, width, height, frames, fps, image is not None, steps, guidance)
        planned_steps = steps if steps is not None else facts.default_steps

        def on_step_end(running, step, _timestep, callback_kwargs):
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            total = _positive_int(getattr(running, "num_timesteps", None)) or planned_steps
            progress(step + 1, total)
            return callback_kwargs

        if cancel.is_set():
            raise GenerationCancelled("Generation cancelled")
        arguments = {
            "prompt": prompt,
            "height": height,
            "width": width,
            "num_frames": frames,
            "generator": torch.Generator(device="cpu").manual_seed(seed),
            "output_type": "np",
            "callback_on_step_end": on_step_end,
        }
        if image is not None:
            arguments["image"] = image
        if facts.fps_parameter is not None:
            arguments[facts.fps_parameter] = fps
        if steps is not None:
            arguments[SAMPLING_OPTIONS["steps"]] = steps
        if guidance is not None:
            arguments[SAMPLING_OPTIONS["guidance"]] = guidance
        self._arm_offload(pipeline)
        failure = None
        try:
            with torch.inference_mode():
                output = pipeline(**arguments)
            if cancel.is_set():
                raise GenerationCancelled("Generation cancelled")
            # Pipelines that also generate audio (LTX-2) return it beside
            # ``frames``; only the frames are kept.
            video = to_uint8_frames(output.frames, frames, height, width)
        except BaseException as error:
            failure = error
            raise
        finally:
            # Kernels and offload hooks finish before the caller releases the lease.
            try:
                finish_device_work(self.device, failure)
            finally:
                pipeline.maybe_free_model_hooks()
        path = encode_frames(encoder, video, fps, output_dir, cancel)
        return VideoOutput(file=path.name, media_type=encoder.media_type)


def _image_variant(pipeline_class: type, pipeline: Any) -> tuple[Any, GenerationFacts | None]:
    """The image-to-video sibling and its facts, or ``(None, None)``."""
    sibling_class = find_image_sibling(pipeline_class)
    if sibling_class is None:
        return None, None
    sibling = build_image_sibling(sibling_class, pipeline)
    if sibling is None:
        return None, None
    try:
        return sibling, derive_generation_facts(sibling)
    except ModelLoadRefusal as refusal:
        logger.warning(
            "%s cannot be driven (%s); image input stays unavailable",
            sibling_class.__name__,
            refusal,
        )
        return None, None


def load_video_pipeline(model_dir: Path, device: Any) -> VideoPipelineAdapter:
    """Load a declared Diffusers video package, or refuse.

    On a GPU the pipeline uses model CPU offload. On the CPU it lives in
    system memory and runs there, slowly.
    """
    on_cpu = getattr(device, "type", None) == "cpu"
    if not model_dir.is_dir():
        raise ModelLoadRefusal("A video model must be a diffusers package directory")
    index = read_pipeline_index(model_dir)
    pipeline_class = validate_video_index(index)
    require_safetensors_components(model_dir, index)
    methods = prepare_declared_quantization(model_dir, index)
    import torch

    try:
        pipeline = pipeline_class.from_pretrained(
            str(model_dir),
            torch_dtype=torch.bfloat16,
            local_files_only=True,
            use_safetensors=True,
            trust_remote_code=False,
        )
        if on_cpu:
            pipeline.to(device)
    except Exception as error:
        if on_cpu and methods:
            # Quantizers such as bitsandbytes, or FP8 recipes with CUDA
            # kernels, need a GPU and fail with their own words on the CPU.
            raise ModelLoadRefusal(
                f"This package declares {', '.join(methods)} quantization, which did not load "
                f"on the CPU ({type(error).__name__}: {error}); this preset runs on the CPU, "
                "so choose a GPU preset"
            ) from error
        raise
    facts = derive_generation_facts(pipeline)
    # Built before offload, from modules that carry no hooks yet. The sibling
    # arms offload once here, so a sibling that cannot offload is dropped at
    # load; the declared pipeline then installs the hooks the slot starts with.
    image_pipeline, image_facts = _image_variant(pipeline_class, pipeline)
    if on_cpu:
        # The sibling shares the declared pipeline's modules, so moving the
        # declared pipeline (above) placed both.
        facts = replace(facts, memory_policy=CPU_MEMORY_POLICY)
        if image_facts is not None:
            image_facts = replace(image_facts, memory_policy=CPU_MEMORY_POLICY)
        vae = getattr(pipeline, "vae", None)
        if callable(getattr(vae, "enable_tiling", None)):
            vae.enable_tiling()
        adapter = VideoPipelineAdapter(pipeline, facts, device, image_pipeline, image_facts)
        adapter.memory_policy = CPU_MEMORY_POLICY
        return adapter
    if image_pipeline is not None:
        try:
            image_pipeline.enable_model_cpu_offload(device=device)
        except Exception:
            logger.warning(
                "%s cannot use model CPU offload; image input stays unavailable",
                type(image_pipeline).__name__,
                exc_info=True,
            )
            image_pipeline, image_facts = None, None
    pipeline.enable_model_cpu_offload(device=device)
    vae = getattr(pipeline, "vae", None)
    if callable(getattr(vae, "enable_tiling", None)):
        vae.enable_tiling()
    return VideoPipelineAdapter(pipeline, facts, device, image_pipeline, image_facts)
