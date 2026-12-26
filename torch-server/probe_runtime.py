"""Record installed Torch, sidecar, device, modality and model-family evidence.

Capabilities come from what this interpreter can import, not from a recorded
selection: every install carries the general modalities, so each modality and
model family is probed and reported available or unavailable with a reason.

The probe runs from the sidecar shipped with Pumas, never from the runtime:
`--runtime` names the installed runtime whose `resolution.json` it reads and
where it writes `probe-results.json`. Nothing is written next to the sidecar,
which every installed runtime shares.
"""

import argparse
import asyncio
import hashlib
import importlib
import importlib.metadata
import json
import platform
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path


# The optional extra's backend: the module a declared quantization method
# loads through (Nunchaku serves checkpoints declaring ``svdquant``).
ADAPTER_IMPORTS = {
    "nunchaku": (("diffusers", "nunchaku"), ()),
}
# The general modalities' import surface, matching the packages
# resolve_runtime.py resolves for each (image and audio models use text too).
TEXT_IMPORTS = (
    "transformers",
    "tokenizers",
    "huggingface_hub",
    "jinja2",
    "sentencepiece",
    "google.protobuf",
    "compressed_tensors",
)
# Modality components (resolve_runtime.COMPONENTS): a package a platform may
# lack without its modality. Each is reported as its own capability, under the
# name its users look for, with the resolver's reason when it was left out.
# The entries are the capability, the module to import and the modality.
COMPONENT_CAPABILITIES = {
    "sdnq": ("sdnq_backend", "sdnq", "image"),
    "av": ("video_io", "av", "image"),
    "torchaudio": ("torchaudio_backend", "torchaudio", "audio"),
    "mistral-common": ("mistral_backend", "mistral_common", "audio"),
}
MODALITY_IMPORTS = {
    "text": TEXT_IMPORTS,
    "image": (*TEXT_IMPORTS, "torchvision", "diffusers", "accelerate", "peft"),
    "audio": (*TEXT_IMPORTS, "accelerate", "librosa", "soundfile", "soxr", "numpy", "scipy"),
}


def modality_probe(modality: str, omitted: dict) -> dict:
    """Whether a general modality's packages import; a modality the resolver
    could not include reports the reason it gave."""
    if modality in omitted:
        return {
            "status": "unavailable",
            "scope": "modality packages",
            "reason": str(omitted[modality]),
        }
    result = adapter_import_probe(MODALITY_IMPORTS[modality], ())
    result["scope"] = (
        "modality packages import; no model loaded"
        if result["status"] != "unavailable"
        else "modality packages"
    )
    return result


def component_probe(name: str, module: str, omitted_packages: dict, modality_omitted) -> dict:
    """Whether a modality component imports, or why the install left it out."""
    scope = f"{name} package import; no model loaded"
    if modality_omitted is not None:
        return {"status": "unavailable", "scope": scope, "reason": str(modality_omitted)}
    if name in omitted_packages:
        return {"status": "unavailable", "scope": scope, "reason": str(omitted_packages[name])}
    result = adapter_import_probe((module,), ())
    result["scope"] = scope
    return result


def runtime_file_hashes(root: Path) -> dict[str, str]:
    """Hash the sidecar sources at its root and in loaders/."""
    hashes = {}
    paths = [*root.glob("*.py"), *(root / "loaders").glob("*.py")]
    for path in sorted(paths):
        relative = path.relative_to(root)
        if path.is_symlink() or not path.is_file():
            continue
        hashes[relative.as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def driver_versions() -> list[str] | None:
    """Query driver metadata without allocating a CUDA tensor."""
    try:
        completed = subprocess.run(
            ["nvidia-smi", "--query-gpu=driver_version", "--format=csv,noheader"],
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (FileNotFoundError, OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode:
        return None
    versions = sorted({line.strip() for line in completed.stdout.splitlines() if line.strip()})
    return versions or None


def all_distribution_versions() -> dict[str, str]:
    """Capture every installed distribution visible to this interpreter."""
    versions = {}
    for distribution in importlib.metadata.distributions():
        name = distribution.metadata.get("Name")
        if name:
            versions[name.lower().replace("_", "-")] = distribution.version
    return dict(sorted(versions.items()))


def adapter_import_probe(modules: tuple[str, ...], symbols: tuple[tuple[str, str], ...]) -> dict:
    """Check imports only; successful imports do not establish model execution."""
    versions = {}
    try:
        for module in modules:
            importlib.import_module(module)
            try:
                versions[module] = importlib.metadata.version(module)
            except importlib.metadata.PackageNotFoundError:
                versions[module] = "unknown"
        for module, symbol in symbols:
            if getattr(importlib.import_module(module), symbol, None) is None:
                raise ImportError(f"{module}.{symbol} is unavailable")
    except Exception as error:
        return {
            "status": "unavailable",
            "scope": "adapter imports",
            "error": str(error),
            "versions": versions,
        }
    return {
        "status": "inconclusive",
        "scope": "adapter imports passed; model not loaded",
        "versions": versions,
    }


def svdquant_precision_probe(hardware: dict, extras) -> dict:
    """Which SVDQ precision the Nunchaku extra runs on each visible GPU.

    The backend decides (``nunchaku.utils.get_precision``), not a capability
    table here. SVDQ kernels are NVIDIA CUDA only, so a ROCm build (whose GPUs
    can report the same compute capability numbers) is reported as such.
    """
    if "nunchaku" not in extras:
        return {"status": "not selected", "scope": "optional extra"}
    scope = "SVDQ kernel precision"
    if hardware.get("hip"):
        return {
            "status": "unavailable",
            "scope": scope,
            "reason": "SVDQ kernels run only on NVIDIA CUDA GPUs; this Torch build runs ROCm",
        }
    if not hardware.get("cuda") or not hardware.get("devices"):
        return {"status": "unavailable", "scope": scope, "reason": "No NVIDIA CUDA GPU detected"}
    try:
        utils = importlib.import_module("nunchaku.utils")
        precisions = [
            utils.get_precision("auto", f"cuda:{index}")
            for index in range(len(hardware["devices"]))
        ]
    except Exception as error:
        return {"status": "unavailable", "scope": scope, "error": str(error)}
    return {"status": "passed", "scope": scope, "precisions": precisions}


def cohere_asr_import_probe() -> dict:
    """Verify the cohere-asr adapter's imports and floors, without loading a model."""
    modules = (
        "transformers",
        "accelerate",
        "huggingface_hub",
        "tokenizers",
        "librosa",
        "soxr",
        "soundfile",
        "sentencepiece",
        "google.protobuf",
        "numpy",
        "scipy",
    )
    symbols = tuple(
        ("transformers", name)
        for name in (
            "AutoProcessor",
            "CohereAsrForConditionalGeneration",
            "StoppingCriteria",
            "StoppingCriteriaList",
        )
    )
    result = adapter_import_probe(modules, symbols)
    result["profile"] = "cohere-asr"
    if result["status"] == "unavailable":
        return result
    try:
        from packaging.version import Version

        versions = {
            name: importlib.metadata.version(name)
            for name in ("torch", "transformers", "accelerate")
        }
        if Version(versions["torch"]).release < (2, 4, 0):
            raise ValueError("cohere-asr requires Torch >=2.4.0")
        if Version(versions["transformers"]).release < (5, 4, 0):
            raise ValueError("cohere-asr requires Transformers >=5.4.0")
        if Version(versions["accelerate"]) < Version("1.1.0"):
            raise ValueError("cohere-asr requires Accelerate >=1.1.0")
        result["versions"].update(versions)
    except Exception as error:
        result.update(status="unavailable", error=str(error))
    result["scope"] = "adapter imports only; no model loaded"
    return result


def device_probe(torch) -> tuple[dict, dict]:
    hardware = {
        "cuda": getattr(torch.version, "cuda", None),
        "hip": getattr(torch.version, "hip", None),
        "devices": [],
    }
    capability = {
        "status": "unavailable",
        "scope": "CUDA tensor operation",
        "reason": "CUDA is not available",
    }
    try:
        if torch.cuda.is_available():
            for index in range(torch.cuda.device_count()):
                hardware["devices"].append(
                    {
                        "name": torch.cuda.get_device_name(index),
                        "capability": list(torch.cuda.get_device_capability(index)),
                    }
                )
            tensor = torch.ones((2, 2), device="cuda")
            if (tensor @ tensor).cpu().tolist() != [[2.0, 2.0], [2.0, 2.0]]:
                raise RuntimeError("Unexpected CUDA matrix product")
            capability = {"status": "passed", "scope": "CUDA tensor operation"}
    except Exception as error:
        hardware["error"] = str(error)
        capability = {"status": "failed", "scope": "CUDA tensor operation", "error": str(error)}
    return hardware, capability


def mps_probe(torch) -> dict:
    """Metal (MPS) on Apple silicon: a runtime capability, not a build channel."""
    scope = "MPS tensor operation"
    backend = getattr(getattr(torch, "backends", None), "mps", None)
    try:
        available = bool(backend is not None and backend.is_available())
    except Exception as error:
        return {"status": "failed", "scope": scope, "error": str(error)}
    if not available:
        reason = (
            "MPS is not available on this Mac"
            if sys.platform == "darwin"
            else "MPS exists only on Apple silicon macOS"
        )
        return {"status": "unavailable", "scope": scope, "reason": reason}
    try:
        tensor = torch.ones((2, 2), device="mps")
        if (tensor @ tensor).cpu().tolist() != [[2.0, 2.0], [2.0, 2.0]]:
            raise RuntimeError("Unexpected MPS matrix product")
    except Exception as error:
        return {"status": "failed", "scope": scope, "error": str(error)}
    return {"status": "passed", "scope": scope}


def probe(runtime: Path, sidecar: Path) -> dict:
    resolution_bytes = (runtime / "resolution.json").read_bytes()
    resolution = json.loads(resolution_bytes)
    capabilities = {}
    installed = {}
    for artifact in resolution.get("artifacts", []):
        name = artifact["name"]
        try:
            installed[name] = importlib.metadata.version(name)
        except importlib.metadata.PackageNotFoundError:
            installed[name] = None
    hardware = {"cuda": None, "hip": None, "devices": []}
    try:
        torch = importlib.import_module("torch")
        if torch.__version__ != resolution["torch"]:
            raise RuntimeError(
                f"Installed Torch {torch.__version__} differs from resolved {resolution['torch']}"
            )
        capabilities["torch_import"] = {"status": "passed", "version": torch.__version__}
    except Exception as error:
        torch = None
        capabilities["torch_import"] = {"status": "failed", "error": str(error)}
    if torch is None:
        capabilities["cpu_tensor"] = {
            "status": "failed",
            "error": "Torch import/version check failed",
        }
        capabilities["cuda_tensor"] = {
            "status": "unavailable",
            "reason": "Torch import/version check failed",
        }
        capabilities["mps_tensor"] = {
            "status": "unavailable",
            "reason": "Torch import/version check failed",
        }
    else:
        try:
            tensor = torch.ones((2, 2))
            if (tensor @ tensor).tolist() != [[2.0, 2.0], [2.0, 2.0]]:
                raise RuntimeError("Unexpected CPU matrix product")
            capabilities["cpu_tensor"] = {"status": "passed"}
        except Exception as error:
            capabilities["cpu_tensor"] = {"status": "failed", "error": str(error)}
        hardware, capabilities["cuda_tensor"] = device_probe(torch)
        capabilities["mps_tensor"] = mps_probe(torch)
    try:
        sys.path.insert(0, str(sidecar))
        from serve import create_app

        app = create_app()
        endpoint = next(
            route.endpoint for route in app.routes if getattr(route, "path", None) == "/health"
        )
        health = asyncio.run(endpoint())
        if health.get("status") != "ok" or health.get("protocol") != 3:
            raise RuntimeError(f"Unexpected sidecar protocol: {health}")
        capabilities["sidecar_app"] = {
            "status": "passed",
            "health": health,
            "scope": "in-process app construction and health endpoint",
        }
    except Exception as error:
        capabilities["sidecar_app"] = {
            "status": "failed",
            "error": str(error),
            "scope": "in-process app construction and health endpoint",
        }
    extras = tuple(resolution.get("extras", ()))
    omitted = resolution.get("omitted_modalities", {})
    for modality in MODALITY_IMPORTS:
        capabilities[f"{modality}_modality"] = modality_probe(modality, omitted)
    omitted_packages = resolution.get("omitted_packages", {})
    for name, (capability, module, owner) in COMPONENT_CAPABILITIES.items():
        capabilities[capability] = component_probe(
            name, module, omitted_packages, omitted.get(owner)
        )
    # What every install can serve is probed on every install; an extra is
    # probed only when it was requested.
    capabilities["cohere_asr"] = cohere_asr_import_probe()
    capabilities["svdquant"] = (
        adapter_import_probe(*ADAPTER_IMPORTS["nunchaku"])
        if "nunchaku" in extras
        else {"status": "not selected", "scope": "optional extra"}
    )
    capabilities["audio_transcription"] = {
        "status": "not tested",
        "scope": "no model loaded or inference performed",
    }
    capabilities["svdquant_precision"] = svdquant_precision_probe(hardware, extras)
    capabilities["sidecar_startup"] = {
        "status": "not tested",
        "scope": "socket startup requires an explicit trial",
    }
    capabilities["image_generation"] = {
        "status": "not tested",
        "scope": "no model loaded or inference performed",
    }
    core_checks = ("torch_import", "cpu_tensor", "sidecar_app")
    core_status = (
        "passed"
        if all(capabilities[key]["status"] == "passed" for key in core_checks)
        else "failed"
    )
    # `adapter_status` now describes the optional extra (Nunchaku), the only
    # selection left; the general modalities are reported per capability.
    if "nunchaku" not in extras:
        adapter_status = "not selected"
    else:
        adapter_status = (
            "unavailable" if capabilities["svdquant"]["status"] == "unavailable" else "inconclusive"
        )
    reported = [
        *(f"{modality}_modality" for modality in MODALITY_IMPORTS),
        "cohere_asr",
        *(["svdquant"] if "nunchaku" in extras else []),
    ]
    status = (
        "failed"
        if core_status == "failed"
        else "partial"
        if any(capabilities[key]["status"] == "unavailable" for key in reported)
        else "passed"
    )
    hardware_identity = {
        "cuda": hardware["cuda"],
        "hip": hardware["hip"],
        "device_count": len(hardware["devices"]),
        "devices": hardware["devices"],
        "mps_available": bool(
            getattr(
                getattr(getattr(torch, "backends", None), "mps", None),
                "is_available",
                lambda: False,
            )()
        ),
    }
    hardware_fingerprint = hashlib.sha256(
        json.dumps(hardware_identity, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    all_installed = all_distribution_versions()
    distributions_sha256 = hashlib.sha256(
        json.dumps(all_installed, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    return {
        "recorded_at": datetime.now(timezone.utc).isoformat(),
        "status": status,
        "core_status": core_status,
        "adapter_status": adapter_status,
        "environment": resolution,
        "context": {
            "python": sys.version,
            "executable": sys.executable,
            "platform": platform.platform(),
            "hardware": hardware,
            "hardware_fingerprint": hardware_fingerprint,
            "driver_version": driver_versions(),
            "runtime_files_sha256": runtime_file_hashes(sidecar),
            "interpreter_sha256": hashlib.sha256(
                Path(sys.executable).resolve().read_bytes()
            ).hexdigest(),
            "installed_distributions": installed,
            "all_installed_distributions": all_installed,
            "distributions_sha256": distributions_sha256,
            "resolution_sha256": hashlib.sha256(resolution_bytes).hexdigest(),
            "sidecar_sha256": hashlib.sha256((sidecar / "serve.py").read_bytes()).hexdigest(),
        },
        "capabilities": capabilities,
    }


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--runtime", type=Path, required=True)
    runtime = parser.parse_args(argv).runtime.resolve()
    result = probe(runtime, Path(__file__).resolve().parent)
    (runtime / "probe-results.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result), flush=True)
    # A general modality or model family that does not import is reported,
    # not fatal. A requested extra that does not import refuses publication:
    # the install was made for it.
    if result["core_status"] != "passed" or (
        "nunchaku" in result["environment"].get("extras", ())
        and result["capabilities"]["svdquant"]["status"] == "unavailable"
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
