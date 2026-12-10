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
| SF-02 | High | **Desktop stream subscriptions have no per-window owner.** Subscription counters are process-wide globals (`electron/src/main.ts:202-205`) that are reset all at once when the window closes. The model-library stream starts with no renderer subscriber, and a failed unsubscribe is swallowed in preload. There is no desktop lifecycle integration test. | DRBT-I11, DRBT-A4, PRG-A4 | Electron main and preload | **Gating:** the calm GUI subscribes to these streams | Integration test: subscribe, unsubscribe, close the window, reopen it, and lose the transport. Each case ends with the counted state the test expects. **Implemented in [#244](https://github.com/MrScripty/Pumas-Library/pull/244), merged:** the ten `desktop stream subscriptions: …` tests in `electron/tests/main-lifecycle.test.mjs`, five of them for full-page reloads (one reload, several reloads, a new page holding no subscriptions, a late message from the replaced page, a same-document navigation); the ownership, per-page release and transport-loss rule is in the [Electron README](../../../electron/README.md#sidecar-and-events). | — |
| SF-03 | Medium | **Closed by #245, merged.** Was: no event when a managed runtime exits by itself; `process_owner.rs` worked out Failed or Stopped only when status was read, and `StatusChanged` came only from in-process launch and stop. Now each owned session publishes its own transitions through the service's journal and update stream (`RuntimeProfileStatusPublisher`): one `status_changed` when the process runs, one when it reaches its terminal state, including an unrequested exit (`Failed`, exit in `last_error`). The calm GUI already reloads the profile snapshot from that push (`useRuntimeProfiles`) and polls no runtime status; the only runtime-status poll, `TorchModelSlotsSection` (FE-I09), is not rendered by the calm GUI. | FE-I52 | `pumas-core` runtime profiles | **Gating:** satisfied | Rust: `runtime_profiles::tests::killed_managed_child_publishes_failed_terminal_state` (SIGKILLs a managed child; the update stream pushes `status_changed` and the snapshot at that cursor reports `Failed`; fails without the terminal publish), `requested_stop_publishes_exactly_one_stopped_state` and `crash_then_relaunch_publishes_running_failed_running_in_order`. Frontend: `hooks/useRuntimeProfiles.test.tsx` (the calm rail moves from Running to "Stopped after an error" on the push; no snapshot read without it) | A runtime status the GUI shows without a push |
| SF-04 | High | **The install tag is not validated before files are written.** `VersionManager::install_version_with_preview` (`pumas-app-manager/src/version_manager/mod.rs:1167`) never calls `validate_version_tag`. Paths are built by raw joins in `installer.rs` and `installer/torch.rs`. Remove, dependency and launch paths already validate the tag (`c9ed4287`). **2026-12-09:** fixed in #243 (merged). The manager entry point and the installer's shared dispatch both validate, so trellis.cpp, ONNX Runtime and Basalt are covered, and sd.cpp (#235) and Strata (#236) inherit the check. | FE-I41, APM-03 | `pumas-app-manager` | **Gating** | Installer test: a `../x` tag is refused before any filesystem effect. In #243, `install_tag_tests.rs` covers `../x` plus 12 other traversal, absolute, separator, empty and NUL forms, for every runtime, at both entry points, comparing the whole directory tree. | — |
| SF-05 | High | **The release is missing its SBOM and provenance assets.** The published v0.8.0 has no `.spdx.json` or provenance asset, although the release candidate produces them (`build.yml`, `write-release-metadata.py`). The SBOM is the attribution-input closure, not proof of what the runtime contains, and the provenance is unsigned. The Torch native RPC E2E job is not a release-candidate dependency. #160 (draft upload) and #177 (asset names) merged for 0.8.1, so a tag build's candidate, metadata included, now reaches the draft release. **2026-12-09:** v0.8.2 was published with all 36 planned assets (16 SBOMs and the provenance included). #246 (merged) adds the release-artifact check: Build runs it on every candidate, the draft workflow compares stored digests, and `gh-release:vX.Y.Z` runs it on a draft. It passes on v0.8.2. The Torch E2E dependency point is unchanged. | DRBT-A8, PRG-A6 | Release workflow | **Gating:** 0.9.0 publishes the metadata assets the artifact plan lists | Release-artifact check on the 0.9.0 draft release | Artifact plan changes |
| SF-07 | Medium | **Torch is advertised as "OpenAI-compatible".** `launcher-data/plugins/torch.json:4` and `frontend/src/config/apps.ts:50` (since removed with the old renderer) say "OpenAI-compatible API", but the sidecar is a private, OpenAI-shaped subset ([torch-server README](../../../torch-server/README.md)). Separately, text `usage` is always zero and `finish_reason` is always `"stop"` (`torch-server/openai_api.py`). **2026-12-09:** the copy is fixed in #247 (merged): `torch.json`, the `serve.py` docstring and the `TorchServerConfig` comment. The `usage`/`finish_reason` part stays open and non-gating, and the README discloses it. | DRBT-I9, DRBT-I7 | Product copy; Torch sidecar | **Copy gating** (it may be fixed by the calm GUI replacing `apps.ts`). The `usage` and `finish_reason` part is not gating. | Copy matches the sidecar contract | — |
| SF-08 | High | **Some GUI behavior has never been proven in a real run.** These are: the launcher-root matrix (ready, recovery, unavailable, no preload) together with the first-frame reveal barrier; built-entry default and library-only variants; the startup degradation workflow; and a click on an external link opening the system browser. Today's tests are jsdom and component tests. | FE-A8, FE-I17/I19/I20, PRG-I21, FE-I07, FE-A6, FE-I02, ELE-01 | Calm GUI implementation | **Gating:** these become calm GUI acceptance claims | User-workflow evidence in a representative Electron run, on each platform where it applies | — |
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
