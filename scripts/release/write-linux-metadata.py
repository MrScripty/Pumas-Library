#!/usr/bin/env python3
"""Write per-installer SPDX inventories, notices and checksums for the full Linux installers."""

import argparse
import datetime
import hashlib
import json
from pathlib import Path
import shutil

import release_attribution

ROOT = Path(__file__).resolve().parents[2]


def hash_file(path, algorithm="sha256"):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, algorithm).hexdigest()


def write_metadata(directory, extracted):
    version = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
    inventory, notices = release_attribution.load_current(ROOT)
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    for filename, tree in (
        (
            f"PumasLibrary_{version}_Portable_Linux_x86_64.AppImage",
            extracted / "appimage/squashfs-root",
        ),
        (f"PumasLibrary_{version}_Setup_Linux_x86_64.deb", extracted / "deb/opt/Pumas Library"),
    ):
        artifact = directory / filename
        if hash_file(tree / "resources/THIRD-PARTY-NOTICES.txt") != hash_file(notices):
            raise ValueError(f"Installer attribution mismatch: {filename}")
        artifact_hash = hash_file(artifact)
        files = []
        for path in sorted(tree.rglob("*")):
            if not path.is_file() or path.is_symlink():
                continue
            files.append(
                {
                    "fileName": "./" + path.relative_to(tree).as_posix(),
                    "SPDXID": f"SPDXRef-File-{len(files)}",
                    "checksums": [
                        {"algorithm": "SHA1", "checksumValue": hash_file(path, "sha1")},
                        {"algorithm": "SHA256", "checksumValue": hash_file(path)},
                    ],
                    "licenseConcluded": "NOASSERTION",
                    "licenseInfoInFiles": ["NOASSERTION"],
                    "copyrightText": "NOASSERTION",
                }
            )
        package = {
            "name": "Pumas Library",
            "SPDXID": "SPDXRef-Pumas",
            "versionInfo": version,
            "downloadLocation": "NOASSERTION",
            "filesAnalyzed": True,
            "packageVerificationCode": {
                "packageVerificationCodeValue": hashlib.sha1(
                    "".join(sorted(f["checksums"][0]["checksumValue"] for f in files)).encode()
                ).hexdigest()
            },
            "licenseConcluded": "NOASSERTION",
            "licenseDeclared": "MIT",
            "licenseInfoFromFiles": ["NOASSERTION"],
            "copyrightText": "NOASSERTION",
            "checksums": [{"algorithm": "SHA256", "checksumValue": artifact_hash}],
            "sourceInfo": "Exact extracted application file inventory. Symlinks are excluded from file checksums.",
        }
        relationships = [
            {
                "spdxElementId": "SPDXRef-DOCUMENT",
                "relationshipType": "DESCRIBES",
                "relatedSpdxElement": "SPDXRef-Pumas",
            }
        ]
        relationships += [
            {
                "spdxElementId": "SPDXRef-Pumas",
                "relationshipType": "CONTAINS",
                "relatedSpdxElement": f["SPDXID"],
            }
            for f in files
        ]
        packages = [package]
        for index, dep in enumerate(inventory["packages"]):
            ident = f"SPDXRef-Dependency-{index}"
            packages.append(
                {
                    "name": dep["name"],
                    "SPDXID": ident,
                    "versionInfo": dep["version"],
                    "downloadLocation": dep["source"],
                    "filesAnalyzed": False,
                    "licenseConcluded": "NOASSERTION",
                    "licenseDeclared": "NOASSERTION",
                    "copyrightText": "NOASSERTION",
                    "sourceInfo": dep["scope"]
                    + "; package declares "
                    + str(dep["license_declared"]),
                }
            )
            relationships.append(
                {
                    "spdxElementId": "SPDXRef-Pumas",
                    "relationshipType": "OTHER",
                    "relatedSpdxElement": ident,
                    "comment": "Attribution input closure; includes build-only and other-target packages, not proof of runtime inclusion.",
                }
            )
        document = {
            "spdxVersion": "SPDX-2.3",
            "dataLicense": "CC0-1.0",
            "SPDXID": "SPDXRef-DOCUMENT",
            "name": filename,
            "documentNamespace": "https://pumas-library.local/spdx/" + artifact_hash,
            "creationInfo": {"created": now, "creators": ["Tool: pumas-release-metadata"]},
            "comment": "Local candidate inventory. Native transitive components are retained in vendor notices; this is not an exhaustive component-level native SBOM or signed attestation.",
            "packages": packages,
            "files": files,
            "relationships": relationships,
        }
        (directory / (filename + ".spdx.json")).write_text(
            json.dumps(document, indent=2) + "\n", encoding="utf-8"
        )
    shutil.copyfile(notices, directory / f"PumasLibrary_{version}_ThirdPartyNotices.txt")
    checksums_name = f"PumasLibrary_{version}_Checksums_SHA256.txt"
    final = sorted(p for p in directory.iterdir() if p.is_file() and p.name != checksums_name)
    (directory / checksums_name).write_text(
        "".join(f"{hash_file(p)}  {p.name}\n" for p in final), encoding="utf-8"
    )
    print(f"Wrote per-installer SPDX inventories, notices and checksums for {len(final)} files")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("extracted", type=Path)
    args = parser.parse_args()
    write_metadata(args.directory, args.extracted)
