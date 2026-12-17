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

**Current phase:** most feature work has merged (status refreshed 2026-12-09
against `main` at `470c9e3d`). What remains: the open runtime PRs, the
gating follow-ups, owning plans recording their last claims, and the release
candidate.

**Exactly one next slice:** each owning plan in a `verifying` row records
its remaining claim against `main` Build
[47210615468](https://github.com/MrScripty/Pumas-Library/actions/runs/47210615468)
(push, `d898881a`, success), or against a later green Build. Then rerun
the candidate rehearsal on `main`, which now has #253 (the Windows
release-test fix) and #246 (the release-artifact check).

## Acceptance

Status values: `pending` (work not merged), `in review` (open PR),
`verifying` (merged; the owning plan has not yet recorded its last claim),
`satisfied` (the owning plan records it), `accepted` (owner decision).

| ID | 0.9.0 requires | Owning plan and claim | Gating | Status and evidence |
| --- | --- | --- | --- | --- |
| R-IMPORT | Import via download is accepted, including A2b: a truncated local file is completed by resuming, not refetching | [Import via download](../import-via-download/plan.md) | Yes (A2b gating, owner decision 2026-12-09: "the point of importing is that you dont need to download what is already on disk") | `verifying`. S1–S6 merged in #190, and S7 (multi-file packages) and S8 (background lookup) in #209. #212 and #221 fixed import naming and Windows handle release. A1–A5 are satisfied in the plan, but its header still describes the pre-merge branches. A2b/S4b (resume a truncated file instead of refetching it) is in review in #273: simulated and tiny-file live evidence satisfied; a larger live file waits for the bandwidth pause to end. #238 (copied imports classified as downloads) has merged. |
| R-RERANK | Rerankers and embedders are accepted | Rerank and embed runtimes plan, accepted (A1–A8) and retired in #184. Decision: [ADR 0006](../../adr/0006-derived-ranking-heads.md). Ledger in Git history (`git log -- docs/plans/rerank-embed-runtimes`) | Yes | `satisfied` (#184, merged 2026-12-02). Recheck on the release candidate's source. |
| R-MODALITY | Modality primitives are closed | Modality primitives plan, closed and deleted in `d6654a0e` (merged with #191). Its open JSON-result decision moved to [ADR 0005](../../adr/0005-modality-primitives.md) | Yes | `satisfied` (#191) |
| R-AUDIO | End-to-end audio: speech to text and text to speech | [Audio end to end](../audio-end-to-end/plan.md) | Yes | `verifying`. #191 (STT and TTS end to end) and #207 (any FFmpeg format, multipart, declared voices) are merged. The plan records A1–A4 as satisfied live and locally. A5 (v1 unchanged, contract tests pass) needed green CI on the merged stack. Main Build 47210615468 is green, so the plan can record A5 and close. |
| R-VIDEO-3D | End-to-end video and 3D | [Video and 3D](../video-and-3d/plan.md), [ADR 0010](../../adr/0010-video-and-3d-modalities.md) | Yes | `verifying`. #180, #181, #183, #188 and #198 are merged, plus #229 (trellis.cpp on Windows) and #234 (live listing check). The plan records A1–A8 as satisfied. A9 (v1 unchanged) needed green CI on the merged stack; main Build 47210615468 is green. Limitations are listed below. |
| R-S3 | S3 can download models from real S3 object stores | [Artifact acquisition](../artifact-acquisition/plan.md), gate AQ-S3 | Yes | `accepted` (owner decision 2026-12-01 on the anonymous AWS and MinIO runs; recorded in #210). Delivered by #192, #208 and #219. |
| R-TORCH | Torch cross-platform runtime management is accepted | [Torch cross-platform runtime management](../torch-cross-platform-runtime-management/plan.md) | Yes | `satisfied`. The plan was accepted 2026-12-01 with #189; X7 is deferred with an owner and trigger. Later fixes: #201, #225 and #231. #239 (generic Diffusers image adapter; Nunchaku from declarations; Klein FP8 dropped) has merged. |
| R-BASALT | Managed Basalt runtime | [Basalt runtime](../basalt-runtime/plan.md) | Yes | `satisfied` (#173, merged 2026-12-02; the plan records Accepted, acceptance satisfied) |
| R-SDCPP | stable-diffusion.cpp managed runtime: FLUX.3 Image Klein Q8, LTX-2.5 video, and MiniMax-H3-Image (Q8, int8 and fp8, with reference images and a selectable sampler and scheduler), each with a live proof | #235 (ADR 0011 in that PR), #256 (sampler and scheduler options; MiniMax-H3-Image by declaration) | Yes | `in review` (#235 and #256 open). Owner decision 2026-12-09: LTX-2.5 stays in 0.9.0, with no split. The live proofs wait until the owner's bandwidth pause ends. |
| R-LLAMA-XPLAT | llama.cpp runs as a managed runtime on Windows and macOS | Agent work in progress, stacked on #240 | Yes | `pending`. Today the process owner refuses llama.cpp profiles on Windows and macOS (`platform_launch_refusal`). |
| R-QWEN4 | Qwen4-35B-A3B GGUF serves on the latest llama.cpp (v1.x tags) with MoE expert offload | #240 (CUDA builds bring their own CUDA libraries; versioned release listing), #252 (offload MoE expert weights instead of whole layers) | Yes | `in review` (#240 and #252 open). The live run waits on the owner's Hugging Face login and on the bandwidth pause ending. |
| R-STRATA | Strata as a supported plugin (official release packages) | #236 (ADR 0012 in that PR) | Yes | `in review` (#236 open). Looped Qwen3.8-Flash-Next is dropped from scope. Live serving of Qwen4-35B-A3B UD-Q4_K_M on the RTX 5090 is measured in #236. |
| R-GUI | The new "calm" GUI | [Calm GUI](../calm-gui/plan.md). Mockups in [docs/mockups/calm-gui](../../mockups/calm-gui/README.md) | Yes | `verifying`. #187 (shell, run panel, engine pages), #227 (try served models, Torch build plan, S3 sources, source lookup, generated files) and #230 are merged. The plan is still `Active` at M6 (Find models result rows) and needs the owner's review on the real library. |
| R-FOLLOWUP | Standards and audit follow-ups marked gating | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-01 (scoped to the methods the calm GUI calls), SF-02, SF-03, SF-04, SF-05, SF-07 (copy), SF-08 | Yes | `in review`. Merged: SF-01 (#255, with #249), SF-02 (#244), SF-03 (#245), SF-04 (#243), SF-05 (#246) and SF-07 copy (#247). Open: SF-08 (#250). Per-row state is in the SF table. |
| R-FOLLOWUP-NG | The other follow-ups | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-09 to SF-18, and the SF-07 `usage`/`finish_reason` part | No | — |
| R-DLR | Download-location reconciliation C1/C6 composed probes | [Download-location reconciliation](../download-location-reconciliation/plan.md) | No (shipped in 0.8.0; evidence only) | `pending` (C1 and C6 probes not run) |
| R-REL | The release artifacts carry the assets the artifact plan lists, built from the tagged commit, and the release notes state the known limitations | [RELEASING.md](../../../RELEASING.md), SF-05 (the channel decision, SF-06, is closed: full releases marked Latest) | Yes | `pending`. The release-artifact check from #246 is on `main` (`check-artifacts.mjs … release-assets`): Build runs it on every candidate, the draft workflow compares the draft's stored digests with the candidate, and `gh-release:vX.Y.Z` checks the draft itself. It passes on the published v0.8.2 (36 assets, source `e3417555`). The candidate rehearsal on `d898881a` (run 47391626337, workflow_dispatch) **failed**. Rust release (windows-2025) failed three `registry_override` launch-refusal tests, which still expected the message that #229 replaced. Fail-fast then cancelled the macOS release jobs and skipped Assemble release candidate, so no candidate was produced. The test fix, #253, and #246 have merged, so the next candidate run on `main` also runs the new check in CI. The release notes must carry the limitations below. |

Not in 0.9.0: [runtime installations and model adapters](../runtime-installations-and-model-adapters/plan.md)
(R1 is gated by AQ-HTTP), the shared/bulk
[HF discovery cache](../hf-discovery-cache/readiness.md), the
[unified inference gateway](../../brief/unified-inference-gateway.md), and
Looped Qwen3.8-Flash-Next.

## Known limitations for the release notes

- **Nunchaku:** live generation through the Torch Nunchaku adapter is still
  pending. #239 (merged) made Nunchaku declaration-driven.
- **trellis.cpp on Windows:** never generated on a real Windows GPU. Windows CI
  and Linux live generation pass (#229; video-and-3d S5b). No Windows GPU
  machine is available.
- **trellis.cpp on macOS:** not supported; Pumas refuses it there.
- **Strata:** serves on Linux with an NVIDIA GPU only (#236).
- **Ollama and Basalt on Windows, Basalt on macOS:** not managed there;
  Pumas refuses their profiles. Basalt publishes Windows builds, but Pumas
  has not qualified them. Managed Ollama is offered on Apple Silicon Macs,
  proven by macOS CI only (no Mac host); Intel Macs stay refused.
- Carried from 0.8.x: installers are not code-signed or notarized (SF-15).
  Torch text `usage` is placeholder data and `finish_reason` is always
  `"stop"` (SF-07, not gating).

## Open pull requests in scope (2026-12-09)

#235 and #256 (sd.cpp), #236 (Strata), #240 and #252 (llama.cpp), #251
(download totals), and the follow-up PR #250 (SF-08). Merged since the
previous refresh: #238 (import classification), #239 (Torch generic
Diffusers image adapter), #242 (#237 test races; store-lease release), #243
(SF-04), #244 (SF-02), #245 (SF-03), #246 (SF-05), #247 (SF-07 copy), #253
(Windows release-test fix) and #255 (SF-01, with #249).

## Constraints

- The owning plans keep their own acceptance claims, evidence and lifecycle.
  A row here is `satisfied` only when its owning plan records the claim as
  satisfied on the release candidate's source.
- The calm GUI replaces the previous renderer. Rows that depend on GUI
  behavior (SF-01, SF-02, SF-08) are judged against the calm GUI.

## Blockers

- Live proofs for sd.cpp (FLUX.3, LTX-2.5, MiniMax-H3-Image) and Qwen4 wait
  until the owner's bandwidth pause ends; Qwen4 also needs the owner's
  Hugging Face login.
- R-IMPORT A2b gates the release (owner decision 2026-12-09); it is in
  review in #273, and its larger live proof waits for the bandwidth pause
  to end.
- #235 and #236 are open. Both add runtimes through the shared install
  dispatch and inherit the SF-04 tag check (#243, merged).

## Re-plan triggers

- The owner adds or removes a scope item.
- An owning plan is superseded or split.
- A gating row is found to need work outside its owning plan.
