"""Build/verify unreleased inference headless candidates from explicit local inputs.

Checksums bind bytes, not authenticity. The caller supplies trusted record hashes.
Archives bundle no inference runtime: Pumas installs ONNX Runtime, llama.cpp and
Torch through its version manager. Compatibility smoke is not runtime loading or
real inference acceptance. No command builds Cargo, fetches a runtime/model, or
publishes a release.
"""

import argparse
import copy
import gzip
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from contextlib import ExitStack
from pathlib import Path

import headless_discovery as discovery

ROOT = Path(__file__).resolve().parents[2]
PLAN = json.loads(
    (Path(__file__).with_name("headless-inference-plan.json")).read_text(encoding="utf-8")
)
TARGETS = {target["id"]: target for target in PLAN["targets"]}
HEX64 = re.compile(r"[a-f0-9]{64}\Z")
HEX40 = re.compile(r"[a-f0-9]{40}\Z")
# Any release version; equality with the source package is checked separately.
VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-[A-Za-z0-9.-]+)?\Z")
IDENTITY_KEYS = {
    "version",
    "source_commit",
    "source_tree",
    "build_id",
    "schema_sha256",
    "inference_enabled",
    "features",
    "build_info",
    "core_build_info",
}
MAX_MANIFEST = 1024 * 1024
MAX_PACKAGE = 4 * 1024 * 1024 * 1024
BUILD_KEYS = {
    "version",
    "target",
    "host",
    "profile",
    "features",
    "source",
    "build_id",
    "inference_enabled",
    "binary_sha256",
    "command",
    "rustc",
}
# Schema 2 dropped the schema-1 `runtime` record: archives package no runtime.
MANIFEST_SCHEMA_VERSION = 2
MANIFEST_KEYS = {
    "schema_version",
    "variant",
    "qualification",
    "version",
    "target",
    "build",
    "compatibility",
    "files",
}
PAYLOAD_NAMES = (
    "LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "protocol-schema.json",
    "build-record.json",
)
IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.+-]{0,127}\Z")
RUSTC_VERSION = re.compile(
    r"rustc [0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.]+)? "
    r"\([a-f0-9]{7,40} [0-9]{4}-[0-9]{2}-[0-9]{2}\)\Z"
)


def archive_filename(version, target):
    """Return the release archive name the plan declares for one target."""
    return (
        PLAN["filename"]
        .replace("{version}", version)
        .replace("{platform}", target["platform"])
        .replace("{format}", target["format"])
    )


def require(condition, message):
    if not condition:
        raise ValueError(message)


def exact_fields(value, fields, label):
    require(type(value) is dict and set(value) == fields, f"unexpected or missing {label} fields")


def matches(value, pattern, limit):
    return isinstance(value, str) and len(value) <= limit and pattern.fullmatch(value) is not None


def production_build_commands(target):
    """Closed argv forms; neither environment assignments nor arbitrary flags are metadata."""
    commands = []
    for manifest in (["--manifest-path", "rust/Cargo.toml"], []):
        for features in ("s3,inference-plugins", "inference-plugins,s3"):
            commands.append(
                [
                    "cargo",
                    "build",
                    "--locked",
                    "--offline",
                    *manifest,
                    "-p",
                    "pumas-rpc",
                    "--release",
                    "--no-default-features",
                    "--features",
                    features,
                    "--target",
                    target,
                ]
            )
    for features in ("s3,inference-plugins", "inference-plugins,s3"):
        commands.append(
            [
                "cargo",
                "build",
                "--locked",
                "--offline",
                "--manifest-path",
                "rust/Cargo.toml",
                "-p",
                "pumas-rpc",
                "--bin",
                "pumas-rpc",
                "--no-default-features",
                "--features",
                features,
                "--target",
                target,
                "--release",
                "--message-format=json-render-diagnostics",
            ]
        )
    return commands


def validate_file_item(item):
    exact_fields(item, {"sha256", "bytes"}, "file item")
    require(
        matches(item["sha256"], HEX64, 64)
        and type(item["bytes"]) is int
        and 0 < item["bytes"] <= MAX_PACKAGE,
        "invalid member hash/size",
    )


def validate_build_record(build, target, expected):
    exact_fields(build, BUILD_KEYS, "build record")
    exact_fields(build["source"], {"head", "tree"}, "build source")
    require(
        build["target"] == target["rust_target"]
        and build["host"] == target["rust_target"]
        and build["profile"] == "release",
        "native production target/profile required",
    )
    require(
        build["features"] == expected["features"]
        and build["source"] == {"head": expected["source_commit"], "tree": expected["source_tree"]}
        and build["build_id"] == expected["build_id"],
        "build/cohort identity mismatch",
    )
    require(
        build["version"] == expected["version"] and build["inference_enabled"] is True,
        "compiled version/features mismatch",
    )
    require(matches(build["binary_sha256"], HEX64, 64), "binary build hash required")
    require(
        type(build["command"]) is list
        and build["command"] in production_build_commands(target["rust_target"]),
        "reviewed offline locked production command required",
    )
    require(matches(build["rustc"], RUSTC_VERSION, 160), "bounded rustc version required")


def sha256(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checksum_inventory(directory, names):
    """`SHA256SUMS` bytes for `names` in `directory`.

    Names are ordered as code points and lines end in LF on every host:
    Windows paths sort case-insensitively and text mode writes CRLF, which
    made a Windows-built inventory disagree with its own verification.
    """
    return "".join(f"{sha256(directory / name)}  {name}\n" for name in sorted(names)).encode(
        "utf-8"
    )


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate JSON key: {key}")
        result[key] = value
    return result


def decode(data):
    require(len(data) <= MAX_MANIFEST, "metadata exceeds bounded size")
    return decode_json(data)


def decode_json(data):
    def reject_constant(value):
        raise ValueError(f"nonfinite JSON number: {value}")

    return json.loads(data, object_pairs_hook=unique_object, parse_constant=reject_constant)


def decode_schema(data, expected_sha256):
    """Decode the protocol schema the compatibility contract pins by digest.

    The schema is not small metadata: it describes every RPC and grows with
    the contract, so `MAX_MANIFEST` does not bound it. The contract's digest
    does, within the package bound every payload member already shares.
    """
    require(HEX64.fullmatch(expected_sha256 or ""), "trusted schema hash is required")
    require(len(data) <= MAX_PACKAGE, "schema exceeds bounded package size")
    require(hashlib.sha256(data).hexdigest() == expected_sha256, "schema/cohort mismatch")
    return decode_json(data)


def schema_bytes(path, expected_sha256, declared_size=None):
    """Read the protocol schema at `path`, pinned by the contract's digest.

    One descriptor is opened without following links and must be a regular
    file. It is hashed as it streams, before any of it is held, so a file that
    does not match is refused without being read into memory. A caller that
    knows the authenticated size passes it, and the read stops there.
    """
    require(HEX64.fullmatch(expected_sha256 or ""), "trusted schema hash is required")
    limit = MAX_PACKAGE if declared_size is None else declared_size
    # O_NONBLOCK keeps a FIFO from blocking the open; S_ISREG then refuses it.
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
    flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    descriptor = os.open(Path(path), flags)
    with os.fdopen(descriptor, "rb") as stream:
        require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), "schema must be a regular file")
        digest, size = hashlib.sha256(), 0
        while chunk := stream.read(min(65536, limit - size + 1)):
            size += len(chunk)
            require(size <= limit, "schema exceeds bounded package size")
            digest.update(chunk)
        require(declared_size is None or size == declared_size, "declared size mismatch")
        require(digest.hexdigest() == expected_sha256, "schema/cohort mismatch")
        stream.seek(0)
        data = stream.read(size + 1)
    require(len(data) == size, "schema changed while it was read")
    decode_schema(data, expected_sha256)
    return data


def metadata_bytes(path):
    with Path(path).open("rb") as stream:
        data = stream.read(MAX_MANIFEST + 1)
    require(len(data) <= MAX_MANIFEST, "metadata exceeds bounded size")
    return data


def canonical(data):
    return (
        json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False) + "\n"
    ).encode()


def flat_name(name):
    require(
        isinstance(name, str) and 0 < len(name) <= 100 and name == name.strip(),
        "invalid member name",
    )
    require(
        not any(char in name for char in "/\\:\0\r\n") and not name.endswith("."),
        "unsafe member name",
    )
    require(name not in {".", ".."}, "unsafe member name")
    require(re.fullmatch(r"[A-Za-z0-9_.-]+", name), "nonportable member name")
    require(
        name.split(".")[0].upper()
        not in {
            "CON",
            "PRN",
            "AUX",
            "NUL",
            *(f"COM{i}" for i in range(1, 10)),
            *(f"LPT{i}" for i in range(1, 10)),
        },
        "reserved member name",
    )
    return name


def read_pinned_json(path, expected_sha256):
    """Read public metadata pinned by byte digest, not confidential or authenticated data."""
    path = Path(path)
    require(not path.is_symlink() and path.is_file(), "metadata must be a regular file")
    require(HEX64.fullmatch(expected_sha256 or ""), "trusted metadata hash is required")
    data = metadata_bytes(path)
    require(hashlib.sha256(data).hexdigest() == expected_sha256, "trusted metadata hash mismatch")
    return decode(data)


def validate_contract(contract):
    exact_fields(contract, {"schema_version", "expected"}, "compatibility contract")
    require(
        type(contract.get("schema_version")) is int and contract["schema_version"] == 2,
        "unsupported compatibility contract",
    )
    expected = contract.get("expected", {})
    exact_fields(expected, IDENTITY_KEYS, "compatibility identity")
    require(matches(expected["version"], VERSION, 96), "candidate version required")
    require(
        matches(expected["source_commit"], HEX40, 40)
        and matches(expected["source_tree"], HEX40, 40),
        "immutable source identity required",
    )
    require(matches(expected["build_id"], IDENTIFIER, 128), "bounded build identity required")
    require(matches(expected["schema_sha256"], HEX64, 64), "schema digest required")
    require(expected["inference_enabled"] is True, "inference-disabled distribution refused")
    for name in ("features",):
        value = expected[name]
        require(
            isinstance(value, list)
            and 0 < len(value) <= 32
            and all(matches(item, IDENTIFIER, 128) for item in value),
            f"{name} required",
        )
        require(len(value) == len(set(value)), f"duplicate {name}")
    require(
        set(PLAN["rpc_features_required"]) == set(expected["features"]),
        "S3 and inference features required",
    )
    discovery.validate_pins(expected)
    return expected


def check_manifest(manifest):
    require(
        type(manifest) is dict
        and type(manifest.get("schema_version")) is int
        and manifest["schema_version"] == MANIFEST_SCHEMA_VERSION
        and manifest.get("variant") == "headless-inference",
        f"headless-inference manifest schema {MANIFEST_SCHEMA_VERSION} required; "
        "schema 1 archives packaged ONNX Runtime and are not accepted",
    )
    exact_fields(manifest, MANIFEST_KEYS, "manifest")
    require(
        manifest.get("qualification") == "unverified_candidate",
        "package metadata cannot grant qualification",
    )
    target = TARGETS.get(manifest.get("target"))
    require(target is not None, "unknown target")
    expected = validate_contract(manifest["compatibility"])
    require(manifest["version"] == expected["version"], "package version mismatch")
    build = manifest["build"]
    validate_build_record(build, target, expected)
    discovery.validate_pins(expected, target["rust_target"])
    files = manifest["files"]
    require(
        isinstance(files, dict) and set(files) == {target["binary"], *PAYLOAD_NAMES},
        "archive payload must be exactly the RPC, license, notices, schema and build record; "
        "runtimes are installed by Pumas, never packaged",
    )
    require(len({name.casefold() for name in files}) == len(files), "case-colliding inventory")
    for name, item in files.items():
        flat_name(name)
        require(name not in {"manifest.json", "SHA256SUMS"}, "reserved inventory member")
        validate_file_item(item)
    require(
        sum(item["bytes"] for item in files.values()) <= MAX_PACKAGE, "package exceeds bounded size"
    )
    require(
        files[target["binary"]]["sha256"] == build["binary_sha256"], "binary/build binding mismatch"
    )
    require(
        files["protocol-schema.json"]["sha256"] == expected["schema_sha256"],
        "schema/cohort mismatch",
    )
    return target


def admitted_metadata(build, contract, target):
    """Detach the declared public fields before staging; never export input objects.

    Validation rejects undeclared fields rather than silently dropping them. A
    pinned digest establishes byte identity, not whether an identifier is public:
    the caller must review the public build/compatibility records before
    supplying their pins. Preserve admitted identity and actual command spelling.
    """
    expected = validate_contract(contract)
    validate_build_record(build, target, expected)
    discovery.validate_pins(expected, target["rust_target"])
    public_build = {
        "version": build["version"],
        "target": target["rust_target"],
        "host": target["rust_target"],
        "profile": "release",
        "features": list(build["features"]),
        "source": {"head": build["source"]["head"], "tree": build["source"]["tree"]},
        "build_id": build["build_id"],
        "inference_enabled": True,
        "binary_sha256": build["binary_sha256"],
        "command": next(
            argv
            for argv in production_build_commands(target["rust_target"])
            if argv == build["command"]
        ),
        "rustc": build["rustc"],
    }
    public_contract = copy.deepcopy(contract)
    # Validate the detached snapshot too; caller-owned containers are no longer
    # consulted while copying payloads or serializing either metadata member.
    expected = validate_contract(public_contract)
    validate_build_record(public_build, target, expected)
    return public_build, public_contract


def assemble(inputs, build_record, contract, schema, output):
    """Records must already have been checked against caller-trusted digests."""
    output = Path(output)
    require(not output.exists(), "refusing to overwrite archive")
    require(
        not output.with_name(output.name + ".sha256").exists(),
        "refusing to overwrite archive checksum",
    )
    require(
        not output.resolve().is_relative_to(ROOT),
        "generated archives must stay outside the source checkout",
    )
    decode_schema(schema, validate_contract(contract)["schema_sha256"])
    exact_fields(build_record, BUILD_KEYS, "build record")
    target = next(
        (item for item in TARGETS.values() if item["rust_target"] == build_record["target"]), None
    )
    require(target is not None, "unsupported build target")
    build_record, contract = admitted_metadata(build_record, contract, target)
    expected = contract["expected"]
    manifest = {
        "schema_version": MANIFEST_SCHEMA_VERSION,
        "variant": "headless-inference",
        "qualification": "unverified_candidate",
        "version": expected["version"],
        "target": target["id"],
        "build": build_record,
        "compatibility": contract,
        "files": {},
    }
    require(
        output.name == archive_filename(expected["version"], target),
        "archive filename/target mismatch",
    )
    with tempfile.TemporaryDirectory(prefix="pumas-inference-stage-") as temporary:
        stage = Path(temporary)
        names = set()
        for name, source in inputs.items():
            flat_name(name)
            require(
                name.casefold()
                not in {"manifest.json", "sha256sums", "build-record.json", "protocol-schema.json"},
                "reserved staging member",
            )
            require(name.casefold() not in names, "duplicate staging member")
            names.add(name.casefold())
            source = Path(source)
            require(
                not source.is_symlink() and source.is_file() and source.stat().st_size > 0,
                "only explicit nonempty regular inputs accepted",
            )
            shutil.copyfile(source, stage / name)
        (stage / "build-record.json").write_bytes(canonical(build_record))
        (stage / "protocol-schema.json").write_bytes(schema)
        for member in stage.iterdir():
            manifest["files"][member.name] = {
                "sha256": sha256(member),
                "bytes": member.stat().st_size,
            }
        check_manifest(manifest)
        (stage / target["binary"]).chmod(0o755)
        (stage / "manifest.json").write_bytes(canonical(manifest))
        (stage / "SHA256SUMS").write_bytes(
            checksum_inventory(stage, [member.name for member in stage.iterdir()])
        )
        output.parent.mkdir(parents=True, exist_ok=True)
        temporary_output = output.with_name(output.name + ".partial")
        require(not temporary_output.exists(), "partial output already exists")
        owned_partial = False
        try:
            if target["format"] == "zip":
                with zipfile.ZipFile(temporary_output, "x", zipfile.ZIP_DEFLATED) as archive:
                    owned_partial = True
                    for member in sorted(stage.iterdir()):
                        archive.write(member, member.name)
            else:
                with tarfile.open(temporary_output, "x:gz", format=tarfile.USTAR_FORMAT) as archive:
                    owned_partial = True
                    for member in sorted(stage.iterdir()):
                        archive.add(member, arcname=member.name, recursive=False)
            # Hard link refuses a racing destination; publication is local only.
            os.link(temporary_output, output)
        finally:
            if owned_partial:
                temporary_output.unlink(missing_ok=True)
    digest = sha256(output)
    with output.with_name(output.name + ".sha256").open("x", encoding="utf-8") as stream:
        stream.write(f"{digest}  {output.name}\n")
    return manifest, digest


def preflight_tar(source):
    """Reject extension headers before tarfile can allocate their bodies."""
    source.seek(0)
    total, count = 0, 0
    with gzip.GzipFile(fileobj=source) as stream:
        while True:
            header = stream.read(512)
            require(len(header) == 512, "truncated tar header")
            if header == b"\0" * 512:
                trailer = stream.read(MAX_MANIFEST + 1)
                require(
                    len(trailer) <= MAX_MANIFEST and not trailer.strip(b"\0"), "invalid tar trailer"
                )
                break
            member = tarfile.TarInfo.frombuf(header, "utf-8", "strict")
            require(member.isfile() and not member.issparse(), "nonregular tar header")
            flat_name(member.name)
            count += 1
            total += member.size
            require(count <= 130, "bounded archive member count required")
            require(
                0 <= member.size <= MAX_PACKAGE and total <= MAX_PACKAGE + 2 * MAX_MANIFEST,
                "archive payload exceeds bounded size",
            )
            # The schema is bounded by its declared size and the contract's digest.
            if member.name in {"manifest.json", "SHA256SUMS", "build-record.json"}:
                require(member.size <= MAX_MANIFEST, "metadata exceeds bounded size")
            remaining = (member.size + 511) // 512 * 512
            while remaining:
                chunk = stream.read(min(65536, remaining))
                require(chunk, "truncated tar payload")
                remaining -= len(chunk)
    source.seek(0)


def extract_verified(archive_path, expected_sha256, destination):
    archive_path, destination = Path(archive_path), Path(destination)
    require(
        not archive_path.is_symlink()
        and archive_path.is_file()
        and archive_path.stat().st_size <= MAX_PACKAGE,
        "bounded regular archive required",
    )
    require(not destination.exists(), "extraction requires a fresh destination")
    with ExitStack() as resources:
        source_archive = resources.enter_context(tempfile.TemporaryFile())
        # Hash and parse the same private snapshot, including against in-place writes.
        with archive_path.open("rb") as supplied:
            copied = 0
            while chunk := supplied.read(65536):
                copied += len(chunk)
                require(copied <= MAX_PACKAGE, "bounded regular archive required")
                source_archive.write(chunk)
        source_archive.seek(0)
        require(
            HEX64.fullmatch(expected_sha256 or "")
            and hashlib.file_digest(source_archive, "sha256").hexdigest() == expected_sha256,
            "consumer archive SHA256 mismatch",
        )
        source_archive.seek(0)
        if not archive_path.name.endswith(".zip"):
            preflight_tar(source_archive)
        if archive_path.name.endswith(".zip"):
            archive = resources.enter_context(zipfile.ZipFile(source_archive))
        else:
            archive = resources.enter_context(tarfile.open(fileobj=source_archive, mode="r:gz"))
        members = archive.infolist() if isinstance(archive, zipfile.ZipFile) else archive
        entries = {}
        declared_total = 0
        for member in members:
            require(len(entries) < 130, "bounded archive member count required")
            name = member.filename if isinstance(archive, zipfile.ZipFile) else member.name
            flat_name(name)
            require(
                name.casefold() not in {key.casefold() for key in entries},
                "duplicate/colliding archive member",
            )
            if isinstance(archive, zipfile.ZipFile):
                mode = (member.external_attr >> 16) & 0o170000
                require(
                    not member.is_dir() and mode in (0, 0o100000) and not member.flag_bits & 1,
                    "nonregular/encrypted archive member",
                )
                size = member.file_size
            else:
                require(member.isfile() and not member.issparse(), "nonregular archive member")
                size = member.size
            declared_total += size
            require(
                0 <= size <= MAX_PACKAGE and declared_total <= MAX_PACKAGE + 2 * MAX_MANIFEST,
                "archive payload exceeds bounded size",
            )
            # The schema is bounded by its declared size and the contract's digest.
            if name in {"manifest.json", "SHA256SUMS", "build-record.json"}:
                require(size <= MAX_MANIFEST, "metadata exceeds bounded size")
            entries[name] = (member, size)
        require(
            "manifest.json" in entries and entries["manifest.json"][1] <= MAX_MANIFEST,
            "bounded manifest required",
        )

        def read(name):
            member = entries[name][0]
            return (
                archive.open(member)
                if isinstance(archive, zipfile.ZipFile)
                else archive.extractfile(member)
            )

        with read("manifest.json") as stream:
            manifest = decode(stream.read(MAX_MANIFEST + 1))
        target = check_manifest(manifest)
        require(
            set(entries) == {*manifest["files"], "manifest.json", "SHA256SUMS"},
            "archive inventory mismatch",
        )
        require(entries["SHA256SUMS"][1] <= MAX_MANIFEST, "checksum inventory too large")
        destination.mkdir(parents=True)
        try:
            for name, (_, size) in entries.items():
                limit = (
                    MAX_MANIFEST
                    if name in ("manifest.json", "SHA256SUMS")
                    else manifest["files"][name]["bytes"]
                )
                require(
                    size == limit if name in manifest["files"] else size <= limit,
                    "declared size mismatch",
                )
                with read(name) as source, (destination / name).open("xb") as sink:
                    remaining = limit
                    while chunk := source.read(min(65536, remaining + 1)):
                        require(len(chunk) <= remaining, "member exceeds bounded size")
                        sink.write(chunk)
                        remaining -= len(chunk)
                if name in manifest["files"]:
                    require(
                        sha256(destination / name) == manifest["files"][name]["sha256"],
                        "payload hash mismatch",
                    )
            require(
                (destination / "SHA256SUMS").read_bytes()
                == checksum_inventory(
                    destination, [name for name in entries if name != "SHA256SUMS"]
                ),
                "inner checksum inventory mismatch",
            )
            require(
                canonical(decode(metadata_bytes(destination / "build-record.json")))
                == canonical(manifest["build"]),
                "embedded build record mismatch",
            )
            # Read back no further than its declared size, against its digest.
            schema_bytes(
                destination / "protocol-schema.json",
                manifest["compatibility"]["expected"]["schema_sha256"],
                manifest["files"]["protocol-schema.json"]["bytes"],
            )
            (destination / target["binary"]).chmod(0o755)
        except Exception:
            shutil.rmtree(destination)
            raise
        return manifest


def smoke(destination, manifest, expected_contract, timeout=45):
    """Start exact extracted bytes on the same native host; never load a model."""
    target = check_manifest(manifest)
    require(
        canonical(manifest["compatibility"]) == canonical(expected_contract),
        "consumer compatibility contract differs",
    )
    require(
        platform.system().lower() == target["host"]
        and platform.machine().lower()
        in ({"arm64", "aarch64"} if target["machine"] == "arm64" else {"x86_64", "amd64"}),
        "native target unavailable on this host",
    )
    destination = Path(destination).resolve()
    for name, item in manifest["files"].items():
        require(
            sha256(destination / name) == item["sha256"], "extracted input changed before startup"
        )
    environment = clean_environment()
    with tempfile.TemporaryDirectory(prefix="pumas-consumer-root-") as temporary:
        root = Path(temporary)
        environment.update(
            {
                "XDG_CONFIG_HOME": str(root / "config"),
                "XDG_DATA_HOME": str(root / "data"),
                "XDG_CACHE_HOME": str(root / "cache"),
                "XDG_STATE_HOME": str(root / "state"),
                "APPDATA": str(root / "config"),
                "LOCALAPPDATA": str(root / "data"),
                "PUMAS_REGISTRY_DB_PATH": str(root / "registry.db"),
            }
        )
        environment["PUMAS_VOLUME_ROOTS"] = ""  # looks at, and marks, no real drive
        # The backend reads saved tokens from the OS keychain at startup: never
        # the caller's Secret Service (ADR 0016).
        if sys.platform.startswith("linux"):
            environment["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/pumas-harness-bus"
        # On macOS the config directory follows HOME, not XDG_CONFIG_HOME.
        if sys.platform == "darwin":
            environment["HOME"] = str(root / "home")
        log_path = root / "rpc.log"
        with log_path.open("wb") as log:
            process = subprocess.Popen(
                [str(destination / target["binary"]), "--launcher-root", str(root), "--port", "0"],
                cwd=root,
                env=environment,
                stdout=log,
                stderr=subprocess.STDOUT,
                creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0,
            )
            try:
                deadline = time.monotonic() + timeout
                while time.monotonic() < deadline:
                    require(process.poll() is None, "extracted process exited before readiness")
                    match = re.search(
                        r"^RPC_PORT=([0-9]{1,5})$",
                        metadata_bytes(log_path).decode(errors="replace"),
                        re.MULTILINE,
                    )
                    if match:
                        port = int(match[1])
                        require(0 < port < 65536, "invalid announced port")
                        break
                    time.sleep(0.05)
                else:
                    raise ValueError("extracted process did not announce readiness")
                description = discovery.verify_owner(
                    destination / target["binary"],
                    root,
                    environment,
                    expected_contract["expected"],
                    timeout=min(timeout, 10),
                    expected_endpoint=f"http://127.0.0.1:{port}",
                )
                result = {
                    "target": target["id"],
                    "archive_payload_start": "passed",
                    "access": "owned",
                    "observation": "point_in_time",
                    "service_generation": description["service_generation"],
                    "compatibility": "passed",
                    "runtime_loading": "unqualified",
                    "real_inference": "unqualified",
                }
            finally:
                if process.poll() is None:
                    try:
                        process.send_signal(
                            signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT
                        )
                        process.wait(timeout=10)
                    except (OSError, subprocess.TimeoutExpired):
                        process.kill()
                        process.wait(timeout=10)
                        raise ValueError("extracted process required forced shutdown")
            require(process.returncode == 0, "extracted process did not stop cleanly")
            return result


def clean_environment():
    return {
        name: value
        for name, value in os.environ.items()
        if not name.startswith(("ORT_", "PUMAS_", "PYTHON", "LD_", "DYLD_"))
    }


def attach(destination, manifest, expected_contract, root, registry, timeout=10):
    """Borrow an existing selected owner. Refusal never authorizes startup or stop."""
    target = check_manifest(manifest)
    require(
        canonical(manifest["compatibility"]) == canonical(expected_contract),
        "consumer compatibility contract differs",
    )
    require(
        platform.system().lower() == target["host"]
        and platform.machine().lower()
        in ({"arm64", "aarch64"} if target["machine"] == "arm64" else {"x86_64", "amd64"}),
        "native target unavailable on this host",
    )
    destination, root, registry = (
        Path(item).resolve(strict=True) for item in (destination, root, registry)
    )
    require(root.is_dir() and registry.is_file(), "existing root and registry required")
    for name, item in manifest["files"].items():
        require(
            sha256(destination / name) == item["sha256"], "extracted input changed before attach"
        )
    environment = clean_environment()
    environment["PUMAS_REGISTRY_DB_PATH"] = str(registry)
    description = discovery.verify_owner(
        destination / target["binary"], root, environment, expected_contract["expected"], timeout
    )
    return {
        "target": target["id"],
        "access": "borrowed",
        "compatibility": "passed",
        "observation": "point_in_time",
        "service_generation": description["service_generation"],
        "runtime_loading": "unqualified",
        "real_inference": "unqualified",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("assemble")
    for name in ("inputs", "build-record", "contract", "schema", "output"):
        build.add_argument("--" + name, type=Path, required=True)
    for name in ("build-record-sha256", "contract-sha256"):
        build.add_argument("--" + name, required=True)
    verify = commands.add_parser("verify")
    verify.add_argument("--archive", type=Path, required=True)
    verify.add_argument("--sha256", required=True)
    verify.add_argument("--destination", type=Path, required=True)
    verify.add_argument("--contract", type=Path, required=True)
    verify.add_argument("--contract-sha256", required=True)
    mode = verify.add_mutually_exclusive_group()
    mode.add_argument("--start", action="store_true")
    mode.add_argument("--attach-root", type=Path)
    verify.add_argument("--registry-db", type=Path)
    args = parser.parse_args()
    if args.command == "verify" and bool(args.attach_root) != bool(args.registry_db):
        parser.error("--attach-root and --registry-db are required together")
    contract = read_pinned_json(args.contract, args.contract_sha256)
    validate_contract(contract)
    if args.command == "assemble":
        build_record = read_pinned_json(args.build_record, args.build_record_sha256)
        inputs = decode(metadata_bytes(args.inputs))
        schema = schema_bytes(args.schema, contract["expected"]["schema_sha256"])
        manifest, digest = assemble(inputs, build_record, contract, schema, args.output)
        print(json.dumps({"archive_sha256": digest, "qualification": manifest["qualification"]}))
    else:
        manifest = extract_verified(args.archive, args.sha256, args.destination)
        require(
            canonical(manifest["compatibility"]) == canonical(contract),
            "consumer compatibility contract differs",
        )
        print(
            json.dumps(
                smoke(args.destination, manifest, contract)
                if args.start
                else attach(
                    args.destination, manifest, contract, args.attach_root, args.registry_db
                )
                if args.attach_root
                else {"integrity": "passed", "real_inference": "unqualified"}
            )
        )


if __name__ == "__main__":
    main()
