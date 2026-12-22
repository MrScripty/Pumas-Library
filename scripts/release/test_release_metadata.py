"""Complete synthetic artifact inventories; no actual installer/model acceptance."""

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "release_metadata", Path(__file__).with_name("write-release-metadata.py")
)
metadata = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(metadata)


class MetadataTests(unittest.TestCase):
    def fixture(self, root):
        repository, output = root / "repo", root / "candidate"
        output.mkdir()
        for name, data in {
            "package.json": b'{"version":"0.8.0-rc.1"}',
            "rust/Cargo.lock": b"locked Rust fixture",
            "pnpm-lock.yaml": b"locked JS fixture",
        }.items():
            path = repository / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        for name in (
            "LICENSE",
            "scripts/release/artifact-plan.json",
        ):
            path = repository / name
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, path)
        for profile in ("default", "s3"):
            suffix = "" if profile == "default" else "-s3"
            base = repository / "build/release-attribution" / profile
            base.mkdir(parents=True)
            notices = b"test-only collected attribution fixture" + suffix.encode()
            (base / "THIRD-PARTY-NOTICES.txt").write_bytes(notices)
            (base / "inventory.json").write_text(
                json.dumps(
                    {
                        "release_version": "0.8.0-rc.1",
                        "input_sha256": {
                            "package.json": hashlib.sha256(
                                (repository / "package.json").read_bytes()
                            ).hexdigest()
                        },
                        "notices_sha256": hashlib.sha256(notices).hexdigest(),
                        "packages": [
                            {
                                "name": "test-source" + suffix,
                                "version": "1.0",
                                "scope": "test-only input",
                                "license_declared": "MIT",
                                "source": "NOASSERTION",
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
        plan = json.loads(
            (repository / "scripts/release/artifact-plan.json").read_text(encoding="utf-8")
        )
        names = [
            entry["filename"].replace("{version}", "0.8.0-rc.1") for entry in plan["artifacts"]
        ]
        self.assertEqual(len(names), 16)
        for name in names:
            (output / name).write_bytes(b"test-only non-installable archive: " + name.encode())
        return repository, output, set(names)

    def test_every_final_artifact_and_metadata_byte_is_described(self):
        with tempfile.TemporaryDirectory() as temporary:
            repository, output, names = self.fixture(Path(temporary))
            metadata.write_metadata(
                output,
                "test-build",
                {"head": "a" * 40, "tree": "b" * 40, "builder": "test-only"},
                repository,
            )
            documents = list(output.glob("*.spdx.json"))
            self.assertEqual(len(documents), 16)
            for path in documents:
                document = json.loads(path.read_text(encoding="utf-8"))
                artifact = output / document["name"]
                self.assertFalse(document["packages"][0]["filesAnalyzed"])
                # No artifact bundles an inference runtime; Pumas installs them.
                self.assertFalse(
                    [
                        package["name"]
                        for package in document["packages"]
                        if package["SPDXID"] == "SPDXRef-ORT" or "onnxruntime" in package["name"]
                    ],
                    document["name"],
                )
                self.assertEqual(
                    document["packages"][0]["checksums"][0]["checksumValue"],
                    hashlib.sha256(artifact.read_bytes()).hexdigest(),
                )
            provenance = json.loads(
                (output / "PumasLibrary_0.8.0-rc.1_Provenance.jsonl").read_text(encoding="utf-8")
            )
            self.assertEqual({entry["name"] for entry in provenance["subject"]}, names)
            internal = provenance["predicate"]["buildDefinition"]["internalParameters"]
            self.assertTrue(internal["unsigned"])
            self.assertNotIn("runtime_pins_sha256", internal)
            checksums = dict(
                line.split("  ", 1)[::-1]
                for line in (output / "PumasLibrary_0.8.0-rc.1_Checksums_SHA256.txt")
                .read_text(encoding="utf-8")
                .splitlines()
            )
            self.assertEqual(
                set(checksums),
                {p.name for p in output.iterdir()}
                - {"PumasLibrary_0.8.0-rc.1_Checksums_SHA256.txt"},
            )
            self.assertEqual(len(checksums), 35)
            for name, sha in checksums.items():
                self.assertEqual(sha, hashlib.sha256((output / name).read_bytes()).hexdigest())
            combined = (output / "PumasLibrary_0.8.0-rc.1_ThirdPartyNotices.txt").read_bytes()
            self.assertEqual(
                combined,
                b"test-only collected attribution fixture"
                + b"\n\n"
                + b"test-only collected attribution fixture-s3",
            )
            # The generated notices are not committed; provenance carries their digests.
            self.assertEqual(
                internal["third_party_notices"],
                {
                    "filename": "PumasLibrary_0.8.0-rc.1_ThirdPartyNotices.txt",
                    "sha256": hashlib.sha256(combined).hexdigest(),
                },
            )
            self.assertEqual(set(internal["attribution_input_profiles"]), {"default", "s3"})
            with self.assertRaisesRegex(ValueError, "fresh artifact-plan"):
                metadata.write_metadata(output, "test-build", {}, repository)

    def test_missing_extra_empty_and_symlink_artifacts_fail_before_metadata(self):
        for mutation in ("missing", "extra", "empty", "symlink"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as temporary:
                repository, output, names = self.fixture(Path(temporary))
                artifact = output / sorted(names)[0]
                if mutation == "missing":
                    artifact.unlink()
                elif mutation == "extra":
                    (output / "stale.exe").write_bytes(b"stale")
                elif mutation == "empty":
                    artifact.write_bytes(b"")
                else:
                    if not hasattr(Path, "symlink_to"):
                        self.skipTest("filesystem has no symlink support")
                    artifact.unlink()
                    try:
                        artifact.symlink_to(output / sorted(names)[1])
                    except OSError:
                        # Native Windows runners may lack symlink privilege;
                        # the other required mutation cases still execute.
                        self.skipTest("native filesystem denied symlink creation")
                with self.assertRaises(ValueError):
                    metadata.write_metadata(output, "test", {}, repository)
                self.assertFalse(list(output.glob("*.spdx.json")))

    def test_stale_attribution_fails_before_metadata(self):
        with tempfile.TemporaryDirectory() as temporary:
            repository, output, _ = self.fixture(Path(temporary))
            (repository / "package.json").write_text(
                '{"version":"0.8.0-rc.1","changed":true}', encoding="utf-8"
            )
            with self.assertRaisesRegex(ValueError, "Stale release attribution: package.json"):
                metadata.write_metadata(output, "test", {}, repository)
            self.assertFalse(list(output.glob("*.spdx.json")))

    def test_missing_or_other_version_attribution_fails_before_metadata(self):
        for mutation in ("missing", "other-version"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as temporary:
                repository, output, _ = self.fixture(Path(temporary))
                inventory = repository / "build/release-attribution/s3/inventory.json"
                if mutation == "missing":
                    inventory.unlink()
                else:
                    data = json.loads(inventory.read_text(encoding="utf-8"))
                    data["release_version"] = "0.7.0"
                    inventory.write_text(json.dumps(data), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "generate-notices.py --features s3"):
                    metadata.write_metadata(output, "test", {}, repository)
                self.assertFalse(list(output.glob("*.spdx.json")))


if __name__ == "__main__":
    unittest.main()
