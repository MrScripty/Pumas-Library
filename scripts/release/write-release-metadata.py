#!/usr/bin/env python3
"""Describe every final candidate artifact; never grant publication acceptance."""

import argparse
import datetime
import hashlib
import json
import os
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


def write_metadata(directory, build_id, source, repository=ROOT):
    directory, repository = Path(directory), Path(repository)
    version = json.loads((repository / "package.json").read_text())["version"]
    plan = json.loads((repository / "scripts/release/artifact-plan.json").read_text())
    artifacts = {
        entry["filename"].replace("{version}", version): entry for entry in plan["artifacts"]
    }
    metadata_names = release_metadata_filenames(plan, version)
    checksums_name = metadata_names["checksums"]
    # The existing checker has already collected the complete flat artifact set.
    # Reject missing/foreign files here too before emitting partial descriptions.
    present = {p.name for p in directory.iterdir() if p.name != checksums_name}
    if present != set(artifacts):
        raise ValueError("metadata requires the exact fresh artifact-plan inventory")
    for name in artifacts:
        path = directory / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
            raise ValueError("metadata requires regular nonempty final artifacts")
    # The attribution generated for this build from the same checkout; record
    # its digests in provenance instead of committing the generated files.
    inventories, notices = {}, []
    for profile in release_attribution.PROFILES:
        base = release_attribution.directory(repository, profile)
        inventory = json.loads((base / release_attribution.INVENTORY).read_text())
        if inventory.get("release_version") != version:
            raise ValueError("release attribution was generated for another version")
        for name, expected in inventory["input_sha256"].items():
            if digest(repository / name) != expected:
                raise ValueError("release attribution inputs changed")
        text = base / release_attribution.NOTICES
        if digest(text) != inventory["notices_sha256"]:
            raise ValueError("release attribution text changed")
        inventories[profile] = inventory
        notices.append(text.read_bytes())
    # No artifact bundles an inference runtime: Pumas downloads ONNX Runtime,
    # llama.cpp and Torch on request, so SBOMs list none and the collected
    # notices already describe them as downloaded, not bundled.
    created = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    subjects = []
    for filename, artifact in sorted(artifacts.items()):
        sha = digest(directory / filename)
        subjects.append({"name": filename, "digest": {"sha256": sha}})
        profile = "s3" if artifact.get("variant") == "headless-inference" else "default"
        packages = [
            {
                "name": "Pumas Library",
                "SPDXID": "SPDXRef-Pumas",
                "versionInfo": version,
                "downloadLocation": "NOASSERTION",
                "filesAnalyzed": False,
                "licenseDeclared": "MIT",
                "licenseConcluded": "NOASSERTION",
                "copyrightText": "NOASSERTION",
                "checksums": [{"algorithm": "SHA256", "checksumValue": sha}],
                "sourceInfo": f"Artifact {artifact['id']}; target {artifact['target']}; build {build_id}",
            }
        ]
        relationships = [
            {
                "spdxElementId": "SPDXRef-DOCUMENT",
                "relationshipType": "DESCRIBES",
                "relatedSpdxElement": "SPDXRef-Pumas",
            }
        ]
        for index, dependency in enumerate(inventories[profile]["packages"]):
            ident = f"SPDXRef-Dependency-{index}"
            packages.append(
                {
                    "SPDXID": ident,
                    "name": dependency["name"],
                    "versionInfo": dependency["version"],
                    "downloadLocation": dependency["source"],
                    "filesAnalyzed": False,
                    "licenseDeclared": "NOASSERTION",
                    "licenseConcluded": "NOASSERTION",
                    "copyrightText": "NOASSERTION",
                    "sourceInfo": dependency["scope"]
                    + "; declares "
                    + str(dependency["license_declared"]),
                }
            )
            relationships.append(
                {
                    "spdxElementId": "SPDXRef-Pumas",
                    "relationshipType": "OTHER",
                    "relatedSpdxElement": ident,
                    "comment": "Attribution input closure; includes build-only/other-target packages. Not runtime inclusion proof.",
                }
            )
        document = {
            "spdxVersion": "SPDX-2.3",
            "dataLicense": "CC0-1.0",
            "SPDXID": "SPDXRef-DOCUMENT",
            "name": filename,
            "documentNamespace": "https://pumas-library.local/spdx/" + sha,
            "creationInfo": {"created": created, "creators": ["Tool: pumas-release-metadata"]},
            "comment": "Artifact-level inventory bound to final bytes. Extracted files and native transitive components are not exhaustively analyzed. Unsigned candidate; maintainer inspection/license review remains required.",
            "packages": packages,
            "relationships": relationships,
        }
        with (directory / (filename + ".spdx.json")).open("x") as stream:
            stream.write(json.dumps(document, indent=2) + "\n")
    shutil.copyfile(repository / "LICENSE", directory / "LICENSE.txt")
    combined_notices = b"\n\n".join(notices)
    (directory / metadata_names["third-party-notices"]).write_bytes(combined_notices)
    provenance = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": subjects,
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://github.com/MrScripty/Pumas-Library/candidate-assembly/v1",
                "externalParameters": {"build_id": build_id, "version": version},
                "internalParameters": {
                    "unsigned": True,
                    "qualification": "unverified_candidate",
                    "assurance": "self-reported assembly; no SLSA level or model/license acceptance claimed",
                    "source_tree": source["tree"],
                    "artifact_plan_sha256": digest(
                        repository / "scripts/release/artifact-plan.json"
                    ),
                    "rust_lock_sha256": digest(repository / "rust/Cargo.lock"),
                    "pnpm_lock_sha256": digest(repository / "pnpm-lock.yaml"),
                    "attribution_input_profiles": {
                        profile: {
                            "input_sha256": inventory["input_sha256"],
                            "notices_sha256": inventory["notices_sha256"],
                        }
                        for profile, inventory in inventories.items()
                    },
                    "third_party_notices": {
                        "filename": metadata_names["third-party-notices"],
                        "sha256": hashlib.sha256(combined_notices).hexdigest(),
                    },
                },
                "resolvedDependencies": [
                    {
                        "uri": "git+https://github.com/MrScripty/Pumas-Library",
                        "digest": {"gitCommit": source["head"]},
                    }
                ],
            },
            "runDetails": {"builder": {"id": source["builder"]}},
        },
    }
    (directory / metadata_names["release-provenance"]).write_text(json.dumps(provenance) + "\n")
    final = sorted(p for p in directory.iterdir() if p.name != checksums_name)
    if any(p.is_symlink() or not p.is_file() for p in final):
        raise ValueError("final metadata inventory must contain regular files only")
    (directory / checksums_name).write_text(
        "".join(f"{digest(path)}  {path.name}\n" for path in final)
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--build-id", required=True)
    args = parser.parse_args()

    def git(*arguments):
        return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()

    if git("status", "--porcelain", "--untracked-files=no"):
        raise ValueError("candidate metadata requires unchanged tracked source inputs")
    source = {
        "head": git("rev-parse", "HEAD"),
        "tree": git("rev-parse", "HEAD^{tree}"),
        "builder": "https://github.com/"
        + os.environ.get("GITHUB_WORKFLOW_REF", "MrScripty/Pumas-Library/local-candidate-assembly"),
    }
    write_metadata(args.directory, args.build_id, source)


if __name__ == "__main__":
    main()
