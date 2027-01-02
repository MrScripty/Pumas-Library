# Plugin Manifests

Each `<id>.json` here is the manifest of one plugin Pumas ships. The
inference backends are llama.cpp, ONNX Runtime, Torch, trellis.cpp, Strata
and Basalt; the one connector is Community Tokens; the remote
providers are OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama Cloud and
Community Tokens' gateway. A manifest is the
single authority for its plugin's identity, release sources, storage names,
platforms and, by kind, its worker modes, serving adapter, model formats,
placement and presentation
([ADR 0014](../../docs/adr/0014-inference-backend-plugin-system.md), section 1)
or its connector section (ADR 0017, section 1), or its remote section
([ADR 0018](../../docs/adr/0018-remote-providers-access-policy.md), section 3).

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
  `inference_backend` (the default), `connector` or `remote_provider`. Each
  kind has its own sections; a manifest that carries a section of another
  kind is refused with a reason that names it.
- Unknown fields are rejected at every level, and cross-field rules are
  checked: every endpoint belongs to a declared task, controls name declared
  modes, `untested`, `planned` and `out_of_scope` variants give a reason,
  `qualified` variants name their evidence record, macOS variants are Apple Silicon only,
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

## Tier 1 servers

An `openai_compatible` adapter with no `custom` part is a Tier 1 server: an
upstream program that already speaks the OpenAI API, run from a managed
Python environment. It needs no adapter code; see
[`docs/runtimes/vllm-sglang.md`](../../docs/runtimes/vllm-sglang.md).

- `worker.launch` is required for this tier and refused for any other. It
  gives `pythonModule`, the `args` (which may use only `{model_dir}`,
  `{alias}`, `{host}` and `{port}`, and must pass the first, second and last
  of these), and the `env` the server starts with. `env` may not set
  `PATH`, any `LD_*`, `DYLD_*` or `PYTHON*` variable, or any of the
  telemetry and Hub opt-outs every owned runtime gets. It also
  gives the `readiness` paths (`health`, `models`) and an optional
  `memoryFraction` (`args` with `{value}`, and the `headroom` kept free on a
  GPU, and optionally on the CPU, as a `fraction` below 1 and `bytes`,
  whichever is larger).
- `worker.launch.toolCalls` and `worker.launch.reasoning` (optional) declare
  the server's output parsers. Each gives the `args` that pass a parser
  (`{value}` and nothing else), ordered `rules`, and `otherParsers`: names a
  preset may choose that no rule selects. A rule names its `parser` and at
  least one fact the model must have: `modelTypes` or `architectures` from
  its `config.json`, or `chatTemplateContains`, text its chat template must
  contain. Every fact a rule names must hold, and the first rule that
  matches wins. Parser names are ASCII letters, digits, `_`, `.` and `-`,
  at most 64 characters: each becomes a preset choice id.
  Each kind becomes a preset option (`tool_call_parser`,
  `reasoning_parser`), so `placement.presetOptions` may not use those ids.
- `placement.controls.<control>.args` renders the control's value
  (`{value}`), for example `--max-model-len {value}`.
- `release.builds` lists the builds a release installs as, each with an `id`
  (it becomes the listed tag `{release}+{id}`), its `source`, its
  `deviceModes`, its `device` (`cuda` or `cpu`), its `preload` libraries
  (file names in its environment's `lib`), its `arch`, and its
  `hostPrograms`: programs the host owns that the build runs, such as the
  CUDA compiler. Each names the `program`, its `purpose`, what it is
  `providedBy`, the `homeVariables` whose `bin` holds it (variables owned
  runtimes inherit; the first one set is the only place searched) and the
  absolute `directories` searched after `PATH` when none is set. An
  install is refused before it downloads anything, and a launch is refused,
  when one is missing; Pumas never installs them.
- Each build's source is `python_index` with `venv: true`, a `project`, its
  `indexes` and the `artifactOrigins` that every resolved wheel must come
  from. Every URL is `https`. An origin is a normalized URL ending in `/`.
  A wheel is checked against it by host, port and path. A `github_release` source may instead carry a
  `project` and an `asset` wheel pattern (`*` and `{arch}`). The release's
  wheel is then verified against GitHub's SHA-256, and pip resolves its
  dependencies from the indexes. `allowPrereleaseDependencies` lets pip
  choose prerelease dependencies, for a project that installs that way
  upstream.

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
  `otherCodes` names, by their `prefix`, codes of the network that do not
  belong in that field, each with a `reason` that says where it goes; one is
  refused before anything is sent. `enrollCommands` declares the commands the
  page shows with the code in them: the words `before` the code, and the
  `serverVariable` or `serverFlag` that names a server. Pumas then accepts a
  whole pasted command, reads its code and server, and never runs it.
  `enrollHints` adds what to do to a refusal of the network.
  `links` names pages of the network's site by `label` and `path`. The Sharing
  view shows them after a link to `homepage`, on the server the box is
  enrolled with, else on `defaultServer`. A path with `{box}` is about this
  computer and shows once it is enrolled.
  Each is optional; the Sharing view shows generic wording without them.
- `presentation.image` optionally names the connector's mark, an `.svg` or
  `.png` the frontend ships in `frontend/public/`. `presentation.imageDark`
  names one for the dark theme, and `presentation.credit` is one line
  crediting the mark's owner and licence, shown with it. Without an image
  the Sharing view draws a monogram. A third-party mark ships with a
  `<name>.LICENSE.txt` beside it that records its SHA-256; the release
  notices include that file.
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
  set; each Pumas event carries only its own fields. `reconnecting` may carry
  the connector's `reason` (why the connection ended, shown in the status)
  and `tokenRefused` (a boolean that is true when the network refused the
  box token). `notice` is something the network says to this box; `updateCodes`
  lists the codes of those about an update, which the user makes in Pumas.
  `results` lists which error codes need the user and which may
  be retried, and `tokenRefused` the terminal codes that mean the network
  refused the box token; for those the status tells the owner to remove the
  enrolment and enrol again. `stop` names the drain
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
- A connector with published releases installs from a `github_release`
  source with the `release_binary` installer. The source names the
  release's checksum file (`checksums`, such as `SHA256SUMS`), and each
  variant that installs from it names its `asset`, upstream's file name for
  that platform. An asset is installed only when its SHA-256 matches the
  digest GitHub publishes for it and the checksum file's line for it. Every
  release is listed, prereleases included (`list_connector_versions`), and
  any of them installs (`install_connector` with a `version`).
- A connector whose publisher offers ready-made programs on its own site
  installs from a `direct_download` source, also with the `release_binary`
  installer. `baseUrl` is the one https directory its files are in: no other
  host, scheme or port is reached, not even through a redirect. `checksums`
  names the site's checksum file; `versionHeader` optionally names the
  response header that says which version the site offers, and `notices` the
  license files kept beside the program. A variant names its `asset`, as for
  a release. The checksum file comes from the same site as the program.
  It catches a broken or half-replaced download. It does not protect
  against a site that was taken over: whoever can change the program there
  can change the checksum too. Prefer a `github_release` source where the
  publisher has one.
- `release.versionArgs` make the installed program print its version and
  exit (`["version"]`). Every install then has to start and answer before
  it replaces the one that runs, and its answer is the version Pumas shows.
- An `untested` variant is offered and runs like a `qualified` one, and its
  `reason`, what has not been tested on that platform, is shown before the
  install. Only a connector may have one.
- Several variants may target one host. Pumas uses the first `qualified`
  one, in manifest order, else the first `untested` one, else the first. The
  offered variants of other sources stay the user's choice
  (`install_connector` with a `source`), so a connector lists its ready-made
  program before the source build.

## Remote providers

A `remote_provider` (ADR 0018) is a cloud service whose models Pumas
describes. Nothing is installed or launched for it, so it has no `license`,
`release`, `variants` or `storage`, and it is never an inference backend. Its
manifest says where the provider's model list and prices are and how to read
them. It never holds a model name, a fact about a model or a price.

- `id` is the prefix of every model id (`openrouter:<provider's id>`). It may
  not be the name of a library folder such as `llm`.
- `remote.baseUrl` is a bare `https` origin, the only place the credential
  goes. `baseUrlOverride` lets the owner name another origin of the same
  service. `terms`, `privacyPolicy`, `keysUrl` and the `notice` lines are
  shown before the provider is turned on.
- `remote.sharedNetwork` is for a provider whose models run on the computers
  of a network's members: the `network.id` of the connector that shares models
  with that network. A model of such a provider is never offered to a
  connector, so a request cannot go round in a loop.
- `remote.credential` names the `header` that carries the key, the `scheme`
  before it, and an `env` variable that is read when no key is saved.
  The variable may not be one that holds another secret or another
  provider's key.
  `remote.headers` are fixed request headers; one that carries a credential
  or names the app or the user to the provider is refused.
- `remote.catalog` gives the `path`, `query`, `pagination` and JSON pointers
  (`fields`) of the model list, and whether it needs the key. A field with no
  pointer stays absent. When the list needs no key, `availabilityProbe` names
  an authenticated read that shows whether the key works.
  `fields.thinking` is for a list that says whether a model can answer without
  thinking first: the model's `list` of settings must hold `value`, and the flag
  at `always` must be `false`. Where either is missing, nobody knows.
- `remote.pricing.source` is `catalog` (fields of the model list),
  `price_list` (a published Markdown or HTML page) or `free` (the provider
  charges nothing for any model, with `termsUrl`, the page where it says so).
  `remote.currency` is the currency of prices. A price list is read by its
  `rows` (which table, which column is which unit, how a row joins a model),
  or by the family adapter when `adapter.custom.parts` has `price_list`. A
  row with a qualifier the manifest does not declare is not read.
  `rows.scaleText` is the page's own sentence that prices are per
  `rows.perTokens` tokens, and a condition's `statedIn` is the page text that
  states it; when the page no longer says so, those prices are not read.
  `unclear` lists price fields whose unit the provider does not state
  clearly; they are left unread with that reason, and input or output that
  holds more than text has no upper bound with them. `reductions` lists fields
  that can only make a request cheaper. A price field that is in none of these
  lists leaves every request for the model without an upper bound.
  `exceptions` names kinds of models (a `value` in one of the entry's lists)
  whose prices, or some `fields` of them, are in another unit, such as speech
  models priced per character; those are left unread too.
  `unasked` finds the models that do paid work no request asks for or can turn
  off, such as a web search before every answer, with the `reason` a caller is
  told. In a catalog they are the entries that have a price in `field` and the
  `value` in one of their lists; in a table of `rows`, those with the word
  `value` in one of its `ignoreColumns`, and models without a row whose id is
  that of such a row with `-` and more behind it. A price that is one of the
  `dynamic` values means the same: the provider passes the request on. Such a
  request has no upper bound, whatever price the owner enters.
- `remote.dataControls` are the provider's request fields that limit how it
  handles data, offered as owner settings.
- `remote.priceCap` is the request `field` that makes the provider refuse to
  charge more than a price, and the price `units` it takes, each `per` so many.
  Pumas sets it to the prices a request was reserved at.
- `adapter.tier` is `openai_compatible` or `custom`, with the API `family`.
- `pipeline.errors` maps the provider's statuses (and, where one status has
  several meanings, text in the body) to a state of the provider and a fixed
  reason. `pipeline.requestErrors`
  says, with a `code`, what a status means for one request to a model where
  that is not about the provider: a refused prompt does not make the provider
  unavailable. A status neither names is read as HTTP defines it. The
  provider's own message is shown to the owner only, and only when it holds no
  part of the key.
- `pipeline.modelLimit` is for a provider whose 429 says whose limit was
  reached. `source` points to the name of the limit in the body, and `ofModel`
  lists the names that count each model by itself. When no limit is named,
  something at `upstream` means that a company which runs the model refused, and
  not the provider. Only such an answer pauses the one model. Any other pauses
  all of the provider's, so list only what its documents say.
- `pipeline.usage.cost` is where the `usage` of an answer says what the
  request cost. `pipeline.usage.ownAccount` is for a provider that can use the
  owner's own account with a model's host: where its `flag` is `true`, the
  `cost` there is added, and without one the reservation stays charged.
  `pipeline.requestId` is the response `header` or the
  `pointer` in the answer that holds the provider's id of the request.
- `pipeline.request` says, by endpoint, how requests differ from the family's:
  `defaults` for fields the caller left out, such as one that turns off what
  the owner's account adds to each request and is charged for (they must cost
  nothing by themselves), fields to `rename`, and `fields`
  the provider takes beyond the family's that cost nothing by themselves and
  select no other model. A field that is in neither list can be sent by the
  owner only, and makes the cost of the request unbounded, so it cannot be
  paid from a budget. `noThinking` holds those of the `fields`, with their
  values, that ask a model not to think. They are sent for a shared caller who
  wants that, only to models for which `fields.thinking` says that they can do
  without.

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
