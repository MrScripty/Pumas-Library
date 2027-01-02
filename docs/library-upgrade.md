# Opening an older library

## Library drives of 0.9.0

Pumas 0.9.0 kept only the weight files of a model on an additional library
volume. Newer versions keep the whole model there, with its details. Models
that 0.9.0 moved are completed by themselves the first time the drive is
connected: in the background, one model at a time, without copying or changing
a weight file. **Library maintenance → Library volumes** shows how far it is,
and why a model has to wait. You can go on using the models.

Before the first change Pumas saves a copy of the library's database as
`shared-resources/models/.pumas-volumes/models-before-0.10.0.db`. After it,
versions 0.8.0 to 0.9.0 refuse the library, without changing it, and ask for the
newer version. There is no way back to them. Versions 0.7.0 and older do not
check this; do not open the library with them.

Pumas does not complete models on a drive formatted with FAT or exFAT, or with a
filesystem it does not recognise, because pulling out such a drive at the wrong
moment can lose a folder. Those models work as before, but their details cannot
be changed while the drive is away. Moving one to the main volume and back
completes it. A model that you download to such a drive is complete at once,
because it can be downloaded again if the drive loses it.

On Windows and macOS, 0.9.0 knew an additional drive only by its drive letter
or mount point. Newer versions know the drive itself, so it may come back at
another one. They learn that the first time they see the drive at its old
place. A drive that is already somewhere else then has to be registered once
more, or connected at its old place once. The same holds on Windows for a drive
that has another letter after Windows was installed again, or on another
computer.

## Use a library drive on another computer

Connect the drive and open **Library maintenance → Library volumes**. Under
**Found drives** there are two ways to use it:

- **Open by itself** restarts Pumas with only that drive. You can run, edit, add
  and delete its models. When the drive is back at its own library, that library
  shows the changes. A model you deleted is reported there as gone, until you
  remove its entry. Downloads, S3 imports and moves are off meanwhile. If
  other programs may use your models over the network, they can reach those of
  the drive now. **Open my library**, or the next start of Pumas, goes back.
- **Add to this library** makes it a drive of the library that is open. A drive
  belongs to one library at a time: where it came from, its models are listed but
  unavailable, until you add it there again.

A download to the drive that is running has to be paused first. An unfinished one
stays on the drive, and its own library goes on with it when the drive is free.

Neither works for a drive that only holds weight files from version 0.9.0. Open
its library once with this version while the drive is connected. A drive with
links, pipes or other mounts inside its library is refused, and nothing on it is
changed.

## The download database

If the desktop app shows **Library upgrade required**, the selected library's
download database needs an explicit offline upgrade. Opening or selecting a
library never performs this upgrade automatically. The app stays open so you
can explicitly upgrade its metadata, select another library, or close it.

If it shows **Library could not start**, first close other apps using that
library and reopen Pumas Library. The recovery screen shows the reason the
backend reported, and the app's main log retains the startup failure; an
unavailable backend never becomes an empty or ready library.

## Upgrade from the desktop

1. Choose **Upgrade Library** on the recovery screen. The confirmation explains
   that only `launcher-data/downloads.json` is backed up and upgraded. Model
   weights and folders are not copied, hashed, scanned or rewritten by migration.
2. Close every other app, backend process and tool reading or writing this
   library. Confirm they are stopped and acknowledge that older app versions
   cannot use the upgraded metadata; there is no automatic downgrade.
3. Choose **Upgrade Metadata and Open Library**. Pumas saves a private exact
   metadata backup next to `downloads.json`, performs the canonical conversion,
   and opens the selected library after the backend is healthy. Opening the
   library afterward follows its ordinary startup behavior.

Cancelling confirmation makes no changes. Closing during the operation waits for
its owned migration/open attempt to settle. A failed or uncertain attempt is not
silently repeated; any metadata backup is retained and the screen explains how
to reopen. Library selection cannot change the target during an upgrade.
Environment/argument-selected libraries can upgrade their current root while
retaining their explicit selection authority.

A successful desktop upgrade opens the library in the same window; restarting
the app is not part of that success path. If the backend cannot start afterward,
the screen distinguishes successful metadata conversion from failed opening.
Check the recorded startup error before retrying. Retained downloads whose
destination folders are absent remain in their prior paused/error state;
startup does not recreate those folders or attempt to finalize nonexistent
outputs. Their download records and queue custody remain available for an
explicit user action.

## Upgrade from the terminal on Linux

1. Close Pumas Library and every other reader/writer using this library,
   including older backend processes, developer instances and library consumers.
   They must remain stopped throughout the upgrade. Current-owner exclusion
   cannot prove that historical processes have stopped.
2. Decide to move this library to the new application version. Schema 7 does
   **not** support automatic downgrade or old-binary rollback. Do not reopen
   this upgraded library in older apps. The upgrade backs up only download
   metadata; it never duplicates the model library.
3. Run the installed backend's explicit upgrade command, replacing the quoted
   example root with the library root you selected:

   ```bash
   "/opt/Pumas Library/resources/pumas-rpc" \
     --migrate-download-store-offline \
     --launcher-root "/path/to/your/library" \
     --confirm-old-writers-stopped
   ```

   This command starts no server. It refuses a cooperating current owner,
   saves an exact private backup as
   `launcher-data/downloads.pre-schema7-<id>.json`, syncs that backup before
   migration, then invokes the canonical v4/v5/schema-6 converter. It preserves
   download and acquisition facts without fabricating historical completion
   receipts. It does not rewrite your model files.
4. Check that the command reports an upgrade to schema 7 and identifies the
   backup. Reopen the new Pumas Library app with the same selected root.

An older failed startup may already have left a `claiming` entry in the instance
registry. The new schema preflight prevents creating that entry on a refused
legacy store, but the database upgrade does not retire an existing claim. If the
upgraded library still reports an owner after every app has closed, preserve the
main log and registry for ownership recovery; do not delete the registry or infer
safe reclamation from a dead PID alone.

On failure, keep the original database and any backup. Do not delete
`downloads.json`, repeatedly reset the library, or automatically restore an
old-schema backup: a publication failure can leave the new schema visible.
Resolve the reported failure before retrying. Already-current stores,
unsupported/corrupt documents and platforms without a qualified physical store
lease are refused without an automatic conversion.

The migration and historical-writer obligations are owned by the
[artifact acquisition contract](contracts/artifact-acquisition.md#9-persistence-and-consumer-finalization).

## Recover a failed download whose files moved

Open the library and find **Failed download recovery**. This section uses the
saved download identity, including failures that no longer join a catalog row.
Choose **Inspect existing files** for the failed download. Inspection changes nothing.

If all selected files are found, review the exact model ID, current directory,
file count and size. If several artifacts match, explicitly select the one you
want. Choose **Keep existing files and resolve failure** to retain those files
and settle the obsolete attempt. The library and download list refresh in the
same window; no restart or offline upgrade is needed for a schema-7 library.

The first confirmation upgrades the HF partition to format 6. Older applications
opening this library directly will refuse it until their Pumas dependency is
updated. The dialog warns before confirmation. Cancel leaves the format unchanged.
Applications connecting to an upgraded RPC server have a separate wire contract;
see the [retained download reconciliation contract](contracts/download-location-reconciliation.md).

Local acceptance preserves the original Error and releases its exact persisted
and live download claim. It does not assert historical upstream provenance,
produce a successful HF receipt, or promise that the model can run. It does not
read/hash, copy, move, delete or back up model files. SQLite is a catalog of the
current local artifact and receives no repair transaction from this action.

Missing files or selected partials stay retained. Busy work must finish before
inspection can proceed; use **Inspect again**. A changed observation requires a
fresh inspection. If confirmation's response is lost or publication is uncertain,
use **Retry confirmation** with the same operation. Do not manually edit the
history or substitute another weight based on its display name or quantization.

This action covers legacy Error attempts with an absent original destination,
explicit selected-file evidence and no immutable revision. Modern acquisition,
intent/deletion custody and quarantined history retain their existing owners.
The separately supported pre-schema-7 metadata upgrade remains a different flow.
Downgrading a binary does not downgrade the HF partition; use a compatible reader.

## Startup diagnostic boundary

Every fatal RPC startup failure writes one newline-delimited stdout frame
`PUMAS_STARTUP_FAILURE={"version":1,"reason":...}` before exiting nonzero.
The typed `acquisition.migration_required` failure uses reason
`migration-required` and opens the upgrade flow above; every other failure uses
`backend-unavailable` with a bounded `detail` (home directory shown as `~`),
which the recovery screen displays. The Electron bridge reads bounded complete
lines across chunks and waits for stdio closure before consuming a failed-start
diagnostic. Readers ignore unknown fields; unknown reasons and malformed frames
become `backend-unavailable`.

Download state that is current but unreadable by this version (for example,
fields written by a newer Pumas) is not a migration case. The backend starts
with the library, models and inference available, disables downloads without
rewriting that state, and reports the reason in a status banner. Open the
library with the newer version, or upgrade this one.

Ordinary HF-enabled owners check an existing download store while holding the
physical library lease, before claiming the registry or starting background work.
An unsupported schema therefore leaves no new instance claim behind: reopening
continues to show the upgrade message. Constructors using a reserved authority,
and failures after startup effects begin, retain their existing custody rules.

The desktop root state remains `initializing` until backend readiness. Failed
starts publish `recovery-required` through main, the validated preload and the
renderer; they never retry as runtime crashes. Recovery allows library selection
for saved/default roots and preserves environment/argument authority for explicit
roots. The release smoke path still fails for either recovery state. Post-readiness
runtime restart and shutdown-failure receipts retain their existing meaning.
