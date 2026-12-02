# Plan: Standards and audit follow-ups

**Plan status:** `Planned`. Created 2026-12-01 from the re-check of two
retired plans against `main` at `b5f31c5c` (after v0.8.0):

- the 2026-09-03 current-standards remediation program, last updated
  2026-09-25;
- the 2026-11 audit remediation, merged as PR #91 and shipped in 0.8.0.

Both are deleted. Git has their history at `b5f31c5c`:
`git show b5f31c5c:docs/plans/current-standards-remediation-2026-09-03/plan.md`
and `git show b5f31c5c:docs/plans/audit-remediation-2026-11/plan.md`.

**Objective:** close the findings from those plans that are still open in
current source. Each one is a separate small change, listed in
[issues.md](issues.md) with its evidence and source references.

**Objective acceptance status:** `pending`.

**Acceptance claims:**

| ID | Observable criterion | Evidence kind | Environment | Mode | Status |
| --- | --- | --- | --- | --- | --- |
| SFA-1 | Every row in [issues.md](issues.md) marked **gating for 0.9.0** is closed or explicitly re-scoped by the owner, and the closing change cites the row. | per row: focused, contract or user-workflow, as the row states | per row | automated, except SF-08 (either) | pending |
| SFA-2 | Every non-gating row is closed, deferred with a revisit trigger, or moved to a plan that owns it. | review of issues.md | not-applicable | manual | pending |

**Constraints:**

- The backend owns behavior; the frontend is a projection of it. A UI
  workaround does not close a row whose gap is in Rust.
- Rows tagged *superseded by the calm GUI* are not fixed in the current
  renderer. They only check that the new GUI does not bring the gap back.
- Do not build or test the whole workspace for a single row. Run the focused
  checks [CONTRIBUTING.md](../../../CONTRIBUTING.md#verification) names for
  the area the row touches.

**Binding decisions:** none new. The decisions from the retired plans are
recorded in their owning documents:

| Decision | Owner |
| --- | --- |
| Desktop RPC is loopback-only. LAN support is removed. | [Security](../../SECURITY.md), [pumas-rpc README](../../../rust/crates/pumas-rpc/README.md) |
| A configured plugin-loader failure fails startup. | [Inference-enabled bootstrap](../../contracts/inference-enabled-bootstrap.md) |
| Desktop validators stay closed. Packaged builds ignore `PUMAS_RPC_BINARY` (audit D1). | [Electron README](../../../electron/README.md) |
| Unknown request fields are refused, and the refusal names the field (audit D2). | [Model operations v1](../../contracts/model-operations-v1.md) |
| Remote External providers are supported. Plain `http` logs a warning. Loopback traffic never goes through a proxy (audit D3). | [Security](../../SECURITY.md#runtime-install-integrity) |
| Torch installs use trust-on-first-use with a per-install hash lock (audit D4). | [Security](../../SECURITY.md#runtime-install-integrity) |
| UniFFI, Rustler and Go are unsupported and pending removal (audit D5, PLAT-I1). | [Native bindings](../../native-bindings.md), `bindings/support-matrix.json` |
| Dependency scans are advisory on PRs and blocking for releases (audit D6). | [Security](../../SECURITY.md#dependency-scans), [Development](../../DEVELOPMENT.md) |
| Launcher-root authority and the startup reveal barrier. | [Electron README](../../../electron/README.md#launcher-root-and-first-frame) |
| The startup cache is display-only and scoped to one library. | [Frontend README](../../../frontend/README.md) |
| The renderer is a projection of backend state, and bridge values are decoded with Rust-exported declarations. | [Frontend README](../../../frontend/README.md), [Electron README](../../../electron/README.md), [Architecture](../../ARCHITECTURE.md) |

**Composed-design review:** `not-applicable`. Each row is a local fix inside
an existing owner and adds no new Module, Seam or permanent mechanism. A row
that turns out to need one is re-planned on its own.

**Current phase:** triage is done. No row is being implemented.

**Exactly one next slice:** SF-04 (validate the version tag before any
install filesystem effect). It is small, gating and independent of the GUI
work.

**Milestones:** the rows in [issues.md](issues.md) are independent and need
no ordering. The release target is in
[release 0.9.0](../release-0.9.0/plan.md).

**Blockers:** none. SF-06 was closed on 2026-12-01: releases are full
releases marked Latest, and the artifact plan and RELEASING.md say so.

**Re-plan triggers:**

- A row turns out to need a new contract or a migration.
- The calm GUI changes which bridge methods or streams are consumed (this
  affects SF-01, SF-02 and SF-08).
- A row overlaps an active plan's write set: move the row to that plan.

**Links:** [issues](issues.md), [release 0.9.0](../release-0.9.0/plan.md).
