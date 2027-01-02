# ADR 0019: Self-contained library volumes

Status: Accepted for v0.10.0 (2026-12-25, [owner decisions](#owner-decisions)).
All five [phases](#phases) are in v0.10.0.
Issue: [#374](https://github.com/MrScripty/Pumas-Library/issues/374).

This replaces [ADR 0013](0013-library-volumes.md) §1 (only weight files move)
and its rule that a model can be deleted while its volume is away. ADR 0013's
registration checks, refusals and journaled moves stay.

Affected boundaries: `pumas-core` (`model_library::volumes`, `ModelIndex`,
`PumasReadOnlyLibrary`, the choice of library root), additive `pumas-rpc`
volume methods, the desktop contract and the Library volumes panel.

## Goal

- Each additional volume opens in Pumas as a complete library, on any computer,
  with the other drives absent.
- When the drives are together they are one library, with no duplicate rows and
  nothing lost or silently overwritten.
- Pumas finds library drives it does not know yet.

## Owner decisions

Made on 2026-12-25:

1. Volumes from v0.9.0 are migrated automatically, forward only. Older releases
   may be shut out of a migrated library.
2. A model's details cannot be edited while its volume is unavailable.
3. Everything Pumas puts on a volume lives inside `.pumas-volume`.
4. Rebuilding the index must never lose records, and the database must never
   grow without real changes
   ([#433](https://github.com/MrScripty/Pumas-Library/issues/433)).
5. **Main drive.** The library stays at its current path, because other programs
   use its files there. Only a small `.pumas-volume` marker at the top of that
   drive points to it.
6. **Lost drive.** Decision 2 also refuses deletes, so the models of a dead
   drive could never leave the list. **Forget this drive** (§3) is added for
   that case.

## What was measured

The owner's library, read-only, on 2026-12-25:

| Fact | Value |
| --- | --- |
| Models | 118: 107 wholly on the main drive, 11 with weights on one additional volume (ext4) |
| Weights on that volume | 219.4 GB in 36 files. All are present with the size their manifest records |
| Other files of those 11 models, all on the main drive | 81 files, 73.6 MB |
| Metadata, baseline, history and review edits in the database | median 15 KB per model, 2.4 MB in total |
| `models.db` | 3.35 GB, of which 99.6% is empty pages; 14.3 MB is in use |
| Dependency-history rows ever written | 5,194,199, of which 4 remain |
| Models with no content hash | 35 |

A database per volume therefore costs megabytes. The empty pages most likely
come from the dependency history, which was rewritten on every scan before
commit
[0654367e](https://github.com/MrScripty/Pumas-Library/commit/0654367e8d7b078e7d910f230d19d23e916518bd)
and deleted later.

## Decision

### Terms

- The **main drive** is ADR 0013's primary volume.
- A model's **records** are its metadata, baseline, review edits, history,
  dependency bindings (with the profiles they name) and link exclusions.
- A model's **home** is the volume that holds its files and decides its
  records.

### 1. Layout

```text
<volume root>/.pumas-volume/
  volume.json                marker (ADR 0013)
  library/
    models.db                the existing index schema
    .pumas-library-id.json   this library folder's own ID
    <model_id>/              the whole model folder, regular files only
  staging/                   copies in progress
  payloads/                  v0.9.0 weights that are not migrated yet
```

The main drive keeps a real folder for each model whose home is elsewhere, with
copies of the small files and a symlink for each weight file, as today. Model
IDs, app links and runtime routes do not change, nor do the hundreds of places
that join `library_root` and `model_id`. A model whose drive is away stays
listed with its card.

A symlink is a placed file when it runs through
`.pumas-volume/library/<model_id>/`, or through ADR 0013's
`payloads/<payload_id>/`. The test needs no access to the drive.

### 2. Which copy decides

**A model is at home on a volume exactly when its folder is under that volume's
`library/`.** Otherwise its home is the main drive, or it is missing if the main
drive has no weights for it either. Every change of home is one folder rename on
the volume, so what is on the volume always answers the question, whatever was
interrupted.

| Data | Decided by | Main drive's copy |
| --- | --- | --- |
| Records | `models.db` on the home | Rebuilt from the home |
| `metadata.json` | Derived from the records, as today | Derived |
| Search index, package facts, update feed | Each database, for itself | Recomputed, never copied |
| Volume registrations, move and migration journals | `.pumas-volumes/` on the main drive | |
| Downloads, `registry.db`, app links, consumer intents, Hugging Face cache, settings, secrets, runtimes | This computer only | Never on a volume |

An edit commits in the home's database first, then in the main drive's copy.
The home's `metadata.json` follows. If a drive is pulled during the commit,
SQLite completes it or rolls it back at the next open. Pumas reports the edit
as not confirmed, and the home's version is taken when the drive returns.

Volume databases use SQLite's rollback journal with full sync, not WAL, so each
is one file at rest and can be read from a write-protected drive.

Every change of a record goes through one place, `ModelIndex::commit_records`.
It commits to the home, and only when that succeeded to the main drive. The
small files follow the records: a file written into the main drive's folder is
copied to the home the next time Pumas looks at the model, and a file that is
only on one side is copied to the other. Pumas never takes a file being gone
from one side as a wish to delete it. A weight file added to the main drive's
folder of such a model is copied to its home and replaced by a link, once it was
not written for five minutes, because a program may still be at it. The copy is
made in `staging/`, so that edits of models go on meanwhile.

Of a small file that differs, the side that was written since both were last the
same is used. When both were, or nothing tells, the home's is used and the other
version is kept in `.pumas-volumes/replaced/<model_id>/`, and the volumes report
says so until a person deletes it. A weight file that differs is only reported,
and both stay. The model cannot leave its volume before a person chose one. A
name the drive does not tell apart from another (upper and lower case, accents)
is treated the same way, so it never replaces a file.

### 3. While a volume is unavailable

Its models are listed and searchable, and nothing about them can change. Edits,
deletes, category changes, link exclusions and moves are refused with the
reason, which the API gives too. A model that v0.9.0 placed and that is not
migrated yet follows the same rule, except that it can still be deleted: its
records are on the main drive. Background work (re-detection, card updates,
rebuilds, duplicate cleanup) skips them. A volume that is connected but
read-only refuses the same changes, and its models still run.

**Forget this drive** is for a drive that is not coming back. After a warning it
removes the drive's models from the list. Nothing on the drive is touched, and
if it is connected again it is offered as a found drive (§7).

- The warning lists the models that go and the ones that stay. A person confirms
  that very list: if it changed meanwhile, Pumas asks again.
- A model stays when it has a weight file or a link in another place, or when a
  move that stopped may have left a copy on another volume. It keeps those and
  loses its links into the drive. A copy on another volume is not removed while
  the model's own files cannot be read.
- A move that waited for the drive is settled with what is on the main drive.
  Files that a move back had already copied may be the last ones, so they are
  kept, also when the move stopped while copying. Finished copies take their
  places in the model. One whose place another file or link has taken, or that cannot be
  confirmed, is kept in `.pumas-volumes/replaced/<model_id>/`, and the answer
  names that folder. Until then such copies wait for the drive: when it comes
  back, the move is undone and they are removed.
- The records and small files of the models that go are saved first, laid out as
  on a volume, in `.pumas-volumes/forgotten/<volume_id>/<time>/`. What is
  written until a model is deleted is saved too. Pumas never reads them by
  itself.
- It is refused while the drive is connected, at its own place or another one
  and also when it cannot be used, or when another drive with a copy of it is at
  its place, and every step checks that again. The answer
  then says how many models already left and where their details are, one folder
  for each.
- The models that stay lose their links last, right before the registration goes.
  If the drive is connected meanwhile, or the registration cannot go, they get
  their links back. So a forgetting that was interrupted is repeated, or undone by connecting the
  drive. Only when Pumas was stopped between these two is the drive's copy of
  such a model reported as a second one. A model that v0.9.0 placed on the drive
  and that was never completed (§9) has no records there. If it was already
  removed, or lost its links right before Pumas was killed, when the drive comes
  back, its files are reported as files without a model, and stay.

### 4. When a volume returns

The home's records replace the main drive's copy. Only one side could change,
so nothing is merged. A model that is new on the volume is added. A model that
is gone from it is reported as missing, and a person removes the entry.

Some copies can still disagree:

| Case | Answer |
| --- | --- |
| The volume was restored from an older backup, or is a clone that went another way | The main drive's copy may be newer, so it is not replaced. The volume is read-only until a person chooses which records to keep |
| Two drives with the same volume ID are connected | The second is refused, naming the first |
| A volume was added to another library | Its marker names that library, so it is offline here (`library_mismatch`, ADR 0013). Registering it again takes the home's records |
| A move or a deletion here was interrupted, and the volume was changed elsewhere before it went on | The move is finished or undone first, and then the volume is read. A deletion that had not removed the files yet keeps the model when the volume lists it again. Records that were changed there since they were copied stay; when the library changed them too, its own are kept in `.pumas-volumes/replaced/` |
| Weight files differ in size from the records | Reported. That model is not used, and nothing is changed |

To detect the first case, each volume database keeps a list of random change
IDs, one for each commit that changed a record and one when a file of a model
was written there. The main drive remembers the last one it saw. If that ID is
missing from the volume's list, the volume does not continue what the main
drive knows. Clocks are never compared. When a person keeps the main drive's
records then, models that were deleted or renamed since the backup are listed
again under their old IDs, because their files are on the volume.

A volume that could not be read, for a reason that may pass, is read again every
ten minutes and when a person looks for drives.

A drive may return at another drive letter or mount point. Pumas knows it by a
name that it keeps: the filesystem UUID on Linux, the volume UUID on macOS, and
on Windows the volume GUID, which Windows assigns. It then looks for the folder
on that drive, checks the marker, points the links of the models on that volume
to the new place and records it. A volume registered by its path alone gets the
name the next time it is online there, or when a person adds its folder again
at another place. The marker always decides: a drive with the right name and the
wrong marker is not the volume. Windows gives a drive another GUID on another
computer and after it was installed again. When no connected drive has the
recorded GUID, the folder at the recorded path is therefore taken by its marker.

The main library may also be at another place. A copy of its drive has the same
identity, so a library on such a copy does not use the volumes while the original
is connected at its place. While the original is away, the two cannot be told
apart.

A filesystem can give the folder number of a deleted library to a new one. From
v0.10.1 on, the marker of each volume therefore also holds the ID of its library.
A library that has no record of a volume, and another ID than its marker names,
does not own it. A library that has the volume in its records keeps it, whatever
became of its own ID.

**Without the main drive.** Pumas can open one volume by itself (`pumas-rpc
--library-volume <folder>`, or **Open by itself** at a found drive). Its
`library/` is then the library, so an edit, an added model and a deletion commit
in the database that decides, each with a change ID. When the main drive is back
they are what this section describes.

- The drive is looked through first and refused as a whole, with the reason, when
  anything in its library is a link, a pipe or a device, another mount, a name
  that is no plain path, or a file that is read whole and is larger than its limit. A volume with
  only v0.9.0 weights, a network drive and a read-only drive are refused too.
- Pumas holds the lock of the volume's folder until it closes. Every other Pumas
  takes that lock, shared, while it writes there, so both never write at once.
- Paths in the records are kept relative to the volume. One that leads outside of
  the model's folder is left out.
- A deleted model leaves the library in one step, by a rename into `staging/`,
  before its records are removed. If that stops half way, the main library
  reports the model as gone and the files as removable.
- Unfinished work of the main library on that drive waits until it is closed.
- Downloads, S3 imports, moves and adding drives wait until the own library is
  open again, and say so. App links are recorded on this computer
  (`launcher-data/library-volumes/<volume id>/`).
- Network access and endpoint keys stay as they are on this computer, so a key
  that covers all local models then covers those of the drive.
- It lasts until the next start.

### 5. The same model on two volumes

A model is the same when its ID and the hashes of its weight files match.

- **Same ID, same files:** listed once, from the home the library already uses.
  The extra copy is reported with its size.
- **Same ID, different files:** the model already listed stays. The other is
  reported and can be added under another name.
- **Different ID, same files:** both stay listed, because links and routes use
  those IDs.
- **No hash recorded:** treated as different until Pumas has hashed the file.

Only a person removes a copy. Startup duplicate cleanup never compares or
removes copies across volumes.

### 6. Moves

ADR 0013's journal, copy and read-back stay. A move now carries the whole
folder and the records, and edits to the model are refused while it switches.

- **To a volume:** the verified folder is built in `staging/` and its records
  are committed. Renaming it into `library/` changes the home. The main drive's
  weight files are then replaced by links.
- **To the main drive:** the verified files replace the links. The records are
  read from the home once more, and the folder is renamed out of `library/`.
  Only then is it deleted. Until it is, the records of the model take no change,
  also none from background work, and the volumes report gives the reason.

If the drive is pulled around the rename, recovery looks at where the folder is
and continues from there. Until the drive returns, the model stays usable if the
main drive holds its weights.

Import receipts are bound to a physical folder
([ADR 0008](0008-retained-copied-publications.md)), so a move or migration
writes a new receipt for the new folder. If a model uses another model's files,
the move names those models, and a volume opened alone names what is missing.
A model whose files another model uses cannot leave its volume or be deleted
before that one.

### 7. Finding volumes

- **Where:** Pumas looks for `.pumas-volume/volume.json` at the top of each
  mounted local filesystem and in the folders directly inside it, and no
  deeper. For a library or volume in a deeper folder, a marker at the top of
  the drive holds its relative path, if that folder is writable. The path must
  stay on the same filesystem, with no `..` and no symlinks.
- **When:** at startup, on request, and when the mount list changes. Each drive
  is checked in the background with a time limit.
- **Skipped without being touched:** network filesystems and automount points.
- **What happens:** the drive is offered, never added. It appears in
  `list_library_volumes` as an additive `found` list, with a code and reason.
  `volumes.json` remembers a dismissed offer.
- **The marker at the top of the main drive** is written only if that folder is
  writable; Pumas never asks for more rights. It is never put over another
  library's marker, except one that points to a place on that drive where no
  library is any more. An additional volume of another library cannot be
  registered in the same folder; a folder inside it works. Every Pumas on the
  computer locks the marker's folder from reading a marker to placing the new
  one. On Windows that, and opening a volume or asking whether it can be opened,
  leaves an empty `volume.lock` beside the marker.

### 8. A drive from someone else

A found drive is untrusted and only read until the person adds it.

- **Database.** Nothing is written to the drive. The database is opened in place
  as immutable, or from a private copy if a journal is present. SQLite parses the
  whole schema and reads statistics tables before the first query, so Pumas first
  reads the schema itself from the file's pages, within limits, and refuses any
  table, trigger or view that is not in its own schema. SQLite then checks and
  reads only the `models` table and its indexes. No SQL kept in the file runs: not
  a generated column, a column check or an index expression, because SQLite
  cannot stop within a function that uses up memory or time. Search is rebuilt
  locally. A journal that names another file is refused, because
  SQLite would open, and could delete, that file on this computer.
- **Records.** Model IDs must be plain relative paths, and stored absolute paths
  are ignored. Markers, JSON, and the number of models, files and marked folders
  taken from one drive have limits. A file name in a record that leads out of
  the model's folder names no file. Before a small file is
  copied, Pumas checks that the drive has room for it and for its database. One bad model is left out with
  a reason; the rest still open.
- **Files.** Symlinks are not followed, and cards use the same sanitised view as
  any other. Model code runs only under the existing rules, after the drive has
  been added.
- **Never loaded from a drive:** plugins, runtimes, settings or secrets. Opening
  a volume alone selects its `library/` folder as the library root, and this
  computer's own launcher folder stays in use.
- **Adding it** looks through the whole drive first, as for opening it alone, and
  copies validated values into a database this Pumas created. If the marker names
  another library, ADR 0013's ownership rules apply: refused while that library
  is reachable and uses it, and after a person confirms when it cannot be checked.
  A volume with files that only its own library can name (v0.9.0) is refused.

### 9. Automatic migration from v0.9.0

Pumas migrates each registered v0.9.0 volume the first time it sees it online,
in the background, one model at a time, with progress in the volumes report.
Startup and other models never wait. An absent volume is migrated when it
returns. Unfinished v0.9.0 moves are recovered first.

Before the first change, Pumas writes a compact backup of the main database and
raises the index schema version from 1 to 2. Releases 0.8.0 to 0.9.0 then refuse
the library before writing to it and say to use the newer release. The backup is
for recovering records, and a later one never replaces it. It is not a way back
to v0.9.0. Releases 0.7.0 and earlier do not check the version, and do not
understand ADR 0013's links either.

For each model, with a journal entry before each step:

1. Check that every weight file is there with the size in its manifest. No full
   hash is needed: the files were hashed when they were placed, and a rename
   does not change them. They are hashed later in the background, and a mismatch
   is only reported.
2. Copy the small files from the main drive into the payload folder, beside the
   weights, read them back and compare hashes.
3. Commit the records to the volume's database and read them back.
4. Rename the payload folder to `library/<model_id>`. This one rename changes
   the home.
5. Re-point the main drive's links.

No weight file is copied, rewritten or deleted. After an interruption, recovery
looks at where the folder is: under `payloads/` it starts that model again, and
under `library/` it finishes step 5. Edits to the model are refused from step 3 to
step 5. Between steps 4 and 5 its links do not resolve: Pumas holds back new loads
for that moment, but another program opening the file then would have to try
again. A model that is already loaded is not affected.

When a model cannot be migrated, it keeps working as it does today, the volumes
report gives the reason, and Pumas tries again when the cause may have changed:

- no space for the small files, the database or the backup;
- the volume is read-only, or a program holds the files open (Windows);
- a weight file is missing or has another size;
- two model folders have links into one payload, also a folder the library does
  not list, or the target folder already exists;
- **the filesystem does not journal folder renames** (FAT, exFAT, or one Pumas
  does not recognise). Pulling such a drive during a rename can lose the whole
  folder entry. Moving the model to the main drive and back copies and verifies
  it, and leaves it in the new layout.

For the owner's library this is 11 folder renames and about 74 MB of copies.

### 10. Downloads to a volume

A download can go straight to a volume, chosen where it starts. It uses the one
download pipeline and its recovery. Only its folder is another one:
`.pumas-volume/payloads/<id>/` on the volume. The queue, the parts list and the
resume state stay on this computer.

Before anything is downloaded, Pumas checks what it checks before a move: the
volume is connected and takes changes, it has the space for all files, beside what
other unfinished downloads to it still write, it can hold the largest, and it accepts the names and links. A model that is already in
the library, on any drive, or that is being downloaded or moved, is refused with
the reason. Until the files are complete, the library does not list the model,
and other work on the library does not wait.

When every file is verified, the model gets its home with the steps of §9:

1. The main drive gets the small files and links to the weights, in a folder
   that appears whole.
2. The ordinary import writes the records.
3. The records go to the volume's database, and the folder is renamed to
   `library/<model_id>`.
4. The folder is synced and looked at again. Only then does the download end, and
   its resume state with it.

Each step can be repeated, so a download that stopped at any of them goes on from
there. The import is not repeated: what a person wrote about the model since
stays. While these steps run, the download cannot be cancelled.

**The drive is pulled out.** The download is paused and says that it waits for
its drive. When the drive is back, at whatever place, it goes on by itself from
the bytes it has. After a restart of Pumas a person resumes it, like every
download, unless only the steps above were left. The volume stays registered while
a download to it is unfinished.

**Another Pumas uses the drive.** A download that runs holds the lock of the
volume, shared, until its model has its home, so no other Pumas can open the
drive by itself or take it over; the refusal there names the download. One that is
paused or waits holds nothing. While the drive is open by itself elsewhere, a new
download is refused before anything is fetched, and one that is resumed waits with
the reason, writes nothing, and goes on by itself when the drive is free.
An unfinished download is not in the volume's records. Whoever opens the drive by
itself or adds it does not take its folder for a model. A library that added the
drive reports the folder as files it does not know, and says that they may be an
unfinished download, which only costs downloading again. While the files
are complete and the model does not have its home yet, the volume cannot be added
to another library: only its own library can name those files. In the short time
between the records and the rename it cannot be opened by itself either.

**Cancelling.** The files that the download brought are removed from the volume,
after reading them: only a file that is proven to be the published one goes, and
a changed or added one stays. If the model was not in the library yet, its links
go too. If it was, also under another ID, it stays there with its files. Without its drive a download can be cancelled
as well; what is on the drive stays there, and the volumes report names it.

**FAT and exFAT.** §9 leaves models on such drives where they are, because the
rename can lose a folder that may be the only copy. A model that was just
downloaded can be fetched again, so it is renamed, if the folder holds nothing but
the files that the download verified, unchanged since. With any other file it
stays under `payloads/`, and works from there. If the folder is gone afterwards,
the model leaves the library, the download says what happened and where the
details of the model were saved, and resuming it fetches the files again. The
folder counts as lost only when the volume takes a write and has the records of
the model, which it gets just before the rename. Otherwise it may be an older copy
of the drive, or somebody moved the folder: the model stays listed, and the
download says so.

## The 13 questions

| # | Answer | Why |
| --- | --- | --- |
| 1. Database split | The home's database decides; the main drive's copy is rebuilt from it (§2) | A volume opened alone must not depend on another drive |
| 2. What moves | The whole folder. The main drive keeps small copies and links at the same path (§1) | IDs and callers stay the same, and absent models stay listed |
| 3. Same model twice | Match by ID and file hashes, list once, never delete automatically (§5) | An ID alone can hide different files |
| 4. Review edits and history | In the home's database, copied to the main drive (§2) | They cannot be rebuilt from the files |
| 5. Marker | `volume.json` with optional new fields. The set ID is the main library's existing ID | No new kind of identity |
| 6. Discovery | Top of each drive and one level down, at startup and on mount changes. Offered, not added; removable drives included (§7) | Cheap, and nothing joins by surprise |
| 7. Read-only volumes | Browse and run; changes are refused (§3) | Same rule as an absent volume |
| 8. Network filesystems | Skipped | ADR 0013's reasons hold, and even a check can hang |
| 9. Migration | Automatic, forward only, resumable (§9) | Owner decision |
| 10. Cost of consistency | Two synced commits per edit, with no new journal | Edits are rare and small, and the home always decides |
| 11. Windows and macOS identity | Volume GUID and volume UUID. Older path-based registrations are upgraded when next seen online with the right marker | A new drive letter should not look like a missing drive |
| 12. Downloads | A chosen volume, in the last phase (§10). Resume state stays on this computer, and a missing drive pauses the download | The main drive may lack the space |
| 13. Untrusted volumes | Read-only and validated until added (§8) | A drive can carry a hostile database or files |

`.pumas-library-id.json` must not gain fields, because released versions reject
unknown ones. New facts go in `volume.json` or a database.

## Phases

Each phase ships on its own. Interruption tests use a killed process and a real
unmount at every step.

| Phase | What a person gets | Done when |
| --- | --- | --- |
| 1. Find and look | Pumas marks the top of the main drive and finds unknown drives. A library opens read-only. A v0.9.0 volume lists its models, files and owning library from its manifests | A found drive's files, names and modification times are identical afterwards, with no `-wal` or `-shm`. Hostile fixtures (schema, trigger, path, symlink, oversized, damaged) are refused with a code. Network mounts are never touched |
| 2. Safe, small index ([#433](https://github.com/MrScripty/Pumas-Library/issues/433)) | Rebuilds keep every record. The database gives back empty space by itself | A test for each rebuild path keeps review edits, history and bindings, including with a model folder missing. Repeated scans without changes do not grow the database. A kill while shrinking leaves it valid |
| 3. Complete volumes | Automatic migration, whole-folder moves, records decided by the home, and no changes while a volume is away | An interruption at each step of a migration, move or edit loses no weight byte and no confirmed record. Each reason in §9 leaves the model working. The unplugged drive opens read-only on another machine with the same records and files. v0.9.0 refuses the library without writing. Each §4 case gets its answer |
| 4. Use a volume alone | A volume opened alone can be edited, and a found volume can be added to another library | Edits, additions and deletions made alone appear as §4 says when the main drive is back. Joining twice changes nothing the second time |
| 5. Everyday use | Downloads to a chosen volume. Stable identity on Windows and macOS. Forget this drive | A download resumes after its drive is pulled, and its files never touch the main drive first. A drive at a new letter or mount point is online without registering again. A drive that is gone for good leaves the list, nothing waits for it any more, and every file and record that is left on the main drive is kept |

Phase 1 changes no existing file. Phase 3 needs phase 2, because a rebuild must
not drop the rows of absent models. Phase 1 cannot use `PumasReadOnlyLibrary`
unchanged: it opens SQLite read-only but not as immutable, so it can leave
`-wal` and `-shm` files on the drive.

## Alternatives considered

- **Main drive decides, volumes hold copies.** Rejected. Edits made on a volume
  opened alone would have no authority.
- **No folder on the main drive for models elsewhere.** Rejected. Every caller
  would need a per-model location, and absent models would leave the list.
- **Records in a file in each model folder.** Rejected. It is a second store
  beside the index.
- **Edits while a volume is away, merged later.** Rejected by the owner. It needs
  conflict rules for every field.
- **Migration by copy or hard link.** Rejected. A copy needs free space for the
  weights, and hard links leave two names to clean up.

## Consequences

- There is no way back to v0.9.0 after migration. The weights are never at
  stake, but a serious v0.10.0 fault has to be fixed forward.
- While its volume is away, a model cannot be edited or deleted.
- An edit to a model on another volume costs two synced writes, and the small
  files of those models exist twice.
- An additional volume opened alone shows only its own models. The main drive
  opened alone lists all of them, with the others offline.
- Losing an additional volume loses its weights, not its records, until the
  drive is forgotten. A model on the main drive still has one copy of its
  records.
- [ADR 0003](0003-download-location-reconciliation.md) custody stays on the
  computer that made the download, and is not needed to open a volume.
