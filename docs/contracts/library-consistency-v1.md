# Library consistency v1

`PumasApi::check_library_consistency()` and
`PumasApi::repair_library_consistency(dry_run)`, and the JSON-RPC methods
`check_library_consistency` and `repair_library_consistency`, report and
repair the places where the library's storage and its records disagree. Both
are additive Full-profile operations; no existing method changes. The desktop
does not call them yet.

## Requests

| Method | Parameters | Effect |
| --- | --- | --- |
| `check_library_consistency` | none (`{}` or absent) | Read-only. Same report as a dry-run repair. |
| `repair_library_consistency` | `{"dry_run": true}` | Read-only. Lists the repairs as `planned`. |
| `repair_library_consistency` | `{"dry_run": false}` | Applies the repairs. |

`dry_run` is required and must be a boolean: a repair moves models and
changes their IDs, so it is never inferred from a missing field. Unknown
fields, a missing or non-boolean `dry_run` are refused with `-32602` and a
reason naming the field.

## Report

`LibraryConsistencyReport` (`contract_version: 1`):

| Field | Meaning |
| --- | --- |
| `dry_run` | `true` when nothing was changed. |
| `models_checked` | Model directories examined. |
| `misfiled_models` | Models whose storage bucket (first ID segment) differs from their category, whose record differs from what their files now say, or whose family directory differs from their recorded family. Each names `storage_bucket`, `recorded_category`, `category`, `category_source` (the evidence), `target_model_id` (absent when only the record changes), a `reason`, and, when the repair cannot place it, `blocked_reason` (text for people), `blocked_code` (why, as a code) and `needs_confirmation` (`true` when only a person's choice of category settles it). |
| `empty_directories` | Library-relative directories whose whole tree holds no file. Storage bucket directories and hidden (Pumas-private) directories are not listed. |
| `stale_index_rows` | Index rows whose model directory does not exist and that are not marked as missing yet. Reported only; `refresh_model_index` marks them. A marked model is in the catalog with `filesMissing`, not here. |
| `unindexed_models` | Model directories with metadata but no index row. Reported only, as above. |
| `downloads_without_model` | Completed downloads in this session whose record names no library model. |
| `repairs` | One entry per action: `action` (`relocate`, `update_record`, `remove_empty_directory`), `subject`, `target`, `outcome` (`planned`, `applied`, `refused`), and for a refusal its `reason` (text for people), `reason_code` and `needs_confirmation`. |

`blocked_code` and `reason_code` take one of:

| Code | Meaning |
| --- | --- |
| `needs_confirmation` | Only weak evidence gives the category; a person chooses it with `set_model_category`. `needs_confirmation` is `true` exactly for this code. |
| `application_links` | Application links point into the model's directory. |
| `target_exists` | A model already exists at the target ID. |
| `stale_target_row` | An index row already holds the target ID without its directory. |
| `not_plannable` | The model cannot be reclassified now (an unfinished import, an unreadable record). |
| `changed_since_check` | The model changed between the check and the repair. |
| `repair_failed` | The repair itself failed; the reason says how. |

Callers decide from the codes and `needs_confirmation`, never from the
wording of a reason, which may change.

Consumers must ignore fields and enum values they do not know.

## Semantics

The category of a model is decided by the same evidence ordinary
re-detection uses: a person's choice, then file facts (a diffusers
`model_index.json`, GGUF heads, architectures), then task tags and names.
The check plans each model's reclassification with the storage bucket
following that category and reports the plans that would change placement or
record. A real repair carries out exactly those plans through the
reclassification path:

1. the model directory is renamed without replacing anything (atomic, held
   directory authority);
2. its metadata is rewritten with the new ID and category;
3. its index row moves to the new ID in one transaction together with every
   row that names it (metadata overlays and history, dependency bindings and
   their history, link exclusions);
4. runtime routes and completed downloads that named the old ID name the new
   one;
5. parent directories the move emptied are removed, below the storage bucket.

Weak evidence never decides a repair. When the category rests only on a
fallback (the weights' format signature, names, the folder) or a lone task
tag, the repair neither restates the record nor moves the model to another
category bucket; it is refused with `needs_confirmation: true` (code
`needs_confirmation`), and a person settles the category with `set_model_category` (a person's
choice is strong evidence, so the next repair places the model). Weak
evidence speaks only to the category: a move that changes only the family
directory, where the bucket, the record and the category agree, goes ahead.

A refetch of a model's source repository (`refetch_model_metadata_from_hf`)
is not a confirmation either. It records the repository's task tag and
evidence, but when only weak evidence gives another category, the record
keeps its category and carries a `needs-confirmation: …` review reason until
a person chooses it.

A model is not relocated while application links (`ModelMapper`) point
into its directory, nor when an index row already holds its target ID, nor
when its finding changed between the check and the repair; each refusal says
which.

Then empty directories are removed (an `rmdir` that refuses any directory
holding a file), while no download holds the library root.

A relocation changes the model's ID. Consumers holding the old ID (served
model IDs in other applications) must look it up again; `lookup_model` on the
old ID returns `missing`. Runtime routes and completed downloads are updated
by Pumas.

A refusal never stops the run: each refused action carries its reason and
the rest continue. Running a repair twice is safe; the second run finds
nothing to do.
