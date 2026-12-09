# Issues: standards and audit follow-ups

Authority: [plan](plan.md). This file was verified on 2026-12-01 by reading
the source at `b5f31c5c` and its Git history. Nothing was built or run for it.
Line references are as of that commit.

The **Origin** column gives each finding's ID in the retired plans
(`RUST-*`, `DRBT-*`, `FE-*`, `GOV-*` and `PRG-*` come from the 2026-09 program;
`ELE-*`, `RT-*`, `APM-*` and `TS-*` come from the 2026-11 audit). You can read
them with `git show b5f31c5c:<path>`.

The **0.9.0** column says whether the row gates the
[0.9.0 release](../release-0.9.0/plan.md).

## Open

| ID | Sev | Finding and evidence | Origin | Owner / boundary | 0.9.0 | Closure evidence | Revisit trigger |
| --- | --- | --- | --- | --- | --- | --- | --- |
| SF-01 | High | **Not every RPC method has a closed contract yet.** `RpcCommand::Legacy` arms are still in `pumas-rpc/src/handlers/mod.rs` (line 1247 onwards). 54 of 178 desktop methods are shape-only on request ([Electron README](../../../electron/README.md)). In `electron/src/preload.ts`, 85 bridge methods return an unchecked `apiCall<T>`, and `rpc-method-registry.ts` defaults to `deferred`. `TorchServerConfig` is mirrored by hand in `ipc-validation.ts`. Some bridge methods have no renderer caller: `get_app_status`, `get_plugins`, `get_plugin`, `call_plugin_endpoint`, `check_plugin_health`, `launch_app`, `launch_version`, `install_version_dependencies`, and the composed select-and-launch adapter. `safeAPICall` (`frontend/src/api/adapter.ts`) has no production caller and turns any rejection into the caller's fallback value. | RUST-A2, DRBT-A1/A2, FE-I01, FE-A1, FE-I47, GOV-I04, ELE-03 | Rust RPC owns the declarations; Electron and frontend own decoding | **Gating, scoped:** every method the calm GUI calls decodes both request and response with an exported declaration, and bridge methods with no caller are deleted. The full zero-`Legacy` cutover is not gating. | Desktop-contract check plus a malformed-response test for each method the calm GUI uses | The calm GUI changes its method set |
| SF-02 | High | **Desktop stream subscriptions have no per-window owner.** Subscription counters are process-wide globals (`electron/src/main.ts:202-205`) that are reset all at once when the window closes. The model-library stream starts with no renderer subscriber, and a failed unsubscribe is swallowed in preload. There is no desktop lifecycle integration test. | DRBT-I11, DRBT-A4, PRG-A4 | Electron main and preload | **Gating:** the calm GUI subscribes to these streams | Integration test: subscribe, unsubscribe, close the window, reopen it, and lose the transport. Each case ends with the counted state the test expects. | — |
| SF-03 | Medium | **No event when a managed runtime exits by itself.** `process_owner.rs` (around lines 1120-1136) works out Failed or Stopped only when status is read. `StatusChanged` is emitted only by in-process launch and stop. | FE-I52 | `pumas-core` runtime profiles | **Gating:** the calm GUI's runtime status needs a push from the backend, not polling | Rust test: kill a managed child, and the snapshot stream publishes its terminal state | — |
| SF-04 | High | **The install tag is not validated before files are written.** `VersionManager::install_version_with_preview` (`pumas-app-manager/src/version_manager/mod.rs:1167`) never calls `validate_version_tag`. Paths are built by raw joins in `installer.rs` and `installer/torch.rs`. Remove, dependency and launch paths already validate the tag (`c9ed4287`). | FE-I41, APM-03 | `pumas-app-manager` | **Gating** | Installer test: a `../x` tag is refused before any filesystem effect | — |
| SF-05 | High | **The release is missing its SBOM and provenance assets.** The published v0.8.0 has no `.spdx.json` or provenance asset, although the release candidate produces them (`build.yml`, `write-release-metadata.py`). The SBOM is the attribution-input closure, not proof of what the runtime contains, and the provenance is unsigned. The Torch native RPC E2E job is not a release-candidate dependency. #160 (draft upload) and #177 (asset names) merged for 0.8.1, so a tag build's candidate, metadata included, now reaches the draft release. | DRBT-A8, PRG-A6 | Release workflow | **Gating:** 0.9.0 publishes the metadata assets the artifact plan lists | Release-artifact check on the 0.9.0 draft release | Artifact plan changes |
| SF-07 | Medium | **Torch is advertised as "OpenAI-compatible".** `launcher-data/plugins/torch.json:4` and `frontend/src/config/apps.ts:50` say "OpenAI-compatible API", but the sidecar is a private, OpenAI-shaped subset ([torch-server README](../../../torch-server/README.md)). Separately, text `usage` is always zero and `finish_reason` is always `"stop"` (`torch-server/openai_api.py`). | DRBT-I9, DRBT-I7 | Product copy; Torch sidecar | **Copy gating** (it may be fixed by the calm GUI replacing `apps.ts`). The `usage` and `finish_reason` part is not gating. | Copy matches the sidecar contract | — |
| SF-08 | High | **Some GUI behavior had never been proven in a real run** (launcher-root matrix with the first-frame reveal barrier; built-entry default and library-only variants; startup degradation; an external link reaching the system browser). **Implemented, verifying:** `electron/gui-acceptance/` drives the built desktop entry with Playwright for Electron, a real `pumas-rpc` and scratch libraries ([Electron README](../../../electron/README.md#gui-acceptance-runs)). Per renderer build mode it proves: ready, environment-root recovery, saved-root recovery through selection to the saved root and restart request, bridge-unavailable from the watchdog, and no preload, each revealed only after main's marker frame and the renderer's commit, with the right screen at reveal; the default renderer lists engines and the library-only one does not; a degraded download store, a backend refusal and a backend that never becomes ready each show their reason; a link click hands its URL to `shell.openExternal` (stubbed) without navigating. The run found and fixed: the reveal barrier intermittently stalled (2 of about 110 launches in repeated Linux runs) because a hidden window's repaint request produced no subscription frame, so the window stayed hidden until the watchdog showed "Desktop bridge unavailable", once followed by a fatal quit; `invalidate()` alone does not repaint a hidden window, so while waiting the barrier now repeats the request every 100 ms with a stage-bound `capturePage({ stayHidden })` copy (after the fix, 90 launches of the six fast scenarios and two full library-only runs, no stall); the 30 s watchdog raced the 30 s backend readiness timeout, so a hung backend showed a reasonless bridge-unavailable screen (the watchdog now waits out the backend deadline plus 15 s); a backend readiness timeout had no reason and read as "Another app may already be using it"; the startup health check could outlast the readiness deadline; stopping a backend that never announced its port sent the shutdown RPC to 127.0.0.1:80; and on Windows that stop then waited the full 30 s grace before force-killing (stdin EOF is now the shutdown request when no RPC can be sent). Linux (Xvfb) passes locally for both build modes; the first candidate run (47399293826) passed both build modes' matrices on Linux and macOS (library-only) and showed the Windows-only failures fixed here. | FE-A8, FE-I17/I19/I20, PRG-I21, FE-I07, FE-A6, FE-I02, ELE-01 | Electron main and the calm GUI | **Gating:** these are calm GUI acceptance claims | `test:gui-acceptance` green in the candidate desktop jobs on Linux, macOS and Windows for both build modes (`gui-acceptance-*` artifacts) | The calm GUI changes a startup screen, the reveal barrier or the external-link path |
| SF-09 | High | **Version-manager dependency paths report failures as empty or successful.** Dependency install reads stdout to the end before reading stderr, so a full stderr pipe can deadlock it; it also has no deadline and no `kill_on_drop` (`version_manager/dependencies.rs`). A failed `pip list`, a missing requirements file, a constraints error and a cache-directory failure each read as empty or successful (`dependencies.rs`, `version_manager/deps.rs`, `handlers/versions/release.rs`). The only caller of the install path is `install_version_dependencies`, which has no UI caller (see SF-01). | FE-I34, FE-I35, FE-I43, FE-I44, FE-I45, FE-I46, APM-03 | `pumas-app-manager`, `pumas-rpc` | Not gating. Deleting the unused RPC (SF-01) removes the deadlock path. | Typed unavailable outcomes; a pipe-drain test | A UI caller is added |
| SF-10 | Medium | **Legacy launch, stop and selection lifecycle gaps.** Launch and stop run on `spawn_blocking` with no deadline and no per-runtime serialization (`pumas-core/src/api/process.rs`). Readiness is only a TCP connect, and `try_wait` errors are ignored (`process/launcher.rs`). Stop's `success` means "stopped any". Ollama and llama.cpp share `.active-version`, and the marker is written before the metadata with no rollback. Remove-version deletes the directory and the metadata non-atomically. An uncertain install start has no operation identity. On Windows, the Torch launch path hard-codes `venv/bin/python` (`process/launcher.rs:74`); that part belongs to [Torch cross-platform](../torch-cross-platform-runtime-management/plan.md). | FE-I36, FE-I38, FE-I40, FE-I48, FE-I49, FE-I51, DRBT-I8 | `pumas-core` process, `pumas-app-manager` | Not gating | Focused tests for each behavior | The runtime-installations plan starts R1 (it replaces these paths) |
| SF-11 | High | **Download lifecycle remainders.** Not done: whole-runtime teardown, general client `Drop` drainage outside admitted effects, and Pending cleanup replay. Recovery after a hard process crash is not proven. | RUST-I13, RUST-A6, PRG-I19 (C3) | `pumas-core` HF lifecycle | Not gating | Process-kill recovery test. The [download-location reconciliation](../download-location-reconciliation/plan.md) C6 probe covers part of this. | A reported stranded download |
| SF-12 | Medium | **UniFFI and Rustler are still in the tree.** They have been decided unsupported and are pending removal. The `pumas-uniffi` and `pumas_rustler` crates, the `uniffi` feature in `pumas-core/Cargo.toml` (lines 121 and 168), the generator scripts and `bindings/csharp` all remain. `PumasApi::recover_download(repo_id, dest_dir)` (`pumas-core/src/api/hf.rs:801`) and its UniFFI counterpart are still caller-chosen-path (ambient authority) surfaces; the desktop already uses the token form. `docs/ARCHITECTURE.md` still lists UniFFI as a consumer surface. | RUST-A8, RUST-I3, RUST-I7, PLAT-I1, DRBT-A7, GOV-03 (audit D5) | Rust core and platform | Not gating | Removal PR: the core dependency tree has no `uniffi`, and the support matrix is updated | A real host consumer appears |
| SF-13 | Medium | **Small backend leftovers.** The Sherry conversion backend is still registered (`pumas-core/src/conversion/backend_setup.rs`). The import handler captures `primary_file` before metadata reconciliation and turns an extraction error into `None` (`pumas-rpc/src/handlers/models/imports.rs:369-397`; check this against [import via download](../import-via-download/plan.md) before editing). Shard and metadata classification still only log failures (`useShardedSetDetection.ts`, `modelImportMetadataLookup.ts`), and their classification belongs in the backend. | FE-I30, FE-I32, GOV-I01 (EC-24/25) | `pumas-core`, `pumas-rpc` | Not gating | Focused tests | — |
| SF-14 | Low | **Audit items deferred with a recorded reason.** RT-08: no idle timeout between IPC frames, because `PumasLocalClient` cannot reconnect. RT-06: `PR_SET_PDEATHSIG` covers only `process_owner` children. `RuntimeEndpointUrl` deserializes without `parse()` (`models/runtime_profile.rs:42`), because a stored bad row would stop profiles from loading. The Torch API token is generated once per backend process, not per launch. A model imported by external reference while Torch runs needs a Torch restart (`7fd9e482`). | ELE/RT/TS deferrals | Each named owner | Not gating | Per item | The deferral's stated reason changes |
| SF-15 | Low | **Installers are not code-signed or notarized.** This is listed under known limitations in the 0.8.0 release notes, and it needs certificates. | ELE-10 | Repository owner | Not gating | Signed artifacts | Certificates are obtained |
| SF-16 | Low | **Torch `tests_native` has not run on a GPU.** It needs CUDA and checkpoints, and it is not in CI ([Security](../../SECURITY.md#dependency-scans)). | audit verification gap | [Torch cross-platform](../torch-cross-platform-runtime-management/plan.md) | Not gating, unless the Torch plan makes it so | A recorded GPU run | — |
| SF-17 | Low | **Library and volume identity are documented only in CHANGELOG entries.** Two decisions live there: on Linux a file's volume is named by its filesystem UUID (`abf2e5ca`), and the durable logical library identity is separate from the physical identity (RUST-I11). No contract or architecture document owns them. | RUST-I11 | Core persistence | Not gating | A contract or Architecture section states them | — |
| SF-18 | Medium | **Two unexplained test failures are still open.** FE-I28: the one-second admitted-ID wait in the download exclusion test timed out within 18 download-deadline failures during the native-setup invalidation runs, and later default and group runs passed. Test-only admission diagnostics now keep the last observed milestone and worker completion for the two admitted-ID waits; other effect waits are not instrumented. FE-I29: the native-setup invalidation run's first parallel pass failed the safetensors preflight readiness assertion, while the isolated run and six diagnostic parallel runs passed. The fixture writer now excludes an inherited writable-descriptor hazard and the assertion uses fallible readiness, which does not establish the original cause. History: `git show b5f31c5c:docs/plans/current-standards-remediation-2026-09-03/frontend-and-ui/execution-ledger.md` (2026-09-08 entries). | FE-I28, FE-I29 | Backend download verification (FE-I28); backend conversion verification (FE-I29) | Not gating | A diagnosed cause with its evidence. Do not widen deadlines, serialize tests, add production retries, or count a green rerun as a fix. | Either failure recurs: diagnose it with the preserved diagnostics, the exact build and permissions |

## Superseded by the calm GUI

These are fixed by not carrying them into the new GUI, not by patching the
current renderer. Check each one when the calm GUI is accepted.

| Origin | Gap in the current renderer |
| --- | --- |
| FE-I09 | Two unguarded refresh intervals (`TorchModelSlotsSection.tsx:117`, `useAvailableVersionState.ts:174`). Use backend push instead (SF-03). |
| FE-I12 | Disclosure controls without `aria-expanded`/`aria-controls` (`MigrationReportsPanel.tsx`, `LinkHealthStatus.tsx`). |
| FE-I02 | The cached-library notice has no retry action, and the revision is local rather than the producer's. The display-only cache rule stays ([Frontend README](../../../frontend/README.md)). |
| GOV-I03 (EC-22) | A rejected install cancellation is thrown to the caller, but has no state of its own on screen. The picker half (EC-03) is done. |
| Audit deferral | The `HeaderResourceStrip` tooltips wrap icons that cannot take focus. |
| FE-I23, FE-I26 | The quantization GUI and its backend custody were deferred by user decision on 2026-09; nothing is needed unless conversion is revived. |

## Moved to other plans

| Origin | Now owned by |
| --- | --- |
| DRBT-I7/A5 runtime and device acceptance, DRBT-I8 Windows path, PRG-I17 Windows and macOS | [Torch cross-platform runtime management](../torch-cross-platform-runtime-management/plan.md) |
| Download custody: composed watcher probe (C1) and process-interruption probe (C6) | [Download-location reconciliation](../download-location-reconciliation/plan.md) |

## Closed on re-check (2026-12-01)

These are for reference only. They are done on `main`.

- SF-06 (release contract) is resolved. The owner decided on 2026-12-01 that
  releases are full releases: the artifact plan's channel is now `stable`
  (published as a full release marked Latest; the draft is only staging),
  and RELEASING.md says the same. `excluded_outputs` names every inference
  runtime a managed download, while inference builds include the plugin
  code (adapters and the Torch sidecar source). v0.8.2 was published that
  way, and its artifacts were inspected to bundle no runtime.

- Audit D1–D6 are recorded in their owning documents (see the plan's decision
  table).
- The audit's release-gate blocker is resolved: the audio candidate recipe was
  removed in `7ded028e`.
- Audit gaps that were not proven at merge are now proven by the v0.8.0 tag
  build (run 43533436826): native QA on all three OSes, and Torch native RPC
  E2E with managed Python on all three.
- RUST-A1 and RUST-A3 were already accepted. RUST-A4 and A5 are delivered by
  PR #91: model and package-facts removals commit together with their events,
  and schema identity uses `PRAGMA user_version`. RUST-A7 is covered by the CI
  feature matrix plus CS-08.
- PRG-I5, GOV-I02, FE-I37, FE-I39, FE-I42 and FE-I50 are done; most of FE-I51
  is done.
- PRG-I14 / FE-I14 (conversion-progress field casing) is resolved:
  `frontend/src/types/api-conversion.ts` aliases the generated
  `ConversionProgressOutcome`, with producer-to-renderer evidence.
- DRBT-I10/A3 (launcher-root authority) is implemented, and
  `launcher-root.test.mjs` runs on Windows and macOS CI. PRG-I21 was decided
  on 2026-09-05: accept the roughly one-second reveal barrier. Its composed
  proof is SF-08.
- The frontend plan's next slice (`get_app_status` through `usePlugins`) is
  obsolete: `usePlugins` was deleted in `f2823768`.
