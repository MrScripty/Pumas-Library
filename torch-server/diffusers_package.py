"""Diffusers package declarations shared by the image and video adapters.

Pumas holds no per-model code: a package declares its pipeline and component
classes in ``model_index.json`` and its quantization in each component's
``config.json``. Nothing from the model repository is executed. Diffusers
imports and instantiates the classes the index names, so each must be a class
the installed ``diffusers`` or ``transformers`` package exports. Weights are
read from safetensors only, from local files only.

Declared quantization is honoured: a component ``config.json`` whose
``quantization_config`` names a ``quant_method`` gets that method's backend
imported before loading, and the library that loads the component must then
recognize the method, so no component silently loads unquantized.
"""

from __future__ import annotations

import importlib
import inspect
import json
import logging
import re
from pathlib import Path
from typing import Any, Callable, Mapping

from validation import ModelLoadRefusal

logger = logging.getLogger(__name__)

COMPONENT_LIBRARIES = ("diffusers", "transformers")
# A sharded weights file name: ``<weights>-00001-of-00003``.
SHARD = re.compile(r"-\d{5}-of-\d{5}(?=\.safetensors$|$)")
# Weight formats a component directory may carry. Only safetensors is loaded.
WEIGHT_SUFFIXES = frozenset({".safetensors", ".bin", ".pt", ".pth", ".ckpt", ".pkl"})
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


def validate_pipeline_index(index: dict, check_call: Callable[[str, Mapping], None]) -> type:
    """Return the declared pipeline class once every declaration is checked.

    ``_class_name`` must be a ``DiffusionPipeline`` subclass exported by the
    installed diffusers; ``check_call`` receives its name and call parameters
    and refuses a pipeline of the wrong kind. Each list-valued entry is a
    component ``[library, class]`` (or ``[null, null]`` for an absent optional
    one) naming a class its library exports. Other entries are pipeline
    configuration values and must be JSON scalars.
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
    check_call(class_name, call_parameters)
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
        names = {path.name for path in directory.glob("*.safetensors")}
        shards = [weights for weights in names if SHARD.search(weights)]
        # The index is ``<weights>.safetensors.index.json``, or
        # ``<weights>.safetensors.index.<variant>.json`` for a variant.
        if shards and not any(
            ".safetensors.index." in path.name and path.name.endswith(".json")
            for path in directory.iterdir()
        ):
            raise ModelLoadRefusal(
                f"Component {name} has sharded safetensors weights without their "
                ".safetensors.index.json; repair the package in Pumas"
            )


def declared_variant(model_dir: Path, index: dict) -> str | None:
    """The weight variant the package is published as, from its file names.

    Diffusers names a variant's weights ``<weights>.<variant>.safetensors``
    (``model.fp16.safetensors``). When a component carries only variant
    weights, that variant must be requested, and it must be the same one for
    every such component; components that also carry default weights load
    those.
    """
    variants = set()
    for name in components(index):
        directory = model_dir / name
        if not directory.is_dir():
            continue
        weights = [path.name for path in directory.glob("*.safetensors")]
        if not weights:
            continue
        tokens = {_variant_token(weights_name) for weights_name in weights}
        if None in tokens:
            continue
        variants |= tokens
    if len(variants) > 1:
        raise ModelLoadRefusal(
            f"The package's components carry different weight variants ({', '.join(sorted(variants))})"
        )
    return next(iter(variants), None)


def _variant_token(weights_name: str) -> str | None:
    """``fp16`` for ``model.fp16.safetensors`` or ``model.fp16-00001-of-00002.safetensors``."""
    stem = SHARD.sub("", weights_name[: -len(".safetensors")])
    parts = stem.split(".")
    return parts[-1] if len(parts) > 1 and parts[-1] else None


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


def _is_scalar(value: Any) -> bool:
    return value is None or isinstance(value, (bool, int, float, str))


def unshared_components(components: Mapping, sibling: Any) -> list[str]:
    """Names of loaded ``components`` that ``sibling`` holds a different object for."""
    return sorted(
        name
        for name, value in components.items()
        if not _is_scalar(value) and getattr(sibling, name, None) is not value
    )
