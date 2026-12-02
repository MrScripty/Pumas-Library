"""Boundary validation helpers for the Torch sidecar."""

from __future__ import annotations

import hmac
import ipaddress
import os
import re
from pathlib import Path
from typing import Iterable

# Pumas library model IDs are artifact-qualified paths (category, family,
# repository, file selection and revision), routinely over 128 characters.
# The bound matches Pumas's own identifier bound (MAX_IDENTIFIER_BYTES); the
# allowed characters are ASCII, so characters and bytes agree.
MODEL_NAME_MAX_LENGTH = 4096
MAX_LOADED_MODELS_LIMIT = 16
LAN_ALLOW_ENV = "PUMAS_TORCH_ALLOW_LAN"
API_TOKEN_ENV = "PUMAS_TORCH_API_TOKEN"
MODEL_ROOTS_ENV = "PUMAS_TORCH_MODEL_ROOTS"
PARENT_PID_ENV = "PUMAS_TORCH_PARENT_PID"

_MODEL_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:/ -]*$")
_CUDA_DEVICE_RE = re.compile(r"^cuda(?::[0-9]+)?$")


def validate_model_name(value: str) -> str:
    """Validate a user-visible model name."""
    model_name = value.strip()
    if not model_name:
        raise ValueError("model_name must not be empty")
    if len(model_name) > MODEL_NAME_MAX_LENGTH:
        raise ValueError(f"model_name must be {MODEL_NAME_MAX_LENGTH} characters or fewer")
    if not _MODEL_NAME_RE.fullmatch(model_name):
        raise ValueError(
            "model_name may contain letters, numbers, spaces, '.', '_', '-', ':', and '/'"
        )
    return model_name


class ModelLoadRefusal(ValueError):
    """A curated, caller-safe reason why the sidecar refuses to load a model.

    Raised only by sidecar code with messages written for the caller. Library
    errors (transformers, diffusers, torch) stay plain exceptions so their raw
    text, which can carry resolved paths, reaches the log and not the response.
    """


def validate_model_path(value: str, *, field: str = "model_path") -> str:
    """Resolve and validate a model path supplied at the API boundary.

    When the launcher configures ``PUMAS_TORCH_MODEL_ROOTS`` the resolved path
    (symlinks followed) must sit inside one of those roots.
    """
    raw_path = value.strip()
    if not raw_path:
        raise ValueError(f"{field} must not be empty")

    path = _resolved(raw_path)
    if not path.exists():
        raise ValueError(f"{field} does not exist: {path}")

    approved_roots = list(_configured_model_roots())
    if approved_roots and not any(_is_relative_to(path, root) for root in approved_roots):
        roots = ", ".join(str(root) for root in approved_roots)
        raise ValueError(
            f"{field} must be inside an approved model root: {roots}. Models imported "
            "by external reference after Torch started need a Torch restart"
        )

    return str(path)


def validate_device(value: str) -> str:
    """Validate a torch device selector before DeviceManager resolves it."""
    device = value.strip().lower()
    if device in {"auto", "cpu", "mps"} or _CUDA_DEVICE_RE.fullmatch(device):
        return device
    raise ValueError("device must be one of auto, cpu, mps, cuda, or cuda:<index>")


def validate_bind_host(value: str, *, lan_access: bool = False) -> str:
    """Validate the server bind host against the LAN exposure policy."""
    host = value.strip()
    if not host:
        raise ValueError("host must not be empty")

    if host == "localhost":
        return host

    try:
        ip = ipaddress.ip_address(host)
    except ValueError as exc:
        raise ValueError("host must be an IP address or localhost") from exc

    if ip.is_loopback:
        return host

    if not lan_access:
        raise ValueError("non-loopback host requires lan_access=true")

    require_lan_policy()
    return host


def is_loopback_host(value: str) -> bool:
    """Return whether a bind host is loopback-only."""
    host = value.strip()
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def validate_api_port(value: int) -> int:
    """Validate API port range and reserved-port policy."""
    if value < 1024 or value > 65535:
        raise ValueError("api_port must be between 1024 and 65535")
    return value


def validate_max_loaded_models(value: int) -> int:
    """Validate the model slot limit."""
    if value < 1 or value > MAX_LOADED_MODELS_LIMIT:
        raise ValueError(f"max_loaded_models must be between 1 and {MAX_LOADED_MODELS_LIMIT}")
    return value


def require_lan_policy() -> None:
    """Require an explicit trusted-network opt-in before LAN binding."""
    if os.environ.get(LAN_ALLOW_ENV) != "1":
        raise ValueError(f"LAN access requires {LAN_ALLOW_ENV}=1")
    if not configured_api_token():
        raise ValueError(f"LAN access requires {API_TOKEN_ENV}")


def configured_api_token() -> str | None:
    """Return the configured sidecar API token, if present."""
    token = os.environ.get(API_TOKEN_ENV, "").strip()
    return token or None


def extract_bearer_token(authorization_header: str | None) -> str | None:
    """Extract a bearer token from an Authorization header."""
    if not authorization_header:
        return None

    scheme, separator, token = authorization_header.partition(" ")
    if separator and scheme.lower() == "bearer" and token.strip():
        return token.strip()

    return None


def token_matches(provided_token: str | None, expected_token: str | None) -> bool:
    """Compare API tokens using constant-time comparison when auth is enabled."""
    if expected_token is None:
        return True
    if provided_token is None:
        return False
    return hmac.compare_digest(provided_token, expected_token)


def configured_parent_pid() -> int | None:
    """Return the launcher's process id, if the launcher supplied one.

    Absent means a standalone run with no parent watchdog. A malformed value is
    a launcher configuration error and is refused rather than ignored.
    """
    raw = os.environ.get(PARENT_PID_ENV, "").strip()
    if not raw:
        return None
    if not raw.isdigit() or int(raw) <= 1:
        raise ValueError(f"{PARENT_PID_ENV} must be a process id greater than 1")
    return int(raw)


def _configured_model_roots() -> Iterable[Path]:
    raw_roots = os.environ.get(MODEL_ROOTS_ENV, "")
    for raw_root in raw_roots.split(os.pathsep):
        if not raw_root.strip():
            continue
        yield _resolved(raw_root.strip())


def ordinary_path(raw: str, *, windows: bool | None = None) -> str:
    """The ordinary form of a Windows verbatim path; other paths unchanged.

    Pumas may hand the sidecar a canonical Windows path (``\\\\?\\C:\\...``
    or ``\\\\?\\UNC\\server\\share\\...``) for a model or a root. Python's
    ``resolve`` keeps that prefix, and a prefixed path never lies under an
    ordinary one, so both sides are compared in ordinary form.
    """
    if windows is None:
        windows = os.name == "nt"
    if not windows:
        return raw
    normalized = raw.replace("/", "\\")
    if normalized[:8].upper() == "\\\\?\\UNC\\":
        return "\\\\" + normalized[8:]
    if normalized.startswith("\\\\?\\"):
        return normalized[4:]
    return raw


def _resolved(raw: str) -> Path:
    # Drive-letter case and separators are compared by WindowsPath itself.
    return Path(ordinary_path(raw)).expanduser().resolve(strict=False)


def _is_relative_to(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False
