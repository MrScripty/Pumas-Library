# Execution Ledger: Calm GUI

## 2026-12-01 — M0 design reference and plan

- Copied the owner's mockup (`docs/mockups/calm-gui`) unchanged into the branch.
- Mapped each mockup screen to the current frontend views and backend data;
  recorded gaps G1–G6 and their dispositions in the plan.

## 2026-12-01 — M1 backend discovery (`465683e1`)

- `get_runtime_providers` gained artifact formats, serving tasks,
  launch-on-serve modes and per-mode request controls. New
  `get_model_run_options`. Shared `provider_artifact_refusal` keeps the run
  panel's refusals identical to serving validation.
- Evidence: `cargo test -p pumas-library --lib serving::` 48 passed (incl.
  run options and the request-control consistency test);
  `cargo test -p pumas-rpc --bins runtime_provider` 3 passed; clippy on both
  crates with `-D warnings` clean; desktop contract regenerated; Electron
  conformance 47/47, Electron tests 305/305, `validate` clean.
- Lockfile change (fonts) required regenerating both release attribution
  inventories with `scripts/release/generate-notices.py`.

## 2026-12-01 — M2–M5 calm shell, library, run panel, engine pages (`d8116b89`, `1ea159a0`)

- Deleted: Header, HeaderControls, HeaderResourceStrip, AppSidebar, AppIcon,
  AppIndicator, StatusFooter, AppShell, AppShellPanels, the per-app panels,
  ModelServeDialog and its form, ModelSearchBar, the llama.cpp/ONNX library
  sections, the static app list, the frontend compatibility table and the
  serve-action build alias.
- Evidence: frontend 130 files / 876 tests, library-only 4, lint and
  typecheck clean.

## 2026-12-01 — M7 real Electron verification

- Environment: Linux X11, dev build (`rust/target/debug/pumas-rpc`, built
  frontend), launcher root = this worktree (isolated library), separate
  Electron profile, CDP on 9333. The owner's installed instance kept running
  untouched on the real library.
- Imported LFM3-1.7B, Qwen3-Reranker-0.6B, harrier-oss-v1-270m and
  Qwen3-Embedding-0.6B through `import_batch` (copies; sources unchanged).
  Installed llama.cpp `b12892+cuda-12` through `install_version` because the
  version list offers no llama.cpp release (CG-I1). Created GPU and CPU
  router presets through `upsert_runtime_profile`.
- Inside one `gpu.sh` session: opened the run panel on LFM3-1.7B (llama.cpp
  selected, ONNX/Torch refused with the backend reason, Ollama offering
  install, GPU/CPU placements from presets, fit verdict, context steps to
  the 256K trained context), ran it (Loading, then Running with endpoint),
  saw the row badge, rail dot and gateway address, stopped it from the row,
  stopped the presets.
- Keyboard: `/` focused search; the panel opened on the selected engine
  radio; Escape closed it.
- Found and fixed during the run: the engine glyph ring collided with
  Tailwind's `ring` utility (renamed), duplicate "All kinds" chip, engine
  header showing Stopped while a model was loaded (CG-I2 mitigation).

## 2026-12-01 — Review and CI follow-up

- Greptile findings (run gating, Auto placement fit, unmeasured GPU memory,
  narrow search, band segment width, hidden stop failures) fixed in
  `d1b304c6` with tests; each comment answered on the PR.
- CI: the desktop contract needed regeneration after a schema doc comment
  changed (`11984f01`); the real-producer catalog conformance suite was
  updated for the calm row (`e3c447ff`). Local `test:desktop-contract`
  65/65; frontend 131 files / 878 tests.

## 2026-12-18 — M6 Find models result rows

- `FindModelsList` and `FindModelRow` replace `RemoteModelsList`,
  `RemoteModelListItem`, `RemoteModelListItemActions` and
  `RemoteModelSummary` (deleted, with the unused `ui/ListItem` and
  `resolveReleaseIcon`). The download menu (`RemoteModelDownloadMenu`) and
  the download-state helpers stay, restyled with the calm menu classes.
- The Library row's download progress moved to `calm/DownloadProgress.tsx`
  and its action button to `calm/RowAct.tsx`; both row kinds use them.
- No backend change. An engine-marks column was tried and dropped (CG-I9).
- Function checklist: search loading, failure and empty states with Clear
  filters; kind, name, developer (search by developer), formats,
  quantizations, size range, downloads, update date, format-based engines;
  open on Hugging Face; download menu with on-demand detail loading, its
  failure and retry, no-files state, each quant with size and companion
  (card, license, code) size, **All files**, file groups with shard counts,
  multi-select total and Download selected; inline choices for up to three
  single-file options; queue another download while one runs; progress with
  a known total (percent and speed) or bytes and speed without one; queued;
  pause, resume, retry, hold-to-cancel; artifacts downloading; retry hint;
  refusal text with Hugging Face sign-in on a 401; saved (cached) results
  with their observation, no download choices, and pause, resume and cancel
  of an existing download.
- Also fixed: the kind filter chips lost their only text below 720 px.
- Evidence: frontend `vitest run` 152 files, 1162 passed (1 skipped);
  lint; `check:types`. Screenshots: headless Xvfb, real `pumas-rpc`, scratch
  launcher root; Electron main answered `search_hf_models`,
  `get_hf_download_details` and the download list and feed from recorded
  fixtures (no Hugging Face traffic).
