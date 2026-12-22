# Plugin Manifests

Each `<id>.json` here is the manifest of one plugin Pumas ships. The
inference backends are Ollama, llama.cpp, ONNX Runtime, Torch, trellis.cpp,
Strata and Basalt; the one connector is Community Tokens. A manifest is the
single authority for its plugin's identity, release sources, storage names,
platforms and, by kind, its worker modes, serving adapter, model formats,
placement and presentation
([ADR 0014](../../docs/adr/0014-inference-backend-plugin-system.md), section 1)
or its connector section (ADR 0017, section 1).

## How they are used

- `pumas-rpc` compiles these files into the build
  (`rust/crates/pumas-rpc/src/plugins/`) and builds the plugin registry from
  them at startup. `basalt.json` is compiled in only where Basalt is
  distributed (the `basalt` feature on Linux x86_64).
- The registry, schema and decoder live in `pumas-core`
  (`rust/crates/pumas-core/src/plugins/`). The library-only build carries no
  manifests.
- A launcher root's `launcher-data/plugins/` copy is not read. Editing a file
  there changes nothing.

## Schema

- `manifestVersion` is required; this Pumas reads version `1`. `kind` is
  `inference_backend` (the default) or `connector`. Each kind has its own
  sections; a manifest that carries a section of the other kind is refused
  with a reason that names it.
- Unknown fields are rejected at every level, and cross-field rules are
  checked: every endpoint belongs to a declared task, controls name declared
  modes, `planned` and `out_of_scope` variants give a reason, `qualified`
  variants name their evidence record, macOS variants are Apple Silicon only,
  and ids, modes and aliases are unique across plugins.
- Evidence records are committed in `evidence/<id>.json`. The variants
  qualified before manifests cite `legacy-platform-qualification`, the
  platform table copied from `process_owner.rs`.
- `legacy` holds the deprecated `get_plugins` fields verbatim. Nothing reads
  them for behavior, except that `check_plugin_health` probes
  `legacy.connection.healthEndpoint` and `call_plugin_endpoint` takes its
  endpoint names and request templates from `legacy.api`. Those paths must
  start with `/`, and the methods are `GET` or `POST`.
- `presentation.engineImage` names an image the frontend ships in
  `frontend/public/`; without one the calm shell draws a monogram.
  `presentation.engineImageDark` optionally names a second shipped image the
  shell shows on the dark theme instead, for a mark whose colours suit only a
  light background. It needs an `engineImage`.

## Connectors

A `connector` (ADR 0017) is a supervised outbound process that exposes models
Pumas serves to an outside network. It is never an inference backend: the
registry's engine lookups, `get_plugins`, `get_plugin`, the runtime provider
list and the engine choices leave it out, and `get_connectors` lists it.

- Its `connector` section replaces `worker` and `adapter`. A connector
  manifest with `worker`, `access`, `adapter`, `models`, `placement` or
  `pipeline`, or without `connector`, is invalid; so is an inference backend
  with `connector`.
- `network` names the network, its default gateway, whether the user may name
  another (`serverOverride`) and what its operator receives (`discloses`).
  It may also say how to get the code `enroll` takes as `{invite_code}`: the
  page that issues it (`enrollUrl`, an https URL), what the network calls it
  (`enrollCodeLabel`) and a few short steps (`enrollSteps`, one line each).
  Each is optional; the Sharing view shows generic wording without them.
- `endpoints` come from the closed set `chat`, `images`, `speech`,
  `transcriptions` and `videos`. An endpoint without a Pumas gateway route is
  never offered, and shared video is never offered; `get_connectors` says why.
- `commands` (`enroll`, `configure`, `run`) and every other `args` are
  argument vectors, never shell text. Templates use only `{engine_url}`
  `{config_path}` `{server_url}` `{invite_code}` `{shared_models}`
  `{allowed_endpoints}` `{concurrency}` and, only in a secret's `deliver.fd`,
  `{fd}`. A command's `secrets` name declared secrets. Pumas runs
  `configure` against its connector listener before every `run`, so `run`
  names no engine; when the shared models change it updates only the
  listener, whose `/v1/models` the connector polls; Pumas does not signal
  it to reload.
- `secrets` are `keychain` (stored in the OS keychain store, with the command
  and JSON pointer they are `obtain`ed from) or `per_launch` (generated for
  each launch). Each is delivered on its own pipe (`deliver.fd`), never on
  the environment. `{fd}` is a descriptor number from 3 on macOS and Linux,
  and on Windows the value of an inherited pipe handle, inheritable only
  while that connector is created. `engineAuth.secret` names a
  `per_launch` secret.
- `controls` (`concurrency` with its `max`, `allowTools`, `vouchedOnly`) emit
  arguments. A switch is off unless it declares `"default": true`.
- `events` map the connector's JSON-lines event types to Pumas's closed event
  set; each Pumas event carries only its own fields. `results` lists which
  error codes need the user and which may be retried; `stop` names the drain
  and abort signals. `stop.drain.windowsEvent` (only `CTRL_BREAK_EVENT`)
  is the console event that drains it on Windows, where it runs in a
  console process group of its own; a connector with a Windows variant that
  is not `out_of_scope` must declare it, and an abort may not, since a
  Windows abort ends the process tree. If a connector has not exited 10
  seconds after its drain or abort, Pumas stops its process tree (SIGTERM
  to the group, then SIGKILL, on macOS and Linux; the Job ends on Windows),
  and a drained stop reports `killed_at_stop_bound`.
- A connector without published releases builds from a `git_source` (a
  github.com `repo` and `ref`, with `build.tool` `go`, a `package`, one
  `moduleProxy` and `sumdb: "off"`) with the `source_build` installer, and
  declares Go in `release.buildTools` with its floor read from the fetched
  `go.mod`'s `go` line, never written in the manifest. No other tool or host
  is accepted.

## Changing a manifest

A manifest is reviewed like code. The agent review of a pull request that
touches a manifest or a worker program checks its download sources, its
checksums or digests, and its launch commands (ADR 0014, section 9).

The registry test (`cargo test -p pumas-rpc --bin pumas-rpc plugins::`)
decodes every file here strictly and checks that what the registry projects
is what Pumas served before manifests, and that a connector never appears as
an inference backend. CI fails on any violation; at run time
a defect disables only that plugin, with its reason.

A new plugin still needs the code its adapter tier requires (ADR 0014,
section 4); a manifest alone does not make a runtime work.
