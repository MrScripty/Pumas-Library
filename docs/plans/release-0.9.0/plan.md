# Plan: Release v0.9.0

**Plan status:** `Active`

**Target:** v0.9.0, the next minor release after 0.8.2 (published 2026-12-01
as a full release marked Latest).

**Scope:** set by the owner on 2026-12-01, extended on 2026-12-03 with
stable-diffusion.cpp and Strata, and on 2026-12-09 with llama.cpp on Windows
and macOS, Qwen4-35B-A3B, MiniMax-H3-Image and LTX-2.5 (no split to 0.9.1).
This plan owns only the release target. Each row points to the plan, ADR or pull request that owns the work and its
acceptance evidence. This plan does not repeat or replace their claims.

**Objective acceptance status:** `pending`. 0.9.0 ships when every gating row
is `satisfied` or `accepted` and the release-artifact claim R-REL passes.

**Composed-design review:** `not-applicable`. This plan is a release index and
owns no design. Each owning plan carries its own review.

**Current phase:** refreshed 2026-12-18 against `main` at `8655e416`. The
latest green `main` Build is
[50294039780](https://github.com/MrScripty/Pumas-Library/actions/runs/50294039780)
(push, `cafe910b`). The Build on `8655e416`
([50296395496](https://github.com/MrScripty/Pumas-Library/actions/runs/50296395496))
failed only because GitHub gave one macOS job no runner. The owner settled
the open decisions on 2026-12-18 (below) and put calm GUI M6 in scope.
Qwen4 is proven live. All feature work has merged: sd.cpp ([#235], [#256])
at `8193bca9`, and calm GUI M6 ([#356]) at `d8fbd0c8`. The rehearsal's
Windows test fixes ([#354], [#358]) and the flaky download tests ([#362])
merged by `2cb5d083`.

The version bump ([#360]) merged at `8c279f42`. The Community Tokens
upstream build ([#368]) merged after it at `dec7b1e6`; its CHANGELOG entry is
already under `[0.9.0]` and it changes no version, so the bump still covers
every change. The vLLM and SGLang plugins ([#369]) merged at `da206260` with
the owner's approval. Their CHANGELOG entry moved from `[Unreleased]` into
`[0.9.0]`. The Sharing redesign ([#363]) merged at `e48fd0a5`, its entry
under `[0.9.0]`.

**Exactly one next slice:** run the final candidate rehearsal on `main` and
the release-artifact check, then the owner's tag.

## Owner decisions (2026-12-18)

- **R-IMPORT:** A2b is accepted on the 1 MB live resume plus the simulated
  tests ([plan](../import-via-download/plan.md)).
- **R-LLAMA-XPLAT:** L5 (no run on a Windows NVIDIA GPU) and L6 (Metal only
  in a CI VM) are accepted as known limitations, since no such hardware is
  available ([report](reports/llama-cpp-windows-macos.md)).
- **R-STRATA:** [ADR 0012](../../adr/0012-strata-runtime.md) is accepted.
- **R-GUI:** the owner reviewed the calm GUI on the real library and accepts
  it for 0.9.0. The screen-reader pass (A6) and the light-theme engine page
  screenshot (A7) do not gate ([plan](../calm-gui/plan.md)).
- **R-SDCPP:** LTX-2.5 and MiniMax-H3-Image ship without a live proof.
  FLUX.3 Image Klein is proven live ([#235]).
- **R-QWEN4:** the owner ran Qwen4 on llama.cpp and it works. An agent run
  through Pumas with expert offload is recorded beside it
  ([report](reports/qwen4-llama-cpp-moe-offload.md)).

## Remaining before the tag

Code:

- [x] **R-SDCPP:** [#235] and [#256] merged on 2026-12-18 (`main` at
  `8193bca9`).
- [x] [#354] merged (`ed358091`): the candidate rehearsal found an sd.cpp
  test that cannot pass on Windows (below).
- [x] **R-GUI:** calm GUI M6, the Find models result rows ([#356], merged
  2026-12-18; CG-I5 in the [calm GUI issues](../calm-gui/issues.md),
  closed). Its follow-up, task-aware engines for search results and run
  options (CG-I8, CG-I9, [#357]), merged in [#387].

Release:

- [x] [#358] merged (`b78986b7`): the second rehearsal on `ed358091`
  ([50428124779](https://github.com/MrScripty/Pumas-Library/actions/runs/50428124779))
  got past the [#354] fix. It then failed in Rust release (windows-2025) on
  three more unix-only sd.cpp tests in `pumas-library`, which [#358] fixes;
  every other job passed.
- [x] [#362] merged (`2cb5d083`), closing [#359]: two `pinned_recovery_*`
  download tests flaked because their fixture's repository tree named the
  cache key (`repo@commit`), which the worker's pinned revalidation refuses
  when it runs before the test's assertion.
- [x] [#390] merged (`fed373f0`): the release no longer carries the
  in-toto provenance file, so a candidate has 35 assets.
- [x] [#397] merged (`f3b10746`): stable-diffusion.cpp on Windows and macOS.
- [x] [#385] merged (`443432d6`): any published Strata release installs on
  Linux (x86-64 and ARM64), Windows and Apple silicon macOS.
- [x] [#415] merged (`0570eb61`): sharing stops, instead of restarting, when
  the network refuses ct-agent as too old (`unsupported_version`).
- [x] [#417] merged (`e91cabbb`): the side rail scrolls in a short window.
  The rehearsal on `0570eb61`
  ([51378781141](https://github.com/MrScripty/Pumas-Library/actions/runs/51378781141))
  found it: Rust release (windows-2025) GUI acceptance failed because the
  13-button rail overflowed the 720 px window. The same run also hit a test
  race in `a_usage_save_that_failed_is_tried_again_on_the_next_event`, fixed
  by [#416] (test only, merged `89ad984e`). The run was cancelled.
- [x] [#418] merged (`292d49b5`), part of [#386]: installer messages shared
  by several runtimes take the runtime's name from its plugin manifest.
  Literal names remain in single-runtime installer code. It is the last
  0.9.0 code PR.
- [x] [#419] merged (`e83d10d5`, tests only): the rehearsal on `292d49b5`
  ([51411173692](https://github.com/MrScripty/Pumas-Library/actions/runs/51411173692))
  failed in Rust release (windows-2025) on two `python_server` tests that
  expected `/` paths, and twice in Rust quality on
  `http_elapsed_budget_zero_preserves_gated_success`, whose one-second limit
  was too tight for a slow runner disk. [#419] fixes both tests.
- [x] Run the final candidate rehearsal (workflow_dispatch Build with
  candidates) on the final `main`, `e83d10d5`:
  [51437665107](https://github.com/MrScripty/Pumas-Library/actions/runs/51437665107)
  (2026-12-23). Its first attempt had no real failure, Rust release
  (windows-2025) GUI acceptance included. macOS jobs that got no runner
  ("not acquired by Runner") were rerun. This pull request merges only after
  the run passes and the candidate passes the 35-asset check
  (`check-artifacts.mjs release-candidate release-assets`). Earlier
  rehearsals, for the record: the rehearsal on `8193bca9`
  ([50387601771](https://github.com/MrScripty/Pumas-Library/actions/runs/50387601771),
  2026-12-18) passed every job, macOS included, except **Rust release
  (windows-2025)**. There, `image_layers_keep_the_server_and_honour_whiteouts`
  (from [#235]) failed: it builds symbolic links, and the installer refuses
  those off unix because the sd.cpp image build is Linux-only. [#354] runs the
  test on unix only. The run uploaded 14 of the 16 release files (both full
  Windows installers are missing) and assembled no candidate.
- [x] Merge [#360], the version bump to 0.9.0 (root, frontend, Electron and
  `packages/desktop-contract` `package.json`, `rust/Cargo.toml`,
  `rust/Cargo.lock`, CHANGELOG `[Unreleased]` to `[0.9.0]`)
  ([RELEASING.md](../../../RELEASING.md)). Merged at `8c279f42`. [#368]
  merged after it with its CHANGELOG entry under `[0.9.0]`. The rehearsal
  started on `8c279f42`
  ([51008863196](https://github.com/MrScripty/Pumas-Library/actions/runs/51008863196))
  was cancelled because it did not include [#368]. The rehearsal on
  `da8781d4`
  ([51021216716](https://github.com/MrScripty/Pumas-Library/actions/runs/51021216716))
  was cancelled at attempt 4 because it did not include [#369]. Every job
  that got a runner passed, including Rust release (windows-2025), the
  macOS packages and the other macOS QA jobs. Rust release tests (macos-15)
  and Native QA (macos-15, torch) found no hosted macOS arm64 runner in
  attempts 1 to 3 ("not acquired by Runner … even after multiple
  attempts"), which is GitHub capacity, not a test failure.
- [ ] Release notes: draft in [release-notes-draft.md](release-notes-draft.md)
  ([#353]), drawn from CHANGELOG `[Unreleased]` and the known limitations
  below; the owner reviews it. Then tag; run the release-artifact check on the draft
  (R-REL, SF-05).

Done since 2026-12-17: the Qwen4 live run (R-QWEN4), and the owner's
decisions on R-IMPORT, R-LLAMA-XPLAT, R-STRATA, R-GUI and R-SDCPP (above).

## Acceptance

Status values: `pending` (work not merged), `in review` (open PR),
`verifying` (merged; the owning plan has not yet recorded its last claim),
`satisfied` (the owning plan records it), `accepted` (owner decision).

| ID | 0.9.0 requires | Owning plan and claim | Gating | Status and evidence |
| --- | --- | --- | --- | --- |
| R-IMPORT | Import via download is accepted, including A2b: a truncated local file is completed by resuming, not refetching | [Import via download](../import-via-download/plan.md) | Yes (A2b gating, owner decision 2026-12-09: "the point of importing is that you dont need to download what is already on disk") | `accepted` (owner decision 2026-12-18: A2b on the simulated tests and the 1 MB live resume). S1–S8 merged ([#190], [#209]); [#212], [#221] and [#238] fixed naming, Windows handle release and classification. A2b/S4b merged in [#273] (2026-12-11). The plan records A1–A5 satisfied (import-source tests rechecked 2026-12-17 on `dd59f2f5`). |
| R-RERANK | Rerankers and embedders are accepted | Rerank and embed runtimes plan, accepted (A1–A8) and retired in [#184]. Decision: [ADR 0006](../../adr/0006-derived-ranking-heads.md). Ledger in Git history (`git log -- docs/plans/rerank-embed-runtimes`) | Yes | `satisfied` ([#184], merged 2026-12-02). Recheck on the release candidate's source. |
| R-MODALITY | Modality primitives are closed | Modality primitives plan, closed and deleted in `d6654a0e` (merged with [#191]). Its open JSON-result decision moved to [ADR 0005](../../adr/0005-modality-primitives.md) | Yes | `satisfied` ([#191]) |
| R-AUDIO | End-to-end audio: speech to text and text to speech | [Audio end to end](../audio-end-to-end/plan.md) | Yes | `satisfied`. [#191] and [#207] merged. The plan records A1–A4 satisfied live and locally, and A5 satisfied on 2026-12-17 (green `main` Build 50167768115; 272 model-operations, gateway and artifact tests pass on `dd59f2f5`). The plan is `Accepted`. |
| R-VIDEO-3D | End-to-end video and 3D | [Video and 3D](../video-and-3d/plan.md), [ADR 0010](../../adr/0010-video-and-3d-modalities.md) | Yes | `satisfied`. [#180], [#181], [#183], [#188], [#198], [#229] and [#234] merged. The plan records A1–A8 satisfied and A9 satisfied on 2026-12-17 (same evidence as R-AUDIO). The plan is `Accepted`. Limitations are listed below. |
| R-S3 | S3 can download models from real S3 object stores | [Artifact acquisition](../artifact-acquisition/plan.md), gate AQ-S3 | Yes | `accepted` (owner decision 2026-12-01 on the anonymous AWS and MinIO runs; recorded in [#210]). Delivered by [#192], [#208] and [#219]. |
| R-TORCH | Torch cross-platform runtime management is accepted | [Torch cross-platform runtime management](../torch-cross-platform-runtime-management/plan.md) | Yes | `satisfied`. Accepted 2026-12-01 with [#189]; X7 is deferred with an owner and trigger. Later fixes: [#201], [#225], [#231] and [#239]. |
| R-BASALT | Managed Basalt runtime | [Basalt runtime](../basalt-runtime/plan.md) | Yes | `satisfied` ([#173], merged 2026-12-02; the plan records Accepted, acceptance satisfied) |
| R-SDCPP | stable-diffusion.cpp managed runtime: FLUX.3 Image Klein Q8, LTX-2.5 video, and MiniMax-H3-Image (Q8, int8 and fp8, with reference images and a selectable sampler and scheduler), each with a live proof | [#235] (ADR 0011 in that PR), [#256] (sampler and scheduler options; MiniMax-H3-Image by declaration) | Yes | `verifying`. [#235] and [#256] merged on 2026-12-18; the candidate rehearsal found one Windows-only test failure, fixed by [#354]. FLUX.3 Image Klein Q8 is proven live in [#235] (2026-12-17, RTX 5090 Laptop GPU: resident and split placements). Owner decisions: LTX-2.5 stays in 0.9.0 (2026-12-09); LTX-2.5 and MiniMax-H3-Image ship without a live proof (2026-12-18, known limitation). |
| R-LLAMA-XPLAT | llama.cpp runs as a managed runtime on Windows and macOS | [Report: llama.cpp on Windows and macOS](reports/llama-cpp-windows-macos.md), [#269] | Yes | `accepted` (owner decision 2026-12-18: L5 and L6 are known limitations; no hardware). [#269] merged 2026-12-11, with [#240], [#277], [#278] and [#281]. The report records L1–L4 satisfied (installs, dedicated and router serving, kill cleanup on Windows and macOS CI, no Linux CUDA regression). |
| R-QWEN4 | Qwen4-35B-A3B GGUF serves on the latest llama.cpp (v1.x tags) with MoE expert offload | [#240] (CUDA builds bring their own CUDA libraries; versioned release listing), [#252] (offload MoE expert weights instead of whole layers). Live evidence: [report](reports/qwen4-llama-cpp-moe-offload.md) | Yes | `satisfied`. [#240] and [#252] merged on 2026-12-10; [#277] lists every stable llama.cpp release. Owner evidence: the owner ran Qwen4 on llama.cpp and it works. Agent run 2026-12-18 ([report](reports/qwen4-llama-cpp-moe-offload.md)): the owner's UD-Q4_K_M served through Pumas on a dedicated llama.cpp profile in GPU mode, and Pumas chose `--n-cpu-moe 25` by itself. On the newest stable llama.cpp, v1.2.0 (`+cuda-13`, build 13368, installed through Pumas), it generated 35.2 tokens/s and processed a 3,813-token prompt at 596 tokens/s, with 22,000 MiB peak VRAM (of 22,893 MiB free) and 22.8 GiB peak server RSS. v1.1.1 gave the same placement and 34.1 tokens/s. No model files were downloaded. |
| R-STRATA | Strata as a supported plugin (official release packages) | [#236], [ADR 0012](../../adr/0012-strata-runtime.md) | Yes | `accepted`. [ADR 0012](../../adr/0012-strata-runtime.md) accepted by the owner 2026-12-18. [#236] merged 2026-12-16; it installs official Strata release packages (the fork and looped Qwen3.8-Flash-Next are out of scope). Its live proof served the owner's Qwen4-35B-A3B UD-Q4_K_M on the RTX 5090 through Pumas with official Strata v0.2.31 (77.8 tokens/s, no model files downloaded). |
| R-GUI | The new "calm" GUI | [Calm GUI](../calm-gui/plan.md). Mockups in [docs/mockups/calm-gui](../../mockups/calm-gui/README.md) | Yes | `verifying`. The owner reviewed the calm GUI on the real library and accepts it for 0.9.0 (2026-12-18). A6 (screen reader) and A7 (light engine page) do not gate. [#187], [#227] and [#230] merged, then [#279], [#280], [#288], [#293] and later views. The plan records A3–A5 satisfied (rechecked 2026-12-17 on `dd59f2f5`). M6, the Find models result rows, is accepted ([#356]; CG-I5 closed, 2026-12-18). The follow-up for task-aware engines (CG-I8, CG-I9) is [#357], not gating. |
| R-FOLLOWUP | Standards and audit follow-ups marked gating | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-01 (scoped to the methods the calm GUI calls), SF-02, SF-03, SF-04, SF-05, SF-07 (copy), SF-08 | Yes | `verifying`. Satisfied in the SF table: SF-01 ([#255], with [#249]), SF-02 ([#244]), SF-03 ([#245]), SF-04 ([#243]), SF-07 copy ([#247]) and, since 2026-12-17, SF-08 ([#250]; all six `gui-acceptance-*` jobs green on candidate run [49110128622](https://github.com/MrScripty/Pumas-Library/actions/runs/49110128622)). SF-05 is open until the 0.9.0 draft exists; it closes with R-REL. |
| R-FOLLOWUP-NG | The other follow-ups | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-09 to SF-18, and the SF-07 `usage`/`finish_reason` part | No | — |
| R-DLR | Download-location reconciliation C1/C6 composed probes | [Download-location reconciliation](../download-location-reconciliation/plan.md) | No (shipped in 0.8.0; evidence only) | `pending` (C1 and C6 probes not run) |
| R-REL | The release artifacts carry the assets the artifact plan lists, built from the tagged commit, and the release notes state the known limitations | [RELEASING.md](../../../RELEASING.md), SF-05 (the channel decision, SF-06, is closed: full releases marked Latest) | Yes | `verifying`. The final rehearsal on `e83d10d5` ([51437665107](https://github.com/MrScripty/Pumas-Library/actions/runs/51437665107)) gates this plan's merge, with the 35-asset check on its candidate ([#390] removed the provenance file); the tag follows on `main`. The release-artifact check ([#246]) is on `main`; it passed on the published v0.8.2 (36 assets). [#253] and [#284] fixed the Windows and macOS candidate failures. Candidate rehearsals since: [49110128622](https://github.com/MrScripty/Pumas-Library/actions/runs/49110128622) (`9df3ed81`, 2026-12-13) **assembled a candidate**; [49707543375](https://github.com/MrScripty/Pumas-Library/actions/runs/49707543375) (`bb2f96c7`, 2026-12-16) failed in Rust release (windows-2025); [49760955699](https://github.com/MrScripty/Pumas-Library/actions/runs/49760955699) (`79c7407a`, 2026-12-16) passed every job that ran, but two macOS jobs were never given a runner ("not acquired … after multiple attempts") and were cancelled, so no candidate was assembled. All three commits are in `main`. Pushes to `main` on 2026-12-18 also lost macOS runners once ([50296395496](https://github.com/MrScripty/Pumas-Library/actions/runs/50296395496)) and hit one flaky Rust test, `pinned_recovery_adopts_only_a_tracked_download_for_its_commit` ([50283340719](https://github.com/MrScripty/Pumas-Library/actions/runs/50283340719): `Error`, expected `Queued`). The rehearsal on `8193bca9` ([50387601771](https://github.com/MrScripty/Pumas-Library/actions/runs/50387601771), 2026-12-18) got every macOS runner but failed in Rust release (windows-2025) on an sd.cpp test that cannot pass off unix; [#354] fixes the test. Later rehearsals are listed under Remaining before the tag. |

Not in 0.9.0: [runtime installations and model adapters](../runtime-installations-and-model-adapters/plan.md)
(R1 is gated by AQ-HTTP), the shared/bulk
[HF discovery cache](../hf-discovery-cache/readiness.md), and Looped
Qwen3.8-Flash-Next. The [unified inference gateway](../../brief/unified-inference-gateway.md)
as a whole stays out, but parts of it landed (below).

## Landed beyond the original scope

These merged during 0.9.0 work without a gating row. Each carries its own
evidence in its PR; the release notes should list them.

- **Plugin system, phase 1** ([ADR 0014](../../adr/0014-inference-backend-plugin-system.md)):
  manifest schema, registry and embedded manifests, merged as one phase in
  [#328] (from [#325], [#326], [#327]; with [#323], Intel Mac runtime builds
  dropped, and [#324], verified Torch records as evidence).
- **Community Tokens connector** (ADR 0017, proposed in [#320]): connector
  listener and token secret kind [#339], connector manifest kind and
  `get_connectors` [#341], connector supervisor and enrolment/sharing RPC
  [#344], the Sharing view [#346], truthful connector status [#348].
- **Gateway:** loaded models stay routable while runtimes are quiet or busy
  [#300]; partial `/v1/models`, late reload settling and separate artifact
  admission [#314]; the `Server: Pumas` header and engine, capabilities and
  context in `/v1/models` [#316]; parallel requests as a run option [#298];
  saved inference settings on every runtime [#291].
- **Runtime presets:** a default preset is created when a runtime is
  installed [#337]; presets use only the devices the installed build runs
  [#345] and an optional per-model device on `/v1/models` and the
  connector list [#349].
- **Prepared files:** show and remove a model's prepared files [#340].
- **Ollama on macOS:** upstream's darwin archive on Apple Silicon [#336];
  managed Ollama offered on Apple Silicon Macs [#343].
- **Ollama on Windows:** managed Ollama offered on Windows (upstream's
  standard zips); verified in Windows CI against a stub only [#399].
- **stable-diffusion.cpp on Windows and macOS:** installs and launches on
  Windows x64 and Apple silicon macOS; verified in Windows and macOS CI
  against a stub only, with fixtures and no download [#397].
- **Work labels:** runtime-neutral generation work labels [#338];
  `mesh_generation` in the `/v1/models` labels [#342].
- Also: library volumes ([ADR 0013](../../adr/0013-library-volumes.md),
  [#285], [#287], [#292]); one secret store in the OS keychain
  ([ADR 0016](../../adr/0016-one-secret-store.md), [#296]); download resume
  and progress fixes ([#251], [#289], [#295], [#297], [#299], [#311]); the
  desktop contract generated at build time ([#283]).

## Known limitations for the release notes

- **Nunchaku:** live generation through the Torch Nunchaku adapter is still
  pending. [#239] made Nunchaku declaration-driven.
- **trellis.cpp on Windows:** never generated on a real Windows GPU. Windows CI
  and Linux live generation pass ([#229]; video-and-3d S5b). No Windows GPU
  machine is available.
- **llama.cpp on Windows and macOS** ([#269]): never generated on a Windows
  NVIDIA GPU (L5), and Metal ran only in a CI VM, not on real Apple silicon
  (L6). The owner accepted both as known limitations on 2026-12-18; no such
  hardware is available. The Vulkan, ROCm and SYCL builds are listed but
  were not run.
- **Strata:** run live on Linux x86-64 with an NVIDIA GPU only ([#236]);
  Windows and Apple silicon macOS are verified in CI against a stub, and
  Linux ARM64 has only its package selection checked (no ARM64 CI host);
  none has run on real Strata or a GPU there
  ([#385](https://github.com/MrScripty/Pumas-Library/pull/385)).
- **vLLM and SGLang:** fixture-tested only, with no live install or serve.
  An install whose pip report has a dependency with no SHA-256 is refused.
  Neither runs on Windows or macOS ([#369]).
- **Community Tokens on Windows, macOS and Linux arm64:** ct-agent installs
  from upstream's published releases, and every release variant is
  `planned` until upstream publishes its first release. Linux x86_64 shares
  from a source build of upstream `main` meanwhile. Pumas's Windows side is
  checked by the Windows CI job `community-tokens-windows-e2e` ([#365],
  [#380]).
- **Intel Macs:** runtime builds for Intel Macs are no longer offered
  ([#323]).
- **Basalt and trellis.cpp on macOS:** not managed there; Pumas refuses
  their profiles. Neither publishes a macOS build. Basalt on Windows x64,
  Windows Arm64 and Linux Arm64 is verified in CI against a stub only, and
  has never run on real Basalt or a Blackwell GPU there ([#388](https://github.com/MrScripty/Pumas-Library/issues/388)).
- **Ollama on Intel Macs:** not managed there; Pumas refuses its profiles.
  Managed Ollama is offered on Apple Silicon Macs ([#343]), proven by macOS
  CI only (no Mac host).
- **Ollama on Windows** ([#399]): Pumas's install, launch, health and stop
  handling verified in Windows CI against a stub; never run on real Ollama or
  a GPU. Upstream's ROCm and MLX add-ons are not offered.
- **stable-diffusion.cpp on Windows and macOS** ([#397]): Pumas's install,
  launch, health and stop handling verified in CI against a stub; never run
  on real sd.cpp or a GPU on these platforms.
- **Import A2b:** a truncated file has been resumed live only at 1 MB (owner
  accepted, 2026-12-18).
- **stable-diffusion.cpp:** LTX-2.5 video and MiniMax-H3-Image ship without a
  live proof (owner decision 2026-12-18). FLUX.3 Image Klein is proven live
  ([#235]).
- **Calm GUI:** no screen-reader pass (A6) and no light-theme screenshot of
  the engine page (A7); the owner ruled that neither gates (2026-12-18).
- Carried from 0.8.x: installers are not code-signed or notarized (SF-15).
  Torch text `usage` is placeholder data and `finish_reason` is always
  `"stop"` (SF-07, not gating).

## Open pull requests in scope (2026-12-18)

- Gating: the v0.9.0
  [milestone](https://github.com/MrScripty/Pumas-Library/milestone/1)'s
  open work. [#360] (version bump), [#363], [#368] and [#369] merged. Release notes
  draft: [#353].
- Not for 0.9.0 as they stand: [#320] (ADR 0017 draft; its implementation
  already merged), Dependabot [#310] (TypeScript 7, a major version) and
  [#335] (cargo group).

Merged since the 2026-12-17 refresh: [#313], [#342], [#343], [#345], [#349],
[#350] and [#351].

Merged since the 2026-12-09 refresh: [#240], [#250], [#251], [#252], [#269],
[#273] and [#236] from the previous list, and [#271], [#272], [#276]–[#281],
[#283]–[#285], [#287]–[#301], [#307], [#309], [#311], [#312], [#314]–[#317],
[#319], [#321], [#323]–[#334], [#336]–[#341], [#344], [#346] and [#348].

## Constraints

- The owning plans keep their own acceptance claims, evidence and lifecycle.
  A row here is `satisfied` only when its owning plan records the claim as
  satisfied on the release candidate's source.
- The calm GUI replaces the previous renderer. Rows that depend on GUI
  behavior (SF-01, SF-02, SF-08) are judged against the calm GUI.
- No model downloads beyond what is already in the library. Agents run GPU
  work only when the owner allows it, under `gpu.sh`, and tolerate other
  projects' VRAM use.

## Blockers

- No release candidate has been assembled on `main` since 2026-12-13; the
  final rehearsal (above) must assemble one.

## Re-plan triggers

- The owner adds or removes a scope item.
- An owning plan is superseded or split.
- A gating row is found to need work outside its owning plan.

[#173]: https://github.com/MrScripty/Pumas-Library/pull/173
[#180]: https://github.com/MrScripty/Pumas-Library/pull/180
[#181]: https://github.com/MrScripty/Pumas-Library/pull/181
[#183]: https://github.com/MrScripty/Pumas-Library/pull/183
[#184]: https://github.com/MrScripty/Pumas-Library/pull/184
[#187]: https://github.com/MrScripty/Pumas-Library/pull/187
[#188]: https://github.com/MrScripty/Pumas-Library/pull/188
[#189]: https://github.com/MrScripty/Pumas-Library/pull/189
[#190]: https://github.com/MrScripty/Pumas-Library/pull/190
[#191]: https://github.com/MrScripty/Pumas-Library/pull/191
[#192]: https://github.com/MrScripty/Pumas-Library/pull/192
[#198]: https://github.com/MrScripty/Pumas-Library/pull/198
[#201]: https://github.com/MrScripty/Pumas-Library/pull/201
[#207]: https://github.com/MrScripty/Pumas-Library/pull/207
[#208]: https://github.com/MrScripty/Pumas-Library/pull/208
[#209]: https://github.com/MrScripty/Pumas-Library/pull/209
[#210]: https://github.com/MrScripty/Pumas-Library/pull/210
[#212]: https://github.com/MrScripty/Pumas-Library/pull/212
[#219]: https://github.com/MrScripty/Pumas-Library/pull/219
[#221]: https://github.com/MrScripty/Pumas-Library/pull/221
[#225]: https://github.com/MrScripty/Pumas-Library/pull/225
[#227]: https://github.com/MrScripty/Pumas-Library/pull/227
[#229]: https://github.com/MrScripty/Pumas-Library/pull/229
[#230]: https://github.com/MrScripty/Pumas-Library/pull/230
[#231]: https://github.com/MrScripty/Pumas-Library/pull/231
[#234]: https://github.com/MrScripty/Pumas-Library/pull/234
[#235]: https://github.com/MrScripty/Pumas-Library/pull/235
[#236]: https://github.com/MrScripty/Pumas-Library/pull/236
[#238]: https://github.com/MrScripty/Pumas-Library/pull/238
[#239]: https://github.com/MrScripty/Pumas-Library/pull/239
[#240]: https://github.com/MrScripty/Pumas-Library/pull/240
[#243]: https://github.com/MrScripty/Pumas-Library/pull/243
[#244]: https://github.com/MrScripty/Pumas-Library/pull/244
[#245]: https://github.com/MrScripty/Pumas-Library/pull/245
[#246]: https://github.com/MrScripty/Pumas-Library/pull/246
[#247]: https://github.com/MrScripty/Pumas-Library/pull/247
[#249]: https://github.com/MrScripty/Pumas-Library/pull/249
[#250]: https://github.com/MrScripty/Pumas-Library/pull/250
[#251]: https://github.com/MrScripty/Pumas-Library/pull/251
[#252]: https://github.com/MrScripty/Pumas-Library/pull/252
[#253]: https://github.com/MrScripty/Pumas-Library/pull/253
[#255]: https://github.com/MrScripty/Pumas-Library/pull/255
[#256]: https://github.com/MrScripty/Pumas-Library/pull/256
[#269]: https://github.com/MrScripty/Pumas-Library/pull/269
[#271]: https://github.com/MrScripty/Pumas-Library/pull/271
[#272]: https://github.com/MrScripty/Pumas-Library/pull/272
[#273]: https://github.com/MrScripty/Pumas-Library/pull/273
[#276]: https://github.com/MrScripty/Pumas-Library/pull/276
[#277]: https://github.com/MrScripty/Pumas-Library/pull/277
[#278]: https://github.com/MrScripty/Pumas-Library/pull/278
[#279]: https://github.com/MrScripty/Pumas-Library/pull/279
[#280]: https://github.com/MrScripty/Pumas-Library/pull/280
[#281]: https://github.com/MrScripty/Pumas-Library/pull/281
[#283]: https://github.com/MrScripty/Pumas-Library/pull/283
[#284]: https://github.com/MrScripty/Pumas-Library/pull/284
[#285]: https://github.com/MrScripty/Pumas-Library/pull/285
[#287]: https://github.com/MrScripty/Pumas-Library/pull/287
[#288]: https://github.com/MrScripty/Pumas-Library/pull/288
[#289]: https://github.com/MrScripty/Pumas-Library/pull/289
[#291]: https://github.com/MrScripty/Pumas-Library/pull/291
[#292]: https://github.com/MrScripty/Pumas-Library/pull/292
[#293]: https://github.com/MrScripty/Pumas-Library/pull/293
[#295]: https://github.com/MrScripty/Pumas-Library/pull/295
[#296]: https://github.com/MrScripty/Pumas-Library/pull/296
[#297]: https://github.com/MrScripty/Pumas-Library/pull/297
[#298]: https://github.com/MrScripty/Pumas-Library/pull/298
[#299]: https://github.com/MrScripty/Pumas-Library/pull/299
[#300]: https://github.com/MrScripty/Pumas-Library/pull/300
[#301]: https://github.com/MrScripty/Pumas-Library/pull/301
[#307]: https://github.com/MrScripty/Pumas-Library/pull/307
[#309]: https://github.com/MrScripty/Pumas-Library/pull/309
[#310]: https://github.com/MrScripty/Pumas-Library/pull/310
[#311]: https://github.com/MrScripty/Pumas-Library/pull/311
[#312]: https://github.com/MrScripty/Pumas-Library/pull/312
[#313]: https://github.com/MrScripty/Pumas-Library/pull/313
[#314]: https://github.com/MrScripty/Pumas-Library/pull/314
[#316]: https://github.com/MrScripty/Pumas-Library/pull/316
[#317]: https://github.com/MrScripty/Pumas-Library/pull/317
[#319]: https://github.com/MrScripty/Pumas-Library/pull/319
[#320]: https://github.com/MrScripty/Pumas-Library/pull/320
[#321]: https://github.com/MrScripty/Pumas-Library/pull/321
[#323]: https://github.com/MrScripty/Pumas-Library/pull/323
[#324]: https://github.com/MrScripty/Pumas-Library/pull/324
[#325]: https://github.com/MrScripty/Pumas-Library/pull/325
[#326]: https://github.com/MrScripty/Pumas-Library/pull/326
[#327]: https://github.com/MrScripty/Pumas-Library/pull/327
[#328]: https://github.com/MrScripty/Pumas-Library/pull/328
[#334]: https://github.com/MrScripty/Pumas-Library/pull/334
[#335]: https://github.com/MrScripty/Pumas-Library/pull/335
[#336]: https://github.com/MrScripty/Pumas-Library/pull/336
[#337]: https://github.com/MrScripty/Pumas-Library/pull/337
[#338]: https://github.com/MrScripty/Pumas-Library/pull/338
[#339]: https://github.com/MrScripty/Pumas-Library/pull/339
[#340]: https://github.com/MrScripty/Pumas-Library/pull/340
[#341]: https://github.com/MrScripty/Pumas-Library/pull/341
[#342]: https://github.com/MrScripty/Pumas-Library/pull/342
[#343]: https://github.com/MrScripty/Pumas-Library/pull/343
[#344]: https://github.com/MrScripty/Pumas-Library/pull/344
[#345]: https://github.com/MrScripty/Pumas-Library/pull/345
[#346]: https://github.com/MrScripty/Pumas-Library/pull/346
[#348]: https://github.com/MrScripty/Pumas-Library/pull/348
[#349]: https://github.com/MrScripty/Pumas-Library/pull/349
[#350]: https://github.com/MrScripty/Pumas-Library/pull/350
[#351]: https://github.com/MrScripty/Pumas-Library/pull/351
[#353]: https://github.com/MrScripty/Pumas-Library/pull/353
[#354]: https://github.com/MrScripty/Pumas-Library/pull/354
[#356]: https://github.com/MrScripty/Pumas-Library/pull/356
[#357]: https://github.com/MrScripty/Pumas-Library/issues/357
[#358]: https://github.com/MrScripty/Pumas-Library/pull/358
[#359]: https://github.com/MrScripty/Pumas-Library/issues/359
[#360]: https://github.com/MrScripty/Pumas-Library/pull/360
[#362]: https://github.com/MrScripty/Pumas-Library/pull/362
[#363]: https://github.com/MrScripty/Pumas-Library/pull/363
[#365]: https://github.com/MrScripty/Pumas-Library/pull/365
[#368]: https://github.com/MrScripty/Pumas-Library/pull/368
[#380]: https://github.com/MrScripty/Pumas-Library/pull/380
[#387]: https://github.com/MrScripty/Pumas-Library/pull/387
[#399]: https://github.com/MrScripty/Pumas-Library/pull/399
[#390]: https://github.com/MrScripty/Pumas-Library/pull/390
[#397]: https://github.com/MrScripty/Pumas-Library/pull/397
[#385]: https://github.com/MrScripty/Pumas-Library/pull/385
[#415]: https://github.com/MrScripty/Pumas-Library/pull/415
[#416]: https://github.com/MrScripty/Pumas-Library/pull/416
[#417]: https://github.com/MrScripty/Pumas-Library/pull/417
[#386]: https://github.com/MrScripty/Pumas-Library/issues/386
[#418]: https://github.com/MrScripty/Pumas-Library/pull/418
[#419]: https://github.com/MrScripty/Pumas-Library/pull/419
[#369]: https://github.com/MrScripty/Pumas-Library/pull/369
