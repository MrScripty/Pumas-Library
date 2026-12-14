# ADR 0014: Inference backends are plugins described by data

Status: Proposed (2026-12-14). The owner asked for a plugin system that makes
new inference backends easy to add (vLLM, SGLang, and hardware- or
model-specific runtimes such as Strata, stable-diffusion.cpp, TensorRT-LLM,
MLX on macOS, and ROCm builds later). It will be built on a dedicated plugin
branch. Nothing in it is implemented yet.

On acceptance this ADR would amend:

- [ADR 0001](0001-onnx-runtime-provider-model.md). Provider behavior moves
  from Rust constructors to manifests, and its consequence "adding a provider
  requires coordinated core, RPC, frontend, and manifest contract work" is
  replaced.
- [ADR 0002](0002-torch-image-provider-protocol.md). The private Torch
  protocol becomes the general Pumas provider protocol. The split between the
  public facade and the private protocol stays.
- [ADR 0009](0009-onnx-runtime-downloaded-runtime.md). Its "Host form"
  (`pumas-rpc --onnx-host`) is replaced by a separately distributed host
  program. Its version management, execution-provider, CUDA, telemetry and
  refusal decisions stay.

It builds on [ADR 0005](0005-modality-primitives.md) (capabilities follow
declared modalities), [ADR 0007](0007-model-declarations.md) (Pumas reads
declarations and holds no per-model code) and
[ADR 0010](0010-video-and-3d-modalities.md) (artifacts and long-running
generation).

Affected boundaries:

- `pumas-core`:
  - `providers/` (`ProviderBehavior`, `ProviderRegistry` and the
    provider-named enums);
  - `models/runtime_profile.rs` (`RuntimeProviderId`, `RuntimeProviderMode`);
  - `config.rs` (`AppId`);
  - `plugins/` (`PluginConfig`, `PluginLoader`);
  - `serving/` (placement, run options);
  - `runtime_profiles/` (launch specs, launch strategy, the platform
    qualification table in `process_owner.rs`);
  - `models/inference_defaults.rs`;
  - `onnx_runtime/`.
- `pumas-app-manager`: `version_manager/installer.rs` (`NativeRuntime`) and
  `installer/*`.
- `pumas-rpc`:
  - `handlers/serving*.rs` and `openai_gateway*.rs`;
  - `handlers/model_operations*`;
  - `onnx_host.rs` and the `--onnx-host` flag;
  - the `inference-plugins` feature;
  - a new gateway namespace for native passthrough
    (`/v1/providers/<plugin>/<profile>/...`), additive;
  - the desktop contract export.
- `torch-server/`.
- `launcher-data/plugins/*.json` and its README.
- The frontend provider descriptors and the calm engine view.
- The contracts:
  - [torch-provider-protocol.md](../contracts/torch-provider-protocol.md),
    generalized;
  - [generation-lifetime.md](../contracts/generation-lifetime.md);
  - [model-operations-v1.md](../contracts/model-operations-v1.md) (no change
    to its public shape).

## Context

### What a backend is today

ADR 0001 introduced a provider model. A backend is:

- a variant of the closed `RuntimeProviderId` enum
  (`pumas-core/src/models/runtime_profile.rs`) and its modes in
  `RuntimeProviderMode`;
- a `ProviderBehavior` built by a Rust constructor in
  `pumas-core/src/providers/mod.rs` (`ollama`, `llama_cpp`, `onnx_runtime`,
  `basalt`, `torch`, `trellis_cpp`) and registered in
  `ProviderRegistry::builtin()`. The behavior declares:
  - provider and device modes;
  - artifact formats;
  - `ServingTask`s and `OpenAiGatewayEndpoint`s;
  - launch kinds and managed launch strategies;
  - the managed app id, base port, refusal messages and path segment;
  - model-id and alias policies;
  - serving adapter kind, placement policy, unload behavior;
  - and capability flags.

  Shared code queries it through `supports_*`;
- an `AppId` variant (`pumas-core/src/config.rs`) and, for native archives, a
  `NativeRuntime` variant in
  `pumas-app-manager/src/version_manager/installer.rs`, matched for asset
  selection, extraction layout, entry path and the persisted acquisition
  consumer name;
- a partial JSON manifest in `launcher-data/plugins/<id>.json`. It holds
  identity, display, `installationType`, connection port and health path,
  version filter, supported formats, Python config, stats endpoints and panel
  layout. `PluginLoader` reads it from the launcher root at runtime for
  presentation (`get_plugins`), not for behavior;
- a serving handler (`pumas-rpc/src/handlers/serving_<provider>.rs`) and
  gateway and model-operation adapters (`openai_gateway*.rs`,
  `handlers/model_operations/`);
- an installer (`installer/llama_cpp_cuda.rs`, `onnx_cuda.rs`,
  `onnx_runtime_wheels.rs`, `torch.rs`, `torch_wheels.rs`, `python_index.rs`,
  the native archive path and `native_links.rs`);
- labels and some special cases in the frontend.

Several closed enums name providers rather than capabilities:

- `ProviderBinaryLaunchTarget` (`TorchServe`, `OllamaServe`,
  `LlamaCppRouter`, `LlamaCppDedicated`, `OnnxHost`, `BasaltServe`,
  `TrellisServe`);
- `ProviderServingAdapterKind` (one variant per provider);
- `ProviderServingPlacementPolicy` (`ProfileOnly`, `LlamaCppRuntime`,
  `BasaltDedicated`);
- `ProviderUnloadBehavior` (`TorchSlot`, `ProviderApi`, `RouterPreset`,
  `SessionManager`, `DedicatedProcess`).

`ProviderLaunchKind::InProcessRuntime` and
`ProviderInProcessRuntimeTarget::OnnxRuntime` remain from ADR 0001. No
provider declares them since ADR 0009, but `launch_strategy.rs`,
`launch_specs.rs`, `state_runtime_profiles.rs` and `handlers/runtime_profiles.rs`
still match on them.

### What adding a backend has cost

| Backend | PR | Files | Lines added |
| --- | --- | --- | --- |
| trellis.cpp | #198 (merged) | 56 | +4,696 |
| Basalt | #173 (merged) | 82 | +2,223 |
| stable-diffusion.cpp | #235 (open, draft) | 63 | +7,095 |
| Strata | #236 (open) | 53 | +5,717 |

Each of these touched the provider enum, the provider registry, launch specs,
launch strategy, the process owner's platform table, the serving dispatch,
model operations, the RPC contract, the desktop contract and the frontend.

Shared code that names providers today:

- `RuntimeProviderId::LlamaCpp` appears in 21 non-test source files.
- About a dozen `match` statements branch on the provider or its adapter
  kind:
  - the six-arm serving dispatch in `handlers/serving.rs`;
  - `model_operations.rs`, `runtime_modalities.rs` and `speech.rs`;
  - the platform tables in `process_owner.rs`.
- 37 equality checks against a provider id sit in 11 production files, 16 of
  them in `model_operations.rs` and 7 in `openai_gateway.rs`.
- In the frontend, Basalt is named in 5 files and trellis.cpp in 3. These
  include `PROVIDER_IDS` in `useServingStatus.ts`, which drops snapshot rows
  for an unknown provider, and the label tables in
  `runtimeProviderDescriptors.ts`.

### Cross-cutting behavior is duplicated or missing

Saved per-model inference settings are merged into requests only in
`serving_basalt.rs` (`apply_inference_defaults`). The Thinking Level setting
(`reasoning_effort`, `none` to `max`) is defined only for Basalt
(`basalt_inference_settings`), and so is the table of OpenAI aliases that
count as an explicit choice (`has_explicit_option`). llama.cpp and Ollama
never applied saved settings. A fix is in flight on its own branch. Each new
backend has to remember to do the same, and so far they have not.

Other per-provider stages:

- reasoning output field names (`reasoning_content` is special-cased for
  Basalt in `model_operations/stream.rs`);
- `usage` projection;
- error mapping;
- cancellation: connection close for chat, checkpoints for Torch, restarting
  the process for trellis.cpp, the job API for sd.cpp in #235.

### Two kinds of backend

- **Runtimes that bring their own server.** llama.cpp (`llama-server`),
  Ollama, Basalt, trellis.cpp (`trellis-server`), sd.cpp (`sd-server`),
  Strata (`terminal/serve/server.py`), and the candidates vLLM, SGLang and
  LM Studio-like servers. Most speak an OpenAI-compatible HTTP API, and
  several add non-OpenAI endpoints.
- **Runtimes that are libraries.** ONNX Runtime and PyTorch have no upstream
  server, so Pumas supplies the worker program: `pumas-rpc --onnx-host`
  (ADR 0009) and `torch-server/` (49 Python files, ADR 0002). The Torch
  sidecar already speaks a versioned private protocol behind the public
  gateway (`/api/load`, `/api/slots`, `/api/images/generate`,
  `/api/videos/generate` with NDJSON progress, `/api/audio/*`; handshake
  `{status, protocol, capabilities}` on `/health`). The ONNX host speaks a
  different private protocol of the same shape (`/v1/sessions/load`,
  `/v1/embeddings`, `/v1/rerank`; `onnx_runtime/host_protocol.rs`). The owner
  asked why ONNX, and Torch, are exceptions instead of plugins.

The ONNX host's form is the clearest exception. It is a flag on the main
executable, so the `inference-plugins` feature links `pumas-library/onnx-runtime`
into `pumas-rpc`. The Torch sidecar's source ships inside every inference
build. Under the 2026-12-01 clarification, the inference feature is "plugin
code"; nothing is loaded at runtime.

## Decision

A backend is a **plugin**. A plugin is a **manifest** (data) plus, only when
the data cannot express its API, **one adapter module**. Shared code asks the
plugin registry about capabilities and never names a plugin.

### 1. The plugin manifest

The manifest is one JSON document per plugin. It grows out of
`launcher-data/plugins/<id>.json`: the existing fields keep their names where
their meaning is unchanged, and the behavior now in `ProviderBehavior`
constructors, `NativeRuntime` matches, launch specs and the platform table
moves into it. It is the single authority for a plugin's identity,
installation, launch and serving behavior. `ProviderBehavior` becomes a
validated, in-memory projection of the manifest. It is no longer
hand-constructed.

The schema sketch below shows every section. Values are placeholders; the
worked examples further down are real.

```json
{
  "manifestVersion": 1,
  "id": "example-runtime",
  "displayName": "Example Runtime",
  "description": "One line shown in the engine list",
  "icon": "cpu",
  "maintainer": "upstream | pumas",
  "license": {"spdx": "Apache-2.0", "source": "https://..."},

  "release": {
    "sources": [
      {"kind": "github_release", "repo": "owner/name",
       "assets": {"linux-x86_64+cuda12": "name-*-linux-x64-cuda12.tar.gz"}},
      {"kind": "python_index", "project": "example", "indexes": ["https://pypi.org/simple"]},
      {"kind": "oci_layer", "image": "ghcr.io/owner/name", "path": "/app/bin"},
      {"kind": "git_source", "repo": "https://github.com/owner/name", "ref": "main"}
    ],
    "installer": "native_archive | python_index | oci_layer | source_build | pumas_release",
    "acquisitionConsumer": "runtime.example",
    "includePrereleases": false,
    "versionTag": "{upstream_tag}+{variant}",
    "entry": {"linux": "bin/example-server", "windows": "bin/example-server.exe"},
    "cudaLibraries": {"from": "python_index", "packages": ["nvidia-cuda-runtime"]},
    "hostTools": [{"name": "cmake", "minVersion": "3.24"}]
  },

  "variants": [
    {"id": "cuda12", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "requires": {"cudaDriverMajor": 12, "glibc": "2.35"},
     "qualification": "qualified | planned | out_of_scope",
     "reason": "shown when not qualified"}
  ],

  "worker": {
    "program": "upstream | pumas",
    "pumasProgram": {"artifact": "pumas-example-host", "protocols": [4]},
    "modes": [{"id": "serve", "label": "Serve", "processPerModel": true}],
    "transport": "private_socket | stdio | loopback_http",
    "launch": {
      "args": ["serve", "{model_path}", "--host", "{host}", "--port", "{port}",
               {"when": "context_size", "args": ["--max-model-len", "{context_size}"]}],
      "env": {"EXAMPLE_NO_TELEMETRY": "1"},
      "auth": {"kind": "env | file | loopback_only", "var": "EXAMPLE_API_KEY"}
    },
    "readiness": {
      "health": {"path": "/health", "expect": {"status": 200}},
      "modelListed": {"path": "/v1/models", "field": "$.data[*].id"},
      "logLine": "listening on http://",
      "readyFile": null
    },
    "prepare": null,
    "unload": "stop_process | protocol_unload | http_request",
    "cancellation": "close_connection | protocol_checkpoint | job_cancel | restart_process",
    "privacy": {"env": {"DO_NOT_TRACK": "1"}, "reviewed": "2026-12-14"},
    "offline": {"env": {"HF_HUB_OFFLINE": "1"}}
  },

  "access": {
    "managed": true,
    "external": {"supported": true, "health": {"path": "/health"}},
    "nativeApi": {
      "public": true,
      "docs": "https://...",
      "passthrough": [
        {"method": "GET", "path": "/metrics"},
        {"method": "POST", "path": "/tokenize"},
        {"method": "POST", "path": "/api/generate", "generation": true}
      ],
      "directAccess": true
    }
  },

  "adapter": {
    "tier": "openai_compatible | pumas_protocol | custom",
    "custom": null,
    "endpoints": {
      "chat": "/v1/chat/completions",
      "completion": "/v1/completions",
      "embedding": "/v1/embeddings",
      "rerank": "/v1/rerank"
    },
    "modelIdPolicy": "library_model_id | gateway_alias",
    "modalities": {"source": "runtime | declared",
                   "declared": {"input": ["text"], "output": ["text"]}}
  },

  "models": {
    "formats": ["safetensors"],
    "layout": "package_directory | primary_file",
    "components": {"slots": [{"id": "vae", "required": true, "role": "weights",
                              "arg": ["--vae", "{file}"]}]}
  },

  "placement": {
    "deviceModes": ["auto", "gpu", "cpu"],
    "deviceSelection": {"kind": "env", "var": "CUDA_VISIBLE_DEVICES"},
    "controls": {
      "context_size": {"args": ["--max-model-len", "{value}"]},
      "memory_fraction": {"args": ["--gpu-memory-utilization", "{value}"],
                          "from": "free_memory_at_launch"},
      "tensor_parallel": {"args": ["--tensor-parallel-size", "{value}"]}
    }
  },

  "pipeline": {
    "settings": [{"key": "temperature", "type": "number", "min": 0,
                  "request": "temperature"}],
    "thinking": {"none": {"chat_template_kwargs": {"enable_thinking": false}},
                 "high": {"reasoning_effort": "high"},
                 "unsupported": ["minimal", "max"],
                 "explicitAliases": ["reasoning_effort", "chat_template_kwargs.enable_thinking"]},
    "reasoningField": "reasoning_content",
    "usage": {"source": "response_usage", "streamOption": "stream_options.include_usage"},
    "errors": [{"status": 400, "match": "maximum context length",
                "code": "request_limit"}]
  },

  "presentation": {
    "panelLayout": [{"type": "version_manager"}, {"type": "runtime_profiles"},
                    {"type": "model_library"}],
    "sidebarPriority": 30,
    "enabledByDefault": true
  }
}
```

Field rules:

- **Identity.** `id` is the app id, `[a-z0-9-]`; `providerId` is the persisted
  provider id, `[a-z0-9_]`, defaulting to `id` with `-` replaced by `_`. The
  existing six keep their exact values (`llama-cpp` / `llama_cpp`,
  `onnx-runtime` / `onnx_runtime`, and so on). Mode ids are the persisted
  `RuntimeProviderMode` values: `<providerId>_<mode>` unless the manifest
  gives one (existing values such as `llama_cpp_router` and `onnx_serve` are
  kept verbatim).
- **Templates are argument vectors, never shell text.** Each array element is
  one argv element. `{name}` substitutes one typed value from a closed set
  Pumas defines: `host`, `port`, `model_path`, `model_dir`, `alias`,
  `context_size`, `runtime_dir`, `scratch_dir`, `api_key_file`,
  `socket_path`, `file`, `value`. A `{"when": var, "args": [...]}` element is
  included only when the
  variable has a value. There are no expressions, conditionals on values,
  loops or string functions. Anything that needs them belongs in an adapter.
  This keeps the manifest data, satisfies the standards rule on generated
  command text (structured arguments, no concatenation), and prevents the
  manifest from turning into a scripting language.
- **Secrets never go on argv.** Pumas generates the worker's key for each
  launch and never persists it. `auth.kind` says how the key reaches the
  worker: `env`, or `file` (a file in the profile's scratch directory, mode
  0600, as sd.cpp's `--api-key-file` in #235). A runtime with no such channel
  declares `loopback_only`. Its port is then usable by any local program,
  which the manifest review must accept explicitly (section 2).
- **Privacy is declared and reviewed.** `privacy.env` lists every opt-out the
  runtime documents. `offline.env` keeps runtimes from fetching models or code
  (Pumas, not the runtime, downloads; ADR 0012 in #236 states the same rule).
  Both are set in addition to the child-environment allowlist
  (`platform::child_environment`). A manifest without a `privacy.reviewed`
  date is refused at load.
- **Variants replace hard-coded platform tables.** The qualified, planned and
  out-of-scope reasons now in `process_owner.rs` (`platform_plan`) and the
  build lists in ADR 0009, ADR 0010 and #235 become `variants` entries. The
  host fit order is derived from `requires` against observed host facts
  (driver CUDA major version, compute capability, glibc).
- **Everything is validated before use.** The registry decodes each manifest
  with its schema version, rejects unknown fields, checks every cross-field
  rule (each mode has a launch, each declared endpoint belongs to a declared
  task, each control has an argument, ids are unique), and refuses an invalid
  manifest with its reason. A refused manifest disables that plugin only. It
  never yields a partial plugin, and it never fails startup.

### 2. Plugin processes are private workers

The Pumas gateway (`/v1`, model operations, the JSON-RPC methods) is the only
endpoint users and applications use. A managed plugin process is a **private
worker** of Pumas, not a server for anyone else:

- A worker's address is never part of a public contract. It is not listed in
  `/v1/served-models` or `/v1/capabilities`, and the GUI and documentation do
  not offer it as something to connect to. The engine view's
  `connection_info` panel stops showing a worker URL and shows the gateway
  instead, unless the user has turned on direct access for that profile
  (section 3). External profiles, which point at a server the user runs, are the
  user's own servers and are unaffected.
- Today this is not true everywhere. The Torch sidecar listens on a loopback
  HTTP port (default 8400) that any local program can reach. Its token
  protects every route except `/health`, but the port is still a second
  address beside the gateway, which ADR 0002 warned against.

**Transport is a manifest field** (`worker.transport`). The protocol messages
do not change with it.

| Transport | Used by | Address |
| --- | --- | --- |
| `private_socket` | Workers Pumas maintains (Tier 2: ONNX host, Torch sidecar) | A Unix domain socket in a directory Pumas creates for the instance with mode 0700 (Linux, macOS). A named pipe with a random name, created by Pumas as its first instance, with a security descriptor that admits only the current user (Windows). Passed to the worker as `{socket_path}`. |
| `stdio` | Allowed for a worker that serves one request at a time | The worker's stdin and stdout, which Pumas holds |
| `loopback_http` | Third-party engines that only offer HTTP (vLLM, SGLang, llama-server, Basalt, trellis-server, sd-server, Strata) | A random free loopback port chosen by Pumas, with a per-launch key where the engine supports one |

**For Pumas-maintained workers, `private_socket` replaces the listening
port.** HTTP/1.1 runs unchanged over the socket or pipe. The Rust side
(`hyper`) and the Python side (an ASGI server bound to a Unix socket) both
already support this, so the Pumas provider protocol keeps its paths, JSON
bodies, NDJSON streams and error shapes. What changes is who can connect:

- There is no port to allocate and none can conflict.
- Other programs cannot reach the worker. On Linux and macOS only the
  socket's owner can open it. On Windows only the current user can open the
  pipe, and Pumas creates it before the worker starts, so no other process
  can claim the name.
- The worker dies with Pumas. The existing parent-death machinery stays
  (`PR_SET_PDEATHSIG`, the kill-on-close Job, the macOS watcher, the
  parent-PID variable). In addition, a worker whose socket directory has
  gone, or whose parent has closed the connection, has no further callers.
- The per-backend token stays as defense in depth, but it no longer guards
  the only boundary.

Behavior over the private transport:

- **Concurrency.** Each request is its own connection, as now. A slow video
  generation does not block a health check or a slot query.
- **Streaming and progress.** NDJSON events are written to the response body
  exactly as on TCP (`/api/videos/generate`, mesh progress).
- **Cancellation.** Closing the connection is the disconnect signal, as on
  TCP. The worker cancels at its next checkpoint, and the outcome rules of
  the [generation lifetime](../contracts/generation-lifetime.md) are
  unchanged. A stuck worker is stopped by the process owner (see "Why
  workers are separate processes" below).
- **Large binary results.** They follow ADR 0010:
  - videos, meshes and long audio are written to the staging directory Pumas
    names in the request, and Pumas checks and publishes them;
  - inline results (one PNG, short PCM) stay in the body under the existing
    whole-payload bound.

  Protocol 4 may also return an inline result as a raw binary body
  (`application/octet-stream` with the facts in headers) instead of base64.
  That is a protocol decision, independent of the transport.

**`stdio` is allowed but not the default.** It needs no filesystem name and
ends exactly when the parent does. But:

- one stream must multiplex concurrent requests, which needs a framing
  layer and request ids that HTTP connections already give;
- Python libraries print to stdout, which would corrupt the channel unless
  the worker moves its own stdout first;
- cancellation would need a protocol message instead of a connection close.

A worker that serves one request at a time and controls its output may choose
it.

**Third-party HTTP engines stay on loopback HTTP, still as private workers:**

- They are bound to `127.0.0.1` on a port Pumas picks at random for each
  launch, never a fixed well-known port.
- They are given a per-launch API key that Pumas generates, wherever the
  engine supports one:
  - vLLM: `VLLM_API_KEY`;
  - llama-server and sd-server: an API key file;
  - others as their manifests declare.

  Pumas sends the key on every request. Other local programs can still
  connect to the port but cannot use the engine.
- An engine with no key channel is `loopback_only` (section 1), and its
  manifest review records that residual exposure.
- Health endpoints that engines leave unauthenticated reveal only liveness.

**Why workers are separate processes.** Running inference inside the Pumas
process was considered and rejected:

- Diffusers and Transformers, which give Pumas its image, video, audio and
  long-tail model coverage, are Python libraries and need a Python
  interpreter. Embedding one in Pumas would tie Pumas to one interpreter and
  one set of packages.
- One process can load only one version of the Torch and CUDA native
  libraries. Profiles pinned to different runtime versions need different
  processes. ADR 0009 moved ONNX Runtime out of process for the same reason.
- Crashes and out-of-memory kills stay in the worker. A segfault in a CUDA
  kernel, or the kernel's OOM killer, ends one worker, not the gateway or the
  library.
- A stuck generation can be killed. Python threads and native kernels cannot
  be stopped safely from inside a shared process; a worker process can be.
- VRAM is reliably freed. Ending a process returns all of its GPU memory.
  Unloading inside a long-lived process depends on every library's
  allocator and caches letting go.

**Replacing Python with Rust bindings** (libtorch through `tch`, or `candle`)
was also considered. Rejected as the general path:

- `tch` still loads one libtorch version per process, so it removes Python
  but not the separate process.
- `tch` and `candle` provide tensors and a few model implementations, not
  the Diffusers and Transformers model coverage. Each model family would have
  to be re-implemented in Rust, which is the per-model code ADR 0007 and
  ADR 0010 rule out.

A runtime written that way can still be a plugin: a Tier 2 worker in Rust, as
the ONNX host already is.

### 3. Native engine access

Some users want an engine's own features that the Pumas contract does not
model: llama-server's `/slots` and `/tokenize`, vLLM's `/metrics`, SGLang's
native endpoints, the Ollama API. The manifest's `access` section declares
three directions, and Pumas offers them in this order of preference.

**1. Native passthrough through the gateway (the default answer).**

- Each plugin whose manifest sets `access.nativeApi.public` gets a namespace
  on the gateway: `/v1/providers/<plugin>/<profile>/<native path>`.
- Only the routes listed in `access.nativeApi.passthrough` are forwarded, by
  method and path. Examples:
  - llama-server `GET /slots`, `GET /props`, `POST /tokenize`;
  - vLLM `GET /metrics`;
  - SGLang's native routes;
  - the Ollama native API.

  Any other path is refused with `unsupported` and the list of declared
  routes.
- The client authenticates to the gateway as for any other route. Pumas adds
  the worker's per-launch key itself, so the worker key never leaves Pumas.
- Pumas knows the profile's lifecycle. A request for a profile that is
  stopped, starting or being replaced is refused with the profile state as
  the reason, instead of failing at a dead port.
- A route marked `generation: true` uses the shared generation transport and
  admission permits. Other routes use the bounded non-generation transport.
  Both keep the gateway's body bounds.
- **The contract is the engine's, not Pumas's.** Pumas guarantees the
  routing, authentication, admission and lifecycle refusals. It does not
  validate, adapt or version the bodies. They are documented as the engine's
  native API at the manifest's `docs` link, and they can change when the
  engine's version changes. This namespace is additive. It never becomes the
  way to reach a capability Pumas models (chat, embeddings, images and so on
  stay on `/v1` and model operations).
- Pumas-maintained workers have no passthrough. Their protocol is private
  (section 4, Tier 2), and exposing it would freeze it as a public contract.

**2. Direct access to a managed engine (opt-in, per runtime profile, off by
default).**

- It is offered only when the manifest sets `access.nativeApi.directAccess`,
  which review allows only for third-party engines with a documented public
  API (llama-server, vLLM, SGLang, Ollama). It is never offered for Torch,
  the ONNX host or any other Pumas-maintained worker.
- When the user turns it on for a profile:
  - Pumas launches that profile's worker on a stable port the user chooses,
    bound to loopback.
  - Binding to the LAN is a second, separate opt-in. It is refused unless the
    profile has a key.
  - The profile's key is Pumas-generated, persisted in the profile's settings
    with owner-only permissions, shown to the user, and rotatable. It
    replaces the per-launch key for that profile only; Pumas uses the same
    key for its own requests.
- Pumas shows the URL and the key. It states plainly what direct calls skip:
  - saved inference settings and Thinking Level;
  - usage counting;
  - Pumas admission and the priority of Pumas's own requests;
  - refusals with codes and reasons;
  - the shared generation lifetime.
- Pumas keeps lifecycle control. Restarts, unloads, model swaps and version
  changes still happen, and direct clients will see dropped connections.
  Pumas records each such event on the profile's status and in the GUI, with
  its time and reason, so a user can match a drop to its cause.
- **Reconciling with section 2.** Section 2's rule (random port, per-launch
  key, nothing advertised) is the default for every profile. Direct access
  is the only exception. It is explicit, per profile, visible in the
  profile's status (`direct_access: {url, exposure: "loopback" | "lan"}`),
  and turned off by the same setting. Workers of profiles without it keep
  the default rule.

**3. External profiles: the reverse direction.**

- An external profile points Pumas at an engine the user runs. Pumas then
  uses it through the same adapter tier but owns no lifecycle.
- Today `supports_external_profiles` is true only for Ollama and llama.cpp.
  It becomes `access.external.supported`, with the health check Pumas uses to
  observe the engine.
- Tier 1 engines can generally support it. Tier 2 workers cannot, because
  their protocol is private and Pumas launches them.

| Direction | Who runs the engine | Who can call the engine | Manifest field |
| --- | --- | --- | --- |
| Managed (default) | Pumas | Pumas only (section 2) | `access.managed` |
| Native passthrough | Pumas | Gateway clients, on declared routes | `access.nativeApi.passthrough` |
| Direct access | Pumas | Anyone holding the profile's key, on the chosen port | `access.nativeApi.directAccess` |
| External profile | The user | The user's own choice; Pumas uses it | `access.external` |

### 4. Adapter tiers

Each plugin selects exactly one tier.

**Tier 1: OpenAI-compatible HTTP server (manifest only).** This is a generic
adapter in Pumas, driven by the manifest. It launches the declared command,
waits for the declared readiness, and forwards `chat`, `completion`,
`embedding`, `image_generation` (`/v1/images/generations`) and the declared
extensions (`rerank`, `systemone`, `audio_transcription`, `speech`) to the
declared paths. On the way it applies the shared pipeline stages in section
5. It reads modalities from `/v1/models` `architecture.input_modalities` when
the runtime reports them, and from the manifest otherwise (ADR 0005). It
covers:

- vLLM and SGLang;
- Basalt;
- Strata's server;
- LM Studio-like and other external OpenAI-compatible servers (as external
  profiles);
- the OpenAI-compatible part of `llama-server`.

**Tier 2: the Pumas provider protocol (manifest plus a worker program that
speaks it).** This tier is for runtimes Pumas wraps itself, because the
runtime is a library or because the OpenAI API cannot carry the work:

- [torch-provider-protocol.md](../contracts/torch-provider-protocol.md)
  becomes `docs/contracts/pumas-provider-protocol.md`. It is a general,
  versioned, documented protocol that any plugin may implement, Pumas or not.
- It keeps ADR 0002's structure:
  - handshake `GET /health → {status, protocol, capabilities, runtime}`;
  - a per-backend token in an environment variable, never argv;
  - parent-PID watch, model-root containment and an output staging root;
  - slot control (`/api/load`, `/api/unload`, `/api/slots`);
  - one private endpoint per capability, for image, video, audio,
    embedding, rerank and mesh;
  - NDJSON progress events;
  - cancellation at checkpoints when the caller disconnects;
  - typed refusal codes in `detail: {code, message}`.
- It runs over the `private_socket` transport (section 2), not a listening
  port.
- The header and variables get neutral names (`x-pumas-provider-token`,
  `PUMAS_PROVIDER_TOKEN`, `PUMAS_PROVIDER_PARENT_PID`,
  `PUMAS_PROVIDER_MODEL_ROOTS`, `PUMAS_PROVIDER_OUTPUT_ROOT`).
- The ONNX host's sessions, embeddings and rerank endpoints are folded in as
  capabilities.
- The first general version is protocol 4. Torch protocol 3 and the current
  ONNX host protocol stay supported for the migration overlap (section 12).

Why this protocol exists beside the OpenAI-compatible tier:

- The OpenAI API has no load, unload or slot control. A wrapped library has
  no CLI that loads a model at launch, so Pumas must tell it what to load,
  where, and when to free it.
- It has no progress events or cancellation semantics for long generations
  (video, mesh; ADR 0010).
- It has no shapes for video and mesh generation, for staged artifact output,
  or for transcription and speech with Pumas's PCM primitives.
- ADR 0002: a server Pumas maintains must not duplicate the public `/v1`
  facade. The facade's validation, error projection and lifetime policy stay
  in the gateway, with one owner.

**What a third-party backend chooses.**

| The backend... | Choose |
| --- | --- |
| ships its own server whose API is OpenAI-compatible for the work Pumas needs | Tier 1. Write a manifest. |
| is a library, or its authors are writing a server for Pumas | Tier 2. Implement the Pumas provider protocol. Never implement a Pumas-shaped `/v1`. |
| ships its own server with a non-OpenAI API that Pumas needs (job APIs, native progress) | Tier 3, if it meets the bar below. Otherwise Tier 2 through a small protocol server. |

**Tier 3: custom adapter (manifest plus one adapter module).** The custom-code
bar:

- The runtime's own server exposes a capability Pumas needs through an API
  that neither Tier 1 nor Tier 2 expresses.
- Wrapping that API in a Tier 2 protocol server would add a process and a
  second program to ship, for no behavioral gain.
- The adapter implements one trait, `ServingAdapter`. Its functions:
  - `prepare_launch`;
  - `observe_ready`;
  - `load` and `unload`;
  - `execute(capability, validated request) -> outcome stream`;
  - `cancel`;
  - `describe` (capability descriptors and modalities).

  It lives in one module, `pumas-rpc/src/plugins/<id>/`. The manifest names
  it (`adapter.custom`).
- Shared code never imports the adapter or compares a plugin id. It calls the
  trait through the registry.

A Tier 3 adapter may also cover only part of a plugin. llama.cpp uses Tier 1
for chat, completions and embeddings, plus a custom router and MoE placement
planner. That planner is the code in `serving_llama_cpp_router.rs` and
`runtime_profiles/llama_cpp_placement.rs`, which no other runtime shares.

### 5. Shared request pipeline stages

These stages run in the gateway and model operations for every plugin, in a
fixed order. The manifest's `pipeline` section configures each one. No
handler codes any of them per provider.

1. **Admission.** Capability and modality checks (ADR 0005), unchanged.
2. **Settings merge.** Saved per-model inference settings
   (`get_inference_settings`, `InferenceParamSchema`) fill each request option
   the caller omitted. `pipeline.settings` lists the keys the plugin accepts,
   their request field and bounds. Keys it does not list are not offered in
   the GUI and are refused if a caller sets them, with the reason (as
   `options.sampling is unavailable for this provider` is today). The settings
   schema the GUI edits is derived from the same list, replacing the
   per-format tables in `inference_defaults.rs`. The llama.cpp and Ollama fix
   now in flight becomes the first consumer of this stage when it lands.
3. **Thinking Level mapping.** Pumas owns one vocabulary (`none`, `minimal`,
   `low`, `medium`, `high`, `max`). `pipeline.thinking` maps each level to the
   request fields the runtime understands (`reasoning_effort`,
   `chat_template_kwargs.enable_thinking`, a token budget). A level the
   runtime cannot express is refused with the reason, never rounded.
   `explicitAliases` is the table `has_explicit_option` hard-codes for Basalt
   today: a caller field in that list counts as an explicit choice, so the
   saved level does not override it.
4. **Response normalization.** `reasoningField` names the runtime's reasoning
   output, projected to the public field. `usage` names where token usage
   comes from (the response `usage`, or the final stream chunk when
   `stream_options.include_usage` is set). Pumas projects usage to the public
   shape and never estimates it. A runtime that reports none yields none.
5. **Error and refusal mapping.** `pipeline.errors` maps a runtime's status
   plus message pattern to a Pumas code (`request_limit`, `out_of_memory`,
   `unsupported_modality`). The runtime's message is kept as the reason.
   Anything unmapped stays `provider_failure` with the runtime's message.
   There is no default reinterpretation.
6. **Generation lifetime and disconnect.** Every plugin uses the one
   [generation lifetime](../contracts/generation-lifetime.md) transport. The
   manifest's `worker.cancellation` says what a disconnect does:
   - `close_connection` (Tier 1 servers);
   - `protocol_checkpoint` (Tier 2);
   - `job_cancel` (Tier 3 job APIs);
   - `restart_process` (trellis.cpp today).

   An unknown outcome is still reported once and never replayed.

### 6. Capability-named enums replace provider-named ones

| Today | After |
| --- | --- |
| `RuntimeProviderId` (closed enum) | `PluginId`: a validated string newtype. The six existing values serialize exactly as now, so persisted runtime profiles (schema 2) and routes load unchanged. |
| `RuntimeProviderMode` (closed enum) | `PluginModeId`: a validated string, declared per plugin. Existing values are kept. |
| `AppId` (closed enum), `NativeRuntime` | The manifest `id` and `release.installer`. `acquisitionConsumer` keeps today's persisted names (`runtime.llama.cpp`, `runtime.onnx-runtime`, and so on) verbatim. |
| `ProviderBinaryLaunchTarget` | `worker.launch` template, per mode |
| `ProviderLaunchKind::InProcessRuntime`, `ProviderInProcessRuntimeTarget` | Deleted. No provider declares them. |
| `ProviderServingAdapterKind` | `AdapterTier { OpenAiCompatible, PumasProtocol, Custom(id) }` |
| `ProviderServingPlacementPolicy` | `placement.controls`: the declared `ServingRequestControl` set per mode, plus a placement planner named by capability (`layer_offload`, `moe_expert_offload`, `memory_fraction`, `tensor_parallel`). |
| `ProviderUnloadBehavior` | `UnloadBehavior { StopProcess, ProtocolUnload, HttpRequest, RouterUnload }` |
| `ProviderModelIdPolicy`, `ProviderGatewayAliasPolicy` | Unchanged values, declared in `adapter.modelIdPolicy`. |
| `ServingTask`, `OpenAiGatewayEndpoint`, `ExecutableArtifactFormat`, `Modality` | Stay closed. They are Pumas's own capability vocabulary. Adding one is a Pumas change, because it changes what the gateway and library understand. |

Widening `RuntimeProviderId` from an enum to a string is additive under the
API rules: consumers must already accept new enum values. The desktop
contract type becomes a string. The frontend's `PROVIDER_IDS` allowlist,
which drops rows for an id it does not know, is removed.

### 7. Installer strategies are generic building blocks

Installation stays in the version manager and the shared acquisition owner
(resumable, publisher digest, custody, receipts, restart reconciliation). The
per-runtime code in `NativeRuntime` matches becomes five strategies driven by
the manifest:

| Strategy | Built from | Used by |
| --- | --- | --- |
| `native_archive` | The current native path: asset glob per variant, publisher SHA-256, extraction, entry check, `native_links` | llama.cpp, trellis.cpp, Basalt, ONNX Runtime from GitHub |
| `python_index` | `python_index.rs`, `onnx_runtime_wheels.rs`, `torch_wheels.rs`: PEP 691 index, PEP 658 metadata, wheel digest. Either extract native libraries from wheels (no Python), or a managed venv installed `--no-index --require-hashes` from verified files. | ONNX Runtime wheels, NVIDIA CUDA libraries, Torch, vLLM, SGLang |
| `oci_layer` | #235: an image tag's config and layer by content digest, with the revision label checked | sd.cpp Linux CUDA |
| `source_build` | #236: a declared git ref listed at its head, fetched by commit, host tools checked first, toolchain from verified wheels, `BUILD.json` record. Only allowed when upstream publishes no binary for the needed capability. | Strata |
| `pumas_release` | `native_archive` pointed at Pumas's own GitHub releases, selected by protocol compatibility rather than newest tag | ONNX host program, Torch sidecar |

Shared steps (`cudaLibraries`, ELF `DT_NEEDED` and symbol-version checks from
#235, host-tool checks, host driver checks) are options of any strategy, not
per-runtime code. No strategy pins a version. Lists resolve current releases,
and verified combinations are evidence (`BUILD.json`, `verified-runtimes.json`).
The GPU driver, FFmpeg and build tools stay host-owned: they are detected and
explained, never installed.

### 8. Process and placement ownership

- **One owner.** The runtime-profile process owner keeps sole authority over
  launch, readiness, stop, PID and identity records, listener custody, the
  kill-on-close Job (Windows), `PR_SET_PDEATHSIG` (Linux) and the macOS
  watcher. Plugins describe a launch; they never launch.
- **Instances.** An instance is `(plugin, profile, runtime version)`. Profiles
  pinned to different versions run side by side, as today. A Tier 2 plugin's
  instance also records the server-program version it started with.
- **Addresses.** A `private_socket` worker gets a socket or pipe Pumas
  creates for the instance. A `loopback_http` worker gets a random free
  loopback port and its per-launch key (section 2). Today's fixed base ports
  (`managed_runtime_base_port`, the manifests' `defaultPort`) are no longer
  used for managed workers.
- **Placement and shared GPUs.** Placement is planned from the free memory
  observed at launch (`FreeMemoryObservation`), never from total memory,
  because other software may hold VRAM. A runtime that reserves a fraction of
  total memory (vLLM `--gpu-memory-utilization`, SGLang
  `--mem-fraction-static`) gets a fraction computed as (free minus declared
  headroom) / total. If that falls below what the model needs, the launch is
  refused with `insufficient_memory` and both numbers. The fit estimate in
  `serving/run_options.rs` is reported per plugin from the same manifest
  controls.
- **Multi-GPU.** `deviceSelection` says how a device set reaches the runtime
  (an environment variable such as `CUDA_VISIBLE_DEVICES` or
  `HIP_VISIBLE_DEVICES`, or an argument). `tensor_parallel` and
  `tensor_split` are controls a plugin may declare. A request for a control
  the plugin does not declare is refused with `unsupported_placement`, as
  today.
- **Derived per-model caches** (Strata's pack in #236) are a declared
  `worker.prepare` step:
  - a command template;
  - a cache key from the model file identity;
  - an owned child process;
  - a disposable cache under `launcher-data/cache/<plugin>/`, pruned by the
    same rules #236 states.

### 9. Trust model

- **Who may add a plugin.** Only the repository owner, through a reviewed
  pull request that adds or changes a manifest in this repository. Manifests
  are compiled into the build (embedded at build time from
  `launcher-data/plugins/`). The launcher root's copy is no longer read for
  behavior, because a writable file that carries launch templates would be an
  execution path. Users cannot add plugins at runtime in this ADR; see the
  open questions.
- **What a manifest may fetch.** Only from the sources it declares. Each
  download needs the publisher's digest: a GitHub asset digest, a package
  index SHA-256, an OCI content digest, or, for a git source, the commit hash
  checked by git. A download without one is refused with that reason, as
  today. A manifest that adds an extra package index (SGLang's FlashInfer
  wheels, for example) declares it, and review accepts it explicitly.
- **Pumas-maintained worker programs** (ONNX host, Torch sidecar) are built by
  Pumas's release workflow. They are published as Pumas GitHub release assets
  with SHA-256 digests, an SBOM and third-party notices, and signed and
  notarized with Pumas's own identities on Windows and macOS. They are
  selected by the protocol versions the running Pumas supports.
- **What a running plugin may do.** Each runtime runs as the user, with the
  child-environment allowlist, the declared privacy and offline variables,
  its own scratch directory, a per-launch key when it supports one, and the
  private transport or loopback binding of section 2. That keeps other
  programs from using a worker. It does not confine the worker: this ADR
  makes **no isolation promise**. A runtime is trusted at the level of its
  review, like any program the user installs. Containment of model roots and
  output staging is enforced by Pumas-side path checks, as today.
- **Telemetry.** Third-party telemetry is always disabled. A manifest whose
  runtime has telemetry with no documented opt-out is refused in review.
  Manifest updates re-check this, because new upstream versions are not
  pinned.

### 10. Frontend projection

The frontend renders backend descriptors only:

- `get_runtime_providers` gains the manifest's labels, mode labels, icon,
  panel layout, settings schema, Thinking Level availability, request
  controls, variants with reasons, and the tier.
- `get_plugins` remains for compatibility. It becomes a projection of the
  same registry.
- These are removed from the frontend:
  - `providerLabels` and `modeLabels` in `runtimeProviderDescriptors.ts`;
  - `PROVIDER_IDS` in `useServingStatus.ts`;
  - the `llama_cpp_dedicated || basalt_serve` check in
    `RuntimeProfileSettingsActions.tsx`, replaced by a declared mode property;
  - the format extension list in `model-import/metadataUtils.ts`, replaced by
    the formats the backend reports;
  - the `.basalt` check in `ModelMetadataModalContent.tsx`.
- Panel section types stay a closed set the frontend implements
  (`version_manager`, `runtime_profiles`, `model_library`,
  `torch_model_slots`, and so on). A plugin chooses from them and cannot add
  UI code.

### 11. Component declarations belong to the plugin

#235 and #236 both add `components: {runtime, recipe, slots}` and register
slot vocabularies in `model_library/components.rs`. Under this ADR the
vocabulary (slot ids, required flags, roles, launch arguments, recipe use) is
the manifest's `models.components`. The library record and its RPC methods
are unchanged. The registry supplies vocabularies, so a new multi-component
runtime adds no library code.

### 12. Versioning

- **Manifest.** `manifestVersion` is an integer. Pumas states the versions it
  reads. Within a version, the schema only gains optional fields. A manifest
  with an unsupported version is refused with `unsupported` and the
  supported set. Because manifests are compiled in, producer and consumer
  change together (an internal coordinated contract). The version exists for
  the later case of manifests distributed outside a build.
- **Pumas provider protocol.** This is a distributed, independently deployed
  contract, because worker programs are separate downloads:
  - the handshake's `protocol` must be in the set the running Pumas
    supports;
  - Pumas supports the current and the previous protocol during an announced
    overlap, then drops the old one in a release that says so;
  - capabilities stay additive;
  - a new or changed field meaning needs a new protocol number;
  - an unsupported worker program is refused with both numbers, and the
    version list shows only programs whose protocol Pumas supports.
- **Native passthrough** (`/v1/providers/...`, section 3) is an additive
  namespace. Its routing and refusals are Pumas's contract; its bodies are
  the engine's and carry no Pumas compatibility promise.
- **Public API.** The `/v1` routes, `model-operations-v1` and the runtime
  profile schema do not change shape. New plugins only add enum values and
  descriptors, which is additive under contract v1.

## Worked examples

These are the manifests the plugin branch would add. Upstream flags and
variable names are as documented when this ADR was written. The manifest pull
request verifies each one against the current release, and records the
result as the plugin's evidence.

### vLLM (Tier 1, Linux CUDA)

```json
{
  "manifestVersion": 1,
  "id": "vllm",
  "displayName": "vLLM",
  "description": "High-throughput OpenAI-compatible server for Hugging Face models",
  "icon": "gauge",
  "maintainer": "upstream",
  "license": {"spdx": "Apache-2.0", "source": "https://github.com/vllm-project/vllm"},
  "release": {
    "sources": [{"kind": "python_index", "project": "vllm",
                 "indexes": ["https://pypi.org/simple"]}],
    "installer": "python_index",
    "acquisitionConsumer": "runtime.vllm",
    "versionTag": "{upstream_tag}+{variant}",
    "entry": {"linux": "venv/bin/vllm"}
  },
  "variants": [
    {"id": "cuda", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "requires": {"cudaDriverMajor": 12}, "qualification": "planned"},
    {"id": "rocm", "os": "linux", "arch": "x86_64", "accelerator": "rocm",
     "qualification": "planned", "reason": "ROCm support comes later"},
    {"id": "none", "os": "windows", "qualification": "out_of_scope",
     "reason": "vLLM publishes no Windows build"},
    {"id": "none", "os": "macos", "qualification": "out_of_scope",
     "reason": "vLLM publishes no macOS GPU build"}
  ],
  "worker": {
    "program": "upstream",
    "modes": [{"id": "vllm_serve", "label": "Serve", "processPerModel": true}],
    "transport": "loopback_http",
    "launch": {
      "args": ["serve", "{model_dir}", "--host", "{host}", "--port", "{port}",
               "--served-model-name", "{alias}",
               {"when": "context_size", "args": ["--max-model-len", "{context_size}"]}],
      "auth": {"kind": "env", "var": "VLLM_API_KEY"}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}},
                  "modelListed": {"path": "/v1/models", "field": "$.data[*].id"}},
    "unload": "stop_process",
    "cancellation": "close_connection",
    "privacy": {"env": {"VLLM_NO_USAGE_STATS": "1", "DO_NOT_TRACK": "1",
                        "HF_HUB_DISABLE_TELEMETRY": "1"}, "reviewed": "2026-12-14"},
    "offline": {"env": {"HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"}}
  },
  "access": {
    "managed": true,
    "external": {"supported": true, "health": {"path": "/health"}},
    "nativeApi": {"public": true, "docs": "https://docs.vllm.ai",
                  "passthrough": [{"method": "GET", "path": "/metrics"},
                                  {"method": "POST", "path": "/tokenize"},
                                  {"method": "POST", "path": "/detokenize"}],
                  "directAccess": true}
  },
  "adapter": {
    "tier": "openai_compatible",
    "endpoints": {"chat": "/v1/chat/completions", "completion": "/v1/completions",
                  "embedding": "/v1/embeddings", "rerank": "/v1/rerank"},
    "modelIdPolicy": "library_model_id",
    "modalities": {"source": "runtime",
                   "declared": {"input": ["text"], "output": ["text"]}}
  },
  "models": {"formats": ["safetensors"], "layout": "package_directory"},
  "placement": {
    "deviceModes": ["gpu", "specific_device"],
    "deviceSelection": {"kind": "env", "var": "CUDA_VISIBLE_DEVICES"},
    "controls": {
      "context_size": {"args": ["--max-model-len", "{value}"]},
      "memory_fraction": {"args": ["--gpu-memory-utilization", "{value}"],
                          "from": "free_memory_at_launch"},
      "tensor_parallel": {"args": ["--tensor-parallel-size", "{value}"]}
    }
  },
  "pipeline": {
    "settings": [
      {"key": "temperature", "type": "number", "min": 0, "request": "temperature"},
      {"key": "top_p", "type": "number", "min": 0, "max": 1, "request": "top_p"},
      {"key": "top_k", "type": "integer", "min": -1, "request": "top_k"},
      {"key": "max_tokens", "type": "integer", "min": 1, "request": "max_tokens"}
    ],
    "thinking": {
      "none": {"chat_template_kwargs": {"enable_thinking": false}},
      "medium": {"chat_template_kwargs": {"enable_thinking": true}},
      "unsupported": ["minimal", "low", "high", "max"],
      "explicitAliases": ["chat_template_kwargs.enable_thinking"]
    },
    "reasoningField": "reasoning_content",
    "usage": {"source": "response_usage", "streamOption": "stream_options.include_usage"},
    "errors": [{"status": 400, "match": "maximum context length", "code": "request_limit"}]
  },
  "presentation": {
    "panelLayout": [{"type": "version_manager"}, {"type": "runtime_profiles"},
                    {"type": "model_library", "config": {"filter": "safetensors"}}],
    "sidebarPriority": 30,
    "enabledByDefault": false
  }
}
```

The thinking table is an example for template-driven models. The real
mapping depends on the reasoning parser the profile enables, and the manifest
pull request decides it from observed behavior.

### SGLang (Tier 1, Linux CUDA)

Only the sections that differ from vLLM are shown:

```json
{
  "id": "sglang",
  "displayName": "SGLang",
  "license": {"spdx": "Apache-2.0", "source": "https://github.com/sgl-project/sglang"},
  "release": {
    "sources": [{"kind": "python_index", "project": "sglang",
                 "indexes": ["https://pypi.org/simple"]}],
    "installer": "python_index",
    "acquisitionConsumer": "runtime.sglang",
    "entry": {"linux": "venv/bin/python"}
  },
  "worker": {
    "program": "upstream",
    "modes": [{"id": "sglang_serve", "label": "Serve", "processPerModel": true}],
    "transport": "loopback_http",
    "launch": {
      "args": ["-m", "sglang.launch_server", "--model-path", "{model_dir}",
               "--host", "{host}", "--port", "{port}",
               "--served-model-name", "{alias}",
               {"when": "context_size", "args": ["--context-length", "{context_size}"]}],
      "auth": {"kind": "loopback_only"}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}},
                  "modelListed": {"path": "/v1/models", "field": "$.data[*].id"}},
    "unload": "stop_process",
    "cancellation": "close_connection",
    "privacy": {"env": {"DO_NOT_TRACK": "1", "HF_HUB_DISABLE_TELEMETRY": "1"},
                "reviewed": "2026-12-14"},
    "offline": {"env": {"HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"}}
  },
  "access": {
    "managed": true,
    "external": {"supported": true, "health": {"path": "/health"}},
    "nativeApi": {"public": true, "docs": "https://docs.sglang.ai",
                  "passthrough": [{"method": "GET", "path": "/get_model_info"},
                                  {"method": "GET", "path": "/get_server_info"}],
                  "directAccess": true}
  },
  "placement": {
    "deviceModes": ["gpu", "specific_device"],
    "deviceSelection": {"kind": "env", "var": "CUDA_VISIBLE_DEVICES"},
    "controls": {
      "context_size": {"args": ["--context-length", "{value}"]},
      "memory_fraction": {"args": ["--mem-fraction-static", "{value}"],
                          "from": "free_memory_at_launch"},
      "tensor_parallel": {"args": ["--tp", "{value}"]}
    }
  }
}
```

The `loopback_only` auth is a placeholder. The manifest pull request either
finds an environment or file key channel in the current release, or records
the review decision to accept loopback-only exposure. If the CUDA build needs
a second package index, for kernel wheels, that index is declared and
reviewed under section 9.

### ONNX host (Tier 2, Pumas-maintained worker program)

```json
{
  "manifestVersion": 1,
  "id": "onnx-runtime",
  "providerId": "onnx_runtime",
  "displayName": "ONNX Runtime",
  "description": "Downloaded ONNX Runtime, hosted per profile, for ONNX embeddings",
  "icon": "cpu",
  "maintainer": "pumas",
  "license": {"spdx": "MIT", "source": "https://github.com/microsoft/onnxruntime"},
  "release": {
    "sources": [
      {"kind": "python_index", "project": "onnxruntime",
       "indexes": ["https://pypi.org/simple"]},
      {"kind": "python_index", "project": "onnxruntime-gpu",
       "indexes": ["https://pypi.org/simple",
                   "https://aiinfra.pkgs.visualstudio.com/PublicPackages/_packaging/onnxruntime-cuda-12/pypi/simple",
                   "https://aiinfra.pkgs.visualstudio.com/PublicPackages/_packaging/onnxruntime-cuda-13/pypi/simple"]},
      {"kind": "github_release", "repo": "microsoft/onnxruntime"}
    ],
    "installer": "python_index",
    "acquisitionConsumer": "runtime.onnx-runtime",
    "versionTag": "v{upstream_tag}+{variant}",
    "cudaLibraries": {"from": "python_index", "metadata": "onnxruntime-gpu extras"}
  },
  "variants": [
    {"id": "cpu", "os": "any", "qualification": "qualified"},
    {"id": "cuda12", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "requires": {"cudaDriverMajor": 12}, "qualification": "qualified"},
    {"id": "cuda13", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "requires": {"cudaDriverMajor": 13}, "qualification": "qualified"}
  ],
  "worker": {
    "program": "pumas",
    "pumasProgram": {"artifact": "pumas-onnx-host", "protocols": [4]},
    "modes": [{"id": "onnx_serve", "label": "Serve", "processPerModel": false}],
    "transport": "private_socket",
    "launch": {
      "args": ["--socket", "{socket_path}", "--runtime-dir", "{runtime_dir}",
               {"when": "device_mode", "args": ["--device-mode", "{device_mode}"]}],
      "auth": {"kind": "env", "var": "PUMAS_PROVIDER_TOKEN"}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}}},
    "unload": "protocol_unload",
    "cancellation": "protocol_checkpoint",
    "privacy": {"env": {"ORT_DISABLE_TELEMETRY": "1"}, "reviewed": "2026-12-14"}
  },
  "access": {"managed": true, "external": {"supported": false},
             "nativeApi": {"public": false}},
  "adapter": {
    "tier": "pumas_protocol",
    "modelIdPolicy": "library_model_id",
    "modalities": {"source": "declared",
                   "declared": {"input": ["text"], "output": ["vector"]}}
  },
  "models": {"formats": ["onnx"], "layout": "package_directory"},
  "placement": {"deviceModes": ["auto", "cpu", "gpu"], "controls": {}},
  "presentation": {
    "panelLayout": [{"type": "version_manager"}, {"type": "runtime_profiles"},
                    {"type": "model_library", "config": {"filter": "onnx"}}],
    "sidebarPriority": 22,
    "enabledByDefault": true
  }
}
```

The variant list is shortened. The real one carries every build ADR 0009
lists, including Windows, macOS CoreML and the arm64 wheels, with their
reasons. `device_mode` would join the closed variable set.

What changes for ONNX:

- `pumas-onnx-host` is a separate binary crate (the current `onnx_host.rs`,
  `onnx_runtime/` and `ort`), built and published by Pumas's release
  workflow.
- `pumas-rpc` loses `--onnx-host` and stops linking `ort`, so
  `inference-plugins` no longer enables `pumas-library/onnx-runtime`.
- ONNX Runtime versions stay what ADR 0009 made them. The profile's launch
  combines the installed host program with the ORT version it pins.

ADR 0009 rejected a separate executable because of the per-platform staging,
packaging, notarization, SBOM and smoke work for "no behavioural gain". Its
own reasoning no longer holds:

- That pipeline is built once, for every Pumas-maintained worker program,
  rather than once per program.
- The gain is the end of the exception: one plugin shape, a main executable
  without a native inference SDK, and host fixes released without a Pumas
  release.

The Torch sidecar follows the same path. `torch-server/` is published as a
`pumas_release` artifact that the Torch plugin installs next to its runtime
venv. The inference build stops shipping it.

## Migration

### Existing backends

| Backend | Tier | What moves | What stays custom |
| --- | --- | --- | --- |
| Basalt | 1 | Settings and Thinking tables out of `inference_defaults.rs` and `serving_basalt.rs`; launch and readiness into the manifest; the `reasoning_content` and vision special cases into `pipeline` and modalities. `serving_basalt.rs` is deleted. | Nothing expected |
| Ollama | 1 | Launch, health (`/api/version`), load and unload request templates (already in `ollama.json` `api`), alias policy, its native API as passthrough routes, external profiles | Modelfile import (`importCommand`), until it is shown to fit a `prepare` step |
| llama.cpp | 1 + 3 | Dedicated mode launch, chat, completions, embeddings, rerank, `systemone`, `tts`, modalities from `/v1/models` | Router mode and presets (`serving_llama_cpp_router.rs`), MoE and layer placement planner (`llama_cpp_placement.rs`), `mmproj` pairing |
| ONNX Runtime | 2 | Host becomes `pumas-onnx-host`, speaking protocol 4. Installer becomes the `python_index` strategy with `native_archive` fallback. | Nothing in shared code. The host program is Pumas's. |
| Torch | 2 | Sidecar becomes a `pumas_release` artifact. Torch protocol 3 becomes Pumas provider protocol 4 over a private socket instead of port 8400. `torch_works_for` and the `served.provider == Torch` checks become capability queries. | Modality-set resolution stays in the Torch installer strategy options (`resolve_runtime.py`) |
| trellis.cpp | 3 | Launch, variants, driver check, readiness (log line plus health plus weight files), `restart_process` cancellation | Log-line progress parser and GLB check (`model_operations/mesh/`) |

### The `launcher-data/plugins` files

- Each existing JSON file becomes that plugin's full manifest in place.
  Today's fields are kept or renamed one to one:
  - `githubRepo` and `versionFilter` become `release.sources` and `variants`;
  - `connection` becomes `worker.readiness` and a port preference;
  - `modelCompatibility.supportedFormats` becomes `models.formats`;
  - `pythonConfig` becomes Torch's `pumasProgram` and venv options;
  - `api.*` becomes Ollama's lifecycle templates and `presentation.stats`;
  - `panelLayout`, `sidebarPriority` and `enabledByDefault` move into
    `presentation`.
- The behavior sections come from the `ProviderBehavior` constructors.
- `installationType` is replaced by `release.installer` and `worker.program`,
  and the unused `in-process` value is deleted.
- `torch.json` already names `MrScripty/Pumas-Library` as its repository. It
  becomes the Torch runtime's `python_index` source plus the sidecar's
  `pumas_release` source.
- `sd-cpp.json` and `strata.json` arrive with #235 and #236 and are migrated
  the same way.
- The README is rewritten to describe the manifest, the tiers and the review
  rule, replacing "a manifest alone cannot establish support".

### The open pull requests

**Recommendation for both: merge first and migrate later.**

- **#235 (sd.cpp).** It is in the 0.9.0 scope (FLUX.3 Image Klein, LTX-2.5,
  MiniMax-H3-Image). Rebuilding it on a system that does not exist yet would
  hold 0.9.0 behind this branch.
  - Its parts map directly onto this design: the `oci_layer` strategy, the
    ELF host-library check, component vocabularies, and a job-API adapter.
  - `sd-server`'s `/sdcpp/v1/jobs` API, recipe catalog and progress are not
    OpenAI-shaped, so sd.cpp lands as Tier 3. Its `/v1/images/generations`
    route alone would not carry video, edits, progress or cancellation.
  - It migrates in phase 3.
- **#236 (Strata).** The owner approved it on 2026-12-12. It serves chat on
  `/v1/chat/completions` with `/health`, so it becomes Tier 1 plus the
  `source_build` strategy and a `prepare` step. That makes it the cheapest
  proof of phase 3.
  - Merge it after #235. Both add `api/components.rs` and
    `model_library/components.rs` with the same record shape, so the second
    to merge reconciles one vocabulary registry. This is a merge conflict,
    not a design conflict.
  - If the owner prefers not to grow the migration list, #236 is the one PR
    that could instead wait and be rebuilt in phase 3. Looped Flash-Next was
    dropped, so nothing in 0.9.0 depends on it.

### Phases

The plugin branch is the integration branch for one phase at a time. Each
phase merges to `main` when it meets its exit criteria, so `main` never
carries half a phase and stays releasable. No phase changes the public
`/v1` shape.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 0 | This ADR accepted; open questions answered | Status Accepted |
| 1. Manifest registry | Manifest schema v1, embedded manifests, registry decoding with typed refusals. `ProviderBehavior` derived from manifests. `PluginId` and `PluginModeId` with unchanged serialization. Delete the `InProcessRuntime` leftovers. Frontend reads labels and modes from the backend; `PROVIDER_IDS` and label tables removed. | `get_runtime_providers` and `get_plugins` output for the six providers equals today's (contract fixture). Existing `runtime-profiles` files and routes load unchanged (round-trip fixture). The library-only build is unaffected. |
| 2. Pipeline stages | Settings merge, Thinking mapping, reasoning field, usage, error mapping as declared stages. Basalt's code becomes manifest data, and the llama.cpp and Ollama settings fix is moved onto the stage. | `serving_basalt.rs` merge code deleted. Saved settings and Thinking Level apply identically on Basalt, llama.cpp and Ollama (focused tests per stage, plus one live chat per provider when GPU time allows). |
| 3. Tier 1 and installers | Generic OpenAI-compatible adapter. `NativeRuntime` matches become strategies, with `acquisitionConsumer` values unchanged. Migrate Basalt, Strata and Ollama, then llama.cpp's Tier 1 part. Migrate sd.cpp to Tier 3 behind the `ServingAdapter` trait. Add the vLLM manifest. Native passthrough, the direct-access setting and external profiles, all driven by `access`. | The vLLM pull request changes only its manifest, icon and runtime doc page. Passthrough refuses undeclared routes with the declared list. Direct access is off for every existing profile after upgrade and is never offered for a Pumas-maintained worker. The serving dispatch `match` is gone. Live acceptance of vLLM stays pending until downloads are allowed and is reported as pending, not passed. |
| 4. Pumas provider protocol | Protocol 4 contract; ONNX host as `pumas-onnx-host`; Torch sidecar as a `pumas_release` artifact; release workflow publishes, signs and notarizes worker programs. | `--onnx-host` removed; `inference-plugins` no longer enables `pumas-library/onnx-runtime`; Torch and ONNX workers listen on no TCP port (private socket or pipe on all three platforms, except Torch on Windows while the risk below stays open); desktop packages contain no `torch-server/`; protocol 3 and the old host protocol accepted for the announced overlap; Windows, macOS and Linux smoke of each worker program. |
| 5. Provider-free shared code | Capability-named enums everywhere; the remaining provider-id comparisons replaced by capability queries; trellis.cpp behind the trait. | No `RuntimeProviderId` variant or plugin id is named outside manifests, `plugins/<id>/` adapters and their tests (checked by a test that scans for them). Frontend names no plugin. |

## Success measures

- A new backend with an OpenAI-compatible server is added by a manifest and
  its documentation, with no Rust or TypeScript change. Today the cheapest
  comparable addition, Basalt, touched 82 files.
- A non-standard backend is added by a manifest plus one adapter module and
  its tests. It does not touch the serving dispatch, gateway, model
  operations, process owner, version manager or frontend. #198 and #235
  touched 56 and 63 files.
- Shared code names no plugin. Today that is 37 equality checks in 11 files,
  about a dozen `match` statements, and 21 files naming llama.cpp alone.
- Saved settings, Thinking Level, usage and error reasons behave the same on
  every plugin that declares them. Today only Basalt applies saved settings.
- The gateway is the only address users and applications can use. No
  Pumas-maintained worker listens on a TCP port, and every third-party worker
  that supports a key refuses requests without Pumas's per-launch key.
- A Pumas-maintained worker program can be fixed and shipped without a Pumas
  release when its protocol does not change.
- Main stays releasable at every phase boundary. Existing profiles, routes,
  acquisition records and installed versions survive each phase without
  migration.

## Design admission

This is the composed-design check, summarized. It looks at the new modules,
seams and registry as a whole.

- **New permanent mechanisms:**
  - the manifest schema and its decoder;
  - the registry;
  - the `ServingAdapter` trait (seam);
  - the generic Tier 1 adapter;
  - the five installer strategies;
  - the pipeline stages;
  - the Pumas provider protocol;
  - the release workflow for worker programs.

  Each one replaces code that exists today in several copies. The deletion
  test holds. Removing the manifest brings back per-provider constructors and
  `NativeRuntime` matches. Removing the trait brings back the dispatch
  `match`. Removing the pipeline brings back per-handler settings merges.
- **Representative changes and what they touch.**

  | Change | Touches |
  | --- | --- |
  | Add vLLM | One manifest |
  | Change Basalt's Thinking mapping | One table |
  | Add a protocol capability | The protocol contract, the worker program and the gateway adapter for that capability |
  | Add a new installer source kind | One strategy, plus manifests that use it |
  | Add a new modality | Still a Pumas change (ADR 0005), as intended |

- **Interleavings removed.** Provider identity no longer selects behavior
  inside shared code. Capabilities do. Presentation, installation, launch
  and request shaping have separate manifest sections, owned by one registry.
- **Necessary complexity that remains** is contained in the Tier 3 adapters:
  llama.cpp router and placement, sd.cpp jobs, trellis.cpp progress and GLB
  checks.
- **Authority scope.** One artifact carries several concerns (presentation,
  install, launch, pipeline). That is admitted because one reviewed change to
  a backend changes them together, and each section is validated on its own.
  The library's model records, the acquisition owner and the process owner
  keep their own authority; the manifest only references them.

## Alternatives considered

- **Keep compile-time providers and add helpers.** Rejected. The measured
  cost is structural: every backend edits the same closed enums, dispatch
  `match`es and frontend tables, and cross-cutting stages are re-implemented
  or forgotten. Helpers reduce lines but not the number of places a backend
  must be named.
- **Dynamic libraries (Rust `cdylib` or C ABI plugins loaded into Pumas).**
  Rejected:
  - Rust has no stable ABI, so a C ABI would mean `unsafe` FFI at every call.
  - A crashing plugin takes down Pumas and every other runtime.
  - ADR 0009 already showed that native inference libraries do not coexist
    well in one process (ONNX Runtime keeps the first library loaded).
  - Each library would also need per-platform signing.
  - The runtimes are already separate processes, and the plugin boundary
    should sit where they do.
- **WebAssembly adapters (a component-model host in Pumas).** Rejected for
  now:
  - Adapters mostly do HTTP, streaming and process descriptions, which the
    manifest and the generic adapter express without a sandbox runtime.
  - A WASM host adds a large dependency and a capability-wiring layer for
    code that today only the owner writes.
  - Revisit if third parties are to ship adapters that Pumas does not
    review.
- **Everything over an out-of-process protocol** (every plugin ships an
  adapter process that speaks the Pumas protocol, like a language server).
  Partly adopted as Tier 2. Rejected as the only tier, because it puts a shim
  process in front of servers that are already OpenAI-compatible (vLLM,
  llama-server, Basalt), adding latency, a component per backend to build and
  sign, and a second lifecycle, for no behavioral gain.
- **Read manifests from the launcher root at runtime** (today's
  `PluginLoader` behavior). Rejected for behavior. Launch templates in a
  writable location would be an execution path without review.
- **A scripting or expression language in manifests.** Rejected. Conditional
  behavior belongs in a reviewed adapter. Typed substitution and presence
  checks are the limit.
- **Make every backend Tier 1 by requiring an OpenAI-compatible server.**
  Rejected. It would force wrapped libraries to duplicate the public facade
  (ADR 0002's reason) and would lose load control, progress and the video,
  mesh and audio shapes.

## Risks

- **Private transport on Windows for the Python worker.** Rust serves HTTP
  over a named pipe without trouble. Whether the Torch worker's ASGI server
  can serve over a named pipe or a Windows `AF_UNIX` socket must be shown in
  phase 4. Until it is, Torch on Windows keeps `loopback_http` with its
  per-launch token, and that is reported as a known exposure, not silently
  accepted.
- **Template creep.** Pressure to express runtime quirks in the manifest.
  Mitigation: the closed variable set and the custom-code bar. A quirk that
  needs logic goes to an adapter.
- **Generic behavior hides runtime differences** (tool-call parsers,
  reasoning parsers, partial OpenAI coverage). Mitigation: capabilities and
  modalities come from what the running server reports where it reports
  them. Unmapped errors stay `provider_failure` with the runtime's own
  message.
- **llama.cpp regressions.** It is the most used backend. It migrates last
  within phase 3, with its router and placement code unchanged behind the
  trait.
- **Worker-program distribution.** ONNX and Torch need a download before
  first use, and the release workflow gains per-platform builds, signing,
  notarization and SBOMs. Offline first use needs the same answer runtimes
  already have.
- **Protocol overlap** doubles the Tier 2 test matrix for one release.
- **Unpinned upstreams can change flags or add telemetry.** Verified
  combinations stay evidence, and manifest updates re-review privacy. A
  launch that fails because of a changed flag is refused with the runtime's
  own message.
- **Profiles that name a removed plugin** are listed as unavailable with the
  reason, rather than failing the whole snapshot.

## Consequences

- Backends become data. Review moves from Rust diffs across a dozen modules
  to a manifest and, at most, one adapter.
- The `inference-plugins` feature contains the plugin host only: registry,
  adapters, installer strategies and process owner. It contains no runtime
  and no worker program. This narrows the owner's 2026-12-01 description,
  under which `torch-server/` source was plugin code in the build.
- The [runtime installations and model adapters
  plan](../plans/runtime-installations-and-model-adapters/plan.md) overlaps
  this design (shared installation identity, registered adapters). It should
  be re-planned against this ADR before its R1 starts.
- ADR 0001's "Revisit When: a descriptor-driven identity source can replace
  synchronized hard-coded registries" is the trigger this ADR answers.

## Open questions for the owner

1. **Torch sidecar distribution.** Should `torch-server/` leave the inference
   build and become a managed download (recommended, for symmetry with the
   ONNX host)? This ends "every runtime runs the sidecar of the running
   Pumas" and replaces it with protocol negotiation.
2. **Who may add plugins.** Recommended: only reviewed manifests in this
   repository. Alternatives: a local developer mode that loads unreviewed
   manifests marked as such, or a signed manifest index so new plugins arrive
   between releases.
3. **Signing beyond digests.** Are SHA-256 digests from Pumas's GitHub
   releases enough for Pumas-maintained worker programs, or should they also
   carry a detached signature (minisign or Sigstore), with the key
   management that brings?
4. **vLLM and SGLang scope.** Both are Linux-only upstream (CUDA now, ROCm
   later). Is Linux-only acceptable for them, and which comes first?
5. **Order of #235 and #236.** Merge both first, #235 then #236, and migrate
   them in phase 3 (recommended)? Or hold #236 and rebuild it on the plugin
   system?
6. **Branch integration.** Merge to `main` at each phase exit (recommended),
   or land the plugin branch once at the end?
7. **External OpenAI-compatible servers.** Should one generic "external
   OpenAI-compatible" manifest cover LM Studio and similar servers that the
   user runs, instead of one manifest per product?
8. **ONNX host versions.** One active host program for all ONNX Runtime
   versions (recommended), or a host program chosen per ORT version?
9. **Direct access.** Is the opt-in "Direct access" setting wanted in the
   first plugin release, or should native passthrough through the gateway
   ship alone first? And is LAN exposure, even behind a second opt-in and a
   key, wanted at all?
10. **Usage.** Is per-response usage projection enough, or should Pumas also
    keep per-model usage totals?
