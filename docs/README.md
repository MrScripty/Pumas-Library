# Documentation

The documentation set is intentionally small. Current behavior belongs in the
nearest authoritative document; completed plans and obsolete audits remain
available through Git history rather than in the working tree.

## Current Guides

| Document | Purpose |
| --- | --- |
| [Project README](../README.md) | Product overview and quick start |
| [Architecture](ARCHITECTURE.md) | Process, state, storage, and contract ownership |
| [Development](DEVELOPMENT.md) | Setup, standards routing, and verification |
| [Contributing](../CONTRIBUTING.md) | Change, planning, documentation, and commit expectations |
| [Releasing](../RELEASING.md) | Current release flow, required evidence, and known gaps |
| [Security](SECURITY.md) | Reporting, trust boundaries, and accepted advisory exceptions |
| [Native bindings](native-bindings.md) | Binding status, generation, and packaging |
| [Opening an older library](library-upgrade.md) | The one-time library metadata upgrade |
| [Cloud models](cloud-models.md) | First checks with a real key, and what stays charged |
| [Local Ollama was removed](runtimes/local-ollama.md) | What an install that used it keeps, and where to go next |
| [Package-facts fingerprint](package-facts-fingerprint-canonicalization.md) | Canonical package-facts fingerprint |
| [Changelog](../CHANGELOG.md) and [0.10.0 release notes](release-notes-0.10.0.md) | What changed, per release |

## Contracts

Consumer-facing contracts:

- [Model operations v1](contracts/model-operations-v1.md) and [model lookup v1](contracts/model-lookup-v1.md)
- [Image-to-text](contracts/image-to-text-v0.8.md), [image generation](contracts/image-generation.md) and [generation lifetime](contracts/generation-lifetime.md)
- [Local HTTP consumer](contracts/local-http-consumer.md), [admission fence](contracts/local-http-admission-fence.md), [owner retention](contracts/local-owner-retention.md), [start authority](contracts/local-start-authority.md), [inference-enabled bootstrap](contracts/inference-enabled-bootstrap.md) and [local discovery and bootstrap](contracts/local-discovery-bootstrap.md)

Internal boundaries:

- [Artifact acquisition](contracts/artifact-acquisition.md), [Hugging Face cache](contracts/hf-model-detail-cache.md) and [retained download reconciliation](contracts/download-location-reconciliation.md)
- [Restricted catalog/query owner custody](contracts/restricted-owner-custody.md)
- [Torch provider protocol](contracts/torch-provider-protocol.md)
- [Image-to-text native qualification](contracts/image-to-text-native-qualification.md)

Each native qualification contract links its machine-readable cohort or
acquisition plan (`contracts/*.json`).

## Durable Decisions

- [ADR 0001: ONNX Runtime provider model](adr/0001-onnx-runtime-provider-model.md)
- [ADR 0002: Torch image provider protocol](adr/0002-torch-image-provider-protocol.md)
- [ADR 0003: Explicit local acceptance of moved legacy download outputs](adr/0003-download-location-reconciliation.md)
- [ADR 0004: A model's category is metadata chosen by use](adr/0004-model-category-as-metadata.md)

## Past Audits

Past audits (2026-09-03 current standards, 2026-11-02 comprehensive) and
investigations are dated evidence, not operating instructions; they are kept in
Git history (`git log -- docs/audits docs/investigations`). Open findings live
in the plans below.

## Release Evidence

- Third-party notices are generated during each release build, embedded in
  every artifact and attached to the GitHub release; they are not kept in the
  tree. [Releasing](../RELEASING.md#third-party-notices) describes the
  generator, its profiles and the license gate.

Vulnerability results are not kept in the tree: each CI run produces the
`current-vulnerability-results` artifact (see [Security](SECURITY.md#dependency-scans)).

## Product Briefs

Direction, not commitments. Each brief states what of it exists today.

- [Hugging Face discovery cache](brief/hf-cache.md)
- [Generic model fetching (S3)](brief/s3-model-fetch.md)
- [Unified inference gateway](brief/unified-inference-gateway.md)
- [Intent, discovery and distributed model management](brief/intent-discovery-distribution.md)
- [Capability discovery and resolution fabric](brief/capability-discovery-fabric.md)
- [Agent interaction and MCP layer](brief/agent-interaction-mcp.md)

## Active and Planned Work

The [0.11.0 release plan](plans/release-0.11.0/plan.md) is approved and being
built on `dev/v0.11.0`.

The [0.9.0 release plan](plans/release-0.9.0/plan.md) names the plans that
belonged to that release. These plans still hold open acceptance gates:

- [Standards and audit follow-ups](plans/standards-follow-ups-2026-12/plan.md): findings from the 2026-09 standards program and the 2026-11 audit (PR #91) that are still open on `main`. Each row is marked as gating 0.9.0 or not.
- [Import via download](plans/import-via-download/plan.md) and [modality primitives](plans/modality-primitives/plan.md): active; see each plan for its status.
- Rerank and embed runtimes: accepted and retired in PR #184; its decision is [ADR 0006](adr/0006-derived-ranking-heads.md) and its ledger is in Git history (`git log -- docs/plans/rerank-embed-runtimes`).
- [Artifact acquisition](plans/artifact-acquisition/plan.md) — Q1 (HTTP) and Q3 (S3) ship in 0.8.0; Q2 (Torch wheels) implemented 2026-11-12; S3 prefix import (Q3-U) merged in #192; AQ-S3 accepted 2026-12-01; AQ-HTTP and AQ-PACKAGES acceptance pending
- [Runtime installations and model adapters](plans/runtime-installations-and-model-adapters/plan.md) — planned; R1 waits on AQ-HTTP acceptance; not in 0.9.0 scope
- [Download-location reconciliation](plans/download-location-reconciliation/plan.md) — shipped in 0.8.0 (ADR 0003); verifying; the C1 watcher probe and C6 process-interruption probe are pending
- [Torch cross-platform runtime management](plans/torch-cross-platform-runtime-management/plan.md) — accepted with PR #189: install, serve, restart, repair and host-driver refusal on Linux (CPU and CUDA), Windows and macOS; the managed-Python license gap is closed; packaged Windows/macOS desktop install (X7) deferred
- [Hugging Face discovery cache readiness](plans/hf-discovery-cache/readiness.md) — deferred checklist for the shared cache

An implementation invocation must name the exact focused `plan.md` and an
explicit `start`, `continue`, or `verify` operation. Plans remain temporary
execution authority; durable accepted decisions move to the appropriate guide
or ADR when the program finishes.

## Subsystem Guides

- [Frontend](../frontend/README.md)
- [Electron desktop shell](../electron/README.md)
- [Rust workspace](../rust/README.md)
- [Core Rust crate](../rust/crates/pumas-core/README.md)
- [Torch sidecar](../torch-server/README.md)
- [Developer scripts](../scripts/README.md)
- [Generated bindings](../bindings/README.md)
- [Plugin manifests](../launcher-data/plugins/README.md)

When guidance conflicts with executable configuration or code, treat that as
documentation drift and fix the document and owning behavior together.
