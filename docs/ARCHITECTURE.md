# Architecture

## System Shape

Pumas separates durable model-library behavior from desktop presentation and
optional inference runtimes.

The Rust crate is independently embeddable and the RPC binary independently
executable. Neither requires the GUI or its JavaScript dependencies. The
launcher selects the optional GUI with `PUMAS_GUI`; inference-plugin selection
is independent. The GUI adapts backend operations and owns native dialogs and
window controls, rather than defining the backend's available functionality.

```text
React renderer
  -> sandboxed Electron preload/main boundary
    -> local HTTP/JSON-RPC
      -> pumas-rpc
        -> pumas-core
        -> optional runtime providers and pumas-app-manager
```

| Component | Owns | Does not own |
| --- | --- | --- |
| `frontend` | UI drafts, presentation, renderer subscriptions | Durable model/runtime truth |
| `electron` | Desktop privileges, sidecar lifecycle, IPC validation, windows and dialogs | Model-library domain rules |
| `pumas-rpc` | HTTP transport, JSON-RPC dispatch, SSE, `/v1` gateway | Durable model storage |
| `pumas-core` | Library state, SQLite index, downloads, imports, reconciliation, runtime profiles, serving state | Desktop presentation |
| `pumas-scheduler` | The rules by which requests wait for a model: a queue without I/O or a clock | Loading, measuring memory |
| `pumas-app-manager` | External runtime versions, installers, processes, service clients | Model catalog authority |
| `torch-server` | Torch model slots and Torch HTTP inference | General Pumas library state |

## Library Ownership

A launcher root has one owning `PumasApi`/`PumasLibraryInstance`. Construction
claims the root and refuses an existing owner row, including unresolved
ownership after failed startup/shutdown or process loss. Orderly replacement
requires successful composed `shutdown_instance()`; PID liveness and subsystem
drains do not authorize reclaim.
`PumasLocalClient` explicitly connects to an existing ready owner. The owner's
loopback IPC server admits a bounded number of connections; a connection over
the limit receives an error frame naming the limit before it is closed, and a
client that starts a frame without finishing it within 30 s is closed with a
reason. Idle connections between frames stay open, because local clients hold
one connection for their lifetime. The registry database that carries the IPC
connection tokens is owner-only (0600, directory 0700) on Unix.
`PumasReadOnlyLibrary` reads indexed state without taking lifecycle ownership.
An explicit `InstanceProfile::CatalogQuery` owner opens an existing index read-only
through the same builder/API and restricted local IPC dispatcher. It supports
indexed list/get/literal-search observations and same-boot, exact-checkpoint cold
reopen using the existing physical lease. It admits no acquisition, child/service
launch or external HTTP owner. Full/legacy/unknown histories remain refused; see
the [restricted custody contract](contracts/restricted-owner-custody.md).

On Linux/macOS the existing owner also holds the physical launcher directory
across independent rendezvous registries and symlink aliases. The lifetime is
retained by escaped model/index/link and acquisition handles and their admitted
blocking effects. After `shutdown_instance`, drop the API and those handles
before starting a new owner. This strengthens live exclusion only: unknown or
failed registry generations are still refused, and a free lock does not qualify
recovery from crashed owners or external runtime children. See the
[local discovery contract](contracts/local-discovery-bootstrap.md#slice-3-durable-identity-and-qualified-lifetime-custody)
for the remaining physical-identity and child-custody gates.

An embedding application or standalone RPC process constructs the owner; in
desktop use, Electron supervises that RPC process. Renderer state is a projection of
backend responses and update events; local optimistic state must not redefine
whether a model, download, route, or runtime is authoritative.

## Local Intent Domain

The core intent service accepts transport-independent model requirements and
returns typed observations. Its resolver, immutable acquisition plan, durable
consumer declarations and reconciliation share the existing library owner.
`PumasApi::intent()` and `PumasLocalClient::intent()` provide the native and local
IPC views; seven `intent_` JSON-RPC methods project the same service through the
existing loopback server. Transport handlers decode and project outcomes without
owning another download or declaration lifecycle.

Get may admit acquisition when explicitly allowed. Ensure commits retention
before convergence; release removes one declaration generation without deleting
files or cancelling downloads. Consumer disconnection does not revoke ownership
of admitted work. The primary drains local effects and downloads during composed
shutdown. See the [core contract](../rust/crates/pumas-core/README.md#local-intent-interface)
for availability evidence, restart, retry, deletion and downgrade limits.

Existing operational consumers remain supported. The desktop bridge and UniFFI
do not expose the intent methods. Nodes, fleet management, remote discovery and
additional discovery networks are later scope.

## Storage

Important launcher-root paths are:

| Path | Purpose |
| --- | --- |
| `shared-resources/models/` | Canonical model packages |
| `shared-resources/models/models.db` | SQLite model index and durable update feed |
| `shared-resources/models/.pumas-volumes/` | Library volume registrations, move journals and placed-payload manifests |
| `<volume>/.pumas-volume/` | A registered volume's marker, placed payloads and copies in progress |
| `launcher-data/library-volumes/<volume id>/` | App links made while that volume was open by itself |
| `<top of the library's drive>/.pumas-volume/volume.json` | Where the library is on that drive, so another computer finds it |
| `shared-resources/cache/search.sqlite` | Hugging Face search cache |
| `launcher-data/cache/` | Download and runtime cache state |
| `launcher-data/metadata/` | Launcher metadata |
| `launcher-data/plugins/` | Plugin manifests, compiled into `pumas-rpc` (ADR 0014) |
| `<app>-versions/` | Managed external runtime installations |

Import, download, reconciliation, migration, and deletion must keep filesystem,
metadata, index, and event history consistent. Recovery outcomes must remain
distinguishable from normal success.

A scan derives index rows from the files and updates them in place. It never
deletes a model that carries a person's records (review edits and their history,
dependency bindings, link exclusions). A model whose files are not found stays,
marked `model_files_missing`; only a person's own delete, or a move that carries
the records along, removes it (`index/model_index/model_records.rs`).

Shutdown waits for a scan that still works. A scan that failed, or that ends
early because Pumas closes, is only logged, since the next start scans again.
This includes a model that cannot be registered because its files cannot be read
or its record cannot be written, and a move that moved nothing: it was not
begun, or the disk shows the model still in its old folder and nothing at the
new place. Such a move gives back its claims on both model IDs, so that the next
full scan can do it. A change that may be half done still fails shutdown and
keeps the instance entry, also when a scan started it.

v0.9 kept the claims of such a move. A scan that tries the same move again takes
them over by the same rule: both IDs are claimed, the model is in its old folder
without the new ID in its record, and nothing is at the new place. It holds the
library root, so no move that still runs can own them. All other claims without a
running change stay. A full scan names them in the log, and a move, deletion,
import or download that meets one is refused with the reason
(`model_library/mutation_authority.rs`).

The index grows only with its contents. `index/model_index/content_change.rs`
decides whether something meaningful changed; without that, no history or feed
row is written. Newer automatic rows replace the ones they supersede. When more
than half of the file is empty, `index/model_index/space.rs` rewrites it. The
instance does this after every start and full reconciliation, as owned work
that a start never waits for and shutdown does.

A model's category (what it is used for, such as `llm`, `decision`, `video` or
`embedding`) is metadata. It groups models for display; re-detecting it never
moves a model or changes its ID, only a family change does. Core
owns detection and the person's explicit choice (`set_model_category`), which
later re-detection keeps. New models are filed under the category their record
states; earlier disagreements are reported and, on request, repaired by the
[library consistency check](contracts/library-consistency-v1.md). See the
[core guide](../rust/crates/pumas-core/README.md#model-categories).

Library volumes let the library keep models on more than one drive.
The primary volume holds `shared-resources/models/`: a directory for every
model, and the database that lists them all. Each model has one home. Moving it
to a registered additional volume moves its files and its records there, into a
folder that has the shape of a library, with a database of its own. The primary
volume keeps copies of the small files and the records, and a symbolic link for
each weight file, so the model's ID, links and runtime routes do not change.
A change is stored in the home first, and refused with the reason while the
home is away; the model stays listed. `ModelIndex::commit_records` is the one
place that writes records. Moves are journaled and recovered at startup.
A download can go straight to a volume: the download pipeline writes into a
folder there, and the finished model gets its home by a rename.
A drive that is gone for good is forgotten on request: its models leave the list
and their details are saved on the primary volume.
v0.9.0 kept only the weights on a volume; Pumas completes those models by
itself, in the background. See [ADR 0013](adr/0013-library-volumes.md) and
[ADR 0019](adr/0019-self-contained-library-volumes.md).

Pumas also looks for library drives it does not use: at the top of each local
drive and one folder down, at startup, on request and when a drive is
connected. It offers what it finds and never adds it. A found drive is
untrusted: it is only read, within limits, and nothing on it changes. Network
filesystems and automount points are not touched. See
[ADR 0019](adr/0019-self-contained-library-volumes.md).

The download store is schema 7. Older supported stores need the explicit,
one-way offline upgrade in [Opening an older library](library-upgrade.md);
ordinary startup never converts them.

Secrets are not library state: the Hugging Face token, a saved GitHub API
token, S3 source credentials, connector tokens, endpoint keys and the private key
of the network certificate live only in the OS keychain, through the one store in `pumas-core` (`secret_store`).
Nothing falls back to a plain-text file. See [ADR 0016](adr/0016-one-secret-store.md).

## Network Access

`pumas-rpc` listens on loopback only. The owner can also open the model endpoint
to containers and other computers, with endpoint keys, through a second listener
with its own router: `rust/crates/pumas-rpc/src/network_listener/`. It is a
projection of the same handlers, limited to an allow list of routes and request
fields. See [ADR 0020](adr/0020-network-model-endpoint.md).

## Loading On Demand

When the owner turns it on, a gateway request for a model that is not loaded
waits for it. The rules are in `pumas-scheduler`, which has no I/O. One task in
`rust/crates/pumas-rpc/src/request_scheduler/` tells it what is loaded and how
much memory is free, and loads and unloads what it decides, through the same
serving operations as the owner does by hand. See [ADR 0021](adr/0021-request-scheduler.md).

## Desktop Boundary

The renderer accesses only `window.electronAPI`; it has no direct Node access.
Electron uses `contextIsolation`, renderer sandboxing, and an RPC method
allowlist. The executable method/request registry is
`electron/src/rpc-method-registry.ts`; `electron/src/ipc-validation.ts` applies
it before main-process dispatch.

Rust method behavior is owned by `rust/crates/pumas-rpc/src/handlers/` and core
services. TypeScript interfaces are consumer projections, not runtime proof.
New or changed operations must update the receiver decoder, producer, consumer,
and negative contract evidence together.

Generated artifacts reach the renderer through one read-only scheme,
`pumas-artifact://<id>` (`electron/src/generated-artifacts.ts`): main streams
the backend's `GET /v1/artifacts/{id}` for a well-formed id and nothing else,
and the renderer's CSP admits it only as media.

Model cards are rendered by the frontend from what the backend parsed:
`get_model_documents` returns each document's body, front matter and the files
it refers to (`model_library/model_card.rs`, `model_library/card_assets.rs`),
and `frontend/src/components/markdown/` draws cards, Markdown licenses and
notes. A card's own files are read through a second scheme,
`pumas-card-asset://asset/<model id>/<asset id>`
(`electron/src/card-assets.ts`), which main streams from the backend's
`GET /model-card-assets`. The backend looks the id up among the files that
model's card refers to and refuses anything else with a code and a reason.
Viewing a card makes no web request.

Images, video and audio that a card embeds from elsewhere are fetched once,
after a download or an import, by one background task
(`api/card_media.rs`), and by the companion backfill when a person runs it;
models already in the library are never fetched for on their own. They are
stored in `.pumas-card/` in the model's folder under content-hash names, with
`assets.json` recording each reference's source, revision and file, or why it
has none. All of it is relative to the model's folder, so it moves with the
model, and it is not counted as model payload. A file the repository itself
stores is used where it is. `launcher-data/metadata/card-media-settings.json`
holds the per-model size and file limits (`get_card_media_settings`,
`set_card_media_settings`).

The RPC server accepts loopback binding only. There is no supported
`--allow-lan` mode; standalone deployment does not broaden exposure.

## Updates and Cached State

The backend exposes server-sent update streams for model-library, download,
runtime-profile, serving, and status-telemetry changes. Events are invalidation
or snapshot coordination signals; consumers must recover from missed events
using the corresponding snapshot/feed contract.

A managed runtime-profile session publishes its own status transitions: a
`status_changed` event when its process is running, and another when it
reaches a terminal state, including an exit or crash nobody requested
(`Failed`, with the exit as `last_error`). Consumers learn of a runtime's exit
from that push and reload the profile snapshot; they do not poll status.

How a process ended and whether it is gone are separate facts. Once its process
tree is proven gone, a crashed session counts as stopped: its profile can be
launched again and closing Pumas releases the instance entry. The entry stays
only when something may still run, such as a process that did not end or one that
an existing PID file names. Until that is settled, the profile cannot be edited or
deleted, because the change could lose sight of the process.

The frontend may display a decoded startup snapshot while the backend loads,
but freshness, provenance, and degraded refresh outcomes must be explicit.

## Inference Provider Model

Optional inference support distinguishes:

- app/plugin identity;
- runtime provider behavior;
- persisted runtime profiles;
- provider-scoped model routes;
- serving adapters and backend-owned served instances; and
- gateway endpoint capabilities.

llama.cpp uses external processes, ONNX Runtime runs in an ONNX host
process per profile (`pumas-rpc --onnx-host`, see
[ADR 0009](adr/0009-onnx-runtime-downloaded-runtime.md)), and Torch uses the
Python sidecar. The sidecar code ships inside Pumas and runs against the
interpreter and packages of an installed Torch runtime, so every runtime runs
the sidecar of the running Pumas
([layout](../torch-server/README.md#sidecar-and-runtime-layout)).
Runtimes come from publisher release archives or package-index wheels.
Strata's packages are chosen from its release's update feed, downloaded by
Pumas and installed by Strata's own Control, which checks their signatures
([ADR 0012](adr/0012-strata-runtime.md)).

Pumas owns each managed runtime's process tree and keeps it from outliving a
crashed Pumas. On Linux, the leader of the tree's process group dies with its
supervising thread (`PR_SET_PDEATHSIG`). On Windows, the tree runs in a
kill-on-close Job. Pumas is in such a Job itself and has the tree's first process
created in it, so that process ends with Pumas even before it is in its own Job.
Other programs Pumas starts stay out of that Job, unless they start in the same
instant as a managed process. On macOS, a watcher joins the
tree's process group and kills the group when Pumas's end of its pipe closes, or,
should another process have inherited that end, once the watcher is reparented to
launchd. Which runtimes are launched as managed processes is qualified per
platform:

- Linux launches all of them.
- Windows launches Torch, ONNX Runtime, trellis.cpp, llama.cpp, Basalt,
  stable-diffusion.cpp and Strata.
- macOS launches Torch, ONNX Runtime, llama.cpp, stable-diffusion.cpp and
  Strata.

Any other launch is refused with a reason that lists the qualified runtimes
and says whether the refused one is planned for that platform or out of scope
there.

A managed runtime profile may pin an installed runtime version
(`RuntimeProfileConfig.runtime_version`); without one it follows the runtime's
active version at each launch. Each profile instance is its own process, so
profiles pinned to different versions of the same runtime run at once. A
running instance keeps the version it started from: it is reported in
`RuntimeProfileStatus.runtime_version` and recorded in a
`<pid file>.version` sidecar. Selecting a different active or default
version therefore affects new launches only. The version manager refuses to
remove a version while an instance that recorded it (or recorded no version)
is alive, and the refusal names those profiles. The `/v1` gateway is the public
facade: external clients target it, never provider-internal endpoints.
Provider processes expose private protocols (versioned handshakes,
capability advertisements, and internal request shapes) that the gateway
adapts into the public contracts; compatibility between the two sides is
established inside Pumas, not by clients. Every admitted generation uses the
one shared generation lifetime: connection-bounded but duration-unbounded
transport with no total, read, idle, or elapsed deadline, as defined in
[generation lifetime](contracts/generation-lifetime.md).

The legacy `ProcessManager` (`stop_torch`) stops only processes
whose custody it can prove; it never searches the process table by command
line, so another project's `serve.py` is never signalled. Custody is either the actual `Child` this manager still holds or a
PID record whose identity matches the live process. Each launch writes its PID
file plus a `<pid file>.identity` sidecar with the boot id, start time and
executable (Linux reads `/proc`; macOS and Windows use seconds-resolution start
time and executable path, a documented weaker check). Every signal is preceded
by an identity check, and a process group is signalled only while the verified
process still leads it. A PID file without an identity (for example one written
by an older Pumas), a reused PID, or a record from before the current boot is
never signalled: the stop reports it as skipped with a reason
(`stop_torch_report`) and discards the stale file. The
`stop_torch` RPC outcome carries the same skips as an optional
`skipped: [{pid?, reason}]` list (the PID file path stays server-side), and the
desktop shows the reasons when a stop fails. The Torch removal
guard reads the same identity records.
Runtime-profile processes belong to the runtime-profile owner and are never
touched by the legacy stop.

Pumas ran a local Ollama until v0.9.0. The provider id `ollama` is retired: an
old preset, route or RPC call that names it is kept or refused with one reason,
and `core::local_ollama` reports what the upgraded install still has. The first
start stops an Ollama whose identity record proves Pumas launched it, and no
other. See [local Ollama was removed](runtimes/local-ollama.md).

Both the legacy launcher and the runtime-profile owner start their children
from an empty environment plus an allowlist (`platform::child_environment`):
process basics, locale and temporary directories, GPU selection and driver
discovery, and proxy/TLS trust. Loader and interpreter
injection (`LD_PRELOAD`, `DYLD_*`, the inherited `LD_LIBRARY_PATH`,
`PYTHON*`) and credentials such as `HF_TOKEN` are not inherited; a launch that
needs one of them sets it explicitly in its launch configuration.

On Linux the manager retains each launched runtime's `Child` in one shared
observation/stop slot. Its observer uses non-reaping exit checks, and both the
observer and the stop lock the same slot. An owned group leader is reaped only
after a complete observation confirms no live group members remain. The
observer backs off on repeated observation failures and gives up after a
bounded number, leaving the child in custody for an explicit stop.

The durable provider decision is recorded in
[ADR 0001](adr/0001-onnx-runtime-provider-model.md); the Torch image
boundary split is recorded in
[ADR 0002](adr/0002-torch-image-provider-protocol.md).

## Build Variants

The default `pumas-rpc` build enables inference plugins. The library-only
desktop variant combines `pumas-rpc --no-default-features` with the frontend
`library-only` Vite mode. `PUMAS_INFERENCE_PLUGINS=false` selects that pair in
the shared launcher. Releases ship both variants (see [Releasing](../RELEASING.md)).

The [Rust guide](../rust/README.md#features-and-variants) owns the Cargo feature
facts, including why `pumas-library --no-default-features` is not a minimal
build.

## Known Boundary Work

The [standards follow-ups](plans/standards-follow-ups-2026-12/issues.md) track
the open gaps: closed contracts for every RPC method, desktop stream ownership,
legacy launch/stop lifecycle, download teardown, release evidence and binding
removal. Those findings supersede optimistic claims in removed plans or
older documentation.
