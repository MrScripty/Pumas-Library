#!/usr/bin/env python3
"""Self-test for the Build workflow's docs-only change classifier."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import classify_changes as cc  # noqa: E402


class PathRuleTests(unittest.TestCase):
    def assert_docs(self, *paths):
        for path in paths:
            with self.subTest(path=path):
                self.assertIsNone(cc.code_reason(path))

    def assert_code(self, *paths):
        for path in paths:
            with self.subTest(path=path):
                self.assertIsNotNone(cc.code_reason(path))

    def test_anything_under_docs_is_documentation(self):
        self.assert_docs(
            "docs/adr/0017-something.md",
            "docs/contracts/image-to-text-native-cohort.json",
            "docs/mockups/calm-gui/icons.js",
            "docs/plans/calm-gui/reports/screenshots/03-library.png",
            "docs/tests/notes.md",
        )

    def test_markdown_anywhere_else_is_documentation(self):
        self.assert_docs(
            "README.md",
            "CHANGELOG.md",
            "rust/crates/pumas-rpc/README.md",
            "launcher-data/plugins/README.md",
        )

    def test_github_and_scripts_are_code_even_for_markdown(self):
        self.assert_code(
            ".github/workflows/build.yml",
            ".github/PULL_REQUEST_TEMPLATE.md",
            "scripts/README.md",
            "scripts/ci/classify_changes.py",
        )

    def test_code_config_lockfiles_and_manifests_are_code(self):
        self.assert_code(
            "rust/crates/pumas-core/src/lib.rs",
            "rust/Cargo.lock",
            "rust/Cargo.toml",
            "package.json",
            "pnpm-lock.yaml",
            "launcher-data/plugins/torch.json",
            ".python-version",
            "LICENSE",
        )

    def test_markdown_in_test_data_directories_is_code(self):
        self.assert_code(
            "rust/crates/pumas-core/tests/fixtures/http-tls/README.md",
            "frontend/src/__tests__/card.md",
            "torch-server/tests/model/README.md",
        )

    def test_near_misses_are_code(self):
        self.assert_code(
            "docs",  # a file named docs, not the directory
            "documentation/guide.md.txt",
            "README.MD",
            "notes.markdown",
            "electron/docs.ts",
        )

    def test_reason_names_the_offending_path(self):
        reason = cc.code_reason("rust/Cargo.lock")
        self.assertIn("rust/Cargo.lock", reason)


class ClassifyPathsTests(unittest.TestCase):
    def test_all_documentation_is_docs_only(self):
        result = cc.classify_paths(["docs/a.md", "README.md"])
        self.assertFalse(result.code)
        self.assertIn("2", result.reason)

    def test_one_code_path_needs_the_full_matrix(self):
        result = cc.classify_paths(["docs/a.md", "rust/src/lib.rs", "README.md"])
        self.assertTrue(result.code)
        self.assertIn("rust/src/lib.rs", result.reason)

    def test_no_changed_paths_needs_the_full_matrix(self):
        self.assertTrue(cc.classify_paths([]).code)


class EventTests(unittest.TestCase):
    def test_non_pull_request_events_always_need_the_full_matrix(self):
        for event in ("push", "workflow_dispatch", "schedule", ""):
            with self.subTest(event=event), patch.object(cc, "changed_paths") as diff:
                result = cc.classify(event, "", "")
                self.assertTrue(result.code)
                diff.assert_not_called()

    def test_pull_request_without_commits_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, "--base and --head"):
            cc.classify("pull_request", "", "abc")


class GitRepo:
    """A scratch repository with a fixed identity and no user or system config."""

    def __init__(self, root):
        self.root = Path(root)
        self.env = {
            **os.environ,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_AUTHOR_NAME": "test",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_NAME": "test",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
        }
        self.git("init", "-q", "-b", "main")

    def git(self, *args):
        return subprocess.run(
            ["git", *args], cwd=self.root, env=self.env, check=True, capture_output=True, text=True
        ).stdout.strip()

    def commit(self, files, message, remove=()):
        for name, text in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for name in remove:
            self.git("rm", "-q", name)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")


class ChangedPathsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.repo = GitRepo(self.tmp.name)
        self.repo.commit({"src/lib.rs": "fn a() {}\n", "docs/guide.md": "guide\n"}, "base")
        cwd = os.getcwd()
        os.chdir(self.repo.root)
        self.addCleanup(os.chdir, cwd)
        env = patch.dict(os.environ, self.repo.env)
        env.start()
        self.addCleanup(env.stop)

    def branch(self, name):
        self.repo.git("checkout", "-q", "-b", name, "main")

    def test_diff_is_measured_from_the_merge_base(self):
        # Code that lands on main after the branch point is not the PR's change.
        self.branch("docs-pr")
        head = self.repo.commit({"docs/guide.md": "guide v2\n", "README.md": "hi\n"}, "docs")
        self.repo.git("checkout", "-q", "main")
        base = self.repo.commit({"src/lib.rs": "fn b() {}\n"}, "code on main")
        self.assertEqual(sorted(cc.changed_paths(base, head)), ["README.md", "docs/guide.md"])
        self.assertFalse(cc.classify("pull_request", base, head).code)

    def test_code_change_in_the_pull_request_needs_the_full_matrix(self):
        self.branch("code-pr")
        head = self.repo.commit({"docs/guide.md": "v2\n", "src/lib.rs": "fn c() {}\n"}, "mixed")
        base = self.repo.git("rev-parse", "main")
        result = cc.classify("pull_request", base, head)
        self.assertTrue(result.code)
        self.assertIn("src/lib.rs", result.reason)

    def test_moving_code_into_docs_counts_the_code_path_it_left(self):
        self.branch("move-pr")
        self.repo.git("mv", "src/lib.rs", "docs/lib.rs")
        self.repo.git("commit", "-q", "-m", "move")
        head = self.repo.git("rev-parse", "HEAD")
        base = self.repo.git("rev-parse", "main")
        self.assertIn("src/lib.rs", cc.changed_paths(base, head))
        self.assertTrue(cc.classify("pull_request", base, head).code)

    def test_unusual_file_names_are_listed_exactly(self):
        self.branch("names-pr")
        head = self.repo.commit({"docs/a b\nc.md": "x\n", "docs/é.md": "y\n"}, "names")
        base = self.repo.git("rev-parse", "main")
        self.assertEqual(sorted(cc.changed_paths(base, head)), ["docs/a b\nc.md", "docs/é.md"])

    def test_unknown_commit_fails_instead_of_guessing(self):
        with self.assertRaisesRegex(RuntimeError, "git merge-base"):
            cc.changed_paths("0" * 40, "HEAD")

    def test_main_writes_the_output_and_summary(self):
        self.branch("out-pr")
        head = self.repo.commit({"docs/guide.md": "v3\n"}, "docs")
        base = self.repo.git("rev-parse", "main")
        output = Path(self.tmp.name) / "github-output"
        summary = Path(self.tmp.name) / "summary"
        with patch.dict(
            os.environ, {"GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(summary)}
        ):
            status = cc.main(["--event", "pull_request", "--base", base, "--head", head])
        self.assertEqual(status, 0)
        self.assertEqual(output.read_text(), "code=false\n")
        self.assertIn("docs checks only", summary.read_text())

    def test_main_fails_when_git_cannot_answer(self):
        output = Path(self.tmp.name) / "github-output"
        with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output)}):
            status = cc.main(["--event", "pull_request", "--base", "0" * 40, "--head", "HEAD"])
        self.assertEqual(status, 1)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
