# Pumas Library v0.9.1

Pumas Library 0.9.1 is a security and bug fix release for 0.9.0. Install it over
0.9.0: the library is read in place, and installed runtimes and models stay as
they are.

**Please update if you share models through Community Tokens**, or if you use the
Torch runtime.

## Security

- **Sharing models.** Calls that a connector such as Community Tokens brings can
  no longer make a runtime open a file or an address. Pictures and recordings
  must be inside the request, and Pumas reads each one and passes on a fresh copy
  of its own. A connector's callers can use only the request fields that Pumas
  knows, within limits, and no longer see a runtime's own error text. This
  concerns 0.9.0 only, the first version that shares models. Your own apps on
  this computer can still send addresses.
- **Audio files.** FFmpeg is told which kind of file it reads, and only known
  kinds are decoded. This applies to your own apps too.
- **Torch.** The Torch server checks its access token on every route except
  `/health`, also with the older packages of a runtime installed earlier. This
  concerns 0.5.0 to 0.9.0. You don't need to reinstall Torch. The two verified
  combinations of Torch 2.9.1 are no longer offered, because their recorded
  packages are outdated. Torch 2.9.1 itself still is.
- **Updated components.** Electron 45.8.2 with current Chromium fixes, zstd 1.6.0
  (CVE-2026-124851), and a newer JPEG decoder.

The [security advisories](https://github.com/MrScripty/Pumas-Library/security/advisories)
say who is affected and what could happen.

## Fixes

- **Torch installs again on Linux and macOS.** Since 26 December 2026, new
  installs failed at the end with "Staged wheel RECORD names a missing or linked
  file", because of a new release of a package that Torch models need. Installed
  versions were not affected.
- **Your edits survive a rescan.** Rebuilding or rescanning the library no longer
  loses review edits, dependency choices or link exclusions. A model whose files
  are away, for example on an unplugged drive, stays in the list, marked **Files
  missing**, and returns to normal when they are back
  ([#443](https://github.com/MrScripty/Pumas-Library/pull/443)).
- **The library database stays small.** It could grow at every scan, in one case
  to 3.35 GB for 14 MB of contents. It no longer does, and one that has grown
  shrinks by itself after the first start
  ([#446](https://github.com/MrScripty/Pumas-Library/pull/446)).
- **Transcription with Qwen3-ASR and English-only Whisper models works** on
  Torch. Every recording used to fail
  ([#482](https://github.com/MrScripty/Pumas-Library/pull/482)).
- **Closing Pumas during a library scan**, or after one has failed, no longer
  leaves an entry behind that blocks the next start
  ([#485](https://github.com/MrScripty/Pumas-Library/pull/485)).
- **Downloads and imports.** Downloading a quant such as `Q6_K` no longer also
  fetches `Q6_K_L`. An S3 import with an empty main file is refused. Models tagged
  with tasks such as `visual-question-answering` offer the operations their engine
  runs ([#456](https://github.com/MrScripty/Pumas-Library/pull/456)).

## Known limits

- An app on this computer that sends a phone photo to llama.cpp gets it read as it
  is stored, without the rotation that the photo notes. This was so in 0.9.0.
- Speech models that need `torchaudio` or `mistral-common`, such as Granite Speech
  and Voxtral, still don't load. Support is planned for 0.10.0.

## Downloads

The files are those of 0.9.0, for Linux x86_64, Windows x86_64 and macOS ARM64.
"Inference" builds include the inference plugins. No build includes a runtime.
The full and no-inference installers share a product name, so install only one of
them per machine. The release also carries `PumasLibrary_0.9.1_Checksums_SHA256.txt`,
`PumasLibrary_0.9.1_ThirdPartyNotices.txt` and `LICENSE.txt`, 19 files in all.

The full list of changes is in the
[changelog](https://github.com/MrScripty/Pumas-Library/blob/main/CHANGELOG.md).
