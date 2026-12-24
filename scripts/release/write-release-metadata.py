#!/usr/bin/env python3
"""Add the license, notices and checksums to a complete candidate; never grant publication acceptance."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

import release_attribution

ROOT = Path(__file__).resolve().parents[2]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def release_metadata_filenames(plan, version):
    """Map each required release-metadata id to its plan-declared filename."""
    return {
        entry["id"]: entry["filename"].replace("{version}", version)
        for entry in plan["release_metadata"]["required"]
    }


def write_metadata(directory, repository=ROOT):
    directory, repository = Path(directory), Path(repository)
    version = json.loads((repository / "package.json").read_text(encoding="utf-8"))["version"]
    plan = json.loads(
        (repository / "scripts/release/artifact-plan.json").read_text(encoding="utf-8")
    )
    artifacts = {
        entry["filename"].replace("{version}", version): entry for entry in plan["artifacts"]
    }
    metadata_names = release_metadata_filenames(plan, version)
    checksums_name = metadata_names["checksums"]
    # The existing checker has already collected the complete flat artifact set.
    # Reject missing/foreign files here too before writing partial metadata.
    present = {p.name for p in directory.iterdir() if p.name != checksums_name}
    if present != set(artifacts):
        raise ValueError("metadata requires the exact fresh artifact-plan inventory")
    for name in artifacts:
        path = directory / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
            raise ValueError("metadata requires regular nonempty final artifacts")
    # The attribution generated for this build from the same checkout; the
    # generated files are attached, never committed.
    notices = []
    for profile in release_attribution.PROFILES:
        _, text = release_attribution.load_current(repository, profile)
        notices.append(text.read_bytes())
    # No artifact bundles an inference runtime: Pumas downloads ONNX Runtime,
    # llama.cpp and Torch on request, so the collected notices describe them
    # as downloaded, not bundled.
    shutil.copyfile(repository / "LICENSE", directory / metadata_names["project-license"])
    (directory / metadata_names["third-party-notices"]).write_bytes(b"\n\n".join(notices))
    final = sorted(p for p in directory.iterdir() if p.name != checksums_name)
    if any(p.is_symlink() or not p.is_file() for p in final):
        raise ValueError("final metadata inventory must contain regular files only")
    (directory / checksums_name).write_text(
        "".join(f"{digest(path)}  {path.name}\n" for path in final), encoding="utf-8"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()

    def git(*arguments):
        return subprocess.check_output(
            ["git", *arguments], cwd=ROOT, text=True, encoding="utf-8"
        ).strip()

    if git("status", "--porcelain", "--untracked-files=no"):
        raise ValueError("candidate metadata requires unchanged tracked source inputs")
    write_metadata(args.directory)


if __name__ == "__main__":
    main()
