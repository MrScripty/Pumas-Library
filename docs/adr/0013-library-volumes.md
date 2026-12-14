# ADR 0013: Library volumes

Status: Accepted (2026-12-12). Feature for v0.9.0, additive to every existing API.
Vocabulary revised on 2026-12-13, before any release: a registered volume is
`additional`, and a model's files moved there are a *placed payload*.
Behaviour is unchanged.

Affected boundaries:

- `pumas-core`: `model_library::volumes` (new), `ModelLibrary` payload walkers,
  duplicate cleanup and deletion, the link registry's broken-link cleanup, the
  mapper's link fallback, and the Torch and ONNX model-root containment;
- `pumas-rpc`: the additive methods `list_library_volumes`,
  `register_library_volume`, `unregister_library_volume`,
  `move_model_to_volume` and `cancel_model_move`;
- the desktop contract, Electron allowlist and the calm GUI library view.

## Context

The owner's library lives on one ext4 volume, which is almost full. A second
drive is planned to give the library more room. The library must be able to
keep model files on either: a person (later, the backend) moves a model's
files to the other volume and back, and the model stays listed, searchable and
usable by apps and runtimes. To a person it is still one library; where a
model's files are is a storage setting. The other volume may be unmounted at
any time.

What exists today:

- **One root.** The library root is `<launcher root>/shared-resources/models`
  (`api/builder.rs`), canonicalized once. A model's directory is
  `library_root.join(model_id)` almost everywhere, and `get_model_id`
  canonicalizes and strips the root. The index stores that absolute path.
  There is no setting for further roots, locations or volumes.
- **Volume identity.** Persisted custody names a file's volume by its
  filesystem UUID on Linux (`download_recovery/volume_identity.rs`,
  abf2e5ca), because device numbers change across reboots on this machine.
- **Links into apps.** The mapper (`model_library/mapper.rs`) links each
  payload file into an app as a symlink to its library path. Only when the
  symlink fails does it try a hard link, and when that fails, for any reason,
  it silently copies the whole file. The link registry records each link's
  absolute library source.
- **Held mutation.** Deletion, reclassification and imports run under the
  library's mutation authority: an exclusive lock on the library root and
  no-follow directory handles. A model directory that is a symlink is refused
  by every held mutation, is not discovered by `model_dirs()`, and its index
  row is pruned on the next rebuild.
- **Walkers skip symlinks.** Every payload walker uses `walkdir` without
  following links and keeps `file_type().is_file()`: primary-file lookup,
  payload counting, package facts, classification and the mapper.
- **Reconciliation.** Rows are deleted when the model directory is missing.
  Duplicate cleanup deletes a duplicate whose payload count is zero or whose
  download looks incomplete. "Clean broken links" removes app links whose
  chain does not resolve.
- **No usage data.** Nothing records when a model was last used.

## Decision

### Vocabulary

- The **primary** volume (`kind: "primary"`, volume ID `"primary"`) holds the
  library root: every model's directory and records, and the library
  database. Reports label it "Main volume".
- An **additional** volume (`kind: "additional"`) is a registered folder on
  another filesystem that holds model files moved there.
- A **placed payload** is a model's weight files on an additional volume,
  reached through a symlink at each file's original path.

### 1. Placement: the model directory stays; payload files become symlinks

A model's directory, its `metadata.json` and every Pumas record in it stay on
the primary volume. Moving a model to an additional volume moves its payload
files only. Each moved file is replaced, at the same relative path, by a
symlink to its copy on that volume:

```text
<library_root>/<model_id>/model.safetensors
  -> <volume_root>/.pumas-volume/payloads/<payload_id>/model.safetensors
```

The ID, the index row, the receipt binding (which names the model directory,
not its files), the link registry and every app link stay the same. An app's
link points at the library path, which now resolves through one more link.
Runtimes that open library paths follow the chain.

A symlink in a model directory is a *placed payload* exactly when its target is
absolute, has no `.`/`..` components and runs through
`.pumas-volume/payloads/<payload_id>/`. The test is lexical, so it holds while
the volume is unmounted. Payload walkers count placed payloads as payload
files. Any other symlink keeps being skipped, as before. When a runtime needs a
containment root (Torch's `PUMAS_TORCH_MODEL_ROOTS`, the ONNX host's model
root), the payload directory of each online registered volume is added to the
library root. Unregistered targets stay outside.

An ONNX model resolves external data next to its resolved file, so every
visible file in a directory holding an ONNX weight moves with it, except
native libraries (`.so` and versioned `.so.N`, `.dll`, `.dylib`, `.pyd`).
Custom-op libraries are loaded as code, and an additional volume may be
mounted `noexec` (removable drives often are), so they stay on the primary
volume beside the model's descriptors. Weights are only ever read or mapped
for reading, which `noexec` allows. Pumas does not refuse a `noexec` volume.

On Windows the links are file symbolic links. Making one needs Developer Mode
or the symbolic-link privilege; see § 3 and § 4 for how that is proven before
anything is copied.

**Alternatives considered:**

- **Symlink the whole model directory.** Rejected. Discovery does not descend
  into it, `get_model_id` loses the ID, the next rebuild prunes the row and
  held mutations refuse it.
- **Record a location per model and resolve paths through it.** Rejected for
  now. Hundreds of call sites join `library_root` and `model_id`. Every
  consumer would change, and the change could never be complete.
- **Recall to the fast volume before each use (copy on use).** Rejected as the
  default. The primary volume is the one that is full, and a recall of tens
  of GB before a load is a hidden cost. A person can still move a model's
  files to the primary volume.
- **Hard links.** Not possible: hard links cannot cross filesystems.

### 2. Link mechanisms refuse across devices

The mapper still prefers symlinks, which work across volumes. When it falls
back to a hard link and that fails because source and target are on different
filesystems (`EXDEV`), it refuses that link with a reason. It no longer copies
the whole file without saying so. Other failures keep the existing copy
fallback.

A model whose payload files have more than one hard link is not moved. The
refusal (`hard_links`) names the files. Replacing such a file with a symlink
would leave the bytes on the primary volume, held by the other link.

### 3. Volumes are registered, then discovered by filesystem UUID

There are no hard-coded paths. A person registers a directory with
`register_library_volume {path, label}`. The backend:

- refuses the directory with a reason when it:
  - is not an absolute path;
  - does not exist or is not a directory;
  - is on the primary volume's filesystem (the same device number, or on Linux
    a mount of the same source device, which catches btrfs subvolumes and bind
    mounts);
  - is inside the library;
  - is already registered;
  - is not writable: mounted read-only, or a test write into it fails
    (`not_writable`, or by cause `insufficient_space` when it is full);
  - is reached over a network (`network_filesystem`; see below);
  - cannot be the target of a symbolic link made on the library's drive
    (`symlinks_unavailable`). A real link into the folder is made in the
    library's state directory, read back and removed. A library on a drive
    without symbolic links (FAT or exFAT, where Linux answers `EPERM`) gets
    this code, not `not_writable`, which is kept for a directory Pumas may
    not write (`EACCES`). On Windows without Developer Mode the reason says
    to turn it on;
  - holds the marker of a volume this library has no record of. The reason
    says that the folder's `.pumas-volume` holds another library's model
    weights, so nobody deletes it to make the refusal go away;
- writes the marker `.pumas-volume/volume.json` into the directory: the
  volume ID and the owning library, recorded as its root directory's identity
  (filesystem UUID identity and inode) and, for reasons, its path;
- records the registration in `<library_root>/.pumas-volumes/volumes.json`
  (kept with a backup): volume ID, label, root path, filesystem UUID and
  stable volume identity, and the root's path relative to its mount point.

Registering a folder whose marker names this library, or a volume this library
knows (in the registry or in its payload records), **adopts** it under its own
volume ID instead of refusing. That recovers a lost registry, and a library
restored from a backup or moved to another drive: the links and payload records
stay valid. Adoption skips the checks for placing new files (local, links,
the probe write): the volume already holds model files, which must be able to
move home, and each move to it is checked on its own. Adoption still rewrites
the marker, so a volume that is read-only cannot be adopted until it is
writable again. Taking a volume from the library the marker names is decided by
evidence about that library, never assumed:

- it exists at its recorded directory and still registers the volume: refused
  (`marker_conflict`), always. A copy of a library can never take over, and
  then remove, the files the original links to;
- it provably no longer uses the volume (its directory is this library's, or
  it neither registers the volume nor records models placed on it):
  adopted;
- it cannot be checked (its drive is away, another directory stands at its
  path, its registry is lost but its payload records still name the volume,
  its records cannot be read): refused with `owner_unconfirmed` and the
  reason. Registering again with `take_over` adopts it; the GUI offers that
  only after this refusal, saying the other library must be gone.

A library reached at a new path (a drive remounted elsewhere) is still the
same directory and keeps its volumes without any step; reports update the
path recorded in the marker. A marker is never rewritten to drop a recorded
identity, and a marker with no owner is claimed only by registering again.

A registered volume is **online** when its root exists, its stable identity
(filesystem UUID) matches the registration, and the marker names the same
volume ID. Otherwise it is **offline**, with a code and a reason:

- `root_missing`
- `different_filesystem`: the mount-point directory is there, but the volume
  is not mounted on it, so it would have written to the root filesystem;
- `marker_missing`
- `marker_mismatch`
- `unreadable`
- `library_mismatch`: the marker names another library. That is a copy of
  this library, or the library this one replaced. Only one library owns a
  volume, so a copied library never removes payloads the original uses.
  Registering the folder again in a library that replaced the owner adopts it
  there.

When the root path is gone but `/proc/self/mountinfo` shows a mount whose
filesystem UUID matches, the volume is found at its new path. The placed
payload links of that volume are re-pointed there, one atomic link
replacement at a time. The new root is recorded only once every link follows
it; a link that cannot be re-pointed is retried on the next pass.

Unregistering refuses while any model has payload on the volume, or a move to
or from it runs. Registry changes are serialised. Unregistering an offline
volume gives up the cleanup that waited for it; its leftover files stay on
that drive.

### 4. Moves are journaled: copy, verify, switch, remove

`move_model_to_volume {model_id, volume_id}` (`"primary"` moves a model's
files to the primary volume) starts a background move and returns its status.
Before anything is copied (only a hidden probe file and probe link are
written, then removed) it refuses, with a code and reason, when:

- the model is missing, an external reference, an unfinished import, has
  incomplete download state, or has no payload;
- payload files have extra hard links;
- the payload is split across volumes, or already on the target;
- the target volume is offline;
- the target does not take writes now: remounted read-only, or a small test
  file cannot be written and synced (`not_writable`, or by cause
  `insufficient_space` when it is full and `file_too_large_for_volume`), or
  it is reached over a network (`network_filesystem`);
- a symbolic link into the target cannot be made in the model's directory
  (`symlinks_unavailable`), proven with a real link that is then removed;
- the target has less free space than the bytes to copy (both numbers are in
  the reason; there is no fixed margin);
- a file is larger than the target's filesystem can hold
  (`file_too_large_for_volume`, naming each file): FAT12/16/32 cap files at
  4 GiB less one byte. The limit comes from the filesystem the target is on
  (Linux `statfs` type, macOS `f_fstypename`, Windows
  `GetVolumeInformationW`), not from a list of allowed filesystems;
- another move holds the model.

Moves back to the primary volume check the primary volume the same way (it
takes writes, and can hold each file). Should a write still fail during the
copy, the move fails with the same codes (`not_writable`,
`insufficient_space`, `file_too_large_for_volume`), or `volume_offline` when
the volume went away; only other errors are `copy_failed`. The model is not
changed either way. On Windows a file another program holds open without
delete sharing (a runtime that loaded the model) cannot be renamed over, so
when the move is planned and again just before the switch each original is
opened for deletion; if one is held,
the move fails with `file_in_use`, naming it, and the model stays whole; a
file with the read-only attribute is refused the same way (`not_movable`),
and losing the symbolic-link privilege on the switch's first file is
`symlinks_unavailable` (on a later file the move is interrupted with that
hint, and recovery finishes it). A
file only mapped (its handle closed, as llama.cpp keeps loaded weights)
passes that check, but cannot be renamed over either: when the first file
fails, nothing is switched and the move fails the same way. A later file
failing leaves the move interrupted with that reason, and recovery finishes
it once the program lets the file go.

**Network filesystems are refused.** NFS, SMB/CIFS, AFS, Ceph, Coda, NCP,
Lustre, remote FUSE mounts (sshfs, s3fs and the like, or a `host:/path`
source), macOS network clients (`nfs`, `smbfs`, `afpfs`, `webdav`, `cifs`,
`ftp` without `MNT_LOCAL`), and Windows remote drives are refused at registration and as a move's
target; a model on such a volume can always be moved back. The design relies
on things a network mount does not give:

- an absent volume must fail fast. Placement listing, payload walkers and the
  polled `list_library_volumes` stat placed links; a hard-mounted share whose
  server is gone blocks those calls without a timeout, freezing the library
  instead of reporting the volume offline;
- runtimes map weights into memory; a server that drops during inference
  faults the process (`SIGBUS`) instead of failing a read;
- the verified copy relies on `fsync` and read-back reaching the medium; on a
  share these reach the server, whose export may acknowledge writes it has
  not stored (`async`), and the read-back after dropping the page cache can be
  served from the server's cache;
- a rename retried after a lost reply can fail although it succeeded (NFS
  non-idempotent operations), which the switch would report as a failure;
- a share has no filesystem UUID, so identity rests on the marker alone.

Allowing shares with a warning would leave every one of these to surface as a
hang or a crash later, so Pumas refuses them with the reason instead. What is
not recognised as remote is treated as local, never refused on a guess: 9P
(how WSL2 mounts the Windows drives and VMs share host folders), local FUSE
pools such as mergerfs, rclone mounts (their source names a remote the user
configured, not a host, and they also serve local storage such as crypt or
union remotes, so they are never refused on the source's shape), and macFUSE
disks without `MNT_LOCAL`. gvfs (GNOME Files) and kio-fuse (KDE) mount each
share in a folder named after its backend, so a share opened there over SMB,
SFTP, FTP, WebDAV, AFP, NFS or a cloud drive is refused, while an MTP phone
or a camera is local.

A model's files move between the primary volume and one additional volume.
A model on one additional volume is moved to another through the primary
volume (`split_placement` names the step).

A move journal `<library_root>/.pumas-volumes/moves/<move_id>.json` is written
(atomically, fsynced) before each phase:

1. **Copying.** Each payload file is copied to a staging directory on the
   target volume: `<volume>/.pumas-volume/staging/<move_id>/` when moving to
   an additional volume, `<library_root>/.pumas-volumes/staging/<move_id>/`
   when moving to the primary volume. The volume's staging directory is
   created only after the volume is proven online again (identity and marker),
   and the copy never creates a directory above it. So a drive unmounted
   during the move makes the copy fail rather than write onto the mount
   point's filesystem. While a file is read, its SHA-256 is taken. Each copy
   is fsynced, its cached pages are dropped (Linux, `POSIX_FADV_DONTNEED`),
   and it is read back from the drive and hashed. A mismatch fails the move.
   Moving to the primary volume also compares against the manifest written
   when the payload was placed, so damage on the additional volume is
   detected rather than copied home. The source's size, modification time and
   identity (device, inode and change time, which tools that preserve
   modification times cannot forge) must be the same before and after.
2. **Verified.** A payload manifest is written. It records the volume, and for
   each file its relative path, size and SHA-256, at
   `<library_root>/.pumas-volumes/payloads/<payload_id>.json`, on the primary
   volume, so it is readable while the additional volume is offline. A copy of
   it is kept inside the payload directory as `.pumas-payload.json`, so an
   additional volume can be mapped back to its models without the primary
   volume. When moving to an additional volume, the staging directory is then
   renamed to `.pumas-volume/payloads/<payload_id>/`.
3. **Switching.** This runs under the library's held mutation lock: the same
   exclusion as deletion and reclassification, with no long-lived claim. The
   model directory must still be the one the move started from, and each
   original unchanged (size, modification time, identity, one link). When
   moving to an additional volume, the volume must still be the registered
   one, online at the planned root, and every verified copy a complete regular
   file on it. When moving to the primary volume, every staged copy must still
   be complete. While the switch waits for the lock, the move reports why.
   Then each payload file is swapped in one `rename`:
   - to an additional volume: a new symlink is renamed over the original file,
     which also removes the source;
   - to the primary volume: the staged file is renamed over the symlink.

   Every path resolves to complete, verified bytes at every moment.
4. **Cleaning.** When moving to the primary volume, the placed payload
   directory and its manifest are removed, but only when no link anywhere in
   the library points into that payload. Two model directories can share one
   payload (a model directory copied with its links), and its bytes are kept
   while either uses them. The journal is removed last.

The copy holds no library lock, so downloads and other models are not
blocked. A delete or reclassification of the same model during the copy makes
the switch refuse (`changed_during_move`), and the staging is discarded.

**Recovery on start** (and whenever a volume comes back):

- **Copying or Verified.** The source has not been touched. Staging is
  discarded, and so is a published but unswitched placed payload.
- **Switching.** The copy is complete and verified, so the move rolls
  forward:
  - a remaining original file is replaced only if its size still matches the
    manifest;
  - a remaining staged file is renamed in.
- **Cleaning.** The placed payload is removed.

Only a journal stopped while **switching** holds its model: the model is part
switched until recovery finishes. It is reported as an `interrupted` move, and
moves and deletes of that model are refused until then. Every other journal
records cleanup of bytes no model uses. That cleanup waits for its volume
without holding anything, and the report lists it as `cleanup_pending`. A
step that needs an offline volume waits, and recovery retries when the volume
is online. A report runs recovery only when a step could run now, so polling
during a long copy does not contend for the library lock. A journal whose
recovery failed is retried by reports after a pause. No partially written file is ever reachable through a model
path: staging is private, and links are made only to a published, verified
payload.

### 5. An absent volume is offline, never deleted

With an additional volume unmounted, the placed links dangle. Then:

- **Listing and search.** The model directory and metadata are on the primary
  volume, so the model stays listed and searchable. `list_library_volumes`
  reports the volume offline, with its reason, and the model's placement as
  `offline`.
- **Reconciliation.** It never treats a dangling placed link as missing:
  - expected-file checks count a placed payload as present;
  - duplicate cleanup never removes a model that holds placed payloads;
  - row deletion keys on the model directory, which stays.
- **Broken links.** "Clean broken links" leaves app links whose chain ends in a
  placed payload; it reports them instead of removing them.
- **Deletion.** Deleting a model with a placed payload removes that payload
  after the model directory, through a journal entry. When the volume is
  offline, the model is deleted now and its payload is removed when the
  volume is connected again (`cleanup_pending`), so a drive that died never
  makes models undeletable.
- **Relocation.** Reclassification and migration leave a model in place
  while a move holds it or its placed files are offline (no evidence to
  classify by).
- **Orphan adoption** and interrupted-download discovery skip hidden
  directories, so volume staging is never adopted as a model.
- **Package facts.** Package facts read while the volume is offline may come
  back degraded (files unreadable). They refresh when the volume returns,
  because the fingerprint changes.

### 6. RPC and GUI

All methods are new, typed, Full-profile methods. Refusals are in-band:
`{outcome: "refused", code, reason}`. Callers decide from `code`, never from
the wording. `list_library_volumes` returns:

- the volumes, primary included, with kind, state, free and total space, and
  model count. An offline volume carries `offline_code` and `offline_reason`,
  and `offline_category`: `not_connected` (the drive is not there: root
  missing, another filesystem at the mount point, or no marker) or `unusable`
  (it is there but cannot be used: another volume's marker, unreadable, or
  another library's). The GUI words its headline from the category;
- each model placement that is not wholly on the primary volume;
- current and recent moves, with phase and bytes done;
- `issues` for a person to act on, each with a code and a reason:
  - `cleanup_pending`;
  - `unreadable_journal` (kept and never acted on);
  - `unreferenced_payload` and `unreferenced_staging`: bytes on an online
    volume that no model or move accounts for. They are reported with their
    path and size and never removed automatically.

Move progress is read by polling `list_library_volumes` while a move is active,
as conversions do. The model-library update stream refreshes the list when a
switch re-projects the model.

The calm GUI presents one library; volumes are a storage setting:

- model rows do not show which volume a model is on. A row is marked only
  when its storage needs attention: "Offline" when its volume is not
  connected (with the backend's reason), a move in progress (with progress),
  or a move that stopped part way;
- a model's details show "Stored on <volume>" and a "Move to <volume>" action
  for each other online volume, with a progress bar and the refusal reason
  (a move between two additional volumes is refused with `split_placement`,
  which names the primary volume as the first step). No move is offered while
  a move runs or is stopped part way. A model whose volume is unplugged reads
  "Offline: <volume> isn't connected";
- **Library volumes** under Library maintenance registers and removes
  volumes and shows each one's free space and online state. The primary
  volume is described as holding the library's records.

The backend owns every decision. The GUI only projects the backend's state and
codes.

### 7. Choosing models to move

No usage data exists (`last_used` fields are never written), so the backend
cannot suggest which models to move yet. Moves are manual. Suggesting
candidates needs usage recording first: when a runtime loads a model or an app
link is resolved. That is left as a follow-up for the owner to decide.

## Consequences

- A model whose files are on an additional volume keeps its ID, row, links and
  runtime routes. Apps and runtimes reach it through one symlink.
- Moving a model whose payload has hard links needs those links removed
  first.
- A model is usable only while its volume is mounted. The offline state says
  so, with the volume's reason.
- Payload walkers have one rule for placed payloads, and runtime containment
  admits registered volumes, so an unregistered symlink is still refused.
- Moves cost one full copy and two full reads of the payload, which is the
  price of verifying before the source is removed.
- What a volume's filesystem cannot do is found before anything is copied:
  symbolic links (a real probe link), writes (a probe file), the largest file
  (FAT), and network storage. Each is a refusal with a code and reason. The
  links, writes and network checks run at registration and again at the
  start of each move to that volume (a move home checks writes and file
  sizes on the primary volume), because a drive can be remounted read-only or fill up after
  it is registered; the largest-file check runs at each move's start, when
  the files are known.
- Network filesystems cannot be library volumes. A share that should hold
  models has to be mounted where Pumas can treat it as local storage, which
  is outside Pumas.
- Native libraries next to an ONNX model stay on the primary volume, so a
  `noexec` volume never stops a runtime loading them.
- Platforms: Linux, Windows and macOS are each tested per change (the native
  qualification job runs the volume tests on Windows and macOS: filesystem
  facts, the link probe, a model moved to a volume and back through real
  symbolic links, and every refusal). On Windows, volumes need Developer Mode
  or the symbolic-link privilege, refused up front with that reason, and
  hard links are counted through the file's own information. A disk mounted
  into a folder is its own volume (volume roots are compared, not drive
  letters). On Windows and macOS, volume identity falls back to the path
  (with the marker), so a drive mounted at another path reads as offline
  until it is registered again from there. Windows has no file identity
  either: an unchanged source is proven by size and modification time, and
  the crash-recovery tests run on Linux and macOS only. Network detection on Linux uses the filesystem type, and for FUSE
  the mount's source and subtype; a FUSE filesystem not recognised as remote
  is treated as local.
