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

**Current phase:** refreshed 2026-12-17 against `main` at `dd59f2f5` (the
latest green `main` Build is
[50167768115](https://github.com/MrScripty/Pumas-Library/actions/runs/50167768115),
push, `028ca5c4`). All feature work has merged except sd.cpp. Audio and video
and 3D are satisfied; import, GUI, the gating follow-ups, llama.cpp on
Windows and macOS, Qwen4 and Strata are merged and wait on a live proof, code
or an owner decision listed below.

**Exactly one next slice:** rebase sd.cpp ([#235], [#256]) onto `main` and
take it out of draft. Everything else that remains is a live proof or an
owner decision, which can run beside it.

## Remaining before the tag

Code:

- [ ] **R-SDCPP:** rebase [#235] and [#256] onto `main` (both drafts, 162
  commits behind), take them out of draft, pass CI and the download-safety
  review, merge.
- [ ] **R-GUI:** calm GUI M6, the Find models result rows (CG-I5 in the
  [calm GUI issues](../calm-gui/issues.md)).

Live proofs (GPU or network; agents do not run them while the GPU is shared
and the no-download rule holds):

- [ ] **R-SDCPP:** FLUX.3 Image Klein Q8, LTX-2.5 and MiniMax-H3-Image
  (Q8, int8, fp8, with reference images and a chosen sampler and scheduler)
  generate on the RTX 5090. FLUX.3 is in the library (owner, 2026-12-17).
  This refresh did not read the real library, so whether LTX-2.5 and
  MiniMax-H3-Image are there is unchecked; any that are not need a download
  the owner allows, or an owner decision to ship without its proof.
- [ ] **R-QWEN4:** Qwen4-35B-A3B serves on the latest llama.cpp with MoE
  expert offload ([#252]) on the RTX 5090. The owner's UD-Q4_K_M build is
  already in the library ([#236] served it through Strata), so this needs
  GPU time only, no download.
- [ ] **R-IMPORT A2b:** a larger truncated file resumed against the real Hub.
  This fetches the missing bytes, so it needs the owner to allow the
  download, or to accept the tiny-file live proof (owner decision below).

Owner decisions:

- [ ] **R-IMPORT:** accept A2b on the simulated tests plus the 1 MB live
  file, or name a file whose remainder may be downloaded.
- [ ] **R-LLAMA-XPLAT:** accept L5 (no Windows NVIDIA GPU run) and L6
  (Metal only in a CI VM) as known limitations, as was done for trellis.cpp
  on Windows.
- [ ] **R-STRATA:** accept [ADR 0012](../../adr/0012-strata-runtime.md)
  (still `Proposed`); the live proof is in [#236].
- [ ] **R-GUI:** review the calm GUI on the real library (A1, A2), and say
  whether the screen-reader pass (A6) and the light engine page (A7) gate.
- [ ] **R-SDCPP:** if LTX-2.5 or MiniMax-H3-Image cannot be proven live,
  ship them unproven, drop them, or allow the downloads.

Release:

- [ ] Rerun the candidate rehearsal (workflow_dispatch Build with
  candidates) on `main` once the rows above are settled; the last two on
  `main` lineage are below under R-REL.
- [ ] Write the release notes from CHANGELOG `[Unreleased]` with the known
  limitations below; tag; run the release-artifact check on the draft
  (R-REL, SF-05).

## Acceptance

Status values: `pending` (work not merged), `in review` (open PR),
`verifying` (merged; the owning plan has not yet recorded its last claim),
`satisfied` (the owning plan records it), `accepted` (owner decision).

| ID | 0.9.0 requires | Owning plan and claim | Gating | Status and evidence |
| --- | --- | --- | --- | --- |
| R-IMPORT | Import via download is accepted, including A2b: a truncated local file is completed by resuming, not refetching | [Import via download](../import-via-download/plan.md) | Yes (A2b gating, owner decision 2026-12-09: "the point of importing is that you dont need to download what is already on disk") | `verifying`. S1–S8 merged ([#190], [#209]); [#212], [#221] and [#238] fixed naming, Windows handle release and classification. A2b/S4b merged in [#273] (2026-12-11). The plan records A1–A5 satisfied, and A2b satisfied on the simulated tests and a 1 MB live file (rechecked 2026-12-17: the import-source tests pass on `dd59f2f5`). Missing: the larger live file, which needs a download, or the owner accepting the evidence as it stands. |
| R-RERANK | Rerankers and embedders are accepted | Rerank and embed runtimes plan, accepted (A1–A8) and retired in [#184]. Decision: [ADR 0006](../../adr/0006-derived-ranking-heads.md). Ledger in Git history (`git log -- docs/plans/rerank-embed-runtimes`) | Yes | `satisfied` ([#184], merged 2026-12-02). Recheck on the release candidate's source. |
| R-MODALITY | Modality primitives are closed | Modality primitives plan, closed and deleted in `d6654a0e` (merged with [#191]). Its open JSON-result decision moved to [ADR 0005](../../adr/0005-modality-primitives.md) | Yes | `satisfied` ([#191]) |
| R-AUDIO | End-to-end audio: speech to text and text to speech | [Audio end to end](../audio-end-to-end/plan.md) | Yes | `satisfied`. [#191] and [#207] merged. The plan records A1–A4 satisfied live and locally, and A5 satisfied on 2026-12-17 (green `main` Build 50167768115; 272 model-operations, gateway and artifact tests pass on `dd59f2f5`). The plan is `Accepted`. |
| R-VIDEO-3D | End-to-end video and 3D | [Video and 3D](../video-and-3d/plan.md), [ADR 0010](../../adr/0010-video-and-3d-modalities.md) | Yes | `satisfied`. [#180], [#181], [#183], [#188], [#198], [#229] and [#234] merged. The plan records A1–A8 satisfied and A9 satisfied on 2026-12-17 (same evidence as R-AUDIO). The plan is `Accepted`. Limitations are listed below. |
| R-S3 | S3 can download models from real S3 object stores | [Artifact acquisition](../artifact-acquisition/plan.md), gate AQ-S3 | Yes | `accepted` (owner decision 2026-12-01 on the anonymous AWS and MinIO runs; recorded in [#210]). Delivered by [#192], [#208] and [#219]. |
| R-TORCH | Torch cross-platform runtime management is accepted | [Torch cross-platform runtime management](../torch-cross-platform-runtime-management/plan.md) | Yes | `satisfied`. Accepted 2026-12-01 with [#189]; X7 is deferred with an owner and trigger. Later fixes: [#201], [#225], [#231] and [#239]. |
| R-BASALT | Managed Basalt runtime | [Basalt runtime](../basalt-runtime/plan.md) | Yes | `satisfied` ([#173], merged 2026-12-02; the plan records Accepted, acceptance satisfied) |
| R-SDCPP | stable-diffusion.cpp managed runtime: FLUX.3 Image Klein Q8, LTX-2.5 video, and MiniMax-H3-Image (Q8, int8 and fp8, with reference images and a selectable sampler and scheduler), each with a live proof | [#235] (ADR 0011 in that PR), [#256] (sampler and scheduler options; MiniMax-H3-Image by declaration) | Yes | `in review`. Both are still drafts, 162 commits behind `main`; [#256] is stacked on [#235]. They predate the plugin manifests ([#328]), the secret store ([#296]) and runtime presets ([#337]), so the rebase is real work. Owner decision 2026-12-09: LTX-2.5 stays in 0.9.0. No live proof has run. |
| R-LLAMA-XPLAT | llama.cpp runs as a managed runtime on Windows and macOS | [Report: llama.cpp on Windows and macOS](reports/llama-cpp-windows-macos.md), [#269] | Yes | `verifying`. [#269] merged 2026-12-11, with [#240], [#277], [#278] and [#281]. The report records L1–L4 satisfied (installs, dedicated and router serving, kill cleanup on Windows and macOS CI, no Linux CUDA regression). L5 (generation on a Windows NVIDIA GPU) is `blocked`: no such machine. L6 (real Apple silicon) is `partial`: Metal ran only in the `macos-15` VM. Closing the row needs an owner decision to accept L5 and L6 as limitations, or the hardware. |
| R-QWEN4 | Qwen4-35B-A3B GGUF serves on the latest llama.cpp (v1.x tags) with MoE expert offload | [#240] (CUDA builds bring their own CUDA libraries; versioned release listing), [#252] (offload MoE expert weights instead of whole layers) | Yes | `verifying`. Both merged on 2026-12-10, and [#277] lists every stable llama.cpp release. Missing: the live run on the RTX 5090. The model is already in the library, so it needs GPU time only. |
| R-STRATA | Strata as a supported plugin (official release packages) | [#236], [ADR 0012](../../adr/0012-strata-runtime.md) | Yes | `verifying`. [#236] merged 2026-12-16; it installs official Strata release packages (the fork and looped Qwen3.8-Flash-Next are out of scope). Its live proof served the owner's Qwen4-35B-A3B UD-Q4_K_M on the RTX 5090 through Pumas with official Strata v0.2.31 (77.8 tokens/s, no model files downloaded). ADR 0012 is still `Proposed`; the owner accepts it. |
| R-GUI | The new "calm" GUI | [Calm GUI](../calm-gui/plan.md). Mockups in [docs/mockups/calm-gui](../../mockups/calm-gui/README.md) | Yes | `verifying`. [#187], [#227] and [#230] merged, then [#279], [#280], [#288], [#293] and later views. The plan records A3–A5 satisfied, rechecked 2026-12-17 (frontend 1149 tests, Electron 490, contract and conformance suites, lint and types on `dd59f2f5`). A1, A2, A6 and A7 are `partial`: they need M6 (code), the owner's review on the real library, a screen-reader pass and a light-theme engine page screenshot. |
| R-FOLLOWUP | Standards and audit follow-ups marked gating | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-01 (scoped to the methods the calm GUI calls), SF-02, SF-03, SF-04, SF-05, SF-07 (copy), SF-08 | Yes | `verifying`. Satisfied in the SF table: SF-01 ([#255], with [#249]), SF-02 ([#244]), SF-03 ([#245]), SF-04 ([#243]), SF-07 copy ([#247]) and, since 2026-12-17, SF-08 ([#250]; all six `gui-acceptance-*` jobs green on candidate run [49110128622](https://github.com/MrScripty/Pumas-Library/actions/runs/49110128622)). SF-05 is open until the 0.9.0 draft exists; it closes with R-REL. |
| R-FOLLOWUP-NG | The other follow-ups | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-09 to SF-18, and the SF-07 `usage`/`finish_reason` part | No | — |
| R-DLR | Download-location reconciliation C1/C6 composed probes | [Download-location reconciliation](../download-location-reconciliation/plan.md) | No (shipped in 0.8.0; evidence only) | `pending` (C1 and C6 probes not run) |
| R-REL | The release artifacts carry the assets the artifact plan lists, built from the tagged commit, and the release notes state the known limitations | [RELEASING.md](../../../RELEASING.md), SF-05 (the channel decision, SF-06, is closed: full releases marked Latest) | Yes | `pending`. The release-artifact check ([#246]) is on `main`; it passes on the published v0.8.2 (36 assets). [#253] and [#284] fixed the Windows and macOS candidate failures. Candidate rehearsals since: [49110128622](https://github.com/MrScripty/Pumas-Library/actions/runs/49110128622) (`9df3ed81`, 2026-12-13) **assembled a candidate**; [49707543375](https://github.com/MrScripty/Pumas-Library/actions/runs/49707543375) (`bb2f96c7`, 2026-12-16) failed in Rust release (windows-2025); [49760955699](https://github.com/MrScripty/Pumas-Library/actions/runs/49760955699) (`79c7407a`, 2026-12-16) passed every job that ran, but two macOS jobs were never given a runner ("not acquired … after multiple attempts") and were cancelled, so no candidate was assembled. All three commits are in `main`. A candidate on the final `main` is still needed. |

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
  ([#345], open) and an optional per-model device on `/v1/models` and the
  connector list ([#349], open).
- **Prepared files:** show and remove a model's prepared files [#340].
- **Ollama on macOS:** upstream's darwin archive on Apple Silicon [#336];
  managed Ollama offered on Apple Silicon Macs ([#343], open).
- **Work labels:** runtime-neutral generation work labels [#338];
  `mesh_generation` in the `/v1/models` labels ([#342], open).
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
  NVIDIA GPU, and Metal ran only in a CI VM, not on real Apple silicon. The
  Vulkan, ROCm and SYCL builds are listed but were not run. Pending the
  owner's decision on L5 and L6.
- **Strata:** serves on Linux with an NVIDIA GPU only ([#236]).
- **Intel Macs:** runtime builds for Intel Macs are no longer offered
  ([#323]).
- **Basalt on Windows and macOS, trellis.cpp and Strata on macOS, Strata
  on Windows:** not managed there; Pumas refuses their profiles. Basalt
  publishes Windows builds, but Pumas has not qualified them.
- **Ollama on Windows and macOS:** not managed there; Pumas refuses its
  profiles (`platform_launch_refusal` on `dd59f2f5`). [#336] selects
  upstream's darwin archive on Apple Silicon, and [#343] (open) would offer
  managed Ollama on Apple Silicon Macs; this line changes if it merges.
- **Import A2b:** a truncated file has been resumed live only at 1 MB, unless
  the owner allows a larger run.
- Carried from 0.8.x: installers are not code-signed or notarized (SF-15).
  Torch text `usage` is placeholder data and `finish_reason` is always
  `"stop"` (SF-07, not gating).

## Open pull requests in scope (2026-12-17)

- Gating: [#235] and [#256] (sd.cpp, drafts).
- Additive, may merge before the tag: [#342] (`mesh_generation` work label),
  [#343] (managed Ollama on Apple Silicon), [#345] (presets use the devices
  the installed build runs), [#349] (per-model device on `/v1/models`),
  [#313] (test-only: bound the latched-stop drain).
- Not for 0.9.0 as they stand: [#320] (ADR 0017 draft; its implementation
  already merged), Dependabot [#310] (TypeScript 7, a major version) and
  [#335] (cargo group).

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
- No model downloads beyond what is already in the library, and no GPU work
  by agents while the GPU is shared, unless the owner says otherwise.

## Blockers

- sd.cpp ([#235], [#256]) is the only gating work not merged; both are
  drafts far behind `main`.
- Live proofs for sd.cpp and Qwen4 need GPU time, and LTX-2.5 and
  MiniMax-H3-Image may also need downloads the owner has not allowed.
- R-IMPORT, R-LLAMA-XPLAT, R-STRATA and R-GUI each wait on an owner decision
  or review listed at the top.
- No release candidate has been assembled on `main` since 2026-12-13;
  the last attempt lost its macOS runners.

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
