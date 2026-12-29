"""Resolve or stage-install an official Torch wheel with every general modality.

Run this with the interpreter that will own the environment. Installation has
two phases. Without `--install`, pip resolves once (a dry run) and the resolver
writes `requirements.txt`, a per-install hash lock, with `resolution.json` and
pip's report. The caller validates that lock, then runs `--install`, which
installs exactly the lock with `--require-hashes --no-deps` and records every
staged file, checked against its wheel RECORD, in `installed-files.json`.

A caller that downloads wheels itself (Pumas does, through its resumable,
SHA-256 verified acquisition) first runs `--select-torch-wheel` to learn the
official Torch wheel, passes the verified local copy to the resolution with
`--torch-local-wheel`, and passes the acquired wheel directories to `--install`
with `--wheel-dir`. The lock keeps the official URLs as provenance; pip reads
the local files and downloads nothing for them.
"""

import argparse
import base64
import csv
from email.parser import Parser
from concurrent.futures import ThreadPoolExecutor, wait
import hashlib
from html.parser import HTMLParser
import json
import os
import platform
import re
import subprocess
import sys
import threading
import time
from pathlib import Path
from pip._vendor.packaging import tags as packaging_tags
from pip._vendor.packaging.utils import (
    InvalidWheelFilename,
    canonicalize_name,
    parse_wheel_filename,
)
from pip._vendor.packaging.version import Version, InvalidVersion
from urllib.parse import unquote, urljoin, urlparse, urlunparse
from urllib.request import HTTPRedirectHandler, Request, build_opener, url2pathname

CORE = ("fastapi", "uvicorn", "psutil", "pillow", "safetensors")
DOWNLOAD_PROGRESS_INTERVAL_SECONDS = 0.25


def copyable_download_source(url: str) -> str | None:
    """Allow any direct HTTPS source without embedded credentials or query secrets."""
    if len(url.encode("utf-8")) > 2048 or any(
        character.isspace() or ord(character) < 0x20 or ord(character) == 0x7F for character in url
    ):
        return None
    try:
        parsed = urlparse(url)
        port = parsed.port
        hostname = parsed.hostname
    except ValueError:
        return None
    if (
        parsed.scheme != "https"
        or not hostname
        or parsed.username is not None
        or parsed.password is not None
        or (port is not None and not 1 <= port <= 65535)
        or parsed.query
        or parsed.fragment
        or "?" in url.split("#", 1)[0]
        or "#" in url
    ):
        return None
    return url


def _write_download_progress(
    progress_path: Path,
    source_url: str | None,
    active: bool,
    downloaded_bytes: int,
    total_bytes: int | None,
    speed_bytes_per_sec: float | None,
    measurement_available: bool = True,
) -> None:
    """Atomically publish a private, best-effort progress snapshot."""
    payload = {
        "source_url": source_url,
        "active": active,
        "downloaded_bytes": downloaded_bytes,
        "total_bytes": total_bytes,
        "speed_bytes_per_sec": speed_bytes_per_sec,
        "measurement_available": measurement_available,
    }
    temporary = progress_path.with_name(
        f".{progress_path.name}.{os.getpid()}.{threading.get_ident()}.tmp"
    )
    try:
        temporary.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")
        os.replace(temporary, progress_path)
    except OSError:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass


def _track_download_chunks(
    chunks,
    source_url: str | None,
    total_bytes: int | None,
    progress_path: Path,
    *,
    clock=time.monotonic,
    interval: float = DOWNLOAD_PROGRESS_INTERVAL_SECONDS,
):
    last_reported_at = clock()
    downloaded_bytes = 0
    last_reported_bytes = 0
    _write_download_progress(progress_path, source_url, True, downloaded_bytes, total_bytes, None)
    for chunk in chunks:
        yield chunk
        downloaded_bytes += len(chunk)
        now = clock()
        if now - last_reported_at >= interval:
            elapsed = max(now - last_reported_at, 0.001)
            _write_download_progress(
                progress_path,
                source_url,
                True,
                downloaded_bytes,
                total_bytes,
                (downloaded_bytes - last_reported_bytes) / elapsed,
            )
            last_reported_at = now
            last_reported_bytes = downloaded_bytes
    _write_download_progress(progress_path, source_url, False, downloaded_bytes, total_bytes, None)


def run_pip_progress_worker(progress_path: Path, pip_arguments: list[str]) -> int:
    """Run pip while exposing its active HTTPS wheel transfer to the parent."""
    try:
        from pip._internal.cli.main import main as pip_main
    except ImportError:
        _write_download_progress(progress_path, None, False, 0, None, None, False)
        return subprocess.run(
            [sys.executable, "-I", "-B", "-m", "pip", *pip_arguments], check=False
        ).returncode

    try:
        from pip._internal.network import download as pip_download
    except ImportError:
        _write_download_progress(progress_path, None, False, 0, None, None, False)
        return pip_main(pip_arguments)

    def track_response(response, chunks):
        try:
            if pip_download.is_from_cache(response):
                return chunks
        except (AttributeError, TypeError, ValueError):
            pass

        try:
            source_url = copyable_download_source(response.url)
        except (AttributeError, TypeError, ValueError):
            source_url = None
        try:
            total_bytes = pip_download._get_http_response_size(response)
        except (AttributeError, TypeError, ValueError):
            total_bytes = None
        return _track_download_chunks(chunks, source_url, total_bytes, progress_path)

    original_response_chunks = getattr(pip_download, "response_chunks", None)
    original_prepare_download = getattr(pip_download, "_prepare_download", None)
    if callable(original_response_chunks):

        def response_chunks(response, *args, **kwargs):
            return track_response(
                response,
                original_response_chunks(response, *args, **kwargs),
            )

        pip_download.response_chunks = response_chunks

        def restore_hook():
            pip_download.response_chunks = original_response_chunks

    elif callable(original_prepare_download):

        def prepare_download(response, *args, **kwargs):
            return track_response(
                response,
                original_prepare_download(response, *args, **kwargs),
            )

        pip_download._prepare_download = prepare_download

        def restore_hook():
            pip_download._prepare_download = original_prepare_download

    else:
        _write_download_progress(progress_path, None, False, 0, None, None, False)
        return pip_main(pip_arguments)

    _write_download_progress(progress_path, None, False, 0, None, None, True)
    try:
        return pip_main(pip_arguments)
    finally:
        restore_hook()


def staged_file_digest(path: Path) -> tuple[bytes, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
            size += len(chunk)
    return digest.digest(), size


# On Windows a backslash in a wheel RECORD is the native separator, which some
# wheel tools write (torchvision's Windows wheel does). Elsewhere it is part of
# a file name and stays rejected.
RECORD_BACKSLASH_IS_SEPARATOR = os.sep == "\\"


def installed_file_manifest(target: Path, artifacts: list[dict] | None = None) -> dict:
    """Validate pip's staged wheel files against every installed RECORD."""
    if target.is_symlink() or not target.is_dir():
        raise ValueError("Staged package target is missing or linked")
    records = sorted(target.glob("*.dist-info/RECORD"))
    if not records:
        raise ValueError("Staged wheels have no RECORD files")
    if artifacts is not None:
        expected = {
            canonicalize_name(artifact["name"]): artifact["version"] for artifact in artifacts
        }
        if len(expected) != len(artifacts) or len(records) != len(expected):
            raise ValueError("Staged wheel RECORD set differs from the pip report")
        seen_distributions = set()
        for record in records:
            directory = record.parent.name.removesuffix(".dist-info")
            if "-" not in directory:
                raise ValueError("Staged distribution identity is malformed")
            directory_name, directory_version = directory.rsplit("-", 1)
            name = canonicalize_name(directory_name)
            if name not in expected or name in seen_distributions:
                raise ValueError("Staged wheel RECORD set differs from the pip report")
            seen_distributions.add(name)
            metadata_path = record.parent / "METADATA"
            if metadata_path.is_symlink() or not metadata_path.is_file():
                raise ValueError("Staged distribution METADATA is missing or linked")
            metadata = Parser().parsestr(metadata_path.read_text(encoding="utf-8"))
            if len(metadata.get_all("Name", [])) != 1 or len(metadata.get_all("Version", [])) != 1:
                raise ValueError("Staged distribution METADATA identity is malformed")
            try:
                expected_version = Version(expected[name])
                matches = (
                    Version(directory_version) == expected_version
                    and Version(metadata["Version"]) == expected_version
                )
            except InvalidVersion:
                matches = False
            if canonicalize_name(metadata["Name"]) != name or not matches:
                raise ValueError("Staged distribution identity differs from the pip report")
    claimed = set()
    recorded = {}
    # The RECORD spelling that first claimed each file.
    spellings = {}
    for record in records:
        if record.is_symlink() or record.parent.is_symlink():
            raise ValueError("Staged wheel RECORD is linked")
        with record.open(newline="", encoding="utf-8") as source:
            for row in csv.reader(source):
                if len(row) != 3:
                    raise ValueError("Malformed staged wheel RECORD")
                name, recorded_hash, recorded_size = row
                spelling = name
                if RECORD_BACKSLASH_IS_SEPARATOR:
                    name = name.replace("\\", "/")
                if name.startswith("../../"):
                    relocated = name.removeprefix("../../")
                    root, separator, nested = relocated.partition("/")
                    if not separator or root not in {"bin", "share", "Scripts", "Include"}:
                        raise ValueError(
                            f"Staged wheel RECORD escapes its target: "
                            f"{record.parent.name} {name[:256]!r}"
                        )
                    relative = root + "/" + nested
                else:
                    relative = name
                path = Path(relative)
                if (
                    not relative
                    or path.is_absolute()
                    or "\\" in relative
                    or any(part in ("", ".", "..") for part in relative.split("/"))
                ):
                    raise ValueError(
                        f"Staged wheel RECORD escapes its target: "
                        f"{record.parent.name} {name[:256]!r}"
                    )
                if relative in claimed:
                    # pip rewrites RECORD with '/' rows for the files it
                    # installed and keeps the wheel's own '\\' row for the same
                    # file. Only that second spelling of one file is accepted,
                    # and a digest it carries must agree with the first.
                    algorithm, _, value = recorded_hash.partition("=")
                    if (
                        RECORD_BACKSLASH_IS_SEPARATOR
                        and spellings[relative] != spelling
                        and (not recorded_hash or (algorithm == "sha256" and value))
                        and recorded.get(relative, value) == value
                    ):
                        if value:
                            recorded[relative] = value
                        continue
                    raise ValueError(f"Duplicate staged wheel file: {relative[:256]!r}")
                file = target / path
                if relative.endswith(".pyc") and (
                    path.parent.name == "__pycache__" or not (recorded_hash or recorded_size)
                ):
                    # pip compiles these during installation, without a digest. A
                    # wheel can also bring its own, which pip then records a second
                    # time. The interpreter regenerates them from checked source.
                    if file.is_symlink():
                        raise ValueError("Staged packages contain a symlink")
                    if file.exists():
                        if not file.is_file():
                            raise ValueError("Staged wheel RECORD names a special file")
                        file.unlink()
                    continue
                if file.is_symlink() or not file.is_file():
                    raise ValueError("Staged wheel RECORD names a missing or linked file")
                claimed.add(relative)
                spellings[relative] = spelling
                if len(claimed) > 200_000:
                    raise ValueError("Staged package manifest is too large")
                if file == record and (recorded_hash or recorded_size):
                    raise ValueError("Staged wheel RECORD must not self-hash")
                # The RECORD came from a wheel pip verified against the lock, so
                # each recorded digest is a content gate for the file it names.
                if recorded_hash:
                    algorithm, _, value = recorded_hash.partition("=")
                    if algorithm != "sha256" or not value:
                        raise ValueError(
                            f"Staged wheel RECORD uses an unsupported digest for {relative[:256]!r}"
                        )
                    recorded[relative] = value
    files = []
    for root, dirs, names in os.walk(target, followlinks=False):
        for name in (*dirs, *names):
            file = Path(root) / name
            if file.is_symlink():
                raise ValueError("Staged packages contain a symlink")
        for name in names:
            file = Path(root) / name
            relative = file.relative_to(target).as_posix()
            if relative not in claimed:
                raise ValueError("Staged packages contain an unreported file")
            digest, size = staged_file_digest(file)
            expected = recorded.get(relative)
            if (
                expected is not None
                and base64.urlsafe_b64encode(digest).rstrip(b"=").decode() != expected
            ):
                raise ValueError(f"Staged file differs from its wheel RECORD: {relative[:256]!r}")
            files.append({"path": relative, "sha256": digest.hex(), "size": size})
            if len(files) > 200_000:
                raise ValueError("Staged package manifest is too large")
    if len(files) != len(claimed):
        raise ValueError("Staged wheel RECORD contains files outside the target")
    return {"files": sorted(files, key=lambda item: item["path"])}


# Every Torch install carries the general modalities: text, image and audio.
# Packages are named without versions: pip resolves current releases at
# install time into the per-install hash lock, which is then installed with
# --require-hashes, and the install probe reports what is importable. Image
# and audio models use the text stack too. Verified combinations
# (runtime/verified-runtimes.json) are evidence, not install pins, unless the
# user opts into a record's versions; the installer then passes them here as
# --constraints.
TEXT = (
    "transformers",
    "tokenizers",
    "huggingface-hub",
    "jinja2",
    "sentencepiece",
    "protobuf",
    # Transformers loads compressed-tensors packages, NVFP4 and FP8, with it.
    "compressed-tensors",
)
IMAGE = ("torchvision", "diffusers", "accelerate", "peft")
# Accelerate is listed with audio too: Cohere ASR needs it even when the image
# packages could not install.
AUDIO = ("accelerate", "librosa", "soundfile", "soxr", "numpy", "scipy")
MODALITY_PACKAGES = {
    "text": TEXT,
    "image": (*TEXT, *IMAGE),
    "audio": (*TEXT, *AUDIO),
}
MODALITIES = tuple(MODALITY_PACKAGES)
# Packages that belong to a general modality but that one platform may lack
# without taking that modality down: each is requested with its modality, and
# when no compatible wheel exists only that package is left out, with its
# reason in `omitted_packages`. The probe reports each one separately.
# sdnq is the backend of SDNQ-quantized diffusers packages (quant_method
# "sdnq"); the video adapter imports it before loading such a package. av
# (PyAV) is the video I/O diffusers' video pipelines import at call time, for
# example LTX-2 image conditioning's H.264 re-compression. torchaudio and
# mistral-common are what the feature extractors and processors of some speech
# models import (Granite Speech and Voxtral, for example).
COMPONENTS = {
    "sdnq": "image",
    "av": "image",
    "torchaudio": "audio",
    "mistral-common": "audio",
}
# Compiled against one Torch build, so taken only from that build's official
# index, as Torch itself is.
CHANNEL_PACKAGES = ("torchvision", "torchaudio")
# Model-family floors, never pins. Cohere ASR's native Transformers support
# starts at 5.4.0 and needs Torch >=2.4. A floor is skipped where the selected
# Torch or a verified-version constraint excludes it; the probe then reports
# that family unavailable with its reason instead of failing the install.
FAMILY_FLOORS = (("transformers", "5.4.0"), ("accelerate", "1.1.0"))
FAMILY_FLOOR_TORCH = "2.4.0"
# The only optional extra: its wheel is qualified to one Torch/Python pair.
EXTRAS = ("nunchaku",)


def constraint_pins(constraints: Path | None) -> dict[str, str]:
    """Exact `name==version` pins from a verified-versions constraints file."""
    if constraints is None:
        return {}
    pins = {}
    for line in constraints.read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"\s*([A-Za-z0-9][A-Za-z0-9._-]*)\s*==\s*([^\s;#]+)\s*", line)
        if match:
            pins[canonicalize_name(match.group(1))] = match.group(2)
    return pins


def applicable_floors(version: str, pins: dict[str, str]) -> dict[str, str]:
    """Family floors the selected Torch and any verified pins allow."""
    if Version(version) < Version(FAMILY_FLOOR_TORCH):
        return {}
    return {
        name: floor
        for name, floor in FAMILY_FLOORS
        if name not in pins or Version(pins[name]) >= Version(floor)
    }


def modality_requirements(
    modalities: tuple[str, ...] | list[str],
    floors: dict[str, str],
    omitted_packages: dict[str, str] | None = None,
    torch_version: str | None = None,
) -> list[str]:
    """Requirement strings for the resolved modalities, each package once.

    A modality's components come with it unless they were left out. A torchaudio
    release carries the number of the Torch it was built for and works with
    later ones, but not every wheel declares that, so none newer than
    ``torch_version`` is taken.
    """
    omitted_packages = omitted_packages or {}
    limits = {name: f">={floor}" for name, floor in floors.items()}
    if torch_version is not None:
        limits["torchaudio"] = f"<={torch_version}"
    names = []
    for modality in modalities:
        for name in (
            *MODALITY_PACKAGES[modality],
            *(name for name, owner in COMPONENTS.items() if owner == modality),
        ):
            if name not in names and name not in omitted_packages:
                names.append(name)
    return [f"{name}{limits.get(name, '')}" for name in names]


def extras_from_arguments(adapter: str, extras: list[str]) -> tuple[str, ...]:
    """Requested extras. The former `--adapter nunchaku` still selects the
    Nunchaku extra; every other former adapter is part of every install."""
    selected = set(extras)
    if adapter == "nunchaku":
        selected.add("nunchaku")
    return tuple(name for name in EXTRAS if name in selected)


NUNCHAKU_URL = (
    "https://github.com/nunchux-ai/nunchaku/releases/download/v1.2.0/"
    "nunchaku-1.2.0%2Btorch2.9-cp312-cp312-linux_x86_64.whl"
)
NUNCHAKU_SHA256 = "6196fbea888d6719fd7aff7ec58f1618ff37c35d4542f2c595aadd2a242e500f"
BUILDS = (
    "cpu",
    "cu75",
    "cu80",
    "cu90",
    "cu91",
    "cu92",
    "cu100",
    "cu101",
    "cu102",
    "cu110",
    "cu111",
    "cu113",
    "cu115",
    "cu116",
    "cu117",
    "cu118",
    "cu121",
    "cu124",
    "cu126",
    "cu128",
    "cu129",
    "cu130",
    "cu132",
    "cu134",
    "rocm3.7",
    "rocm3.8",
    "rocm3.10",
    "rocm4.0.1",
    "rocm4.1",
    "rocm4.2",
    "rocm4.3.1",
    "rocm4.5.2",
    "rocm5.0",
    "rocm5.1.1",
    "rocm5.2",
    "rocm5.3",
    "rocm5.4.2",
    "rocm5.5",
    "rocm5.6",
    "rocm5.7",
    "rocm6.0",
    "rocm6.1",
    "rocm6.2",
    "rocm6.2.4",
    "rocm6.3",
    "rocm6.4",
    "rocm7.0",
    "rocm7.1",
    "rocm7.2",
    "rocm7.14",
)
ADAPTERS = ("none", "flux2", "nunchaku", "cohere-asr")
MAX_INDEX_REQUESTS = 5
MAX_INDEX_BYTES = 1_000_000
INDEX_TIMEOUT_SECONDS = 4
RELEASE_ROOT_URL = "https://download.pytorch.org/whl/"
MAX_RELEASE_ROOT_BYTES = 200_000
MAX_RELEASE_CHANNELS = 64
MAX_RELEASE_INTERPRETERS = 4
MAX_RELEASE_CANDIDATES = 16
MAX_RELEASE_WORKERS = 8
MAX_RELEASE_SCAN_SECONDS = 30
RELEASE_CHANNEL = re.compile(r"cpu|cu\d+|rocm\d+(?:\.\d+)+")
NETWORK_MARKERS = (
    "name or service not known",
    "temporary failure in name resolution",
    "connection refused",
    "network is unreachable",
    "connection timed out",
    "read timed out",
    "connecttimeout",
    "readtimeout",
    "failed to establish a new connection",
    "max retries exceeded",
    "ssl certificate",
    "certificate verify failed",
    "proxyerror",
    "remote disconnected",
    "connection reset",
    "http 429",
    "http 500",
    "http 502",
    "http 503",
    "http 504",
    "too many requests",
)
METADATA_MARKERS = (
    "metadata-generation-failed",
    "invalid metadata",
    "failed to prepare metadata",
    "metadata preparation failed",
    "error getting requirements to build wheel",
)
MISSING_REQUIREMENT = re.compile(
    r"(?:no matching distribution found for|"
    r"could not find a version that satisfies the requirement)\s+([a-z0-9][^\s;()]*)"
)


class WheelLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.links = []

    def handle_starttag(self, tag, attrs):
        if tag == "a":
            href = dict(attrs).get("href")
            if href:
                self.links.append(href)


class OfficialRedirects(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        build = request.full_url.split("/whl/", 1)[1].split("/", 1)[0]
        if not official_torch_index_url(newurl, build):
            raise ValueError("Wheel index redirected to an untrusted origin")
        return super().redirect_request(request, fp, code, msg, headers, newurl)


class OfficialDirectoryRedirects(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        if not official_directory_url(newurl):
            raise ValueError("Wheel directory redirected to an untrusted origin")
        return super().redirect_request(request, fp, code, msg, headers, newurl)


def official_directory_url(url: str) -> bool:
    parsed = urlparse(url)
    return (
        parsed.scheme == "https"
        and parsed.hostname in {"download.pytorch.org", "download-r2.pytorch.org"}
        and parsed.port in (None, 443)
        and parsed.username is None
        and parsed.password is None
        and parsed.path == "/whl/"
        and not parsed.query
        and not parsed.fragment
    )


def official_torch_index_url(url: str, build: str) -> bool:
    parsed = urlparse(url)
    return (
        official_torch_url(url, build)
        and parsed.path == f"/whl/{build}/torch/"
        and not parsed.query
        and not parsed.fragment
    )


def parse_release_channels(hrefs: list[str]) -> list[str]:
    """Keep exact canonical channel directories from the official wheel root."""
    channels = set()
    for href in hrefs:
        try:
            url = urljoin(RELEASE_ROOT_URL, href)
            parsed = urlparse(url)
            match = re.fullmatch(r"/whl/([^/]+)/", parsed.path)
            if (
                parsed.scheme == "https"
                and parsed.hostname in {"download.pytorch.org", "download-r2.pytorch.org"}
                and parsed.port in (None, 443)
                and parsed.username is None
                and parsed.password is None
                and not parsed.query
                and not parsed.fragment
                and match
                and RELEASE_CHANNEL.fullmatch(match.group(1))
            ):
                channels.add(match.group(1))
        except ValueError:
            continue

    def order(channel: str) -> tuple:
        if channel == "cpu":
            return (0, ())
        if channel.startswith("cu"):
            return (1, (int(channel[2:]),))
        return (2, tuple(int(part) for part in channel[4:].split(".")))

    return sorted(channels, key=order)


def torch_root_channels() -> list[str]:
    """Read the bounded official wheel directory before selecting channels."""
    opener = build_opener(OfficialDirectoryRedirects())
    with opener.open(
        Request(RELEASE_ROOT_URL, headers={"Accept": "text/html"}),
        timeout=INDEX_TIMEOUT_SECONDS,
    ) as response:
        if not official_directory_url(response.geturl()):
            raise ValueError("Wheel directory response came from an untrusted origin")
        body = response.read(MAX_RELEASE_ROOT_BYTES + 1)
    if len(body) > MAX_RELEASE_ROOT_BYTES:
        raise ValueError(f"Official wheel directory exceeded {MAX_RELEASE_ROOT_BYTES} bytes")
    parser = WheelLinks()
    parser.feed(body.decode("utf-8", errors="replace"))
    return parse_release_channels(parser.links)


def discovery_builds(selected_build: str) -> list[str]:
    """Search selected build first, then nearby same-family builds and CPU."""
    if selected_build.startswith("cu"):
        family = [build for build in BUILDS if build.startswith("cu") and build != selected_build]
        family.sort(key=lambda build: abs(int(build[2:]) - int(selected_build[2:])))
    elif selected_build.startswith("rocm"):
        rocm_builds = [build for build in BUILDS if build.startswith("rocm")]
        if selected_build not in rocm_builds:
            rocm_builds.append(selected_build)
            rocm_builds.sort(key=lambda build: tuple(int(part) for part in build[4:].split(".")))
        selected_index = rocm_builds.index(selected_build)
        family = [build for build in rocm_builds if build != selected_build]
        family.sort(key=lambda build: abs(rocm_builds.index(build) - selected_index))
    else:
        family = [build for build in reversed(BUILDS) if build.startswith("cu")]
    order = [selected_build, *family[:3], "cpu"]
    return list(dict.fromkeys(order))[:MAX_INDEX_REQUESTS]


def interpreter_tags(interpreter: str) -> tuple[str, set[str]]:
    """Ask an installed native interpreter for its own binary wheel tags."""
    code = (
        "import json,platform,sys;"
        "from pip._vendor.packaging.tags import sys_tags;"
        "print(json.dumps({'python':f'{sys.version_info.major}.{sys.version_info.minor}',"
        "'platform':sys.platform,'machine':platform.machine(),"
        "'implementation':sys.implementation.name,'tags':[str(tag) for tag in sys_tags()]}))"
    )
    completed = subprocess.run(
        [interpreter, "-I", "-B", "-c", code],
        capture_output=True,
        text=True,
        timeout=4,
        check=False,
    )
    if completed.returncode:
        raise ValueError(f"Installed interpreter {interpreter} cannot report wheel tags")
    details = json.loads(completed.stdout)
    target = native_target(
        details["platform"], details["machine"], details["python"], details["implementation"]
    )
    suffix = native_platform_pattern(target)
    tags = {tag for tag in details["tags"] if suffix.fullmatch(tag.rsplit("-", 1)[-1])}
    return details["python"], tags


def native_platform_pattern(target: str) -> re.Pattern:
    return {
        "linux": re.compile(r"(?:manylinux[^-]*|musllinux[^-]*|linux)_x86_64"),
        "windows": re.compile(r"win_amd64"),
        "macos": re.compile(r"macosx_\d+_\d+_(?:arm64|universal2)"),
    }[target]


def bootstrap_platform_tags(interpreter: str) -> tuple[str, list[str]]:
    """Read native host platforms from one installed bootstrap interpreter."""
    code = (
        "import json,platform,sys;"
        "from pip._vendor.packaging.tags import platform_tags;"
        "print(json.dumps({'python':f'{sys.version_info.major}.{sys.version_info.minor}',"
        "'platform':sys.platform,'machine':platform.machine(),"
        "'implementation':sys.implementation.name,'platforms':list(platform_tags())}))"
    )
    completed = subprocess.run(
        [interpreter, "-I", "-B", "-c", code],
        capture_output=True,
        text=True,
        timeout=4,
        check=False,
    )
    if completed.returncode:
        raise ValueError("Bootstrap interpreter cannot report native platform tags")
    details = json.loads(completed.stdout)
    target = native_target(
        details["platform"], details["machine"], details["python"], details["implementation"]
    )
    pattern = native_platform_pattern(target)
    platforms = list(dict.fromkeys(tag for tag in details["platforms"] if pattern.fullmatch(tag)))
    if not platforms:
        raise ValueError("Bootstrap interpreter reported no native platform tags")
    return target, platforms


def candidate_cpython_tags(python: str, target: str, platforms: list[str]) -> set[str]:
    """Synthesize standard CPython tags on the observed native host platforms."""
    version = candidate_python_version(python)
    if target not in {"linux", "windows", "macos"}:
        raise ValueError("Python candidate target must be native Linux, Windows, or macOS")
    if not platforms or any(not native_platform_pattern(target).fullmatch(p) for p in platforms):
        raise ValueError("Python candidate platforms must match the native host")
    generated = (
        *packaging_tags.cpython_tags(python_version=version, platforms=platforms),
        *packaging_tags.compatible_tags(
            python_version=version, interpreter=f"cp{version[0]}{version[1]}", platforms=platforms
        ),
    )
    return {str(tag) for tag in generated if tag.platform in platforms}


def candidate_python_version(python: str) -> tuple[int, int]:
    """Accept stable CPython 3.10+ minors without guessing an upper bound."""
    match = re.fullmatch(r"3\.([1-9]\d*)", python)
    if not match or int(match.group(1)) < 10:
        raise ValueError("Python candidates must be stable CPython 3.10 or newer minors")
    return 3, int(match.group(1))


def native_target(system: str, machine: str, python: str, implementation: str) -> str:
    """Name a supported native target; reject translated or foreign architectures."""
    if implementation != "cpython":
        raise ValueError("A native CPython interpreter is required")
    if not re.fullmatch(r"3\.\d+", python):
        raise ValueError("A stable CPython 3 interpreter is required")
    if system == "linux" and machine == "x86_64":
        return "linux"
    if system == "win32" and machine.lower() in {"amd64", "x86_64"}:
        return "windows"
    if system == "darwin" and machine == "arm64":
        return "macos"
    raise ValueError("Unsupported or translated native Torch target")


def torch_index_links(build: str) -> list[str]:
    """Read one bounded official binary index page."""
    index_url = f"https://download.pytorch.org/whl/{build}/torch/"
    opener = build_opener(OfficialRedirects())
    with opener.open(
        Request(index_url, headers={"Accept": "text/html"}), timeout=INDEX_TIMEOUT_SECONDS
    ) as response:
        if not official_torch_index_url(response.geturl(), build):
            raise ValueError("Wheel index response came from an untrusted origin")
        body = response.read(MAX_INDEX_BYTES + 1)
    if len(body) > MAX_INDEX_BYTES:
        raise ValueError(f"Official {build} wheel index exceeded {MAX_INDEX_BYTES} bytes")
    parser = WheelLinks()
    parser.feed(body.decode("utf-8", errors="replace"))
    return parser.links


def wheel_match(href: str, version: str, build: str, tags: set[str]) -> dict | None:
    """Match only the exact official Torch binary and an interpreter-compatible tag."""
    try:
        url = urljoin(f"https://download.pytorch.org/whl/{build}/torch/", href)
        parsed = urlparse(url)
        if not official_torch_url(url, build) or parsed.query:
            return None
    except ValueError:
        return None
    filename = unquote(parsed.path.rsplit("/", 1)[-1])
    match = re.fullmatch(r"torch-([^-]+)-([^-]+)-([^-]+)-([^-]+)\.whl", filename)
    if not match:
        return None
    distribution_version = match.group(1)
    mac_cpu = build == "cpu" and any(
        re.fullmatch(r"macosx_\d+_\d+_(?:arm64|universal2)", platform_tag)
        for platform_tag in match.group(4).split(".")
    )
    if distribution_version != f"{version}+{build}" and not (
        mac_cpu and distribution_version == version
    ):
        return None
    if not any(
        f"{python}-{abi}-{system}" in tags
        for python in match.group(2).split(".")
        for abi in match.group(3).split(".")
        for system in match.group(4).split(".")
    ):
        return None
    digest = (
        parsed.fragment.removeprefix("sha256=") if parsed.fragment.startswith("sha256=") else None
    )
    if digest is not None and not re.fullmatch(r"[0-9a-fA-F]{64}", digest):
        return None
    clean_url = urlunparse(parsed._replace(fragment=""))
    return {"wheelUrl": clean_url, "sha256": digest, "torch": distribution_version}


def discover_alternatives(
    selected_tag: str,
    selected_build: str,
    selected_python: str,
    interpreters: list[str],
    index_loader=torch_index_links,
    tag_loader=interpreter_tags,
) -> dict:
    """Find at most three Torch wheels; dependencies and adapters remain unchecked."""
    version = selected_tag.removeprefix("v")
    if not re.fullmatch(r"\d+\.\d+\.\d+", version) or not RELEASE_CHANNEL.fullmatch(selected_build):
        raise ValueError("Select a stable Torch tag and supported build")
    if not re.fullmatch(r"python3\.\d+", selected_python):
        raise ValueError("Select a supported Python version")
    issues = []
    installed = {}
    for interpreter in interpreters[:4]:
        try:
            python, tags = tag_loader(interpreter)
            installed[f"python{python}"] = tags
        except (OSError, ValueError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
            issues.append(str(error))
    checked_builds = []
    matches = []
    network_inconclusive = False
    for build in discovery_builds(selected_build):
        checked_builds.append(build)
        try:
            links = index_loader(build)
        except (OSError, ValueError, TimeoutError) as error:
            issues.append(f"{build} index unavailable: {error}")
            network_inconclusive = True
            continue
        python_order = sorted(
            installed,
            key=lambda python: (
                (python == selected_python)
                if build == selected_build
                else (python != selected_python)
            ),
        )
        for python in python_order:
            if build == selected_build and python == selected_python:
                continue
            for href in links:
                wheel = wheel_match(href, version, build, installed[python])
                if wheel is not None:
                    matches.append({"tag": selected_tag, "build": build, "python": python, **wheel})
                    break
            if len(matches) == 3:
                break
        if len(matches) == 3:
            break
    if not installed:
        issues.append("No installed native CPython interpreter could report compatible wheel tags")
        network_inconclusive = True
    issues.append(
        "Search is bounded to at most five official indexes; dependencies and adapters were not resolved"
    )
    return {
        "selectedTag": selected_tag,
        "selectedBuild": selected_build,
        "selectedPython": selected_python,
        "status": "matches" if matches else "inconclusive" if network_inconclusive else "none",
        "incomplete": True,
        "dependenciesNotChecked": True,
        "checkedBuilds": checked_builds,
        "matches": matches,
        "issues": issues,
    }


def discover_release_options(
    version: str,
    interpreters: list[str],
    root_loader=torch_root_channels,
    index_loader=torch_index_links,
    tag_loader=interpreter_tags,
    python_candidates: list[str] | None = None,
    platform_loader=bootstrap_platform_tags,
) -> dict:
    """Find every exact wheel in a bounded scan of official stable channels."""
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError("Select a stable upstream Torch version")
    if not interpreters:
        raise ValueError("Release options require at least one installed interpreter")
    if python_candidates is not None:
        if len(interpreters) != 1 or not python_candidates:
            raise ValueError("Python candidates require one native bootstrap interpreter")
        for python in python_candidates:
            candidate_python_version(python)
    deadline = time.monotonic() + MAX_RELEASE_SCAN_SECONDS
    issues = []
    installed = {}
    if python_candidates is not None:
        candidates = list(dict.fromkeys(python_candidates))
        if len(candidates) > MAX_RELEASE_CANDIDATES:
            issues.append(f"Only the first {MAX_RELEASE_CANDIDATES} Python candidates were checked")
        try:
            target, platforms = platform_loader(interpreters[0])
            for python in candidates[:MAX_RELEASE_CANDIDATES]:
                installed[f"python{python}"] = candidate_cpython_tags(python, target, platforms)
        except (OSError, ValueError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
            issues.append(
                f"Bootstrap interpreter could not report native tags: {type(error).__name__}"
            )
    else:
        if len(interpreters) > MAX_RELEASE_INTERPRETERS:
            issues.append(f"Only the first {MAX_RELEASE_INTERPRETERS} interpreters were checked")
        for number, interpreter in enumerate(interpreters[:MAX_RELEASE_INTERPRETERS], start=1):
            try:
                python, tags = tag_loader(interpreter)
                if not re.fullmatch(r"\d+\.\d+", python):
                    raise ValueError("Invalid interpreter version")
                installed.setdefault(f"python{python}", set()).update(tags)
            except (OSError, ValueError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
                issues.append(
                    f"Interpreter {number} could not report compatible tags: {type(error).__name__}"
                )

    checked_channels = []
    combinations = []

    def result() -> dict:
        complete = not issues
        return {
            "tag": f"v{version}",
            "status": "inconclusive" if not complete else "matches" if combinations else "none",
            "completeScan": complete,
            "checkedChannels": checked_channels,
            "combinations": combinations,
            "issues": issues,
        }

    if not installed:
        issues.append("No interpreter could report compatible native wheel tags")
        return result()
    try:
        raw_channels = root_loader()
    except (OSError, ValueError, TimeoutError) as error:
        issues.append(f"Official wheel directory could not be verified: {type(error).__name__}")
        return result()
    channels = list(dict.fromkeys(raw_channels))
    if any(not RELEASE_CHANNEL.fullmatch(channel) for channel in channels):
        issues.append("Official wheel directory included an invalid channel name")
        channels = [channel for channel in channels if RELEASE_CHANNEL.fullmatch(channel)]
    if not channels:
        issues.append("Official wheel directory contained no canonical CPU, CUDA, or ROCm channels")
        return result()
    if len(channels) > MAX_RELEASE_CHANNELS:
        issues.append(
            f"Official wheel directory exceeded the {MAX_RELEASE_CHANNELS}-channel scan limit"
        )
        channels = channels[:MAX_RELEASE_CHANNELS]
    if time.monotonic() >= deadline:
        issues.append("Release scan deadline elapsed before channel indexes could be checked")
        return result()

    checked_channels.extend(channels)
    executor = ThreadPoolExecutor(max_workers=MAX_RELEASE_WORKERS)
    try:
        futures = {channel: executor.submit(index_loader, channel) for channel in channels}
        done, _ = wait(futures.values(), timeout=max(0, deadline - time.monotonic()))
        seen = set()
        for channel in channels:
            if time.monotonic() >= deadline:
                issues.append(
                    f"{channel} Torch index was not fully checked before the scan deadline"
                )
                continue
            future = futures[channel]
            if future not in done:
                issues.append(f"{channel} Torch index was not verified before the scan deadline")
                continue
            try:
                links = future.result()
            except (OSError, ValueError, TimeoutError) as error:
                issues.append(
                    f"{channel} Torch index could not be verified: {type(error).__name__}"
                )
                continue
            for python, tags in installed.items():
                for href in links:
                    if time.monotonic() >= deadline:
                        issues.append(
                            f"{channel} Torch index was not fully checked before the scan deadline"
                        )
                        break
                    wheel = wheel_match(href, version, channel, tags)
                    if wheel is None:
                        continue
                    identity = (channel, python, wheel["wheelUrl"])
                    if identity in seen:
                        continue
                    seen.add(identity)
                    combination = {
                        "build": channel,
                        "python": python,
                        "wheelUrl": wheel["wheelUrl"],
                    }
                    if wheel["sha256"] is not None:
                        combination["sha256"] = wheel["sha256"]
                    combinations.append(combination)
                if time.monotonic() >= deadline:
                    break
    finally:
        executor.shutdown(wait=False, cancel_futures=True)
    python_order = (
        {f"python{python}": index for index, python in enumerate(candidates)}
        if python_candidates is not None
        else {}
    )
    combinations.sort(
        key=lambda item: (
            checked_channels.index(item["build"]),
            python_order.get(item["python"], len(python_order)),
            item["python"],
            item["wheelUrl"],
        )
    )
    return result()


def official_torch_url(url: str, build: str) -> bool:
    parsed = urlparse(url)
    return (
        parsed.scheme == "https"
        and parsed.hostname in {"download.pytorch.org", "download-r2.pytorch.org"}
        and parsed.port in (None, 443)
        and parsed.username is None
        and parsed.password is None
        and parsed.path.startswith(f"/whl/{build}/")
    )


def trusted_wheel_url(
    url: str, build: str, name: str, extras: tuple[str, ...], target: str, version: str
) -> bool:
    parsed = urlparse(url)
    if (
        parsed.scheme != "https"
        or any(char.isspace() for char in url)
        or parsed.username is not None
        or parsed.password is not None
        or parsed.port not in (None, 443)
        or parsed.query
        or parsed.fragment
        or not parsed.path.lower().endswith(".whl")
    ):
        return False
    if name == "torch" or name in CHANNEL_PACKAGES:
        if official_torch_url(url, build):
            return True
        # PyTorch publishes plain-version macOS CPU wheels on PyPI. Match the
        # report identity and this interpreter's wheel tags before trusting it.
        if target != "macos" or build != "cpu" or not parsed.path.startswith("/packages/"):
            return False
        if parsed.hostname != "files.pythonhosted.org":
            return False
        try:
            wheel_name, wheel_version, _, wheel_tags = parse_wheel_filename(
                unquote(parsed.path.rsplit("/", 1)[-1])
            )
            return (
                wheel_name == canonicalize_name(name)
                and wheel_version == Version(version)
                and any(
                    tag in wheel_tags and tag.platform.startswith("macosx_")
                    for tag in packaging_tags.sys_tags()
                )
            )
        except (InvalidWheelFilename, InvalidVersion):
            return False
    if parsed.hostname == "files.pythonhosted.org" and parsed.path.startswith("/packages/"):
        return True
    if parsed.hostname in {"download.pytorch.org", "download-r2.pytorch.org"}:
        return parsed.path.startswith("/whl/")
    return "nunchaku" in extras and name == "nunchaku" and url == NUNCHAKU_URL


def extra_requirements(extras: tuple[str, ...], version: str, build: str) -> tuple[str, ...]:
    """Requirements for the selected extras, refused outside their qualification."""
    requirements = []
    for extra in extras:
        if extra != "nunchaku":
            raise ValueError(f"Unknown extra: {extra}")
        if not (
            version == "2.9.1"
            and build == "cu130"
            and sys.implementation.name == "cpython"
            and sys.version_info[:2] == (3, 12)
            and sys.platform == "linux"
            and platform.machine() == "x86_64"
        ):
            raise ValueError(
                "The qualified Nunchaku wheel requires Torch 2.9.1+cu130, "
                "CPython 3.12, and Linux x86_64"
            )
        requirements.append(f"nunchaku @ {NUNCHAKU_URL}#sha256={NUNCHAKU_SHA256}")
    return tuple(requirements)


def wheel_filename(url: str) -> str:
    """The wheel file name a URL names, with percent-escapes decoded."""
    return unquote(urlparse(url).path.rsplit("/", 1)[-1])


def local_file_url_path(url: str) -> Path | None:
    """The local path a `file:` URL names, or None for any other URL."""
    parsed = urlparse(url)
    if parsed.scheme != "file" or parsed.netloc not in ("", "localhost"):
        return None
    return Path(url2pathname(parsed.path))


def same_local_file(
    url: str, path: Path, digest: str | None = None, sha256: str | None = None
) -> bool:
    """Whether a pip report URL names this acquired local file.

    The reported `file:` URL must name a file of the same name. It then
    matches when both paths resolve to the same file, or, when the acquired
    file's verified `sha256` is known, when pip reports that digest for it:
    pip hashed the bytes it resolved, so equal digests are the same wheel
    however the platform spells the path (Windows drive letters, short names
    and verbatim prefixes differ between a URL and a resolved path).
    """
    reported = local_file_url_path(url)
    if reported is None or reported.name != path.name:
        return False
    if (
        isinstance(digest, str)
        and isinstance(sha256, str)
        and re.fullmatch(r"[0-9a-fA-F]{64}", sha256)
        and digest.lower() == sha256.lower()
    ):
        return True
    try:
        return reported.resolve(strict=True) == path.resolve(strict=True)
    except OSError:
        return False


def requirements_from_report(
    report: dict,
    version: str,
    build: str,
    modalities: tuple[str, ...] = MODALITIES,
    extras: tuple[str, ...] = (),
    local_torch: tuple[Path, str] | tuple[Path, str, str] | None = None,
    omitted: dict[str, str] | None = None,
    omitted_packages: dict[str, str] | None = None,
) -> tuple[list[str], dict]:
    """Build the hash lock from pip's report.

    `modalities` are the general modalities this resolution carries; any
    general modality left out must appear in `omitted` with its reason.
    `local_torch` is `(local wheel, official URL[, verified SHA-256])` when
    the caller resolved against its own verified copy of the official Torch
    wheel: pip reports the local file, and the lock records the official URL
    it was acquired from.
    """
    omitted = dict(omitted or {})
    if set(modalities) | set(omitted) != set(MODALITIES) or set(modalities) & set(omitted):
        raise ValueError("Every general modality must be resolved or omitted with a reason")
    omitted_packages = dict(omitted_packages or {})
    if any(name not in COMPONENTS or not reason for name, reason in omitted_packages.items()):
        raise ValueError("Only a modality component can be left out, with its reason")
    # A component of a modality left out entirely goes with its modality.
    omitted_packages = {
        name: reason for name, reason in omitted_packages.items() if COMPONENTS[name] in modalities
    }
    entries = report.get("install", [])
    if not isinstance(entries, list) or not entries:
        raise ValueError("The pip report contains no resolved artifacts")
    torch_entries = [
        item for item in entries if item["metadata"]["name"].lower().replace("_", "-") == "torch"
    ]
    target = native_target(
        sys.platform,
        platform.machine(),
        f"{sys.version_info.major}.{sys.version_info.minor}",
        sys.implementation.name,
    )
    expected_versions = {f"{version}+{build}"}
    if target == "macos" and build == "cpu":
        expected_versions.add(version)
    if len(torch_entries) != 1 or torch_entries[0]["metadata"]["version"] not in expected_versions:
        raise ValueError(f"Official {build} artifact for Torch {version} was not resolved")
    resolved_torch = torch_entries[0]["metadata"]["version"]
    lines = []
    artifacts = []
    seen = set()
    for item in entries:
        name = item["metadata"]["name"].lower().replace("_", "-")
        if not re.fullmatch(r"[a-z0-9][a-z0-9.-]*", name) or name in seen:
            raise ValueError(f"Duplicate or invalid distribution name: {name}")
        seen.add(name)
        info = item["download_info"]
        url = info["url"]
        if local_torch is not None and name == "torch":
            reported_digest = info.get("archive_info", {}).get("hashes", {}).get("sha256")
            verified = local_torch[2] if len(local_torch) > 2 else None
            if not same_local_file(url, local_torch[0], reported_digest, verified):
                raise ValueError("Resolved Torch artifact is not the acquired local wheel")
            url = local_torch[1]
        digest = info.get("archive_info", {}).get("hashes", {}).get("sha256")
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", digest):
            raise ValueError(f"No SHA-256 provenance for {name}")
        if not trusted_wheel_url(url, build, name, extras, target, item["metadata"]["version"]):
            raise ValueError(f"Untrusted or non-binary artifact for {name}: {url}")
        if name in CHANNEL_PACKAGES:
            channel_version = item["metadata"]["version"]
            local_build = channel_version.endswith(f"+{build}")
            plain_mac_cpu = (
                target == "macos"
                and build == "cpu"
                and re.fullmatch(r"\d+\.\d+\.\d+", channel_version)
            )
            if not (local_build or plain_mac_cpu):
                raise ValueError(f"{name.capitalize()} build differs from the selected Torch build")
        if name == "nunchaku" and ("nunchaku" not in extras or digest.lower() != NUNCHAKU_SHA256):
            raise ValueError("Nunchaku artifact differs from the qualified wheel")
        artifact = {
            "name": name,
            "version": item["metadata"]["version"],
            "url": url,
            "sha256": digest,
        }
        lines.append(lock_line(artifact))
        artifacts.append(artifact)
    required = {"torch", *CORE, *extras}
    for modality in modalities:
        required.update(MODALITY_PACKAGES[modality])
        required.update(
            name
            for name, owner in COMPONENTS.items()
            if owner == modality and name not in omitted_packages
        )
    missing = required - seen
    if missing:
        raise ValueError(f"Resolution omitted requested packages: {', '.join(sorted(missing))}")
    return lines, {
        "release": version,
        "torch": resolved_torch,
        "build": build,
        "modalities": [modality for modality in MODALITIES if modality in modalities],
        "omitted_modalities": dict(sorted(omitted.items())),
        "omitted_packages": dict(sorted(omitted_packages.items())),
        "extras": list(extras),
        "python": f"{sys.version_info.major}.{sys.version_info.minor}",
        "interpreter": sys.executable,
        "implementation": sys.implementation.name,
        "platform": platform.platform(),
        "machine": platform.machine(),
        "artifacts": artifacts,
    }


# Bounds how many newer releases of one channel package from outside the
# official index a resolution may pass over before it settles on the official one.
MAX_UNOFFICIAL_EXCLUSIONS = 8


def unofficial_channel_package(
    report: dict, build: str, extras: tuple[str, ...], target: str
) -> tuple[str, str] | None:
    """The channel package a pip report took from outside the official index.

    pip picks the highest version across the official index and PyPI. When
    PyPI carries a newer torchvision or torchaudio than the official index
    publishes for this build (PyPI's is built for another CUDA version), pip
    selects it and the lock would refuse it. Returns its name and version so the
    resolution can be repeated without it, or None when each is trusted or absent.
    """
    for item in report.get("install", []):
        name = item["metadata"]["name"].lower()
        version = item["metadata"]["version"]
        if name in CHANNEL_PACKAGES and not trusted_wheel_url(
            item["download_info"]["url"], build, name, extras, target, version
        ):
            return name, version
    return None


def lock_line(artifact: dict) -> str:
    """One hash-locked requirement for an exact resolved wheel."""
    return f"{artifact['name']} @ {artifact['url']} --hash=sha256:{artifact['sha256']}"


def select_official_torch_wheel(
    version: str, build: str, index_loader=torch_index_links, ordered_tags=None
) -> dict:
    """This interpreter's exact official Torch wheel on one channel, with the
    SHA-256 the official index publishes for it.

    Matching is `wheel_match`, as in `discover_release_options`. Among several
    compatible wheels the one with this interpreter's most preferred tag wins,
    as pip would choose. Raises LookupError when none matches and ValueError
    when the matching wheel carries no index SHA-256.
    """
    if ordered_tags is None:
        ordered_tags = [str(tag) for tag in packaging_tags.sys_tags()]
    rank = {tag: position for position, tag in enumerate(ordered_tags)}
    candidates = []
    for href in index_loader(build):
        wheel = wheel_match(href, version, build, set(rank))
        if wheel is None:
            continue
        filename = unquote(urlparse(wheel["wheelUrl"]).path.rsplit("/", 1)[-1])
        try:
            wheel_tags = {str(tag) for tag in parse_wheel_filename(filename)[3]}
        except (InvalidWheelFilename, InvalidVersion):
            continue
        candidates.append((min(rank[tag] for tag in wheel_tags if tag in rank), wheel))
    if not candidates:
        raise LookupError(f"No official Torch {version}+{build} wheel matches this interpreter")
    _, wheel = min(candidates, key=lambda candidate: candidate[0])
    if wheel["sha256"] is None:
        raise ValueError(f"The official {build} index publishes no SHA-256 for {wheel['wheelUrl']}")
    return wheel


def read_install_lock(output: Path, version: str, build: str, extras: tuple[str, ...]) -> dict:
    """Read the phase-1 resolution and check that its hash lock is exactly the
    resolution's artifacts for this selection, one hash-bearing line each."""
    resolution = json.loads((output / "resolution.json").read_text(encoding="utf-8"))
    if (
        resolution["release"] != version
        or resolution["build"] != build
        or tuple(resolution["extras"]) != extras
    ):
        raise ValueError("The hash lock was resolved for another selection")
    artifacts = resolution["artifacts"]
    if not isinstance(artifacts, list) or not artifacts:
        raise ValueError("The hash lock names no artifacts")
    lines = (output / "requirements.txt").read_text(encoding="utf-8").splitlines()
    if lines != [lock_line(artifact) for artifact in artifacts]:
        raise ValueError("The hash lock differs from its resolution")
    return resolution


def _local_file_identity(path: Path) -> str:
    """Name a local file by its volume and file number, not by its spelling.

    pip reports a `file:` URL (`C:/...`) while Pumas passes the acquired wheel
    as a canonical path, which on Windows is a verbatim `\\\\?\\` path; resolved
    paths of one file can therefore differ in text. On Windows `st_dev` and
    `st_ino` are the volume serial number and file index.
    """
    status = path.stat()
    return f"local:{status.st_dev}:{status.st_ino}"


def _installed_source(url: str) -> str:
    """Compare a local wheel by its file identity, any other source by URL."""
    path = local_file_url_path(url)
    if path is None:
        return url
    try:
        return _local_file_identity(path)
    except OSError:
        return url


def installed_artifacts_match_lock(
    report: dict, artifacts: list[dict], local_files: dict[str, Path] | None = None
) -> None:
    """The phase-2 pip report must install exactly the locked wheels.

    An artifact in `local_files` must have been installed from that acquired
    local file; every other artifact from its locked URL.
    """
    local_files = local_files or {}
    entries = report.get("install")
    if not isinstance(entries, list):
        raise ValueError("The pip installation report contains no artifact list")
    installed = sorted(
        (
            canonicalize_name(item["metadata"]["name"]),
            item["metadata"]["version"],
            _installed_source(item["download_info"]["url"]),
            item["download_info"]["archive_info"]["hashes"]["sha256"].lower(),
        )
        for item in entries
    )
    locked = sorted(
        (
            canonicalize_name(artifact["name"]),
            artifact["version"],
            _local_file_identity(local_files[artifact["name"]])
            if artifact["name"] in local_files
            else artifact["url"],
            artifact["sha256"].lower(),
        )
        for artifact in artifacts
    )
    if installed != locked:
        raise ValueError("Installed artifacts differ from the hash lock")


def missing_requirement_names(stderr: str) -> list[str]:
    """Distribution names pip reports it found no compatible wheel for."""
    missing = MISSING_REQUIREMENT.findall(stderr.lower())
    return [re.match(r"[a-z0-9][a-z0-9._-]*", requirement).group() for requirement in missing]


def requirements_conflict(stderr: str) -> bool:
    """Whether pip reports requirements that cannot be met together."""
    return "resolutionimpossible" in stderr.lower()


def missing_requested_package(stderr: str, requested: set[str]) -> str | None:
    """The first requested package pip reports it has no compatible wheel for."""
    return next((name for name in missing_requirement_names(stderr) if name in requested), None)


def requested_packages(modalities: tuple[str, ...], extras: tuple[str, ...]) -> set[str]:
    requested = set(CORE) | set(extras)
    for modality in modalities:
        requested.update(MODALITY_PACKAGES[modality])
        requested.update(name for name, owner in COMPONENTS.items() if owner == modality)
    return requested


def resolution_failure(
    stderr: str,
    version: str,
    build: str,
    requested: set[str] | None = None,
    torch_requirement: str | None = None,
) -> tuple[int, str]:
    lowered = stderr.lower()
    if any(marker in lowered for marker in NETWORK_MARKERS):
        return (
            75,
            "Wheel index access failed; availability is inconclusive. Retry with network access.",
        )
    if any(marker in lowered for marker in METADATA_MARKERS):
        return (
            1,
            "Package metadata prevented a conclusive resolution. Review pip output or try another Python or build.",
        )
    missing = MISSING_REQUIREMENT.findall(lowered)
    if f"torch=={torch_requirement or f'{version}+{build}'}" in missing:
        return (
            4,
            f"No official Torch {version}+{build} wheel matches this interpreter and platform. Choose another build or installed Python.",
        )
    if missing:
        named = missing_requested_package(
            stderr, requested if requested is not None else requested_packages(MODALITIES, ())
        )
        return (
            2,
            f"No compatible binary wheel was found for requested package {named}. Choose another Python, build, or extra."
            if named
            else "A required dependency has no compatible binary wheel. Choose another Python, build, or extra.",
        )
    if "resolutionimpossible" in lowered or "conflicting dependencies" in lowered:
        return (
            2,
            "The selected package requirements conflict. Choose another Python, build, or extra.",
        )
    return (
        1,
        "Dependency resolution failed; wheel availability is inconclusive. Review pip output.",
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--build")
    # Accepted for older callers: every former adapter's packages are part of
    # every install, and `nunchaku` selects that extra.
    parser.add_argument("--adapter", choices=ADAPTERS, default="none")
    parser.add_argument("--extra", choices=EXTRAS, action="append", default=[])
    parser.add_argument("--output", type=Path)
    parser.add_argument("--install", action="store_true")
    parser.add_argument("--target", type=Path)
    parser.add_argument("--cache-dir", type=Path)
    parser.add_argument("--constraints", type=Path)
    parser.add_argument("--progress-file", type=Path)
    parser.add_argument("--discover", action="store_true")
    parser.add_argument("--release-options", action="store_true")
    parser.add_argument("--selected-python")
    parser.add_argument("--interpreter", action="append", default=[])
    parser.add_argument("--python-candidate", action="append")
    parser.add_argument("--torch-wheel")
    parser.add_argument("--torch-sha256")
    parser.add_argument("--select-torch-wheel", action="store_true")
    parser.add_argument("--torch-local-wheel", type=Path)
    parser.add_argument("--wheel-dir", type=Path, action="append", default=[])
    args = parser.parse_args()
    args.extras = extras_from_arguments(args.adapter, args.extra)
    acquired_inputs = (
        args.select_torch_wheel or args.torch_local_wheel is not None or bool(args.wheel_dir)
    )
    if not re.fullmatch(r"\d+\.\d+\.\d+", args.version):
        parser.error("Only stable upstream Torch versions are supported")
    if args.release_options:
        if (
            args.discover
            or args.build
            or args.output
            or args.selected_python
            or args.constraints is not None
            or args.cache_dir is not None
            or args.progress_file is not None
            or args.adapter != "none"
            or args.extras
            or args.torch_wheel is not None
            or args.torch_sha256 is not None
            or args.install
            or args.target is not None
            or acquired_inputs
        ):
            parser.error("Release options accepts only --version and one or more --interpreter")
        if not args.interpreter:
            parser.error("Release options requires at least one --interpreter")
        if args.python_candidate is not None and len(args.interpreter) != 1:
            parser.error("Python candidates require exactly one bootstrap --interpreter")
        try:
            if args.python_candidate is None:
                result = discover_release_options(args.version, args.interpreter)
            else:
                result = discover_release_options(
                    args.version, args.interpreter, python_candidates=args.python_candidate
                )
        except ValueError as error:
            parser.exit(2, f"{error}\n")
        print(json.dumps(result), flush=True)
        return
    if args.build is None:
        parser.error("Resolution and discovery require --build")
    if args.python_candidate is not None:
        parser.error("--python-candidate is only valid with --release-options")
    if args.install and args.target is None:
        parser.error("--install requires an explicit staged --target")
    if args.install and (
        args.constraints is not None
        or args.torch_wheel is not None
        or args.torch_sha256 is not None
        or args.torch_local_wheel is not None
        or args.select_torch_wheel
    ):
        parser.error(
            "--install installs only the validated hash lock; constraints and the Torch "
            "wheel belong to the resolution that wrote it"
        )
    if not args.install and args.target is not None:
        parser.error("--target is only valid with --install")
    if not args.install and args.wheel_dir:
        parser.error("--wheel-dir is only valid with --install")
    if args.torch_sha256 is not None and args.torch_wheel is None:
        parser.error("--torch-sha256 requires --torch-wheel")
    if args.torch_local_wheel is not None and (
        args.torch_wheel is None
        or args.torch_sha256 is None
        or not args.torch_local_wheel.is_absolute()
        or args.torch_local_wheel.is_symlink()
        or not args.torch_local_wheel.is_file()
        or args.torch_local_wheel.name != wheel_filename(args.torch_wheel)
    ):
        parser.error(
            "--torch-local-wheel must be the absolute acquired file of --torch-wheel, "
            "with its --torch-sha256"
        )
    if args.select_torch_wheel and (
        args.constraints is not None
        or args.torch_wheel is not None
        or args.torch_local_wheel is not None
        or args.progress_file is not None
    ):
        parser.error("--select-torch-wheel selects the Torch wheel and resolves nothing else")
    if not RELEASE_CHANNEL.fullmatch(args.build):
        parser.error("Select a canonical CPU, CUDA, or ROCm build channel")
    if args.discover:
        if args.constraints is not None:
            parser.error("Discovery does not accept --constraints")
        if args.install:
            parser.error("Discovery does not accept --install")
        if args.cache_dir is not None:
            parser.error("Discovery does not accept --cache-dir")
        if acquired_inputs:
            parser.error("Discovery does not accept acquired wheel inputs")
        if not args.selected_python or not args.interpreter:
            parser.error("Discovery requires --selected-python and at least one --interpreter")
        try:
            result = discover_alternatives(
                f"v{args.version}", args.build, args.selected_python, args.interpreter
            )
        except ValueError as error:
            parser.exit(2, f"{error}\n")
        print(json.dumps(result), flush=True)
        return
    if args.output is None:
        parser.error("Resolution requires --output")
    if args.progress_file is not None and (
        args.progress_file.name != "download-progress.json"
        or args.progress_file.resolve().parent != args.output.resolve()
    ):
        parser.error("--progress-file must be download-progress.json inside --output")
    try:
        target = native_target(
            sys.platform,
            platform.machine(),
            f"{sys.version_info.major}.{sys.version_info.minor}",
            sys.implementation.name,
        )
        extras = extra_requirements(args.extras, args.version, args.build)
        if args.torch_wheel is not None:
            tags = {str(tag) for tag in packaging_tags.sys_tags()}
            selected_wheel = wheel_match(args.torch_wheel, args.version, args.build, tags)
            if selected_wheel is None or selected_wheel["wheelUrl"] != args.torch_wheel:
                raise ValueError(
                    "Selected Torch wheel is not an exact compatible official artifact"
                )
        if args.torch_sha256 is not None and not re.fullmatch(
            r"[0-9a-fA-F]{64}", args.torch_sha256
        ):
            raise ValueError("Selected Torch wheel SHA-256 is invalid")
    except ValueError as error:
        parser.exit(2, f"{error}\n")
    args.output.mkdir(parents=True, exist_ok=True)
    if args.select_torch_wheel:
        write_torch_wheel_selection(parser, args)
        return
    cache_dir = args.cache_dir or args.output / "pip-cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    if args.install:
        install_from_lock(parser, args, cache_dir)
    else:
        resolve_lock(parser, args, target, extras, cache_dir)


def run_pip(args: argparse.Namespace, pip_arguments: list[str]) -> subprocess.CompletedProcess:
    """Run pip isolated, through the download-progress worker when requested."""
    child_command = [sys.executable, "-I", "-B", "-m", "pip", *pip_arguments]
    if args.progress_file is not None:
        args.progress_file.unlink(missing_ok=True)
        child_command = [
            sys.executable,
            "-I",
            "-B",
            str(Path(__file__).resolve()),
            "--_pumas-pip-progress-worker",
            str(args.progress_file),
            *pip_arguments,
        ]
    completed = subprocess.run(child_command, check=False, capture_output=True, text=True)
    print(completed.stdout, end="", flush=True)
    print(completed.stderr, end="", file=sys.stderr, flush=True)
    return completed


def select_torch_wheel_or_exit(parser: argparse.ArgumentParser, args: argparse.Namespace) -> dict:
    """This interpreter's official Torch wheel, or exit with a classified code."""
    try:
        return select_official_torch_wheel(args.version, args.build)
    except (OSError, TimeoutError):
        parser.exit(
            75,
            "Wheel index access failed; availability is inconclusive. Retry with network access.\n",
        )
    except LookupError:
        parser.exit(
            4,
            f"No official Torch {args.version}+{args.build} wheel matches this interpreter "
            "and platform. Choose another build or installed Python.\n",
        )
    except ValueError as error:
        parser.exit(3, f"Invalid wheel resolution: {error}\n")


def write_torch_wheel_selection(parser: argparse.ArgumentParser, args: argparse.Namespace) -> None:
    """Publish the official Torch wheel URL and index SHA-256, resolving nothing
    else, so the caller can acquire the wheel before the lock resolution."""
    selection_path = args.output / "torch-wheel.json"
    if selection_path.exists():
        parser.error("Selection output must not contain a previous Torch wheel selection")
    selected = select_torch_wheel_or_exit(parser, args)
    selection_path.write_text(
        json.dumps({"url": selected["wheelUrl"], "sha256": selected["sha256"].lower()}) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def acquired_wheel_files(artifacts: list[dict], wheel_dirs: list[Path]) -> dict[str, Path]:
    """Map each locked artifact to its acquired file in the wheel directories.

    A wheel is found by the file name its locked URL names. An artifact with no
    acquired file is absent from the map and installs from its locked URL.
    """
    for directory in wheel_dirs:
        if not directory.is_absolute() or directory.is_symlink() or not directory.is_dir():
            raise ValueError(f"Wheel directory is not an absolute directory: {directory}")
    found = {}
    for artifact in artifacts:
        filename = wheel_filename(artifact["url"])
        if not filename.endswith(".whl") or "/" in filename or "\\" in filename:
            raise ValueError(f"Locked artifact names no wheel file: {artifact['name']}")
        matches = [
            directory / filename
            for directory in wheel_dirs
            if (directory / filename).is_file() and not (directory / filename).is_symlink()
        ]
        if len(matches) > 1:
            raise ValueError(f"More than one acquired wheel for {artifact['name']}")
        if matches:
            found[artifact["name"]] = matches[0]
    return found


def resolve_lock(
    parser: argparse.ArgumentParser,
    args: argparse.Namespace,
    target: str,
    extras: tuple[str, ...],
    cache_dir: Path,
) -> None:
    """Phase 1: resolve once (pip dry run) and write the per-install hash lock.

    The Torch wheel is pinned by URL and SHA-256: either the one the caller
    passes from discovery, or the one this interpreter's official index
    publishes, chosen with the same matching `discover_release_options` uses.
    """
    if any((args.output / name).exists() for name in ("requirements.txt", "resolution.json")):
        parser.error("Resolution output must not contain a previous lock or resolution")
    torch_requirement = (
        args.version
        if target == "macos" and args.build == "cpu"
        else f"{args.version}+{args.build}"
    )
    if args.torch_wheel is None:
        selected = select_torch_wheel_or_exit(parser, args)
        args.torch_wheel, args.torch_sha256 = selected["wheelUrl"], selected["sha256"]
    torch_source = args.torch_wheel
    local_torch = None
    if args.torch_local_wheel is not None:
        local_torch = (args.torch_local_wheel, args.torch_wheel, args.torch_sha256)
        torch_source = args.torch_local_wheel.as_uri()
    report_path = args.output / "pip-resolution.json"
    try:
        floors = applicable_floors(args.version, constraint_pins(args.constraints))
    except (OSError, InvalidVersion) as error:
        parser.exit(3, f"Invalid version constraints: {error}\n")

    def exclusion_constraint(requested: set[str]) -> list[str]:
        """Constrain the requested channel packages to pass over unofficial ones."""
        lines = [
            f"{name}!={version}\n" for name, version in unofficial_exclusions if name in requested
        ]
        if not lines:
            return []
        cache_dir.mkdir(parents=True, exist_ok=True)
        path = cache_dir / "unofficial-exclusions.txt"
        path.write_text("".join(lines), encoding="utf-8")
        return ["--constraint", str(path)]

    # Every install resolves all general modalities together. When a package
    # a modality needs, directly or through its dependencies, has no
    # compatible wheel here, that modality is left out with its reason and the
    # rest resolve; core packages, Torch and requested extras never degrade.
    def resolve(
        selected: list[str], left_out: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess:
        left_out = {**omitted_packages, **(left_out or {})}
        return run_pip(
            args,
            [
                "--isolated",
                "install",
                "--cache-dir",
                str(cache_dir),
                "--dry-run",
                "--report",
                str(report_path),
                "--ignore-installed",
                *(["--constraint", str(args.constraints)] if args.constraints is not None else []),
                *exclusion_constraint(requested_packages(tuple(selected), ()) - set(left_out)),
                "--only-binary=:all:",
                "--index-url",
                f"https://download.pytorch.org/whl/{args.build}",
                "--extra-index-url",
                "https://pypi.org/simple",
                f"torch @ {torch_source}"
                + (f"#sha256={args.torch_sha256}" if args.torch_sha256 is not None else ""),
                *CORE,
                *modality_requirements(selected, floors, left_out, args.version),
                *extras,
            ],
        )

    def explain(attempt: subprocess.CompletedProcess) -> tuple[int, str]:
        requested = requested_packages(tuple(modalities), args.extras)
        return resolution_failure(
            attempt.stderr, args.version, args.build, requested, torch_requirement
        )

    def failure(attempt: subprocess.CompletedProcess) -> set[str] | None:
        """What a resolution lacks: names without a wheel, none for a conflict.

        ``None`` when it succeeded. One that failed without an answer, such as
        for the network, stops the install: nothing follows from it.
        """
        if not attempt.returncode:
            return None
        code, message = explain(attempt)
        if code != 2:
            parser.exit(code, f"{message}\n")
        return set(missing_requirement_names(attempt.stderr))

    def component_failures() -> dict[str, str]:
        """The components that break this resolution, each with its reason.

        pip names neither the package that brings in a dependency without a
        wheel nor which side of a conflict can go. So this resolves without any
        component and then adds them one at a time; one is at fault when the
        resolution then fails in a way it did not without it.
        """
        optional = [
            name
            for name, owner in COMPONENTS.items()
            if owner in modalities and name not in omitted_packages
        ]
        waiting = dict.fromkeys(optional, "not added yet")
        if not optional:
            return {}
        without_any = failure(resolve(modalities, waiting))
        if without_any == failure(completed):
            return {}
        at_fault: dict[str, str] = {}
        for name in optional:
            del waiting[name]
            lacks = failure(resolve(modalities, {**waiting, **at_fault}))
            if lacks is None or lacks == without_any:
                continue
            if name in lacks:
                at_fault[name] = no_wheel_reason(name)
            elif lacks:
                at_fault[name] = (
                    f"{name} needs {', '.join(sorted(lacks))}, which has no compatible binary "
                    "wheel for this Torch build and Python"
                )
            else:
                at_fault[name] = (
                    f"The requirements of {name} conflict with those of the other packages"
                )
        return at_fault

    def no_wheel_reason(name: str) -> str:
        return f"No compatible binary wheel for {name} matches this Torch build and Python"

    def leave_out_component(name: str, reason: str) -> None:
        omitted_packages[name] = reason
        print(
            f"Leaving out {name} ({COMPONENTS[name]} support keeps the rest): {reason}",
            file=sys.stderr,
            flush=True,
        )

    modalities = list(MODALITIES)
    omitted = {}
    omitted_packages: dict[str, str] = {}
    unofficial_exclusions: list[tuple[str, str]] = []
    completed = resolve(modalities)
    while completed.returncode:
        requested = requested_packages(tuple(modalities), args.extras)
        code, message = explain(completed)
        missing = missing_requirement_names(completed.stderr)
        if code != 2 or any(
            name == "torch" or name in CORE or name in args.extras for name in missing
        ):
            parser.exit(code, f"{message}\n")
        named = missing_requested_package(completed.stderr, requested)
        if named in COMPONENTS and named not in omitted_packages:
            # A component without a wheel here is left out alone; its
            # modality keeps every other package.
            leave_out_component(named, no_wheel_reason(named))
            completed = resolve(modalities)
            continue
        if named is None and (missing or requirements_conflict(completed.stderr)):
            # An indirect dependency or a conflict: a component that causes it
            # goes before a whole modality does.
            at_fault = component_failures()
            for name, reason in at_fault.items():
                leave_out_component(name, reason)
            if at_fault:
                completed = resolve(modalities)
                continue
        if not missing:
            parser.exit(code, f"{message}\n")
        if named is not None:
            candidates = [
                [modality for modality in modalities if named in MODALITY_PACKAGES[modality]]
            ]
        else:
            # An indirect dependency: find the modality that brings it in by
            # resolving without one modality at a time, the text stack last
            # because image and audio models use it too.
            candidates = [[modality] for modality in ("audio", "image") if modality in modalities]
            candidates.append(list(modalities))
        reason = (
            f"No compatible binary wheel for {named or missing[0]} matches this Torch build "
            "and Python"
        )
        for dropped in candidates:
            remaining = [modality for modality in modalities if modality not in dropped]
            retry = resolve(remaining)
            if retry.returncode and set(missing) & set(missing_requirement_names(retry.stderr)):
                continue  # Still missing without this modality: not its dependency.
            for modality in dropped:
                omitted[modality] = reason
            modalities = remaining
            completed = retry
            print(
                f"Leaving out {', '.join(dropped)} support: {reason}",
                file=sys.stderr,
                flush=True,
            )
            break
        else:
            parser.exit(code, f"{message}\n")
    # Torchvision and torchaudio must come from the official index for this
    # build. Pass over newer releases published only elsewhere until pip settles
    # on the official one; without one, image support or torchaudio is left out
    # with its reason.
    while True:
        try:
            report = json.loads(report_path.read_text(encoding="utf-8"))
            unofficial = unofficial_channel_package(report, args.build, args.extras, target)
        except (KeyError, TypeError, ValueError, OSError):
            break  # The report check below classifies an unreadable report.
        if unofficial is None:
            break
        name, unofficial_version = unofficial
        passed_over = sum(excluded == name for excluded, _ in unofficial_exclusions)
        if (
            passed_over >= MAX_UNOFFICIAL_EXCLUSIONS
            and name in COMPONENTS
            and name not in omitted_packages
        ):
            leave_out_component(name, f"{name} kept resolving outside the official index")
            completed = resolve(modalities)
            if completed.returncode:
                code, message = explain(completed)
                parser.exit(code, f"{message}\n")
            continue
        if passed_over >= MAX_UNOFFICIAL_EXCLUSIONS:
            parser.exit(
                3,
                f"Invalid wheel resolution: {name} kept resolving outside the official "
                f"{args.build} index\n",
            )
        unofficial_exclusions.append(unofficial)
        print(
            f"{name.capitalize()} {unofficial_version} is not on the official {args.build} "
            "index; resolving again without it",
            file=sys.stderr,
            flush=True,
        )
        completed = resolve(modalities)
        if completed.returncode:
            # Only a conclusively missing package is left out; a network or other
            # inconclusive failure stops the install. The resolution worked
            # until this release was passed over, so a conflict means that no
            # official one fits: pip calls it that when a constraint rules out
            # the last candidate.
            code, message = explain(completed)
            missing = missing_requirement_names(completed.stderr)
            if code != 2 or not (name in missing or requirements_conflict(completed.stderr)):
                parser.exit(code, f"{message}\n")
            reason = (
                f"No official {name} wheel for Torch {args.version}+{args.build} "
                "matches this Python"
            )
            if name in COMPONENTS:
                leave_out_component(name, reason)
            else:
                modalities = [modality for modality in modalities if modality != "image"]
            completed = resolve(modalities)
            if completed.returncode:
                code, message = explain(completed)
                parser.exit(code, f"{message}\n")
            if name not in COMPONENTS:
                omitted["image"] = reason
                print(f"Leaving out image support: {reason}", file=sys.stderr, flush=True)
    try:
        report = json.loads(report_path.read_text(encoding="utf-8"))
        requirements, resolution = requirements_from_report(
            report,
            args.version,
            args.build,
            tuple(modalities),
            args.extras,
            local_torch,
            omitted,
            omitted_packages,
        )
        torch_artifact = next(item for item in resolution["artifacts"] if item["name"] == "torch")
        if torch_artifact["url"] != args.torch_wheel or (
            args.torch_sha256 is not None
            and torch_artifact["sha256"].lower() != args.torch_sha256.lower()
        ):
            raise ValueError("Resolved Torch artifact differs from the selected wheel")
    except (KeyError, TypeError, ValueError, OSError) as error:
        parser.exit(3, f"Invalid wheel resolution: {error}\n")
    (args.output / "requirements.txt").write_text(
        "\n".join(requirements) + "\n", encoding="utf-8", newline="\n"
    )
    (args.output / "resolution.json").write_text(
        json.dumps(resolution, indent=2) + "\n", encoding="utf-8", newline="\n"
    )


def install_from_lock(
    parser: argparse.ArgumentParser, args: argparse.Namespace, cache_dir: Path
) -> None:
    """Phase 2: install exactly the validated hash lock into the staged target.

    pip runs with `--require-hashes --no-deps --no-index`, so it installs only
    the locked wheels and refuses any byte that differs from a locked SHA-256.
    """
    if any((args.output / name).exists() for name in ("installed-files.json", "pip-install.json")):
        parser.error("Install output must not contain a previous installation")
    if args.target.is_symlink() or (
        args.target.exists() and (not args.target.is_dir() or any(args.target.iterdir()))
    ):
        parser.error("Staged --target must be an empty directory and not a symlink")
    try:
        resolution = read_install_lock(args.output, args.version, args.build, args.extras)
    except (KeyError, TypeError, ValueError, OSError) as error:
        parser.exit(3, f"Invalid install lock: {error}\n")
    requirement_path = args.output / "requirements.txt"
    local_files = {}
    if args.wheel_dir:
        # Acquired wheels install from their verified local files under the
        # same locked SHA-256; the lock file itself keeps the official URLs.
        requirement_path = args.output / "requirements-local.txt"
        if requirement_path.exists():
            parser.error("Install output must not contain a previous local lock")
        try:
            local_files = acquired_wheel_files(resolution["artifacts"], args.wheel_dir)
        except (KeyError, TypeError, ValueError, OSError) as error:
            parser.exit(3, f"Invalid acquired wheels: {error}\n")
        requirement_path.write_text(
            "".join(
                f"{artifact['name']} @ {local_files[artifact['name']].as_uri()} "
                f"--hash=sha256:{artifact['sha256']}\n"
                if artifact["name"] in local_files
                else lock_line(artifact) + "\n"
                for artifact in resolution["artifacts"]
            ),
            encoding="utf-8",
            newline="\n",
        )
    args.target.mkdir(parents=True, exist_ok=True)
    report_path = args.output / "pip-install.json"
    completed = run_pip(
        args,
        [
            "--isolated",
            "install",
            "--cache-dir",
            str(cache_dir),
            "--target",
            str(args.target),
            "--report",
            str(report_path),
            "--ignore-installed",
            "--no-deps",
            "--require-hashes",
            "--only-binary=:all:",
            "--no-index",
            "--requirement",
            str(requirement_path),
        ],
    )
    if completed.returncode:
        if "do not match the hashes" in completed.stderr.lower():
            parser.exit(
                3,
                "Locked installation failed: a downloaded wheel does not match its SHA-256 "
                "in the hash lock, so nothing was installed\n",
            )
        code, message = resolution_failure(completed.stderr, args.version, args.build)
        # The lock is already resolved: only access can be inconclusive here.
        parser.exit(code if code == 75 else 3, f"Locked installation failed: {message}\n")
    try:
        report = json.loads(report_path.read_text(encoding="utf-8"))
        installed_artifacts_match_lock(report, resolution["artifacts"], local_files)
        manifest = installed_file_manifest(args.target, resolution["artifacts"])
    except (KeyError, TypeError, ValueError, OSError) as error:
        parser.exit(3, f"Invalid locked installation: {error}\n")
    (args.output / "installed-files.json").write_text(
        json.dumps(manifest, separators=(",", ":")) + "\n", encoding="utf-8", newline="\n"
    )


if __name__ == "__main__":
    if sys.argv[1:2] == ["--_pumas-pip-progress-worker"]:
        if len(sys.argv) < 3:
            raise SystemExit(2)
        raise SystemExit(run_pip_progress_worker(Path(sys.argv[2]), sys.argv[3:]))
    main()
