# pumas-rpc

## Purpose

`pumas-rpc` is the standalone process that serves one Pumas library over local
HTTP: the desktop sidecar, and the backend for headless and HTTP consumers. The
core library is compiled in, so one binary is the whole backend.

## Responsibility

It owns HTTP transport and admission, JSON-RPC decoding and dispatch, the
server-sent update streams, the `/v1` gateway and typed model operations, local
owner discovery/retention endpoints, and orderly process shutdown. It does not
own durable model state, downloads, imports or runtime installation; those stay
in `pumas-library` and `pumas-app-manager`, and handlers only decode, call and
project their outcomes.

## Invariants

- It binds a loopback address only and rejects non-loopback Host/Origin values
  before dispatch; there is no LAN mode (see [Security](../../../docs/SECURITY.md)).
- Request bodies, in-flight requests and open connections are bounded. Beyond
  256 open connections a new one gets a reasoned 503 (`connection_capacity`)
  and is closed; a request head, including the next one on an idle keep-alive
  connection, must arrive within 30 seconds. Response streaming is not timed.
- The OpenAI-compatible `/v1/*` routes have their own admission, apart from
  `/rpc` and the event streams: up to 123 gateway requests (the open
  connections less the desktop's `/rpc`, retention and event-stream bounds)
  are in flight at once, each until its response body, a stream or download
  included, is delivered. They are split so that neither kind starves the
  other: artifact transfers (`/v1/artifacts*`) have half the headroom beyond
  a full set of 64 generations (29), and inference requests the rest (94).
  Beyond its bound a request gets a reasoned 503 (`gateway_capacity`) with
  `Retry-After` at once; it is never queued. A loaded model stays routable
  while its runtime is busy: runtime probes that go unanswered keep the
  session's last answer, a quiet llama.cpp router is probed for liveness
  instead of being dropped, and a catalog reload the busy router answers late
  settles once its model list confirms it. `/v1/models` keeps listing the
  routable models when one runtime is lost and reports the others, with the
  reason, under `unavailable`.
- Every response carries `Server: Pumas/<crate version>`, set by the
  transport so refusals and proxied runtime responses carry it too. Each
  `/v1/models` entry says which `engine` serves it (the provider
  behaviour's `display_name` and the profile's running `runtime_version`),
  its OpenAI endpoint `capabilities` (`chat`, `images`, `transcriptions`,
  `speech`) and its other available capabilities as `operations` (both from
  the same capability descriptors as `/v1/served-models`), and
  `context_length`.
- A refusal issued before a route handler runs (generation fence, shutdown,
  unknown route or method, owner retention, transport) keeps its status and
  carries `{"error":{"code","message"}}` with `Cache-Control: no-store`; see
  [the refusal body](../../../docs/contracts/local-http-admission-fence.md#refusal-body).
- Provider clients (`ProviderHttp` in `src/provider_clients.rs`) reach a
  loopback provider directly, never through `HTTP_PROXY`/`ALL_PROXY` or system
  proxy settings. External runtime profiles may name a provider on another
  host; those requests keep the system proxy configuration, and a plain-`http`
  remote endpoint logs a warning because prompts and outputs cross the network
  unencrypted. Provider clients never follow redirects, provider replies are
  read with explicit size bounds, and a gateway failure says whether the
  provider was unreachable, slow, refused the request or exceeded the 32 MiB
  response limit.
- Every error leaves through the redacted public projection in
  `src/public_text.rs`; transports never serialize core errors directly.
- Typed JSON-RPC parameters are closed: an unknown field is refused, not
  ignored. Every `-32602` refusal says why after `Request parameters are
  invalid:` and names the field (for example ``unknown field `x`, expected one
  of ...``); caller-supplied string values are never echoed. A newer consumer
  discovers support first (build-info schemas, model-operation
  `supported_contract_versions`) instead of sending fields an older backend
  may not know.
- Rust owns the desktop wire contract: `src/contract.rs` declares it and the
  `export-contract` feature exports the schemas that Electron and the frontend
  generate decoders from (see [Electron](../../../electron/README.md)).
- Shutdown is one shared, observable receipt for signals and the `shutdown`
  method; see [shutdown ownership](SHUTDOWN.md).
- Each dispatched call runs in an INFO `rpc_call` span with a process-local
  `rpc_call_id`, the method and the request ID. `get_model_download_status`
  failures log their stage (`state_lookup` or `outcome_validation`) and a
  category, never download identifiers or paths.

## Entry Points

- `pumas-rpc --launcher-root PATH [--port N]` serves a library (port 0 picks a
  free port). `--help` lists the other modes, including `--build-info`,
  `--discover-local`, `--describe-local-http`, `--attach-or-start-local-http`,
  `--retain-local-http-owner` and the offline download-store upgrade
  (`--migrate-download-store-offline --confirm-old-writers-stopped`).
- `--library-volume FOLDER` (with `--launcher-root`) opens the library volume in
  the folder that holds `.pumas-volume`, without the library it belongs to (ADR
  0019 §4). The launcher root still gives the settings, runtimes and secrets, and
  its own library is not opened. Ask `check_library_volume(path)` first: a drive
  that is refused fails the start with the reason. `opened_alone` in
  `list_library_volumes` is then the volume's ID, and downloads, moves and
  registrations are refused with `open_alone`.
- Desktop launch: after binding, an owned server prints `RPC_PORT=N` and one
  `PUMAS_RPC_READY={"version":1,"port":N,"nonce":...}` line. A parent may pass
  a launch nonce in `PUMAS_RPC_LAUNCH_NONCE` (1–256 visible ASCII characters;
  never on argv). It is removed from the environment before any child starts,
  reported in that line and echoed as `launch_nonce` by `health_check`.
  `--exit-on-stdin-eof` makes the server drain and exit normally when stdin
  reaches end of file, so a parent's exit or crash stops it; without the flag
  stdin is ignored.
- `PUMAS_VOLUME_ROOTS` replaces this computer's drives, where the backend
  looks for other library drives and marks its own (ADR 0019), with a list of
  folders separated as in `PATH`. Empty means none; tests set it so.
- Logging: a valid `RUST_LOG` selects the filter. Otherwise the default is
  `info`, and `--debug` raises only the Pumas crates to `debug`.
- Routes: `/rpc` (JSON-RPC), `/health`, `/events/*` update streams, and with
  `inference-plugins` the `/v1` gateway listed under
  [Typed model operations](#typed-model-operations).
- Features: `inference-plugins` (default), `s3`, `export-contract`,
  `test-support`; see the [Rust guide](../../README.md#features-and-variants).

## Connector listener

A connector plugin (ADR 0017) shares models Pumas serves with an outside
network. Its calls never use `/v1`: each running connector gets a listener of
its own (`src/connector_listener/`), opened on `127.0.0.1` at a random port
before the connector starts and closed after it stops. `/v1`, its routes and
its clients are unchanged.

- Every request must carry the per-launch key as `Authorization: Bearer
  <key>`, or it gets 401. The key is generated per launch
  (`secret_store::generate_ephemeral_key`) and never stored.
- It serves only `GET /v1/models`, `GET /openapi.json`, `OPTIONS` and the
  allowed endpoints (`chat`, `images`, `speech`, `transcriptions`; never
  `videos`). Every other path, including `/rpc`, model operations, artifacts
  and the event streams, gets 404 with the list of routes served.
  `/openapi.json` lists exactly the allowed endpoint routes.
- `/v1/models` lists only the shared models a profile serves now, each named
  by its shared alias, with `id`, `object`, `created`, `owned_by`, `engine`,
  `capabilities` (narrowed to the allowed endpoints) and `context_length`.
- A body that fails to decode is 400 before admission and is not counted.
  A model the owner did not pick (404 `model_not_shared`), a picked model no
  profile serves now (503 `model_unavailable`: it comes back once served
  again, and the connector withdraws it at its next rescan), tool-calling
  fields (`tools`, `tool_choice`, `functions`, `function_call`) unless the
  owner allows tools, and `integrations` or `mcp_servers` are refused with a
  code and a short reason that never names a local path, a library id or an
  unshared model.
- Admitted calls enter the same handlers as `/v1`, tagged with the
  connector's origin, in a lower admission class: they hold none of the `/v1`
  gateway's admission and are admitted only while no owner generation is in
  flight. Every `/v1` generation (chat, completions, images, speech,
  transcriptions, model operations) and every JSON-RPC
  `run_model_operation` is the owner's; model lists, status,
  embeddings and artifacts are not generations. While one is in flight, new
  shared calls get 503 `box_busy` with a neutral message, and the listener's
  local status says `paused: owner_active`. Sharing resumes as soon as none
  is in flight. A shared call in flight keeps running when its profile has a
  free slot beside the owner's generation and is cancelled through the
  generation's disconnect path when it does not.
- A model already running a shared call takes another only when its profile
  reports a free slot; with unknown capacity it takes one at a time. Beyond
  that a shared call gets `box_busy`.
- A pipeline error reaches the shared caller only as its status with the
  neutral code `call_failed`, because the pipeline's reasons may name local
  models.
- A cloud model (ADR 0018 section 6) is asked about with each use, by
  `src/handlers/cloud_sharing.rs`: it is listed and called only while it is
  granted, its provider and notice allow it, and the connector's own budget has
  room for its longest request. Otherwise a call gets 503 `model_unavailable`.
  It takes chats with text only. The request is written anew from a closed list
  of fields (`field_not_allowed` names them, and the refused one when Pumas knows
  it; the ledger keeps only which of five kinds it was), with an answer no longer than the
  one that was counted, and the answer too, without the provider, its ids or
  the cost. Fields that change neither the cost nor the model are left out, and
  so are those that name the caller. "No thinking" is sent in the provider's own
  form (`pipeline.request.chat.noThinking` of its manifest) to models whose
  entry in its list says that they can do without. These calls do not wait for the owner's generations; as many run at
  once as the connector's `concurrency` control allows. One that runs ends when
  the owner takes back anything it needs, or turns sharing off.
- Results are returned inline only; nothing is persisted. Answers name the
  model by its shared alias, in JSON answers and in each streamed event.
- Status counts shared calls per endpoint and outcome this session, and the
  tokens the pipeline reported in `usage` (never estimated).

## Connector supervisor

`src/connector_supervisor/` runs connector plugins (ADR 0017 sections 2, 3,
5 and 7). One actor task per connector owns its install, enrolment,
settings, listener and process; the JSON-RPC methods send it commands and
read the status it publishes.

- **Install** (`install_connector`) installs from the `source` it is given,
  one of the descriptor's `install_options`, or from the host variant's: the
  first qualified variant that targets the host, in manifest order, else the
  first untested one. A `direct_download` variant uses the `release_binary`
  installer in `pumas-app-manager`: it reads the site's checksum file, which
  names the offered SHA-256 and in a header its version, downloads the
  program from the same https directory with bounded sizes and times and no
  redirect to another host, and refuses it unless its SHA-256 matches. If the
  site changed its files meanwhile it follows once, then says so.
  `list_connector_versions` answers `offered`: what the site has now and
  whether that is the installed program. Only that call and an install ask
  the site; Pumas never updates a connector by itself.
- **Going back**: a new program replaces the current one only once it has
  started and answered its version request. The one it replaced stays
  (`previous_install`), and `restore_connector_install` runs it again.
  Installs of Pumas 0.9 are read as they are and can be gone back to as well.
  Pumas keeps its own copy under `connectors/<id>/installs` and never touches
  one installed outside it.
- **Other sources.** A `github_release` variant uses the `release_binary` installer in
  `pumas-app-manager`: it lists the releases with the shared GitHub client,
  takes the requested `version` (or the newest full release, else the
  newest prerelease), downloads the variant's `asset`, and installs it only
  when its SHA-256 matches GitHub's digest for it and the source's
  `checksums` file. `list_connector_versions` returns every release,
  prereleases included, each with the reason it cannot install here. All
  of them write the same receipt and layout. A `git_source` variant
  builds with the `source_build` installer: the declared ref is
  listed at its head, that commit is fetched and verified, the host's Go is
  checked against `go.mod`'s `go` line (never installed; the refusal names
  the version the source needs), and the build runs
  with `GOTOOLCHAIN=local`, the declared module proxy only, `GOSUMDB=off` and
  scratch Go directories. The receipt records the source as development.
- **Enrolment** (`start_connector_enrollment`, `cancel_connector_enrollment`)
  needs the notice accepted and a usable secret store before the enrolment
  code is used. The code may be the network's whole command: its code and
  server are read and it is never run (`read_connector_enrollment_code` shows
  what was understood). The `confirm` line becomes `awaiting_confirmation`; the `enrolled`
  line's token is stored, read back and compared. If the store fails after
  that, the token is kept for this session only and the status says so.
- **Sharing** starts when it is on, the notice is accepted, the box is
  enrolled and an endpoint is allowed, even with no picked model served yet
  (`shared_models_reason` says so). It is off whenever Pumas starts, even if
  it was on when Pumas quit; the switch is not kept. Every launch opens a
  listener with a new key, runs `configure` against it, then `run` (which
  takes no `--engine`).
  Secrets travel on their own pipes. When the shared models being served
  change, the listener is updated in place and the connector picks the
  change up from its own poll of `/v1/models`; it is not signalled or
  restarted.
- **Events** are bounded lines decoded at the boundary; an unsupported
  version stops the instance with both versions. Exits the manifest calls
  terminal (and `already_serving`) are not restarted; others restart with
  backoff and jitter. `reconnecting` carries its `reason`: the connector's
  (such as the network's operator switching the box off) or why the process
  exited. A refused box token sets `token_refused` on `reconnecting` or
  `failed`, whose reason tells the owner to remove the enrolment and enrol
  again; `last_error` keeps the connector's own code and words until what it
  was about succeeds.
  `network_notice` is what the network last said to this box, such as that an
  update is available or required. It ends with the next start or install.
- **Stop** closes listener admission, waits for shared calls, then sends the
  drain signal; quitting Pumas drains. The stale-instance scan stops a
  connector a crashed Pumas left running.
- The connector's standard output is never logged (one-shot results can
  carry a secret). Its standard error goes to the log under target
  `pumas::connector`, one bounded line at a time with the launch's secrets
  redacted; when it exits non-zero, its last such line is in `last_error`.
- Settings and usage totals (counts only) live in
  `<launcher data>/connectors/<id>/settings.json`; the token never does.
  The running launch's usage is saved as each call ends (and when it
  exits), so a Pumas that is killed keeps it; `totals` are the saved sums
  plus what is not saved yet, so nothing is counted twice.
  Status changes stream on `/events/connector-updates` (`connector-update`).

## Cloud providers

`get_remote_providers`, `set_remote_provider`, `get_remote_catalog` and
`refresh_remote_catalog` show and change the cloud providers of
[ADR 0018](../../../docs/adr/0018-remote-providers-access-policy.md). The core
library's `remote_providers` module holds their settings and catalogs, in
`<launcher data>/remote-providers/<id>/`, never in the model library.

- A provider is contacted only while it is on, which needs the current version
  of its notice accepted.
- An API key goes in through `set_remote_provider` and into the OS keychain.
  No answer, event, log line or error holds it.
- `set_remote_provider` applies its changes together or not at all. An absent
  field stays as it is. `null` puts `base_url`, `refresh_interval_seconds` or
  an entry of `data_controls` back to its default and removes an entry of
  `owner_prices`; elsewhere it is refused. `remove_api_key` removes the key.
- A refresh that reaches no provider still succeeds: the provider's `status`
  says what happened, and the last list and prices stay with their age. It is
  refused with the time while a provider's own waiting time lasts.
- `/events/remote-provider-updates` sends every provider's state on connect and
  after each change (`remote-provider-update`).

## Network access

Opt-in access to `/v1` for containers and other computers
([ADR 0020](../../../docs/adr/0020-network-model-endpoint.md)). It
needs the `inference-plugins` feature and an OS keychain, where endpoint keys
live.

```bash
pumas-rpc --network-address 192.168.1.2 --network-port 9400
```

- `--network-encryption none` is plain HTTP, only for a loopback address or a
  virtual network on this computer, such as Docker's bridge.
- `--network-host-name NAME` (repeatable) is another name clients use. `Host`
  must be the address or such a name.
- `--network-certificate FILE --network-certificate-key FILE` replaces the
  certificate Pumas makes.
- Flags hold for one run and are not saved. If they cannot be met, `pumas-rpc`
  exits with the reason.
- Over JSON-RPC: `get_network_endpoint` (state, addresses, certificate, examples),
  `set_network_endpoint`, `create_network_certificate` and
  `use_network_certificate`. These settings are saved.
- Revoking a key or turning access off ends its open streams at once.

## Loading models on demand

Off by default ([ADR 0021](../../../docs/adr/0021-request-scheduler.md)). While it
is on, a request for a library model that is not loaded waits until Pumas has
loaded it. The
[contract](../../../docs/contracts/model-operations-v1.md#models-that-are-not-loaded)
has the headers, refusals and routes for clients. The owner's side is JSON-RPC:

- `get_request_scheduler`: settings, queue, and the settings each model last ran
  with, which it is loaded with again.
- `set_request_scheduler`: `enabled`, and `settings` (longest wait, requests that
  may wait, memory to keep free).
- `set_key_may_load`: whether requests with an endpoint key may cause loads.
- `set_key_may_be_interactive`: whether they may go ahead of normal ones.
- `cancel_waiting_request` and `forget_model_run`.

Settings are in `request_scheduler.json` and the runs in `model_runs.json`, in the
launcher data. A file that cannot be read is kept, and nothing is loaded on
demand until it is repaired or removed.

`crates/pumas-scheduler` holds the rules, without I/O or a clock.
`src/request_scheduler/driver.rs` is the only place that acts on them.

## Explicit S3 model import

The optional `s3` Cargo feature composes the existing native
VersionId and conditional single-object operations. Selected bytes pass
the shared model importer, which supports genuine single-file GGUF/safetensors
and bounded complete supported packages. It uses the existing transfer, verification,
registration and receipt owners. Default feature selection remains unchanged.
Without `s3`, these commands return the closed `unavailable` outcome.

`start_s3_model_import` accepts only `operation_id` (canonical lowercase UUID),
`endpoint` (HTTPS origin without userinfo, path, query or fragment), `region`,
`bucket`, `addressing` (`path` or `virtual_hosted`), `key`, `filename` (safe ASCII
relative logical path), `sha256` (64 hex digits), `family`, `official_name` and
optional `read_mode`. Omission or `"version_id"` requires a nonempty immutable
`version_id`. Existing callers remain compatible. Explicit `"conditional"`
requires omission of `version_id`; supplied empty, null or fake pins fail before
I/O. Full SHA-256 is mandatory in both modes. Unknown fields, credentials and HTTP
opt-outs are rejected before I/O.

Conditional mode accepts one ordinary non-versioned object. HEAD must return a
known size and strong quoted HTTP ETag; `W/` validators fail. Every GET uses
exact If-Match; nonempty reads use the selected range. Returned metadata/bytes
must match. ETag and size
remain Weak source revision evidence, never a content digest or immutable pin.
The bundle starts also accept `read_mode: "conditional"` for an authored set of
non-versioned objects; each file is then `{key, logical_path, sha256,
expected_etag, expected_size}` (decimal string) instead of carrying a
`version_id`. Prefix discovery remains VersionId-only. The desktop dialog submits VersionId selections only.

`start_authenticated_s3_model_import` is a distinct additive command. Its closed
params are `{source: <the existing start params>, credentials: {access_key_id,
secret_access_key, session_token?}}`. A missing/null token selects static key
credentials; a supplied token must be nonempty. Each credential value is limited
to 4096 printable ASCII characters without whitespace; access-key IDs also
exclude `/`, `,` and `=`. The receiving owner validates the actual authenticated
reader constructor before admission, then consumes the credentials into the
existing bounded native operation. HTTPS is mandatory. No ambient provider,
profile, account defaults, refresh or anonymous fallback is introduced.

Credential wire types are Deserialize-only, without Debug/Clone/Serialize.
Credentials remain in ephemeral request/worker/reader memory and never enter
snapshots, receipts, model metadata, caches, telemetry or saved configuration.
The dialog uses uncontrolled password inputs, clears them before awaiting submit,
on close, mode replacement and unmount, and never stores them in React task state.
Lost acknowledgements observe the same UUID without replaying credentials.
Generated decoders and IPC make transient copies; secure memory erasure and
protection from privileged process inspection are not claimed.

The existing local Electron IPC/direct loopback HTTP control plane carries this
request; it does not become a remote or TLS RPC service. Credentialed S3 reads
use HTTPS with normal certificate verification. Source transport ignores proxy
configuration, refuses redirects, bounds responses to 64 KiB, correlates JSON-RPC
IDs and projects static failures before IPC. Reflected response/error text never
reaches renderer diagnostics. No listener, TLS trust or security settings change.

`start_s3_model_bundle_import` adds a complete explicit file-set path. It accepts
`operation_id`, `endpoint`, `region`, `bucket`, `addressing`, `family`,
`official_name`, `primary_logical_path` and `files`. The set has 2–32 members,
each exactly `{key, version_id, logical_path, sha256}`. The primary must be a
selected safe ASCII relative weight path; other paths must be portable relative
paths. All selected bytes undergo shared format/package qualification, including
required config, tokenizer/processor, indexes and referenced shards. GGUF retains
its existing inert auxiliary policy. Extensions alone grant no model authority. One key may select different versions;
conflicting evidence for the same key/version, duplicate/colliding paths,
staging aliases and prefix collisions are refused by shared manifest validation.
The actual reader's pure preflight also enforces exact object-key semantics and
the existing 16 KiB encoded revision limit before job/workspace admission.
Importer-owned reserved roots (including metadata/overrides), descendants and
normalized aliases fail before job admission, staging or source I/O. The native
workflow and final copy plan share that exact importer preflight; a corrected
request remains admissible.
This is an explicit set, without prefix enumeration or atomic snapshot claims.
A pinned HEAD with an explicit zero length supports empty auxiliary members
without GET or a byte-range request. The shared writer and SHA-256 verifier
produce the empty file and exact receipt; missing/unknown length is not empty.
The complete selection must pass the shared importer’s supported package validation.
Unsafe formats/custom code retain existing policy; transfer grants no execution.
Structural publication does not establish backend compatibility or inference.

`start_authenticated_s3_model_bundle_import` takes
`{source: <bundle start params>, credentials: <the same credential params>}`.
It preserves the one-use credential and HTTPS rules above. Both bundle starts
return the existing `S3ImportOutcome`; existing single-object starts remain
unchanged. Cancellation uses the same `cancel_s3_model_import` UUID command.

`get_s3_model_bundle_import` takes the same optional UUID as the existing getter
and returns `{outcome: S3ImportOutcome, bundle_progress: <progress or null>}`.
It can observe either a single-object or bundle job from the same owner. Only a
running outcome includes aggregate progress: zero-based `file_index` (null
between files), `files_total`, `files_acquired`, decimal-string `bytes_acquired`,
`total_expected_bytes` (null until the complete selection resolves) and
`total_bytes_observed`. File indices follow logical-path order. Total observed
bytes combine acquired staging bytes with current-file attempt bytes; retries
can lower the latter, so this is not a monotone network-byte counter. Acquired
files/bytes are individual staging observations; complete-set verification,
publication, registration and receipt settlement remain separate. Neither full
byte counts nor cancellation acknowledgement mean the model was published.
Terminal results preserve the existing possible publication ID and retained-work
semantics. Progress includes no keys, source endpoints or credentials.

The dialog adds up to 31 explicit auxiliary rows and observes aggregate progress
through the additive getter, including when reopened. Removing a row changes
only the unsubmitted draft. Every selected file needs its own immutable pin and
expected digest; credentials still clear before any admission wait.

`get_s3_model_import` accepts optional/null `operation_id`; omission reads the
one retained process-local job. `cancel_s3_model_import` requires its exact UUID
and returns `{accepted, outcome}`. Cancellation acknowledgement is not proof
that work has stopped. Finalization closes cancellation admission. Closing the
dialog or dropping an HTTP request stops observation only; server shutdown
closes admission, requests cancellation and awaits the operation before shared
acquisition drainage.

Outcomes are `unavailable`, `idle`, `not_found`, `rejected`, `running` or
`finished`. Running progress contains native phase and a decimal-string
`downloaded_for_current_file`, preserving u64 counts without claiming percentage,
verification or completion. Finished results are `completed {model_id}`,
`cancelled {retained_work}` or `failed {error, retained_work,
published_model_id}`. Errors are the existing closed redacted public projection.
Completed means the native receipt settled and the owned input reservation was
cleaned. A failure may preserve a published model ID; inspect the library before
any recovery. Acknowledgement, final phase and byte counts are separate evidence.

One process-owned worker admits one operation at a time and retains only the
latest safe result. Repeated UUIDs, active work and retained failure/cancellation
refuse resubmission. Results are not restart-persisted history: after restart or
replacement, an exact-ID read can return `not_found`; check the library and
reconcile existing custody rather than replaying with a new UUID. Existing
`model.s3.workflow` Using custody also blocks a new desktop import.

The RPC caller selects finite defaults of three attempts, a 600-second
acquisition elapsed budget and a 30-second source-operation timeout. Existing
native retry and verification policies are unchanged. Staging is reserved under
`launcher-data/.s3-import-<UUID>` through held directory identities, outside model
discovery. Broad custom model-library layouts containing launcher-data are
refused before allocation. Failed/cancelled stages are kept, also after a
restart, until someone discards them: `list_s3_import_leftovers` shows each with
its size and state, and `discard_s3_import {operation_id}` removes one, releases
its custody and frees the import slot. Nothing is discarded or replayed without a
request.

Rust owns the wire schemas; generated Electron/frontend decoders enforce closed
request/response shapes. The renderer polls serially every 500 ms only while
running, fences stale responses when a command or replacement observer wins,
and can reopen a retained result without another start. Controlled Linux HTTPS,
RPC and DOM/preload fixtures provide local support; real-browser, packaged,
default-inference, cross-platform and live-provider acceptance remain separate.

Conditional RPC qualification uses the actual production process and owned HTTPS
fixtures (`scripts/tests/qualify-s3-conditional-rpc.py`). It checks exact verified
receipts, copied bytes, Confirmed publication and Ready metadata. Catalog lookup
visibility remains an independently reproduced baseline issue, excluded from
this qualification. Retried partial transfers retain the same acquisition, but a
re-reserved RPC workspace restarts at byte zero unless the core has matching live
prefix custody. Changed conditional ETag or size fails before appending or publishing.
Authenticated retry requires fresh credentials; saved work never stores them.

Prefix discovery (`start_s3_prefix_discovery`,
`start_authenticated_s3_prefix_discovery`, `get_s3_prefix_discovery`,
`cancel_s3_prefix_discovery`), same-process retained-transfer retry
(`get_s3_transfer_retry`, `retry_s3_model_transfer`), leftover files
(`list_s3_import_leftovers`, `discard_s3_import`) and the read-only
`inspect_persisted_s3_imports` are specified in the
[artifact acquisition contract](../../../docs/contracts/artifact-acquisition.md#6-s3-and-other-source-readers).
Discovery pins objects but never imports them.

## Backend setup

The RPC adapter exposes the standalone library's existing setup owners. It does
not own another installer lifecycle.

- `get_backend_setup`: requires `backend`; reads the latest owner-local snapshot
  without installing, probing readiness, or touching disk.
- `start_backend_setup`: requires `backend`, with optional/null
  `expected_previous_operation_id`. Omission attaches or starts only when no
  record exists. Only the current terminal operation's canonical UUID authorizes
  a retry; stale IDs return the selected owner's current record.

Backend values are exactly `python_conversion`, `llama_cpp`, `nvfp4`, `fp8` and
`sherry`. These new methods reject legacy aliases and extra fields. Malformed
IDs and retry tokens without a selected owner-local record are invalid parameters
(`-32602`). Closed setup admission returns the existing cancellation code (`-32004`).

Responses reuse the validated conversion setup started/status outcomes, including
redacted failure text. They do not echo the backend: callers retain the selected
backend with their correlated request and snapshot. Snapshots are latest-only,
not persisted history, and remain readable after setup admission closes.
`success: true` acknowledges a valid request/observation, not a successful
installation; inspect `setup.status`. A null status snapshot is not readiness.

Existing base-Python setup methods remain unchanged. The server's existing
shutdown drain closes and observes built-in installers and asynchronous readiness
probes. Setup and managed conversions share exclusive root-level environment
access through cleanup and publication. Contention fails the operation in its
setup snapshot or conversion progress, without queuing or automatic retry.
Direct backend execution, independent readiness probes and external tool users
remain caller-coordinated; see the [core contract](../pumas-core/README.md).
Setup completion is not GPU or conversion readiness proof.

`get_backend_status` reports llama.cpp not ready while a recorded incomplete
native setup remains, including after process restart. Quantization also refuses
that environment. Only successful explicit setup clears invalidity; reading
status does not install or repair. Payloads and setup receipt semantics are
unchanged. See the [core contract](../pumas-core/README.md) for marker ownership,
inspection errors, direct-use coordination and persistence limits.

`check_conversion_environment` uses the retained base Python readiness owner.
Missing interpreter and normal nonzero import exit produce `ready: false`;
infrastructure, signal, deadline and cleanup failures produce the existing
redacted operation-failure error (`-32003`), not successful false or an internal
I/O error. Closed/cancelled reads produce `-32004`. Successful payload shape is
unchanged. Server shutdown drains these probes even if their request was dropped.

Contract export includes `StartBackendSetupParams`, `GetBackendSetupParams`, and
`backend_setup_request_probes` produced by the actual Rust command parser.
Desktop decoding and user-interface integration require their own consumer evidence.


## Local Intent RPC

The existing loopback server projects the native core intent service. Requests
use the existing JSON-RPC envelope and these method-specific `params` objects:

| Method | Params | Typed result |
| --- | --- | --- |
| `intent_query_models` | `{ "requirement": ModelRequirement }` | `QueryModelsOutcome` |
| `intent_get_model` | `{ "requirement": ModelRequirement }` | `GetModelOutcome` |
| `intent_get_model_status` | `{ "requirement": ModelRequirement }` | `ObservedModelState` |
| `intent_ensure_model` | `{ "request": EnsureModelRequest }` | `EnsureModelOutcome` |
| `intent_release_model` | `{ "reference": ModelEnsureRef }` | `ReleaseModelOutcome` |
| `intent_get_ensure_status` | `{ "reference": ModelEnsureRef }` | `GetEnsureStatusOutcome` |
| `intent_list_declarations` | `{}` | `ListModelDeclarationsOutcome` |

For example, a local observational request is:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "intent_get_model",
  "params": {
    "requirement": {
      "selector": {
        "kind": "upstream_repository",
        "repository_id": "ggml-org/test-model-stories260K"
      },
      "acquisition_policy": "local_only"
    }
  }
}
```

Results are the serialized domain outcomes directly in the JSON-RPC `result`.
A valid request can report invalid requirements, missing/incomplete artifacts,
ambiguity, blocked work, or unavailable upstream access. Inspect the outcome;
a successful transport response does not prove model availability. Malformed
wire shapes are invalid parameters; infrastructure failures use the existing
redacted public errors.

Query and status are local observations. Get may admit or join a managed download
when its requirement allows upstream acquisition; `Acquiring` carries a pinned
`resolved_requirement` for subsequent status queries. Ensure durably records a
consumer requirement before convergence. Retain the returned declaration
reference to read its status or release its exact generation. Release neither
deletes the model nor cancels downloads. Disconnecting a client does not release
its declarations or cancel admitted work. The server's existing shutdown drains
the composed intent owner and downloads.

See the [core contract](../pumas-core/README.md#local-intent-interface) for supported
single-artifact layouts, retry/restart behavior, retention and upgrade limits.
The same domain types are available through native Rust and existing authenticated
IPC. Operational RPC methods and desktop allowlists retain their existing
contracts. This adds no production listener, node, fleet, discovery, or remote
control feature.

## Typed model operations

The typed inference surface is three routes. The full contract, including
compatibility rules and error codes, is
[Model operations v1](../../../docs/contracts/model-operations-v1.md).

1. `GET /v1/served-models` lists every served (model, profile) pair with its
   provider, context size and capability descriptors.
2. `GET /v1/capabilities?model=...&profile=...` returns the descriptors of one
   served model.
3. `POST /v1/model-operations` runs one operation.

A minimal request names the model, the input and the output; Pumas resolves the
operation from the model's available capabilities:

```json
{
  "contract_version": 1,
  "request_id": "embed-17",
  "model": "embeddinggemma-2",
  "input": {"kind": "text_batch", "texts": ["task: search result | query: refunds"]},
  "output": "embeddings_float32"
}
```

`capability` and `semantic_task` are optional selectors for when several
capabilities accept the same request (HTTP 409 `ambiguous_operation` names
them). `profile` is needed only when `profile_required` is true. `options` is
optional except for image generation size. The discovery fence headers are
optional; send them to bind requests to one owner generation.

| Input → output | Capability |
| --- | --- |
| `text` / `messages` → `text` | `chat_generation`, `text_generation` |
| `text` / `text_batch` → `embeddings_float32` | `text_embedding` |
| `image` / `content_batch` → `embeddings_float32` | `multimodal_embedding` (dedicated llama.cpp with projector) |
| `text` → `png_base64` | `image_generation` (Torch) |
| `image` / `image_messages` / image-bearing `messages` → `text` | `image_to_text` (dedicated llama.cpp with projector) |
| `decision` → `decisions` | `decision` (llama.cpp native decision models such as Kev, OpenJev and Laya) |
| `rerank` → `relevance_scores` | `rerank` (llama.cpp rerankers such as Qwen3-Reranker) |
| `audio` → `text` | `audio_transcription` (llama.cpp audio models such as LFM3-Audio; Torch speech-recognition models such as Whisper and Cohere ASR) |
| `text` → `pcm_s16le` / `pcm_f32le` | `speech_generation` (llama.cpp models that list voices, such as LFM3-Audio; Torch text-to-waveform models such as MMS-TTS) |

Every error has `code`, `outcome` (`not_admitted` or `unknown`) and a
human-readable `message`, and echoes the caller's `request_id` when the body
was readable. Responses can gain fields, capabilities and enum values within
contract version 1; consumers must ignore what they do not use.
