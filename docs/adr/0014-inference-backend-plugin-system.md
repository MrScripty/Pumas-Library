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
  public facade and the private protocol stays. Two of its rules change:
  - the exact-match protocol rule becomes "a protocol in the set the running
    Pumas supports" (section 12);
  - the sidecar moves out of the Pumas package.
- [ADR 0009](0009-onnx-runtime-downloaded-runtime.md). Its "Host form"
  (`pumas-rpc --onnx-host`) is replaced by a separately distributed host
  program. Its version management, execution-provider, CUDA, telemetry and
  refusal decisions stay.
- ADR 0011 (stable-diffusion.cpp, #235) and ADR 0012 (Strata, #236), once
  merged. Their runtime-specific registrations move into manifests and
  adapters; their decisions stay.

It builds on:

- [ADR 0005](0005-modality-primitives.md): capabilities follow declared
  modalities;
- [ADR 0007](0007-model-declarations.md): Pumas reads declarations and holds
  no per-model code;
- [ADR 0010](0010-video-and-3d-modalities.md): artifacts and long-running
  generation;
- [ADR 0013](0013-library-volumes.md): every online volume's payload
  directory is a model containment root, which worker model roots must
  include. This ADR also depends on a payload path resolver and on volume
  moves treating served models as held (section 8). These may need their own
  amendment to ADR 0013.

Affected boundaries:

- `pumas-core`:
  - `providers/` (`ProviderBehavior`, `ProviderRegistry` and the
    provider-named enums);
  - `models/runtime_profile.rs` (`RuntimeProviderId`, `RuntimeProviderMode`);
  - `config.rs` (`AppId`);
  - `plugins/` (`PluginConfig`, `PluginLoader`);
  - `model_library/volumes/` (a payload path resolver; the move's holder
    check for served models);
  - `serving/` (placement, run options);
  - `runtime_profiles/` (launch specs, launch strategy, the platform
    qualification table in `process_owner.rs`);
  - `models/inference_defaults.rs`;
  - `runtime_profiles.rs` (`RuntimeProviderAdapter`,
    `RuntimeProviderAdapters`);
  - the `*_distribution.rs` modules;
  - `onnx_runtime/`;
  - the public Rust API in `lib.rs`, which native consumers link.
- `pumas-app-manager`: `version_manager/installer.rs` (`NativeRuntime`) and
  `installer/*`.
- `pumas-rpc`:
  - `handlers/serving*.rs` and `openai_gateway*.rs`;
  - `handlers/model_operations*`;
  - `onnx_host.rs` and the `--onnx-host` flag;
  - `handlers/plugins.rs` (`check_plugin_health`, `call_plugin_endpoint`)
    and the provider-named JSON-RPC methods (`ollama_*`, `torch_*`,
    `launch_*`, `stop_*`, `is_*_running`);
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
  version filter, supported formats, Python config, stats and lifecycle
  request templates, and panel layout. `PluginLoader` reads it from the
  launcher root at runtime.
  - The calm shell uses only `id`, `displayName` and `description` from
    `get_plugins`. Its icons come from a map in `calm/engines.ts`, and no
    frontend code renders `panelLayout`.
  - Two RPCs do act on the file. `check_plugin_health` probes
    `connection.defaultPort` plus `healthEndpoint`. `call_plugin_endpoint`
    sends requests built from the `api.*` templates (Ollama's load and
    unload, for example) through `PluginApiProxy`.
  - So a writable copy in the launcher root already shapes HTTP requests that
    Pumas sends;
- a `RuntimeProviderAdapter` implementation registered in
  `RuntimeProviderAdapters::builtin()` (`pumas-core/src/runtime_profiles.rs`),
  which validates profiles per provider. This is a second per-provider
  registry beside `ProviderRegistry`;
- a `<provider>_distribution.rs` module in `pumas-core` (Basalt, llama.cpp,
  ONNX Runtime, trellis.cpp), plus `trellis_runtime.rs` in `pumas-rpc`. These
  hold asset selection, required-file lists, host GPU probes, model-file
  lists, version windows and restart policy;
- provider-named public JSON-RPC methods:
  - the `ollama_*` and `torch_*` families;
  - `launch_ollama` and `launch_torch`;
  - `stop_ollama` and `stop_torch`;
  - `is_ollama_running` and `is_torch_running`;
- for Basalt, a Cargo feature (`basalt`) and
  `basalt_distribution::available()`, which decide whether it is registered
  at all;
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

Each one touched most of these:

- the provider enum and the provider registry;
- launch specs and launch strategy;
- the process owner's platform table;
- the serving dispatch and model operations;
- the RPC contract and the desktop contract;
- the frontend.

Shared code that names providers today:

- `RuntimeProviderId::LlamaCpp` appears in 21 non-test source files.
- About a dozen `match` statements branch on the provider or its adapter
  kind:
  - the six-arm serving dispatch in `handlers/serving.rs`;
  - `model_operations.rs`, `runtime_modalities.rs` and `speech.rs`;
  - the platform tables in `process_owner.rs`;
  - the `matches!` that picks a health-check URL in `launch_specs.rs`.
- 37 lines in 11 production files compare a value with a `RuntimeProviderId`
  variant using `==` or `!=`. 16 of them are in `model_operations.rs` and 7
  in `openai_gateway.rs`.
  - The count is of matches of `(==|!=) *(crate::models::)?RuntimeProviderId::`
    outside test files and test modules.
  - A pattern without the `crate::models::` prefix finds 36 in 10 files.
- In the frontend, about 19 non-test files name a provider or app id. They
  include:
  - `PROVIDER_IDS` in `useServingStatus.ts`, which drops snapshot rows for an
    unknown provider;
  - the label tables in `runtimeProviderDescriptors.ts`;
  - `SHIPPED_ICONS` in `calm/engines.ts`;
  - the `appId === 'torch'` branches in `InstallDialog.tsx`;
  - the `'ollama'` defaults in `useVersions.ts` and
    `useInstallationManager.ts`;
  - the legacy start and stop in `App.tsx`;
  - `TorchStartupTrial.tsx`;
  - the Ollama section of `EnginePage.tsx`.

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
  (ADR 0009) and `torch-server/` (26 Python source files and 23 test files,
  ADR 0002).
  - **The Torch sidecar** speaks a versioned private protocol behind the
    public gateway:
    - handshake `{status, protocol, capabilities}` on `/health`;
    - control routes `/api/load`, `/api/unload`, `/api/slots`, `/api/status`,
      `/api/devices` and `/api/configure`;
    - work routes `/api/images/generate`, `/api/videos/generate` (with
      NDJSON progress), `/api/audio/*`, `/api/text/embeddings` and
      `/api/text/rerank`;
    - OpenAI-shaped text routes mounted under `/v1` (`/v1/models`,
      `/v1/chat/completions`, `/v1/completions`), which the gateway proxies.
  - **The ONNX host** speaks a different private protocol, with a different
    shape:
    - its `/health` returns `{ready, runtime_version, execution_provider,
      error}`, with no protocol number and no capability list;
    - its routes are `/v1/sessions/load`, `/v1/embeddings` and `/v1/rerank`;
    - it has its own token header and passes the model root with each load
      request (`onnx_runtime/host_protocol.rs`).

  The owner asked why ONNX and Torch are exceptions instead of plugins.

The ONNX host's form is the clearest exception. It is a flag on the main
executable, so the `inference-plugins` feature links `pumas-library/onnx-runtime`
into `pumas-rpc`. The Torch sidecar's source ships inside every inference
build. Under the 2026-12-01 clarification, the inference feature is "plugin
code". No plugin code is loaded at runtime. Only the ONNX host loads a
library at runtime, the ONNX Runtime library.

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
      {"kind": "python_index", "installer": "python_index", "project": "example",
       "indexes": ["https://pypi.org/simple"]},
      {"kind": "github_release", "installer": "native_archive", "repo": "owner/name",
       "assets": {"linux-x86_64+cuda12": "name-*-linux-x64-cuda12.tar.gz"}},
      {"kind": "oci_layer", "installer": "oci_layer", "image": "ghcr.io/owner/name",
       "path": "/app/bin"},
      {"kind": "git_source", "installer": "source_build",
       "repo": "https://github.com/owner/name", "ref": "main"}
    ],
    "acquisitionConsumer": "runtime.example",
    "includePrereleases": false,
    "compatibleVersions": ">=1.4",
    "versionTag": "{upstream_tag}+{variant}",
    "entry": {"linux": "bin/example-server", "windows": "bin/example-server.exe"},
    "python": null,
    "cudaLibraries": {"from": "python_index", "packages": ["nvidia-cuda-runtime"]},
    "hostTools": [{"name": "cmake", "minVersion": "3.24"}]
  },

  "storage": {
    "versionsDir": "example-versions",
    "activeVersionMarker": ".active-version-example",
    "runtimeDirSegment": "example",
    "appIdAliases": ["example.cpp"]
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
    "modes": [{"id": "example_serve", "label": "Serve", "processPerModel": true}],
    "transport": "private_socket | stdio | loopback_http",
    "container": null,
    "launch": {
      "args": ["serve", "{model_path}", "--host", "{host}", "--port", "{port}"],
      "env": {"EXAMPLE_NO_TELEMETRY": "1"},
      "auth": {"kind": "env | file | loopback_only", "var": "EXAMPLE_API_KEY"}
    },
    "serveOptions": [
      {"key": "loop_passes", "type": "integer", "min": 2, "max": 8,
       "requiresComponentRole": "adapter", "args": ["--loop-passes", "{value}"]}
    ],
    "readiness": {
      "health": {"path": "/health", "expect": {"status": 200},
                 "report": {"model": "/model", "loaded": "/loaded",
                            "contextSize": "/max_context", "imageInput": "/images"}},
      "modelListed": {"path": "/v1/models", "field": "$.data[*].id"},
      "logLine": "listening on http://",
      "readyFile": null,
      "failureLog": {"files": ["engine.log", "server.log"], "lastLines": 20}
    },
    "prepare": null,
    "admission": "serial | runtime",
    "unload": "stop_process | protocol_unload | router_unload | http_request",
    "unloadRequest": null,
    "cancellation": "close_connection | protocol_checkpoint | job_cancel | restart_process",
    "privacy": {"env": {"DO_NOT_TRACK": "1"}, "reviewedThrough": "1.4.2",
                "reviewed": "2026-12-14"},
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
    "custom": {"id": "example", "parts": ["placement", "model_registration"]},
    "endpoints": {
      "chat": "/v1/chat/completions",
      "completion": "/v1/completions",
      "embedding": "/v1/embeddings",
      "rerank": "/v1/rerank"
    },
    "modelIdPolicy": "library_model_id | gateway_alias",
    "gatewayAliasPolicy": "library_model_id | ollama_model_name",
    "modalities": {
      "runtime": {"path": "/v1/models", "input": "$.data[*].architecture.input_modalities"},
      "byModelType": {"llm": {"input": ["text"], "output": ["text"]},
                      "vlm": {"input": ["text", "image"], "output": ["text"]}}
    }
  },

  "models": {
    "formats": ["safetensors"],
    "layout": "package_directory | primary_file",
    "paths": "resolved_files | resolved_directory_view",
    "components": {
      "recipe": "none | optional | required",
      "slots": [{"id": "vae", "required": false, "role": "weights",
                 "arg": ["--vae", "{file}"]}],
      "alternatives": [{"requiredAny": ["tae", "vae"]}]
    }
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
    "settings": [
      {"key": "temperature", "target": "request", "field": "temperature"},
      {"key": "context_length", "target": "control", "control": "context_size"},
      {"key": "sampler", "target": "request", "field": "sample_method",
       "choices": {"from": "runtime"}}
    ],
    "thinking": {"none": {"chat_template_kwargs": {"enable_thinking": false}},
                 "high": {"reasoning_effort": "high"},
                 "max": {"reasoning_effort": "max"},
                 "aliases": {"xhigh": "max"},
                 "explicitAliases": ["reasoning_effort", "chat_template_kwargs.enable_thinking"]},
    "reasoningField": "reasoning_content",
    "usage": {"source": "response_usage", "streamOption": "stream_options.include_usage"},
    "errors": [{"status": 400, "match": "maximum context length",
                "code": "request_limit"}]
  },

  "presentation": {
    "sidebarPriority": 30,
    "enabledByDefault": true
  }
}
```

Field rules:

- **Identity.**
  - `id` is the app id, matching `[a-z0-9-]`.
  - `providerId` is the persisted provider id, matching `[a-z0-9_]`. It
    defaults to `id` with `-` replaced by `_`.
  - The existing six keep their exact values (`llama-cpp` / `llama_cpp`,
    `onnx-runtime` / `onnx_runtime`, and so on).
  - Mode ids are written out in full in the manifest and must be unique
    across all plugins. They are the persisted `RuntimeProviderMode` values.
    Existing values (`llama_cpp_router`, `onnx_serve`, `trellis_serve`, and
    `sd_serve` once #235 merges) are kept verbatim. New plugins start their
    mode ids with their provider id by convention.
- **Persisted install state keeps its names.** `storage` records each name
  today's code derives:
  - the versions directory (`<id>-versions`);
  - the active-version marker (`.active-version` is shared by Ollama and
    llama.cpp today, `.active-version-<id>` for the others);
  - the runtime-profile directory segment;
  - the `AppId::from_str` input aliases (`llamacpp`, `llama.cpp`,
    `trellis.cpp`, and so on).

  The six existing manifests copy today's values, so no file moves.
  `acquisitionConsumer` keeps the persisted acquisition names in the same
  way.
- **Templates are argument vectors, never shell text.**
  - Each array element is one argv element.
  - `{name}` substitutes one typed value from a closed set Pumas defines:
    `host`, `port`, `model_path`, `model_dir`, `alias`, `context_size`,
    `device_mode`, `runtime_dir`, `scratch_dir`, `api_key_file`,
    `socket_path`, `file`, `value`.
  - A `{"when": var, "args": [...]}` element is included only when the
    variable has a value.
  - Path variables are filled by the model path resolver (section 8). They
    are real paths, or container-side paths for a containerized worker,
    never library paths that go through a symlink.
  - Each flag has one source. A placement control or serve option emits its
    own arguments; the launch template does not repeat them.
  - There are no expressions, conditionals on values, loops or string
    functions. Anything that needs them belongs in an adapter.

  This keeps the manifest data, satisfies the standards rule on generated
  command text (structured arguments, no concatenation), and keeps the
  manifest from turning into a scripting language.
- **Serve options.** `serveOptions` declares the extra typed options a serve
  request may carry for this plugin, with bounds and the arguments they emit.
  An example is Strata's `loop_passes`, which #236 adds to
  `ModelServingConfig`.
  - A typed field that already exists in `ModelServingConfig` keeps its name
    and its place in the public request.
  - New plugin options go in one additive `options` object on the serve
    request.
  - Pumas validates them against the manifest and refuses any undeclared
    option with its reason.
- **Secrets never go on argv.** `auth.kind` says how the key reaches the
  worker:
  - `env`;
  - `file`: a file in the profile's scratch directory, mode 0600, as sd.cpp's
    `--api-key-file` in #235;
  - `loopback_only`, for a runtime with no such channel. Its port is then
    usable by any local program, which the manifest review must accept
    explicitly (section 2).

  Tier 2 workers keep today's per-backend-process token, which reaches them
  only through the environment. That keeps today's rule that a worker left
  running by an earlier backend refuses the new one. Tier 1 workers get a key
  generated for each launch.
- **Privacy is declared and reviewed.**
  - `privacy.env` lists every environment opt-out the runtime documents.
  - `offline.env` keeps runtimes from fetching models or code. Pumas, not the
    runtime, downloads; ADR 0012 in #236 states the same rule.
  - Both are set in addition to the child-environment allowlist
    (`platform::child_environment`).
  - An opt-out that needs an API call instead of an environment variable,
    such as ONNX Runtime's on Windows (ADR 0009), can only exist in a
    Pumas-maintained worker, which makes the call itself.
  - `privacy.reviewedThrough` names the newest upstream version reviewed. How
    newer versions are treated is in section 9.
- **Variants replace hard-coded platform tables.** The qualified, planned and
  out-of-scope reasons now in `process_owner.rs` (`platform_plan`), and the
  build lists in ADR 0009, ADR 0010 and #235, become `variants` entries.
  Variant ids are unique within a manifest. The host fit order is derived
  from `requires` against observed host facts (driver CUDA major version,
  compute capability, glibc).
- **Version windows are compatibility facts, not pins.**
  `release.compatibleVersions` states the oldest upstream release the plugin
  works with (Basalt's 0.5.6 floor today, the ONNX C API floor in ADR 0009).
  Newer releases are listed without a ceiling unless the manifest records
  why one exists.
- **Modalities come from the runtime first.**
  - `adapter.modalities.runtime` says where the running worker reports them
    (`/v1/models` architecture, a health field, a Tier 2 load result).
  - `byModelType` supplies them per library model type when the runtime
    reports none. Torch's audio models, ONNX pooled output and a VLM on vLLM
    therefore each get the right set.
  - A plugin never declares one static set for every model.
- **Admission is declared.**
  - `serial`: Pumas admits one generation per profile and refuses others as
    busy, as for trellis.cpp today.
  - `runtime`: the runtime queues and batches itself (vLLM, llama-server);
    Pumas applies only its shared admission permits.
  - Device leases inside a Tier 2 worker stay the worker's.
- **Everything is validated before it ships.** Manifests are compiled in, so
  an invalid manifest is a build defect.
  - A test in the plugin registry decodes every embedded manifest with its
    schema version, rejects unknown fields, and checks every cross-field
    rule. The rules: each mode has a launch; each endpoint belongs to a
    declared task; each control has arguments; each component alternative
    names declared slots; ids are unique.
  - CI fails on any violation.
  - The runtime decoder applies the same checks, so a defect that slips
    through disables only that plugin, with its reason. It never yields a
    partial plugin and never fails startup.
- **Required and optional sections.** Identity, `release`, `variants`,
  `worker` and `adapter` are required. The others are optional, each with
  one documented default:
  - `storage` defaults to names derived from `id`;
  - `access` defaults to managed only, with no native API;
  - `pipeline` defaults to no saved settings applied, no Thinking mapping and
    no error mapping;
  - `presentation` defaults to the end of the list, disabled.

  Optional is not the same as unknown: a field the schema does not define is
  still rejected.
- **Where the registry lives.**
  - The manifest schema, decoder and registry are in `pumas-core`, which takes
    manifests as input and embeds none.
  - `pumas-rpc`, the composition root, embeds the manifests at build time and
    passes them in. The basalt feature includes `basalt.json` only when it is
    enabled, which replaces `basalt_distribution::available()` as the
    registration switch.
  - The library-only build passes no manifests, so it carries no launch
    templates.
  - Tier 3 adapters live in `pumas-rpc/src/plugins/<id>/`.

### 2. Plugin processes are private workers

The Pumas gateway (`/v1`, model operations, the JSON-RPC methods) is the only
endpoint users and applications use. A managed plugin process is a **private
worker** of Pumas, not a server for anyone else:

- A worker's address is never part of a public contract. It is not listed in
  `/v1/served-models` or `/v1/capabilities`, and the GUI and documentation do
  not offer it as something to connect to.
- The calm engine view stops showing a worker URL (`Engine.endpointUrl`, and
  the URL passed to the Ollama section of `EnginePage.tsx`) and shows the
  gateway instead. The exception is a profile on which the user has turned
  on direct access (section 3).
- External profiles point at a server the user runs. They are the user's own
  servers and are unaffected.
- Today this is not true everywhere. Managed profiles listen on loopback TCP
  ports derived from a base port plus a hash of the profile id: Torch
  8401–18400, llama.cpp from 18081, and so on (`launch_specs.rs`). The legacy
  `launch_torch` path uses 8400. Any local program can reach these ports.
  The Torch token protects every route except `/health`, but the port is
  still a second address beside the gateway, which ADR 0002 warned against.

**Existing address fields and settings.**

- `RuntimeProfileStatus.endpoint_url`, `ServedModelStatus.endpoint_url` and
  `ServingEndpointStatus.endpoint_url` are already optional. They stay in
  the contracts with their meaning:
  - they are absent for a `private_socket` worker, whose address is not a URL
    and not public;
  - they carry the loopback URL for a `loopback_http` worker, as now;
  - an additive `transport` field says which case applies.
- `RuntimeEndpointUrl` stays an http(s) URL type. The socket or pipe address
  is internal process-owner state and never enters a contract.
- A persisted explicit `port` or `endpoint_url` on a managed third-party
  engine's profile (for example the default Ollama profile's
  `127.0.0.1:11434`) is honored as before (section 3, "Upgrade"). It is shown as **direct access on loopback** (section 3), so
  nothing a user or tool relies on changes silently. Only implicit ports
  change, from hash-derived to random per launch.
- RPCs that take a caller-named `connection_url` (`torch_*`, `ollama_*`)
  keep working for servers the caller names. For an owned worker they
  resolve the worker through the process owner instead of a URL; see
  section 10 for their future.
- `check_plugin_health` and `call_plugin_endpoint` resolve the profile's
  worker through the registry and the process owner, not through
  `defaultPort`.

**Transport is a manifest field** (`worker.transport`). The protocol messages
do not change with it.

| Transport | Used by | Address |
| --- | --- | --- |
| `private_socket` | Workers Pumas maintains (Tier 2: ONNX host, Torch sidecar) | Linux and macOS: a Unix domain socket in a short directory Pumas creates for the instance with mode 0700. Windows: a named pipe with a random name, restricted to the current user. Passed to the worker as `{socket_path}`; details below. |
| `stdio` | Allowed for a worker that serves one request at a time | The worker's stdin and stdout, which Pumas holds |
| `loopback_http` | Third-party engines that only offer HTTP (vLLM, SGLang, llama-server, Basalt, trellis-server, sd-server, Strata) | A random free loopback port chosen by Pumas, with a per-launch key where the engine supports one |

**For Pumas-maintained workers, `private_socket` replaces the listening
port.** HTTP/1.1 runs unchanged over the socket or pipe, so the Pumas
provider protocol keeps its paths, JSON bodies, NDJSON streams and error
shapes. What changes is who can connect:

- There is no port to allocate and none can conflict.
- Other programs cannot reach the worker. Only the current user can open the
  socket or pipe (details below).
- The worker dies with Pumas. The existing parent-death machinery stays:
  `PR_SET_PDEATHSIG`, the kill-on-close Job, the macOS watcher and the
  parent-PID variable.
- The per-backend token stays as defense in depth, but it no longer guards
  the only boundary.

Mechanics the implementation must follow:

- **Unix socket path.** `sun_path` holds 108 bytes on Linux and 104 on macOS,
  and a launcher root can be longer than that by itself. The socket
  therefore never lives under the launcher root:
  - Linux: `$XDG_RUNTIME_DIR/pumas/<random>/w.sock`, or
    `/tmp/pumas-<uid>/<random>/w.sock` when that variable is unset;
  - macOS: `$TMPDIR/pumas/<random>/w.sock`.

  Each directory is mode 0700 and owned by the user. Pumas removes it when
  the worker stops, and removes orphans at startup, along with the stale-
  instance scans.
- **Windows named pipe.** The worker is the pipe server and creates every
  instance itself, one per concurrent connection, with
  `PIPE_UNLIMITED_INSTANCES`:
  - Pumas chooses a random name `\\.\pipe\pumas-<random>` and passes it to
    the worker;
  - the worker creates the first instance with
    `FILE_FLAG_FIRST_PIPE_INSTANCE` and a security descriptor that admits
    only the current user, so a squatter who created the name first makes
    the launch fail instead of being trusted;
  - Pumas treats the pipe as ready only after the custody check below.
- **Custody and readiness.** Today ownership is proven by attributing a TCP
  listener to the owned process tree (`owns_listener`, the Job's TCP table on
  Windows, `lsof` on macOS). For sockets and pipes it is proven by the
  server-side process id:
  - `SO_PEERCRED` on Linux;
  - `LOCAL_PEERPID` on macOS;
  - `GetNamedPipeServerProcessId` on Windows.

  That pid must belong to the instance's owned process tree. Readiness is
  that check plus the protocol handshake. A worker that fails it is stopped
  and the launch is refused with the reason.
- **Client.** The provider clients use reqwest for TCP today. Over a socket
  or pipe they use hyper's HTTP/1.1 client on a tokio `UnixStream` or named
  pipe client, behind the same provider-client type, so callers do not
  change.
- **Server.** The Rust ONNX host serves with hyper on the same streams. The
  Torch worker's ASGI server must bind a Unix socket on Linux and macOS, and
  a named pipe or an `AF_UNIX` socket on Windows. The Windows case is a risk
  to prove in phase 4 (see Risks).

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

  Any other path is refused with HTTP 404 and `invalid_request`, and the
  reason lists the declared routes.
- The client authenticates to the gateway as for any other route. Pumas adds
  the worker's per-launch key itself, so the worker key never leaves Pumas.
- Pumas knows the profile's lifecycle. A request for a profile that is
  stopped, starting or being replaced is refused with
  `capability_unavailable` and the profile state as the reason, instead of
  failing at a dead port.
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
- **Upgrade.** A profile that already has a saved explicit port or endpoint
  (the default Ollama profile's `127.0.0.1:11434`, for example) starts with
  direct access on loopback, so nothing that relies on it breaks. Where the
  engine has no key channel (Ollama), the status says so. A saved port on a
  Pumas-maintained worker's profile (Torch) is not kept, because those
  workers never get direct access; the profile shows a notice saying so.
  Every other profile starts with direct access off.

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

A tier is chosen per capability, not per plugin.

- Most plugins use one tier for everything. `adapter.tier` is the default,
  and a manifest may name a different tier for a capability.
- A Tier 3 adapter may also supply parts of a plugin's behavior (placement
  planning, model registration) while its requests stay on Tier 1.
  `adapter.custom.parts` lists which parts.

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
  - text generation, which the Torch sidecar serves today on OpenAI-shaped
    `/v1` routes that the gateway proxies. Protocol 4 keeps it as a
    capability on the private transport. The routes stay private, so ADR
    0002's rule against a second public `/v1` still holds;
  - status, device and configuration routes (`/api/status`, `/api/devices`,
    `/api/configure`);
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
- The first general version is protocol 4.
  - Torch protocol 3 stays supported for the migration overlap (section 12).
  - The current ONNX host protocol has no protocol number or capability
    list, so there is nothing to negotiate. It is not carried over. The ONNX
    host moves to protocol 4 in the same release that ships it as a separate
    program, and `pumas-rpc --onnx-host` is removed in that release.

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

llama.cpp is the main mixed case:

- Its chat, completions and embeddings use Tier 1.
- Its custom parts are the router (presets, router unload) and the layer and
  MoE placement planner. This is the code in `serving_llama_cpp_router.rs`
  and `runtime_profiles/llama_cpp_placement.rs`, which no other runtime
  shares.
- Its audio paths (`/props`, `/tts`) also stay custom.

So section 8's planners are not generic. A plugin's placement controls are
data, but a planner that turns free memory into layer or expert counts is
Tier 3 code named in `adapter.custom.parts`.

Ollama is Tier 3 for everything except chat:

- `/api/create` registers a library model under an Ollama name;
- its gateway alias policy is the Ollama model name;
- its load and unload go through the Ollama API (`keep_alive`);
- it has no API key channel and no private transport, so it is
  `loopback_only`.

When Pumas manages Ollama, it launches `ollama serve` with `OLLAMA_HOST` set
to a random loopback port. The persisted default `127.0.0.1:11434` is
honored as direct access (section 2).

### 5. Shared request pipeline stages

These stages run in the gateway and model operations for every plugin, in a
fixed order. The manifest's `pipeline` section configures each one. No
handler codes any of them per provider.

1. **Admission.** Capability and modality checks (ADR 0005), unchanged.
2. **Settings merge.** Saved per-model inference settings
   (`get_inference_settings`, `InferenceParamSchema`) fill each request option
   the caller omitted.
   - Settings stay per model. They are stored per model and their schema
     follows the model's type and format, so a model served by two plugins
     keeps one set of saved values. The per-format tables in
     `inference_defaults.rs` stay the schema source.
   - `pipeline.settings` says which keys the plugin can apply and where each
     goes: a request field, or a launch control. For example,
     `context_length` becomes the `context_size` control, applied at the next
     launch. Choices may come from the runtime (`choices.from: runtime`), as
     sd.cpp's sampler and scheduler lists do in #256.
   - The GUI edits the per-model schema and shows, for each key, whether the
     serving plugin applies it.
   - A saved key the plugin cannot apply is skipped, and the skip is
     reported in the response's Pumas metadata. The saved value stays.
   - Caller fields are never refused for being outside `pipeline.settings`.
     The `/v1` gateway passes through fields it does not model, as now. Only
     model-operations options, which are Pumas's typed contract, keep today's
     refusals (`options.sampling is unavailable for this provider`).
   - The llama.cpp and Ollama fix now in flight becomes the first consumer of
     this stage when it lands.
3. **Thinking Level mapping.** Pumas owns one vocabulary (`none`, `minimal`,
   `low`, `medium`, `high`, `max`).
   - `pipeline.thinking` maps each level to the request fields the runtime
     understands (`reasoning_effort`, `chat_template_kwargs.enable_thinking`,
     a token budget).
   - The GUI offers only the levels the serving plugin maps.
   - A level the caller sends explicitly that the runtime cannot express is
     refused with `invalid_request` and the reason. It is never rounded.
   - A saved level the runtime cannot express is skipped and reported, like
     any other saved setting (stage 2). A saved value never fails requests.
   - `explicitAliases` is the table `has_explicit_option` hard-codes for
     Basalt today. A caller field in that list counts as an explicit choice,
     so the saved level does not override it.
   - Dialect values map onto the vocabulary. Basalt's `xhigh`, which
     `inference_defaults.rs` accepts as an alias of `max`, is declared as
     `"aliases": {"xhigh": "max"}`.
4. **Response normalization.** `reasoningField` names the runtime's reasoning
   output, projected to the public field. `usage` names where token usage
   comes from (the response `usage`, or the final stream chunk when
   `stream_options.include_usage` is set). Pumas projects usage to the public
   shape and never estimates it. A runtime that reports none yields none.
5. **Error and refusal mapping.** `pipeline.errors` maps a runtime's status
   plus a message pattern to an existing model-operations code
   (`request_limit`, `capability_unavailable`, `unsupported_modality`,
   `invalid_request`).
   - Out of memory maps to `capability_unavailable`, with a reason that
     names the memory fact the runtime reported.
   - Anything unmapped stays `provider_failure`. There is no default
     reinterpretation.
   - A new code is a contract change made in model-operations, never in a
     manifest.
   - The runtime's message becomes the reason after the gateway's redaction:
     absolute paths are reduced to library-relative ones, keys and tokens
     are removed, and the length is bounded.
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
| `AppId` (closed enum), `NativeRuntime` | The manifest `id`, the `storage` names and each release source's `installer` strategy. `acquisitionConsumer` keeps today's persisted names (`runtime.llama.cpp`, `runtime.onnx-runtime`, and so on) verbatim. |
| `ProviderBinaryLaunchTarget` | `worker.launch` template, per mode |
| `ProviderLaunchKind::InProcessRuntime`, `ProviderInProcessRuntimeTarget` | Deleted. No provider declares them. |
| `ProviderServingAdapterKind` | `AdapterTier { OpenAiCompatible, PumasProtocol, Custom(id) }` |
| `ProviderServingPlacementPolicy` | `placement.controls`: the declared `ServingRequestControl` set per mode. `memory_fraction`, `tensor_parallel` and `tensor_split` are added to `ServingRequestControl`, and to `ModelServingConfig` as optional fields. A planner, where one exists, is Tier 3 code (section 4). |
| `ProviderUnloadBehavior` | `UnloadBehavior { StopProcess, ProtocolUnload, RouterUnload, HttpRequest }`. `HttpRequest` uses the manifest's `worker.unloadRequest` template (method, path, JSON body with the same closed variables), which replaces the `api.*` templates of today's JSON files. |
| `ProviderModelIdPolicy`, `ProviderGatewayAliasPolicy` | Unchanged values, declared in `adapter.modelIdPolicy`. |
| `ServingTask`, `OpenAiGatewayEndpoint`, `ExecutableArtifactFormat`, `Modality` | Stay closed. They are Pumas's own capability vocabulary. Adding one is a Pumas change, because it changes what the gateway and library understand. A plugin for a new artifact format (MLX directories, TensorRT-LLM engines) is therefore not manifest-only: the format is added to the library first. |

Widening `RuntimeProviderId` from an enum to a string is additive under the
API rules: consumers must already accept new enum values. The desktop
contract type becomes a string. The frontend's `PROVIDER_IDS` allowlist,
which drops rows for an id it does not know, is removed.

### 7. Installer strategies are generic building blocks

Installation stays in the version manager and the shared acquisition owner
(resumable, publisher digest, custody, receipts, restart reconciliation). The
per-runtime code in the `NativeRuntime` matches and the `*_distribution.rs`
modules becomes five strategies driven by the manifest.

Each release source names its strategy, so a plugin with several sources can
use several. Strata, for example, would use an official release where one
exists, and `source_build` only for what none publishes.

| Strategy | Built from | Used by |
| --- | --- | --- |
| `native_archive` | The current native path: asset glob per variant, publisher SHA-256, extraction, entry check, `native_links` | llama.cpp, trellis.cpp, Basalt, ONNX Runtime from GitHub |
| `python_index` | `python_index.rs`, `onnx_runtime_wheels.rs`, `torch_wheels.rs`: PEP 691 index, PEP 658 metadata, wheel digest. Either extract native libraries from wheels (no Python), or a managed venv installed `--no-index --require-hashes` from verified files. The generic venv mode is new work: `torch.rs` builds its venv with Torch-specific resolution (`resolve_runtime.py`) today. | ONNX Runtime wheels, NVIDIA CUDA libraries, Torch, vLLM, SGLang |
| `oci_layer` | #235: an image tag's config and layer by content digest, with the revision label checked | sd.cpp Linux CUDA |
| `source_build` | #236: a declared git ref listed at its head, fetched by commit, host tools checked first, toolchain from verified wheels, `BUILD.json` record. Only allowed when upstream publishes no binary for the needed capability. | Strata |
| `pumas_release` | `native_archive` pointed at Pumas's own GitHub releases under a separate tag namespace (section 9), selected by protocol compatibility rather than newest tag | ONNX host program, Torch sidecar |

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
- **Launch preparation** is a declared `worker.prepare` step, in one of two
  forms:
  - A derived per-model cache (Strata's pack in #236): a command template, a
    cache key from the model file identity, an owned child process, and a
    disposable cache at the path #236 uses (`strata-packs`), pruned by the
    rules #236 states.
  - A launch argument that Pumas computes (Basalt's `--gpu-plan`, built from
    observed free memory). The computation is Tier 3 code.
- **Readiness reports.**
  - `readiness.health.report` maps fields of the health body into the
    profile status, such as Basalt's `max_context` and `images`.
  - `readiness.readyFile` covers runtimes that signal readiness with a file
    (Strata).
  - `failureLog` names the log files whose last lines are quoted in a failed
    launch's reason.

**Model paths are resolved real paths.** Library volumes (ADR 0013) keep each
model directory on the primary volume and put moved weight files on other
drives behind absolute symlinks. The owner's host mixes ext4 and NTFS drives,
and containerized engines see a bind-mounted library folder with dangling
links. So plugins never receive a path that depends on a symlink:

- **One resolver.** Every path a launch or request template receives
  (`{model_path}`, `{model_dir}`, `{file}`, the component slots' files, Tier 2
  model roots) comes from one backend resolver in `pumas-core`'s model
  library. For each payload file it returns the file's actual location: the
  file in the model directory when it is on the primary volume, or its copy
  under `<volume>/.pumas-volume/payloads/<payload_id>/` when it is placed.
  - No plugin, adapter or handler joins `library_root` and a model id to
    build a path for a runtime.
  - Paths are absolute and contain no symlink components. The resolver
    checks every link with ADR 0013's lexical placed-payload rule and
    refuses any other link. It never follows a link it did not classify.
  - A placed payload on an offline volume is refused before launch with
    `model_not_executable`, and the reason names the volume.
- **Directory-layout models.** A runtime that takes a model directory (vLLM,
  SGLang, Transformers) gets a directory that holds every payload file at its
  relative path:
  - the model directory when nothing is placed;
  - the payload directory when the payload is placed.

  ADR 0013 makes this possible: a move takes every payload file of a model
  to one volume and refuses split placements, so a placed payload directory
  is complete. `models.paths` says which form a plugin takes
  (`resolved_files` or `resolved_directory_view`). If a later change allows
  split payloads, the resolver must build a directory view without symlinks,
  or refuse with that reason; it must never fall back to the library path.
- **Containerized plugins.** A manifest may set `worker.container`, for
  engines run from an image (vLLM or SGLang in Docker, for example).
  - The container engine (Docker, Podman) is host-owned, like the GPU driver:
    detected and explained, never installed.
  - The image is named by digest, from a declared source (section 9).
  - Model files become visible through `worker.container.models`:
    `{"kind": "bind_mounts", "readOnly": true, "target": "/pumas/models"}`.
    The resolver returns the set of real directories the launch needs. Each
    is bind-mounted read-only at `/pumas/models/<n>`, and the template
    variables receive the container-side paths. Each mount source is a real
    path, so no link inside the container dangles.
  - Only the directories of the models the launch uses are mounted, never
    the library root.
  - Where the engine restricts which host paths it can mount (Docker Desktop
    on Windows and macOS), Pumas checks each directory first. It refuses with
    the directory named and the setting to change.
  - The port is published on `127.0.0.1` only, at the random port of section
    2. The privacy and offline variables are passed in.
  - The process owner names each container for its instance, stops it
    through the engine, and removes orphaned Pumas-labeled containers at
    startup, as it does stale instances. The kill-on-close Job and
    `PR_SET_PDEATHSIG` do not reach a container the engine's daemon runs, so
    this cleanup is the only guarantee there.
- **Moves during serving.** Resolved paths are fixed for an instance's life.
  A model loaded by a running instance must not have its files moved, because
  a runtime that reopens a file later would find it gone. The volume move
  therefore treats a served model as held: it refuses with that reason, or
  waits, and says which.
- **Symlinks are a compatibility layer only**, for outside apps that browse
  the library folder (ADR 0013's app links). No plugin may depend on them.

ADR 0013 rejected recording a location per model and resolving paths through
it, because "hundreds of call sites join `library_root` and `model_id`". This
ADR needs the resolver only at the plugin boundary, not at every call site.
It still depends on that resolver existing, and on moves respecting served
models. Both may need their own amendment to ADR 0013.

### 9. Trust model

- **Who may add a plugin.** Only the repository owner, through a reviewed
  pull request that adds or changes a manifest in this repository.
  - A `CODEOWNERS` entry for `launcher-data/plugins/`, `torch-server/` and
    the worker programs requires the owner's review. The agents' standing
    grant to merge green pull requests does not cover these paths.
  - Manifests are compiled into the build (embedded at build time from
    `launcher-data/plugins/`).
  - The launcher root's copy is no longer read for behavior. It already
    drives `check_plugin_health` and `call_plugin_endpoint` today, and a
    writable file that carries launch templates would be an execution path.
  - Users cannot add plugins at runtime in this ADR; see the open questions.
- **What a manifest may fetch.** Only from the sources it declares. Each
  download needs the publisher's digest: a GitHub asset digest, a package
  index SHA-256, an OCI content digest, or, for a git source, the commit hash
  checked by git. A download without one is refused with that reason, as
  today. A manifest that adds an extra package index (SGLang's FlashInfer
  wheels, for example) declares it, and review accepts it explicitly.
- **Transitive dependencies.** A Python runtime brings hundreds of packages.
  - Each comes from a declared index, by hash, through the resolution the
    installer records.
  - Review covers the declared indexes and the top-level project, not each
    transitive package.
  - The installed set and its hashes are recorded in the install receipt,
    so what was installed can always be answered later.
- **Pumas-maintained worker programs** (ONNX host, Torch sidecar) are built by
  Pumas's release workflow.
  - They are published as GitHub release assets with SHA-256 digests, an
    SBOM and third-party notices.
  - Their releases use their own tag namespace (`worker-onnx-host-v*`,
    `worker-torch-v*`). The launcher updater, which takes the newest GitHub
    release, is changed to consider only launcher tags, so it never takes a
    worker release for a launcher release.
  - A Pumas release that needs a new protocol ships after the worker release
    that provides it. The release workflow checks this order.
  - The ONNX host is a native binary, signed and notarized on Windows and
    macOS. The Torch sidecar is Python source, which cannot be notarized.
    Its archive is covered by the release digest and a detached signature
    that Pumas verifies.
  - `resolve_runtime.py`, compiled into `pumas-app-manager` today
    (`include_str!`), moves into the Torch sidecar archive.
  - Workers are selected by the protocol versions the running Pumas
    supports.
- **What a running plugin may do.** Each runtime runs as the user, with the
  child-environment allowlist, the declared privacy and offline variables,
  its own scratch directory, a per-launch key when it supports one, and the
  private transport or loopback binding of section 2. That keeps other
  programs from using a worker. It does not confine the worker: this ADR
  makes **no isolation promise**. A runtime is trusted at the level of its
  review, like any program the user installs. Containment of model roots and
  output staging is enforced by Pumas-side path checks, as today.
- **Telemetry.** Third-party telemetry is always disabled.
  - A manifest whose runtime has telemetry with no documented opt-out is
    refused in review.
  - Upstream versions are not pinned. A version newer than
    `privacy.reviewedThrough` is listed as **not yet reviewed for
    telemetry**, with that reason, and installs only after the user
    confirms. Versions within the reviewed range are offered as usual.
  - A scheduled CI job re-checks the documented opt-outs against each
    manifest's newest upstream release, and opens an issue when they
    change.

  This is a review fact shown to the user, not a version pin.

### 10. Frontend projection

The frontend renders backend descriptors only:

- `get_runtime_providers` gains the manifest's labels, mode labels, icon,
  settings applicability, Thinking Level availability, request controls,
  serve options, variants with reasons, and tiers.
- `get_plugins` remains for compatibility. It becomes a projection of the
  same registry.
- These are removed from the frontend:
  - `providerLabels` and `modeLabels` in `runtimeProviderDescriptors.ts`;
  - `PROVIDER_IDS` in `useServingStatus.ts`;
  - `SHIPPED_ICONS` in `calm/engines.ts`, replaced by the manifest icon,
    chosen from a fixed icon set;
  - the `appId === 'torch'` branches in `InstallDialog.tsx` and the
    `'ollama'` defaults in the version hooks, replaced by descriptor
    properties;
  - the `llama_cpp_dedicated || basalt_serve` check in
    `RuntimeProfileSettingsActions.tsx`, replaced by a declared mode
    property;
  - the format extension list in `model-import/metadataUtils.ts`, replaced
    by the formats the backend reports;
  - the `.basalt` check in `ModelMetadataModalContent.tsx`.
- `panelLayout` is dropped. No frontend code renders it today, and the calm
  shell lays out every engine the same way.
- Engine-specific views (`TorchStartupTrial.tsx`, the Ollama section of
  `EnginePage.tsx`) become views keyed on declared capabilities, such as
  slot control or a native model registry, not on plugin ids.
- The legacy start and stop in `App.tsx` move to the runtime-profile
  lifecycle.

### 11. Component declarations belong to the plugin

#235 and #236 both add `components: {runtime, recipe, slots}` and register
slot vocabularies in `model_library/components.rs`. Under this ADR the
vocabulary is the manifest's `models.components`:

- slot ids, required flags, roles and launch arguments;
- whether a recipe is required, optional or absent (`RecipeRule`);
- alternatives, such as "one of `tae` or `vae`".

Some of it stays code or stays with the runtime:

- A rule the data cannot express, like #235's `ExtraRule` hook, stays code
  in the plugin's Tier 3 adapter, behind a `validate_components` function of
  `ServingAdapter`.
- The runtime's own recipe stays the authority, as #236 states. The manifest
  names the recipe; the runtime's reading of it decides.
- Choices a runtime reports at run time, such as #256's samplers and
  schedulers, come from the runtime (`choices.from: runtime`). They are
  never copied into the manifest.

The library record and its RPC methods are unchanged. The registry supplies
vocabularies, so a new multi-component runtime adds no library code unless
it needs a code rule.

### 12. Versioning

- **Manifest.** `manifestVersion` is an integer, and Pumas states the
  versions it reads.
  - Manifests are compiled in, so producer and consumer change together (an
    internal coordinated contract).
  - Unknown fields are rejected. A new field arrives in the same change as
    the code that reads it, so it needs no version bump.
  - A field whose meaning changes needs a new `manifestVersion`.
  - A manifest with an unsupported version fails the registry test. At run
    time it is refused with the supported set as the reason.
  - The version exists for the later case of manifests distributed outside a
    build. That case would first need a rule for unknown fields.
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
  profile schema do not change shape. New plugins only add enum values,
  optional fields and descriptors, which is additive under contract v1.
- **Provider-named JSON-RPC methods** (`ollama_*`, `torch_*`,
  `launch_ollama`, `launch_torch`, `stop_*`, `is_*_running`) stay as thin
  shims over the generic profile and model-registration methods. The
  contract marks them deprecated and names their replacements. They are
  removed only in a release that says so, after the overlap.
- **Rust library API.** Native consumers (Pantograph, Eidetic) link
  `pumas-core`, and `RuntimeProviderId`, `RuntimeProviderMode` and `AppId`
  are public types in it. Replacing them breaks those consumers.
  - The enums stay for one release as deprecated aliases with conversions to
    `PluginId` and `PluginModeId`.
  - The release notes announce the change with the migration.
  - The ONNX embedding API that Eidetic uses stays in `pumas-core`; it is
    the client side of the ONNX host protocol. Only the host program leaves
    the `pumas-rpc` binary, so embedding callers see no change.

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
    "sources": [{"kind": "python_index", "installer": "python_index",
                 "project": "vllm", "indexes": ["https://pypi.org/simple"],
                 "venv": true}],
    "acquisitionConsumer": "runtime.vllm",
    "versionTag": "{upstream_tag}+{variant}",
    "entry": {"linux": "venv/bin/vllm"}
  },
  "variants": [
    {"id": "linux-cuda", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "requires": {"cudaDriverMajor": 12}, "qualification": "planned"},
    {"id": "linux-rocm", "os": "linux", "arch": "x86_64", "accelerator": "rocm",
     "qualification": "planned", "reason": "ROCm support comes later"},
    {"id": "windows", "os": "windows", "qualification": "out_of_scope",
     "reason": "vLLM publishes no Windows build"},
    {"id": "macos", "os": "macos", "qualification": "out_of_scope",
     "reason": "vLLM publishes no macOS GPU build"}
  ],
  "worker": {
    "program": "upstream",
    "modes": [{"id": "vllm_serve", "label": "Serve", "processPerModel": true}],
    "transport": "loopback_http",
    "launch": {
      "args": ["serve", "{model_dir}", "--host", "{host}", "--port", "{port}",
               "--served-model-name", "{alias}"],
      "auth": {"kind": "env", "var": "VLLM_API_KEY"}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}},
                  "modelListed": {"path": "/v1/models", "field": "$.data[*].id"}},
    "admission": "runtime",
    "unload": "stop_process",
    "cancellation": "close_connection",
    "privacy": {"env": {"VLLM_NO_USAGE_STATS": "1", "DO_NOT_TRACK": "1",
                        "HF_HUB_DISABLE_TELEMETRY": "1"},
                "reviewedThrough": "<current release at review>", "reviewed": "2026-12-14"},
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
    "modalities": {
      "runtime": {"path": "/v1/models"},
      "byModelType": {"llm": {"input": ["text"], "output": ["text"]},
                      "vlm": {"input": ["text", "image"], "output": ["text"]},
                      "embedding": {"input": ["text"], "output": ["embedding"]}}
    }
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
      {"key": "temperature", "target": "request", "field": "temperature"},
      {"key": "top_p", "target": "request", "field": "top_p"},
      {"key": "top_k", "target": "request", "field": "top_k"},
      {"key": "max_tokens", "target": "request", "field": "max_tokens"},
      {"key": "context_length", "target": "control", "control": "context_size"}
    ],
    "thinking": {
      "none": {"chat_template_kwargs": {"enable_thinking": false}},
      "medium": {"chat_template_kwargs": {"enable_thinking": true}},
      "explicitAliases": ["chat_template_kwargs.enable_thinking"]
    },
    "reasoningField": "reasoning_content",
    "usage": {"source": "response_usage", "streamOption": "stream_options.include_usage"},
    "errors": [{"status": 400, "match": "maximum context length", "code": "request_limit"}]
  },
  "presentation": {"sidebarPriority": 30, "enabledByDefault": false}
}
```

Notes:

- The thinking table is an example for template-driven models. Levels it
  does not map are not offered. The real mapping depends on the reasoning
  parser the profile enables, and the manifest pull request decides it from
  observed behavior.
- `storage` is omitted, so the derived names apply (`vllm-versions`,
  `.active-version-vllm`).
- `context_size` reaches vLLM only through its placement control. The launch
  template does not repeat the flag.
- The modality names are illustrative; the manifest uses Pumas's closed
  `Modality` values.

vLLM is not manifest-only today. Its manifest needs these Pumas changes
first, and phase 3 includes them:

- the generic venv mode of the `python_index` strategy (section 7);
- `memory_fraction` and `tensor_parallel` in `ServingRequestControl` and
  `ModelServingConfig` (section 6);
- the generic Tier 1 adapter.

After those land, a manifest pull request for an engine like vLLM changes
only data.

### SGLang (Tier 1, Linux CUDA)

Only the sections that differ from vLLM are shown:

```json
{
  "id": "sglang",
  "displayName": "SGLang",
  "license": {"spdx": "Apache-2.0", "source": "https://github.com/sgl-project/sglang"},
  "release": {
    "sources": [{"kind": "python_index", "installer": "python_index",
                 "project": "sglang", "indexes": ["https://pypi.org/simple"],
                 "venv": true}],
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
               "--served-model-name", "{alias}"],
      "auth": {"kind": "loopback_only"}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}},
                  "modelListed": {"path": "/v1/models", "field": "$.data[*].id"}},
    "admission": "runtime",
    "unload": "stop_process",
    "cancellation": "close_connection",
    "privacy": {"env": {"DO_NOT_TRACK": "1", "HF_HUB_DISABLE_TELEMETRY": "1"},
                "reviewedThrough": "<current release at review>", "reviewed": "2026-12-14"},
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
      {"kind": "python_index", "installer": "python_index", "project": "onnxruntime",
       "indexes": ["https://pypi.org/simple"], "venv": false},
      {"kind": "python_index", "installer": "python_index", "project": "onnxruntime-gpu",
       "indexes": ["https://pypi.org/simple",
                   "https://aiinfra.pkgs.visualstudio.com/PublicPackages/_packaging/onnxruntime-cuda-12/pypi/simple",
                   "https://aiinfra.pkgs.visualstudio.com/PublicPackages/_packaging/onnxruntime-cuda-13/pypi/simple"],
       "venv": false},
      {"kind": "github_release", "installer": "native_archive", "repo": "microsoft/onnxruntime",
       "assets": {"windows-x86_64+cpu": "onnxruntime-win-x64-*.zip",
                  "macos-arm64+coreml": "onnxruntime-osx-arm64-*.tgz"}}
    ],
    "acquisitionConsumer": "runtime.onnx-runtime",
    "compatibleVersions": ">=<ADR 0009 C API floor>",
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
    "admission": "runtime",
    "unload": "protocol_unload",
    "cancellation": "close_connection",
    "privacy": {"env": {"ORT_DISABLE_TELEMETRY": "1"},
                "reviewedThrough": "<current release at review>", "reviewed": "2026-12-14"}
  },
  "access": {"managed": true, "external": {"supported": false},
             "nativeApi": {"public": false}},
  "adapter": {
    "tier": "pumas_protocol",
    "modelIdPolicy": "library_model_id",
    "modalities": {"runtime": {"from": "load_result"},
                   "byModelType": {"embedding": {"input": ["text"], "output": ["embedding"]},
                                   "reranker": {"input": ["text"], "output": ["score"]}}}
  },
  "models": {"formats": ["onnx"], "layout": "package_directory"},
  "placement": {"deviceModes": ["auto", "cpu", "gpu"], "controls": {}},
  "presentation": {"sidebarPriority": 22, "enabledByDefault": true}
}
```

Notes:

- The variant list is shortened. The real one carries every build ADR 0009
  lists, including Windows, macOS CoreML and the arm64 wheels, with their
  reasons.
- Each source names its strategy. Wheels are read without a venv; the
  GitHub archives cover the builds no wheel provides. There is no implicit
  fallback between them: each variant's source is the one whose assets
  match it.
- Embeddings and rerank are short requests, so a disconnect simply closes
  the connection. No checkpoint is needed.
- The telemetry switch on Windows is an API call, not an environment
  variable (ADR 0009). The host program makes the call itself, which is
  possible only because the program is Pumas's (section 1).
- The model roots the host may open are every online volume's payload
  directory (ADR 0013), passed through `PUMAS_PROVIDER_MODEL_ROOTS`.
  Today's host receives one root per load request; protocol 4 moves the
  check to the worker's start, against the full set.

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
| Basalt | 1 + 3 | Settings and Thinking tables (with the `xhigh` alias) out of `inference_defaults.rs` and `serving_basalt.rs`; launch, version floor (`compatibleVersions`) and readiness, including the `/health` report of `max_context` and `images`, into the manifest; the `reasoning_content` and vision special cases into `pipeline` and modalities. `serving_basalt.rs` merge code is deleted. The `basalt` feature selects whether `basalt.json` is embedded. | The `--gpu-plan` computation (`prepare_launch`) |
| Ollama | 1 + 3 | Chat on Tier 1. Launch, health (`/api/version`), the `keep_alive` load and unload templates (now `ollama.json` `api`), its native API as passthrough routes, external profiles. A managed Ollama moves to a random port; the persisted `11434` profile is honored as direct access. | Model registration (`/api/create`, `importCommand`) and the Ollama-name alias policy |
| llama.cpp | 1 + 3 | Dedicated mode launch, chat, completions, embeddings, rerank, `systemone`, `tts`, modalities from `/v1/models` | Router mode and presets (`serving_llama_cpp_router.rs`), MoE and layer placement planner (`llama_cpp_placement.rs`), `mmproj` pairing |
| ONNX Runtime | 2 | Host becomes `pumas-onnx-host`, speaking protocol 4. Installer becomes per-source strategies: `python_index` for wheels, `native_archive` for the GitHub builds no wheel covers. The embedding client API stays in `pumas-core`. | Nothing in shared code. The host program is Pumas's. |
| Torch | 2 | Sidecar becomes a `pumas_release` artifact. Torch protocol 3 becomes Pumas provider protocol 4 over a private socket instead of a hash-derived TCP port. `torch_works_for` and the `served.provider == Torch` checks become capability queries. `torch_*` RPCs become shims. | Modality-set resolution (`resolve_runtime.py`), shipped in the sidecar archive and run by the Torch install strategy |
| trellis.cpp | 3 | Launch, variants, driver check, readiness (log line plus health plus weight files), `restart_process` cancellation | Log-line progress parser and GLB check (`model_operations/mesh/`) |

### The `launcher-data/plugins` files

- Each existing JSON file becomes that plugin's full manifest in place.
  Today's fields are kept or renamed one to one:
  - `githubRepo` and `versionFilter` become `release.sources` and `variants`;
  - `connection` becomes `worker.readiness`. `defaultPort` is dropped for
    managed workers; an explicit port the user saved on a profile is kept as
    direct access;
  - `modelCompatibility.supportedFormats` becomes `models.formats`;
  - `pythonConfig` becomes Torch's `pumasProgram` and venv options;
  - `api.*` becomes Ollama's `worker.unloadRequest` and load templates, and
    `presentation.stats`;
  - `sidebarPriority` and `enabledByDefault` move into `presentation`;
  - `panelLayout` is dropped, since nothing renders it (section 10).
- The behavior sections come from the `ProviderBehavior` constructors.
- `installationType` is replaced by the sources' `installer` strategies and
  `worker.program`,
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
| 1. Manifest registry | Manifest schema v1 and its registry in `pumas-core`, manifests embedded by `pumas-rpc`, the registry test. `ProviderBehavior` and the `RuntimeProviderAdapter` set derived from manifests. `PluginId` and `PluginModeId` with unchanged serialization, the old enums kept as deprecated aliases. `storage` names copied from today's code. `check_plugin_health` and `call_plugin_endpoint` resolve through the registry; the launcher-root JSON is no longer read for behavior. `CODEOWNERS` for plugin paths. Delete the `InProcessRuntime` leftovers. Frontend reads labels, modes and icons from the backend; `PROVIDER_IDS`, `SHIPPED_ICONS` and the label tables removed. | Every field `get_runtime_providers` and `get_plugins` return today is unchanged for the six providers (contract fixture); the new descriptor fields are additive. Existing `runtime-profiles` files, version directories, active-version markers and routes load unchanged (round-trip fixture). The library-only build carries no manifests and is otherwise unaffected. |
| 2. Pipeline stages | Settings merge, Thinking mapping, reasoning field, usage, error mapping and redaction as declared stages. Basalt's code becomes manifest data, and the llama.cpp and Ollama settings fix is moved onto the stage. | `serving_basalt.rs` merge code deleted. Saved settings and Thinking Level apply identically on Basalt, llama.cpp and Ollama; a saved setting a plugin cannot apply is skipped and reported, never refused; `/v1` pass-through fields are still forwarded (focused tests per stage, plus one live chat per provider when GPU time allows). |
| 3. Tier 1, installers and access | Prerequisites first: the model path resolver at the plugin boundary, with served models held against moves; the generic venv mode of `python_index`; `memory_fraction`, `tensor_parallel` and `tensor_split` controls; serve `options`; runtime-reported modalities. Then the generic OpenAI-compatible adapter. `NativeRuntime` matches and `*_distribution.rs` become strategies, with `acquisitionConsumer` values unchanged. Migrate Basalt, Strata and Ollama, then llama.cpp's Tier 1 part. Migrate sd.cpp to Tier 3 behind the `ServingAdapter` trait. Random ports for managed loopback workers; saved explicit ports become direct access. Provider-named RPCs become deprecated shims. Native passthrough, the direct-access setting and external profiles, driven by `access`. Add the vLLM manifest, then containerized workers. | Once the prerequisites have landed, the vLLM pull request changes only its manifest, icon and runtime doc page. No path given to a plugin goes through a symlink (a test serves a model with a placed payload). Passthrough refuses undeclared routes with the declared list. Direct access is off for every profile without a saved explicit port, and is never offered for a Pumas-maintained worker. The serving dispatch `match` is gone. Live acceptance of vLLM, native and in a container, stays pending until downloads are allowed and is reported as pending, not passed. |
| 4. Pumas provider protocol | Protocol 4 contract; ONNX host as `pumas-onnx-host`; Torch sidecar as a `pumas_release` artifact; worker releases on their own tag namespace, with the launcher updater limited to launcher tags; release workflow publishes worker programs, signs and notarizes the native ones, and signs the sidecar archive. | `--onnx-host` removed in the release that ships `pumas-onnx-host`; `inference-plugins` no longer enables `pumas-library/onnx-runtime`; the ONNX embedding client API unchanged for library consumers; Torch and ONNX workers listen on no TCP port (socket or pipe on all three platforms, except Torch on Windows while the risk below stays open), with custody proven by peer process id; desktop packages contain no `torch-server/`; Torch protocol 3 accepted for the announced overlap; Windows, macOS and Linux smoke of each worker program. |
| 5. Provider-free shared code | Capability-named enums everywhere; the remaining provider-id comparisons replaced by capability queries; trellis.cpp behind the trait; capability-keyed frontend views replace the Torch and Ollama special views. Removal of the deprecated Rust aliases and RPC shims in a release that announces it. | No `RuntimeProviderId` variant or plugin id is named outside manifests, `plugins/<id>/` adapters and their tests (checked by a test that scans for them). Frontend names no plugin. |

## Success measures

- A new backend with an OpenAI-compatible server, whose model format and
  placement controls Pumas already knows, is added by a manifest and its
  documentation, with no Rust or TypeScript change. Today the cheapest
  comparable addition, Basalt, touched 82 files.
- No path given to a plugin depends on a symlink, on any filesystem or in a
  container.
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
- **Containerized workers.**
  - The container engine's daemon, not Pumas, is the containers' parent.
    Parent-death cleanup is replaced by named containers and a startup sweep.
    A Pumas crash can leave a container running until the next start.
  - GPU access in containers depends on the host's container toolkit, which
    is host-owned.
  - Pulling an image through the engine would be a download outside Pumas's
    acquisition pipeline. It must instead be fetched by digest through the
    `oci_layer` acquisition and loaded into the engine, or the pull must be
    shown to verify the same digest (open question 11).
- **Served models and volume moves.** Holding served models against moves
  adds a dependency from the volume move to the serving state. If ADR 0013's
  amendment chooses to wait instead of refuse, a long-running profile can
  delay a move indefinitely, so the move must report what it waits on.
- **Rust API break.** Native consumers must move off the provider enums
  within the deprecation release. Pantograph and Eidetic need a coordinated
  change.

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
3. **Signing beyond digests.** The native ONNX host is signed and notarized
   as Pumas is. The Torch sidecar is Python source and cannot be notarized,
   so this ADR proposes a detached signature for its archive. Which scheme
   (minisign or Sigstore), with the key management it brings? Or are release
   digests enough for it?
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
11. **Containerized engines.** Which container engines count as supported
    host software (Docker, Podman, both)? Must images come through Pumas's
    own `oci_layer` acquisition and be loaded into the engine (recommended,
    to keep one download pipeline), or may the engine pull them by digest?
12. **Plugin review and the agents' merge grant.** This ADR puts manifests,
    `torch-server/` and worker programs under `CODEOWNERS`, outside the
    standing grant that lets agents merge green pull requests. Is that the
    intended line?
13. **Moving a served model.** Should a volume move refuse while a running
    profile serves the model (recommended: refuse, with the profile named),
    or wait until it stops?
14. **Unreviewed upstream versions.** A runtime version newer than the one
    reviewed for telemetry is listed as "not yet reviewed" and installs only
    after the user confirms. Is a confirmation enough, or should such
    versions be hidden until a manifest update reviews them?
