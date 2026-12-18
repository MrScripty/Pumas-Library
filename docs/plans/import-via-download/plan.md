# Plan: Imports use the download pipeline

**Plan status:** `Active`

**Goal:** a local import is a download whose bytes are already on disk. Pumas
searches backwards from the files to the repository, revision and file set
they came from, then ingests them through the same preflight, verification,
custody and finalization a download uses. Imported and downloaded models end
up with identical records. There is no second registration path for a model
whose source is known.

**Baseline:** `main` at `b5f31c5c` (after v0.8.0). Already on main and
assumed here: #119 (copy imports keep the caller's `repo_id`, the stopgap),
ADR 0008 (finishing retained copied publications), #156 (receipts with a raw
device number), #158 (import publication kept out of the watcher).

**Target:** 0.9.0 ("import-via-download").

**Current phase:** verifying on `main`. S1–S8 merged ([#190], [#209]), and
S4b (A2b) in [#273] (2026-12-11).

**Next slice:** none. On 2026-12-18 the owner accepted A2b on the simulated
tests and the 1 MB live file below, so no larger file is resumed for
0.9.0. A2b gates 0.9.0 (owner decision 2026-12-09: "the point of
importing is that you dont need to download what is already on disk").

**Release sign-off (2026-12-17, `main` at `dd59f2f5`):** in a scratch HOME,
`cargo test -p pumas-library --lib -- import_source` passed
26 tests (2 opt-in live tests ignored), including
`a_truncated_local_file_is_completed_by_resuming_it`,
`a_truncated_file_whose_bytes_are_not_the_start_is_fetched_whole_with_a_reason`,
`a_truncated_file_is_planned_only_for_its_claimed_repository` and
`import_of_published_bytes_equals_a_download_of_them`. The opt-in live tests
were not run (they reach the Hub).

**Composed-design review:** applicable. The composition adds one owner
(`model_library::source_identification`, the reverse search) and one API
module (`api::import_source`, plan/ingest/re-identify). Ingest adds a seed
step to the existing `start_prepared_hf_download_*`; it adds no second
transfer, verification or finalization path. Callers (RPC, desktop) know
only plan → start; they do not know how bytes are matched.

## Why

The backend import (`import_model`, `import_batch`) makes no Hugging Face
call. It writes a record with an unknown task, unknown modalities and no
license, and marks it `pending_online_lookup`, a flag nothing processed.
Identification lived in the desktop import wizard
(`useModelImportWorkflow`, `modelImportMetadataLookup`,
`buildEmbeddedMetadataMatch`): it ran `lookup_hf_metadata_for_file` and
forwarded only part of the match. RPC consumers, Pantograph and scripts got
incomplete records. Backend functionality must not live in the frontend.

Evidence from 0.8.0 testing (LFM3-Audio-2B Q4_0, Qwen3-Reranker-0.6B Q8_0),
each now a regression test:

| Bug | Regression test |
| --- | --- |
| `lfm3-audio-2b-q4_0.gguf` matched to the safetensors original `LiquidAI/LFM3-Audio-2B` as `filename_exact` at 1.0 | `gguf_is_confirmed_against_its_gguf_repository_not_the_original` |
| reranker fuzzy-matched to `arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit` with `requires_confirmation: false` | `name_only_candidates_are_never_confirmed`, `a_byte_match_from_search_confirms_the_quantized_repository`, frontend `never forwards a match that requires confirmation` |
| lookup used the renamed library file name | `search_uses_the_recorded_original_file_name` |
| refetch without `repo_id` derived `lfm3/lfm3-audio-2b-gguf` from the family segment | `refetch_without_repo_id_identifies_by_bytes_not_by_model_id` |
| `verify_candidate` labelled a name match `lfs_match` without comparing bytes | legacy `lookup_metadata` now always requires confirmation; the RPC lookup is answered by the reverse search |
| finished downloads kept `pending_online_lookup: true` | equivalence test asserts `false` |

## Design (binding decisions)

1. **Reverse search** (`model_library/source_identification.rs`). Candidates
   come from, strongest first: the caller's claimed `repo_id`; GGUF
   `general.repo_url` / `general.source.*`; GGUF `general.base_model.*` and
   the `<repo>-GGUF` sibling of every named repository; Hugging Face search
   by each original file name's stem and base name and the embedded model
   name. A candidate is **confirmed** only when every local weight file
   equals one of its published LFS files by SHA-256 at the commit `main`
   resolves to. Files are hashed only when a candidate publishes a file of
   the same size; known digests (library records) are reused. Several
   byte-identical repositories with no stronger origin are **ambiguous** and
   listed for the caller to choose. Anything weaker (truncated copies, some
   files, same name with other bytes) **needs confirmation** and is never
   applied. Offline is **unavailable**, not "unidentified".
2. **Plan** (`plan_model_import`, read-only). For a confirmed source it builds
   the exact-files `DownloadRequest` a user would have made (the matched repo
   paths), prepares it at the confirmed commit with
   `prepare_hf_download_owned_at_revision`, resolves the same file selection
   a download makes (payload, shards, companions), and reports per file
   whether it is local, truncated or missing, plus the model ID, artifact ID,
   destination and whether the model already exists.
3. **Ingest** (`start_source_import`). The plan is rebuilt in the backend;
   the caller's acceptance is not evidence. The confirmed local files are
   copied into a private import stage, hashed while copied, and the stage is
   published as the (absent) download destination. The ordinary download is
   then started at the commit: it verifies every seeded file against the
   published SHA-256 before reuse, fetches only the rest, and finalizes
   through `finalize_downloaded_directory_at_revision`. The record is a
   download record by construction. The source file is copied, never moved.
4. **Consent (D1, decided).** Fetching anything is per-request consent
   (`fetch_missing`). Without it a plan with missing files is refused with
   their names; the caller may instead import as a copy.
5. **No source or offline.** The copied import is unchanged and keeps
   `pending_online_lookup`. `reidentify_imported_models` (dry run by default)
   identifies such records from their recorded digests and original names
   and, when confirmed, writes repo, revision, Hugging Face evidence,
   pipeline tag, task semantics, license and card in place, without moving or
   copying files. `refetch_metadata_from_hf` without a recorded `repo_id` uses
   the same identification and refuses with reasons when nothing is
   byte-confirmed.
6. **Projection.** The wizard calls `plan_model_import` and
   `lookup_hf_metadata_for_file` (now answered by the reverse search) and
   renders them. It offers one consent control for fetching missing files and
   ingests verified single files through `start_source_import`. It no longer
   derives repo IDs from embedded metadata and never forwards a match that
   needs confirmation.

## Acceptance

| ID | Claim | Kind / env / mode | Status |
| --- | --- | --- | --- |
| A1 | Importing a file whose bytes match a repository yields a record equal to a download of the same files at the same revision (repo, revision, evidence, pipeline tag, task, modalities, license, card, artifact ID, expected files, model ID) | integration, simulated Hub, automated: `import_of_published_bytes_equals_a_download_of_them` compares the whole `metadata.json` except timestamps; system, real Hub, opt-in: `live_import_record_equals_download_record` | satisfied (both; live evidence below) |
| A2 | A missing companion is reported by name and refused without consent; with consent it is fetched through download custody | integration, simulated, automated (same test) | satisfied |
| A2b | A truncated local file is completed by resuming, not refetching. Gates 0.9.0 | integration, simulated Hub, automated: `a_truncated_local_file_is_completed_by_resuming_it` (one ranged transfer, no whole one, original untouched), `a_truncated_file_whose_bytes_are_not_the_start_is_fetched_whole_with_a_reason`, `a_truncated_file_is_planned_only_for_its_claimed_repository`; system, real Hub: a 1 MB LFS file truncated in a scratch root (below) | simulated and live (1 MB file) satisfied, rechecked 2026-12-17; `accepted` on this evidence (owner decision 2026-12-18; no larger live file) |
| A3 | Weak matches are never applied without confirmation; each 0.8.0 lookup bug has a regression test | focused, automated (table above) | satisfied |
| A4 | RPC, native crate and desktop imports run the same backend path; wizard matching code removed | contract + component tests; desktop wiring | satisfied (frontend projection tests, RPC dispatch) |
| A5 | Existing imported records can be re-identified without re-copying; the two 0.8.0 test imports are repaired this way | integration simulated (`refetch_without_repo_id_…`); real records, read-only dry run (`live_reidentification_dry_run_of_existing_records`) | simulated satisfied; real dry run confirms both (below); applying is D5 |

### Live evidence (2026-12-09, real huggingface.co): A2b

- **Resumed.** `ggml-org/tinygemma3-GGUF`'s `mmproj-tinygemma3.gguf`
  (1 039 072 bytes, LFS, SHA-256 `93c2ba8c…`) was downloaded through Pumas
  RPC in one scratch root, and its first 500 000 bytes were written to a
  separate folder. In a fresh scratch root, `plan_model_import` with the
  claimed repository planned the file `truncated` with `reused_bytes`
  500 000 and `fetch_bytes` 539 072 ("488.3 KB on disk reused, 526.4 KB to
  fetch"), and the README as missing (203 bytes, `missing_bytes` 539 275).
  `start_source_import` completed it: the library's file has SHA-256
  `93c2ba8c…`, and the truncated original kept its own (`262d89ae…`).
- **Wrong prefix.** The same with 500 000 other bytes: the resumed file
  failed the published SHA-256, so the bytes were discarded and the file was
  fetched whole. The download completed with the reason on it (then in `error`; now a notice, "The 500000
  bytes of mmproj-tinygemma3.gguf already on disk were not the start of the
  published file (expected SHA-256 93c2ba8c… of mmproj-tinygemma3.gguf, got
  SHA-256 a4998116…); they were discarded and the file is fetched whole").
  The library's file has SHA-256 `93c2ba8c…`; the original was untouched.

### Live evidence (2026-12-01, real huggingface.co)

- **S7 diffusers.** The real library's `cc-nms/tiny-sd-turbo` package, read
  only, with no claim. It was confirmed through the directory-name search at
  `046d65c3`. All 3 fp16 weights (SHA-256) and all 9 configs, tokenizer
  files and `model_index.json` (Git blob id) were reused from disk; only the
  README was fetched. A fresh download of the same request in a second
  scratch root produced an equal record in all 66 fields, timestamps excepted
  (`bundle_format: diffusers_directory`, `size_bytes` 2 419 224 082 on
  both).
- **S7 sharded set.** The real library's `ibm-granite/granite-speech-4.1-2b`
  directory (claimed; the library's directory name does not search). It was
  confirmed at `823ca793`. All 18 files of the package were reused from
  disk and nothing was fetched: 3 shards plus `out_llm.safetensors`
  (SHA-256), and the shard index, configs, tokenizer, chat template, sample
  and README (Git blob id). A fresh download of the same request produced an
  equal record in all 66 fields, timestamps excepted (`task:
  automatic-speech-recognition`, `license: apache-2.0`, `size_bytes`
  4 843 672 007).
- **S7 partial match.** The library's May copy of
  `ibm-granite/granite-speech-4.1-2b-plus` (claimed) was **not** confirmed:
  the repository changed since (D4). It is reported as `needs_confirmation`
  with per-shard reasons and nothing is applied.

- **A1.** Source: the real library's
  `mradermacher/Qwen3-Reranker-0.6B-GGUF` file
  `Qwen3-Reranker-0.6B.Q8_0.gguf` (639 MB), read only. `plan_model_import`
  with no claim confirmed `mradermacher/Qwen3-Reranker-0.6B-GGUF` at
  `6727da81…` by SHA-256 (`c525a744…`), listed `README.md` as missing, and
  planned artifact ID
  `mradermacher--qwen3-reranker-0_6b-gguf__files_c827ac36f2e2__c827ac36f2e2__revision_6727da81…`,
  the same artifact ID the real library's earlier download of that file
  carries. `start_source_import` (with consent) ingested the weights from
  disk and fetched only `README.md`. A separate scratch library then
  downloaded the same request from the Hub. The two `metadata.json` records
  are equal in all 66 fields except write and observation timestamps
  (`license_status: apache-2.0`, `match_source: download`,
  `pending_online_lookup: false`). Both ran in fresh scratch launcher roots.
- **A5 dry run.** Read-only identification of the two 0.8.0 test imports
  from their recorded digests:
  - `audio/lfm3/lfm3-audio-2b-gguf`: confirmed
    `LiquidAI/LFM3-Audio-2B-GGUF` at `39670cb5…`, both the Q4_0 GGUF and
    the `mmproj` Q8_0 by SHA-256. The safetensors original and eight other
    searched LFM3 repositories were checked and do not publish these bytes.
    Applying would set `upstream_revision`, evidence, pipeline tag, task,
    license and card; today the record is `task: unknown`,
    `license_unknown`, `pending_online_lookup: true`.
  - `reranker/qwen3/qwen3-reranker-0_6b-q8_0-gguf`: confirmed
    `ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF` at `a02f48bb…`. Six other
    repositories publish byte-identical copies; the recorded `repo_id`
    (#119) chose ggml-org. Without that claim the result is `ambiguous`
    with all seven listed, by design.

## Slices

| Slice | Content | Status |
| --- | --- | --- |
| S1 | Reverse search with hash confirmation; tests for each lookup bug | Implemented |
| S2 | Read-only plan: identification, request, selection, artifact ID, destination, completeness; `plan_model_import` RPC | Implemented |
| S3 | Ingest by seeding the download destination; equivalence test | Implemented |
| S4 | Missing files fetched through download custody with consent | Implemented |
| S4b | Truncated local files resumed as `.part` through custody | Implemented (see D6) |
| S5 | `reidentify_imported_models` (dry run first); refetch by bytes | Implemented |
| S6 | Wizard projects `plan_model_import`; frontend matching removed | Implemented (minimal; GUI redesign owns the visual design) |
| S7 | Multi-file packages (diffusers, shard sets, model directories) through the download: files outside LFS match by size and Git blob id, verified local copies are seeded with an attested SHA-256 | Implemented (owner decision 2026-12-01, reverses D2) |
| S8 | Automatic one-time background lookup with persisted outcome (`applied`, `lookup_not_found`, `needs_confirmation`), deferral when offline, `get_source_lookup_status` | Implemented (owner decision 2026-12-01, reverses D3) |

## Decisions

Owner decisions of 2026-12-01:

- **D2 (reversed): multi-file imports use the download too.** Diffusers
  packages, shard sets and model directories match file by file: LFS files by
  SHA-256, files published outside LFS by path, size and Git blob id. Matching
  bytes come from disk; the download fetches the rest (configs, README,
  missing shards) under the same consent rule. The remote manifest and
  metadata are always fetched. Partial matches are reported with reasons and
  need confirmation. Mechanism: a verified local copy of a file published
  outside LFS gets an attested SHA-256 in the download selection, so the
  download verifies and reuses it.
- **D3 (reversed): automatic one-time background lookup.** See S8 and
  `api/source_lookup.rs`. Only byte-confirmed sources are applied
  automatically; not-found is recorded with when and why and not retried
  automatically; offline and rate limits defer with backoff.
- **D4 (accepted).** Only the commit `main` resolves to is compared.

Owner decision of 2026-12-18:

- **A2b evidence accepted.** A2b is accepted on the simulated tests and the
  1 MB live resume. No larger truncated file is resumed against the Hub for
  0.9.0.

Owner decision of 2026-12-09:

- **D6: a truncated local file is resumed, not refetched.** A local weight
  file smaller than a published LFS file of the same name is a truncated
  copy. Its prefix cannot be checked before the rest arrives (an LFS file
  publishes one SHA-256), so it is never a byte-confirmed match: without a
  claim the identification needs confirmation, as before. When the caller
  claims the repository and every local weight file is published whole or
  as the full file of a truncated copy, the plan is the download those
  files belong to. Each truncated file is planned `truncated` with
  `reused_bytes` (on disk) and `fetch_bytes` (the rest), and a reason
  "`<file>`: N GB on disk reused, M GB to fetch"; consent covers only what
  is fetched. Ingest copies the local bytes into the import stage as the
  file's `.part` (the original is never touched), and the download resumes
  after them with an HTTP Range request. The published SHA-256 checks the
  assembled file. If it fails, the prefix was not the file's start: the
  bytes are discarded and the file is fetched whole once, with the reason
  as a notice on the download (`notices`, kept with the saved download
  across pause, resume and restart; never an `error`). Plain Git files are small
  and are fetched whole. The Hub's LFS publishes no chunk digests Pumas
  reads today, so no prefix is verified up front.
- **D5 (accepted).** Apply re-identification to the real library after
  merge, dry run first, with the owner's OK.
- **D6 (accepted).** Hint-less repositories plan as `unknown/<owner>` for
  both import and download.

Shared download functions touched (coordinate with the S3 pipeline work):
`ResolvedDownloadSelection::{files, tree, attest_regular_file_digests}` and
`validate_pinned_execution_tree` (accepts an attested SHA-256 only for a file
the pinned tree publishes outside LFS) in `model_library/hf/download.rs`;
`start_prepared_hf_download_seeded` in `api/hf.rs`;
`calculate_directory_size` in `model_library/external_assets.rs` (no longer
counts Pumas's control documents). Finalization is unchanged.

## Known limitations

- A crash between seeding the destination and download admission leaves the
  seeded directory without a download marker; it is then an orphan that
  `adopt_orphan_models` can register. Admission failures remove it.

## Re-plan triggers

- A download admission change that refuses a pre-existing destination with
  verified files (the seed step depends on reuse of verified finals).
- Hub API changes to the tree/LFS fields the confirmation reads.

## Links

- ADR 0008 (copied publication), ADR 0007 (model declarations).
- `rust/crates/pumas-core/src/model_library/source_identification.rs`,
  `rust/crates/pumas-core/src/api/import_source.rs`.

[#190]: https://github.com/MrScripty/Pumas-Library/pull/190
[#209]: https://github.com/MrScripty/Pumas-Library/pull/209
[#273]: https://github.com/MrScripty/Pumas-Library/pull/273
