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


if __name__ == "__main__":
    unittest.main()
