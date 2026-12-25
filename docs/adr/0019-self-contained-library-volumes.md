# ADR 0019: Self-contained library volumes

Status: Proposed (2026-12-25) for v0.10.0. Nothing here is implemented, and
three [owner decisions](#owner-decisions) are open.
Issue: [#374](https://github.com/MrScripty/Pumas-Library/issues/374).

Once accepted, this replaces [ADR 0013](0013-library-volumes.md) §1 (only
weight files move) and extends its §3 to §5. ADR 0013's registration checks,
refusals and journaled moves stay.

Affected boundaries: `pumas-core` (`model_library::volumes`, `ModelIndex`,
`PumasReadOnlyLibrary`, `merge`), additive `pumas-rpc` volume methods, the
desktop contract and the Library volumes panel.

## Goal

- Each drive opens in Pumas as a complete library, on any computer, with the
  other drives absent.
- When the drives are together they are one library, with no duplicate rows
  and nothing lost or silently overwritten.
- Pumas finds library drives it does not know yet.

## What was measured

The owner's library, read-only, on 2026-12-25:

| Fact | Value |
| --- | --- |
| Models | 118: 107 wholly on the main drive, 11 with weights on one additional volume (ext4) |
| Weights on that volume | 219.4 GB in 36 files; 29.5 GB free there |
| Other files of those 11 models, all on the main drive | 81 files, 73.6 MB |
| `metadata.json` | median 5.7 KB, largest 175 KB, 0.9 MB in total |
| Metadata, baseline, history and review edits in the database | median 15 KB per model, 2.4 MB in total |
| `models.db` | 3.35 GB, of which **99.6% is empty pages**; 14.3 MB is in use |
| Largest table in use | the update feed: 32,985 events, 10.7 MB with its indexes |
| Models with no content hash | 35 |
| Models that use another model's files | 1 (a FLUX.3 package, two components) |

So a per-volume database costs megabytes, not gigabytes. What left the main
database's empty pages behind was not established.

## Decision

### Terms

- The **main drive** is ADR 0013's primary volume.
- A model's **home** is the one volume that holds its files and decides its
  records.
- A model's **records** are its metadata, baseline, review edits, history,
  dependency bindings (with the profiles they name) and link exclusions.
- The **synced copy** is what the main drive last agreed with a model's home.

### 1. Every volume has the main drive's layout

```text
<volume root>/
  .pumas-volume/volume.json          marker (ADR 0013)
  shared-resources/models/
    models.db                        the existing index schema
    .pumas-library-id.json           this folder's own library ID
    <model_id>/                      the whole model folder, regular files only
```

The main drive keeps a real folder for each model whose home is elsewhere. It
holds copies of the small files, and a symlink for each weight file, as today.
Model IDs, app links, runtime routes and the hundreds of places that join
`library_root` and `model_id` do not change, and a model whose drive is away
stays listed with its card.

A link now points at `<volume root>/shared-resources/models/<model_id>/<file>`.
It counts as a placed file when that ending equals the link's own model ID and
path and the root is a registered volume. The test needs no access to the
drive, as in ADR 0013.

### 2. Which database decides

| Data | Decided by | Rebuilt from |
| --- | --- | --- |
| Records of a model | `models.db` on its home | The main drive's synced copy, on request, if the home's database is lost |
| `metadata.json`, on every drive | Derived from the records, as today | The records |
| Main drive's rows for models homed elsewhere | The home | The home |
| Search index, package facts, update feed | Each database, for itself | Recomputed; never copied between drives |
| Model homes and synced copies | A new table `model_placements` in the main drive's `models.db` | The volumes' databases |
| Volume registrations, move journals | `.pumas-volumes/` on the main drive (ADR 0013) | Volume markers |
| Downloads, `registry.db`, app links, consumer intents, Hugging Face cache, settings, secrets, runtimes | This computer only | Not carried by a volume |

Two databases cannot commit together, so an edit has one order:

1. The home's database commits. The edit now exists.
2. The home's `metadata.json` is rewritten through the existing
   pending-projection table.
3. The main drive commits its rows and the new synced copy together, then
   rewrites its own `metadata.json`.

A stop after step 1 leaves the main drive behind, which the next comparison
repairs.

Volume databases use SQLite's rollback journal with full sync, not WAL. The
database is then one file at rest and can be read from a write-protected drive.

### 3. When a drive comes back

Pumas compares three versions of each model's records: the home's, the main
drive's, and the synced copy. It never decides by clock or timestamp.

| What changed since the synced copy | Result |
| --- | --- |
| Only the home | Taken |
| Only the main drive (edited while the drive was away) | Written to the home |
| Both, in different fields | Both kept |
| Both, same field, same value | Kept |
| Both, same field, different values | **Conflict.** The home's value stays in use, both are stored, and a person chooses |
| History | Union, matched by content, because event numbers are local to a database |
| Model folder gone from the home | Reported as missing. The row and records stay until a person removes it |
| Deleted on the main drive while away | Deleted on the home only if unchanged there; otherwise asked |
| Home older than the synced copy (a restored backup) | Reported. Neither side is changed |
| Weight files differ from the recorded hashes or sizes | Reported. Neither side is changed |

An older Pumas that edited a drive on another computer needs no special case.
The comparison looks at content, not at a counter that the older release would
not have updated.

### 4. The same model on two volumes

A model is the same when its ID and the hashes of its weight files match.

- **Same ID, same files:** listed once. The home's copy is used, or the other
  one while the home is away. The extra copy is reported with its size, and
  only a person removes it.
- **Same ID, different files:** the model already in the library stays, and
  the other is reported. A person can add it under another name.
- **Different ID, same files:** both stay listed, and the match is reported.
  Existing links and routes use those IDs.
- **No hash recorded:** treated as different until Pumas has hashed the file.

Startup duplicate cleanup must never compare or remove copies across volumes.

### 5. Moves

ADR 0013's move stays: journal, copy, read back, switch, clean. It now carries
the whole folder and the records.

- The journal's `switching` entry is the single point where the home changes.
  Before it, the source decides. After it, recovery rolls forward.
- Edits to a model are refused, with the reason, while its move is switching.
- Before removing a source or leftover copy, cleanup checks it against the
  sizes, hashes and records in the journal. If the copy was changed on another
  computer meanwhile, it is kept and §3 or §4 applies.
- Import receipts are bound to a physical folder
  ([ADR 0008](0008-retained-copied-publications.md)). The move writes a new
  receipt for the verified copy instead of copying the old one.
- If a model uses another model's files, the move names those models. A drive
  opened alone reports a missing component by name.

| Drive pulled during | Afterwards |
| --- | --- |
| A record write | SQLite rolls back or completes it at the next open. The edit is kept on the main drive as pending, so either outcome joins cleanly |
| The copy, or before `switching` | The source is untouched. The partial copy is discarded when the drive returns |
| `switching` | The model is reported as interrupted. Recovery finishes when the drive returns |
| Cleaning | The model is usable. The leftover waits as `cleanup_pending` |

### 6. Old and new versions

**An older Pumas and a converted main drive.** Releases before this one would
not recognise the new links and could treat those models as empty. So
converting a library raises the index schema version from 1 to 2. Releases
0.8.0 to 0.9.0 already refuse a newer version before writing, and say to use
the newer release. Releases 0.7.0 and earlier do not check, but
they do not understand ADR 0013's links either, so that risk is not new.

**An older Pumas and an additional volume.** Its database stays at version 1
and its folders hold regular files, so 0.8.0 to 0.9.0 should open it as an
ordinary library, with the drive as the launcher root. Phase 3 tests this.

**This Pumas and an old library.** It keeps working in the old layout. Nothing
is converted until a person starts it, and until then moves use the old layout.

`.pumas-library-id.json` must not gain fields: released versions reject unknown
ones. New facts go in `volume.json`, which tolerates them, and only as hints,
because an older release drops them when it rewrites the file.

### 7. Converting an existing library

"Make each drive a complete library" is a step the person starts. It first
shows what it will do, the space it needs and anything that blocks it. Then,
for each placed model, with a journal entry before each change:

1. Hash the placed weights and compare them with their manifest. A mismatch
   stops that model and is reported.
2. Give the weights a second name in the new model folder with a hard link,
   which needs no extra space. On a filesystem without hard links they are
   renamed instead, which destroys no bytes and can be renamed back.
3. Copy the small files, read them back and compare hashes.
4. Write the records to the volume's database, read them back and compare.
5. Re-point the main drive's links and record the model's home.

A compact backup of the main `models.db` is made first. The step can be
stopped, resumed and re-checked at any time.

The old weight names stay until the person chooses **Finish**, which verifies
every model again and then removes only those names. Until then **Undo**
restores the old links and schema version 1; it needs the volume connected, and
joins its records first. After Finish, moving every model
to the main drive also restores version 1.

For the owner's library this reads 219.4 GB, copies about 74 MB to the
additional volume, and copies no weights.

### 8. Finding volumes

- **Where:** the top folder of each mounted local filesystem, and the folders
  directly inside it. Pumas looks for `.pumas-volume/volume.json` and
  `shared-resources/models/models.db`, and goes no deeper.
- **Libraries in deeper folders:** the marker gets an optional relative
  `library_path`. Conversion writes one at the top of the main drive if that
  folder is writable. It must stay on the same filesystem, with no `..` and no
  symlinks.
- **When:** at startup, on request, and when the mount list changes while Pumas
  runs. Each drive is checked in the background with a time limit, so a slow
  one never delays startup.
- **Skipped without being touched:** network filesystems (ADR 0013's test) and
  automount points.
- **What happens:** the drive is offered, never added. It appears in
  `list_library_volumes` as an additive `found` list with a code and reason. A
  dismissed offer is remembered in `volumes.json`. There is no other list.

### 9. A drive from someone else

Every found drive is untrusted until the person adds it. Until then Pumas only
reads.

- **Database.** It is opened without writing to the drive: in place as
  immutable, or from a private copy when a journal or WAL is present. Pumas
  runs an integrity check, turns SQLite's trusted schema off, and refuses any
  table, trigger or view that differs from a known release's schema. Search is
  rebuilt locally, not read from the drive.
- **Records.** IDs must be plain relative paths. Stored absolute paths are
  ignored. Work is done in bounded reads, and markers and JSON have size
  limits. One bad model is left out with a reason; the rest still open.
- **Files.** Nothing is followed through a symlink. Cards use the same
  sanitised view as any other, with no network access.
- **Never loaded from a drive:** plugins, runtimes, settings, secrets, or
  anything outside the model folders. Model code runs only under the existing
  rules, after the drive has been added.
- **Adding it** copies validated values into a database this Pumas created. If
  its marker names another library, ADR 0013's ownership rules apply.
- **Two drives with the same volume ID** (a cloned disk): the second is
  refused, naming the first.

## The 13 questions

| # | Recommendation | Why |
| --- | --- | --- |
| 1. Database split | The home's database decides. The main drive holds a copy it can rebuild (§2) | A central authority would leave a drive opened alone with records that may be stale |
| 2. What moves | The whole folder. The main drive keeps small copies and links at the same path (§1) | IDs and callers stay the same, and models that are away stay listed |
| 3. Same model twice | Match by ID and file hashes, list once, never delete automatically (§4) | IDs alone can hide different files; hashes alone would break routes |
| 4. Review edits and history | They live in the home's database, with a synced copy on the main drive (§2, §3) | They cannot be rebuilt from the files |
| 5. Marker | Keep `volume.json` and add optional hints. The set ID is the main drive's existing library ID, and each volume also has its own library ID | No new kind of identity, and older releases still read it |
| 6. Discovery | Mount tops and one level down, on startup and mount changes; offer, do not add. Removable drives included (§8) | Cheap, and nothing joins by surprise |
| 7. Read-only drives | Browse and run. Edits wait on the main drive as pending; with no main drive they are refused | Same rule as a drive that is away |
| 8. Network filesystems | Skip them | ADR 0013's reasons hold, and even a check can hang |
| 9. Migration | An explicit, resumable step with Undo until Finish (§7). An older release refuses the main drive | No surprise conversion |
| 10. Cost of consistency | Accept two synced commits per edit. SQLite's journal covers the volume, and comparison covers the gap | Edits are rare and small; no new journal is needed |
| 11. Windows and macOS identity | Use the volume GUID and volume UUID. Old path-based registrations are upgraded when next seen online with the right marker | A new drive letter should not look like a missing drive |
| 12. Downloads | Allow a chosen volume, in a later phase. Resume state stays on this computer, and a missing drive pauses the download | The main drive may lack the space |
| 13. Untrusted drives | Read-only and validated until added (§9) | A drive can carry a hostile database or files |

## Owner decisions

1. **May converting shut out older versions of Pumas?** After you convert,
   v0.9.0 and older can no longer open the main library; 0.8.0 to 0.9.0 say
   why. You can undo it. *Recommended: yes.* The alternative risks an older
   version treating moved models as empty.
2. **May you edit a model while its drive is unplugged?** *Recommended: yes.*
   Pumas saves the edit and applies it when the drive returns. If the same
   field was also changed on another computer, it keeps both and asks you. The
   alternative is to refuse such edits, which is simpler but stricter than
   today.
3. **May Pumas put a visible `shared-resources` folder on each drive, and a
   small hidden `.pumas-volume` folder at the top of your main drive?**
   *Recommended: yes.* The visible folder lets you, and v0.9.0, open a drive
   directly. The hidden one lets another computer find your main library, which
   sits several folders deep. This is hard to change after drives are converted.

Safe defaults, which need no decision unless you disagree: found drives are
offered, not added; removable drives are included; network drives are skipped;
extra copies are reported, never removed; missing models stay listed.

## Phases

Each phase ships on its own. A test that pulls a drive uses a real unmount or a
killed process at every step of the operation.

| Phase | What a person gets | Done when |
| --- | --- | --- |
| 1. Find and look | Pumas finds unknown drives. A library opens read-only. An ADR 0013 volume lists its models, files and owning library from its payload manifests | A found drive's files, names and modification times are identical afterwards, with no `-wal` or `-shm`. Hostile fixtures (schema, trigger, path, symlink, oversized and damaged) are refused with a code. Network mounts are never touched |
| 2. Safe, small index | "Compact the database", started by a person. Rebuilds keep records | Every row is equal before and after, and killing it at any point leaves a valid database. Deep scan, and a rebuild with a model folder missing, keep review edits and history |
| 3. Complete drives | The conversion step, whole-folder moves, and edits written to the home | An unplugged drive opens read-only on another machine with records and files equal to the main drive's. Interrupting conversion or a move at each step loses nothing. Undo restores the old state. v0.9.0 refuses the main drive without writing and opens the volume alone. Any difference on return is reported and changes neither side |
| 4. Rejoin | Open a drive alone for editing. Edits join when it returns, conflicts are shown, and a drive can be added to another library | Every row of the §3 and §4 tables has a test, including edits made with v0.9.0. Joining twice changes nothing the second time |
| 5. Everyday use | Downloads to a chosen volume. Stable identity on Windows and macOS | A download resumes after its drive is pulled. A drive at a new letter or mount point is online without registering again |

Phase 1 changes no existing file. Phase 3 needs phase 2. A drive opened alone
is limited to reading until phase 4 can join its edits.

## Existing behaviour the build must handle

Found by reading the code, not by running it:

- Row deletion cascades to review edits, history and bindings.
  `deep_scan_rebuild` deletes every ordinary model's row before re-indexing,
  and `rebuild_index` deletes rows whose folder is missing. Only tests call the
  deep scan in this repository, but it is public API. Phase 2 fixes both.
- `PumasReadOnlyLibrary` opens SQLite read-only but not as immutable, so it can
  create `-wal` and `-shm` files beside the database. Phase 1 must not use it
  unchanged on a found drive.
- Library merge refuses its public, path-only entry point, compares one hash
  per model and removes sources. Joining can reuse its hash matching, but not
  its removal.

## Alternatives considered

- **Main drive decides, volumes hold copies.** Rejected. Edits made on a drive
  opened alone would have no authority, and losing the main drive would lose
  the only reliable records.
- **No folder on the main drive for models elsewhere.** Rejected. Every caller
  would need a per-model location, and rebuilds would drop the rows of models
  that are away.
- **Records in a file in each model folder.** Rejected. It is a second store
  beside the index, with its own consistency rules.
- **Keep weights in `.pumas-volume/payloads/` and link to them from the
  volume's model folders.** Rejected. Those links fail on drives without
  symlinks, and Pumas skips relative ones.
- **Newest edit wins.** Rejected. Clocks differ between computers, and it
  overwrites silently.

## Consequences

- An edit to a model on another volume costs two synced writes.
- Small files of models homed elsewhere exist twice.
- An additional volume opened alone shows only its own models. The main drive
  opened alone shows all of them, with the others offline.
- Losing an additional volume loses its weights, not its records. A model on
  the main drive still has one copy of its records, as today.
- [ADR 0003](0003-download-location-reconciliation.md) custody stays on the
  computer that made the download, and is not needed to open a volume.
