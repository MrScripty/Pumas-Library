#!/usr/bin/env python3
"""Decide whether a Build run needs the full job matrix or only the docs checks.

A pull request is docs-only when every path it changes, measured from the merge
base of its base and head commits, is under `docs/` or is a Markdown (`*.md`)
file. Anything else needs the full matrix, and so does every trigger other than
a pull request (pushes to main, version tags and manual dispatches).

The rule is conservative: a path is code unless it is plainly documentation.
`.github/` and `scripts/` are always code, even their Markdown files, because
they drive CI and releases. Markdown inside a test or fixture directory is
code too: Pumas reads README.md files as model cards, so a test may consume
it. A pull request that changes no paths is also treated as code, since there
is nothing to prove it docs-only.

The result goes to $GITHUB_OUTPUT as `code=true` or `code=false`, and the reason
is printed and added to the job summary. A git failure exits nonzero, which
fails the Build run instead of guessing either way.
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
FULL_MATRIX_EVENT = "pull_request"


@dataclass(frozen=True)
class Classification:
    code: bool
    reason: str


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


def classify_paths(paths):
    if not paths:
        return Classification(
            True, "the pull request changes no paths, so it is not provably docs-only"
        )
    for path in paths:
        reason = code_reason(path)
        if reason is not None:
            return Classification(True, reason)
    return Classification(False, f"all {len(paths)} changed paths are documentation")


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


def classify(event, base, head):
    if event != FULL_MATRIX_EVENT:
        return Classification(True, f"{event or 'unknown'} runs always use the full matrix")
    if not base or not head:
        raise RuntimeError("a pull_request run needs both --base and --head commits")
    return classify_paths(changed_paths(base, head))


def append(path, text):
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(text)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--event", required=True, help="the GitHub event that started the run")
    parser.add_argument("--base", default="", help="pull request base commit")
    parser.add_argument("--head", default="", help="pull request head commit")
    args = parser.parse_args(argv)
    try:
        result = classify(args.event, args.base, args.head)
    except RuntimeError as error:
        print(f"::error title=Cannot classify changed paths::{error}", file=sys.stderr)
        return 1
    value = "true" if result.code else "false"
    scope = "full matrix" if result.code else "docs checks only"
    print(f"code={value}: {result.reason}")
    append(os.environ.get("GITHUB_OUTPUT"), f"code={value}\n")
    append(os.environ.get("GITHUB_STEP_SUMMARY"), f"**Build scope: {scope}.** {result.reason}.\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
