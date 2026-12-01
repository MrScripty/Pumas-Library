# Pumas Library v0.8.2

Pumas Library 0.8.2 is a fix release for 0.8.0. It changes no API and needs
no library upgrade: install it over 0.8.0. The download files are renamed
back to v0.7.0's single scheme; see [Downloads](#downloads).

There is no 0.8.1 release. Its tag was built, but the build's dependency scan
refused a vulnerable `url` crate, so no downloads were produced. 0.8.2 is that
release with `url` updated.

## Security

- `url` is updated to 2.5.9. Earlier versions overflow the stack in
  `Url::origin()` on nested `blob:` URLs (RUSTSEC-2026-0592), which aborts the
  process.

## Fixes

- **ONNX Runtime installs again.** Since 2026-11-17 the `microsoft/onnxruntime`
  GitHub repository answers 404, so the ONNX Runtime panel failed with
  "GitHub API returned 404" and ONNX profiles could not launch. Pumas now
  installs ONNX Runtime from Microsoft's Python wheels (`onnxruntime` on PyPI;
  `onnxruntime-gpu` on PyPI and Microsoft's CUDA 12 and CUDA 13 feeds), checked
  against the SHA-256 each index publishes, and uses GitHub releases only when
  no index can be read. Only the native libraries are kept, so no Python is
  needed. Build names (`v1.32.0+cpu`) and versions you already installed are
  unchanged.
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

Sixteen files are published, for Linux x86_64, Windows x86_64 and macOS ARM64.
Their names return to the single `PumasLibrary_` scheme of v0.7.0, replacing
0.8.0's mixed names: `PumasLibrary_<version>_<Kind>_<OS>_<arch>`, with
`_NoInference` added for builds without the inference plugins. If you download
assets by name, update the names.

| Use | Linux x86_64 | Windows x86_64 | macOS ARM64 |
| --- | --- | --- | --- |
| Desktop app | `PumasLibrary_0.8.2_Portable_Linux_x86_64.AppImage`, `PumasLibrary_0.8.2_Setup_Linux_x86_64.deb` | `PumasLibrary_0.8.2_Setup_Windows_x86_64.exe` (installer), `PumasLibrary_0.8.2_Portable_Windows_x86_64.exe` | `PumasLibrary_0.8.2_Setup_MacOS_arm64.dmg` |
| Desktop app, no inference | `PumasLibrary_0.8.2_Portable_Linux_x86_64_NoInference.AppImage`, `PumasLibrary_0.8.2_Setup_Linux_x86_64_NoInference.deb` | `PumasLibrary_0.8.2_Setup_Windows_x86_64_NoInference.exe`, `PumasLibrary_0.8.2_Portable_Windows_x86_64_NoInference.exe` | `PumasLibrary_0.8.2_Setup_MacOS_arm64_NoInference.dmg` |
| Headless server | `PumasLibrary_0.8.2_Headless_Linux_x86_64.tar.gz` | `PumasLibrary_0.8.2_Headless_Windows_x86_64.zip` | `PumasLibrary_0.8.2_Headless_MacOS_arm64.tar.gz` |
| Headless server, no inference | `PumasLibrary_0.8.2_Headless_Linux_x86_64_NoInference.tar.gz` | `PumasLibrary_0.8.2_Headless_Windows_x86_64_NoInference.zip` | `PumasLibrary_0.8.2_Headless_MacOS_arm64_NoInference.tar.gz` |

"Inference" builds include the inference plugins. No build includes a
runtime: llama.cpp, ONNX Runtime and Torch are downloaded through the app or
the RPC API. The full and no-inference installers (`.deb`, Windows setup,
`.dmg`) share a product name, so install only one of them per machine.
`PumasLibrary_0.8.2_Checksums_SHA256.txt` lists the SHA-256 of every other
file; `PumasLibrary_0.8.2_ThirdPartyNotices.txt`,
`PumasLibrary_0.8.2_Provenance.jsonl`, `LICENSE.txt` and one `.spdx.json`
inventory per download accompany the release.

## Known limitations

The [0.8.0 known limitations](release-notes-0.8.0.md#known-limitations) still
apply.

The full list of changes is in the [changelog](../CHANGELOG.md).
