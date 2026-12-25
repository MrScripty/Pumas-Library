#!/usr/bin/env python3
"""Self-test for the Build workflow's changed-path classifier."""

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


def scope(result):
    return (result.code, result.rust, result.macos)


class ClassifyPathsTests(unittest.TestCase):
    def test_all_documentation_is_docs_only(self):
        result = cc.classify_paths(["docs/a.md", "README.md"])
        self.assertEqual(scope(result), (False, False, False))
        self.assertIn("2", result.reasons[0])

    def test_one_code_path_needs_the_rust_jobs(self):
        result = cc.classify_paths(["docs/a.md", "rust/src/lib.rs", "README.md"])
        self.assertEqual(scope(result), (True, True, False))
        self.assertIn("rust/src/lib.rs", result.reasons[0])

    def test_no_changed_paths_needs_the_full_matrix(self):
        self.assertEqual(scope(cc.classify_paths([])), (True, True, False))
        self.assertEqual(scope(cc.classify_paths([], ("ci:macos",))), (True, True, True))

    def test_frontend_workspaces_only_skip_the_rust_jobs(self):
        result = cc.classify_paths(
            [
                "frontend/src/App.tsx",
                "electron/src/main.ts",
                "packages/desktop-contract/src/index.ts",
                "docs/a.md",
            ]
        )
        self.assertEqual(scope(result), (True, False, False))

    def test_frontend_with_any_other_code_path_needs_the_rust_jobs(self):
        for other in ("rust/Cargo.lock", "pnpm-lock.yaml", "package.json", "torch-server/x.py"):
            with self.subTest(other=other):
                result = cc.classify_paths(["frontend/src/App.tsx", other])
                self.assertEqual(scope(result), (True, True, False))
                self.assertIn(other, result.reasons[1])

    def test_near_miss_frontend_names_are_not_frontend(self):
        for path in ("frontend.json", "electron-builder.cjs", "packages/other/x.ts"):
            with self.subTest(path=path):
                self.assertTrue(cc.classify_paths([path]).rust)

    def test_macos_sensitive_paths_run_the_macos_legs(self):
        for path in (
            ".github/workflows/build.yml",
            "rust-toolchain.toml",
            "rust/crates/pumas-core/src/platform/paths.rs",
            "scripts/launcher/platform-macos.mjs",
            "scripts/release/smoke-macOS-package.py",
            "electron/src/darwin-menu.ts",
        ):
            with self.subTest(path=path):
                result = cc.classify_paths([path])
                self.assertTrue(result.macos)
                self.assertIn(path, result.reasons[-1])

    def test_ordinary_code_skips_the_macos_legs(self):
        for path in (
            "rust/crates/pumas-core/src/lib.rs",
            "frontend/src/App.tsx",
            "rust/Cargo.lock",
        ):
            with self.subTest(path=path):
                self.assertFalse(cc.classify_paths([path]).macos)

    def test_macos_named_documentation_does_not_run_the_macos_legs(self):
        self.assertFalse(cc.classify_paths(["docs/reports/macos/run.json"]).macos)
        self.assertFalse(cc.classify_paths(["docs/macos.md", "rust/src/lib.rs"]).macos)

    def test_label_runs_the_macos_legs(self):
        result = cc.classify_paths(["frontend/src/App.tsx"], ("bug", "ci:macos"))
        self.assertEqual(scope(result), (True, False, True))
        self.assertIn("ci:macos", result.reasons[-1])

    def test_label_does_not_turn_a_docs_change_into_a_build(self):
        result = cc.classify_paths(["docs/a.md"], ("ci:macos", "ci:package", "ci:arm64"))
        self.assertEqual(scope(result), (False, False, False))
        self.assertFalse(result.package or result.arm64)

    def test_candidate_inputs_run_the_inference_candidate(self):
        for path in (
            ".github/workflows/build.yml",
            "scripts/release/headless_inference_ci.py",
            "rust/Cargo.lock",
            "rust/crates/pumas-rpc/Cargo.toml",
            "rust/crates/pumas-core/src/build_info.rs",
            "rust/crates/pumas-core/src/onnx_runtime/real.rs",
            "rust/crates/pumas-rpc/src/discovery.rs",
            "launcher-data/plugins/onnx-runtime.json",
        ):
            with self.subTest(path=path):
                result = cc.classify_paths([path])
                self.assertTrue(result.package)
                self.assertTrue(any(path in reason for reason in result.reasons[1:]))

    def test_basalt_and_native_link_paths_run_the_arm64_legs(self):
        for path in (
            ".github/workflows/build.yml",
            "rust/crates/pumas-core/src/basalt_distribution.rs",
            "rust/crates/pumas-core/src/native_links.rs",
            "rust/crates/pumas-core/src/native_elf.rs",
            "rust/crates/pumas-core/src/platform/paths.rs",
            "launcher-data/plugins/basalt.json",
        ):
            with self.subTest(path=path):
                self.assertTrue(cc.classify_paths([path]).arm64)

    def test_ordinary_and_frontend_code_skips_the_candidate_and_arm64(self):
        for path in (
            "rust/crates/pumas-core/src/lib.rs",
            "rust/crates/pumas-rpc/src/server.rs",
            "frontend/public/onnx-runtime-icon.svg",
            "frontend/src/components/BasaltIcon.tsx",
            "docs/runtimes/basalt.md",
        ):
            with self.subTest(path=path):
                result = cc.classify_paths([path])
                self.assertFalse(result.package or result.arm64)

    def test_labels_run_the_candidate_and_the_arm64_legs(self):
        path = "rust/crates/pumas-core/src/lib.rs"
        package = cc.classify_paths([path], ("ci:package",))
        self.assertEqual((package.package, package.arm64, package.macos), (True, False, False))
        arm64 = cc.classify_paths([path], ("ci:arm64",))
        self.assertEqual((arm64.package, arm64.arm64, arm64.macos), (False, True, False))


class EventTests(unittest.TestCase):
    def test_non_pull_request_events_always_need_the_full_matrix(self):
        for event in ("push", "workflow_dispatch", "schedule", ""):
            with self.subTest(event=event), patch.object(cc, "changed_paths") as diff:
                result = cc.classify(event, "", "")
                self.assertEqual(scope(result), (True, True, True))
                self.assertTrue(result.package and result.arm64)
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
        self.assertIn("src/lib.rs", result.reasons[0])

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
        self.assertEqual(
            output.read_text(), "code=false\nrust=false\nmacos=false\npackage=false\narm64=false\n"
        )
        self.assertIn("docs checks only", summary.read_text())

    def test_main_reads_labels_from_the_environment(self):
        self.branch("label-pr")
        head = self.repo.commit({"src/lib.rs": "fn d() {}\n"}, "code")
        base = self.repo.git("rev-parse", "main")
        output = Path(self.tmp.name) / "github-output"
        with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output), "PR_LABELS": "bug\nci:macos\n"}):
            status = cc.main(["--event", "pull_request", "--base", base, "--head", head])
        self.assertEqual(status, 0)
        self.assertEqual(
            output.read_text(), "code=true\nrust=true\nmacos=true\npackage=false\narm64=false\n"
        )

    def test_main_fails_when_git_cannot_answer(self):
        output = Path(self.tmp.name) / "github-output"
        with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output)}):
            status = cc.main(["--event", "pull_request", "--base", "0" * 40, "--head", "HEAD"])
        self.assertEqual(status, 1)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
