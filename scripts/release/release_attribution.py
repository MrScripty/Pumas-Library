"""Where the build-time release attribution lives (never committed).

generate-notices.py writes one collection per profile under OUTPUT_ROOT; the
packaging, archive and metadata scripts read it from here and refuse one that
was not generated from the current checkout. check-attribution.cjs mirrors this
location (and adds structural checks) for the Electron and Node steps.
"""

import hashlib
import json
from pathlib import Path

OUTPUT_ROOT = Path("build/release-attribution")
# "default" is the desktop/headless closure; "s3" adds the optional S3 reader
# and is the profile embedded in inference headless archives.
PROFILES = ("default", "s3")
NOTICES = "THIRD-PARTY-NOTICES.txt"
INVENTORY = "inventory.json"


def relative_directory(profile="default"):
    if profile not in PROFILES:
        raise ValueError(f"Unknown release attribution profile: {profile}")
    return OUTPUT_ROOT / profile


def directory(repository, profile="default"):
    return Path(repository) / relative_directory(profile)


def notices(repository, profile="default"):
    return directory(repository, profile) / NOTICES


def _digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def load_current(repository, profile="default"):
    """Return (inventory, notices path) for a collection generated from this checkout.

    The location is shared across versions and checkouts, so a leftover
    collection must not be shipped: refuse a missing collection, one generated
    for another release version, one whose recorded inputs changed, and changed
    notice text. Each refusal names the command that regenerates it.
    """
    repository = Path(repository)
    base = directory(repository, profile)
    command = "python3 scripts/release/generate-notices.py" + (
        "" if profile == "default" else f" --features {profile}"
    )
    if not (base / INVENTORY).is_file() or not (base / NOTICES).is_file():
        raise ValueError(f"Release attribution has not been generated in {base}; run {command}")
    inventory = json.loads((base / INVENTORY).read_text(encoding="utf-8"))
    version = json.loads((repository / "package.json").read_text(encoding="utf-8"))["version"]
    if inventory.get("release_version") != version:
        raise ValueError(
            f"Release attribution was generated for {inventory.get('release_version')}, "
            f"not {version}; run {command}"
        )
    inputs = inventory.get("input_sha256")
    if not isinstance(inputs, dict) or not inputs:
        raise ValueError(f"Release attribution records no inputs; run {command}")
    for name, expected in inputs.items():
        path = repository / name
        if not path.is_file() or _digest(path) != expected:
            raise ValueError(
                f"Stale release attribution: {name} changed since generation; run {command}"
            )
    if _digest(base / NOTICES) != inventory.get("notices_sha256"):
        raise ValueError(f"Release attribution text changed since generation; run {command}")
    return inventory, base / NOTICES
