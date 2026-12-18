# Plan: Video and 3D, end to end

**Plan status:** `Accepted` (2026-12-17, release sign-off)

**Current phase:** none; A1–A9 are satisfied on `main`.

**Next slice:** none. ADR 0010 and the contracts are the durable record; the
plan can be deleted once 0.9.0 ships. Release notes for 0.9.0 are written by
the release plan from the CHANGELOG `[Unreleased]` entries, and carry the
limitations it lists (trellis.cpp never run on a Windows GPU; refused on
macOS).

**Acceptance status:** `satisfied` (A1–A8 live and simulated; A9 on `main`,
2026-12-17)

**Decision:** [ADR 0010](../../adr/0010-video-and-3d-modalities.md). It builds
on [ADR 0005](../../adr/0005-modality-primitives.md), whose
[plan](https://github.com/MrScripty/Pumas-Library/blob/bf1ddff8bedb3385df11c74ac2df776234208c8a/docs/plans/modality-primitives/plan.md) (deleted in `d6654a0e`) is closed out in parallel by the audio
work. This plan adds primitives to that layer; it does not change the audio or
image primitives.

## Objective

Release 0.9.0 serves video and 3D end to end through the typed model
operations, on this machine's RTX 5090 Laptop GPU (24 GB):

- a VL model answers questions about a video clip;
- a video model generates a clip from text, or from text and an image;
- an image-to-3D model generates a GLB mesh from an image.

The backend owns all of it. The desktop projects it through
`/v1/served-models`, `/v1/model-operations` and `/v1/artifacts`.

## Candidate models

Chosen on 2026-12-01 from current open weights. All are acquired through
Pumas into the library. Check `df` before each download and keep at least
60 GB free afterwards.

| Use | Model | License | Disk | VRAM | Runtime |
| --- | --- | --- | --- | --- | --- |
| Video understanding | Qwen3-VL-2B-Instruct GGUF (Q8_0) and its mmproj | Apache-2.0 | ~3 GB | ~4 GB plus frame tokens | llama.cpp b12099 |
| Video understanding, larger | Qwen3-VL-8B-Instruct GGUF (Q4_K_M) and its mmproj | Apache-2.0 | ~6 GB | ~8 GB plus frame tokens | llama.cpp b12099 |
| Text/image to video | `OzzyGT/LTX-2.3-Distilled-1.1-sdnq-dynamic-int4` (LTX-2.3 22B distilled, SDNQ int4 transformer and text encoder, diffusers format) | LTX-2 Community License (free under $10M annual revenue) | 28 GB | about 15–17 GB peak with model CPU offload (estimate) | Torch, diffusers `LTX2Pipeline`; image-to-video through the sibling `LTX2ImageToVideoPipeline` |
| System-path fixture | `pruna-test/wan-t2v-tiny-random` (random weights) | none stated; test data only | 0.34 GB | small | Torch, diffusers `WanPipeline` |
| Image to 3D (textured) | `ilintar/trellis2-gguf` Q8 (TRELLIS.2 converted to GGUF) | MIT (TRELLIS.2, TRELLIS-image-large, BiRefNet); DINOv3 under the Meta DINOv3 License | 9.4 GB | about 5 GB peak at resolution 1024 | trellis.cpp (managed native runtime) |

Notes:

- Owner decision (2026-12-01): the latest LTX, quantized, replaces Wan2.2,
  which is older and too large here. LTX-2.5 is newer, but no quantized
  LTX-2.5 package loads through diffusers 0.43 by declaration and fits 24 GB:
  its GGUFs hit diffusers#14145 and its diffusers text encoder is bf16 only.
  LTX-2.3 Distilled 1.1 in SDNQ int4 declares its quantization in each
  component's `config.json`. The library's `Lightricks/LTX-2.3-fp8` and
  `-nvfp4` single-file checkpoints (misfiled under `audio/`, a library
  classification issue) are not loadable by diffusers 0.43 (no text encoder,
  per-tensor fp8 scales, nvfp4 without input scales).
- The ADR's generic diffusers adapter is not specific to one model. Any diffusers
  video pipeline whose classes the installed diffusers implements qualifies.
- Owner decision: 3D uses TRELLIS.2 through trellis.cpp, a C++/GGML port.
  It avoids the Python package's CuMesh extension, which fragments meshes on
  sm_120 (CuMesh issue #27), and its 24 GB footprint.
- TripoSG's background remover (`briaai/RMBG-1.4`) carries the Bria license.
  The adapter takes an image with an alpha channel, or runs a declared MIT
  remover (`ZhengPeng7/BiRefNet`) instead.

## Objective acceptance

| ID | Observable criterion | Kind | Environment | Mode | Status | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | `GET /v1/served-models` reports `video` in the modalities of a loaded Qwen3-VL GGUF with its projector, and `chat_generation` accepts `video`. With `ffmpeg` absent from the runtime's `PATH`, `video` is reported unavailable with that reason. | `system` | `required-real` | `automated` | `satisfied` | [S2 report](reports/s2-video-llama-cpp.md) |
| A2 | Qwen3-VL-2B answers a question about a synthetic clip (a red square moving left to right, made with ffmpeg's `lavfi` sources) through `/v1/model-operations`: it names the colour and the direction. | `system` | `required-real` | `automated` | `satisfied` | [S2 report](reports/s2-video-llama-cpp.md) |
| A3 | A video part sent to a text-only or image-only model is refused with `unsupported_modality` naming the declared set. A clip whose bytes do not match its declared container is refused with `invalid_request`. | `contract` | `simulated` | `automated` | `satisfied` | `video_tests.rs`; live container case in the [S2 report](reports/s2-video-llama-cpp.md) |
| A4 | LTX-2.3 (SDNQ int4) generates a clip from a text prompt at a declared size: the result's artifact plays, and `ffprobe` reports the requested width, height and frame count. A streamed request reports monotonic progress before `completed`. | `system` | `required-real` | `automated` | `satisfied` | [S4b report](reports/s4b-ltx-video-generation.md) |
| A5 | LTX-2.3 generates a clip conditioned on an image (`prompt` input with text and image parts). | `system` | `required-real` | `automated` | `satisfied` | [S4b report](reports/s4b-ltx-video-generation.md) |
| A6 | Disconnecting during video generation cancels it at a denoising checkpoint, no artifact is published, and the next request succeeds on the same device. | `system` | `required-real` | `automated` | `satisfied` | [S4b report](reports/s4b-ltx-video-generation.md) |
| A7 | An image-to-3D model generates a GLB from an image: the artifact parses as glTF 2.0 with at least one mesh and nonzero faces, and the result's `vertices` and `faces` match it. Or, if the owner declines the family package, `mesh_generation` is reported unavailable with its reason. | `system` | `required-real` | `automated` | `satisfied` | [S5 report](reports/s5-trellis-mesh-generation.md) |
| A8 | `GET /v1/artifacts/{id}` returns the published bytes with their media type and digest; `DELETE` removes them; an unpublished staging directory is removed at startup. | `integration` | `simulated` | `automated` | `satisfied` | `artifacts.rs` tests; live read and delete in the [S4 report](reports/s4-video-generation.md) |
| A9 | Existing v1 requests, results and stream events are unchanged. The model-operations, vision, consumer and Torch tests pass, except for additive descriptor fields. | `contract` | `simulated` | `automated` | `satisfied` | [#180], [#181], [#183], [#188], [#198], [#229] and [#234] merged. `main` Build [50167768115](https://github.com/MrScripty/Pumas-Library/actions/runs/50167768115) (push, `028ca5c4`) green, including the Torch and consumer jobs. Release sign-off 2026-12-17 on `dd59f2f5`, scratch HOME: `cargo test -p pumas-rpc -- model_operations openai_gateway artifacts runtime_profiles` 272 passed (`video_tests`, `vision_tests`, artifact and gateway tests among them) |

## Scope

In scope: the primitives and grammar in ADR 0010; the llama.cpp video
encoder and readiness; the generic diffusers video adapter; the artifact store
and its routes; streamed generation progress; one image-to-3D adapter; contract,
changelog and release-note updates; live qualification on this machine.

Out of scope: Torch/transformers video understanding; 3D input; durable
generation jobs; frontend work (the GUI agent projects these routes); audio
tracks in generated video.

## Constraints

- Contract v1 changes are additive. Refusals name the declared modalities or
  the specific missing fact.
- No runtime pins. Video needs no new Torch package (diffusers is already in
  the image set; encoding uses the host's ffmpeg). The 3D family package is an
  extra, like Nunchaku.
- No per-model code. Adapters read the package's declarations
  (`model_index.json`, component configs).
- `ffmpeg` and `ffprobe` are host tools. Pumas detects them and does not
  install them.
- Build through `~/.cache/pumas-agents/build-slot.sh`; live GPU sessions through
  `~/.cache/pumas-agents/gpu.sh`; library mutations through
  `~/.cache/pumas-agents/library.sh`.

## Slices

| Slice | Content | Write set | Gate | Status |
| --- | --- | --- | --- | --- |
| S0 | ADR 0010 and this plan | `docs/adr/0010-*`, `docs/plans/video-and-3d/` | Review | Done (#180) |
| S1 | Primitives and grammar: `video` part with container check and budget; `mesh` modality; `video_generation` and `mesh_generation` capabilities, semantic tasks, options and descriptors; `prompt` input; `video_artifact`/`mesh_artifact` outputs and result shapes; `multiple_of` bounds; served-model unavailable-modality reasons; refusals. Generation capabilities report `unsupported_adapter` until S3/S4 | `pumas-rpc` `model_operations*`, `docs/contracts/model-operations-v1.md`, contract schema export | `cargo test -p pumas-rpc model_operations`, schema export | Done (#181) |
| S2 | llama.cpp video: chat encoder packs `input_video`; readiness from the loaded session plus `ffmpeg`/`ffprobe` detection; Live A1–A2 | `model_operations/parts.rs`, `runtime_modalities.rs`, `scripts/acceptance/video_llama_cpp_acceptance.py` | Unit tests, live GPU session | Done (#182) |
| S3 | Artifact store and routes (staging, validation, atomic publish, list, read, delete, startup cleanup) | `pumas-rpc` new `artifacts` module, server routes | Integration tests (A8) | Implemented (#188) |
| S4 | Torch video generation: generic diffusers adapter, private `POST /api/videos/generate` with NDJSON progress, `TorchClient` methods, serving path, gateway projection, streamed progress. Live A4–A6 | `torch-server/`, `pumas-app-manager/src/torch_client.rs`, `serving_torch.rs`, `model_operations*`, Torch protocol contract | Ruff, Python unit tests, `cargo test`, live GPU | Implemented (#188); live pending |
| S4b | Declared quantization (SDNQ backend import from `quant_method`), image-to-video through the sibling pipeline class, `steps`/`guidance` options; `sdnq` joins the Torch image package set; artifact retention (D1). Live A4–A6 on LTX-2.3 SDNQ int4 | `torch-server/`, `resolve_runtime.py` (minimal, coordinated with the Torch agent), `model_operations*`, `artifacts*` | Unit tests, live GPU | Accepted (#188) |
| S5 | Image-to-3D: TRELLIS.2 through a managed trellis.cpp runtime (version-managed install, `trellis_cpp` provider and serving adapter, `mesh_generation` with progress, cancel by restart, memory restart policy), GLB validation into the artifact store. Live A7 | `pumas-core` `trellis_cpp_distribution`, providers and launch specs; `pumas-app-manager` installer; `pumas-rpc` `serving_trellis`, `trellis_runtime`, `model_operations/mesh*`; desktop contract; `scripts/acceptance/mesh_generation_acceptance.py` | Unit tests, clippy, live GPU | Accepted |
| S5b | trellis.cpp serving on Windows: the process owner qualifies trellis.cpp there (kill-on-close Job), plain child paths, a platform-neutral memory reader for the restart policy; macOS stays refused | `pumas-core` process owner, `system::memory`, trellis launch spec; `pumas-rpc` `trellis_runtime`; installer tests; Native QA filters and the live Windows listing step | Windows and Linux CI, live Linux GPU | Implemented (#229). Windows CI and Linux live are satisfied. A real Windows GPU generation is blocked: no Windows GPU machine. [S5b report](reports/s5b-trellis-windows.md) |
| S6 | Docs, changelog, release notes; close the plan | docs | Review | Done: CHANGELOG entries; A9 satisfied 2026-12-17 |

## Decisions pending owner

- **D1, artifact retention: decided** (2026-12-01): auto-evict by age and
  size, with limits from settings and derived defaults; eviction is
  observable (reason and what was evicted), never touches an artifact being
  written or streamed, and delete by id still works. Superseded proposal:
  Generated artifacts are kept until a caller
  deletes them; Pumas evicts nothing. Alternative: a byte budget the user sets,
  evicting the oldest. Reversible: eviction can be added later.
- **D2, 3D: decided.** TRELLIS.2 through trellis.cpp (MIT, a C++/GGML port
  with prebuilt CUDA binaries and Q8/Q4 GGUFs) as a managed native runtime
  like llama.cpp, with its own provider adapter, instead of a Torch extra.
  This avoids compiled Python extensions and nvdiffrast. Implemented and
  accepted live in S5. Superseded proposal: TripoSG (MIT, shape only, 8 GB) as a Torch install extra built from
  its published repository, whose current commit the install records (a record,
  not a pin). TRELLIS.2 (textured) waits for the sm_120 CuMesh fix. If the owner
  declines executing family code, `mesh_generation` stays unavailable with
  `unsupported_adapter` and 3D is cut from 0.9.0.
- **D3, durable generation jobs.** 0.9.0 streams progress over the request and
  cancels on disconnect. Detached jobs that survive the GUI closing are
  deferred.
- **D4, text-to-3D.** It is a two-operation composition by the caller
  (`image_generation` then `mesh_generation`), not a Pumas pipeline.
- **D5, output encoding.** The sidecar encodes clips with the host's
  `ffmpeg` (the same host tool llama.cpp needs for video input): H.264 MP4
  when the host build has libx264, VP9 WebM otherwise; the result's
  `media_type` says which. Pumas bundles no encoder, so it ships no GPL or
  patent-encumbered codec, and the Torch install gains no package.
- **D6, primitive name.** The 3D primitive is `mesh` (glTF binary), not `3d`.

## Re-plan triggers

- llama.cpp's video part shape or readiness reporting differs from the ADR on
  b12099 (S2 live check).
- LTX-2.3 SDNQ int4 does not load or fit on the 24 GB GPU with CPU offload.
- The owner rejects D1 or D2.
- The audio work changes the shared primitive layer's shape.

## Links

- [Execution ledger](execution-ledger.md)
- Contracts: [model operations](../../contracts/model-operations-v1.md),
  [Torch provider protocol](../../contracts/torch-provider-protocol.md),
  [generation lifetime](../../contracts/generation-lifetime.md).

[#180]: https://github.com/MrScripty/Pumas-Library/pull/180
[#181]: https://github.com/MrScripty/Pumas-Library/pull/181
[#183]: https://github.com/MrScripty/Pumas-Library/pull/183
[#188]: https://github.com/MrScripty/Pumas-Library/pull/188
[#198]: https://github.com/MrScripty/Pumas-Library/pull/198
[#229]: https://github.com/MrScripty/Pumas-Library/pull/229
[#234]: https://github.com/MrScripty/Pumas-Library/pull/234
