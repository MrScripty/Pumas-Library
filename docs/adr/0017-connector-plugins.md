# ADR 0017: Connector plugins

Status: Proposed (2026-12-16). The owner answered its open questions on
2026-12-16 (see "Owner decisions"). Nothing in it is implemented. It adds a second plugin kind to the plugin system of
[ADR 0014](0014-inference-backend-plugin-system.md), which is itself
proposed, so it lands only after ADR 0014's phase 1.

## Summary

**Decision.** A **connector** is a plugin kind beside the inference backend.
It is a supervised outbound process that exposes models Pumas already serves
to an outside network. The first connector is Community Tokens' `ct-agent`.
The kind is general: another community-compute network, or a later bridge
that offers Pumas models to a remote provider, is a new manifest of the same
kind, not new shared code. This ADR designs neither of those.

| Concern | Decision | Section |
| --- | --- | --- |
| Manifest | `kind: "connector"` and a `connector` section: commands as argv templates, secret channels, an event protocol, stop and drain | 1 |
| Secrets | The network's credential lives only in the ADR 0016 keychain store and reaches the process on a pipe | 2 |
| Sharing policy | Owned by the backend: shared models, endpoints, tool calls off, share only when idle, concurrency from capacity, an explicit opt-in with a privacy notice | 3 |
| Gateway path | Shared calls arrive on a connector listener of their own: a random loopback port with a per-launch key, the allowed endpoints and shared models only. `/v1` does not change | 4 |
| Process ownership | ADR 0014's process owner starts, stops, restarts and reconciles connectors; status and usage totals are projected from the listener and the event stream | 5 |
| Frontend | A projection: enrolment, a sharing switch, model picks, status | 6 |
| Trust and licence | AGPL `ct-agent` runs as a separate process, never linked; downloads verified; no telemetry | 7 |

**What the owner decided (2026-12-16).**

- ADR 0014's phase 1 (the manifest registry) comes first, then this plugin.
- The demo uses a local `ct-gateway`, not communitytokens.org.
- `ct-agent` is built from the owner's fork as a recorded development source
  until upstream publishes checksummed releases.
- No pins.

## Relationships and affected boundaries

- **[ADR 0014](0014-inference-backend-plugin-system.md).** Amended
  additively. Its manifest gains `kind` (`backend` by default, so every
  backend manifest is unchanged) and a `connector` section. Its installer
  strategies gain two options: a Go build step for `source_build`, declared
  in `release.buildTools` with the build settings of section 7, and an asset
  that is the executable itself for `native_archive`. Identity,
  `release`, `variants`, `storage`, the installer strategies (section 7),
  the trust model (section 9), the process owner (section 8) and manifest
  versioning (section 12) apply to connectors as written. `worker`,
  `access`, `adapter`, `models`, `placement` and `pipeline` do not apply,
  and a connector manifest that has them is invalid. Shared calls still pass
  through ADR 0014's pipeline stages, because they reach the same serving
  path as the owner's calls (section 4).
- **[ADR 0016](0016-one-secret-store.md).** One new secret kind (section 2).
  The per-launch listener key is an ephemeral secret and stays out of the
  store, as ADR 0016 rules.
- **[ADR 0015](0015-accelerators-and-memory-topology.md).** The idle rule
  reads its host report. It asks for one additive fact per device: the
  compute processes the vendor tool lists, with their process ids, so Pumas
  can tell its own work from someone else's (section 3). ADR 0015 owns that
  fact.
- **Pumas PR #316** adds `Server: Pumas/<version>` and per-model `engine`,
  `capabilities` and `context_length` to `/v1/models`. The connector
  listener serves that shape (section 4).

| Area | Paths |
| --- | --- |
| `pumas-core` | the plugin registry (`kind`, the `connector` section and its decoder); `secret_store` (the new kind); a connector supervisor under the process owner; the sharing policy and its persisted settings; persisted usage totals |
| `pumas-rpc` | the connector listener and its admission class; the additive JSON-RPC methods and the `/events/connector-updates` stream; the desktop contract export |
| `pumas-app-manager` | the `source_build` strategy's Go toolchain step; a bare-executable asset for `native_archive` |
| Other | `launcher-data/plugins/community-tokens.json`; the Electron allowlist; the frontend's sharing view |

## Context

### What a connector is

ADR 0014's plugins are inbound. Pumas launches a worker, and Pumas's own
clients call it through the gateway. A connector runs the other way. Pumas
launches a process that dials out to a network, and the network's users send
calls back down that connection to models Pumas serves. Pumas is the engine;
the connector is the network's agent on this machine.

The difference matters in four places:

- The callers are strangers. Their prompts run on this machine, and the
  machine can read them.
- The network needs a credential that outlives a launch.
- The process has no listener of its own for Pumas to probe. Its state is
  what it reports.
- The owner's own work must come first.

### Community Tokens and `ct-agent` today

Community Tokens (communitytokens.org; the repository is
`economyofwisdom/communitytokens.org`, AGPL-3.0, Go) shares local models with
a community. `ct-agent` dials out over WSS to the network's gateway, which
relays OpenAI-style calls (chat, images, speech, transcriptions, videos) to
an engine on loopback. Enrolment uses an invite code. The gateway answers
with a confirmation code, which the producer types on their web page.

Upstream builds `ct-agent` for `darwin/arm64`, `darwin/amd64`,
`linux/arm64` and `linux/amd64` (`scripts/build.sh`). There is no Windows
build. Builds are reproducible. The gateway serves the binaries and a
`SHA256SUMS` from its own `/dl/` path, and `install.sh` checks the download
against that file. There are no GitHub releases.

The owner's fork (`MrScripty/communitytokens.org`) carries five feature
branches for a supervisor such as Pumas. None is upstream yet:

- `run-engine-override`: `run --engine URL` serves from another engine
  address for one run and leaves `config.json` unchanged.
- `agent-token-without-plain-text`: `--token-stdin` and `--token-fd N` read
  the box token from the first line of standard input or of descriptor N
  (macOS and Linux only). `enroll --no-save-token` writes `config.json`
  without the token and marks it `token_from_supervisor`.
- `agent-json-output`: `--json` on `enroll`, `configure`, `status` and `version` writes JSON
  lines, the last one the result or an `error` line with a stable code. With
  `--json`, `enroll` writes a `confirm` line (`confirm_code`, `expires_at`)
  before it waits, and an `enrolled` line that carries `box_token` under
  `--no-save-token`. `run --events json` writes one line per event:
  `starting`, `engine_detected`, `engine_lost`, `connected`, `disconnected`
  (with `retry_in_ms`), `call` (`endpoint`, `model`, `status`, `outcome`,
  `tokens_in`, `tokens_out`, `duration_ms`, and never text),
  `shutting_down`, `stopped` and `error`. Every line carries `v` (schema 1),
  `type` and `time`. Under these flags the exit code follows the error
  class: 2 usage, 3 configuration, 4 engine and models, 5 gateway, 6
  another run, 1 otherwise. A second `run` on a box that one already
  serves exits 0 after a `stopped` line with reason `already_serving`. The
  same branch makes SIGTERM drain: new calls get 503, and calls in flight
  may finish for up to `--drain-timeout` (a `run` argument, default 30 s).
  A second signal stops at once.
- `detect-pumas-engine`: each model's own `engine` and `capabilities` are
  read from `/v1/models`, and `--allow-endpoints` applies per model.
- `per-model-routing`: the network's gateway routes and lists by those
  per-model fields.

The fork was tested end to end on 2026-12-15 against Pumas `main` and a
local `ct-gateway` on loopback. That covered enrolment with
`--no-save-token --json`, `run --token-stdin --events json`, a chat call
through the box, a refused saved port after a Pumas restart, and
`run --engine` with the new port.

These facts from the code shape this design:

- `--engine` takes a port, or an `http` URL whose host is a loopback IP. It
  takes no path, query or user part (`checkEngineURL`). The relay's client
  dials only loopback, uses no proxy and follows no redirect. Engine
  detection uses Go's default client, and it probes `GET /openapi.json`,
  then `OPTIONS` on each endpoint path, then a malformed `POST` to see which
  endpoints exist.
- `ct-agent` sends no credential to the engine, from detection or the
  relay. A relayed request carries only its `Content-Type`.
- `status` takes no `--engine`. It probes the address saved in
  `config.json`.
- `run --slots` accepts 0 to 2, where 0 takes the gateway's default.
  `--model all` is expanded into a saved list at `enroll` or `configure`,
  and `run` reads that list only when it starts.

### What Pumas offers today

The gateway's `/v1` routes share one loopback listener with `/rpc` and the
event streams. That listener has no key, and its port changes at each
launch. The listener also carries model operations (`/v1/model-operations`),
stored artifacts (`/v1/artifacts`), the served-model and capability lists,
and every JSON-RPC method. Pointing `ct-agent` at it would give strangers'
calls the owner's identity. It would also leave Pumas unable to rank them
below the owner's work, or to restrict them to some models and endpoints.

## Decision

### 1. The connector manifest

A connector is one manifest with `"kind": "connector"`. Identity, `license`,
`release`, `variants` and `storage` follow ADR 0014 section 1 unchanged. The
`connector` section replaces `worker` and `adapter`:

| Field | Meaning |
| --- | --- |
| `network` | `id`, `displayName`, `homepage`, `defaultServer`, `serverOverride` (whether the user may name another gateway, as the demo needs), and `discloses`: what the network's operator receives from this machine, shown in the notice (section 3) |
| `endpoints` | The calls the connector relays, from a closed set that maps to gateway routes: `chat` (`/v1/chat/completions`), `images` (`/v1/images/generations`), `speech` (`/v1/audio/speech`), `transcriptions` (`/v1/audio/transcriptions`), `videos`. An endpoint with no gateway route is never offered, and the listing says why |
| `commands` | `enroll`, `configure` and `run`, each an argv template. Pumas keeps its own status and runs no status command |
| `secrets[]` | Each secret's `id`, `persistence` (`keychain` or `per_launch`), how it is obtained (a command and the JSON pointer of the result field) and how it is delivered (section 2) |
| `engineAuth` | How the connector presents the listener key to the engine: `header` and `scheme` (`Authorization`, `Bearer`) and the secret's id |
| `events` | `args`, `stream` (`stdout`), `format` (`jsonl`), `version` (pointer and supported set), `type` pointer, and a map from the connector's event types and fields to Pumas's closed event set, including the connector's endpoint paths to the names above and its stop reasons (section 5) |
| `results` | For one-shot commands: the pointer of the result type, and which error codes need the user (`terminal`) and which may be retried (`retry`) |
| `controls` | Optional typed controls that emit arguments: `concurrency` (with the connector's own declared `max`), `allowTools`, `vouchedOnly`. A boolean control may declare a `default`; without one it is off |
| `stop` | `drain` and `abort`, each a signal |

The rules are ADR 0014's:

- Templates are argument vectors, never shell text.
- Variables come from a closed set, extended for connectors: `{engine_url}`
  (the connector listener), `{config_path}` (a file in the instance's own
  Pumas directory), `{server_url}`, `{invite_code}`, `{shared_models}`,
  `{allowed_endpoints}`, `{concurrency}` and `{fd}` (a secret's descriptor
  number). The two list variables are encoded comma-separated, the one list
  encoding. An empty list is never substituted: `ct-agent` reads an empty
  `--allow-endpoints` as no restriction, so a connector with no allowed
  endpoint is not started, and its status gives that reason.
- Unknown fields are rejected, and the registry test decodes every
  connector manifest.
- A connector manifest that declares a backend-only section, or lacks
  `connector`, is a build defect.

**The invite code goes on argv.** `ct-agent` takes it only as a positional
argument, so it is visible to other local users while `enroll` runs. It is
not a secret in ADR 0016's sense. It is used once, and enrolment completes
only when the producer confirms on the network's page. Review records that
exposure. A connector that offers a stdin channel for its code uses it.

### 2. Secrets

- **The box token lives only in the keychain.** ADR 0016's store gains one
  kind:

  | Kind | Service | Account |
  | --- | --- | --- |
  | Connector credential | `pumas-library.connector-token` | `<plugin id>:<gateway origin>:<box>` |

  It is held in the `Secret` type. It is never written to `config.json`, a
  log, an event or the desktop contract.
- **Enrolment never writes it to disk.** Pumas runs `enroll` with
  `--no-save-token --json`, reads `box_token` from the `enrolled` line,
  stores it, reads it back and compares. The human lines go to standard
  error, which leaves the token out. Pumas does not log standard output.
- **The keychain is checked before the invite is used.** Redeeming an
  invite consumes it, so without a usable keychain enrolment is refused
  first, with ADR 0016's wording. If the store fails after `enrolled`, the
  token stays in memory for this session only, and the reason says that
  sharing ends when Pumas stops and a new invite is needed.
- **Delivery is by pipe.** On Linux and macOS, Pumas passes each secret on
  its own pipe, inherited only by that child (`--token-fd {fd}`). It writes
  one line and closes its end. Where a connector has no descriptor channel
  (Windows), the manifest declares `stdin`, and standard input carries one
  line per secret in declared order, then closes. That works only for a
  connector that reads one line per secret. `ct-agent`'s `--token-stdin`
  reads one line, so its manifest declares descriptors only, which fits its
  macOS and Linux builds. There is no environment
  channel, because other processes of the same user can read a process's
  environment.
- **The listener key is per launch.** Pumas generates it for each connector
  launch and delivers it the same way. It dies with the instance and never
  enters the store.
- **Removing an enrolment** deletes the keychain entry and the instance
  directory. The box stays registered on the network, because `ct-agent`
  has no command to leave. The GUI says so.

### 3. Sharing policy

The backend owns the policy. `ct-agent`'s flags only mirror it, and the
connector listener (section 4) enforces it whatever the connector does.

- **Opt-in with a privacy notice.** Nothing is shared until the owner
  accepts the notice for that connector:
  - strangers' prompts and files run on this machine;
  - this machine can read them: Pumas, the runtimes, the operating system
    and anyone with access to it;
  - Pumas writes no shared prompt or answer text to its own logs;
  - the network's operator receives the facts in `network.discloses` (for
    Community Tokens: the box name, the engine and its version, model
    names and capabilities, and per-call counts and timings).

  Pumas records the accepted notice version and time. A changed notice asks
  again. Enrolment and the sharing switch are refused without acceptance,
  and the refusal gives that reason.
- **Shared models.** The owner picks models from the library. Only models a
  profile is serving now are offered to the network. A shared call never
  launches, loads or unloads anything, and never reaches a model the owner
  did not pick. When no picked model is being served, the connector is not
  run, and its status gives that reason.
- **Endpoints.** The owner allows endpoints from the intersection of the
  connector's `endpoints`, the gateway routes Pumas has, and each model's
  capabilities. `videos` is not offered, because Pumas has no `/v1/videos`
  route. Video goes through model operations and is returned as a stored
  artifact (ADR 0010), and a shared call must leave nothing behind
  (section 4). The owner decided not to share video for now, even once a
  route exists; it is revisited when video results can be returned without
  being written to disk.
- **Tool calls are off by default.** Pumas refuses shared requests that
  carry tool-calling fields (`tools`, `tool_choice`, `functions`,
  `function_call`) unless the owner turns them on, and passes
  `--allow-tools` only then. It always refuses server-side integrations
  (`integrations`, `mcp_servers`), which `ct-agent` also refuses.
- **Share only when idle.** A shared call is admitted only while neither of
  these holds:
  - **The owner is active.** A generation request is in flight on `/v1` or
    model operations. `/v1` has no client identity, so every request there
    is the owner's: any local program calls it on the owner's behalf.
    Requests that run no generation (model lists, status, artifacts) do not
    count.
  - **The device is busy with something else.** On a device that serves a
    shared model, ADR 0015's report lists a compute process outside Pumas's
    owned process trees. Graphics-only clients, such as the desktop
    compositor, do not count. Where Pumas has a per-request memory estimate
    for the model (the [parallel requests](../runtimes/parallel-requests.md)
    fit), the device is also busy when its pool's free memory no longer
    covers one more request. Where the vendor gives no process list, the
    memory test alone applies. A device the report can observe neither way
    counts as busy, with that reason.

  The device facts are read again for each shared admission, with
  concurrent admissions sharing one read, and also on ADR 0015's
  memory-pressure events where the OS has them. They are not polled on a
  timer.

  A pause closes admission at the connector listener. New shared calls get
  503 with the neutral code `box_busy`, because the reason would tell
  strangers when the owner is at the machine. Local status keeps the
  specific reason (`owner_active`, `device_busy`). The connector process
  keeps its connection. Shared calls in flight finish when the owner's
  request can run beside them. They are cancelled, through the generation
  lifetime's disconnect path, when it cannot: the profile admits one
  generation at a time, its slots are full, or memory would not fit.
  Sharing resumes as soon as neither condition holds. Shared calls always
  yield to the owner's next request, so no waiting period is needed. These
  are observed facts. No utilization percentage, memory threshold or quiet
  period is used.
- **Concurrency comes from capacity.** For each shared model, the shared
  calls admitted at once never exceed the free slots in its
  `request_capacity` (see [parallel requests](../runtimes/parallel-requests.md)).
  The listener enforces that number live. `--slots` is set at launch to the
  largest of those, bounded by the connector's own declared maximum (2 for
  `ct-agent`, which refuses more). A model whose capacity is `unknown` is
  shared one call at a time, and its status says the capacity is unknown.
- **Network options** that the connector offers, such as Community Tokens'
  `--vouched-only`, are typed controls the owner sets. Each takes the
  default its manifest declares and is off when none is declared. Community
  Tokens declares `vouchedOnly` on by default (owner decision), so a new
  box serves only vouched accounts until the owner turns it off.

### 4. The connector listener

Shared calls never use `/v1`. Each running connector instance gets a
**connector listener**: an HTTP listener on `127.0.0.1` with a random port,
opened before the connector starts and closed after it stops. The connector
is launched with `--engine {engine_url}` pointing at it. `/v1`, its routes
and its clients do not change, so the design is additive.

- **Routes.** `GET /v1/models` lists only the shared models served now,
  with `Server: Pumas/<version>`. Each entry has only `id`, `object`,
  `created`, `owned_by`, `engine`, `capabilities` (narrowed to the allowed
  endpoints) and `context_length`. `ct-agent` passes entries on unchanged,
  so #316's other fields (`profiles`, `operations`, `unavailable`) are left
  out. The allowed endpoints of section 3 are routed. `GET /openapi.json`
  lists exactly those routes, and `OPTIONS` answers on them, because
  `ct-agent`'s engine detection probes both. Every other path gets 404 with
  the list of routes served. Model operations, artifacts, the served-model
  and capability lists, `/rpc` and the event streams do not exist on this
  listener.
- **Detection is not a call.** A body that fails to decode (detection sends
  a malformed `POST`) is refused with 400 before admission. Like the
  `openapi.json` and `OPTIONS` probes, it is never paused and never
  counted.
- **Key.** Every request must carry the per-launch key in the declared
  header. Requests without it get 401. Other local programs can connect,
  but they cannot pose as shared traffic, and they cannot skew usage.
- **Same serving path, its own origin.** Requests enter the same handlers
  and ADR 0014 pipeline stages as `/v1`, tagged with the connector's origin.
  They take a separate admission class with lower priority. Owner calls are
  admitted first, shared calls are counted per connector, and the idle rule
  and concurrency of section 3 are applied at admission. The gateway's body
  bounds apply.
- **Nothing left behind.** Shared results are returned inline only. A
  shared call writes no artifact, history entry or download.
- **Disclosure.** Responses name the model by its shared alias, never by
  its library id. The 2026-12-15 run showed llama.cpp's streamed chunks
  carrying the library path in `model`. Refusals to shared callers carry a
  code and a short reason with no local path, library id, or name of a
  model that is not shared.

**`ct-agent` needs one addition.** Today it sends no credential to the
engine. The owner's fork gains a sixth branch, `--engine-key-fd N` on
`enroll`, `configure` and `run` (macOS and Linux, like `--token-fd`). It
sends the key as `Authorization: Bearer` on every engine request, from both
detection's client and the relay's, and nowhere else. `status`, which takes
no `--engine` and probes the address saved at the last `configure`, never
gets the key, because that port may now belong to another program. Pumas
does not run `status`. The branch is proposed upstream with the other five.
The demo needs it, and there is no keyless mode.

### 5. Process ownership and status

- **One owner.** ADR 0014's process owner runs connectors. An instance is
  `(plugin, enrolment, version)`, with its own Pumas directory for
  `{config_path}`. Parent-death machinery, PID and identity records, and the
  stale-instance scan apply as for workers.
- **Start.** The connector starts when sharing is on, the notice is
  accepted, the box is enrolled, a shared model is being served, and at
  least one endpoint is allowed. Pumas
  opens the listener, then runs `run` with the current
  `--engine {engine_url}`, the token and key pipes, `--events json`, the
  policy flags and `--slots`.
- **Model changes.** `ct-agent` reads its model list only when it starts.
  When the set of shared models being served changes, Pumas runs
  `configure --model all --json` against the listener, then restarts `run`
  at the next moment with no shared call in flight.
- **Restart.** A process that ends with a `terminal` code (usage,
  configuration, an engine address refused, a refused or disabled box, a
  lock held by another run, a stop by a signal) is not restarted, and the
  status shows the code and the message. Neither is one whose last event
  is `stopped` with reason `already_serving`, even though it exits 0:
  another run already serves the box. Any other
  exit is restarted with exponential backoff and jitter, and the backoff
  resets after a run reaches `connected`. Reconnecting to the network after
  a dropped WSS connection is the connector's own job (`disconnected`
  carries `retry_in_ms`). Pumas does not restart a process for it.
- **Reconcile after a Pumas restart.** The old process died with Pumas. If
  a crash left one running, the stale-instance scan stops it from its
  identity record. `ct-agent`'s own lock refuses a second `run` on one
  configuration (a `stopped` line with reason `already_serving`, or exit 6
  when the configuration now names another box), so two can never serve one
  box. The new instance
  gets a new listener port and key, and `--engine` passes them for that
  run.
- **Stop and drain.** Pumas drives the drain, because it sees every shared
  call in flight at its listener. It closes listener admission, then waits
  for those calls to end. The generation lifetime sets no deadline, so the
  wait has none either, and the status lists what it waits on. Then it
  sends the drain signal (SIGTERM). Calls that reach `ct-agent` after
  admission closed are refused by Pumas at once, so `ct-agent`'s own drain
  has nothing of Pumas's left to wait for, and `--drain-timeout` keeps its
  default. The owner may stop at once instead, which cancels shared calls
  through the disconnect path and sends the abort signal. An incomplete
  drain is reported as incomplete, never as a clean stop. Quitting Pumas
  drains the same way.
- **Events.** Pumas decodes the event stream line by line at the process
  boundary:
  - The line length is bounded.
  - `v` must be in the manifest's supported set. Otherwise the instance is
    stopped, with both versions in the reason.
  - Within a supported version, fields the map does not name are ignored,
    because upstream adds optional fields. A malformed line is counted and
    becomes the last error. An unknown type is recorded as such.
  - Strings in `error` and `message` pass the gateway's redaction.

  Mapped onto Pumas's closed set, the events give the connection state
  (`starting`, `online` after `connected`, `reconnecting` with its retry
  time, `stopping`, `stopped` with its reason such as `drained` or
  `already_serving`), the engine and capabilities the connector detected,
  the last error, and the calls the connector refused itself. The map
  translates `call.endpoint`, which is a path such as
  `/v1/chat/completions`, to the endpoint names of section 1.
- **Status.** `get_connector_status` reports each instance:
  - its state: `off`, `starting`, `awaiting_confirmation`, `online`,
    `paused` with its reason, `reconnecting`, `stopped` or `failed` with
    its reason;
  - the box and its server;
  - the shared models and endpoints;
  - this session's calls by outcome, and tokens in and out;
  - the last error, with its code and time.
- **Usage totals.** The listener counts every shared call that reached
  Pumas: endpoint, shared alias, outcome, duration, and tokens from the
  pipeline's usage stage, never estimated. Calls the connector refused
  before Pumas saw them come from its `call` events with outcome
  `refused`, counted separately so nothing is counted twice. Totals per
  enrolment are persisted as counts only, and they are kept until the
  enrolment is removed.

### 6. Frontend projection

The frontend renders backend descriptors and status only. It computes no
idle state, capacity or eligibility.

- **Enrolment.** The owner enters the invite code (and a server where
  `serverOverride` allows). The backend checks the keychain, the notice and
  that a shared model is being served, then runs `enroll`. The view shows
  the confirmation code and its expiry from the `confirm` line, and tells
  the owner to type it on the network's page. It shows done when `enrolled`
  arrives and the token is stored. `confirm_timeout` and the other refusals
  show their reasons. Cancel stops `enroll`.
- **Sharing switch**, with the notice the first time and whenever it
  changes.
- **Model and endpoint picks**, listing only what the backend reports as
  eligible, with a reason for each item that is not. The tool-call switch is
  off by default.
- **Status**: the state with its reason, calls, tokens, the last error and
  the totals.
- **Contract.** Additive JSON-RPC methods: `get_connectors` (descriptors,
  install state and policy), `get_connector_status`,
  `start_connector_enrollment`, `cancel_connector_enrollment`,
  `accept_connector_notice`, `set_connector_sharing`,
  `set_connector_policy` and `remove_connector_enrollment`, plus the
  `/events/connector-updates` stream. Every refusal carries a reason. They
  join the desktop contract and the Electron allowlist.

### 7. Trust, licence and telemetry

- **Review.** Connector manifests are reviewed in this repository and
  compiled in, under ADR 0014 section 9's review rule for plugin manifests
  and downloads.
- **Licence.** `ct-agent` is AGPL-3.0. Pumas runs it as a separate process
  and talks to it only through argv, pipes, its event stream and HTTP. It
  never links, embeds or bundles it. The user's machine downloads or builds
  it. The install receipt and the GUI show the licence, the source
  repository and the exact commit, so the corresponding source of the
  running binary can always be found. Pumas's notices cover bundled code
  only, and no connector is bundled.
- **Managed download** (amended 2026-12-28, owner decision 6). Pumas
  installs the publisher's ready-made program, a `direct_download` source,
  from one https directory that the manifest names. For Community Tokens
  that is `https://communitytokens.org/dl/`. Pumas reads the directory's
  checksum file, downloads the asset with bounded sizes and times and no
  redirect to another host, and refuses it unless its SHA-256 matches.
  - The checksum and the program come from one origin. The check catches a
    broken or half-replaced download. It does not protect against a site
    that was taken over, which is why this ADR first ruled the path out. It
    is used now because the site is the network the user joins, and its own
    `install.sh` relies on the same check. A `github_release` source
    with checksummed releases is preferred once upstream publishes one.
  - The version is what the program answers to `ct-agent version`. A new
    program replaces the current one only once it has answered. The one
    before it stays, and the user can go back to it. Pumas asks the site
    only when an installed connector's page opens or the user asks, and
    never updates by itself.
  - The variants are Linux x86_64, macOS on Apple Silicon and Windows
    x86_64. A platform where the program has not been run with Pumas is
    `untested`: it is offered, with that reason shown.
- **Development source.** Building from source stays a choice beside the
  download. It began as a `git_source` on the owner's fork, installed by
  `source_build`. ADR 0014 allows that because upstream
  publishes no binary with the needed flags.
  - The declared ref is listed at its head and fetched by commit. It is an
    integration branch of the six feature branches that the fork pushes for
    this source (`pumas/integration`). The 2026-12-15 test branch was local
    and is never proposed.
  - Go is declared in `release.buildTools`. Its floor is the fetched
    `go.mod`'s `go` line, read at build time and not written in the
    manifest. The `toolchain` line is only upstream's preference, and
    reading it as required would act as a pin. Go is a host build tool that
    Pumas detects and explains, never installs.
  - The build runs with `GOTOOLCHAIN=local` (no toolchain download),
    `GOFLAGS=-mod=readonly` and `CGO_ENABLED=0`. `GOPROXY` is exactly the
    declared module proxy, with no `direct` fallback. `GONOPROXY`,
    `GOPRIVATE`, `GONOSUMDB` and `GOINSECURE` are cleared. `GOSUMDB=off`,
    so every module is checked against the commit's `go.sum` alone (the
    publisher's digests) and no undeclared origin is reached. `GOMODCACHE`,
    `GOCACHE`, `GOPATH` and the Go configuration directory are the build's
    own scratch directories, so nothing from the user's Go setup applies.
  - The receipt records the source as development, with the repository,
    commit, Go version and output digest. It is a recorded source, not a
    pin: a new head is a new install.
- **Telemetry.** `ct-agent` contains none. Talking to the network's gateway
  is its function, and the notice discloses it. Third-party telemetry stays
  disabled under ADR 0014's rule. Go's own telemetry uploads nothing unless
  someone enables it. The build's scratch configuration directory means a
  user's `go telemetry on` does not apply to it.
- **No isolation promise.** As in ADR 0014, the connector runs as the user
  with the child-environment allowlist, and it is trusted at the level of
  its review. What protects the owner is Pumas-side: the listener exposes
  only the shared surface, and the connector holds no other Pumas
  credential.

## Phases for the Community Tokens plugin

| Phase | Work | Exit criteria |
| --- | --- | --- |
| C0 | This ADR accepted; ADR 0014 phase 1 merged; #316 merged | Status Accepted |
| C1. Connector kind | `kind` and the `connector` section in the registry; the connector supervisor; secret pipes; the event decoder; the connector listener with its key, route list, origin tag and admission class; the new secret kind; the JSON-RPC methods | A test connector program, written for the tests, enrols, runs, reports events and stops under the supervisor, with focused tests for each refusal. The listener answers 401 without the key and 404 on every route outside the shared surface, serves `/openapi.json` and `OPTIONS` for the allowed routes only, refuses a malformed body with 400 without counting it, and lists only the allowed `/v1/models` fields. `/v1` fixtures are unchanged, a shared call is counted and lower in admission than an owner call, an empty endpoint set is refused with its reason, `already_serving` is not restarted, and a test build's in-memory store holds the token |
| C2. Community Tokens demo | The manifest with the development source; the fork's `--engine-key-fd` branch; enrolment, sharing switch, model picks and status in the GUI; the owner-active pause; drain on stop; usage totals | In the Pumas GUI, on Xvfb with scratch home and keychain, against a local `ct-gateway` with an invite: the confirmation code is shown, confirming through the gateway's enrolment API completes enrolment, and the token is found only in the store. A consumer chat call through the gateway is answered by a model Pumas serves, and status shows it with its tokens. An owner request pauses sharing: the shared caller gets `box_busy`, and the GUI shows `owner_active`. A Pumas restart comes back online on a new port. Stopping drains a call in flight. Nothing leaves loopback |
| C3. Device idle and capacity | ADR 0015 phase 0's report with its process-list fact; the device-busy pause, read at admission and on pressure events; concurrency from `request_capacity` | Fixtures: a foreign compute process on a shared model's device pauses with `device_busy`, a graphics-only client does not, free memory below one more request pauses where the estimate exists, an unobservable device pauses with its reason, and admitted shared calls never exceed free slots |
| C4. Upstream release | Upstream publishes checksummed releases with the needed flags; the manifest's `github_release` source gets its floor | The managed download installs, verifies and passes C2's run. The development source is removed in a manifest update |

C2 is the demo. Agent runs stay headless and isolated. A run on the owner's
real desktop and keychain is the owner's.

## Design admission

- **New permanent mechanisms:** the `connector` manifest section, the
  connector supervisor, the event decoder and the connector listener. The
  deletion test holds. Without the listener, shared traffic is the owner's
  traffic on `/v1`, with no priority, policy or count. Without the
  supervisor, each network brings its own lifecycle code.
- **Representative changes:**

  | Change | Touches |
  | --- | --- |
  | Add another network whose agent fits the section | One manifest |
  | Change what is shared | Settings only |
  | Upstream releases `ct-agent` | The manifest's sources |
  | A network needs an endpoint Pumas lacks | A gateway route first (a Pumas change), then the manifest |

- **Authority.** The sharing policy has one owner, the backend. The
  connector's flags and saved configuration are projections of it, and the
  listener enforces it. Process lifecycle stays with ADR 0014's owner,
  secrets with ADR 0016's store, and device facts with ADR 0015's report.

## Alternatives considered

- **Point the connector at `/v1`.** Rejected. Shared calls would look like
  the owner's, and they would reach model operations, artifacts and every
  model, with no priority and no count.
- **A path prefix or header on the main listener** (`/connectors/<id>/v1`,
  or a marker header). Rejected. `ct-agent` accepts no path in `--engine`.
  The main listener also carries `/rpc` and the event streams. And a header
  on an unkeyed listener proves nothing about who sent the call.
- **A Unix socket for the listener.** Rejected for now. `ct-agent`'s engine
  client dials TCP loopback only. A connector that supports sockets may get
  that transport later through the same section.
- **Attribute clients by peer process instead of a key** (from the TCP
  connection's owning process id). Not chosen as the primary mechanism. It
  needs per-OS connection tables and races with port reuse, while a key is
  one header. It remains possible as defence in depth.
- **Stop the connector whenever the owner is active.** Rejected. Each pause
  would drop the network connection and its reconnect, and the network has
  no way to be told a box is draining. Closing admission at the listener is
  immediate and reversible.
- **Utilization or memory thresholds for "busy".** Rejected as flat limits.
  Process lists and placement fit are facts. Utilization cannot be credited
  to Pumas or to someone else without a threshold.
- **Keep the token in `config.json`, or in the environment.** Rejected by
  ADR 0016 and by the fork's ADR 0021 for `ct-agent`.
- **Model connectors as backends.** Rejected. A backend is something Pumas
  calls. A connector calls Pumas, needs a lasting credential, and serves
  strangers.

## Risks

- **The fork may not land upstream.** The development source keeps working,
  but each upstream change means rebasing the fork. Agreeing with upstream
  on the six branches is the owner's step.
- **Paused boxes still receive calls.** The relay has no draining frame, so
  the network's gateway routes to a paused box and gets 503. Its unified route
  fails over on 5xx with a replica cooldown, a call that names the box
  directly does not, and a `paused` frame upstream
  would be better. The owner chose to ask upstream for it (decision 3).
- **`engine_lost` is late.** `ct-agent` notices a lost engine only on the
  next call. Pumas knows its own listener's state, so its status is not
  late.
- **Strangers' inputs reach runtimes.** Runtimes parse untrusted prompts,
  images and audio. Pumas makes no isolation promise, the notice says so,
  and endpoints and models are opt-in.
- **Model churn restarts the connector** when the owner swaps served
  models, because `ct-agent` reads models only at start. An upstream reload
  would remove it.

## Consequences

- Pumas can share its served models with a network without giving up
  priority, privacy defaults or control of its gateway.
- `/v1` and every existing contract are unchanged. The new methods, the
  secret kind and the manifest kind are additive.
- A second network that fits the section needs one manifest.
- The owner maintains a fork of `ct-agent` until upstream ships the branches
  and checksummed releases.

## Owner decisions (2026-12-16)

1. **Owner activity.** Every generation on `/v1` counts as the owner's, and
   sharing resumes the moment none is in flight, with no quiet period. No
   sharing hours for now. They can be added later as an additive setting.
2. **Graphics-only GPU use.** A game or video playback does not pause
   sharing. Detecting it would need a utilization threshold, which this ADR
   rejects. The owner pauses sharing by hand when needed.
3. **Upstream asks.** `--engine-key-fd`, a `paused` relay frame and a
   model-list reload are proposed to Community Tokens in the same issue as
   the fork's branches. The issue is opened only after the owner has seen
   the plugin working in Pumas.
4. **Videos.** Shared video generation is not offered for now. It is
   revisited once a result path leaves nothing on disk.
5. **Vouched-only.** `--vouched-only` is on by default, and the owner can
   turn it off.
6. **Ready-made downloads (2026-12-28).** Pumas installs `ct-agent` from the
   network's own `/dl/` path, on Linux, macOS and Windows, instead of
   building it with git and Go
   ([#501](https://github.com/MrScripty/Pumas-Library/issues/501)).

## Appendix A: Community Tokens manifest

The manifest's pull request checks flags and fields against the fork's head
and records the result as evidence. `--engine-key-fd` is the sixth branch.

```json
{
  "manifestVersion": 1, "kind": "connector",
  "id": "community-tokens", "displayName": "Community Tokens",
  "description": "Share models Pumas serves with the Community Tokens network",
  "icon": "share", "maintainer": "upstream",
  "license": {"spdx": "AGPL-3.0-only",
              "source": "https://github.com/economyofwisdom/communitytokens.org"},
  "release": {
    "sources": [
      {"id": "fork-dev", "kind": "git_source", "installer": "source_build",
       "repo": "MrScripty/communitytokens.org", "ref": "pumas/integration",
       "build": {"tool": "go", "package": "./cmd/ct-agent",
                 "moduleProxy": "https://proxy.golang.org", "sumdb": "off"}}
    ],
    "buildTools": [{"tool": "go", "minVersion": {"from": "go.mod", "directive": "go"}}],
    "acquisitionConsumer": "connector.community-tokens",
    "entry": {"linux": "ct-agent", "macos": "ct-agent"}
  },
  "variants": [
    {"id": "linux-x86_64", "os": "linux", "arch": "x86_64",
     "source": "fork-dev", "qualification": "qualified", "evidence": "community-tokens-linux-x86_64"},
    {"id": "linux-aarch64", "os": "linux", "arch": "aarch64",
     "source": "fork-dev", "qualification": "planned",
     "reason": "Pumas ships no Linux aarch64 build yet"},
    {"id": "macos-arm64", "os": "macos", "arch": "aarch64",
     "source": "fork-dev", "qualification": "planned",
     "reason": "Qualified once CI on Apple Silicon runners records its evidence"},
    {"id": "windows", "os": "windows", "qualification": "out_of_scope",
     "reason": "Community Tokens publishes no Windows ct-agent"}
  ],
  "connector": {
    "network": {"id": "community-tokens", "displayName": "Community Tokens",
                "homepage": "https://communitytokens.org",
                "defaultServer": "https://communitytokens.org", "serverOverride": true,
                "discloses": ["box_name", "engine_name_version", "model_names_capabilities",
                              "per_call_counts_timings"]},
    "endpoints": ["chat", "images", "speech", "transcriptions", "videos"],
    "secrets": [
      {"id": "box_token", "persistence": "keychain",
       "obtain": {"command": "enroll", "type": "enrolled", "field": "/box_token"},
       "deliver": {"fd": ["--token-fd", "{fd}"]}},
      {"id": "engine_key", "persistence": "per_launch",
       "deliver": {"fd": ["--engine-key-fd", "{fd}"]}}
    ],
    "engineAuth": {"header": "Authorization", "scheme": "Bearer", "secret": "engine_key"},
    "commands": {
      "enroll": {"args": ["enroll", "{invite_code}", "--server", "{server_url}",
                          "--engine", "{engine_url}", "--model", "all",
                          "--allow-endpoints", "{allowed_endpoints}",
                          "--no-save-token", "--json", "--config", "{config_path}"],
                 "secrets": ["engine_key"]},
      "configure": {"args": ["configure", "--engine", "{engine_url}", "--model", "all",
                             "--allow-endpoints", "{allowed_endpoints}",
                             "--json", "--config", "{config_path}"],
                    "secrets": ["engine_key"]},
      "run": {"args": ["run", "--engine", "{engine_url}",
                       "--allow-endpoints", "{allowed_endpoints}",
                       "--config", "{config_path}"],
              "secrets": ["box_token", "engine_key"]}
    },
    "controls": {
      "concurrency": {"args": ["--slots", "{concurrency}"], "max": 2},
      "allowTools": {"args": ["--allow-tools"]},
      "vouchedOnly": {"args": ["--vouched-only"], "default": true}
    },
    "events": {"args": ["--events", "json"], "stream": "stdout", "format": "jsonl",
               "version": {"field": "/v", "supported": [1]}, "type": "/type",
               "map": {"starting": "starting", "connected": "online",
                       "engine_detected": {"to": "engine_detected", "engine": "/engine",
                                           "capabilities": "/capabilities"},
                       "disconnected": {"to": "reconnecting", "retryInMs": "/retry_in_ms"},
                       "engine_lost": "engine_lost",
                       "call": {"to": "call", "outcome": "/outcome",
                                "endpoint": {"field": "/endpoint", "paths": {
                                  "/v1/chat/completions": "chat",
                                  "/v1/images/generations": "images",
                                  "/v1/audio/speech": "speech",
                                  "/v1/audio/transcriptions": "transcriptions",
                                  "/v1/videos": "videos"}}},
                       "shutting_down": "stopping",
                       "stopped": {"to": "stopped", "reason": "/reason",
                                   "terminalReasons": ["already_serving"]},
                       "error": {"to": "error", "code": "/error", "message": "/message"}}},
    "results": {"type": "/type", "confirm": {"type": "confirm", "code": "/confirm_code",
                                             "expiresAt": "/expires_at"},
                "terminal": ["usage", "not_enrolled", "config_invalid", "engine_address",
                             "token_refused", "box_disabled", "confirm_timeout", "locked",
                             "stopped"],
                "retry": ["engine_unavailable", "model_unavailable", "gateway_unreachable",
                          "gateway_refused", "internal"]},
    "stop": {"drain": {"signal": "SIGTERM"}, "abort": {"signal": "SIGINT"}}
  }
}
```

`videos` is declared because `ct-agent` relays it. Section 3 keeps it from
being offered, and by the owner's decision it stays unoffered even once
Pumas has a shared route for it.
