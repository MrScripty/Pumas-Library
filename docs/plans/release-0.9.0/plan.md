# Plan: Release v0.9.0

**Plan status:** `Active`

**Target:** v0.9.0, the next minor release. Patch release 0.8.1 is being cut
now from the current `[Unreleased]` fixes in [CHANGELOG](../../../CHANGELOG.md),
and 0.9.0 follows it.

**Scope:** owner decision, 2026-12-01. This plan owns only the release
target. Each row below points to the plan that owns the work and its
acceptance evidence. This plan does not repeat or replace their claims.

**Objective acceptance status:** `pending`. 0.9.0 ships when every gating row
is `satisfied` and the release-artifact claim R-REL passes.

**Composed-design review:** `not-applicable`. This plan is a release index and
owns no design. Each owning plan carries its own review.

**Current phase:** scope set; feature work is running in the owning plans.

**Exactly one next slice:** confirm that every owning plan exists and names
the claim that satisfies its row here. Rows R-AUDIO, R-VIDEO-3D and R-GUI are
waiting for plans that do not exist yet.

## Acceptance

Rows marked *(placeholder, not yet written)* name plans that other work is
still writing; they are not links yet. Replace each one with a link to the
real path when that plan lands on `main`.

| ID | 0.9.0 requires | Owning plan and claim | Gating | Status |
| --- | --- | --- | --- | --- |
| R-IMPORT | Import via download is accepted | [Import via download](../import-via-download/plan.md) | Yes | pending |
| R-RERANK | Rerankers and embedders are accepted | Rerank and embed runtimes plan, accepted (A1-A8) and retired in PR #184; decision in [ADR 0006](../../adr/0006-derived-ranking-heads.md), ledger in Git history (`git log -- docs/plans/rerank-embed-runtimes`) | Yes | pending (recheck on the release candidate's source) |
| R-MODALITY | Modality primitives are closed | [Modality primitives](../modality-primitives/plan.md) | Yes | pending |
| R-AUDIO | End-to-end audio: speech-to-text and text-to-speech | Audio plan *(placeholder, not yet written; no path yet)*, building on modality primitives | Yes | pending |
| R-VIDEO-3D | End-to-end video and 3D modalities | Video/3D ADR and plan *(placeholder, not yet written; no path yet)* | Yes | pending |
| R-S3 | S3 can download models from real S3 object stores | [Artifact acquisition](../artifact-acquisition/plan.md), gate AQ-S3 (accepted 2026-12-01 by owner decision on the anonymous AWS and MinIO runs; Q3-U merged in #192) | Yes | accepted |
| R-TORCH | Torch cross-platform runtime management is accepted | [Torch cross-platform runtime management](../torch-cross-platform-runtime-management/plan.md) | Yes | pending |
| R-BASALT | Managed Basalt runtime | [PR #173](https://github.com/MrScripty/Pumas-Library/pull/173) (open); it has no plan | Yes | pending |
| R-GUI | The new "calm" GUI | Calm GUI plan *(placeholder, not yet written)*; mockups in `docs/mockups/calm-gui/` *(placeholder, not yet on `main`)* | Yes | pending |
| R-FOLLOWUP | Standards and audit follow-ups marked gating | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-01 (scoped to the methods the calm GUI calls), SF-02, SF-03, SF-04, SF-05, SF-07 (copy), SF-08 | Yes | pending (SF-08 verifying: the real-run GUI suite runs in the candidate desktop jobs and passes on Linux; its macOS and Windows results come from the candidate run) |
| R-FOLLOWUP-NG | The other follow-ups | [Standards follow-ups](../standards-follow-ups-2026-12/issues.md): SF-09 to SF-18 | No | — |
| R-DLR | Download-location reconciliation C1/C6 composed probes | [Download-location reconciliation](../download-location-reconciliation/plan.md) | No (shipped in 0.8.0; evidence only) | pending |
| R-REL | The release artifacts carry the assets the artifact plan lists, built from the tagged commit, and the release notes state the known limitations | [RELEASING.md](../../../RELEASING.md), SF-05 (the channel decision, SF-06, is closed: full releases marked Latest) | Yes | pending |

Not in 0.9.0: [runtime installations and model adapters](../runtime-installations-and-model-adapters/plan.md)
(R1 is gated by AQ-HTTP), the shared/bulk
[HF discovery cache](../hf-discovery-cache/readiness.md), and the
[unified inference gateway](../../brief/unified-inference-gateway.md).

## Constraints

- The owning plans keep their own acceptance claims, evidence and lifecycle.
  A row here is `satisfied` only when its owning plan records the claim as
  satisfied on the release candidate's source.
- The calm GUI replaces the current renderer. Rows that depend on GUI
  behavior (SF-01, SF-02, SF-08) are judged against the calm GUI, not the
  current one.

## Blockers

- R-AUDIO, R-VIDEO-3D and R-GUI have no plan on `main` yet.

## Re-plan triggers

- The owner adds or removes a scope item.
- An owning plan is superseded or split.
- A gating row is found to need work outside its owning plan.
