"""Candidate versions select matching notices and artifact metadata."""

import hashlib
import importlib.util
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch


def module(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


class VersionPathsTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.version = "0.8.0-rc.1"
        (self.root / "package.json").write_text(
            json.dumps({"version": self.version}), encoding="utf-8"
        )
        self.notices = self.root / "build/release-attribution/default"
        self.notices.mkdir(parents=True)
        (self.notices / "THIRD-PARTY-NOTICES.txt").write_text(
            "candidate legal text", encoding="utf-8"
        )
        (self.root / "LICENSE").write_text("project legal text", encoding="utf-8")
        self.write_inventory()

    def write_inventory(self, **changes):
        def digest(path):
            return hashlib.sha256(path.read_bytes()).hexdigest()

        inventory = {
            "release_version": self.version,
            "input_sha256": {"package.json": digest(self.root / "package.json")},
            "notices_sha256": digest(self.notices / "THIRD-PARTY-NOTICES.txt"),
            "packages": [],
            **changes,
        }
        (self.notices / "inventory.json").write_text(json.dumps(inventory), encoding="utf-8")

    def test_headless_archive_uses_source_version_and_refuses_relabel(self):
        producer = module("make-headless-archive")
        binary = self.root / "pumas-rpc"
        binary.write_text("synthetic bytes, never executed", encoding="utf-8")
        output = self.root / "out"
        argv = [
            "make-headless-archive.py",
            "--binary",
            str(binary),
            "--output-dir",
            str(output),
            "--os",
            "linux",
        ]
        with patch.object(producer, "ROOT", self.root), patch("sys.argv", argv):
            producer.main()
        archive = next(output.glob("*.tar.gz"))
        self.assertIn(self.version, archive.name)
        with tarfile.open(archive) as handle:
            self.assertEqual(
                handle.extractfile("THIRD-PARTY-NOTICES.txt").read(), b"candidate legal text"
            )
        with (
            patch.object(producer, "ROOT", self.root),
            patch("sys.argv", argv + ["--version", "0.7.0"]),
            self.assertRaisesRegex(SystemExit, "match the source manifest"),
        ):
            producer.main()

    def test_headless_archive_refuses_leftover_or_stale_notices(self):
        producer = module("make-headless-archive")
        binary = self.root / "pumas-rpc"
        binary.write_text("synthetic bytes, never executed", encoding="utf-8")
        argv = ["make-headless-archive.py", "--binary", str(binary), "--os", "linux"]
        for label, change, message in (
            ("other-version", {"release_version": "0.7.0"}, "generated for 0.7.0"),
            ("stale-input", {"input_sha256": {"package.json": "0" * 64}}, "Stale release"),
            ("changed-text", {"notices_sha256": "0" * 64}, "text changed"),
        ):
            with self.subTest(label):
                self.write_inventory(**change)
                output = self.root / f"out-{label}"
                with (
                    patch.object(producer, "ROOT", self.root),
                    patch("sys.argv", argv + ["--output-dir", str(output)]),
                    self.assertRaisesRegex(SystemExit, message),
                ):
                    producer.main()
                self.assertFalse(output.exists() and any(output.iterdir()))

    def test_linux_metadata_preserves_candidate_version_everywhere(self):
        metadata = module("write-linux-metadata")
        output = self.root / "out"
        output.mkdir()
        extracted = self.root / "extracted"
        for name, relative in (
            (
                f"PumasLibrary_{self.version}_Portable_Linux_x86_64.AppImage",
                "appimage/squashfs-root",
            ),
            (f"PumasLibrary_{self.version}_Setup_Linux_x86_64.deb", "deb/opt/Pumas Library"),
        ):
            (output / name).write_text("synthetic artifact, never executed", encoding="utf-8")
            resources = extracted / relative / "resources"
            resources.mkdir(parents=True)
            (resources / "THIRD-PARTY-NOTICES.txt").write_text(
                "candidate legal text", encoding="utf-8"
            )
        with (
            patch.object(metadata, "ROOT", self.root),
            patch.object(metadata.subprocess, "check_output", side_effect=["a" * 40, b""]),
        ):
            metadata.write_metadata(output, extracted)
        for path in output.glob("*.spdx.json"):
            self.assertEqual(
                json.loads(path.read_text(encoding="utf-8"))["packages"][0]["versionInfo"],
                self.version,
            )
        self.assertEqual(len(list(output.glob("*.spdx.json"))), 2)
        self.assertTrue((output / f"PumasLibrary_{self.version}_ThirdPartyNotices.txt").is_file())
        provenance = output / f"PumasLibrary_{self.version}_Provenance.jsonl"
        self.assertTrue(provenance.is_file())
        self.assertTrue(
            all(
                self.version in item["name"]
                for item in json.loads(provenance.read_text(encoding="utf-8"))["subject"]
            )
        )
        self.assertFalse(any("0.7.0" in path.name for path in output.iterdir()))


if __name__ == "__main__":
    unittest.main()
