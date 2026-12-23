# Plan: Calm GUI

**Plan status:** `Active`

**Current phase:** M7, real-app verification (2026-12-18)

**Next slice:** M7: the owner-only evidence, the screen-reader pass (A6)
and the light-theme engine page screenshot (A7). Neither gates 0.9.0.

**Owner decision (2026-12-18):** the owner reviewed the calm GUI on the real
library and accepts it for 0.9.0 (A1, A2; closes CG-I7). The screen-reader
pass (A6) and the light-theme engine page screenshot (A7) do not gate 0.9.0.

**Release sign-off (2026-12-17, `main` at `dd59f2f5`):** A3, A4 and A5 still
hold. In a scratch HOME: frontend `vitest run` 154 files, 1149 passed (1
skipped); `test:library-only` 6 passed; `test:desktop-contract` 61 passed; Electron
`test:desktop-contract-conformance` 55 passed, 0 failed; lint and `check:types` clean;
Electron `test` 490 passed, 0 failed. SF-08 (startup screens, reveal barrier,
external links) is satisfied on candidate runs ([issues](../standards-follow-ups-2026-12/issues.md)).
**M6 (2026-12-18):** Find models shows calm result rows (CG-I5 closed). The
old result-row components are gone. Find models and Library rows share one
progress bar (`calm/DownloadProgress.tsx`) and one row action
(`calm/RowAct.tsx`). Every function of the old rows is still reachable; the
[ledger](execution-ledger.md) lists them. Dark, light and narrow screenshots
are in [reports/screenshots](reports/screenshots).

What A1, A2, A6 and A7 still need, none of which an agent can supply:

- **Owner review on the real library** (A1, A2; CG-I7): a click-through of
  every function in the reachability table with Ollama, ONNX Runtime and Torch
  installed, not only llama.cpp in a scratch root.
- **A6:** a screen-reader pass.
- **A7:** the engine page in the light theme (screenshot).

Since the last update the calm GUI also gained, outside this plan's
milestones: the compact Library header and Library maintenance page
([#288]), engine marks ([#293]), runtime presets created on install
([#337]), prepared files ([#340]) and the Sharing view for connector plugins
([#346]).

**Acceptance status:** `partial`

**Execution ledger:** [execution-ledger.md](execution-ledger.md); **issues:** [issues.md](issues.md);
**screenshots:** [reports/screenshots](reports/screenshots)

**Design authority:** the owner's mockup in
[docs/mockups/calm-gui](../../mockups/calm-gui/README.md). Where this plan and the
mockup disagree, the mockup wins unless a backend fact or an owner rule below
prevents it; each such departure is listed under
[Departures from the mockup](#departures-from-the-mockup).

## Objective

Replace the desktop GUI with the calm design for v0.9.0. The app keeps every
function it has today, but presents it as: a title bar, a rail of places and
engines, one main view, a guided run panel, and a peripheral memory band.
Everything the GUI shows comes from backend discovery. The GUI holds no model
lists, engine compatibility rules, or memory arithmetic of its own, so the
surfaces other agents are adding (audio, video and 3D, rerank and embed, S3,
import identification, Basalt) appear without GUI changes beyond rendering a
new capability value.

## Objective Acceptance

| ID | Observable criterion | Kind | Environment | Mode | Status | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | Every screen in the mockup exists in the built Electron app against the real backend: Library (filters, groups, rows), Find models, each engine page (installed and not installed), the run panel (setup, loading, running), and the memory band. Screenshots of each are attached to the PR. | `user-workflow` | `representative` | `manual` | `accepted` | Library, engine (installed and not), run panel setup/loading/running, Find models, light and narrow: [screenshots](reports/screenshots). Owner review on the real library, 2026-12-18. Find models result rows (M6) in dark, light and narrow, headless with recorded search fixtures |
| A2 | Every function reachable in the v0.8.0 GUI is still reachable: import (picker, drop, S3), Hugging Face search and download with pause/resume/cancel, metadata/notes/documents, conversion, hold-to-delete, star, Ollama link, runtime versions (install, switch, default, remove), runtime profiles (create, edit, delete, start, stop), serving start/stop, Torch probe/trial/install preview, link health, migration reports, companion backfill, launcher update, HF sign-in, library-root chooser. The reachability table in this plan names where each lives. | `user-workflow` | `representative` | `manual` | `accepted` | Reachability table below; the live click-through covered library, run, stop, engine install state, presets, versions and Find models search; owner review on the real library, 2026-12-18 |
| A3 | The run panel's engine choices, their refusal reasons, the placements offered, and the memory fit verdict come from backend RPCs. No frontend module maps formats or tasks to engines. | `contract` | `simulated` | `automated` | `satisfied` | `runPanelModel.test.ts`, `RunPanel.test.tsx`, `engines.test.ts`; `utils/runtimeProviderDescriptors.ts` keeps labels only |
| A4 | New RPC fields and methods are additive. Existing v1 payloads decode unchanged; the generated desktop contract matches a fresh export. | `contract` | `simulated` | `automated` | `satisfied` | Rust `run_options` tests and `advertised_request_controls_match_placement_validation`; Electron conformance 47/47 and Electron tests 305/305 after regeneration |
| A5 | Frontend unit tests, lint and typecheck pass; Electron and desktop-contract tests pass. | `focused` | `not-applicable` | `automated` | `satisfied` | Frontend 131 files / 878 tests, library-only 4, `test:desktop-contract` 65/65, lint, typecheck; Electron test, validate, conformance (ledger) |
| A6 | Keyboard: every control in the rail, library rows, run panel and engine pages is reachable and operable by keyboard with a visible focus ring; `/` focuses search; Escape closes the run panel; background updates do not move focus. Reduced motion stops the request ripple and transitions. | `user-workflow` | `representative` | `manual` | `partial` (not gating 0.9.0, owner decision 2026-12-18) | Real Electron: `/` focuses search, the panel opens on the selected engine radio, Escape closes it and focus returns. A screen-reader pass is pending |
| A7 | Light and dark themes both render every screen; the theme follows the OS until the user picks one. | `user-workflow` | `representative` | `manual` | `partial` (not gating 0.9.0, owner decision 2026-12-18) | Dark and light screenshots of library and run panel; engine page in light is pending |

## Constraints

- Backend owns functionality. A gap is filled in Rust (core or RPC), never with
  UI-side logic. Presentation state (selected view, filter, theme, drawer open)
  is frontend-owned.
- v1 changes are additive. Refusals carry a specific reason. No flat limits.
- No per-model code (ADR 0007); capabilities come from discovery.
- The GUI keeps the existing hooks that own async work, cancellation and
  stale-result rules (accepted in the frontend remediation plan). The redesign
  changes presentation and composition, not those contracts.
- Third-party network calls are not added: fonts are bundled, not fetched.
- Resource limits: builds through `build-slot.sh`; GPU sessions through
  `gpu.sh`; real-library sessions through `library.sh`.

## Screen Map

Mockup element, the frontend view it replaces, and the backend data it needs.

| Mockup element | Replaces | Backend data (RPC / feed) |
| --- | --- | --- |
| Title bar: brand, search, gateway address, downloads count, theme, window controls | `Header`, `HeaderControls`, `HeaderStatus` badge, `HeaderResourceStrip` | `get_serving_status` (gateway URL), download list/progress feed, `get_status` + launcher update checks, network status |
| Rail: Library, Find models, one engine glyph per provider with state ring, RAM/VRAM arcs, loaded dot | `AppSidebar`, `AppIcon`, `AppIndicator` | `get_runtime_providers`, runtime profile snapshot + feed (lifecycle), installed versions, serving snapshot (loaded models), status telemetry |
| Library: one header row (count, disk; a Filter popover with All, Running, Downloading and one entry per model kind present, plus a removable chip for the filter in effect; an Import menu; open folder; Library maintenance), Starred group then one group per kind | `ModelManager` (local mode), `ModelSearchBar` (local), `LocalModelsList`, `LocalModelGroupHeader` | `get_models` / catalog, model library update feed, downloads, serving snapshot |
| Library row: star, kind, name/org, format, quant, size, inputs to outputs, status (download progress, damaged file, engine badge with memory and placement), actions (info, convert, hold-delete, run/stop, redownload) | `LocalModelRow` and its actions | catalog model (category, modalities, format, quant, size, integrity), download status, served model status |
| Run panel: 1 engine, 2 where it runs + fit check, 3 context length, More settings (preset, GPU layers, keep loaded, alias, save as preset); loading and running states with copyable address | `ModelServeDialog` and `model-serve/*` form components | **new** `get_model_run_options` (engines with refusal reasons, memory estimate and fit per placement), runtime providers (device modes, controls), runtime profiles, `validate_model_serving`, `serve_model`, `unserve_model`, serving feed |
| Engine page (installed): header with state, Log, Start/Stop; facts (version and update, address, memory in use, how it runs); Loaded now; Library models it can run (Ollama link toggle); Presets; Recent log | `LlamaCppPanel`, `OllamaPanel`, `OnnxRuntimePanel`, `TorchPanel`, `VersionManagementPanel`, `RuntimeProfileSettingsSection`, the per-engine library sections | versions RPCs, runtime profiles, serving snapshot, `get_model_run_options` per model (compatibility), Ollama link state, profile `log_path` |
| Engine page (not installed): glyph, what it does, version picker, Install with progress | `VersionManagementPanel` install path, `InstallDialog` | available versions, install + progress |
| Find models: search, results with kind, org, downloads, updated, one button per quant with size, "already in library" | `ModelManager` download mode, `RemoteModelsList` | HF search (live and cached), download details, download start |
| Memory band: RAM and VRAM bars, one segment per loaded model in its engine colour, "other programs", hatched preview of a pending run, red outline when it will not fit; GPU and CPU load | `HeaderResourceStrip`, `StatusFooter` | status telemetry (RAM, VRAM, CPU, GPU), serving snapshot (`memory_bytes` per model), `get_model_run_options` (preview) |
| Toasts with Undo | inline notices | client presentation of mutation outcomes |

## Function Reachability

| Function today | Where it lives in the calm GUI |
| --- | --- |
| Import from files, drop on window | Library header Import menu, "From files…"; drop zone unchanged |
| Import from S3, persisted S3 imports, transfer retry | Library header Import menu, "From S3…" |
| HF search, cached search, kind filter, developer search | Find models |
| Download pause / resume / cancel / recover partial / retained failures | Library rows (Downloading filter) and the title bar downloads button |
| Metadata, notes, documents, related models, runtime route editor | Row info action opens the existing metadata modal |
| Convert format | Row convert action (hover/focus) |
| Delete | Row hold-to-delete (hover/focus) |
| Star | Row star |
| Ollama link / exclude | Ollama engine page, "Library models it can run" |
| Runtime versions | Engine page facts (version, update) and its Versions section |
| Runtime profiles | Engine page Presets |
| Serve / unload | Row run/stop and the run panel; engine page Loaded now |
| Torch probe, startup trial, install preview | Torch engine page sections |
| Link health, library volumes, migration reports, companion backfill, source lookups, saved S3 sources, generated files | Library maintenance page, opened from the wrench on the Library header (the rail keeps Library current) |
| Launcher update, HF sign-in, choose library root | Title bar menu |
| Network and rate-limit status, startup notices | Title bar status and the notices banner |

## Backend Gaps

| ID | Gap | Disposition |
| --- | --- | --- |
| G1 | The GUI decides which engine can run a model from a hand-written table (`utils/runtimeProviderDescriptors.ts`: formats, launch-on-serve, placement controls). This is functionality living in the UI. | **Filled (M1).** Extend `get_runtime_providers` additively with each provider's artifact formats, serving tasks, launch-on-serve modes and placement controls, from `ProviderBehavior`. Delete the frontend table. |
| G2 | No per-model answer to "which engines can run this, and why not". | **Filled (M1).** New `get_model_run_options { model_id }`: one entry per registered provider with `runnable` or a refusal `{ code, message }` from the same checks `validate_model_serving` applies: the model's artifact format, and its task against the provider's serving tasks ([#357](https://github.com/MrScripty/Pumas-Library/issues/357)). Search results carry the same answer as `runtimeProviders`. |
| G3 | No memory estimate or fit check before running. | **Filled (M1).** `get_model_run_options` returns the model's weight bytes and, per offered placement, the VRAM and RAM it would add and whether that fits in the free memory the telemetry sampler last observed, with the basis of the estimate. Context (KV cache) memory is not modelled yet; the basis says so and the run panel shows it. |
| G4 | Served models report one `memory_bytes` (only Ollama fills it); the band wants VRAM and RAM per model. | **Defer.** Band shows a segment per model that reports memory, attributed by placement, and folds the rest into "other". Owner: serving providers. Trigger: per-provider memory measurement lands. |
| G5 | No "request in flight" signal per served model (the ripple). | **Defer.** The ripple is wired to an optional field and stays off until the gateway publishes it. Owner: gateway. |
| G6 | No log tail RPC; only "open log". | **Defer.** Engine page shows Open log. Trigger: a bounded log-tail read is added for profiles. |

## Extension Points

- **New engines (Basalt, audio, video/3D providers):** the rail, run panel and
  engine page iterate `get_runtime_providers`. A provider needs an icon in
  `public/` and a hue token; without them it gets a monogram and a neutral hue.
- **New model kinds and modalities (STT, TTS, video, 3D, rerank, embed):** kind
  chips, groups, row icons and the inputs-to-outputs cell render whatever
  category and modality strings the catalog reports. Unknown values get a
  generic icon and their own name.
- **Engine compatibility for new tasks:** `get_model_run_options` returns the
  backend's verdict; the run panel renders it.
- **S3 sources and import identification:** the Library Import menu lists the
  import sources; identification results render in the existing import dialog.

## Departures From The Mockup

| Mockup | Calm GUI | Reason |
| --- | --- | --- |
| Google Fonts link | Bundled Atkinson Hyperlegible Next and Mono (OFL) | CSP and no third-party network calls |
| Install an engine inside the run panel | The panel's Install opens the engine page | Runtime installation has its own progress, version choice and dependency flow; duplicating it in the panel would be a second owner |
| Context slider changes the fit estimate | Fit shows weights only and states that context adds more | G3 basis |
| Hatched preview on hovering ▶ | Preview while the run panel is open | Hover preview needs an RPC per hover; decided against background traffic |
| Row actions hide below 720 px | Row actions stay reachable at every width | Hiding them made delete and convert unreachable on narrow windows |
| Damaged file offers re-download | Damaged file opens the details with the integrity message | No backend re-download action exists for a damaged file yet |
| (current GUI) "Serve" inside the metadata runtime-route tab | Removed; run from the library row | The route tab keeps saving the model's preset; the run panel is the one place to run |
| "Save as preset" in the run panel | "Edit presets" opens the engine page | Creating presets stays with the preset editor (one owner) |
| Find models: one button per quant with its size | Up to three single-file choices get their own button; more choices, and multi-file groups, are chosen in the download menu, which always lists every choice and **All files** | A GGUF repository often has twenty or more quants; one button each would wrap the row many times |
| (no mockup element) Engines on a search result | Engine marks for the engines the backend's task-aware answer says run it (`runtimeProviders`) | The mockup shows none; a result should say what can run it, from the same answer as run options (CG-I9) |

## Decisions Pending Owner

- D1 Fonts are bundled from `@fontsource` (OFL-1.1). Reversible.
- D2 Theme choice persists in renderer local storage as a presentation preference.
- D3 Install-from-run-panel navigates to the engine page (see departures).
- D4 Memory fit uses weights-only estimates until a context-aware estimate exists.
- D5 Link toggles show on every engine page (the old GUI offered them on every
  app page); the mockup shows them only for Ollama.
- D6 Engine Start starts the first managed preset; Stop stops every running
  preset. The legacy Ollama/Torch process controls apply only while an engine
  has no preset.
- D7 Screenshots are committed under `reports/screenshots` as acceptance
  evidence (1.2 MB).

## Superseded Remediation Items

From [frontend-and-ui](https://github.com/MrScripty/Pumas-Library/blob/b5f31c5ce7181a827b6777b44ef2e517547dc8bf/docs/plans/current-standards-remediation-2026-09-03/frontend-and-ui/issues.md) (retired; at `b5f31c5c`):

- FE-I12 (Link Health and Migration Reports disclosures lack expanded
  relationships): the panels move under "Library maintenance" unchanged; the
  move does not fix the disclosure semantics, so FE-I12 stays open.
- FE-I52 (runtime-profile snapshot staleness): observed live (CG-I2) and
  mitigated in the engine projection; FE-I52 stays open.
- Serving-dialog items FE-I53, FE-I55, FE-I56, FE-I58 are not superseded: the
  run panel reuses the accepted draft and action hook, so their behavior and
  tests carry over.
- No other row is touched by a presentation change.

The `onnx-runtime-versions/` ignore entry is outside this plan's lane but
needed: the backend creates that folder under any launcher root.

## Milestones

| ID | Goal | Write set | Gate | State |
| --- | --- | --- | --- | --- |
| M0 | Design reference and plan | `docs/mockups/calm-gui`, `docs/plans/calm-gui` | review | `Accepted` |
| M1 | Backend discovery: G1, G2, G3 | `rust/crates/pumas-core/src/providers`, `rust/crates/pumas-rpc` (contract, handlers), `electron/src` (registry, preload), generated contract, `frontend/src/types` | Rust tests for the projection and run options; contract regenerate + conformance | `Accepted` |
| M2 | Tokens, fonts, title bar, rail, memory band, theme | `frontend/src/index.css`, new `frontend/src/components/calm/*`, `App.tsx`, `LibraryOnlyApp.tsx`; delete `Header*`, `AppSidebar`, `AppIcon`, `AppIndicator`, `StatusFooter` | unit tests, typecheck, lint | `Accepted` |
| M3 | Library view and rows | `ModelManager` split into Library and Find models views, `LocalModel*` | unit tests | `Accepted` |
| M4 | Run panel | replace `ModelServeDialog` and `model-serve` form with the drawer; keep `useModelServingActions` | unit tests incl. carried serving tests | `Accepted` |
| M5 | Engine pages | replace `app-panels/*Panel` with one engine page; keep version, profile and Torch sections | unit tests | `Implemented` |
| M6 | Find models view | `RemoteModelsList` presentation | unit tests | `Accepted` |
| M7 | Real-app verification and screenshots | none (evidence) | A1, A2, A6, A7 | `Verifying` |

## Re-plan Triggers

- A backend gap turns out to need a contract change that is not additive.
- An accepted serving or download behavior cannot be preserved by the new layout.
- Another agent lands a provider or modality the extension points do not cover.

[#288]: https://github.com/MrScripty/Pumas-Library/pull/288
[#293]: https://github.com/MrScripty/Pumas-Library/pull/293
[#337]: https://github.com/MrScripty/Pumas-Library/pull/337
[#340]: https://github.com/MrScripty/Pumas-Library/pull/340
[#346]: https://github.com/MrScripty/Pumas-Library/pull/346
