# Managed Strata

Pumas installs [Strata](https://github.com/Niko1221/Strata) from its official
releases and serves one Strata server per model. Strata runs large
mixture-of-experts models on one consumer GPU by keeping the busiest experts
in VRAM, the rest in RAM, and reading what does not fit from the model files
on the SSD. The decisions are in [ADR 0012](../adr/0012-strata-runtime.md).

## Host requirements

One of the platforms Strata publishes packages for, with its GPU:

| Platform | GPU | Status in Pumas |
| --- | --- | --- |
| Linux x86-64 | NVIDIA (CUDA) | Run live on an RTX 5090 ([evidence](../../launcher-data/plugins/evidence/strata-linux-x86_64.json)) |
| Windows x86-64 | NVIDIA (CUDA) | Pumas's handling verified in CI against a stub; never run on real Strata or a GPU on Windows ([evidence](../../launcher-data/plugins/evidence/strata-windows-x86_64.json)) |
| macOS, Apple silicon | Metal | Pumas's handling verified in CI against a stub; never run on real Strata or a GPU on macOS ([evidence](../../launcher-data/plugins/evidence/strata-macos-aarch64.json)) |
| Linux ARM64 | NVIDIA (CUDA, DGX Spark) | Pumas's handling verified in CI against a stub; never run on real Strata, a GPU or an ARM64 host ([evidence](../../launcher-data/plugins/evidence/strata-linux-aarch64.json)) |
| Linux | AMD (HIP) | Planned: Pumas chooses the build for the card's target but refuses it, with the reason; ROCm support is deferred |
| Windows | AMD (HIP) | Not detected: Pumas reads AMD GPU targets on Linux only, so the host is refused as having no GPU Pumas finds |
| Linux, Windows | Intel (SYCL) | Not chosen: Pumas does not detect Intel GPUs for Strata |

- With an NVIDIA GPU, a driver at least as new as the engine packages need.
  For v0.2.38 that is 580.65 for the CUDA 13 builds, and 575.51 on Linux or
  576.02 on Windows for the CUDA 12 builds. The driver belongs to the
  operating system; Pumas does not install it.
- A host Pumas finds no usable GPU on is refused before any download; the
  versions list says why.

## Install a version

1. Open **Strata** in the sidebar. The versions list shows Strata's GitHub
   releases, newest first (`v0.2.38`, ...).
2. Install one. Pumas reads the release's update feed and downloads the
   headless Control package (Strata's terminal: its CLI, setup, server and a
   private Python) and every engine package that fits this computer's GPU
   and driver. For each package, GitHub's published SHA-256 and size must
   match the feed's, and the download is verified against them. Strata's own
   `components install-file` (run through `bin/strata`, or `bin\strata.cmd`
   on Windows) then checks each engine's signature and files and
   test-starts it. Nothing is compiled. With v0.2.38 on an RTX 50-series
   GPU this is about 3.43 GB (Control and seven engines).
3. Activate the version, or pin it in a profile.

`STRATA.json` in the installed version names the release, the feed, every
package installed and every engine skipped for this computer with the
reason.

## Serve a model

1. Download a model Strata supports into the library as GGUF files, for
   example a GGUF build of Qwen4-35B-A3B. Strata recognizes a build by its
   files' size and header, so a model's own folder needs no further setup.
   In a folder that holds several builds, the build of the library's
   primary file is served; declare `shard1` (below) to serve another.
   Strata's own `.strata` builds, and split sets its setup has no family
   for, are refused with the reason.
2. In **Runtime Profiles**, add a managed `strata_serve` profile.
3. Serve the model with that profile.

The first serve of a model prepares Strata's files for it in
`launcher-data/cache/strata/models/`: for a Qwen4 GGUF build, a model view
about the size of its first shard and an expert table. Nothing is downloaded
and Pumas does not change the model's files (Strata reuses in place a model
view an earlier Strata install wrote beside them). The vision projector is
off unless the model declares one in the `mmproj` slot below, even when one
is in its package (setup's log then says pictures are off). (For builds
other than Qwen4's split GGUF builds, only a vision projector in the model's
own folder can be declared.) The draft layer (MTP, which speeds up
decoding) is off: Strata's setup would fetch its tensors from Hugging Face.
The prepared files are planned for the profile's GPU,
given as nvidia-smi's number (`0`, `1`, or `0,1` for several); a device
named any other way is refused. A model served on another GPU, or by a
profile that pins no GPU and one that pins a card, is prepared again in a
folder of its own, so it takes the disk space twice. Later
serves reuse the prepared files while the model's GGUF files (by size and
content, not modification time), the version, the GPU, the context asked
for and the declarations are unchanged; a new context, version or vision
projector re-runs setup, and changed model files or a missing or damaged
prepared file are prepared from scratch. A model whose files are not there
(a library drive that is not mounted) is refused and its prepared files
are kept. When a
model is removed from the library, or the library is moved, its old place
is gone and it holds the model again at the new place (the same library,
by its id), its prepared files are removed at the next Strata serve (not
while the library's drive is unmounted). The model's details list its
prepared folders (GPU, build, context and size) and remove one on request
(`get_model_prepared_files`, `remove_model_prepared_files`); removal is
refused while the model is starting, loading, running or stopping from
it, or while a serve prepares it, and the next serve prepares it again. While a
model is being prepared, its Strata version cannot be removed. Setup keeps
finish marks of the model files it checked in the version's `marks/`
folder. The model's prepared folder also holds Strata's install folder,
the scan's and setup's output (`strata-scan.json`, `strata-setup.jsonl`)
and `strata-prepare.log`, with their diagnostics. Loading reads the experts from disk and can
take minutes. The profile's runtime directory holds the server log and
`strata-engine.log`.

Chat goes through the gateway (`POST /v1/chat/completions`) with the alias
returned by `GET /v1/served-models`.

## Files kept in another package

When a file Strata loads is in another library model's package, such as a
vision projector, choose it under **Parts** in the model's details
(`get_model_parts` returns what it shows), or record it with
`set_model_components`. The slots are the files Strata's setup takes by role:
`shard1` (required in a declaration), `shard2` and `mmproj`. A declared slot
replaces the file Strata's scan chose for that role; a Qwen4 GGUF build's
second shard can be kept once in another package and declared as `shard2`.
Strata takes files by role only for Qwen4's split GGUF builds; other builds
may declare only their first shard and their own vision projector in their
folder, and any other declared slot is refused with the reason. **Parts**
therefore suggests a second file only when the model's folder lacks it.

```json
{"jsonrpc": "2.0", "id": 1, "method": "set_model_components", "params": {
  "model_id": "llm/qwen4/...",
  "components": {"runtime": "strata", "slots": [
    {"slot": "shard1", "file": "UD-Q4_K_M/Qwen4-35B-A3B-UD-Q4_K_M-00001-of-00002.gguf"},
    {"slot": "mmproj", "model_id": "vlm/qwen4/...", "file": "mmproj-BF16.gguf"}
  ]}}}
```

## Loop adapters

Pumas does not offer Strata's Loop (looped-core adapters) yet. Official
Strata has the engine flags (`--loop-adapter`, `--loop-passes`), but its build
compiles them into the Qwen4-35B-A3B engine only, for Strata's own
`Qwen4-35B-A3B-Loop.safetensors` file (checked in the Linux CUDA binaries of
v0.2.38). Looped Qwen3.8-Flash-Next adapters
do not run on any official release. [ADR 0012](../adr/0012-strata-runtime.md)
lists what offering Loop would need. The live run that qualifies the Linux
variant is recorded in
[`strata-linux-x86_64.json`](../../launcher-data/plugins/evidence/strata-linux-x86_64.json).
