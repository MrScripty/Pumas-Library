# Pumas Library v0.9.0 (draft release notes)

> **Draft.** These notes are for the owner to review before tagging. They are
> drawn from the
> [changelog's Unreleased section](https://github.com/MrScripty/Pumas-Library/blob/main/CHANGELOG.md)
> and the
> [release plan's known limitations](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/release-0.9.0/plan.md#known-limitations-for-the-release-notes).
> When final, they move to `docs/release-notes-0.9.0.md` beside the
> [0.8.2 notes](https://github.com/MrScripty/Pumas-Library/blob/main/docs/release-notes-0.8.2.md).

![The Pumas Library 0.9.0 desktop app, split diagonally to show the dark theme on the left and the light theme on the right: the library lists language, vision-language, decision, image (including image-to-3D), video and speech models, one of them part-way through its download, with the run panel open on a llama.cpp model](https://raw.githubusercontent.com/MrScripty/Pumas-Library/main/docs/images/pumas-library-hero.jpg)

Pumas Library 0.9.0 is the next minor release after 0.8.2. It brings speech,
video and 3D, four new managed runtimes, a new desktop GUI, and a plugin
system that describes every runtime. Pumas can now also share compute through
the Community Tokens connector. Install it over 0.8.2. The library is read
in place, so no upgrade step is needed.

## What's new

### Every modality, one pipeline

- **Speech output.** The new `speech_generation` capability turns text into
  audio. It speaks through llama.cpp models that declare speech output, such
  as LFM3-Audio and LFM3-Omni, and through Torch text-to-waveform models such
  as MMS-TTS. Voices come from the runtime or from the model's own files.
- **Speech recognition on more runtimes.** `audio_transcription` now runs on
  llama.cpp models that take audio. It also runs on any Torch speech-to-text
  architecture that Transformers implements, such as Whisper, not only on
  Cohere ASR.
- **Audio in any format FFmpeg reads.** Inputs may be MP3, Ogg, Opus, FLAC or
  WAV. They are decoded to PCM before any runtime sees them. Without FFmpeg,
  WAV still works.
- **OpenAI-compatible audio routes.** `POST /v1/audio/transcriptions` and
  `POST /v1/audio/speech`.
- **Video generation** through Torch diffusers video pipelines, such as
  LTX-2.3 SDNQ int4 on a 24 GB GPU, and through stable-diffusion.cpp
  (below). Clips are generated artifacts: they are listed, downloaded and
  deleted through `/v1/artifacts` and evicted by age and size.
- **Image to 3D** through trellis.cpp (below): `mesh_generation` turns an
  image into a textured GLB mesh.
- **Video input** in chat messages for models that accept it.
- **Runtime-neutral work labels.** `/v1/models` lists the work label of every
  capability on every runtime, including `mesh_generation`. What each runtime
  serves follows its manifest. See
  [ADR 0005](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0005-modality-primitives.md)
  and
  [ADR 0010](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0010-video-and-3d-modalities.md).

### Runtimes

Pumas still bundles no runtime. Each one is a managed download that you
install through the version manager.

- **stable-diffusion.cpp** (new;
  [ADR 0011](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0011-stable-diffusion-cpp-runtime.md),
  [guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/stable-diffusion-cpp.md),
  [#235](https://github.com/MrScripty/Pumas-Library/pull/235),
  [#256](https://github.com/MrScripty/Pumas-Library/pull/256)). It installs
  upstream's current builds:
  - Linux: CUDA, Vulkan, ROCm and CPU.
  - Windows x64: CUDA 12, Vulkan, ROCm and CPU.
  - macOS on Apple silicon: Metal.

  It installs and launches on all three. On Windows and macOS, Pumas's
  install, launch, health and stop handling is verified in CI against a
  stub; it has never run real sd.cpp or a GPU on those platforms (see Known
  limitations).

  It serves one `sd-server` per model. Requests can include one reference
  image for editing models, and options for steps, guidance, sampler and
  scheduler. Video models generate text-to-video and image-to-video clips,
  with sound when the model declares an audio VAE. Shared VAEs and text
  encoders are stored once. FLUX.3 Image Klein is proven live on an RTX 5090,
  both fully on the GPU and split between GPU and CPU. LTX-2.5 and
  MiniMax-H3-Image are included without a live proof (see Known limitations).
- **Strata** (new;
  [ADR 0012](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0012-strata-runtime.md),
  [guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/strata.md),
  [#236](https://github.com/MrScripty/Pumas-Library/pull/236)). It installs
  Strata's official release packages, checked against GitHub's and the
  feed's SHA-256, and compiles nothing. Experts that do not fit in VRAM or
  RAM stream from the model files. A model's prepared files can be seen and
  removed from its details
  ([#340](https://github.com/MrScripty/Pumas-Library/pull/340)). Any
  published Strata release can be installed, on Linux (x86-64 and ARM64)
  and Windows with an NVIDIA GPU, and on Apple silicon Macs with Metal
  ([#385](https://github.com/MrScripty/Pumas-Library/pull/385)). It has
  run live on Linux x86-64 only; elsewhere Pumas's handling is verified in
  CI against a stub, never run on real Strata or a GPU (see Known
  limitations).
- **trellis.cpp** (new;
  [#229](https://github.com/MrScripty/Pumas-Library/pull/229)). It installs
  upstream's CUDA 13, CUDA 12, Vulkan and ROCm builds and serves TRELLIS.2
  GGUF image-to-3D models on Linux and Windows.
- **Basalt** (new;
  [guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/basalt.md),
  [#173](https://github.com/MrScripty/Pumas-Library/pull/173),
  [#400](https://github.com/MrScripty/Pumas-Library/pull/400)). It installs
  any published Basalt release, checked against its GitHub digest, and serves
  one `.basalt` pack per profile. It needs an NVIDIA Blackwell GPU and CUDA
  13's cuBLAS. It has run on Linux x64. On Windows x64, Windows Arm64 and
  Linux Arm64, Pumas's handling is verified in CI against a stub, but it has
  never run on real Basalt or a Blackwell GPU there.
- **llama.cpp on Windows and macOS**
  ([#269](https://github.com/MrScripty/Pumas-Library/pull/269),
  [report](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/release-0.9.0/reports/llama-cpp-windows-macos.md)).
  It runs in dedicated and router mode on Windows x64 (CPU, Vulkan, ROCm,
  CUDA 12, CUDA 13 and SYCL builds) and on Apple silicon (Metal), as on
  Linux. Every stable llama.cpp release is listed, and CUDA builds bring
  their own CUDA libraries
  ([#240](https://github.com/MrScripty/Pumas-Library/pull/240),
  [#277](https://github.com/MrScripty/Pumas-Library/pull/277)).
- **Mixture-of-experts offload on llama.cpp**
  ([#252](https://github.com/MrScripty/Pumas-Library/pull/252)). A MoE GGUF
  that does not fit keeps its expert weights on the CPU instead of whole
  layers. Qwen4-35B-A3B served through Pumas at about 35 tokens per second
  on one GPU
  ([report](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/release-0.9.0/reports/qwen4-llama-cpp-moe-offload.md)).
- **Torch across platforms**
  ([plan](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/torch-cross-platform-runtime-management/plan.md),
  [#189](https://github.com/MrScripty/Pumas-Library/pull/189)):
  - The install panel shows its automatic build plan before installing.
  - On Windows, automatic installs use an NVIDIA GPU.
  - On Apple silicon, Metal (MPS) is reported.
  - A CUDA build is refused before any download when the NVIDIA driver is
    missing or too old. The refusal links NVIDIA's driver page.
  - Every install carries `compressed-tensors`, `sdnq` and PyAV.

  Torch image generation is now generic: any Diffusers image package loads
  from its own declaration.
- **Ollama on Apple Silicon Macs**
  ([#336](https://github.com/MrScripty/Pumas-Library/pull/336),
  [#343](https://github.com/MrScripty/Pumas-Library/pull/343)).
- **Ollama on Windows**
  ([#399](https://github.com/MrScripty/Pumas-Library/pull/399)). Managed
  Ollama is offered on Windows x64 and arm64: upstream's standard zip for
  each architecture (on x64 with NVIDIA CUDA, Vulkan and CPU runners).
- **Parallel requests**
  ([guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/parallel-requests.md),
  [#298](https://github.com/MrScripty/Pumas-Library/pull/298)). Pumas sets and
  reports how many requests a runtime serves at once, so agent clients can
  send several at a time. Saved inference settings now apply on every runtime
  ([#291](https://github.com/MrScripty/Pumas-Library/pull/291);
  [guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/inference-settings.md)).

### The calm desktop GUI

The desktop has a new, quieter design
([plan](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/calm-gui/plan.md),
[mockups](https://github.com/MrScripty/Pumas-Library/blob/main/docs/mockups/calm-gui/README.md)):

- A title bar with search and the Pumas API address.
- A rail of places and engines. Each engine's ring shows whether it is
  installed, stopped or running, and its memory share.
- One main view.
- A memory band with one segment per loaded model, in its engine's colour.

Running a model is one guided panel. You choose the engine, and engines that
cannot open the model say why. You choose where it runs, with a memory fit
check, and the context length. Each engine has its own page with its loaded
models, the library models it opens, presets and versions. The **Try it**
panel generates images, edits images and runs the other modalities. Light
and dark themes follow the system until you pick one.

**Find models** results use the same calm rows as the Library
([#356](https://github.com/MrScripty/Pumas-Library/pull/356)). Each row shows
the model's kind, developer, formats, quantizations, size, downloads and
update date. Up to three single-file choices get their own download button,
with their size, and the download menu lists every choice. Downloads look and
behave the same in both views: pause, resume, retry and hold-to-cancel.

### Plugin system

Every shipped runtime is now described by one reviewed plugin manifest. The
manifests are compiled into Pumas and checked at build and at startup
([ADR 0014](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md),
[manifests](https://github.com/MrScripty/Pumas-Library/tree/main/launcher-data/plugins),
[#328](https://github.com/MrScripty/Pumas-Library/pull/328)).

- Providers, serving, launch, capabilities, preset options, names, mode
  labels and engine images all come from the manifests. The desktop keeps no
  runtime tables of its own.
- A launcher root's `launcher-data/plugins/*.json` is no longer read.
- Torch qualification is now recorded as evidence, not shown as a status
  label ([#324](https://github.com/MrScripty/Pumas-Library/pull/324)).

### Community Tokens connector

Pumas can share the models it serves with the
[Community Tokens](https://communitytokens.org) network through a supervised
connector plugin (ADR 0017, proposed in
[#320](https://github.com/MrScripty/Pumas-Library/pull/320);
[#339](https://github.com/MrScripty/Pumas-Library/pull/339),
[#341](https://github.com/MrScripty/Pumas-Library/pull/341),
[#344](https://github.com/MrScripty/Pumas-Library/pull/344),
[#346](https://github.com/MrScripty/Pumas-Library/pull/346),
[#348](https://github.com/MrScripty/Pumas-Library/pull/348)).

- A new **Sharing** view installs the connector, shows its privacy notice and
  enrols the box. It says how to get the one-time enrolment code, with a
  **Get your code** link to the network's page
  ([#361](https://github.com/MrScripty/Pumas-Library/pull/361)).
- You choose which models and endpoints to share, and start and stop sharing
  with a draining stop.
- The connector sees only a per-launch loopback listener that serves the
  shared models. Its token is kept only in the OS keychain.
- Sharing pauses while you run your own generation.
- The connector follows the rebuilt ct-agent: it reads the shared model list
  from the listener itself, and a connector that does not stop within 10
  seconds of its drain signal is stopped
  ([#365](https://github.com/MrScripty/Pumas-Library/pull/365)).
- The connector is built from the upstream Community Tokens repository's
  `main` (tested at
  [6da5cb9](https://github.com/economyofwisdom/communitytokens.org/commit/6da5cb9)).
  It was checked end to end on Linux, serving real completions from library
  models through a local gateway; all 24 scenarios passed
  ([#368](https://github.com/MrScripty/Pumas-Library/pull/368)).
- The privacy notice now also names the computer's name and hardware (chip,
  memory, GPU, OS), which ct-agent sends with every enrolment and start, so
  it asks for acceptance again.
- Sharing totals include the running session, not only finished ones.
- When ct-agent stops with an error, such as `box_disabled`, the status shows
  that error and its code rather than the last line it logged. A retryable
  error stays shown while the connector restarts.
- Sharing looks like an engine page, with about half the text: the
  connector's mark and state, its build progress, a facts strip with the
  version, the shared models, calls in flight, this session's calls and the
  calls since enrolment, then the notice, enrolment, shared models and
  network options. Community Tokens shows its own logo, credited in the
  release notices
  ([#363](https://github.com/MrScripty/Pumas-Library/pull/363)).

### Presets

- Installing a runtime creates its default preset, so the engine can be
  picked right away
  ([#337](https://github.com/MrScripty/Pumas-Library/pull/337)).
- Presets start on a device the installed build actually runs
  ([#345](https://github.com/MrScripty/Pumas-Library/pull/345)). A model can
  run fully on the GPU, fully on the CPU, or split between them.
- `/v1/models` reports each model's device
  ([#349](https://github.com/MrScripty/Pumas-Library/pull/349)).

### Prepared files

A runtime that keeps prepared copies of a model outside the library, such as
Strata, says so. The model's details then list each prepared set with its
size and a **Remove prepared files** action
([#340](https://github.com/MrScripty/Pumas-Library/pull/340)).

### S3 and import

- **Import from S3**
  ([plan](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/artifact-acquisition/plan.md),
  [#192](https://github.com/MrScripty/Pumas-Library/pull/192),
  [#208](https://github.com/MrScripty/Pumas-Library/pull/208),
  [#219](https://github.com/MrScripty/Pumas-Library/pull/219)):
  - Give an `s3://bucket/prefix`. Pumas recognises the model and publishes
    it exactly as a Hugging Face download would.
  - It works with AWS S3 and S3-compatible stores (MinIO, R2, B2, Wasabi,
    Ceph).
  - Large files download in parallel ranges and resume after a dropped
    connection.
  - Saved S3 sources keep their credentials in the OS keychain.
  - S3 is built into every release.
- **Import via download**
  ([plan](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/import-via-download/plan.md)).
  A local import can now be a download whose bytes are already on disk:
  - Pumas finds the repository and revision the files came from, and
    confirms each file by SHA-256.
  - The record is then the one a download makes.
  - A truncated copy is completed by resuming, not by downloading it again.
  - `reidentify_imported_models` re-identifies existing imports.
- **Library volumes**
  ([ADR 0013](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0013-library-volumes.md)).
  One library can keep model files on more than one drive. A move keeps the
  model's ID, records, links and runtime routes.
- **One secret store**
  ([ADR 0016](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0016-one-secret-store.md)).
  The Hugging Face token, a new saved GitHub token and S3 credentials are
  kept only in the OS keychain, never in a plain-text file.

### For applications that use Pumas

- Every HTTP response carries `Server: Pumas/<version>`.
- Each `/v1/models` entry adds `engine`, capabilities and context
  ([#316](https://github.com/MrScripty/Pumas-Library/pull/316)).
- Gateway answers echo the model ID the client used.
- Loaded models stay routable while a runtime is busy or quiet
  ([#300](https://github.com/MrScripty/Pumas-Library/pull/300),
  [#314](https://github.com/MrScripty/Pumas-Library/pull/314)).
- The desktop contract is generated at build time, so UI builds now need the
  Rust toolchain ([#283](https://github.com/MrScripty/Pumas-Library/pull/283)).

### Removed

- **FLUX.2 Klein 9B KV FP8 on Torch.** Torch no longer serves it, because its
  checkpoint declares no pipeline. Serve FLUX models through
  stable-diffusion.cpp instead.
- **Intel Mac runtime builds**
  ([#323](https://github.com/MrScripty/Pumas-Library/pull/323)). On macOS,
  runtimes run on Apple Silicon only.

## Known limitations

- **Unsigned installers.** Installers are not code-signed or notarized
  (SF-15). Windows SmartScreen and macOS Gatekeeper warn on first launch.
- **stable-diffusion.cpp.** LTX-2.5 video and MiniMax-H3-Image are not
  proven live. Their recipes and requests are unit-tested, but no such model
  has been run, and neither is marked qualified. Whether an empty
  `custom_sigmas` list keeps the sampler's own schedule is also unproven.
  Only FLUX.3 Image Klein is proven live
  ([evidence](https://github.com/MrScripty/Pumas-Library/blob/main/launcher-data/plugins/evidence/sd-cpp-linux-x86_64.json)).
- **stable-diffusion.cpp on Windows and macOS.** Pumas's install, launch,
  health and stop handling is verified in CI against a stub; it has never
  run real sd.cpp or a GPU on these platforms
  ([#397](https://github.com/MrScripty/Pumas-Library/pull/397);
  [Windows evidence](https://github.com/MrScripty/Pumas-Library/blob/main/launcher-data/plugins/evidence/sd-cpp-windows-x86_64.json),
  [macOS evidence](https://github.com/MrScripty/Pumas-Library/blob/main/launcher-data/plugins/evidence/sd-cpp-macos-aarch64.json)).
  Hosted CI runners have no GPU, so no real build or model is downloaded
  there. Older upstream releases whose Windows CPU build is split by
  instruction set list no Windows CPU build.
- **llama.cpp on Windows and macOS**
  ([report](https://github.com/MrScripty/Pumas-Library/blob/main/docs/plans/release-0.9.0/reports/llama-cpp-windows-macos.md)):
  - It has never generated on a Windows NVIDIA GPU.
  - Metal has run only in a CI virtual machine, not on real Apple silicon.
  - The Vulkan, ROCm and SYCL builds are listed but have not been run.
- **trellis.cpp on Windows.** It has never generated on a real Windows GPU.
  Windows CI and Linux live generation pass.
- **Nunchaku.** The Torch Nunchaku SVDQuant path is unit-tested and refuses
  with reasons, but has not yet generated an image with the Nunchaku extra
  installed.
- **Strata** ([#385](https://github.com/MrScripty/Pumas-Library/pull/385)):
  - It has run live only on Linux x86-64 with an NVIDIA GPU.
  - On Windows and macOS, Pumas's handling is verified in CI against a
    stub. Strata has never run there on real Strata or a GPU.
  - On Linux ARM64 only the package selection is checked; no CI host is
    ARM64.
  - AMD (HIP) GPUs on Linux are refused with the reason: Pumas chooses
    their build, but ROCm support is deferred. Pumas does not detect AMD
    GPUs on Windows, or Intel (SYCL) GPUs anywhere.
  - Loop adapters are not offered.
- **Community Tokens on Windows, macOS and Linux arm64.** Pumas installs
  ct-agent from upstream's published GitHub releases on Linux, Windows and
  macOS (Apple Silicon), on x86_64 and arm64. It lists every release,
  installs any of them, and checks each against GitHub's digest and the
  release's `SHA256SUMS`. Upstream has not published a release yet, so
  these variants wait, with the reason "Waiting for upstream's first
  published ct-agent release". Linux x86_64 shares meanwhile from a build of
  upstream `main`. Pumas's Windows side (secret handles, the Ctrl-Break
  drain, the process tree) is checked by a Windows CI end-to-end check, so
  on the platforms Pumas ships a release needs only its evidence
  ([#365](https://github.com/MrScripty/Pumas-Library/pull/365),
  [#380](https://github.com/MrScripty/Pumas-Library/pull/380)).
- **Runtimes that Pumas does not manage on some platforms.** Pumas refuses
  these profiles, with the reason:
  - Basalt on macOS. Basalt publishes no macOS build.
  - trellis.cpp on macOS.
  - Ollama on Intel Macs.
- **Managed Ollama on Apple Silicon** is proven only by macOS CI. No Mac
  host was available.
- **Managed Ollama on Windows**
  ([#399](https://github.com/MrScripty/Pumas-Library/pull/399)). Pumas's
  install, launch, health and stop handling is verified in Windows CI against
  a stub; it has never been run on real Ollama or a GPU. The CI runners are
  x64: arm64 is covered by the archive selection tests only. Upstream's ROCm
  and MLX add-ons are not offered.
- **Intel Macs.** Runtime builds are no longer offered.
- **Import resume.** A truncated file has been resumed live only at 1 MB.
  Larger resumes are covered by simulated tests.
- **Calm GUI.** It has had no screen-reader pass, and there is no light-theme
  screenshot of the engine page.
- **Engines on search results.** Find models lists the engines a result
  may run on as plain text from a fixed format table. It does not yet check
  the model's task, and it does not mark choices already in your library
  ([#357](https://github.com/MrScripty/Pumas-Library/issues/357)).
- **Torch text output.** Torch text `usage` is placeholder data and
  `finish_reason` is always `"stop"` (SF-07).

## Downloads

Sixteen files are published, for Linux x86_64, Windows x86_64 and macOS
ARM64, with the names of 0.8.2. They are listed in the
[artifact plan](https://github.com/MrScripty/Pumas-Library/blob/main/scripts/release/artifact-plan.json).
"Inference" builds include the inference plugins. No build includes a
runtime. The full and no-inference installers share a product name, so
install only one of them per machine.

The release also carries:

- `PumasLibrary_0.9.0_Checksums_SHA256.txt`, the SHA-256 of every other file;
- `PumasLibrary_0.9.0_ThirdPartyNotices.txt`;
- `LICENSE.txt`;
- one `.spdx.json` inventory per download.

That makes 35 assets in all. The release no longer carries a provenance
(`_Provenance.jsonl`) file.

The full list of changes is in the
[changelog](https://github.com/MrScripty/Pumas-Library/blob/main/CHANGELOG.md).
