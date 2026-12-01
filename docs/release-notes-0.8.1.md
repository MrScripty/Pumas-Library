# Pumas Library v0.8.1

Pumas Library 0.8.1 is a fix release for 0.8.0. It changes no API and needs
no library upgrade: install it over 0.8.0.

## Fixes

- **Copied imports no longer race the file watcher.** A copied import is no
  longer seen by the watcher as an external change, so a background
  re-classification can't interfere while the import finishes.
- **Old imports finish after a reboot.** A copied import made before stable
  volume identities (for example a GGUF reranker or audio model) can again be
  finished with **Verify and finish import** after a reboot renumbers its
  drive. The file bindings and the SHA-256 rehash are still checked.
- **Torch installs on Windows.** Installs no longer fail with
  "OSError: [Errno 22] Invalid argument" while pip installs numba, and the
  checks after the install accept the way pip and Windows wheels record
  paths.

The last two fixes were already in the 0.8.0 downloads but were not in their
notes.

## For applications that use Pumas

Pumas reads an optional `PUMAS_GITHUB_TOKEN` environment variable. When it is
set, Pumas sends it only to the GitHub API (`api.github.com`) while listing
runtime releases, which lifts GitHub's anonymous rate limit of 60 requests an
hour. Pumas never stores or logs the token and never passes it to runtimes or
other child processes. Without it, requests stay anonymous as before. This is
useful on shared machines and CI runners, where the anonymous limit is shared.

## Downloads

The same sixteen files as 0.8.0 are published, for Linux x86_64, Windows
x86_64 and macOS ARM64, with the version changed to 0.8.1. See the
[0.8.0 release notes](release-notes-0.8.0.md#downloads) for which file to
choose. `checksums-sha256.txt` lists the SHA-256 of every file, and
`THIRD-PARTY-NOTICES-0.8.1.txt` and `pumas-library-0.8.1.provenance.jsonl`
accompany the release.

## Known limitations

The [0.8.0 known limitations](release-notes-0.8.0.md#known-limitations) still
apply.

The full list of changes is in the [changelog](../CHANGELOG.md).
