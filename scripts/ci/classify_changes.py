#!/usr/bin/env python3
"""Decide which Build jobs a run needs from the paths a pull request changes.

Three answers go to $GITHUB_OUTPUT, each `true` or `false`:

- `code`: any changed path is not documentation. A docs-only pull request
  (every path under `docs/` or a Markdown file) skips every heavy job.
- `rust`: any changed code path is outside the frontend workspaces
  (`frontend/`, `electron/`, `packages/desktop-contract/`). A frontend-only
  pull request skips the Rust, native and llama.cpp jobs; it still runs the
  frontend and desktop contract job, which also builds the Rust contract export.
- `macos`: the macOS legs of the native jobs run. Pull requests skip them
  unless they carry the `ci:macos` label or change a macOS-sensitive path:
  the workflows, the Rust toolchain file, the platform layer
  `rust/crates/pumas-core/src/platform/`, or a file whose name says macOS or
  Darwin. Pushes to main, tags and manual dispatches always run them.

Every trigger other than a pull request gets `true` for all three without
diffing, so pushes to main, version tags and candidate dispatches run what
they always ran.

The rule is conservative: a path is code unless it is plainly documentation,
and code is Rust-affecting unless it is plainly frontend. `.github/` and
`scripts/` are always code, even their Markdown files, because they drive CI
and releases. Markdown inside a test or fixture directory is code too: Pumas
reads README.md files as model cards, so a test may consume it. A pull request
that changes no paths is treated as code, since nothing proves it docs-only.

The reasons are printed and added to the job summary. A git failure exits
nonzero, which fails the Build run instead of guessing either way.
"""

import argparse
import os
import subprocess
import sys
from dataclasses import dataclass
from pathlib import PurePosixPath

DOCS_ROOT = "docs"
# Top-level directories whose every file is code, Markdown included.
CODE_ROOTS = (".github", "scripts")
# Directory names that hold test inputs; Markdown inside them is test data.
TEST_DATA_DIRS = frozenset({"test", "tests", "__tests__", "fixtures", "__fixtures__", "testdata"})
# pnpm workspaces that no Rust, native or llama.cpp job reads.
FRONTEND_ROOTS = ("frontend/", "electron/", "packages/desktop-contract/")
# A pull request carrying this label runs the macOS legs whatever it changes.
MACOS_LABEL = "ci:macos"
# Paths whose changes can break only on macOS without a macOS-named file.
MACOS_PATHS = (".github/workflows/", "rust-toolchain.toml", "rust/crates/pumas-core/src/platform/")
MACOS_NAME_MARKERS = ("macos", "darwin")
PULL_REQUEST_EVENT = "pull_request"


@dataclass(frozen=True)
class Scope:
    code: bool
    rust: bool
    macos: bool
    reasons: tuple


def code_reason(path):
    """Return why `path` is code, or None when it is documentation."""
    parts = PurePosixPath(path).parts
    if not parts:
        return "an empty path cannot be classified"
    if parts[0] in CODE_ROOTS:
        return f"{path} is under {parts[0]}/, which drives CI and releases"
    if parts[0] == DOCS_ROOT and len(parts) > 1:
        return None
    if not path.endswith(".md"):
        return f"{path} is neither under {DOCS_ROOT}/ nor a .md file"
    test_dir = next((part for part in parts[:-1] if part in TEST_DATA_DIRS), None)
    if test_dir is not None:
        return f"{path} is Markdown inside a {test_dir}/ directory, so tests may read it"
    return None


def is_frontend(path):
    return path.startswith(FRONTEND_ROOTS)


def macos_reason(path):
    """Return why a code path needs the macOS legs, or None."""
    if path.startswith(MACOS_PATHS):
        return f"{path} is a macOS-sensitive path"
    name = PurePosixPath(path).name.lower()
    if any(marker in name for marker in MACOS_NAME_MARKERS):
        return f"{path} is named for macOS"
    return None


def classify_paths(paths, labels=()):
    if not paths:
        reason = "the pull request changes no paths, so it is not provably docs-only"
        return Scope(True, True, MACOS_LABEL in labels, (reason,))
    code_paths = [(path, reason) for path in paths if (reason := code_reason(path)) is not None]
    if not code_paths:
        reason = f"all {len(paths)} changed paths are documentation"
        return Scope(False, False, False, (reason,))
    reasons = [code_paths[0][1]]
    backend = next((path for path, _ in code_paths if not is_frontend(path)), None)
    if backend is None:
        reasons.append("every code path is in a frontend workspace, so the Rust jobs skip")
    else:
        reasons.append(f"{backend} is outside the frontend workspaces, so the Rust jobs run")
    macos = MACOS_LABEL in labels
    if macos:
        reasons.append(f"the pull request carries the {MACOS_LABEL} label")
    else:
        macos_why = next(
            (why for path, _ in code_paths if (why := macos_reason(path)) is not None), None
        )
        macos = macos_why is not None
        reasons.append(
            macos_why
            if macos
            else f"no macOS-sensitive path changed and no {MACOS_LABEL} label, so macOS skips"
        )
    return Scope(True, backend is not None, macos, tuple(reasons))


def git(*args):
    result = subprocess.run(["git", *args], capture_output=True, check=False)
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", "replace").strip()
        raise RuntimeError(f"git {' '.join(args)} failed ({result.returncode}): {stderr}")
    return result.stdout


def changed_paths(base, head):
    """Paths changed by `head` since its merge base with `base`.

    Renames are listed as a deletion and an addition, so moving a code file
    into docs/ still counts the code path it left. Undecodable bytes become
    U+FFFD, which cannot change the `/` and `.md` the rule looks at.
    """
    merge_base = git("merge-base", base, head).decode().strip()
    listing = git("diff", "--name-only", "--no-renames", "-z", merge_base, head)
    return [path.decode("utf-8", "replace") for path in listing.split(b"\0") if path]


def classify(event, base, head, labels=()):
    if event != PULL_REQUEST_EVENT:
        return Scope(True, True, True, (f"{event or 'unknown'} runs always use the full matrix",))
    if not base or not head:
        raise RuntimeError("a pull_request run needs both --base and --head commits")
    return classify_paths(changed_paths(base, head), labels)


def append(path, text):
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(text)


def flag(value):
    return "true" if value else "false"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--event", required=True, help="the GitHub event that started the run")
    parser.add_argument("--base", default="", help="pull request base commit")
    parser.add_argument("--head", default="", help="pull request head commit")
    args = parser.parse_args(argv)
    # The pull request's current labels, one per line. Read at run time rather
    # than from the event, so re-running a Build after labelling picks them up.
    labels = tuple(line for line in os.environ.get("PR_LABELS", "").splitlines() if line)
    try:
        scope = classify(args.event, args.base, args.head, labels)
    except RuntimeError as error:
        print(f"::error title=Cannot classify changed paths::{error}", file=sys.stderr)
        return 1
    outputs = f"code={flag(scope.code)}\nrust={flag(scope.rust)}\nmacos={flag(scope.macos)}\n"
    print(outputs, end="")
    for reason in scope.reasons:
        print(f"- {reason}")
    if not scope.code:
        title = "docs checks only"
    elif not scope.rust:
        title = "frontend jobs only"
    else:
        title = "full matrix" if scope.macos else "full matrix without macOS"
    append(os.environ.get("GITHUB_OUTPUT"), outputs)
    summary = "".join(f"- {reason}.\n" for reason in scope.reasons)
    append(os.environ.get("GITHUB_STEP_SUMMARY"), f"**Build scope: {title}.**\n\n{summary}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
