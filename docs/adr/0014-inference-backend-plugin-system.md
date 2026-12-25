# ADR 0014: Inference backends are plugins described by data

Status: Proposed (2026-12-14). The owner asked for a plugin system that makes
new inference backends easy to add: vLLM, SGLang, and hardware- or
model-specific runtimes such as Strata, stable-diffusion.cpp, TensorRT-LLM,
MLX on macOS, and ROCm builds later. It will be built on a dedicated plugin
branch. Phase 1 (the manifest registry) is being implemented. On 2026-12-14 the owner answered
five open questions and added decisions on MLX, macOS, qualification
labels, secrets, and vLLM on WSL2 and CPU
([Decisions recorded](#decisions-recorded)). On 2026-12-16 the owner
answered questions 12 (no `CODEOWNERS` for plugin paths) and 14 (newer
upstream versions install like any other). The other questions stay open.
Local Ollama was removed in v0.10.0 ([ADR 0018](0018-remote-providers-access-policy.md),
section 11), so what this ADR plans for the local Ollama plugin no longer applies.

## Summary

**Decision.** A backend is a **plugin**: a **manifest** (data) plus, only when
the data cannot express its API, **one adapter module**. The manifest is the
single authority for a plugin's identity, installation, launch, serving and
presentation. Shared code asks the plugin registry about capabilities and
never names a plugin. Manifests are reviewed in this repository and compiled
into the build. Managed plugin processes are private workers. The Pumas
gateway stays the only endpoint that users and applications use.

**Adapter tiers.** A tier is chosen per capability (section 4).

| Tier | The plugin supplies | Used by |
| --- | --- | --- |
| 1. OpenAI-compatible | A manifest. Pumas's generic adapter does the rest. | vLLM, MLX, SGLang, Basalt, Strata, the OpenAI routes of `llama-server` |
| 2. Pumas provider protocol | A manifest and a worker program that speaks protocol 4 over a private socket | ONNX host, Torch worker |
| 3. Custom | A manifest and one `ServingAdapter` module | sd.cpp jobs, llama.cpp router and placement, Ollama registration, trellis.cpp |

**Rollout.** The plugin branch carries one phase at a time and merges to
`main` at each phase exit, so `main` stays releasable ([Phases](#phases)).

0. This ADR is accepted.
1. Manifest registry: the six existing providers run from manifests, and
   their contracts do not change, except that Intel Mac builds and Torch's
   "unverified" label are dropped, the legacy plugin RPCs list only the
   embedded plugins, and the legacy plugin health and endpoint RPCs reach
   the owned worker or the saved profile address instead of a fixed port
   (the phase 1 row lists every exception).
2. Shared pipeline stages: saved settings, Thinking Level, usage and errors.
3. Tier 1, installer strategies and native access. vLLM (Linux) and MLX
   (Apple Silicon) are the first new plugins, built as early proofs. Basalt,
   Strata, Ollama, llama.cpp and sd.cpp migrate.
4. Pumas provider protocol 4: the ONNX host and the Torch worker become
   separately released worker programs.
5. Shared code is provider-free. Deprecated aliases and shims are removed in
   a release that announces it.

**What the owner decided (2026-12-14).**

- #235 (sd.cpp) merges first, then #236 (Strata). Both migrate in phase 3.
  #235 stays on hold until downloads resume.
- vLLM is the first new plugin, supported on Linux, including WSL2. It runs
  on GPU (CUDA first, ROCm later) and on CPU. Native Windows and macOS are
  refused with a reason ([vLLM platform support](#vllm-platform-support)).
  SGLang comes second.
- MLX is a supported plugin for Apple Silicon: Tier 1 over `mlx_lm.server`,
  with MLX-quantized packages as a new runnable format. It is built in
  phase 3 next to vLLM. CI qualifies it, and real-hardware evidence is
  added when a Mac is available
  ([MLX on Apple Silicon](#mlx-on-apple-silicon)).
- Qualification evidence is recorded as evidence. It is never shown as a
  "not yet verified" label in the UI or the API.
- For every plugin, macOS means Apple Silicon only. Intel Macs are
  deprecated and not supported.
- Every Pumas secret goes through one unified OS-keyring store, built in
  its own pull request. Nothing persistent is written to plain text, and
  with no keychain the feature is refused with a reason. Short-lived
  per-launch key copies are open question 16.
- Plugins come only from reviewed manifests in this repository. There is no
  developer mode and no third-party manifest index.
- `torch-server/` gets its own release file: a `worker-torch-v*` release
  asset built from this repository, downloaded and verified like other
  plugins.
- The plugin branch merges to `main` at each phase exit.

## Relationships and affected boundaries

On acceptance this ADR would amend:

- [ADR 0001](0001-onnx-runtime-provider-model.md). Provider behavior moves
  from Rust constructors to manifests. Its consequence "adding a provider
  requires coordinated core, RPC, frontend, and manifest contract work" is
  replaced.
- [ADR 0002](0002-torch-image-provider-protocol.md). The private Torch
  protocol becomes the general Pumas provider protocol, and the split between
  the public facade and the private protocol stays. Its exact-match rule
  becomes "a protocol in the set the running Pumas supports" (section 12),
  and the Torch worker moves out of the Pumas package.
- [ADR 0009](0009-onnx-runtime-downloaded-runtime.md). Its "Host form"
  (`pumas-rpc --onnx-host`) is replaced by a separately distributed host
  program. Its Intel Mac builds are dropped, because macOS now means Apple
  Silicon only (section 1). Its version management, execution-provider,
  CUDA, telemetry and refusal decisions stay.
- ADR 0011 (stable-diffusion.cpp, #235) and ADR 0012 (Strata, #236), once
  merged. Their runtime-specific registrations move into manifests and
  adapters, and their decisions stay.

It builds on [ADR 0005](0005-modality-primitives.md) (capabilities follow
declared modalities), [ADR 0007](0007-model-declarations.md) (Pumas reads
declarations and holds no per-model code), [ADR
0010](0010-video-and-3d-modalities.md) (artifacts and long-running
generation) and [ADR 0013](0013-library-volumes.md). Under ADR 0013, every
online volume's payload directory is a model containment root, and worker
model roots must include them all. This ADR also depends on a payload path
resolver and on volume moves treating served models as held (section 8).
Both may need their own amendment to ADR 0013. ADR 0015 ("Accelerators and
memory topology"), which is being written separately, owns placement and fit
on unified memory, on non-NVIDIA accelerators and on system memory for CPU
variants, and the accelerator set.

Affected boundaries:

| Area | Paths |
| --- | --- |
| `pumas-core` | `providers/` (`ProviderBehavior`, `ProviderRegistry`, the provider-named enums); `models/runtime_profile.rs` (`RuntimeProviderId`, `RuntimeProviderMode`); `config.rs` (`AppId`); `plugins/` (`PluginConfig`, `PluginLoader`); `process/` (`ProcessManager`'s provider methods, `BinaryLaunchConfig`'s provider constructors); `model_library/volumes/` (the payload path resolver and the move's holder check); `serving/` (placement, run options); `runtime_profiles/` (launch specs, launch strategy, the platform table in `process_owner.rs`); `runtime_profiles.rs` (`RuntimeProviderAdapter`, `RuntimeProviderAdapters`); `runtime_profiles/torch_sidecar.rs` (the embedded Torch worker files); `models/inference_defaults.rs`; the `*_distribution.rs` modules; `platform/` (`nvidia_driver` device attributes, WSL, NUMA, `cpuFeatures`, the host-library lookup, and `child_environment.rs` for `envOverride` pass-through); the unified secret-store module, with the `keyring` dependency moving out of the `s3` feature; `launcher/` (the updater, limited to launcher tags); `system/gpu.rs`; `onnx_runtime/`; the public Rust API in `lib.rs` |
| `pumas-app-manager` | `version_manager/installer.rs` (`NativeRuntime`) and `installer/*`; `version_manager/managed_python.rs` (a linux-aarch64-gnu managed CPython); `api_proxy.rs` (`PluginApiProxy`, which takes the worker address from the process owner or the default profile instead of `defaultPort`); `version_manager/torch_preview.rs`, `torch_verified.rs` and `torch_alternatives.rs` (Torch qualification and evidence, the PCI scan and `nvidia-smi` move) |
| `pumas-rpc` | `handlers/serving*.rs`, `openai_gateway*.rs`, `handlers/model_operations*`; `onnx_host.rs` and `--onnx-host`; `handlers/plugins.rs` (`check_plugin_health`, `call_plugin_endpoint`, `get_plugin`, `get_plugins`); the provider-named JSON-RPC methods (`ollama_*`, `torch_*`, `launch_*`, `stop_*`, `is_*_running`); the `inference-plugins` feature; an additive gateway namespace `/v1/providers/<plugin>/<profile>/...`; the desktop contract export; `contract.rs` and `contract/torch_runtime.rs` (the Torch `qualification` and `evidence` fields) |
| Other | `torch-server/`; `launcher-data/plugins/*.json` and its README; the frontend provider descriptors and the calm engine view; `VersionListItemInfo.tsx`, `TorchInstallPreview.tsx` and `types/torch-install.ts` (the Torch labels) |
| Contracts | [torch-provider-protocol.md](../contracts/torch-provider-protocol.md) (generalized); [generation-lifetime.md](../contracts/generation-lifetime.md); [model-operations-v1.md](../contracts/model-operations-v1.md) (public shape unchanged) |

## Context

### What a backend is today

ADR 0001 introduced a provider model. Under it, a backend is spread across
these seams:

| Seam | Where | What it holds |
| --- | --- | --- |
| Identity | `RuntimeProviderId`, `RuntimeProviderMode` (`pumas-core/src/models/runtime_profile.rs`), closed enums | Persisted provider and mode ids |
| Behavior | A `ProviderBehavior` built by a Rust constructor in `pumas-core/src/providers/mod.rs` (`ollama`, `llama_cpp`, `onnx_runtime`, `basalt`, `torch`, `trellis_cpp`), registered in `ProviderRegistry::builtin()`, and queried through `supports_*` | Provider and device modes, artifact formats, `ServingTask`s and `OpenAiGatewayEndpoint`s, launch kinds and managed launch strategies, managed app id, base port, refusal messages, path segment, model-id and alias policies, serving adapter kind, placement policy, unload behavior, capability flags |
| App and installer | `AppId` (`config.rs`) and, for native archives, `NativeRuntime` (`pumas-app-manager/src/version_manager/installer.rs`) | Asset selection, extraction layout, entry path, persisted acquisition consumer name |
| Profile validation | `RuntimeProviderAdapter` in `RuntimeProviderAdapters::builtin()` (`pumas-core/src/runtime_profiles.rs`), a second per-provider registry beside `ProviderRegistry` | Per-provider profile rules |
| Distribution | `<provider>_distribution.rs` in `pumas-core` (Basalt, llama.cpp, ONNX Runtime, trellis.cpp); `trellis_runtime.rs` in `pumas-rpc` | Asset selection, required files, host GPU probes, model-file lists, version windows, restart policy |
| Public RPCs | `ollama_*`, `torch_*`, `launch_ollama`, `launch_torch`, `stop_ollama`, `stop_torch`, `is_ollama_running`, `is_torch_running` | Provider-named methods |
| Build switch | The `basalt` Cargo feature and `basalt_distribution::available()` | Whether Basalt is registered at all |
| Serving | `pumas-rpc/src/handlers/serving_<provider>.rs`, `openai_gateway*.rs`, `handlers/model_operations/` | Dispatch and request adaptation |
| Installer | `installer/llama_cpp_cuda.rs`, `onnx_cuda.rs`, `onnx_runtime_wheels.rs`, `torch.rs`, `torch_wheels.rs`, `python_index.rs`, the native archive path, `native_links.rs` | Per-runtime installation |
| Partial manifest | `launcher-data/plugins/<id>.json`, read from the launcher root at runtime by `PluginLoader` | Identity, display, `installationType`, connection port and health path, version filter, supported formats, Python config, stats and lifecycle request templates, panel layout |
| Frontend | Labels and special cases | See below |

The calm shell uses only `id`, `displayName` and `description` from the
partial manifest (through `get_plugins`). Its icons come from a map in
`calm/engines.ts`, and no frontend code renders `panelLayout`. But two RPCs
act on the file:

- `check_plugin_health` probes `connection.defaultPort` plus
  `healthEndpoint`;
- `call_plugin_endpoint` sends requests built from the `api.*` templates
  (Ollama's load and unload, for example) through `PluginApiProxy`.

So a writable copy in the launcher root already shapes HTTP requests that
Pumas sends.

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
provider has declared them since ADR 0009, but `launch_strategy.rs`,
`launch_specs.rs`, `state_runtime_profiles.rs` and
`handlers/runtime_profiles.rs` still match on them.

### What adding a backend has cost

| Backend | PR | Files | Lines added |
| --- | --- | --- | --- |
| trellis.cpp | #198 (merged) | 56 | +4,696 |
| Basalt | #173 (merged) | 82 | +2,223 |
| stable-diffusion.cpp | #235 (open, draft) | 63 | +7,095 |
| Strata | #236 (open) | 53 | +5,717 |

Each one touched most of these: the provider enum and registry, launch specs
and strategy, the process owner's platform table, serving dispatch and model
operations, the RPC and desktop contracts, and the frontend.

Shared code that names providers today:

- `RuntimeProviderId::LlamaCpp` appears in 21 non-test source files.
- About a dozen `match` statements branch on the provider or its adapter
  kind:
  - the six-arm serving dispatch in `handlers/serving.rs`;
  - `model_operations.rs`, `runtime_modalities.rs` and `speech.rs`;
  - the platform tables in `process_owner.rs`;
  - the `matches!` in `launch_specs.rs` that picks a health-check URL.
- 37 lines in 11 production files compare a value with a `RuntimeProviderId`
  variant using `==` or `!=`. 16 of them are in `model_operations.rs` and 7
  in `openai_gateway.rs`. The count is of matches of
  `(==|!=) *(crate::models::)?RuntimeProviderId::` outside test files and
  test modules. Without the `crate::models::` prefix, the pattern finds 36 in
  10 files.
- About 19 non-test frontend files name a provider or app id. Examples
  include the label tables in `runtimeProviderDescriptors.ts`,
  `SHIPPED_ICONS` in `calm/engines.ts`, and the `appId === 'torch'` branches
  in `InstallDialog.tsx`. Others are the `'ollama'` defaults in
  `useVersions.ts` and `useInstallationManager.ts`, the legacy start and stop
  in `App.tsx`, `TorchStartupTrial.tsx`, and the Ollama section of
  `EnginePage.tsx`. `PROVIDER_IDS` in `useServingStatus.ts` drops snapshot
  rows for an unknown provider. Section 10 says what replaces each one.

### Cross-cutting behavior is duplicated or missing

Saved per-model inference settings are merged into requests only in
`serving_basalt.rs` (`apply_inference_defaults`). Two related pieces exist
only for Basalt (`basalt_inference_settings`): the Thinking Level setting
(`reasoning_effort`, `none` to `max`), and the table of OpenAI aliases that
count as an explicit choice (`has_explicit_option`).

llama.cpp and Ollama never applied saved settings, and a fix is in flight on
its own branch. Each new backend has to remember to do the same, and so far
none has.

Other stages are also written per provider:

- reasoning output field names (`reasoning_content` is special-cased for
  Basalt in `model_operations/stream.rs`);
- `usage` projection;
- error mapping;
- cancellation: connection close for chat, checkpoints for Torch, a process
  restart for trellis.cpp, and the job API for sd.cpp in #235.

### Two kinds of backend

- **Runtimes that bring their own server.** These are llama.cpp
  (`llama-server`), Ollama, Basalt, trellis.cpp (`trellis-server`), sd.cpp
  (`sd-server`) and Strata (`terminal/serve/server.py`). The candidates vLLM,
  SGLang and LM Studio-like servers are the same kind. Most speak an
  OpenAI-compatible HTTP API, and several add non-OpenAI endpoints.
- **Runtimes that are libraries.** ONNX Runtime and PyTorch have no upstream
  server, so Pumas supplies the worker program: `pumas-rpc --onnx-host`
  (ADR 0009), and `torch-server/` (26 Python source files and 23 test files,
  ADR 0002). Their private protocols differ:

| | Torch worker | ONNX host |
| --- | --- | --- |
| Handshake | `/health` returns `{status, protocol, capabilities}` | `/health` returns `{ready, runtime_version, execution_provider, error}`, with no protocol number and no capability list |
| Control routes | `/api/load`, `/api/unload`, `/api/slots`, `/api/status`, `/api/devices`, `/api/configure` | `/v1/sessions/load` |
| Work routes | `/api/images/generate`, `/api/videos/generate` (NDJSON progress), `/api/audio/*`, `/api/text/embeddings`, `/api/text/rerank`, and OpenAI-shaped `/v1/models`, `/v1/chat/completions`, `/v1/completions` that the gateway proxies | `/v1/embeddings`, `/v1/rerank` |
| Auth and model root | A per-backend token | Its own token header; the model root is passed with each load request (`onnx_runtime/host_protocol.rs`) |

The owner asked why ONNX and Torch are exceptions instead of plugins. The
ONNX host's form is the clearest exception. It is a flag on the main
executable, so the `inference-plugins` feature links
`pumas-library/onnx-runtime` into `pumas-rpc`. The Torch worker's source
ships inside every inference build. Under the 2026-12-01 clarification the
inference feature is "plugin code". No plugin code is loaded at runtime. Only
the ONNX host loads a library at runtime: the ONNX Runtime library.

## Decision

A backend is a plugin: a manifest, plus one adapter module only when the data
cannot express its API. Shared code asks the plugin registry about
capabilities and never names a plugin.

### 1. The plugin manifest

There is one JSON manifest per plugin. It grows out of
`launcher-data/plugins/<id>.json`, and existing fields keep their names where
their meaning is unchanged. The behavior now in `ProviderBehavior`
constructors, `NativeRuntime` matches, launch specs and the platform table
moves into it. The manifest becomes the single authority for a plugin's
identity, installation, launch and serving. `ProviderBehavior` becomes a
validated in-memory projection of it instead of being constructed by hand.

The manifest's sections are listed below. Appendix A has a complete
[vLLM manifest](#vllm-tier-1), plus summary tables for SGLang and the
[ONNX host](#onnx-host-tier-2-pumas-maintained-worker-program).

| Section | Fields | Rules in |
| --- | --- | --- |
| Identity | `manifestVersion`, `id`, `providerId`, `displayName`, `description`, `icon`, `maintainer` (`upstream`, `pumas`), `license` (`spdx`, `source`) | Below |
| `release` | `sources[]`, each with an `id`, a `kind` (`python_index`, `github_release`, `oci_layer`, `git_source`), its `installer` strategy and its location. The location is `project`, `indexes`, `preferIndexFor` (packages that must come from a given index), `directUrlOrigins` (origins a direct-URL dependency may come from, for any source the `python_index` installer installs), `venv` and a per-source `python`; or `repo`, an optional `tagPrefix` (a tag namespace such as `worker-torch-v`) and `assets` keyed by `<os>-<arch>+<build>` (such as `linux-x86_64+cuda12`, below), each a glob, or an ordered list of globs where the first match wins (ONNX Runtime's `osx-arm64`, then `osx-universal2`), that may name `companions` installed with it (llama.cpp's Windows `cudart-*` archive); a `github_release` source whose installer is `python_index` also takes `venv`, `python`, `indexes`, `preferIndexFor` and `directUrlOrigins`; or `image` and `path`; or `repo` and `ref`. Also `acquisitionConsumer`, `includePrereleases`, `compatibleVersions` (for the release, or on one variant) with `ceilingReason` when it has an upper bound, `versionTag` (`{upstream_tag}+{variant}`, where `{variant}` is the variant id, and, for a `github_release` source installed by `python_index`, the version is the PEP 440 public version from the wheel file name, with any local label such as `+cpu` dropped, known before download, and the tag only locates the asset; vLLM's 0.33.0 release, for example, is tagged `v0.33.0rc3` but its wheels are `0.33.0` and `0.33.0+cpu`, both version `0.33.0`. Other tags are kept as they are, except that a leading `v` is removed, so a PyPI version and a GitHub tag give the same `{upstream_tag}`; ONNX Runtime's `v{upstream_tag}+{variant}` stays `v1.24.2+cpu` from either source), `entry` per OS, `python`, `cudaLibraries` (`from`, plus `packages` or `metadata`), and `buildTools` (`name`, `minVersion`: tools a `source_build` needs). | Below; sections 7 and 9 |
| `storage` | `versionsDir`, `activeVersionMarker`, `runtimeDirSegment`, `appIdAliases` | Below |
| `variants[]` | `id`, `os`, `arch`, `accelerator` (a closed set, below), `source`, `asset`, `deviceModes`, `deviceSelection` (overrides the placement one; its value is device indices for a GPU and NUMA node ids for `cpu`), `requires` (`cudaDriverMajor`, `computeCapability`, `cpuFeatures`, `glibc`, `hostLibraries` of `soname` and `packages`, `hostTools` of `name`, optional `alternatives` (other program names accepted in order), `probe`, `packages` and an optional `envOverride`, ...), `preload` (library file names found in the install and prepended to `LD_PRELOAD` on Linux), `evidence` (the id of the variant's evidence record: a hand-curated, committed file like today's `verified-runtimes.json`, citing CI run or artifact ids; raw harness output is never committed), `compatibleVersions` (a variant floor, or a range), `ceilingReason` (required when that range has an upper bound), `transport` (overrides `worker.transport` for that variant, as Torch's Windows variants keep `loopback_http` while the named-pipe risk is open), `qualification` (`qualified`, `planned`, `out_of_scope`), `reason` | Below |
| `worker` | `program` (`upstream`, `pumas`); `pumasProgram` (`artifact`, `source`: the id of its `pumas_release` source, `protocols`); `modes[]` (`id`, `label`, `processPerModel`, `launchOnServe`, and an optional `launch` that replaces `worker.launch` for that mode, as llama.cpp's router and dedicated modes need); `basePort` (phases 1 and 2 only, today's `managed_runtime_base_port`; removed in phase 3 when ports become random); `messages` (`uninitialized`, `noActiveVersion`: today's two managed-runtime messages); `transport` (`private_socket`, `stdio`, `loopback_http`); `listen` (listen arguments per transport, appended to `launch.args`); `container`; `protocolEnv` (role to variable name, for Pumas-maintained workers); `launch` (`args`; `env`; `passEnv`; `librarySearchPath`; `auth` with `kind` `env`, `file` or `loopback_only`, `var`, `guards`, and `unguarded`); `serveOptions[]` (`key`, `type`, `min`, `max`, `requiresComponentRole`, `args`); `readiness` (`timeout`, today's per-provider budget: 30 s Ollama, 60 s Torch, llama.cpp, ONNX Runtime and trellis.cpp, 120 s Basalt; `loadTimeout` for a mode that loads on serve, such as llama.cpp router's 180 s; `health` with `path`, `expect` and a `report` that maps status keys such as `model`, `loaded`, `contextSize` and `imageInput` to body pointers such as `/max_context`; `modelListed` with `path` and `field`; `logLine`; `readyFile`; `failureLog` with `files` and `lastLines`); `prepare`; `admission` (`serial`, `runtime`); `unload` (`stop_process`, `protocol_unload`, `router_unload`, `http_request`); `unloadRequest`; `cancellation` (`close_connection`, `protocol_checkpoint`, `job_cancel`, `restart_process`); `privacy` (`env`, `reviewedThrough`, `reviewed`); `offline` (`env`) | Below; sections 2, 5, 8 |
| `access` | `managed`; `modelCatalog`; `defaultProfileFallback`; `external` (`supported`, `health`); `nativeApi` (`public`, `docs`, `passthrough[]` of `method`, `path` and `generation`, and `directAccess`) | Section 3 |
| `adapter` | `tier` (`openai_compatible`, `pumas_protocol`, `custom`); `tasks` (closed `ServingTask` values, including those with no endpoint of their own: `image_to_text`, `mesh_generation`); `custom` (`id`, and `parts` such as `placement`, `model_registration`, `variant_selection` and `prepared_files`, which says the module keeps prepared copies of a model outside the library that Pumas lists and removes); `endpoints` (`chat`, `completion`, `embedding`, `rerank`, ...); `modelIdPolicy` (`library_model_id`, `gateway_alias`); `gatewayAliasPolicy` (`library_model_id`, `ollama_model_name`); `modalities` (`runtime`, with a `path` and an `input` JSONPath or `from`, such as `load_result`; and `byModelType`) | Section 4 |
| `models` | `formats`; `layout` (`package_directory`, `primary_file`); `paths` (`resolved_files`, `resolved_directory_view`); `components` (`recipe` `none`, `optional` or `required`; `slots[]` of `id`, `required`, `role` such as `weights`, and `arg`; `alternatives[]` such as `{"requiredAny": ["tae", "vae"]}`) | Sections 8 and 11 |
| `placement` | `deviceModes` (`auto`, `gpu`, `cpu`, `hybrid`, `specific_device`; `hybrid` is kept for the existing providers that declare it, Ollama and Torch); `deviceSelection` (`kind`, `var`); `controls`, each with `args` (except `device_mode` and `device_id`, which reach the runtime through `deviceModes` and `deviceSelection`), optionally the `modes` it applies to (all modes when omitted; llama.cpp's router mode takes only `context_size`), optionally `"from": "free_memory_at_launch"` with a `headroom` per accelerator class (`gpu`, `npu`, `cpu`; each a `fraction` of total memory, optionally with a `bytes` minimum), and optionally the `accelerators` it applies to | Section 8 |
| `pipeline` | `settings[]` (`key`; `target` `request` or `control`; `field` or `control`; `choices` with `"from": "runtime"`, such as sd.cpp's `sample_method`); `thinking` (per-level request fields, `aliases` such as `{"xhigh": "max"}`, and `explicitAliases`); `reasoningField`; `usage` (`source`, `streamOption`); `errors[]` (`status`, `match`, `code`) | Section 5 |
| `presentation` | `sidebarPriority`, `enabledByDefault`, `stats`, `engineImage` (the branded image file the calm shell shows, from the set Pumas ships; without one, the shell falls back to a monogram), `engineImageDark` (optional, a second shipped image the shell shows on the dark theme, for a mark whose colours suit only a light background) | Section 10 |
| `legacy` | Deprecated, for `get_plugins` only: every field today's `PluginConfig` returns that is not identity or `presentation`, copied verbatim from today's file (`githubRepo`, `installationType`, `capabilities`, `connection` with `defaultPort`, `protocol` and `healthEndpoint`, `versionFilter`, `modelCompatibility`, `pythonConfig`, `api`, `panelLayout`), except that Intel Mac `platformAssets` entries are removed. Pumas reads none of it for behavior, except that `call_plugin_endpoint` takes its endpoint names and request templates from `legacy.api` | Sections 10 and 12 |

Field rules:

- **Identity.** `id` is the app id (`[a-z0-9-]`). `providerId` is the
  persisted provider id (`[a-z0-9_]`), and it defaults to `id` with `-`
  replaced by `_`. The six existing plugins keep their exact values
  (`llama-cpp` / `llama_cpp`, `onnx-runtime` / `onnx_runtime`, and so on).
  Mode ids are written in full, are unique across plugins, and are the
  persisted `RuntimeProviderMode` values. Existing ones are kept verbatim
  (`llama_cpp_router`, `onnx_serve`, `trellis_serve`, and `sd_serve` once
  #235 merges). By convention, new plugins prefix theirs with their provider
  id.
- **Persisted install state keeps its names.** `storage` records each name
  today's code derives:
  - the versions directory, `<id>-versions`;
  - the active-version marker: Ollama and llama.cpp share `.active-version`,
    and the others use `.active-version-<id>`;
  - the runtime-profile directory segment;
  - the `AppId::from_str` aliases, such as `llamacpp`, `llama.cpp` and
    `trellis.cpp`.

  The six existing manifests copy today's values, so no file moves.
  `acquisitionConsumer` keeps the persisted acquisition names the same way.
- **Templates are argument vectors, never shell text.** Each array element is
  one argv element. `{name}` substitutes one typed value from a closed set:
  `host`, `port`, `model_path`, `model_dir`, `alias`, `context_size`,
  `device_mode`, `runtime_dir`, `scratch_dir`, `api_key_file`,
  `socket_path`, `address`, `shared_models_dir`, `program_entry`,
  `runtime_version`, `file`, `value`. `{runtime_dir}` is the installed
  runtime version's directory (the ONNX host's ORT version directory),
  `{scratch_dir}` the instance's own writable directory, and
  `{runtime_version}` the installed version tag (the ONNX host's
  `PUMAS_ONNX_HOST_RUNTIME_VERSION`). `{address}` is `host:port` as one
  value, for engines that take their address only from the environment
  (Ollama's `OLLAMA_HOST`). `{shared_models_dir}` is Pumas's shared model
  directory (today `<launcher_root>/shared-resources/models`, llama.cpp
  router's `--models-dir`). Variables substitute into `launch.args`
  elements and `launch.env` values alike, always as one whole value.
  - `launch.librarySearchPath` declares, per OS, the install directories
    (`entry`, `cudaLibraries`) that go on the library search path
    (`LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`, `PATH` on Windows) and
    whether the inherited value follows; the process owner builds the
    list, and no template writes one. The six manifests copy today's
    setup: llama.cpp puts its server directory, then the CUDA directory,
    then the inherited value on Linux and macOS, and nothing on Windows;
    the ONNX host puts only its CUDA directory on Linux, deliberately
    without the inherited `LD_LIBRARY_PATH`, its CUDA directory then the
    inherited `PATH` on Windows, and nothing on macOS; the
    others declare none (Basalt's user-supplied CUDA directory is its
    Tier 3 `prepare_launch`, section 8).
  - The process owner sets `PUMAS_RUNTIME_PROFILE_ID` on every managed
    launch, and a Pumas-maintained worker's protocol variables (parent
    process id, model roots, output root) under the names
    `worker.protocolEnv` declares for its protocol version: Torch
    protocol 3's `PUMAS_TORCH_PARENT_PID`, `PUMAS_TORCH_MODEL_ROOTS` and
    `PUMAS_TORCH_OUTPUT_ROOT`, and the ONNX host's
    `PUMAS_ONNX_HOST_PARENT_PID`. These are protocol machinery, not
    template variables.
  - `launch.passEnv` lists user environment variables, or review-approved
    prefixes, that pass through to the worker on top of the
    child-environment allowlist, such as the ONNX host's `ORT_DYLIB_PATH`
    and Ollama's `OLLAMA_` prefix, which moves out of
    `child_environment.rs`'s shared `INHERITED_PREFIXES` into Ollama's
    manifest.
  - The executable is the release's `entry` for the OS (Torch's venv
    `python`), or a `pumasProgram` artifact's own entry when the artifact
    is the executable (the ONNX host from phase 4). Until phase 4 the ONNX
    host's `pumasProgram` names the running Pumas executable
    (`"artifact": "pumas-host"`, the binary `register_onnx_host_executable`
    records), launched with `--onnx-host`. `pumas-host` is a reserved
    artifact with no `source` and no `protocols`, which the registry
    accepts only until phase 4. Torch likewise names the reserved
    `torch-sidecar` artifact until phase 4, whose `{program_entry}` is
    today's `torch_sidecar_entry` under `launcher-data/torch-sidecar/`.
    `{program_entry}` is the entry path
    of the `pumasProgram` artifact version this instance starts, for a
    program the runtime's interpreter runs: Torch's launch is
    `["-B", "{program_entry}", ...]`, with several worker versions
    installed side by side.
  - A `{"when": var, "args": [...]}` element appears only when the variable
    has a value.
  - Path variables come from the model path resolver (section 8). They are
    real paths, or container-side paths, and never library paths that go
    through a symlink.
  - Each flag has one source. A placement control or serve option emits its
    own arguments, which the launch template does not repeat.
  - There are no expressions, conditionals on values, loops or string
    functions. Anything needing them belongs in an adapter.

  This keeps the manifest as data, not a scripting language. It also meets
  the standards rule on generated command text: structured arguments, not
  concatenation.
- **Serve options.** `serveOptions` declares the extra typed options that a
  serve request may carry, with bounds and the arguments they emit. Strata's
  loop-adapter passes, which #236 once proposed as `loop_passes` in
  `ModelServingConfig`, are an example.
  Typed fields already in `ModelServingConfig` keep their name and place.
  New options go in one additive `options` object. Pumas validates them
  against the manifest and refuses an undeclared option with its reason.
- **Secrets never go on argv.** `auth.kind` is one of three values:
  - `env`, used wherever the engine offers an environment channel
    (`VLLM_API_KEY`, llama-server's `LLAMA_API_KEY`);
  - `file`, only for an engine with no environment channel (sd-server's
    `--api-key-file` in #235): a mode-0600 file in the instance's scratch
    directory holding only the per-launch key, deleted when the worker
    stops. That short-lived file is a proposed exception to the
    no-plain-text decision (open question 16). The persistent
    direct-access key (section 3) is never written to a file, so such an
    engine offers no keyed direct access, refused with that reason;
  - `loopback_only`, for a runtime with no key channel. Any local program can
    then use the port, which manifest review must accept explicitly.

  A key that guards only some routes lists their path prefixes in
  `auth.guards`. Without it, review confirms that the key guards every
  route that runs or controls the engine. Review records each route
  outside `guards` that runs or controls the engine in `auth.unguarded`
  (read-only routes such as metrics, version or load are not listed),
  citing the engine's docs and source. The review covers every release
  from the variant floors, not only the newest. Such a route is as open
  as a `loopback_only` port. Routes that exist only behind flags or
  variables Pumas never sets are left out, and review keeps the launch
  free of those flags.

  Tier 2 workers keep today's per-backend-process token, which reaches them
  only through the environment. A worker left running by an earlier backend
  therefore still refuses the new one. Tier 1 workers get a key per launch.
- **Privacy is declared and reviewed.**
  - `privacy.env` lists every environment opt-out the runtime documents.
  - `offline.env` stops the runtime from fetching models or code. Pumas does
    the downloading, as ADR 0012 in #236 also states.
  - Both are set on top of the child-environment allowlist
    (`platform::child_environment`).
  - An opt-out that needs an API call, such as ONNX Runtime's on Windows
    (ADR 0009), can only exist in a Pumas-maintained worker.
  - `privacy.reviewedThrough` names the newest upstream version reviewed
    (section 9).
- **Variants replace hard-coded platform tables.** They hold what is today
  in `process_owner.rs` (`platform_plan` reasons) and in the build lists of
  ADR 0009, ADR 0010 and #235.
  - Ids are unique within a manifest.
  - A variant names its release `source` by id. Otherwise, its source is
    the one whose assets match it, or the plugin's `variant_selection` part
    chooses it (ONNX Runtime, below).
  - `accelerator` is a closed set with a class: `cpu`; GPU class `cuda`,
    `rocm` (which also covers llama.cpp's Windows `hip` builds), `vulkan`,
    `sycl`, `metal`; NPU class `coreml`. Versions go only in `requires`.
    The set grows only by a Pumas change, owned by ADR 0015 (Intel XPU,
    MUSA and NPUs, for example).
  - `arch` uses Rust's names (`x86_64`, `aarch64`). `arm64` in variant ids
    and asset keys is an accepted alias of `aarch64`.
  - Asset keys are `<os>-<arch>+<build>`, where `<build>` is the accelerator
    plus an optional qualifier (`linux-x86_64+cuda12`). A variant names its
    `asset` key when more than one matches it. An asset may be a glob or an
    ordered list of globs, first match wins, which keeps today's fallbacks
    and renamed assets.
  - `requires` has two kinds of keys. Install requirements (`cpuFeatures`,
    `glibc`, `hostLibraries`, `hostTools`) decide whether a build can run
    on the host at all, and gate install. `hostTools` lists host programs
    the runtime itself runs; before download Pumas runs each with its
    declared `probe` arguments and refuses a missing or failing one with
    its name and package. When the entry names an `envOverride` variable
    (`CXX` for the C++ compiler) and the user's environment sets it, Pumas
    probes the program it names instead and passes that variable to the
    child, on top of the child-environment allowlist. `hostLibraries`
    lists the sonames a build links but does not bundle. Before download,
    Pumas resolves each declared soname on the host with the library
    lookup #235's ELF check uses, and refuses a missing one with its name
    and package. Both kinds of entry carry `packages`, a map from the
    os-release `ID` (falling back through `ID_LIKE`) to the distribution's
    package name, so the refusal names the host's package; host libraries
    and tools stay host-owned. After download, #235's `DT_NEEDED` check
    (section 7) confirms the declared list.
    Driver requirements (`cudaDriverMajor`, `computeCapability`) are
    checked at launch, as trellis.cpp and ONNX Runtime do today. A
    driver too old for `cudaDriverMajor` is refused with the driver
    download offer; a GPU below `computeCapability` is refused with that
    minimum and the GPU's own value, since no driver can raise it. At
    install they only rank. A variant fits when the host meets its `os`,
    `arch` and install requirements.
  - Device observations rank variants; they do not gate them. `cpu` is
    always observed. `cuda` is observed by the shared NVIDIA driver probe,
    `rocm` on Linux by `/dev/kfd`, `vulkan` and `sycl` on Linux by render
    nodes, and `metal` and `coreml` by macOS on Apple Silicon. Other
    combinations, such as Vulkan, HIP or SYCL on Windows, have no
    observation and are judged at launch, as today. ADR 0015 refines these
    probes.
  - The default choice among fitting `qualified` variants is one whose
    device is observed and whose driver requirements are met: GPU before
    NPU before CPU, and the highest `cudaDriverMajor` the host meets before
    a lower one. Manifest order breaks ties. When no fitting variant meets
    that, there is no default, and the dialog lists the fitting variants
    with their warnings. Plugins added from this ADR on (vLLM, MLX, SGLang
    and later ones) use this rule. sd.cpp (#235) and Strata (#236) keep the
    selection and refusal timing of their own ADRs (0011 and 0012) when
    they migrate, as the six existing providers do.
  - All six existing providers keep today's selection in phase 1:
    ONNX Runtime lists its builds in today's order with no recommendation;
    llama.cpp lists its builds in order and, on Linux, prefers a GPU build
    (Vulkan, then ROCm, then SYCL) when today's native device-node check
    passes, else the CPU build; on Windows that check never passes, so the
    CPU build is the default and the GPU order applies only when no CPU
    archive exists; trellis.cpp keeps ROCm on AMD, Vulkan otherwise, and
    CUDA 13 or 12 by compute capability; Torch keeps its install strategy's
    choice; Basalt and Ollama have one build per platform. Phase 1 leaves
    today's selection code where it is (in `pumas-core` and
    `pumas-app-manager`), keyed by manifest id. In phase 3 it moves into a
    Tier 3 `variant_selection` part (section 4), a small hook injected at
    the composition root. llama.cpp's stable releases, which carry no
    binaries and point to a build release for their archives, stay part of
    that code.
  - The user may install any fitting `qualified` variant, including one
    whose device is not observed or whose driver requirement is not met;
    that is shown as a warning, not a block, so every build that can be
    installed today still can. A variant whose `os`, `arch` or install
    requirements fail is shown with the failed requirement as its reason.
  - Fit is computed per listed release. A wheel asset's `manylinux_X_Y` tag
    is an implicit `glibc` requirement of that release, read from the asset
    name before any download, so no value is written in the manifest. An
    older release that fits stays installable when a newer one does not,
    down to the `compatibleVersions` floor. The failed requirement names the
    release it was judged on. A variant's evidence covers the newest
    release for each lower manylinux tag it offers, so that fallback rests
    on evidence too; this applies to variants added from this ADR on, and
    existing providers keep today's per-release manylinux filtering
    (`python_index.rs`) with no evidence gate. Until a new variant's
    evidence covers that release, such a host is refused with the newest
    release's glibc need and, worded as a plan, that releases for its
    glibc come with a later Pumas release.
  - NVIDIA driver facts come from the one shared probe,
    `platform::nvidia_driver` (libcuda's `cuDriverGetVersion` and device
    attributes), which also works under WSL2 through `/usr/lib/wsl/lib`.
    An NVIDIA GPU is present when either that probe or Torch's PCI scan in
    sysfs finds it; the scan sees a GPU with no driver or with nouveau,
    and the probe sees it under WSL2. A GPU that is present with its driver
    missing is treated like a driver too old: a warning and the driver
    download offer. Under WSL2 the probe loads only when the Windows driver
    is installed, and `/dev/dxg` exists for any GPU vendor. So under WSL2
    (observed below) with the probe not loading, Pumas shows a
    conditional note: if this PC has an NVIDIA GPU, install or update its
    Windows driver to use it under WSL2. WSL1 gets no driver note, since
    it has no GPU access. Phase 3 moves Torch's `nvidia-smi` call on
    Windows onto these facts. llama.cpp's
    `variant_selection` keeps reading today's native device nodes
    (`/proc/driver/nvidia`, `/dev/nvidia*`, `/dev/kfd`, render nodes), not
    the libcuda probe, so its defaults on native Windows and under WSL2 stay
    as they are. `cpuFeatures` names are Pumas-defined and mapped from the
    kernel's CPU flags (`avx2`, `f16c`, `avx512f`; on AArch64, `dotprod`
    from `asimddp` and `fp16` from `asimdhp`). The manifest pull request
    reads a floor from the built release (its build log or the compiled
    extension's ISA), not from build-script defaults; optionally
    dispatched libraries (such as vLLM's AVX-512 and AMX ones) do not
    count.
  - Unlike glibc, a CPU floor cannot be read before download, so new
    releases are offered on the declared floor. The scheduled CI job
    (section 9) compares each new release's compile flags with the
    variant's `cpuFeatures` and opens an issue when they differ, which
    leads to a manifest update in a Pumas release. Until then, and for a
    floor the evidence host cannot reveal (its CPU has more features than
    the floor), an illegal-instruction exit at launch is the safety net: it
    is refused with a reason that names the variant's `cpuFeatures`.
  - A `preferIndexFor` entry for PyTorch's index covers the Torch family:
    the `torch*` projects PyTorch publishes that the install's metadata
    names (today `torch`, `torchvision`, `torchaudio`, `torchcodec`). A CI
    check fails when a new upstream release names a `torch*` project that a
    source's list lacks.
  - `preload` names libraries inside the install, on Linux variants only.
    One that is missing is reported as a note at launch, never skipped
    silently. Pumas does not preload host libraries.
  - Pumas also observes whether Linux runs under WSL, from
    `/proc/sys/kernel/osrelease` or `WSL_DISTRO_NAME`, and whether it is
    WSL2, from a kernel release naming `WSL2` or from `/dev/dxg`. That
    fact only selects notes and the driver-download offer. It is never a
    `requires` key and never a refusal.
  - A variant's `deviceModes`, when declared, narrow the manifest's device
    modes to what its accelerator, or an execution provider bundled in its
    build, supports. A variant that omits them inherits the manifest's.
    `get_runtime_providers` reports a plugin's device modes as the union
    of its installed variants' modes once any is installed, which is what
    today's Torch-only narrowing (`handlers/runtime_profiles.rs`) does;
    Torch's `variant_selection` part maps each install to its modes from
    its recipe and its install probe, as `torch_device_modes` does today
    (a `cpu` build whose probe passed `mps_tensor` also offers `gpu`, and
    a build with no recorded build field counts as accelerated).
    ONNX Runtime's one `cpu` variant omits them, as today: on macOS its
    `gpu` mode uses the bundled CoreML provider, and elsewhere `gpu` on a
    CPU build is refused at launch with today's reason. A control that
    names `accelerators` is offered only on matching variants.
  - For new manifests, Pumas refuses a host before any download when no
    `qualified` variant fits it. The refusal gives the reason of each
    `planned` or `out_of_scope` variant for the host, the failed requirement
    of each variant that did not fit, or the declared platforms. It applies
    to managed installs only; `access.external` profiles stay available,
    which the refusal reason may point to.
  - Existing providers keep today's timing in phase 1: their `planned` and
    `out_of_scope` platforms are refused at managed launch, as
    `platform_launch_refusal` does today, and installs that work today
    (such as Ollama's Windows archive) still work. A later
    manifest pull request may move a provider to install-time refusal.
    `planned` reasons copied from `process_owner.rs` are reworded as plans,
    without "not yet qualified"; `out_of_scope` reasons keep their
    explanation. The refusal's list of "the managed runtimes qualified
    there" (`platform_launch_refusal`) becomes "supported there".
  - `qualified` means supported: offered for install and launch. Its bar is
    the same for every plugin: recorded evidence of install, protocol and
    adapter tests on the variant's OS and architecture, plus a served
    request on the variant's accelerator, on a host that lacks the ISA
    levels the release dispatches to above its declared `cpuFeatures`
    floor (for vLLM on x86_64, `avx512f` and AMX) when a test host offers
    one; otherwise the evidence records which features its hosts had. Test
    hosts are GitHub-hosted standard runners and the owner's machines. The
    per-variant evidence harness installs a named variant whatever its
    qualification, through a path only the harness uses; the shipped GUI
    and API cannot reach it. The owner-machine runs use the same harness. A
    variant may qualify without a served request only by an explicit owner
    decision for that variant, recorded in
    [Decisions recorded](#decisions-recorded); MLX is the one so
    far. Otherwise it stays `planned`.
  - Platforms `process_owner.rs` qualifies today (for example Torch, ONNX
    Runtime and llama.cpp on macOS, and CUDA builds on Windows) keep
    `qualified` on their existing evidence, and cite one legacy evidence
    record: the qualification table copied from `process_owner.rs`. The bar
    applies to variants added from this ADR on.
  - `planned` means the variant is listed with its reason and never chosen.
  - Qualification evidence is recorded as evidence (`STRATA.json`,
    `verified-runtimes.json`, the plugin's evidence record). It is never
    surfaced as a status label: no "not yet verified" tag on a plugin,
    backend or platform in the UI or the API (owner decision, 2026-12-14).
  - Torch shows such a label today, in two API fields and three GUI
    strings: `TorchRuntimePreview.qualification` (`contract.rs`) and
    `TorchInstalledRuntime.qualification` (`contract/torch_runtime.rs`) send
    `"unverified"`; the GUI shows "Unverified release · packages are
    resolved when installed" (`VersionListItemInfo.tsx`), and
    `torchInstalledSummary` (`torch-install.ts`) joins the qualification
    into the installed summary. The install preview also says the runtime
    "is marked verified only if they match" (`TorchInstallPreview.tsx`).
    Phase 1 removes the "Unverified release · ..." string
    (`VersionListItemInfo.tsx`), drops the qualification from
    `torchInstalledSummary` entirely, and rewords the preview sentence to
    say that the evidence is shown only when the installed versions match
    the record. A version with a verified record shows that evidence and
    others show nothing. Both API fields stay required and are sent as
    `qualified` for every offered or installed version, matching
    `qualified`'s meaning here (supported: offered for install and
    launch). `unverified` is never sent. It stays in the exported enum
    (`TorchRuntimePreviewQualification`), documented as deprecated and
    never sent, so typed consumers that compare against it still compile;
    it is removed only with the fields, in an announced breaking release.
    The preview's domain string `"unverified"` and the installed runtime's
    `qualified: false` (from `torch_verified::is_verified`) both project to
    `qualified`; that bool now feeds the `evidence` field. The change of
    meaning is announced (section 12). A version's evidence, where it has
    a record, is a new optional `evidence` field. Both `qualification`
    fields, which share that enum, are deprecated in favour of it and kept
    (section 12). The
    installer's `"qualification": "not verified by Pumas"` in each
    install's `runtime.json` (`installer/torch.rs`), which nothing reads
    back, is dropped in phase 1 too.
  - **macOS means Apple Silicon only, for every plugin** (owner decision,
    2026-12-14). Intel Macs are deprecated and not supported. No manifest
    declares a macOS x86_64 variant. Pumas refuses such a host with that
    reason before variant fit, so a variant without `arch` never matches
    it. This drops the ONNX Runtime builds for Intel Macs that ADR 0009
    lists (`osx-x86_64`, and `osx-universal2` as an Intel build),
    llama.cpp's `macos-x64` build and Ollama's `darwin-amd64` build. Apple
    Silicon keeps `osx-universal2` as its fallback for older ONNX Runtime
    releases without `osx-arm64`.
- **Version windows are compatibility facts, not pins.**
  `release.compatibleVersions` states the oldest upstream release that
  works, such as Basalt's 0.5.6 floor or the ONNX C API floor in ADR 0009.
  Newer releases are listed without a ceiling unless the manifest records
  why one exists (`ceilingReason`). A variant may carry its own floor, or
  a range, when its builds differ (vLLM's CUDA builds change index at
  0.35.0). vLLM's do: its CUDA and ROCm variants start at 0.22.0. The
  default PyPI wheel targets CUDA 13 from 0.20.0 (earlier ones defaulted
  to CUDA 12),
  and its API key guards `/v2` and `/inference` as well as `/v1` only from
  0.22.0, so the manifest's `auth.guards` holds from there (`/cohere`
  routes and their guard both arrive in 0.27.0). Its CPU
  variants start at 0.24.0, the first release with the
  CPU memory model Pumas relies on (section 8): the reservation from
  `--gpu-memory-utilization` times the node total came in 0.20.0 (earlier
  releases sized the KV cache from `VLLM_CPU_KVCACHE_SPACE` or half of
  memory), and the cgroup clamp in `get_memory_node_info` in 0.24.0.
- **Modalities come from the runtime first.**
  - `adapter.modalities.runtime` says where the worker reports them: the
    `/v1/models` architecture, a health field, or a Tier 2 load result.
  - `byModelType` applies per library model type when the runtime reports
    none. That way Torch's audio models, ONNX pooled output and a VLM on vLLM
    each get the right set.
  - A plugin never declares one static set for every model.
- **Admission is declared.**
  - `serial`: Pumas admits one generation per profile and refuses the others
    as busy, as for trellis.cpp today.
  - `runtime`: the runtime queues and batches itself (vLLM, llama-server),
    and Pumas applies only its shared admission permits.

  Device leases inside a Tier 2 worker stay with the worker.
- **Everything is validated before it ships.** Manifests are compiled in, so
  an invalid manifest is a build defect.
  - A registry test decodes every embedded manifest with its schema version.
    It rejects unknown fields and checks the cross-field rules. Each mode has
    a launch (its own or `worker.launch`), and each endpoint belongs to a
    task in `adapter.tasks`: `chat` to `chat`, `completion` to
    `completion`, `embedding` to `embedding`, `image_generation` to
    `image_generation`, `rerank` to `reranking`, and `systemone` to
    `decision`. `/v1/models` needs no key or task: it is
    implied whenever a plugin declares any OpenAI endpoint, as today
    (trellis.cpp declares none, so it has none). Each control other than
    `device_mode` and `device_id` has arguments, and the modes a control
    names are declared modes. Each component alternative names declared
    slots, and each `source` a variant names is declared. Each variant's
    `deviceModes` are a subset of `placement.deviceModes`, and each
    control's `accelerators`
    are declared by some variant. A control computed from free memory
    declares a `headroom` for every accelerator class it applies to.
    Every `planned` and `out_of_scope` variant has a `reason`. Every
    `qualified` variant resolves to a source (named, matched by its
    assets, or chosen by the plugin's `variant_selection` part) and names
    its evidence record. Each
    `accelerator` is in the closed set, asset keys are unique per source,
    `preload` appears only on Linux variants, and `directUrlOrigins` only
    with the `python_index` installer. When `listen` is present it has an
    entry for `worker.transport` and for every variant's `transport`
    override, and the address-variable rule below holds for each of them.
    A manifest whose `transport` is not `loopback_http` and that allows
    direct access or a container declares `listen.loopback_http`. A
    transport's address variables (`{socket_path}` for `private_socket`;
    `{host}` and `{port}`, or `{address}` for both, for `loopback_http`)
    appear exactly once across `launch.args`, `launch.env` and that
    transport's `listen` entry, and neither `launch.args` nor `launch.env`
    names a variable `listen` supplies, so an engine can never fall
    back to its own default address. Ids are unique.
  - CI fails on any violation.
  - Registry order is the embedding order in `pumas-rpc`, which matches
    today's `ProviderRegistry::builtin()` (Ollama, llama.cpp, ONNX Runtime,
    Torch, trellis.cpp, then Basalt), so `get_runtime_providers` keeps its
    order. `sidebarPriority` orders only the sidebar and `get_plugins`,
    which keeps today's filter (`enabledByDefault`) and lists exactly the
    embedded plugins (Basalt only where its feature is on, matching
    `get_runtime_providers`). Ties in `sidebarPriority` (Basalt and
    trellis.cpp share 23) break by registry order, where today they follow
    hash-map order.
  - The runtime decoder applies the same checks. A defect that slips through
    disables only that plugin, with its reason, and never yields a partial
    plugin or fails startup.
- **Required and optional sections.** Identity, `release`, `variants`,
  `worker` and `adapter` are required. Each optional section has one
  default:
  - `storage`: names derived from `id`;
  - `access`: managed only, with no native API;
  - `pipeline`: no saved settings applied, and no Thinking or error mapping;
  - `presentation`: last in the list, disabled;
  - `models`: no library formats, so the plugin serves no library model;
  - `placement`: the `auto` device mode only, with no controls;
  - `legacy`: absent for new plugins. `get_plugin` then returns a
    `PluginConfig` built from identity and `presentation`, with
    `installationType` derived from the sources' installers
    (`python-venv` for a `python_index` venv, `binary` otherwise) and the
    other fields at their schema defaults.

  Optional fields inside required sections have defaults too:
  `adapter.gatewayAliasPolicy` is `library_model_id`, and
  `worker.messages` are generic messages naming `displayName`. A field the
  schema does not define is still rejected.
- **Where the registry lives.**
  - The schema, decoder and registry are in `pumas-core`, which takes
    manifests as input and embeds none.
  - `pumas-rpc`, the composition root, embeds the manifests at build time
    and passes them in.
  - `basalt.json` is embedded under the same condition as
    `basalt_distribution::available()`: the `basalt` feature (on a Linux
    x86_64 build until
    [#388](https://github.com/MrScripty/Pumas-Library/issues/388) made
    Basalt cross-platform). That embedding replaces `available()` as the
    registration switch, so builds without the feature list no Basalt
    provider.
  - The library-only build passes no manifests and carries no launch
    templates. It still embeds the Torch worker files until phase 4
    removes `torch_sidecar.rs`'s table (section 9).
  - Tier 3 adapters live in `pumas-rpc/src/plugins/<id>/`.

### 2. Plugin processes are private workers

The Pumas gateway (`/v1`, model operations, the JSON-RPC methods) is the only
endpoint that users and applications use. A managed plugin process is a
**private worker** of Pumas.

- A worker's address is never part of a public contract. It is not listed in
  `/v1/served-models` or `/v1/capabilities`, and the GUI and documentation do
  not offer it.
- The calm engine view shows the gateway instead of a worker URL
  (`Engine.endpointUrl`, and the URL passed to the Ollama section of
  `EnginePage.tsx`). The exception is a profile with direct access
  (section 3).
- External profiles point at servers the user runs and are unaffected.

Today managed profiles listen on loopback TCP ports derived from a base port
plus a hash of the profile id (`launch_specs.rs`). Torch uses 8401–18400,
llama.cpp starts at 18081, and the legacy `launch_torch` path uses 8400. Any
local program can reach these ports. The Torch token protects every route
except `/health`, but each port is still a second address beside the
gateway, which ADR 0002 warned against.

**Existing address fields and settings.**

- `RuntimeProfileStatus.endpoint_url`, `ServedModelStatus.endpoint_url` and
  `ServingEndpointStatus.endpoint_url` are already optional. They are absent
  for a `private_socket` worker, whose address is neither a URL nor public.
  They carry the loopback URL for a `loopback_http` worker, as now. An
  additive `transport` field says which case applies.
- `RuntimeEndpointUrl` stays an http(s) URL type. A socket or pipe address is
  internal process-owner state and never enters a contract.
- A persisted explicit `port` or `endpoint_url` on a managed third-party
  engine's profile is honored as direct access on loopback where the
  manifest allows `directAccess` (section 3; otherwise it is dropped with
  a notice), for
  example the default Ollama profile's `127.0.0.1:11434`. Only implicit ports
  change, from hash-derived to random per launch.
- RPCs that take a caller-named `connection_url` (`torch_*`, `ollama_*`) keep
  working for servers the caller names. For an owned worker they resolve the
  worker through the process owner (section 12).
- `check_plugin_health` and `call_plugin_endpoint` resolve the worker through
  the registry and the process owner, not `defaultPort`.
  `call_plugin_endpoint` keeps its endpoint names and request templates
  (`stats`, `loadModel`, `unloadModel`, `listModels`) from `legacy.api`
  (section 12). With no Pumas-owned worker, both use the address of the
  plugin's default profile when that profile saves one (Ollama's
  `127.0.0.1:11434`, as today). Otherwise `call_plugin_endpoint` refuses
  and `check_plugin_health` reports not healthy, each with the reason that
  no worker is running and no address is saved. When several owned
  instances of the plugin run, both use the default profile's instance,
  otherwise the most recently started one. `check_plugin_health` probes
  `legacy.connection.healthEndpoint`; a plugin with no `legacy.connection`
  (ONNX Runtime, Basalt, trellis.cpp) keeps reporting not healthy, as
  today. Both send through the
  shared provider client that the gateway and native passthrough use, not
  `PluginApiProxy`'s plain TCP client, so they reach a `private_socket`
  worker and send the per-launch key where the worker requires one.

**Transport is a manifest field** (`worker.transport`). The protocol messages
do not change with it.

| Transport | Used by | Address |
| --- | --- | --- |
| `private_socket` | Pumas-maintained workers (Tier 2: the ONNX host and the Torch worker), and third-party engines that serve HTTP on a Unix socket (vLLM's `--uds`) | Linux and macOS: a Unix domain socket in a short mode-0700 directory that Pumas creates for the instance. Windows: a randomly named pipe restricted to the current user. Passed to the worker as `{socket_path}`. |
| `stdio` | Allowed for a worker that serves one request at a time | The worker's stdin and stdout, held by Pumas |
| `loopback_http` | Third-party engines that only offer HTTP on TCP (SGLang, llama-server, Basalt, trellis-server, sd-server, Strata, unless a manifest pull request finds a socket option); every engine's direct access and containerized form | A random free loopback port, with a per-launch key where the engine supports one |

**For Pumas-maintained workers, `private_socket` replaces the listening
port.** HTTP/1.1 runs unchanged over the socket or pipe, so the protocol
keeps its paths, JSON bodies, NDJSON streams and error shapes. There is no
port to allocate or conflict, and other programs cannot reach the worker.
The worker still dies with Pumas through the existing parent-death machinery
(`PR_SET_PDEATHSIG`, the kill-on-close Job, the macOS watcher, the parent-PID
variable). The per-backend token stays as defense in depth, but it no longer
guards the only boundary.

| Concern | Rule |
| --- | --- |
| Unix socket path | `sun_path` holds 108 bytes on Linux and 104 on macOS, and a launcher root alone can be longer, so the socket never lives under it. Linux uses `$XDG_RUNTIME_DIR/pumas/<random>/w.sock` when that variable names a directory the user owns with mode 0700, as the XDG spec requires, and `/tmp/pumas-<uid>/<random>/w.sock` otherwise (WSLg sets it to `/mnt/wslg/runtime-dir`, owned by uid 1000, so other users fall back). macOS uses `$TMPDIR/pumas/<random>/w.sock`. Each directory is mode 0700 and owned by the user. It is removed when the worker stops, and orphans are removed at startup with the stale-instance scans. |
| Windows named pipe | The worker is the pipe server. It creates every instance itself, one per concurrent connection, with `PIPE_UNLIMITED_INSTANCES`. Pumas chooses the name `\\.\pipe\pumas-<random>`. The worker creates the first instance with `FILE_FLAG_FIRST_PIPE_INSTANCE` and a security descriptor that admits only the current user, so a squatter who created the name first makes the launch fail instead of being trusted. Pumas treats the pipe as ready only after the custody check. |
| Custody and readiness | Today ownership is proven by attributing a TCP listener to the owned process tree (`owns_listener`, the Job's TCP table on Windows, `lsof` on macOS). For sockets and pipes it is proven by the server-side pid: `SO_PEERCRED` (Linux), `LOCAL_PEERPID` (macOS), `GetNamedPipeServerProcessId` (Windows). That pid must belong to the instance's owned process tree. Readiness is that check plus the protocol handshake. A worker that fails is stopped, and the launch is refused with the reason. |
| Client | The provider clients use reqwest for TCP today. Over a socket or pipe they use hyper's HTTP/1.1 client on a tokio `UnixStream` or named-pipe client. This sits behind the same provider-client type, so callers do not change. |
| Server | The Rust ONNX host serves with hyper on the same streams. The Torch worker's ASGI server must bind a Unix socket on Linux and macOS, and a named pipe or `AF_UNIX` socket on Windows. The Windows case is a risk for phase 4 (see Risks). |

Behavior over the private transport:

- **Concurrency.** Each request has its own connection, as now, so a slow
  video generation does not block a health check or a slot query.
- **Streaming and progress.** NDJSON events are written to the response body
  exactly as on TCP (`/api/videos/generate`, mesh progress).
- **Cancellation.** Closing the connection is the disconnect signal, as on
  TCP. The worker cancels at its next checkpoint, and the
  [generation lifetime](../contracts/generation-lifetime.md) outcome rules do
  not change. The process owner stops a stuck worker.
- **Large binary results** follow ADR 0010. Videos, meshes and long audio go
  to the staging directory named in the request, and Pumas checks and
  publishes them. Inline results (one PNG, short PCM) stay in the body under
  the existing whole-payload bound. Separately from the transport, protocol 4
  may return an inline result as a raw binary body (`application/octet-stream`
  with the facts in headers) instead of base64.

**`stdio` is allowed but is not the default.** It needs no filesystem name
and ends exactly when the parent does. But one stream must multiplex
concurrent requests, which needs framing and request ids that HTTP
connections already give. Python libraries print to stdout and would corrupt
the channel unless the worker moves its own stdout. Cancellation would need a
protocol message instead of a connection close. A worker that serves one
request at a time and controls its output may choose it.

**Third-party HTTP engines use a private socket where they offer one, and
loopback HTTP otherwise, still as private workers.**

- An engine that can serve HTTP on a Unix socket runs managed on
  `private_socket`, with the same directory, custody (`SO_PEERCRED`) and
  client rules as Tier 2. vLLM does, through `--uds` (present before all
  of its variant floors), so its managed HTTP API has no TCP port:
  programs of other users, and Windows programs under WSL2, cannot reach
  it. The per-launch key stays as defense in depth. vLLM also opens
  internal listeners: a torch.distributed rendezvous on TCP (through
  0.27.x, and later for ROCm with AITER) and gloo groups. The manifest
  pins them to loopback through `launch.env` (`VLLM_HOST_IP=127.0.0.1`,
  `GLOO_SOCKET_IFNAME=lo`); review records the internal listeners for
  every release from the floors, and the manifest pull request confirms
  with a listener scan that none binds beyond loopback. The manifest's
  `listen` maps each transport to its arguments, so direct access
  (section 3) and the containerized form (section 8) use `loopback_http`
  instead.
- Engines on `loopback_http` bind `127.0.0.1` on a port that Pumas picks
  at random for each launch, never a fixed well-known port.
- Where the engine supports one, they get a per-launch API key that Pumas
  generates: `VLLM_API_KEY` for vLLM, `LLAMA_API_KEY` for llama-server, a
  per-launch key file for sd-server (which has no environment channel),
  and others as their manifests declare. Pumas sends the key on
  every request, so other local programs can connect but cannot use the
  routes the key guards.
- An engine with no key channel is `loopback_only` (section 1), and its
  manifest review records that residual exposure. So are the routes
  outside a partial key's `auth.guards`, wherever the engine listens on
  loopback. vLLM's key guards only `/v1`, `/v2`, `/inference` and
  `/cohere`, so on loopback (its direct access and containerized form)
  its `/invocations`, `/pooling`, `/score`, tokenizer and
  `/scale_elastic_ep` routes are open to local programs (its security
  guide). Its security guide also lists `/pause`, `/update_weights` and
  other RL routes, but every release from 0.22.0 through v0.35.0
  registers them only under `VLLM_SERVER_DEV_MODE`, which Pumas never
  sets; review checks the worker's environment for it. Under WSL2 a
  loopback port may be reachable by Windows programs, through WSL's
  localhost forwarding.
- Liveness-only health endpoints that engines leave unauthenticated reveal
  nothing else. A health route that runs the engine, such as vLLM's
  `/health_generate`, is in `auth.unguarded` like any other.

Why workers stay separate processes, and why the Torch worker stays Python,
is under [Alternatives considered](#alternatives-considered).

### 3. Native engine access

Some users want engine features that the Pumas contract does not model, such
as llama-server's `/slots` and `/tokenize`, vLLM's `/metrics`, SGLang's
native endpoints or the Ollama API. The manifest's `access` section declares
three ways to reach them, in order of preference.

**1. Native passthrough through the gateway (the default answer).**

- A plugin whose manifest sets `access.nativeApi.public` gets the gateway
  namespace `/v1/providers/<plugin>/<profile>/<native path>`.
- Only routes listed in `access.nativeApi.passthrough` are forwarded, by
  method and path. Examples are llama-server's `GET /slots`, `GET /props` and
  `POST /tokenize`, vLLM's `GET /metrics`, SGLang's native routes and the
  Ollama native API. Any other path is refused with HTTP 404 and
  `invalid_request`, and the reason lists the declared routes.
- The client authenticates to the gateway as for any route. Pumas adds the
  worker's per-launch key itself, so the worker key never leaves Pumas.
- A request for a profile that is stopped, starting or being replaced is
  refused with `capability_unavailable` and the profile state, instead of
  failing at a dead port.
- A route marked `generation: true` uses the shared generation transport and
  admission permits. Other routes use the bounded non-generation transport.
  Both keep the gateway's body bounds.
- **The contract is the engine's, not Pumas's.** Pumas guarantees routing,
  authentication, admission and lifecycle refusals. It does not validate,
  adapt or version the bodies. They are the engine's native API, documented
  at the manifest's `docs` link, and they can change with the engine's
  version.
- The namespace is additive. It never becomes the way to reach a capability
  that Pumas models: chat, embeddings, images and the rest stay on `/v1` and
  model operations.
- Pumas-maintained workers have no passthrough. Their protocol is private,
  and exposing it would freeze it as a public contract.

**2. Direct access to a managed engine (opt-in per runtime profile, off by
default).**

- It is offered only when the manifest sets `access.nativeApi.directAccess`.
  Review allows that only for third-party engines with a documented public
  API (llama-server, vLLM, SGLang, Ollama). It is never offered for Torch,
  the ONNX host or any other Pumas-maintained worker.
- When the user turns it on, Pumas launches that profile's worker on a stable
  loopback port the user chooses, with the manifest's
  `listen.loopback_http` arguments when its managed transport is a socket.
  - Binding to the LAN is a second, separate opt-in, refused unless the
    profile has a key with no `auth.guards` (section 1). vLLM's key is
    partial, so its LAN binding is refused with the `auth.unguarded`
    routes as the reason; loopback direct access and the gateway remain.
  - The key is generated by Pumas, kept in Pumas's unified secret store
    (the OS keyring, owner decision 2026-12-14), shown to the user, and
    rotatable. That store is owner-directed work in its own pull request
    (today only S3 sources use the keyring, behind the `s3` feature, and
    the HF token is a plain file); it is a phase 3 prerequisite, so keyed
    direct access and the saved-port upgrade below ship only with it. The
    key is never written to plain text; with no keychain available,
    direct access with a key is refused with that reason. It replaces the
    per-launch key for that profile only, and Pumas uses it for its own
    requests too.
- Pumas shows the URL and key, and states what direct calls skip: saved
  inference settings and Thinking Level, usage counting, Pumas admission and
  the priority of Pumas's own requests, refusals with codes and reasons, and
  the shared generation lifetime.
- When the key is partial, the status and the GUI also list the routes in
  `auth.unguarded` that it leaves open (for vLLM, `/invocations`,
  `/pooling`, `/scale_elastic_ep` and the rest of its `auth.unguarded`
  list), as they say for an engine with no key channel.
- Pumas keeps lifecycle control. Restarts, unloads, model swaps and version
  changes still happen, and direct clients see dropped connections. Pumas
  records each such event with its time and reason, on the profile's status
  and in the GUI.
- Section 2's rule (random port, per-launch key, nothing advertised) stays
  the default for every profile. Direct access is the only exception. It is
  explicit and per profile, shows in the status as `direct_access: {url,
  exposure: "loopback" | "lan"}`, and is turned off by the same setting.
  Under WSL2, the status and the GUI add a note that WSL's localhost
  forwarding may let Windows programs reach a loopback port. It is a note,
  not a refusal.
- **Upgrade.** A profile with a saved explicit port or endpoint, such as the
  default Ollama profile's `127.0.0.1:11434`, starts with direct access on
  loopback.
  - Where the engine has no key channel (Ollama), nothing that relies on
    the port breaks, and the status says so.
  - Where it has one (llama.cpp, whose managed launch passes no key
    today), the key becomes required on the guarded routes and is shown to
    the user, and the phase 3 release notes announce that change. With no
    keychain, the profile's direct access is refused with that reason and
    the gateway stays.
  - A saved port on a Pumas-maintained worker's profile (Torch) is not kept,
    and the profile shows a notice saying so.
  - The same holds for a saved port or endpoint on a third-party engine
    whose manifest does not allow `directAccess`, such as Basalt's
    accepted `http://127.0.0.1:<port>/` endpoint: the managed worker moves
    to its private address, and the profile shows a notice that the saved
    address is no longer served.
  - Every other profile starts with direct access off.

**3. External profiles: the reverse direction.** An external profile points
Pumas at an engine the user runs. Pumas uses it through the same adapter tier
but owns no lifecycle. Today `supports_external_profiles` is true only for
Ollama and llama.cpp. It becomes `access.external.supported`, with the health
check Pumas uses to observe the engine. Tier 1 engines can generally support
external profiles. Tier 2 workers cannot, because their protocol is private
and Pumas launches them.

| Way | Who runs the engine | Who can call the engine | Manifest field |
| --- | --- | --- | --- |
| Managed (default) | Pumas | Pumas only (section 2) | `access.managed` |
| Native passthrough | Pumas | Gateway clients, on declared routes | `access.nativeApi.passthrough` |
| Direct access | Pumas | Anyone holding the profile's key, on the chosen port | `access.nativeApi.directAccess` |
| External profile | The user | Whoever the user allows; Pumas uses it | `access.external` |

### 4. Adapter tiers

A tier is chosen per capability, not per plugin. `adapter.tier` is the
default, and a manifest may name a different tier for a capability. A Tier 3
adapter may also supply parts of a plugin's behavior, such as placement
planning, model registration or variant selection (section 1), while its
requests stay on the plugin's own tier (Tier 1 or 2).
`adapter.custom.parts` lists those parts.

**Tier 1: an OpenAI-compatible HTTP server (manifest only).** A generic
adapter in Pumas, driven by the manifest, does the following:

- it launches the declared command and waits for the declared readiness;
- it forwards `chat`, `completion`, `embedding`, `image_generation`
  (`/v1/images/generations`) and the declared extensions (`rerank`,
  `systemone`, and, once phase 3 adds their endpoint and task values,
  `audio_transcription` and `speech`; section 6) to the declared paths;
- it applies the shared pipeline stages (section 5);
- it reads modalities from `/v1/models` `architecture.input_modalities` when
  the runtime reports them, and from the manifest otherwise (ADR 0005).

It covers vLLM and SGLang, MLX (`mlx_lm.server`), Basalt, Strata's server,
the OpenAI part of `llama-server`, and LM Studio-like servers that the user
runs, as external profiles.

**Tier 2: the Pumas provider protocol (a manifest plus a worker program that
speaks it).** This tier is for runtimes that Pumas wraps itself, because the
runtime is a library or because the OpenAI API cannot carry the work.

- [torch-provider-protocol.md](../contracts/torch-provider-protocol.md)
  becomes `docs/contracts/pumas-provider-protocol.md`. It is a general,
  versioned and documented protocol that any plugin may implement, Pumas or
  not.
- It keeps ADR 0002's structure:
  - the handshake `GET /health → {status, protocol, capabilities, runtime}`;
  - a per-backend token in an environment variable, never argv;
  - a parent-PID watch, model-root containment and an output staging root;
  - slot control (`/api/load`, `/api/unload`, `/api/slots`);
  - one private endpoint per capability (image, video, audio, embedding,
    rerank, mesh);
  - the status, device and configuration routes;
  - NDJSON progress, cancellation at checkpoints when the caller
    disconnects, and typed refusals in `detail: {code, message}`.
- Text generation, which the Torch worker serves today on OpenAI-shaped `/v1`
  routes that the gateway proxies, stays a capability on the private
  transport. The routes stay private, so ADR 0002's rule against a second
  public `/v1` holds.
- It runs over `private_socket` (section 2), not a listening port.
- The header and variables get neutral names: `x-pumas-provider-token`,
  `PUMAS_PROVIDER_TOKEN`, `PUMAS_PROVIDER_PARENT_PID`,
  `PUMAS_PROVIDER_MODEL_ROOTS`, `PUMAS_PROVIDER_OUTPUT_ROOT`.
- The ONNX host's sessions, embeddings and rerank endpoints are folded in as
  capabilities.
- The first general version is protocol 4.
  - Torch protocol 3 stays supported for the migration overlap (section 12).
  - The current ONNX host protocol has no number or capability list, so there
    is nothing to negotiate, and it is not carried over.
  - The ONNX host moves to protocol 4 in the release that ships it as a
    separate program, and that release removes `pumas-rpc --onnx-host`.

The protocol exists beside Tier 1 for four reasons:

- the OpenAI API has no load, unload or slot control, and a wrapped library
  has no CLI that loads a model at launch, so Pumas must say what to load,
  where, and when to free it;
- it has no progress or cancellation semantics for long generations such as
  video and mesh (ADR 0010);
- it has no shapes for video and mesh generation, staged artifact output, or
  transcription and speech with Pumas's PCM primitives;
- ADR 0002 says a server Pumas maintains must not duplicate the public `/v1`
  facade, so the facade's validation, error projection and lifetime policy
  stay in the gateway, with one owner.

**Pumas-maintained worker programs ship as their own release files.** Pumas's
release workflow builds and publishes two:

- `pumas-onnx-host`, a separate binary crate with the current `onnx_host.rs`,
  `onnx_runtime/` and `ort`;
- the Torch worker, a `worker-torch-v*` release asset built from
  `torch-server/` in this repository (owner decision, 2026-12-14). The Torch
  plugin installs it next to its runtime venv.

Both come from `github_release` sources on this repository, with their
own `tagPrefix` and the `pumas_release` installer, downloaded and verified
like any plugin.
ADR 0009 rejected a separate executable because of the per-platform staging,
packaging, notarization, SBOM and smoke work, for "no behavioural gain". That
no longer holds. The pipeline is built once for every worker program, and
the gain is the end of the exception: one plugin shape, a main executable
without a native inference SDK, and worker fixes shipped without a Pumas
release.

**What a third-party backend chooses.**

| The backend... | Choose |
| --- | --- |
| ships its own server whose API is OpenAI-compatible for the work Pumas needs | Tier 1. Write a manifest. |
| is a library, or its authors are writing a server for Pumas | Tier 2. Implement the Pumas provider protocol. Never implement a Pumas-shaped `/v1`. |
| ships its own server with a non-OpenAI API that Pumas needs (job APIs, native progress) | Tier 3, if it meets the bar below. Otherwise Tier 2 through a small protocol server. |

**Tier 3: a custom adapter (a manifest plus one adapter module).** Custom code
must meet two conditions. First, the runtime's own server exposes a
capability Pumas needs through an API that neither Tier 1 nor Tier 2
expresses. Second, wrapping that API in a Tier 2 protocol server would add a
process and a second program to ship, for no behavioral gain.

The adapter implements one trait, `ServingAdapter`, with these functions:
`prepare_launch`, `observe_ready`, `load`, `unload`,
`execute(capability, validated request) -> outcome stream`, `cancel`, and
`describe` (capability descriptors and modalities). It lives in one module,
`pumas-rpc/src/plugins/<id>/`, named by the manifest in `adapter.custom`.
Shared code never imports the adapter or compares a plugin id; it calls the
trait through the registry.

The mixed cases:

- **Phase 1 parity rule.** Anything an existing provider's launch,
  readiness or serving does today that the declared fields cannot express
  stays Tier 3 code keyed by manifest id, with unchanged behavior, and is
  listed in Appendix B's custom column; a later phase may turn it into
  data. The cases known so far follow.
- **llama.cpp.** Chat, completions and embeddings use Tier 1. Four parts
  stay custom: the router (presets and router unload) in
  `serving_llama_cpp_router.rs`; the layer and MoE placement planner in
  `runtime_profiles/llama_cpp_placement.rs`, which no other runtime shares;
  the audio paths (`/props`, `/tts`); and the per-model serving-mode
  arguments (`LlamaCppServingMode::for_model`: `--embedding`,
  `--reranking`, batch sizes from the GGUF's trained context for pooled
  models, and the non-causal check for decision models), a
  `prepare_launch` part. So section 8's planners are not
  generic. Placement controls are data, but a planner that turns free memory
  into layer or expert counts is Tier 3 code named in
  `adapter.custom.parts`.
- **Ollama.** Everything except chat is Tier 3.
  - `/api/create` registers a library model under an Ollama name, and the
    gateway alias policy is the Ollama model name.
  - Load and unload go through the Ollama API (`keep_alive`).
  - With no key channel and no private transport, it is `loopback_only`.

  A managed Ollama is launched as `ollama serve`, with `OLLAMA_HOST` set to a
  random loopback port. The persisted default `127.0.0.1:11434` is honored as
  direct access.

### 5. Shared request pipeline stages

These stages run in the gateway and model operations for every plugin, in a
fixed order. The manifest's `pipeline` section configures each one, and no
handler implements one per provider.

1. **Admission.** Capability and modality checks (ADR 0005) are unchanged.
2. **Settings merge.** Saved per-model inference settings
   (`get_inference_settings`, `InferenceParamSchema`) fill each option the
   caller omitted.
   - Settings stay per model. Their schema follows the model's type and
     format, so a model served by two plugins keeps one set of saved values.
     The per-format tables in `inference_defaults.rs` stay the schema source.
     Phase 2 adds `context_length`, `max_tokens` and `reasoning_effort`
     (Thinking Level) to the safetensors LLM schema, which today has them
     only for GGUF or Basalt, so vLLM, SGLang and MLX models can save them.
     A plugin maps a schema key to its own field name, as vLLM maps
     `repeat_penalty` to `repetition_penalty`.
   - `pipeline.settings` says which keys the plugin can apply, and whether
     each goes to a request field or a launch control. For example,
     `context_length` becomes the `context_size` control at the next launch.
   - Choices may come from the runtime (`choices.from: runtime`), as sd.cpp's
     sampler and scheduler lists do in #256.
   - The GUI edits the per-model schema and shows, for each key, whether the
     serving plugin applies it.
   - A saved key the plugin cannot apply is skipped. The skip is reported in
     the response's Pumas metadata, and the saved value stays.
   - Caller fields are never refused for being outside `pipeline.settings`.
     The `/v1` gateway passes through fields it does not model, as now. Only
     model-operations options, Pumas's typed contract, keep today's refusals
     (`options.sampling is unavailable for this provider`).
   - The llama.cpp and Ollama fix now in flight becomes this stage's first
     consumer when it lands.
3. **Thinking Level mapping.** Pumas owns one vocabulary: `none`, `minimal`,
   `low`, `medium`, `high`, `max`.
   - `pipeline.thinking` maps each level to the fields the runtime
     understands, such as `reasoning_effort`,
     `chat_template_kwargs.enable_thinking` or a token budget.
   - The GUI offers only the levels the serving plugin maps.
   - An explicit caller level the runtime cannot express is refused with
     `invalid_request` and the reason. It is never rounded.
   - A saved level the runtime cannot express is skipped and reported, like
     any saved setting. A saved value never fails a request.
   - `explicitAliases` is the table that `has_explicit_option` hard-codes for
     Basalt today. A caller field in that list counts as an explicit choice,
     so the saved level does not override it.
   - Dialect values map onto the vocabulary. Basalt's `xhigh`, which
     `inference_defaults.rs` accepts as an alias of `max`, is declared as
     `"aliases": {"xhigh": "max"}`.
4. **Response normalization.** `reasoningField` names the runtime's
   reasoning output, which is projected to the public field. `usage` names
   where token usage comes from: the response's `usage`, or the final stream
   chunk when `stream_options.include_usage` is set. Pumas projects usage to
   the public shape and never estimates it. A runtime that reports none
   yields none.
5. **Error and refusal mapping.** `pipeline.errors` maps a runtime's status
   plus a message pattern to an existing model-operations code
   (`request_limit`, `capability_unavailable`, `unsupported_modality`,
   `invalid_request`).
   - Out of memory maps to `capability_unavailable`, with a reason that
     names the memory fact the runtime reported.
   - Anything unmapped stays `provider_failure`, with no default
     reinterpretation.
   - A new code is a contract change in model operations, never in a
     manifest.
   - The runtime's message becomes the reason after the gateway's redaction:
     absolute paths become library-relative, keys and tokens are removed,
     and the length is bounded.
6. **Generation lifetime and disconnect.** Every plugin uses the one
   [generation lifetime](../contracts/generation-lifetime.md) transport.
   `worker.cancellation` says what a disconnect does:
   - `close_connection` for Tier 1 servers;
   - `protocol_checkpoint` for Tier 2;
   - `job_cancel` for Tier 3 job APIs;
   - `restart_process`, as trellis.cpp does today.

   An unknown outcome is still reported once and is never replayed.

### 6. Capability-named enums replace provider-named ones

| Today | After |
| --- | --- |
| `RuntimeProviderId` (closed enum) | `PluginId`: a validated string newtype. The six existing values serialize exactly as now, so persisted runtime profiles (schema 2) and routes load unchanged. |
| `RuntimeProviderMode` (closed enum) | `PluginModeId`: a validated string, declared per plugin. Existing values are kept. |
| `AppId` (closed enum), `NativeRuntime` | The manifest `id`, the `storage` names and each release source's `installer` strategy. `acquisitionConsumer` keeps today's persisted names (`runtime.llama.cpp`, `runtime.onnx-runtime`, and so on) verbatim. |
| `ProviderBinaryLaunchTarget` | The `worker.launch` template, or a mode's own `launch` |
| `openai_endpoints` | `adapter.endpoints`, one key per `OpenAiGatewayEndpoint` value except `Models`, which is implied by any other. The keys are the task-style names, mapped one to one: `chat` → `chat_completions`, `completion` → `completions`, `embedding` → `embeddings`, `image_generation` → `images_generations`, `systemone` → `system_one`, `rerank` → `rerank`. Tier 2 plugins declare them too: Torch its `image_generation`, `embedding` and `rerank` endpoints, ONNX Runtime `embedding` and `rerank`. The speech keys (`audio_transcription`, `speech`) have no `OpenAiGatewayEndpoint` or `ServingTask` value today, because speech is dispatched by a `match` on the provider (`model_operations/speech.rs`). Phase 3 adds those values, a Pumas change, for Tier 1 engines; no manifest declares the keys before then. llama.cpp's own audio paths (`/props`, `/tts`) stay Tier 3 code (section 4). |
| `serving_tasks`, `supports_launch_on_serve`, `supports_model_catalog`, `supports_default_profile_fallback`, `managed_runtime_base_port`, the two managed-runtime messages | `adapter.tasks`, `modes[].launchOnServe`, `access.modelCatalog`, `access.defaultProfileFallback`, `worker.basePort` (until phase 3), `worker.messages` |
| `ProviderLaunchKind::InProcessRuntime`, `ProviderInProcessRuntimeTarget` | No provider declares them. The internal matches on them are deleted in phase 1; the public types stay deprecated until phase 5 (section 12). |
| `ProviderServingAdapterKind` | `AdapterTier { OpenAiCompatible, PumasProtocol, Custom(id) }` |
| `ProviderServingPlacementPolicy` | `placement.controls`, the declared `ServingRequestControl` set per mode through each control's `modes`. `memory_fraction` and `tensor_parallel` are added to `ServingRequestControl`, and to `ModelServingConfig` as optional fields; `tensor_split` already exists (llama.cpp dedicated mode). A planner, where one exists, is Tier 3 code (section 4). |
| `ProviderUnloadBehavior` | `UnloadBehavior { StopProcess, ProtocolUnload, RouterUnload, HttpRequest }`. `HttpRequest` uses `worker.unloadRequest` (method, path, and a JSON body with the same closed variables), which replaces the `api.*` unload templates for the serving path; `call_plugin_endpoint` keeps reading `legacy.api` (section 12). |
| `ProviderModelIdPolicy`, `ProviderGatewayAliasPolicy` | Unchanged values, declared in `adapter.modelIdPolicy` and `adapter.gatewayAliasPolicy` |
| `ServingTask`, `OpenAiGatewayEndpoint`, `ExecutableArtifactFormat`, `Modality` | Stay closed. They are Pumas's own capability vocabulary, so adding a value is a Pumas change to what the gateway and library understand. A plugin for a new artifact format (MLX-quantized packages, TensorRT-LLM engines) is therefore not manifest-only: the format is added to the library first. |

Widening `RuntimeProviderId` from an enum to a string is additive under the
API rules, because consumers must already accept new enum values. The desktop
contract type becomes a string. The frontend's `PROVIDER_IDS` allowlist,
which drops rows for an unknown id, is removed.

### 7. Installer strategies are generic building blocks

Installation stays in the version manager and the shared acquisition owner,
which handles resumable downloads, publisher digests, custody, receipts and
restart reconciliation. The per-runtime code in the `NativeRuntime` matches
and the `*_distribution.rs` modules becomes five strategies driven by the
manifest.

Each release source names its strategy, so a plugin with several sources can
use several. A plugin could, for example, use an official release where one
exists, and `source_build` only for what none publishes.

| Strategy | Built from | Used by |
| --- | --- | --- |
| `native_archive` | The current native path: an asset glob per variant, the publisher's SHA-256, extraction, an entry check, `native_links` | llama.cpp, trellis.cpp, Basalt, ONNX Runtime from GitHub |
| `python_index` | `python_index.rs`, `onnx_runtime_wheels.rs`, `torch_wheels.rs`: a PEP 691 index, PEP 658 metadata, wheel digests. It either extracts native libraries from wheels (no Python), or builds a managed venv installed with `--no-index --require-hashes` from verified files. For a wheel taken from a GitHub release asset, the root wheel is verified by the asset's API `digest` and its metadata is read from the verified file. A direct-URL dependency is taken only from a declared `directUrlOrigins` entry, with that release's API digest. The generic venv mode uses Pumas's managed CPython and installs the fully resolved, verified set with `--no-deps`, so a direct reference never triggers a fetch or a conflicting URL. It is new work; `torch.rs` builds its venv with Torch-specific resolution (`resolve_runtime.py`) today. | ONNX Runtime wheels, NVIDIA CUDA libraries, Torch, vLLM (its CPU wheels come from GitHub release assets), SGLang, MLX |
| `oci_layer` | From #235: an image tag's config and layer by content digest, with the revision label checked | sd.cpp Linux CUDA |
| `source_build` | From #236's first draft: a declared git ref listed at its head and fetched by commit. Host tools (`release.buildTools`) are checked first, the toolchain comes from verified wheels, and a `BUILD.json` record is kept. Allowed only when upstream publishes no binary for the needed capability. | None yet. #236 now installs Strata's official release packages (`native_archive` with a feed-driven `variant_selection` hook) |
| `pumas_release` | The installer for a `github_release` source on Pumas's own repository with a `tagPrefix` (section 9): `native_archive` extraction, with each release's protocols read from its `worker.json` asset, and the release selected by protocol compatibility instead of newest tag | ONNX host program, Torch worker |

Some steps are shared options of any strategy rather than per-runtime code:
`cudaLibraries`, #235's ELF `DT_NEEDED` and symbol-version checks, host-tool
checks, and host driver checks. No strategy pins a version. Lists resolve
current releases, and verified combinations are evidence (`STRATA.json`,
`verified-runtimes.json`). The GPU driver, FFmpeg and build tools stay
host-owned. They are detected and explained, never installed.

### 8. Process and placement ownership

- **One owner.** The runtime-profile process owner keeps sole authority over
  launch, readiness, stop, PID and identity records, and listener custody.
  It also owns the kill-on-close Job (Windows), `PR_SET_PDEATHSIG` (Linux)
  and the macOS watcher. Plugins describe a launch; they never launch.
- **Instances.** An instance is `(plugin, profile, runtime version)`, so
  profiles pinned to different versions run side by side, as today. A Tier 2
  instance also records the version of the worker program it started with.
- **Addresses.** A `private_socket` worker gets a socket or pipe that Pumas
  creates for the instance. A `loopback_http` worker gets a random free
  loopback port and its per-launch key. Managed workers no longer use
  today's fixed base ports (`managed_runtime_base_port` and the manifests'
  `defaultPort`).
- **Placement and shared GPUs.** Placement is planned from the free memory
  observed at launch (`FreeMemoryObservation`), never from total memory,
  because other software may hold VRAM.
  - A runtime that reserves a fraction of total memory gets (free minus
    declared headroom) / total. Examples are vLLM's
    `--gpu-memory-utilization` and SGLang's `--mem-fraction-static`.
  - The control declares its `headroom` for each accelerator class it
    applies to, and review checks it. A class with none declared cannot
    use the control, so the fraction is never computed with zero headroom.
    A manifest takes the size from upstream's estimate-based default
    where it has one, and the headroom is never zero. vLLM's
    `CacheConfig.DEFAULT_GPU_MEMORY_UTILIZATION` is 0.92, so both its
    `gpu` and `cpu` headroom start at 8%. Since 0.34.0, vLLM defaults to
    1.0 on CUDA and ROCm with its extensible KV cache, and its docs ask
    for an explicit value when other processes share the GPU, which is
    Pumas's case. So Pumas always passes the fraction.
  - If that is below what the model needs, the launch is refused with
    `insufficient_memory` and both numbers.
  - The fit estimate in `serving/run_options.rs` is reported per plugin from
    the same controls.
  - Unified memory, non-NVIDIA accelerators (Apple Silicon for MLX, and
    ROCm later) and fit on system memory for CPU variants follow ADR 0015.
    Until then, a CPU variant's only check is its fraction from the free
    memory of the NUMA node Pumas binds it to, refused like a GPU's when it
    is too small.
- **Multi-GPU.** The process owner keeps today's shared device-visibility
  environment for every plugin (`apply_device_visibility_env`): for a
  device id it sets `CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES` and
  `ROCR_VISIBLE_DEVICES` with `CUDA_DEVICE_ORDER=PCI_BUS_ID`, so an id
  names the GPU Pumas measured, and for the `cpu` device mode it sets all
  three empty. `deviceSelection` adds to that how a device set reaches a
  runtime that needs more: another environment variable (vLLM's
  `CPU_VISIBLE_MEMORY_NODES` for NUMA nodes), or an argument.
  `tensor_parallel` and `tensor_split` are controls a plugin may declare.
  A request for an undeclared control is refused with
  `unsupported_placement`, as today.
- **Launch preparation** is a declared `worker.prepare` step, in one of two
  forms:
  - a derived per-model cache, such as Strata's prepared files in #236. It
    has a command template, a cache key from the model's package, an owned
    child process, and a disposable cache under #236's Strata state
    (`launcher-data/cache/strata/models`), pruned once its model is gone;
  - a pre-launch step that is Tier 3 code, such as Basalt's: a separate
    `--gpu-plan --gpu auto` run whose JSON gates the launch with a
    refusal, the `--engine-bin <path>` argument, and `LD_LIBRARY_PATH`
    from the user's checked `PUMAS_BASALT_CUDA_LIB_DIR`.
- **Readiness reports.** `readiness.health.report` maps health-body fields
  into the profile status, such as Basalt's `max_context` and `images`.
  `readiness.readyFile` covers runtimes that signal readiness with a file
  (Strata). `failureLog` names the log files whose last lines are quoted in
  a failed launch's reason.

**Model paths are resolved real paths.** Library volumes (ADR 0013) keep each
model directory on the primary volume and put moved weight files on other
drives, behind absolute symlinks. The owner's host mixes ext4 and NTFS
drives, and a containerized engine sees a bind-mounted library folder with
dangling links. So plugins never receive a path that depends on a symlink.

- **One resolver.** Every path a template receives comes from one backend
  resolver in `pumas-core`'s model library: `{model_path}`, `{model_dir}`,
  `{file}`, component slot files and Tier 2 model roots.
  - For each payload file, the resolver returns the file's actual location:
    the file in the model directory when it is on the primary volume, or its
    copy under `<volume>/.pumas-volume/payloads/<payload_id>/` when it is
    placed.
  - No plugin, adapter or handler joins `library_root` and a model id to
    build a path.
  - Paths are absolute and contain no symlink components. The resolver checks
    every link with ADR 0013's lexical placed-payload rule, refuses any other
    link, and never follows a link it did not classify.
  - A placed payload on an offline volume is refused before launch with
    `model_not_executable`, and the reason names the volume.
- **Directory-layout models.** A runtime that takes a model directory (vLLM,
  SGLang, Transformers) gets a directory that holds every payload file at its
  relative path.
  - That is the model directory when nothing is placed, and the payload
    directory when the payload is placed. Because ADR 0013 moves every
    payload file of a model to one volume and refuses split placements, a
    placed payload directory is complete.
  - `models.paths` says which form a plugin takes.
  - If split payloads are allowed later, the resolver must build a directory
    view without symlinks or refuse with that reason. It never falls back to
    the library path.
- **Containerized plugins.** `worker.container` covers an engine run from an
  image, such as vLLM or SGLang in Docker.
  - The container engine (Docker, Podman) is host-owned: detected and
    explained, never installed.
  - The image is named by digest, from a declared source (section 9).
  - Model files are bind-mounted read-only (`worker.container.models`:
    `{"kind": "bind_mounts", "readOnly": true, "target": "/pumas/models"}`).
    Each real directory from the resolver is mounted at
    `/pumas/models/<n>`, and template variables get the container-side
    paths, so no link inside the container dangles.
  - Only the directories of the models the launch uses are mounted, never the
    library root.
  - Some engines restrict which host paths they can mount (Docker Desktop on
    Windows and macOS). There Pumas checks each directory first, and refuses
    with the directory named and the setting to change.
  - The port is published on `127.0.0.1` only, at the random port of section
    2, and the privacy and offline variables are passed in. Container
    engines record a container's environment in their own store (Docker's
    `config.v2.json`, visible through `docker inspect`), so a containerized
    worker gets only the per-launch key, which dies with the container,
    and keyed direct access is refused for it with that reason; the
    persistent key never enters a container (open question 16). Inside the
    container, `{host}` is the container-side bind address (all interfaces
    of the container's own network namespace), so the published port
    reaches the engine; only the host side is limited to `127.0.0.1`.
  - The process owner names each container for its instance, stops it
    through the engine, and removes orphaned Pumas-labeled containers at
    startup, as it does stale instances. The kill-on-close Job and
    `PR_SET_PDEATHSIG` do not reach a container that the engine's daemon
    runs, so this cleanup is the only guarantee there.
- **Moves during serving.** Resolved paths are fixed for an instance's life.
  A runtime that reopens a moved file later would find it gone, so the volume
  move treats a served model as held. It either refuses with that reason or
  waits and says so (open question 13).
- **Symlinks are a compatibility layer only**, for outside apps that browse
  the library folder (ADR 0013's app links). No plugin may depend on them.

ADR 0013 rejected recording a location per model, because "hundreds of call
sites join `library_root` and `model_id`". This ADR needs the resolver only
at the plugin boundary. It still depends on that resolver existing, and on
moves respecting served models.

### 9. Trust model

- **Who may add a plugin.** Plugins come only from reviewed manifests in this
  repository (owner decision, 2026-12-14). The repository owner adds or
  changes one through a reviewed pull request. There is no developer mode
  that loads unreviewed manifests, and no third-party manifest index.
  - There is no `CODEOWNERS` entry for plugin paths (owner decision,
    2026-12-16). Agents keep merging green, agent-reviewed pull requests,
    plugin pull requests included. Instead, the agent review of any pull
    request that touches a manifest or a worker program explicitly checks
    its download sources, its checksums or digests, and its launch
    commands.
  - Manifests are compiled into the build from `launcher-data/plugins/`.
  - The launcher root's copy is no longer read for behavior. Today it drives
    `check_plugin_health` and `call_plugin_endpoint`, and a writable file
    that carries launch templates would be an execution path.
- **What a manifest may fetch.** A manifest may fetch only from its declared
  sources and direct-URL origins. Each download needs the publisher's
  digest:
  - a GitHub asset digest;
  - a package-index SHA-256;
  - an OCI content digest;
  - for a git source, the commit hash that git checks.

  A download without one is refused with that reason, as today. An extra
  package index (SGLang's FlashInfer wheels, for example) is declared, and
  review accepts it explicitly.
- **Transitive dependencies.** A Python runtime brings hundreds of packages.
  - Each comes from a declared index, by hash, or from a declared
    direct-URL origin with its release asset digest, through the resolution
    the installer records.
  - Review covers the declared indexes and the top-level project, not each
    transitive package.
  - The installed set and its hashes are recorded in the install receipt, so
    what was installed can always be answered later.
- **Pumas-maintained worker programs** (the ONNX host and the Torch worker)
  are built by Pumas's release workflow.
  - They are published as GitHub release assets with SHA-256 digests, an
    SBOM and third-party notices.
  - Their releases use their own tag namespace (`worker-onnx-host-v*`,
    `worker-torch-v*`). The launcher updater, which takes the newest GitHub
    release, is changed to consider only launcher tags, so it never takes a
    worker release for a launcher release.
  - A Pumas release that needs a new protocol ships after the worker release
    that provides it, and the release workflow checks this order.
  - The ONNX host is a native binary, signed and notarized on Windows and
    macOS.
  - The Torch worker is Python source, which cannot be notarized. Its archive
    is covered by the release digest and by a detached signature that Pumas
    verifies (open question 3).
  - Today the whole Torch worker (`serve.py`, `resolve_runtime.py`, the
    probe and compatibility scripts, the route modules and
    `verified-runtimes.json`) is embedded in `pumas-core` by
    `runtime_profiles/torch_sidecar.rs` (`SIDECAR_FILES`), with no feature
    gate, and written out under `launcher-data/torch-sidecar/`. Phase 4
    moves it into the Torch worker archive and removes the table, so no
    Pumas build, the library-only one included, carries the worker.
    `verified-runtimes.json`, which `pumas-app-manager` also compiles in
    (`torch_verified.rs`), becomes Torch's committed evidence record next
    to its manifest; the archive carries a copy while the worker reads it.
  - Workers are selected by the protocol versions the running Pumas
    supports.
- **What a running plugin may do.** Each runtime runs as the user, with:
  - the child-environment allowlist;
  - the declared privacy and offline variables;
  - its own scratch directory;
  - a per-launch key where supported;
  - the private transport or loopback binding of section 2.

  That keeps other programs from using a worker, but it does not confine the
  worker. This ADR makes **no isolation promise**. A runtime is trusted at
  the level of its review, like any program the user installs. Pumas-side
  path checks enforce containment of model roots and output staging, as
  today.
- **Telemetry.** Third-party telemetry is always disabled.
  - Review refuses a manifest whose runtime has telemetry with no documented
    opt-out.
  - Upstream versions are not pinned. A version newer than
    `privacy.reviewedThrough` is listed and installs exactly like any other
    version: no label, no confirmation prompt and no "not checked" message
    (owner decision, 2026-12-16). If such a version misbehaves, the owner
    finds out through normal use or a normal API error with its reason.
    Pumas applies every telemetry-off setting the manifest knows about to
    every version.
  - A scheduled CI job re-checks the documented opt-outs against each
    manifest's newest upstream release, and opens an issue when they change.
    The same job checks CPU variants' `cpuFeatures` floors (section 1).

### 10. Frontend projection

The frontend renders backend descriptors only.

- `get_runtime_providers` gains the manifest's labels, mode labels, icon
  and engine image, settings applicability, Thinking Level availability,
  request controls, serve options, variants with reasons, and tiers.
- `get_plugins` stays for compatibility as a projection of the same registry.
- These are removed from the frontend:
  - `providerLabels` and `modeLabels` (`runtimeProviderDescriptors.ts`);
  - `PROVIDER_IDS` (`useServingStatus.ts`);
  - `SHIPPED_ICONS` (`calm/engines.ts`), replaced by the manifest's
    `presentation.engineImage` (Ollama's `ollama-icon.png` and the Torch,
    llama.cpp, ONNX Runtime and Basalt SVGs, as today's map and
    `./{appId}-icon.svg` convention resolve them; trellis.cpp keeps its
    monogram). Identity `icon` keeps
    today's generic icon names (`cpu`, `circuit-board`, `box`, `flame`)
    for `get_plugins`, so neither output changes;
  - the `appId === 'torch'` branches in `InstallDialog.tsx` and the
    `'ollama'` defaults in the version hooks, replaced by descriptor
    properties;
  - the `llama_cpp_dedicated || basalt_serve` check in
    `RuntimeProfileSettingsActions.tsx`, replaced by a declared mode
    property;
  - the format extension list in `model-import/metadataUtils.ts`, replaced by
    the formats the backend reports;
  - the `.basalt` check in `ModelMetadataModalContent.tsx`.
- `panelLayout` is no longer used. Nothing renders it, and the calm shell
  lays out every engine the same way. It, `capabilities` and today's other
  `get_plugins` fields stay in `legacy` only so `get_plugins` returns them
  unchanged, and are deprecated (section 12).
- Engine-specific views (`TorchStartupTrial.tsx`, the Ollama section of
  `EnginePage.tsx`) become views keyed on declared capabilities, such as slot
  control or a native model registry.
- The legacy start and stop in `App.tsx` move to the runtime-profile
  lifecycle.

### 11. Component declarations belong to the plugin

#235 and #236 both add `components: {runtime, recipe, slots}` and register
slot vocabularies in `model_library/components.rs`. Under this ADR the
vocabulary is the manifest's `models.components`:

- slot ids, required flags, roles and launch arguments;
- whether a recipe is required, optional or absent (`RecipeRule`);
- alternatives, such as "one of `tae` or `vae`".

Some rules stay in code or with the runtime:

- A rule the data cannot express, such as #235's `ExtraRule` hook, stays code
  in the plugin's Tier 3 adapter, behind a `validate_components` function of
  `ServingAdapter`.
- The runtime's own recipe stays the authority, as #236 states. The manifest
  names the recipe, and the runtime's reading of it decides.
- Choices the runtime reports, such as #256's samplers and schedulers, come
  from the runtime (`choices.from: runtime`) and are never copied into the
  manifest.

The library record and its RPC methods do not change. A new multi-component
runtime adds no library code unless it needs a code rule.

### 12. Versioning

- **Manifest.** `manifestVersion` is an integer, and Pumas states the
  versions it reads.
  - Manifests are compiled in, so producer and consumer change together, as
    an internal coordinated contract.
  - Unknown fields are rejected. A new field arrives with the code that reads
    it and needs no version bump. A field whose meaning changes needs a new
    `manifestVersion`.
  - An unsupported version fails the registry test, and at run time it is
    refused with the supported set as the reason.
  - The version would also serve manifests distributed outside a build. The
    owner has not chosen that (section 9), and it would first need a rule
    for unknown fields.
- **Pumas provider protocol.** This is a distributed, independently deployed
  contract, because worker programs are separate downloads.
  - The handshake's `protocol` must be in the set the running Pumas supports.
  - Pumas supports the current and the previous protocol during an announced
    overlap, then drops the old one in a release that says so.
  - Capabilities stay additive. A new or changed field meaning needs a new
    protocol number.
  - An unsupported worker program is refused with both numbers. The version
    list shows only programs whose protocol Pumas supports.
- **Native passthrough** (section 3) is an additive namespace. Its routing
  and refusals are Pumas's contract. Its bodies are the engine's and carry no
  Pumas compatibility promise.
- **Public API.** The `/v1` routes, `model-operations-v1` and the runtime
  profile schema do not change shape. New plugins only add enum values,
  optional fields and descriptors, which is additive under contract v1.
- **`get_plugins` legacy fields.** Every field `get_plugins` and
  `get_plugin` return today keeps its value, and `get_plugins` keeps its
  filter and `sidebarPriority` order, with ties broken by registry order
  (section 1). Identity and `presentation` fields come from the
  manifest; the rest (`panelLayout`, `capabilities`, `connection` with
  `defaultPort`, `versionFilter`, `modelCompatibility`, `pythonConfig`,
  `api`, `githubRepo`, `installationType`) are projected from `legacy`, and
  the contract marks them deprecated. The only change to field values is
  that Ollama's and llama.cpp's `darwin-amd64` `platformAssets` entries are
  removed with Intel Macs. `call_plugin_endpoint` keeps accepting every
  endpoint name in `legacy.api`. They are removed only in a release that
  says so.
- **Provider-named JSON-RPC methods** (`ollama_*`, `torch_*`,
  `launch_ollama`, `launch_torch`, `stop_*`, `is_*_running`) stay as thin
  shims over the generic profile and model-registration methods.
  - The contract marks them deprecated and names their replacements.
  - They are removed only in a release that says so, after the overlap.
- **Torch qualification fields.** `TorchRuntimePreview.qualification` and
  `TorchInstalledRuntime.qualification` stay required and are always sent
  as `qualified`, never `unverified` (section 1), so their shape does not
  change. A new optional `evidence` field carries a version's evidence
  record. `qualified` no longer implies a verified record, so the phase 1
  release notes announce that change of meaning, say that `unverified` is
  deprecated and never sent, and point readers to `evidence`. Both
  `qualification` fields are deprecated in phase 1 and kept, always
  `qualified`, so the change stays additive. Removing them
  would be a breaking change, which needs its own announced decision.
- **Rust library API.** Native consumers (Pantograph, Eidetic) link
  `pumas-core`, where `RuntimeProviderId`, `RuntimeProviderMode` and `AppId`
  are public types, so replacing them breaks those consumers.
  - The enums are deprecated from phase 1 and removed in phase 5, in a
    release that announces it, with conversions to
    `PluginId` and `PluginModeId`.
  - The rule covers every public item in `pumas-core` that names a provider
    or encodes one provider's behavior, in any module: it is kept as a
    deprecated wrapper over the generic replacement until phase 5, and a
    CI check of the public API surface fails any phase before 5 that
    removes a public item. The lists below name the known items; an item
    they miss is covered all the same. They include `ProcessManager`'s
    provider methods (`launch_ollama`, `stop_ollama`,
    `stop_ollama_report`, `is_ollama_running`, `refresh_ollama_running`,
    `aggregate_ollama_resources`, `launch_torch`, `stop_torch`,
    `stop_torch_report`, `is_torch_running`, `refresh_torch_running`),
    replaced by the generic profile lifecycle; the `BinaryLaunchConfig`
    constructors (`ollama`, `torch`, `llama_cpp_router`,
    `llama_cpp_dedicated`, `onnx_host`, `trellis_server`), replaced by
    manifest launch templates; `basalt_inference_settings` and
    `validate_basalt_sampling_options`, replaced by pipeline settings
    (phase 2); and `RuntimeProfileConfig::default_ollama`.
  - The other public provider items `pumas-core` re-exports today are kept
    the same way, deprecated from phase 1 and removed in phase 5:
    `ProviderLaunchKind` (with `InProcessRuntime`),
    `ProviderInProcessRuntimeTarget`, `ProviderBinaryLaunchTarget`,
    `ProviderManagedLaunchTarget`, `ProviderManagedLaunchStrategy`,
    `ProviderServingAdapterKind`, `ProviderServingPlacementPolicy`,
    `ProviderUnloadBehavior`, and the `builtin()` and per-provider
    constructors of `ProviderRegistry`, `RuntimeProviderAdapters`,
    `ProviderBehavior` and `RuntimeProviderCapabilities`; the
    `RuntimeProviderAdapter` trait and the public adapter structs
    (`OllamaRuntimeProviderAdapter`, `OnnxRuntimeProviderAdapter`,
    `LlamaCppRuntimeProviderAdapter`, `TorchRuntimeProviderAdapter`,
    `TrellisCppRuntimeProviderAdapter`); and `PluginLoader` and
    `PluginConfig`, which keep their shape, `PluginConfig` filled from the
    registry and `legacy`. The constructors become projections of the
    registry `pumas-rpc` embeds. Also `plugins::InstallationType` (with
    its never-produced `InProcess`) and the public `*_distribution`
    modules (`basalt_distribution`, `llama_cpp_distribution`,
    `onnx_runtime_distribution`, `trellis_cpp_distribution`): when phase 3
    moves their logic into installer strategies, their public functions,
    types and constants stay as deprecated wrappers over those strategies.
    The same holds for the provider-named public items in
    `runtime_profiles`, every one of them, including
    `RuntimeProfileLaunchStrategy` (with
    `InProcessRuntime`), `RuntimeProfileBinaryLaunchKind`,
    `RuntimeProfileInProcessRuntimeKind`, `register_onnx_host_executable`,
    the Torch sidecar functions (`prepare_torch_sidecar`,
    `prepare_torch_sidecar_blocking`, `materialize_torch_sidecar_async`,
    `torch_sidecar_dir`, `torch_sidecar_entry`, `torch_sidecar_id`,
    `materialize_torch_sidecar`, `check_torch_runtime_compatibility`,
    `torch_api_token`), `generate_llama_cpp_router_catalog`,
    `onnx_device_mode_arg`, `parse_onnx_device_mode`,
    `LlamaCppRouterCatalog`, `LlamaCppRouterCatalogEntry`,
    `llama_cpp_model_has_projector`, and the constants
    `TORCH_API_TOKEN_HEADER`, `TORCH_OUTPUT_ROOT_ENV`, `TORCH_SIDECAR_DIR`
    and `TORCH_SIDECAR_ENTRY`. When phase 4 moves the
    ONNX host and the Torch worker out, these stay as deprecated wrappers
    (the sidecar functions materialize the downloaded worker) and
    constants with their old values.
    No phase before 5 deletes a public type, variant or function: phase 1
    removes only unused internal in-process code paths and keeps the public
    enum variants and their conversion arms, and the deprecated items go in
    phase 5.
  - The release notes announce the migration.
  - The ONNX embedding API that Eidetic uses stays in `pumas-core`, because
    it is the client side of the host protocol. Only the host program leaves
    the `pumas-rpc` binary. `OnnxHostEndpoint::parse` accepts only a
    loopback `http` URL today, which cannot address a `private_socket`
    host, so phase 4 adds a constructor for a socket or pipe address and
    keeps `parse` for loopback URLs. `OnnxSessionManager::load_on_host`
    and `OnnxEmbeddingBackend::load_leased_on_host` keep their signatures,
    and the client handles the renamed token header, so embedding callers
    keep compiling.

## vLLM platform support

vLLM is the first new plugin, and it is supported on **Linux, including
WSL2**, on GPU and on CPU: CUDA first, ROCm later, and CPU on x86_64 and
AArch64 (owner decisions, 2026-12-14). Native Windows and macOS are refused
with a reason. Pumas offers a subset of what upstream documents. The facts
below come from vLLM's `latest` installation docs, which are labelled a
developer preview ([index][vllm-install], [GPU][vllm-gpu], [CPU][vllm-cpu]).
They were read on 2026-12-14, when they described vLLM 0.33.0 as publishing
only CUDA 13.0 binaries. Asset facts come from the GitHub release API for
v0.35.0, the latest release (2026-12-08).

- **Linux** is the documented platform ("OS: Linux").
  - Python 3.11 to 3.14 is supported, on GPU and on CPU.
  - NVIDIA GPUs need compute capability 7.5 or higher. Release binaries are
    built for CUDA 13.0 from 0.20.0 and for CUDA 13.2.1 from 0.35.0 (its
    release notes; the install page still says 13.0), and 0.32.0 was the
    last release with CUDA 12.9 binaries. The PyTorch index must match
    each release's CUDA build, and a source has one index list, so this
    is expressed with one source per CUDA build: `pypi-cuda` (`cu130`)
    serves CUDA variants limited to `>=0.22.0,<0.35.0` with a
    `ceilingReason`, and the CUDA variant's pull request adds a `cu132`
    source and variants for `>=0.35.0`, and so on for later builds, and
    confirms each build's minimum driver. The `preferIndexFor` rule itself
    is unchanged.
  - AMD support needs ROCm 6.3 or later. The default pre-built ROCm index
    (`https://wheels.vllm.ai/rocm/`) targets ROCm 10.1 and glibc 2.35 or
    later, and needs Python 3.14, so the ROCm pull request takes its
    floors from the index, not from the 6.3 source-build minimum.
  - CPU on x86_64 recommends `avx512f`; `avx2` works with limited features.
    CPU on AArch64 requires NEON. Release `+cpu` wheels are GitHub release
    assets, installed with Torch from the PyTorch CPU index.
- **Windows:** "vLLM does not support Windows natively". The docs suggest
  WSL. Pumas supports vLLM under WSL2, where Pumas runs as a Linux app.
- **macOS:** CPU-only "experimental support" on Apple Silicon. The docs
  say to build from source, though recent releases also carry a macOS arm64
  `+cpu` wheel. GPU support comes from the community-maintained
  vLLM-Metal plugin.

| Variant | Qualification, source and requirements |
| --- | --- |
| `linux-x86_64-cuda` | `planned`; "CUDA support comes with a later Pumas release". It becomes `qualified` after live acceptance. A venv from source `pypi-cuda`; requires a driver that supports CUDA 13, compute capability 7.5, and the host C compiler (`gcc`, `envOverride` `CC`) that Triton's launcher build uses at launch (`triton/runtime/build.py`). Triton also finds `libcuda.so.1` through `ldconfig -p`, `LD_LIBRARY_PATH` or `TRITON_LIBCUDA_PATH`; the CUDA variant's pull request confirms that lookup natively and under WSL2 (`/usr/lib/wsl/lib`). |
| `linux-x86_64-rocm` | `planned`; "ROCm support comes later". Source `rocm`. The ROCm pull request declares a ROCm device and runtime requirement, and the host C compiler Triton's launcher build needs (`gcc`, `envOverride` `CC`, as the CUDA variants do), before the variant can be `qualified`. |
| `linux-x86_64-cpu` | `qualified` on recorded evidence: a small model served on CPU, with the host's CPU flags recorded, including a run on a host without `avx512f`, which section 1's bar requires because a test host lacking the higher ISA levels exists (the owner's machine has no `avx512f`). That may be a GitHub `ubuntu-24.04` runner whose recorded flags lack it, or the owner's machine once downloads resume. Until then the variant is `planned`; "CPU support on x86_64 comes with a later Pumas release". Source `cpu-wheel`; requires `avx2` and `f16c` (vLLM's common x86 flags add `-mf16c`; the manifest pull request confirms both from the release build), the glibc of the asset's manylinux tag (2.39 for 0.35.0), the host's `libnuma.so.1`, and the host's `lscpu`, C++ compiler and C compiler (`requires.hostTools`); preloads `libiomp5.so`. Its floor is 0.24.0, the first release with the CPU memory model Pumas relies on (section 1); upstream documents x86 AVX2 wheels from 0.17.0 and GitHub assets exist from 0.13.0. Evidence for the glibc fallback uses releases at or above that floor. |
| `linux-aarch64-cuda` | `planned`; "CUDA on AArch64 (such as GH200 and DGX Spark) comes later". Upstream publishes these wheels; no test host exists yet. Same requirements as the x86_64 CUDA variant, including the host C compiler (`gcc`, `envOverride` `CC`). |
| `linux-aarch64-cpu` | Takes effect only when Pumas ships a Linux aarch64 artifact, which it does not today (it ships Linux x86_64, Windows x86_64 and macOS arm64); whether to ship one is for the owner. The evidence job builds `pumas-rpc` headless for aarch64. `qualified` on CI evidence: a small model served on CPU on GitHub's `ubuntu-24.04-arm` runners. Source `cpu-wheel`; requires the asset's manylinux glibc, the host's `libnuma.so.1`, `lscpu` and C++ compiler, and the ISA floor the release is compiled for: at v0.35.0, `-march=armv8.2-a+dotprod+fp16` at least (`cmake/cpu_extension.cmake`), so `cpuFeatures` `dotprod` and `fp16`, mapped from the kernel's `asimddp` and `asimdhp`. An ARMv8.0 host such as a Raspberry Pi 4 does not fit. The manifest pull request takes the floor from the release build, adding `bf16` or `i8mm` if the release uses them. |
| `windows` | `out_of_scope`; "vLLM does not support Windows natively. Run Pumas under WSL2, or run vLLM in WSL2 and add it as an external profile" |
| `macos` | `out_of_scope`; "vLLM's macOS support is experimental and CPU-only. On Apple Silicon, use the MLX plugin" |

**How the variant is chosen.** The section 1 default applies: a host
with an observed NVIDIA GPU that meets a `qualified` GPU variant's driver
requirements gets it. Any other Linux host that meets a `qualified` CPU
variant's install requirements gets that. A host where no variant fits,
such as one with a glibc older than every listed release's manylinux tag
or another architecture, is refused before download with the failed
requirement. A host where only `qualified` GPU variants fit but no
device is observed gets no default; they are listed with their warnings.
A host with no fitting `qualified` variant, such as x86_64 without AVX2
while CUDA is `planned`, is refused with its variants' reasons. The install and
launch dialogs show the chosen variant and let the user pick another
variant that also fits, such as CPU on a GPU host. A `planned` variant
that fits is listed with its reason and is not chosen. Until the x86_64
CPU variant has its evidence, x86_64 hosts are refused with the planned
reasons of their variants. Once it qualifies, and until CUDA passes live
acceptance (which waits for downloads to resume), an NVIDIA host is
offered the CPU variant, with the CUDA variant listed as planned.
- The manifest pull request sets each variant to `qualified` only after its
  evidence run passes.
- GPU variants offer device modes `gpu` and `specific_device`. CPU variants
  offer `cpu` only.
- `tensor_parallel` names the `cuda` and `rocm` accelerators, so it
  applies to GPU variants only. `memory_fraction` applies to every variant.
  On CPU, vLLM reserves `--gpu-memory-utilization` times the total memory
  of the NUMA node its worker binds to (`vllm/v1/worker/cpu_worker.py`),
  0.92 by default, and aborts when that node has less free; in v0.35.0
  that abort comes at KV-cache allocation, after the model loads. So Pumas
  chooses the node itself, among nodes in its `Mems_allowed_list` that
  have at least one CPU in its affinity mask (so never a memory-only CXL
  or HBM node), taking the one with the most free memory, and refuses with
  that reason when none qualifies. A host with no NUMA sysfs (WSL1, or a
  kernel built without NUMA) is treated as one node with system-wide
  `MemTotal` and `MemAvailable` and no cgroup clamp, exactly as vLLM
  does, and `CPU_VISIBLE_MEMORY_NODES` is not set. Pumas
  also sets the worker's CPU affinity to the chosen node's CPUs before it
  starts, in every release. Before 0.26.0 vLLM reserves memory on the
  node of the first allowed CPU and only warns when that node is not
  visible; from 0.26.0 it reserves on the visible node, but
  `determine_available_memory` still checks the KV allocation against
  the first allowed CPU's node (through v0.35.0). With the affinity set,
  every release from 0.24.0 measures the chosen node. The manifest pull
  request confirms this on a multi-node host or records it as untested.
  Pumas passes the node's id through `CPU_VISIBLE_MEMORY_NODES`, vLLM's
  CPU device-control variable (`vllm/utils/cpu_resource_utils.py`), as a
  CPU-variant `deviceSelection`. vLLM's `auto` thread binding then uses
  that node's cores and keeps its reserved scheduler cores, so
  `VLLM_CPU_OMP_THREADS_BIND` stays at its default. Pumas passes the
  fraction from that node's free memory at launch, as section 8 does for
  GPUs, and never leaves vLLM's default. Unlike dedicated VRAM, that memory
  is shared with the OS, the GUI and other processes. The manifest's
  `cpu` headroom is 8% of the node's memory, what vLLM's CPU default of
  0.92 leaves free, with a 4 GiB minimum that Pumas adds because the
  memory is shared, on top of the memory those
  processes already use. ADR 0015 may revise that size through a manifest
  change. CPU tensor parallelism across NUMA nodes also belongs to ADR
  0015.
  `--kv-cache-memory-bytes` is not used. Upstream still honours the legacy
  `VLLM_CPU_KVCACHE_SPACE` (`vllm/platforms/cpu.py`), which would override
  the fraction Pumas passes; it is not on the child-environment allowlist,
  and review keeps it out of the worker's environment, as with
  `VLLM_SERVER_DEV_MODE`.

**WSL2 notes.** These are notes, not refusals.
- The GPU belongs to the Windows NVIDIA driver, which is host-owned. Pumas
  inside WSL2 reads the driver facts through the shared NVIDIA driver
  probe (section 1). It offers the Windows driver download, as on any host,
  and never installs a driver inside WSL2. llama.cpp keeps today's WSL2
  outcome, because its selection reads native device nodes rather than
  that probe (section 1): it picks the CPU build unless a render node
  exists.
- WSL2 gives Linux half of the host's memory by default, which upstream's
  GPU page notes. Pumas shows that as a note on CPU variants.
- Models on Windows drives (under `/mnt/`) load more slowly than models on
  the WSL2 file system. Whether a library volume may live on such a drvfs
  mount, which has no file system UUID, is for ADR 0013 to decide; it does
  not address it today.
- WSL1 is treated as any Linux host: not refused, with no evidence of its
  own. It has no GPU access, so only a CPU variant can be its default. WSL2 also
  has no evidence host; it is covered by the Linux evidence. Upstream
  documents neither WSL version for CPU.
- ROCm under WSL2 depends on AMD's WSL support, which goes through
  `/dev/dxg` rather than `/dev/kfd`, so the `/dev/kfd` observation does
  not apply there. The ROCm pull request, or ADR 0015, adds a WSL2 ROCm
  observation; until then the device is not observed, which is a warning
  and never a refusal.
- The containerized form of vLLM (section 8) runs with the container
  engines open question 11 admits, reachable from inside the distribution,
  including Docker Desktop's WSL integration if Docker is one, subject to
  section 8's mount checks. Pumas does not drive
  containers from native Windows.
- WSL2 distributions often have no keychain. There, as on any Linux host
  without one, section 3's no-keychain refusal of keyed direct access
  applies; it is not a WSL rule. The gateway is unaffected.

Beyond the shared prerequisites ([Appendix A](#vllm-tier-1)), the Linux
manifest needs three more things.

- **FlashInfer kernels (GPU).** The GPU page installs them with
  `vllm download-kernels`, and says to run it again after every vLLM install
  or upgrade, because FlashInfer refuses to import when the kernels do not
  match its version. Without them, vLLM downloads and compiles kernels at
  startup.
  - They are needed only by the CUDA variant, which stays `planned` until
    they are handled. A Pumas pull request before that variant is
    qualified identifies what that command fetches, adds a way to declare
    those files as a reviewed source with digests (none of today's source
    kinds fits), and adds the rule that installs them with each venv, at
    the version that matches the venv's FlashInfer.
  - The launch is offline, so a missing or mismatched kernel set is refused
    at launch. The runtime never downloads it.
- **CPU wheels.** The `cpu-wheel` source is a `github_release` source on
  `vllm-project/vllm` whose `+cpu` wheel assets the `python_index`
  installer puts into a venv.
  - The asset is verified by the `digest` the GitHub release API reports.
  - `preferIndexFor` takes the Torch family (section 1) only from the
    PyTorch CPU index, as upstream's `--torch-backend cpu` does. Other
    dependencies come from PyPI.
  - A direct-URL requirement in the wheel's metadata takes precedence over
    `preferIndexFor`, and is allowed only from a declared origin. Upstream's
    x86_64 CPU requirements name the project `triton` by a URL on the
    `triton-lang/triton-cpu` releases, so the manifest declares those
    releases as a reviewed origin. The exact URL comes from
    the wheel's metadata and the digest from that release's API, so no
    version is written. A direct URL outside a declared origin is refused
    with its reason.
  - On x86_64, upstream says to add Intel OpenMP (`libiomp5.so`, from the
    `intel-openmp` dependency in the venv) to `LD_PRELOAD`. The variant
    declares it in `preload` (section 1).
  - Upstream's docs also recommend TCMalloc in `LD_PRELOAD`, for wheel and
    source installs. The Linux release wheels bundle it under
    `vllm/libs`, and vLLM adds it to `LD_PRELOAD` itself
    (`vllm/platforms/cpu.py`), so Pumas adds nothing. The manifest pull
    request confirms this from the wheel contents.
  - vLLM's CPU extension links `libnuma` (`cmake/cpu_extension.cmake`),
    which neither the vLLM wheel nor the CPU Torch wheel bundles. Both CPU
    variants require the host's `libnuma.so.1` in `hostLibraries` (section
    1). On a Linux host without it, such as a minimal container or
    distribution image, the CPU variants do not fit and show the library
    and its package (`libnuma1` on Debian and Ubuntu, `numactl-libs` on
    Fedora) as the failed requirement; the host is refused when no other
    qualified variant fits.
    The manifest pull request confirms the list from the wheel's
    `DT_NEEDED` entries.
  - The CPU worker also runs the host's `lscpu --json
    --extended=CPU,CORE,NODE --online` at startup
    (`vllm/utils/cpu_resource_utils.py`, every release from the floor
    through 0.35.0), with no fallback when the program is missing. Both CPU
    variants declare it in `requires.hostTools` with that probe and the
    `util-linux` package, so a host without it, or with an `lscpu` too old
    for those options, is refused with that reason before download instead
    of failing at launch. The manifest pull request confirms the command
    for the release it reviews.
  - On CPU, vLLM compiles the model with Torch's `inductor` backend by
    default (`vllm/platforms/cpu.py`; only the internal `VLLM_CPU_CI_ENV`
    switches it to eager), and inductor builds its CPU kernels with the
    host's C++ compiler during warm-up. Upstream's CPU image installs
    `g++` for that reason (`docker/Dockerfile.cpu`). Both CPU variants
    declare `g++` in `requires.hostTools`, and the x86_64 one also `gcc`,
    which the Triton CPU launcher build uses (`requirements/cpu.txt`
    installs `triton` from `triton-lang/triton-cpu` releases by direct URL,
    only on x86_64, from 0.31.0). A desktop or WSL install
    without a compiler is therefore refused before download with the
    package to install. `envOverride` (`CXX`, `CC`) lets a user name
    another compiler: Pumas probes it and passes the variable to the
    worker. Neither variable is on today's child-environment allowlist, so
    `envOverride` is a phase 3 prerequisite (Appendix A). The manifest pull
    request confirms this on a host without a compiler. GitHub runners
    ship gcc, so CI evidence alone does not show it.
- **ROCm, when it comes.** Upstream installs with
  `--extra-index-url https://wheels.vllm.ai/rocm/`.
  - The variant takes `vllm` and its ROCm Torch from that index, on the
    Python version the index targets. The index also serves its own
    `triton`, ROCm SDK packages and per-GPU-architecture packages, so the
    ROCm pull request derives its `preferIndexFor` list from that index's
    projects, and may need a choice per GPU architecture.
  - The index is plain HTML with no published digests today, and section 9
    refuses a download without one. The ROCm pull request must find a
    channel that publishes digests; until then the variant stays
    `planned`.
  - The installer checks the variant tag of the installed `vllm` wheel.
    Upstream warns that other Python versions can silently fall back to the
    PyPI CUDA wheel, and this check catches that.
  - The ROCm variant gets `HIP_VISIBLE_DEVICES` and
    `ROCR_VISIBLE_DEVICES` from the shared device-visibility environment
    (section 8); its pull request confirms vLLM honours them.

SGLang comes second. Its manifest pull request designs its platform variants
the same way, from SGLang's docs at that time.

[vllm-install]: https://docs.vllm.ai/en/latest/getting_started/installation/
[vllm-gpu]: https://docs.vllm.ai/en/latest/getting_started/installation/gpu/
[vllm-cpu]: https://docs.vllm.ai/en/latest/getting_started/installation/cpu/

## MLX on Apple Silicon

MLX is a supported plugin for macOS on Apple Silicon (owner decision,
2026-12-14). It is built in phase 3 as an early proof alongside vLLM. The
two cover complementary hosts: vLLM covers Linux and MLX covers the Mac.

- **Tier 1.** The plugin is a manifest plus the generic OpenAI-compatible
  adapter over `mlx_lm.server`. It has one variant, `macos-arm64`.
- **Install.** The `mlx` and `mlx-lm` wheels come from PyPI, through the
  existing `python_index` installer, which already knows `MacosArm64`. The
  install uses the generic venv mode, a phase 3 prerequisite (section 7).
- **Format.** An MLX-quantized safetensors package becomes a runnable
  format, and only the MLX plugin serves it. Such a package has a
  `config.json` with an MLX `quantization` block, and Pumas already records
  `BackendHintLabel::Mlx` in its package facts. This adds a value to
  `ExecutableArtifactFormat` (section 6). Plain Hugging Face safetensors may
  be eligible for both MLX and Torch.
- **Qualification.** The variant is `qualified`, on CI evidence: GitHub's
  Apple Silicon runners cover install, protocol and adapter tests. Those
  virtualized runners expose no usable Apple GPU, so no request is served
  there. Qualifying without a served request is an owner decision for this
  variant (section 1). The owner has no Mac, so evidence from a real model
  on the GPU is added to the evidence record when hardware is available. No
  status label marks the difference.
- **Memory and fit.** Placement and fit on unified memory, and on other
  non-NVIDIA accelerators, belong to ADR 0015 ("Accelerators and memory
  topology"), which is being written separately. This ADR does not design
  them.
- **Later.** `mlx-vlm` for vision, `mlx-audio`, `mlx-embeddings`, and an
  optional "Convert to MLX" action through `mlx_lm.convert`.

## Migration

The per-backend detail and the mapping of today's JSON fields are in
[Appendix B](#appendix-b-per-backend-migration).

### The open pull requests

Both pull requests merge before the plugin system and migrate to it in phase
3: first #235, then #236 (owner decision, 2026-12-14). #235 stays on hold
until downloads resume, because the owner has paused bandwidth.

- **#235 (sd.cpp)** is in the 0.9.0 scope (FLUX.3 Image Klein, LTX-2.5,
  MiniMax-H3-Image). Rebuilding it on a system that does not exist yet would
  hold 0.9.0 behind this branch.
  - Its parts map directly onto this design: the `oci_layer` strategy, the
    ELF host-library check, component vocabularies and a job-API adapter.
  - `sd-server`'s `/sdcpp/v1/jobs` API, recipe catalog and progress are not
    OpenAI-shaped, so sd.cpp lands as Tier 3. Its `/v1/images/generations`
    route alone would not carry video, edits, progress or cancellation.
- **#236 (Strata)** was approved on 2026-12-12 and moved to Strata's
  official releases on 2026-12-15. It serves chat on `/v1/chat/completions`
  with `/health`. It becomes Tier 1 plus a release source whose packages the
  release's update feed chooses (a `variant_selection` hook) and a `prepare`
  step, the cheapest proof of phase 3.
- Both add `api/components.rs` and `model_library/components.rs` with the
  same record shape, so #236 reconciles one vocabulary registry. This is a
  merge conflict, not a design conflict.

### Phases

The plugin branch is the integration branch for one phase at a time. Each
phase merges to `main` when it meets its exit criteria (owner decision,
2026-12-14), so `main` never carries half a phase and stays releasable. No
phase changes the public `/v1` shape.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 0 | This ADR accepted, open questions answered | Status Accepted |
| 1. Manifest registry | Manifest schema v1 and its registry in `pumas-core`, manifests embedded by `pumas-rpc`, the registry test. `ProviderBehavior` and the `RuntimeProviderAdapter` set derived from manifests, except each existing adapter's `validate_profile` refusals (all six providers, such as Basalt's `127.0.0.1` endpoint check and the llama.cpp, ONNX Runtime, trellis.cpp, Ollama and Torch mode and endpoint refusals), which stay code keyed by manifest id, with unchanged messages, until a generic access rule covers them in phase 3. `PluginId` and `PluginModeId` with unchanged serialization, old enums kept as deprecated aliases. `storage` names copied from today's code. `check_plugin_health` and `call_plugin_endpoint` resolve through the registry, `call_plugin_endpoint` with its templates from `legacy.api`; the launcher-root JSON is no longer read for behavior. Today's `get_plugins`-only fields copied into `legacy`. No `CODEOWNERS` for plugin paths; the agent review checks download sources, digests and launch commands of every pull request that touches a manifest or worker (section 9). Unused internal `InProcessRuntime` code paths deleted; the public provider types, enum variants (with their conversion arms) and constructors kept as deprecated projections (section 12). Torch's qualification labels removed from the GUI and its install-preview sentence reworded; its two API fields always sent as `qualified`, deprecated, with a new optional `evidence` field (section 1); Intel Mac builds dropped. The frontend reads labels, modes and engine images (`presentation.engineImage`) from the backend; `PROVIDER_IDS`, `SHIPPED_ICONS` and the label tables removed. | Every field `get_runtime_providers`, `get_plugins`, `get_plugin` and the Torch preview and options RPCs return today is unchanged for the six providers (contract fixture), except that ONNX Runtime, llama.cpp and Ollama no longer list Intel Mac builds (including the `darwin-amd64` `platformAssets` entries `get_plugins` returns), `get_plugins` lists exactly the embedded plugins (no Basalt on builds without its feature, even where a `basalt.json` sits in the launcher root) and breaks `sidebarPriority` ties by registry order, `get_plugin("basalt")` reports the plugin not found on those builds, `check_plugin_health` and `call_plugin_endpoint` reach the owned worker (the default profile's instance, else the most recently started) or the default profile's saved address instead of `localhost:{defaultPort}` and otherwise report not healthy or refuse with a reason (an announced behavior change), the calm shell's engine images are unchanged except that Strata shows its own mark (one image per theme) in place of its monogram, the Torch preview and options RPCs send `qualification: "qualified"` for every offered or installed version, never `"unverified"`, and add the optional `evidence` field, and the GUI shows neither Torch label nor the "marked verified" preview sentence (section 1), with `planned` and `out_of_scope` platforms refused at managed launch as today with `planned` reasons reworded as plans, `out_of_scope` reasons kept, and the list of runtimes "qualified there" reworded as "supported there"; new descriptor fields are additive. For all six providers, the builds offered on the platforms Pumas ships, other than Intel Mac builds, and the recommended build are unchanged (round-trip fixture). Existing `runtime-profiles` files, version directories, active-version markers and routes load unchanged (round-trip fixture). The library-only build carries no manifests and is otherwise unaffected, except that, with no provider registry to name them, its inference-settings notes name runtimes by id (`llama_cpp`). |
| 2. Pipeline stages | Settings merge, Thinking mapping, reasoning field, usage, error mapping and redaction as declared stages. Basalt's code becomes manifest data; the llama.cpp and Ollama settings fix moves onto the stage. | `serving_basalt.rs` merge code deleted. Saved settings and Thinking Level apply identically on Basalt, llama.cpp and Ollama; a saved setting a plugin cannot apply is skipped and reported, never refused; `/v1` pass-through fields still forwarded (focused tests per stage, plus one live chat per provider when GPU time allows). |
| 3. Tier 1, installers and access | Prerequisites first: the model path resolver at the plugin boundary, with served models held against moves; the generic venv mode of `python_index`, on Pumas's managed CPython, which gains a linux-aarch64-gnu build; `memory_fraction` and `tensor_parallel` controls (`tensor_split` exists today); serve `options`; runtime-reported modalities; the unified secret store (its own pull request) for direct-access keys; the host facts, host-library lookup (from #235, or built here if #235 has not merged), `hostTools` probes with `envOverride` pass-through, per-NUMA-node free memory, variant fields and `github_release` wheel path the vLLM CPU variants need, the per-variant evidence harness (Appendix A); and the `variant_selection` hook that today's selection code moves into (section 1). Then the generic OpenAI-compatible adapter, over `loopback_http` or `private_socket`, with `worker.listen`. `NativeRuntime` matches and `*_distribution.rs` become strategies, `acquisitionConsumer` values unchanged. Migrate Basalt, Strata and Ollama, then llama.cpp's Tier 1 part; migrate sd.cpp to Tier 3 behind the `ServingAdapter` trait. Random ports for managed loopback workers; saved explicit ports become direct access. Provider-named RPCs become deprecated shims. Native passthrough, direct access and external profiles driven by `access`. Add the vLLM manifest (Linux GPU and CPU, including WSL2) and, as an early proof alongside it, the MLX manifest and the MLX-quantized format (Apple Silicon). Then containerized workers. | Once the prerequisites have landed, the vLLM pull request changes only its manifest, icon, runtime doc page, its evidence records and its entries in the per-variant evidence matrix. MLX passes install, protocol and adapter tests on GitHub's Apple Silicon runners, and vLLM's CPU variants serve a small model on GitHub's x86_64 and Arm Linux runners, the x86_64 run without `avx512f` recorded there or reported pending (below), with x86_64 hosts refused while the x86_64 CPU variant stays `planned`; the results are recorded as evidence. No path given to a plugin goes through a symlink (a test serves a model with a placed payload). Passthrough refuses undeclared routes with the declared list. Direct access is off for every profile without a saved explicit port, and never offered for a Pumas-maintained worker. A saved-port profile on an engine with a key channel (llama.cpp) requires the shown key, announced in the release notes, or its direct access is refused with a reason when no keychain exists. The serving dispatch `match` is gone. Live acceptance of vLLM on CUDA, in a venv and in a container, and the x86_64 CPU run on a host without `avx512f` when no GitHub runner has provided it, stay pending until downloads are allowed, and are reported as pending, not passed. |
| 4. Pumas provider protocol | Protocol 4 contract; ONNX host as `pumas-onnx-host`; Torch worker as a `worker-torch-v*` `pumas_release` artifact; worker releases on their own tag namespace, with the launcher updater limited to launcher tags; the release workflow publishes worker programs, signs and notarizes the native ones, and signs the Torch worker archive. | `--onnx-host` removed in the release that ships `pumas-onnx-host`; `inference-plugins` no longer enables `pumas-library/onnx-runtime`; the ONNX embedding client API still compiling for library consumers (`OnnxHostEndpoint` gains a socket constructor; section 12); Torch and ONNX workers listen on no TCP port (socket or pipe on all three platforms, except Torch on Windows while that risk stays open), with custody proven by peer process id; desktop packages contain no `torch-server/`; Torch protocol 3 accepted for the announced overlap; Windows, macOS and Linux smoke of each worker program. |
| 5. Provider-free shared code | Capability-named enums everywhere; remaining provider-id comparisons replaced by capability queries; trellis.cpp behind the trait; capability-keyed frontend views replace the Torch and Ollama special views. The deprecated Rust aliases, provider types and constructors, and RPC shims (section 12) removed in a release that announces it; the deprecated Torch `qualification` fields stay. | No `RuntimeProviderId` variant or plugin id is named outside manifests, `plugins/<id>/` adapters and their tests (checked by a scanning test). The frontend names no plugin. |

## Success measures

- A new backend with an OpenAI-compatible server is added by a manifest and
  its documentation, with no Rust or TypeScript change, when Pumas already
  knows its model format and placement controls. Today the cheapest
  comparable addition, Basalt, touched 82 files.
- A non-standard backend is added by a manifest plus one adapter module and
  its tests. It does not touch the serving dispatch, gateway, model
  operations, process owner, version manager or frontend. #198 and #235
  touched 56 and 63 files.
- Shared code names no plugin. Today there are 37 equality checks in 11
  files, about a dozen `match` statements, and 21 files that name llama.cpp
  alone.
- Saved settings, Thinking Level, usage and error reasons behave the same on
  every plugin that declares them. Today only Basalt applies saved settings.
- No path given to a plugin depends on a symlink, on any filesystem or in a
  container.
- The gateway is the only address that users and applications can use. No
  Pumas-maintained worker listens on a TCP port, except Torch on Windows
  while that risk stays open (Risks). Every third-party worker
  that supports a key refuses requests without Pumas's per-launch key on
  the routes the key guards, and review records the rest.
- A worker program can be fixed and shipped without a Pumas release when its
  protocol does not change.
- `main` stays releasable at every phase boundary. Existing profiles, routes,
  acquisition records and installed versions survive each phase without
  migration.

## Design admission

This is a summary of the composed-design check on the new modules, seams and
registry as a whole.

- **New permanent mechanisms:** the manifest schema and decoder, the
  registry, the `ServingAdapter` trait (a seam), the generic Tier 1 adapter,
  five installer strategies, the pipeline stages, the Pumas provider
  protocol, and the release workflow for worker programs. Each replaces code
  that exists today in several copies, and the deletion test holds:
  - removing the manifest brings back per-provider constructors and
    `NativeRuntime` matches;
  - removing the trait brings back the dispatch `match`;
  - removing the pipeline brings back per-handler settings merges.
- **Representative changes:**

  | Change | Touches |
  | --- | --- |
  | Add vLLM | One manifest |
  | Change Basalt's Thinking mapping | One table |
  | Add a protocol capability | The protocol contract, the worker program, and the gateway adapter for that capability |
  | Add an installer source kind | One strategy, plus the manifests that use it |
  | Add a modality | Still a Pumas change (ADR 0005), as intended |

- **Interleavings removed.** Provider identity no longer selects behavior in
  shared code; capabilities do. Presentation, installation, launch and request
  shaping have separate manifest sections, owned by one registry.
- **Necessary complexity that remains** is contained in the Tier 3 adapters:
  llama.cpp's router and placement, sd.cpp's jobs, trellis.cpp's progress
  and GLB checks, and the existing providers' `variant_selection`.
- **Authority scope.** One artifact carries several concerns (presentation,
  install, launch, pipeline). That is admitted because one reviewed backend
  change changes them together, and each section is validated on its own.
  The library's model records, the acquisition owner and the process owner
  keep their own authority; the manifest only references them.

## Alternatives considered

- **Keep compile-time providers and add helpers.** Rejected. The cost is
  structural: every backend edits the same closed enums, dispatch `match`es
  and frontend tables, and cross-cutting stages are re-implemented or
  forgotten. Helpers reduce lines, not the places a backend must be named.
- **Run inference inside the Pumas process.** Rejected; workers stay separate
  processes:
  - Diffusers and Transformers, which give Pumas its image, video, audio and
    long-tail model coverage, are Python libraries. Embedding an interpreter
    would tie Pumas to one interpreter and one set of packages.
  - One process can load only one version of the Torch and CUDA native
    libraries, so profiles pinned to different versions need different
    processes. ADR 0009 moved ONNX Runtime out of process for the same
    reason.
  - Crashes and OOM kills stay in the worker. A segfault in a CUDA kernel, or
    the kernel's OOM killer, ends one worker, not the gateway or the library.
  - A stuck generation can be killed. Python threads and native kernels
    cannot be stopped safely inside a shared process.
  - Ending a process reliably frees its VRAM. Unloading inside a long-lived
    process depends on every library's allocator and caches letting go.
- **Replace Python with Rust bindings (libtorch through `tch`, or
  `candle`).** Rejected as the general path:
  - `tch` still loads one libtorch version per process, so it removes Python
    but not the separate process;
  - `tch` and `candle` give tensors and a few models, not the coverage of
    Diffusers and Transformers. Each model family would need re-implementing
    in Rust, which is the per-model code that ADR 0007 and ADR 0010 rule out.

  A runtime written that way can still be a plugin: a Tier 2 worker in Rust,
  as the ONNX host is.
- **Dynamic libraries (Rust `cdylib` or C ABI plugins loaded into Pumas).**
  Rejected:
  - Rust has no stable ABI, so a C ABI means `unsafe` FFI at every call.
  - A crashing plugin takes down Pumas and every runtime.
  - ADR 0009 showed that native inference libraries do not coexist well in
    one process (ONNX Runtime keeps the first library loaded).
  - Each library would need per-platform signing.
  - The runtimes are already separate processes, and the plugin boundary
    should sit where they do.
- **WebAssembly adapters (a component-model host in Pumas).** Rejected for
  now. Adapters mostly do HTTP, streaming and process descriptions, which the
  manifest and the generic adapter express without a sandbox runtime. A WASM
  host adds a large dependency and a capability-wiring layer for code that
  only the owner writes today. Revisit if third parties are to ship adapters
  that Pumas does not review.
- **Everything over an out-of-process protocol** (every plugin ships an
  adapter process that speaks the Pumas protocol, like a language server).
  Partly adopted as Tier 2, but rejected as the only tier. It would put a
  shim process in front of servers that are already OpenAI-compatible (vLLM,
  llama-server, Basalt), adding latency, a component per backend to build
  and sign, and a second lifecycle, for no behavioral gain.
- **Read manifests from the launcher root at runtime** (today's
  `PluginLoader`). Rejected for behavior. Launch templates in a writable
  location would be an execution path without review.
- **A developer mode for unreviewed manifests, or a signed third-party
  manifest index.** Not chosen (owner decision, 2026-12-14).
- **Keep the Torch worker inside the app.** Not chosen (owner decision,
  2026-12-14). The worker gets its own release file instead.
- **A scripting or expression language in manifests.** Rejected. Conditional
  behavior belongs in a reviewed adapter. Typed substitution and presence
  checks are the limit.
- **Make every backend Tier 1 by requiring an OpenAI-compatible server.**
  Rejected. Wrapped libraries would have to duplicate the public facade
  (ADR 0002's reason), and load control, progress and the video, mesh and
  audio shapes would be lost.

## Risks

- **Private transport on Windows for the Python worker.** Rust serves HTTP
  over a named pipe without trouble. Phase 4 must show whether the Torch
  worker's ASGI server can serve over a named pipe or a Windows `AF_UNIX`
  socket. Until it does, Torch on Windows keeps `loopback_http` with its
  per-launch token. That is reported as a known exposure, not silently
  accepted.
- **Template creep.** There will be pressure to express runtime quirks in the
  manifest. The mitigation is the closed variable set and the custom-code
  bar: a quirk that needs logic goes to an adapter.
- **Generic behavior hides runtime differences** (tool-call parsers,
  reasoning parsers, partial OpenAI coverage). The mitigation is that
  capabilities and modalities come from what the running server reports.
  Unmapped errors stay `provider_failure` with the runtime's message.
- **llama.cpp regressions.** It is the most-used backend. It migrates last
  within phase 3, with its router and placement code unchanged behind the
  trait.
- **Worker-program distribution.** ONNX and Torch need a download before
  first use. The release workflow gains per-platform builds, signing,
  notarization and SBOMs. A second release stream means protocol versions
  must match. Offline first use needs the same answer runtimes already have.
- **Protocol overlap** doubles the Tier 2 test matrix for one release.
- **Unpinned upstreams can change flags or add telemetry.** Verified
  combinations stay evidence, and manifest updates re-review privacy. A
  launch that fails because a flag changed is refused with the runtime's own
  message.
- **Profiles that name a removed plugin** are listed as unavailable with the
  reason, rather than failing the whole snapshot.
- **Containerized workers.**
  - The engine's daemon, not Pumas, is the containers' parent. Named
    containers and a startup sweep replace parent-death cleanup, so a Pumas
    crash can leave a container running until the next start.
  - GPU access in containers depends on the host's container toolkit, which
    is host-owned.
  - Pulling an image through the engine would be a download outside Pumas's
    acquisition pipeline. Either the image is fetched by digest through
    `oci_layer` and loaded into the engine, or the pull must be shown to
    verify the same digest (open question 11).
- **Served models and volume moves.** Holding served models against moves
  adds a dependency from the volume move to the serving state. If ADR 0013's
  amendment chooses to wait instead of refuse, a long-running profile can
  delay a move indefinitely, so the move must report what it waits on.
- **Rust API break.** Native consumers must move off the provider enums
  between phase 1 and the phase 5 release that removes them. Pantograph and
  Eidetic need a coordinated change.

## Consequences

- Backends become data. Review moves from Rust diffs across a dozen modules
  to a manifest and, at most, one adapter.
- The `inference-plugins` feature contains only the plugin host: the
  registry, adapters, installer strategies and process owner. It contains no
  runtime and no worker program. This narrows the owner's 2026-12-01
  description, under which `torch-server/` source was plugin code in the
  build.
- The Torch worker and Pumas update independently. Several worker versions
  can sit side by side, and Torch is handled like every other plugin. The
  cost is a second release stream, protocol-version matching and signing.
- The [runtime installations and model adapters
  plan](../plans/runtime-installations-and-model-adapters/plan.md) overlaps
  this design (shared installation identity, registered adapters). It should
  be re-planned against this ADR before its R1 starts.
- ADR 0001's "Revisit When: a descriptor-driven identity source can replace
  synchronized hard-coded registries" is the trigger this ADR answers.

## Decisions recorded

The owner answered these questions from the earlier draft on 2026-12-14,
and questions 12 and 14 on 2026-12-16. Each question's former number is in
brackets.

| Question | Decision | Applies in |
| --- | --- | --- |
| Torch worker distribution [1] | As recommended, `torch-server/` gets its own release file: a `worker-torch-v*` release asset built from this repository (not a new repository), downloaded and verified like other plugins. For: the worker and Pumas update independently, several worker versions can sit side by side, and Torch is treated like every other plugin. Against: a second release stream, protocol-version matching (negotiation replaces "every runtime runs the sidecar of the running Pumas"), and signing (open question 3). | Sections 4 and 9, phase 4 |
| Who may add plugins [2] | As recommended: only reviewed manifests in this repository. There is no developer mode and no third-party manifest index. | Section 9 |
| vLLM and SGLang scope [4] | vLLM is the first new plugin and is supported on Linux, including WSL2, on GPU and CPU: CUDA first (available after live acceptance, which waits for downloads), ROCm later, CPU on x86_64 and AArch64 (x86_64 once its evidence includes a run on a host without `avx512f`; AArch64 once Pumas ships a Linux aarch64 build, open question 15). By default a host gets a qualified GPU variant when its GPU is observed and meets the driver requirements, otherwise the qualified CPU variant for its architecture when one fits; otherwise there is no default, and a host with no fitting qualified variant is refused with the variants' reasons. WSL caveats are notes, not refusals. Native Windows and macOS are refused with a reason. The `source` and `preferIndexFor` index rule stands as proposed. SGLang comes second. | [vLLM platform support](#vllm-platform-support), phase 3 |
| MLX (new) | MLX is a supported plugin for Apple Silicon: a Tier 1 manifest over `mlx_lm.server`, installed from PyPI wheels, with MLX-quantized safetensors packages as a runnable format that only MLX serves. It is built in phase 3 as an early proof alongside vLLM. CI on Apple Silicon runners qualifies install, protocol and adapter, without a served request, because those runners have no usable GPU. Real-hardware evidence is added when a Mac is available. ADR 0015 covers memory and fit. | [MLX on Apple Silicon](#mlx-on-apple-silicon), phase 3 |
| macOS hardware (new) | For every plugin, macOS means Apple Silicon only. Intel Macs are deprecated and not supported. | Section 1, variants |
| Secrets (new) | Every secret Pumas keeps, including a direct-access key, goes through the unified secret store (the OS keyring); nothing persistent is written to plain text, and with no keychain the feature is refused with that reason. Per-launch keys exist only for the worker's lifetime. | Section 3; section 1 (`auth`); section 8 (containers); open question 16 |
| Qualification labels (new) | No "not yet verified" status: plugins, backends and platforms carry no such label in the UI or the API. Qualification evidence is still recorded, as evidence. | Section 1, variants; section 12 (Torch fields); phase 1 |
| Order of #235 and #236 [5] | As recommended: #235 (sd.cpp) merges first, then #236 (Strata), and both migrate in phase 3. #235 stays on hold until downloads resume, because the owner has paused bandwidth. | [The open pull requests](#the-open-pull-requests) |
| Branch integration [6] | As recommended: the plugin branch merges to `main` at each phase exit. | [Phases](#phases) |
| Plugin review and the agents' merge grant [12] (2026-12-16) | No `CODEOWNERS` for plugin paths. Agents keep merging green, agent-reviewed pull requests, plugin pull requests included. The agent review of any pull request that touches a manifest or worker program explicitly checks its download sources, checksums or digests, and launch commands. | Section 9, phase 1 |
| Unreviewed upstream versions [14] (2026-12-16) | A newer upstream version is listed and installable exactly like any other version: no label, no confirmation prompt, no "not checked" message. If it misbehaves, the owner finds out through normal use or a normal API error with its reason. Pumas still applies every telemetry-off setting the manifest knows about to every version. | Section 9 (telemetry) |

## Open questions for the owner

The questions keep their earlier numbers, so review references stay valid.
Questions 1, 2, 4, 5, 6, 12 and 14 were answered (see above).

3. **Signing beyond digests.** The native ONNX host is signed and notarized
   as Pumas is. The Torch worker is Python source and cannot be notarized,
   so this ADR proposes a detached signature for its archive. Which scheme
   should that be (minisign or Sigstore), with the key management it brings?
   Or are release digests enough?
7. **External OpenAI-compatible servers.** Should one generic "external
   OpenAI-compatible" manifest cover LM Studio and similar servers the user
   runs, instead of one manifest per product?
8. **ONNX host versions.** One active host program for all ONNX Runtime
   versions (recommended), or a host program chosen per ORT version?
9. **Direct access.** Is the opt-in "Direct access" setting wanted in the
   first plugin release, or should native passthrough ship alone first? And
   is LAN exposure wanted at all, even behind a second opt-in and a key?
10. **Usage.** Is per-response usage projection enough, or should Pumas also
    keep per-model usage totals?
11. **Containerized engines.** Which container engines count as supported
    host software: Docker, Podman, or both? Must images come through Pumas's
    own `oci_layer` acquisition and be loaded into the engine (recommended,
    to keep one download pipeline), or may the engine pull them by digest?
13. **Moving a served model.** Should a volume move refuse while a running
    profile serves the model (recommended: refuse, naming the profile), or
    wait until the profile stops?
15. **Linux aarch64 build.** Pumas ships no Linux aarch64 artifact, so
    vLLM's AArch64 CPU variant cannot reach users yet. Should Pumas ship
    one (GH200, DGX Spark, Ampere hosts), or does the variant wait?
16. **Per-launch key files.** An engine that takes its key only from a
    file (sd-server) needs the per-launch key in a mode-0600 scratch file
    for the worker's lifetime, and a containerized worker's per-launch
    key sits in the container engine's store for the container's
    lifetime. Are these short-lived copies accepted exceptions to the
    no-plain-text secrets decision, or should such workers run
    `loopback_only` (and containers stay keyless) until a better channel
    exists?

## Appendix A: Worked manifests

These are the manifests the plugin branch would add. Upstream flags and
variable names are as documented when this ADR was written. Each manifest's
pull request verifies them against the current release and records the
result as the plugin's evidence.

### vLLM (Tier 1)

```json
{
  "manifestVersion": 1,
  "id": "vllm", "displayName": "vLLM", "icon": "gauge", "maintainer": "upstream",
  "description": "High-throughput OpenAI-compatible server for Hugging Face models",
  "license": {"spdx": "Apache-2.0", "source": "https://github.com/vllm-project/vllm"},
  "release": {
    "sources": [
      {"id": "pypi-cuda", "kind": "python_index", "installer": "python_index",
       "project": "vllm", "venv": true,
       "indexes": ["https://pypi.org/simple", "https://download.pytorch.org/whl/cu130"],
       "preferIndexFor": {"https://download.pytorch.org/whl/cu130":
                            ["torch", "torchvision", "torchaudio", "torchcodec"]}},
      {"id": "rocm", "kind": "python_index", "installer": "python_index",
       "project": "vllm", "venv": true,
       "indexes": ["https://pypi.org/simple", "https://wheels.vllm.ai/rocm/"],
       "preferIndexFor": {"https://wheels.vllm.ai/rocm/":
                            ["vllm", "torch", "torchvision", "torchaudio"]}},
      {"id": "cpu-wheel", "kind": "github_release", "installer": "python_index",
       "repo": "vllm-project/vllm", "venv": true,
       "assets": {"linux-x86_64+cpu": "vllm-*+cpu-*_x86_64.whl",
                  "linux-aarch64+cpu": "vllm-*+cpu-*_aarch64.whl"},
       "indexes": ["https://pypi.org/simple", "https://download.pytorch.org/whl/cpu"],
       "preferIndexFor": {"https://download.pytorch.org/whl/cpu":
                            ["torch", "torchvision", "torchaudio", "torchcodec"]},
       "directUrlOrigins": ["https://github.com/triton-lang/triton-cpu/releases/"]}
    ],
    "acquisitionConsumer": "runtime.vllm",
    "versionTag": "{upstream_tag}+{variant}",
    "entry": {"linux": "venv/bin/vllm"}
  },
  "variants": [
    {"id": "linux-x86_64-cuda", "os": "linux", "arch": "x86_64", "accelerator": "cuda",
     "source": "pypi-cuda", "deviceModes": ["gpu", "specific_device"],
     "requires": {"cudaDriverMajor": 13, "computeCapability": "7.5",
                  "hostTools": [{"name": "gcc", "alternatives": ["clang"], "envOverride": "CC",
                                 "packages": {"debian": "gcc", "fedora": "gcc"},
                                 "probe": ["--version"]}]},
     "compatibleVersions": ">=0.22.0,<0.35.0",
     "ceilingReason": "0.35.0 and later build for CUDA 13.2, served by a later cu132 source",
     "qualification": "planned", "reason": "CUDA support comes with a later Pumas release"},
    {"id": "linux-aarch64-cuda", "os": "linux", "arch": "aarch64", "accelerator": "cuda",
     "source": "pypi-cuda", "deviceModes": ["gpu", "specific_device"],
     "requires": {"cudaDriverMajor": 13, "computeCapability": "7.5",
                  "hostTools": [{"name": "gcc", "alternatives": ["clang"], "envOverride": "CC",
                                 "packages": {"debian": "gcc", "fedora": "gcc"},
                                 "probe": ["--version"]}]},
     "compatibleVersions": ">=0.22.0,<0.35.0",
     "ceilingReason": "0.35.0 and later build for CUDA 13.2, served by a later cu132 source",
     "qualification": "planned",
     "reason": "CUDA on AArch64 (such as GH200 and DGX Spark) comes later"},
    {"id": "linux-x86_64-rocm", "os": "linux", "arch": "x86_64", "accelerator": "rocm",
     "source": "rocm", "deviceModes": ["gpu", "specific_device"],
     "compatibleVersions": ">=0.22.0",
     "qualification": "planned", "reason": "ROCm support comes later"},
    {"id": "linux-x86_64-cpu", "os": "linux", "arch": "x86_64", "accelerator": "cpu",
     "source": "cpu-wheel", "deviceModes": ["cpu"],
     "requires": {"cpuFeatures": ["avx2", "f16c"], "hostLibraries": [
                    {"soname": "libnuma.so.1",
                     "packages": {"debian": "libnuma1", "fedora": "numactl-libs"}}],
                  "hostTools": [
                    {"name": "lscpu", "packages": {"debian": "util-linux", "fedora": "util-linux"},
                     "probe": ["--json", "--extended=CPU,CORE,NODE", "--online"]},
                    {"name": "g++", "envOverride": "CXX",
                     "packages": {"debian": "g++", "fedora": "gcc-c++"}, "probe": ["--version"]},
                    {"name": "gcc", "alternatives": ["clang"], "envOverride": "CC",
                     "packages": {"debian": "gcc", "fedora": "gcc"}, "probe": ["--version"]}]},
     "preload": ["libiomp5.so"],
     "deviceSelection": {"kind": "env", "var": "CPU_VISIBLE_MEMORY_NODES"},
     "qualification": "qualified", "evidence": "vllm-linux-x86_64-cpu",
     "compatibleVersions": ">=0.24.0"},
    {"id": "linux-aarch64-cpu", "os": "linux", "arch": "aarch64", "accelerator": "cpu",
     "source": "cpu-wheel", "deviceModes": ["cpu"],
     "requires": {"cpuFeatures": ["dotprod", "fp16"], "hostLibraries": [
                    {"soname": "libnuma.so.1",
                     "packages": {"debian": "libnuma1", "fedora": "numactl-libs"}}],
                  "hostTools": [
                    {"name": "lscpu", "packages": {"debian": "util-linux", "fedora": "util-linux"},
                     "probe": ["--json", "--extended=CPU,CORE,NODE", "--online"]},
                    {"name": "g++", "envOverride": "CXX",
                     "packages": {"debian": "g++", "fedora": "gcc-c++"}, "probe": ["--version"]}]},
     "deviceSelection": {"kind": "env", "var": "CPU_VISIBLE_MEMORY_NODES"},
     "qualification": "qualified",
     "evidence": "vllm-linux-aarch64-cpu",
     "compatibleVersions": ">=0.24.0"},
    {"id": "windows", "os": "windows", "qualification": "out_of_scope",
     "reason": "vLLM does not support Windows natively. Run Pumas under WSL2, or run vLLM in WSL2 and add it as an external profile"},
    {"id": "macos", "os": "macos", "qualification": "out_of_scope",
     "reason": "vLLM's macOS support is experimental and CPU-only. On Apple Silicon, use the MLX plugin"}
  ],
  "worker": {
    "program": "upstream",
    "modes": [{"id": "vllm_serve", "label": "Serve", "processPerModel": true,
               "launchOnServe": true}],
    "transport": "private_socket",
    "listen": {"private_socket": ["--uds", "{socket_path}"],
               "loopback_http": ["--host", "{host}", "--port", "{port}"]},
    "launch": {
      "args": ["serve", "{model_dir}", "--served-model-name", "{alias}"],
      "env": {"VLLM_HOST_IP": "127.0.0.1", "GLOO_SOCKET_IFNAME": "lo"},
      "auth": {"kind": "env", "var": "VLLM_API_KEY",
               "guards": ["/v1", "/v2", "/inference", "/cohere"],
               "unguarded": ["/invocations", "/generative_scoring", "/pooling",
                             "/classify", "/score", "/rerank", "/scale_elastic_ep",
                             "/tokenize", "/detokenize", "/health_generate"]}
    },
    "readiness": {"health": {"path": "/health", "expect": {"status": 200}},
                  "modelListed": {"path": "/v1/models", "field": "$.data[*].id"}},
    "admission": "runtime", "unload": "stop_process", "cancellation": "close_connection",
    "privacy": {"env": {"VLLM_NO_USAGE_STATS": "1", "DO_NOT_TRACK": "1",
                        "HF_HUB_DISABLE_TELEMETRY": "1"},
                "reviewedThrough": "<current release at review>", "reviewed": "2026-12-14"},
    "offline": {"env": {"HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1"}}
  },
  "access": {
    "managed": true, "modelCatalog": false, "defaultProfileFallback": false,
    "external": {"supported": true, "health": {"path": "/health"}},
    "nativeApi": {"public": true, "docs": "https://docs.vllm.ai", "directAccess": true,
                  "passthrough": [{"method": "GET", "path": "/metrics"},
                                  {"method": "POST", "path": "/tokenize"},
                                  {"method": "POST", "path": "/detokenize"}]}
  },
  "adapter": {
    "tier": "openai_compatible",
    "tasks": ["chat", "completion", "embedding", "reranking", "image_to_text"],
    "endpoints": {"chat": "/v1/chat/completions", "completion": "/v1/completions",
                  "embedding": "/v1/embeddings", "rerank": "/v1/rerank"},
    "modelIdPolicy": "library_model_id",
    "modalities": {
      "byModelType": {"llm": {"input": ["text"], "output": ["text"]},
                      "vlm": {"input": ["text", "image"], "output": ["text"]},
                      "embedding": {"input": ["text"], "output": ["embedding"]},
                      "reranker": {"input": ["text"], "output": ["score"]}}
    }
  },
  "models": {"formats": ["safetensors"], "layout": "package_directory",
             "paths": "resolved_directory_view"},
  "placement": {
    "deviceModes": ["gpu", "specific_device", "cpu"],
    "controls": {"context_size": {"args": ["--max-model-len", "{value}"]},
                 "memory_fraction": {"args": ["--gpu-memory-utilization", "{value}"],
                                     "from": "free_memory_at_launch",
                                     "headroom": {"gpu": {"fraction": 0.08},
                                                  "cpu": {"fraction": 0.08,
                                                          "bytes": 4294967296}}},
                 "tensor_parallel": {"args": ["--tensor-parallel-size", "{value}"],
                                     "accelerators": ["cuda", "rocm"]}}
  },
  "pipeline": {
    "settings": [{"key": "temperature", "target": "request", "field": "temperature"},
                 {"key": "top_p", "target": "request", "field": "top_p"},
                 {"key": "top_k", "target": "request", "field": "top_k"},
                 {"key": "max_tokens", "target": "request", "field": "max_tokens"},
                 {"key": "repeat_penalty", "target": "request", "field": "repetition_penalty"},
                 {"key": "context_length", "target": "control", "control": "context_size"}],
    "thinking": {"none": {"chat_template_kwargs": {"enable_thinking": false}},
                 "medium": {"chat_template_kwargs": {"enable_thinking": true}},
                 "explicitAliases": ["chat_template_kwargs.enable_thinking",
                                     "reasoning_effort"]},
    "reasoningField": "reasoning",
    "usage": {"source": "response_usage", "streamOption": "stream_options.include_usage"},
    "errors": [{"status": 400, "match": "maximum context length", "code": "request_limit"}]
  },
  "presentation": {"sidebarPriority": 30, "enabledByDefault": false,
                   "engineImage": "vllm-icon.svg"}
}
```

Notes:

- The thinking table is an example for template-driven models, and levels it
  does not map are not offered. The real mapping depends on the reasoning
  parser the profile enables. The manifest pull request decides it from
  observed behavior.
- `storage` is omitted, so the derived names apply (`vllm-versions`,
  `.active-version-vllm`).
- `context_size` reaches vLLM only through its placement control, and the
  launch template does not repeat the flag.
- The modality names are illustrative. The manifest uses Pumas's closed
  `Modality` values.
- The ROCm variant needs `HIP_VISIBLE_DEVICES`, which the shared
  device-visibility environment already sets (section 8). The ROCm
  source's `preferIndexFor` list is illustrative; that pull request derives
  it from the index.
- The CPU asset patterns are illustrative; the manifest pull request takes
  them from the release's asset names. The glibc requirement comes from
  the selected asset's manylinux tag. On x86_64, `preload` adds Intel
  OpenMP from the venv to `LD_PRELOAD`, as the CPU page says
  ([vLLM platform support](#vllm-platform-support)).
- The CPU variants are `qualified` here as they will be once their
  evidence runs pass (for x86_64, including the run on a host without
  `avx512f`); the manifest pull request sets that value only then.
- No `modalities.runtime` is declared: vLLM's `/v1/models` model card
  (v0.35.0) reports no modalities, so `byModelType` applies. The manifest
  pull request adds `runtime` only if a release reports them.
- No Python ceiling is written. The docs list Python 3.11 to 3.14, and the
  installer takes the range from each release's `Requires-Python` metadata.

vLLM is not manifest-only today. These Pumas changes come first, in phase 3:

- the generic venv mode of the `python_index` strategy (section 7), which
  builds every venv with Pumas's managed CPython (today's
  `ensure_managed_torch_interpreter`), never a host Python, so the Python
  headers that inductor compiles against are present;
- a managed CPython for linux-aarch64-gnu: `managed_python.rs`'s
  `NativeTarget::current()` covers only Linux x86_64, Windows x86_64 and
  macOS arm64 today, so the AArch64 CPU variant and its evidence job need
  it;
- `memory_fraction` and `tensor_parallel` in `ServingRequestControl` and
  `ModelServingConfig` (section 6);
- the generic Tier 1 adapter, able to reach a third-party engine over
  `private_socket` (the socket client and custody of section 2), and
  `worker.listen`;
- host facts from the shared NVIDIA driver probe and today's device
  probes, `cpuFeatures`, the manylinux glibc check and the WSL observation
  (section 1), with Torch's Windows check moved onto them;
- the unified secret store, owner-directed work in its own pull request,
  which keyed direct access needs (section 3);
- the host-library lookup that resolves a soname on the host before
  download (from #235, or built in phase 3 if #235 has not merged), which
  `requires.hostLibraries` needs;
- variant `deviceModes`, `preload`, `requires.hostLibraries` and
  `requires.hostTools` (with its probe run before download, and its
  `envOverride` variable probed and passed to the child), and
  control `accelerators`;
- per-class `headroom`, with its `bytes` minimum, on controls computed
  from free memory (section 8);
- `auth.guards` and `auth.unguarded`: the open routes listed in the
  direct-access status and GUI, and LAN direct access refused for a
  partial key (section 3);
- `github_release` wheels through `python_index`, with digest-verified
  assets and declared direct-URL origins (sections 7 and 9);
- per-NUMA-node free-memory observation (today's `FreeMemoryObservation`
  is system-wide), the CPU node choice among allowed nodes with CPUs, and
  `free_memory_at_launch` for `cpu` variants (section 8). It uses vLLM's
  own definitions
  (`get_memory_node_info`): available is MemFree plus Active(file),
  Inactive(file) and SReclaimable from the node's meminfo; when the cgroup
  limit is below the node total (read, as vLLM does, from the fixed
  cgroupfs root: v2 `/sys/fs/cgroup/memory.max` and `memory.current`, or
  v1 `/sys/fs/cgroup/memory/memory.limit_in_bytes` and
  `memory.usage_in_bytes`, never from the process's own cgroup in
  `/proc/self/cgroup`, and in the worker's cgroup namespace, which is
  Pumas's), total is the limit and available is `min(node available, limit -
  usage)`; and hosts without NUMA sysfs fall back to system-wide
  `MemTotal` and `MemAvailable` as one node, with no cgroup clamp (vLLM
  returns before it) and no `CPU_VISIBLE_MEMORY_NODES`. Also the worker's CPU
  affinity set to the chosen node's CPUs;
- a generic per-variant evidence harness in CI, to which a plugin adds
  matrix entries, including a headless Linux aarch64 build of `pumas-rpc`
  for the AArch64 evidence job.

After these land, a manifest pull request for an engine like vLLM changes
only data. The FlashInfer kernel source is not among them: only the CUDA
variant needs it, and it lands in its own Pumas pull request before that
variant is qualified ([vLLM platform support](#vllm-platform-support)).
The per-CUDA-build PyTorch indexes need no Pumas change: they are extra
sources and variants with version ranges, added as data by the CUDA
variant's pull request.

### SGLang (Tier 1, Linux CUDA, second plugin)

SGLang's manifest follows vLLM's shape, with the differences below. It does
not inherit vLLM's sources or variants. Its indexes are PyPI plus any
declared kernel index. Its pull request decides its variants.

| Field | SGLang |
| --- | --- |
| Identity | `sglang`, "SGLang", Apache-2.0 (`https://github.com/sgl-project/sglang`), mode `sglang_serve` |
| `release` | `python_index`, project `sglang`, venv. `acquisitionConsumer` is `runtime.sglang`, and the entry is `venv/bin/python`. If the CUDA build needs a second index for kernel wheels, that index is declared and reviewed (section 9). |
| `worker.launch.args` | `-m sglang.launch_server --model-path {model_dir} --host {host} --port {port} --served-model-name {alias}` |
| `transport` | `loopback_http` with no `listen`, unless the pull request finds a socket option in the current release (section 2), in which case it declares `listen` as vLLM's manifest does and moves the address variables out of `launch.args` |
| `auth` | `loopback_only` as a placeholder. The pull request either finds an environment or file key channel in the current release, or records the review decision to accept loopback-only exposure. |
| `privacy.env` | `DO_NOT_TRACK=1` and `HF_HUB_DISABLE_TELEMETRY=1`. `offline.env` is the same as vLLM's. |
| `nativeApi` | Docs at `https://docs.sglang.ai`. Passthrough for `GET /get_model_info` and `GET /get_server_info`. Direct access is allowed. |
| `placement.controls` | `context_size` → `--context-length`; `memory_fraction` → `--mem-fraction-static`, from free memory at launch, with a `headroom` the pull request takes from SGLang's default; `tensor_parallel` → `--tp` |
| Everything else | As for vLLM: `adapter` tasks (including `image_to_text`, which vision readiness requires for its VLMs), endpoints and modalities, readiness, `runtime` admission, `stop_process`, `close_connection`, external profiles |

### ONNX host (Tier 2, Pumas-maintained worker program)

The ONNX manifest's distinctive choices:

| Section | Value |
| --- | --- |
| Identity | `id` `onnx-runtime`, `providerId` `onnx_runtime`, "ONNX Runtime", description "Downloaded ONNX Runtime, hosted per profile, for ONNX embeddings", `icon` `cpu`, `maintainer` `pumas`, MIT (`https://github.com/microsoft/onnxruntime`), `presentation` priority 22, enabled by default, `engineImage` `onnx-runtime-icon.svg` |
| `release.sources` | `host`: `github_release` on `MrScripty/Pumas-Library`, `tagPrefix` `worker-onnx-host-v`, installer `pumas_release`, for the `pumas-onnx-host` program. `ort`: `python_index` for `onnxruntime` from `https://pypi.org/simple`, no venv. `ort-gpu`: `python_index` for `onnxruntime-gpu` from PyPI plus `https://aiinfra.pkgs.visualstudio.com/PublicPackages/_packaging/onnxruntime-cuda-12/pypi/simple` and the matching `onnxruntime-cuda-13` feed, no venv. `gh`: `github_release` on `microsoft/onnxruntime` with installer `native_archive`, a whole-listing fallback used only when the indexes cannot list, with an asset key for every platform and build today's `platform_names` covers except Intel Macs, in its order: `linux-x86_64+cpu` → `onnxruntime-linux-x64-[0-9]*`; `linux-aarch64+cpu` → `onnxruntime-linux-aarch64-*`; `linux-x86_64+cuda12` → [`onnxruntime-linux-x64-gpu_cuda12-*`, `onnxruntime-linux-x64-gpu-[0-9]*`]; `linux-x86_64+cuda13` → `onnxruntime-linux-x64-gpu_cuda13-*`; `windows-x86_64+cpu` → `onnxruntime-win-x64-[0-9]*`; `windows-aarch64+cpu` → `onnxruntime-win-arm64-*`; `windows-x86_64+cuda12` → [`onnxruntime-win-x64-gpu_cuda12-*`, `onnxruntime-win-x64-gpu-[0-9]*`]; `windows-x86_64+cuda13` → `onnxruntime-win-x64-gpu_cuda13-*`; and `macos-aarch64+cpu` → [`onnxruntime-osx-arm64-*.tgz`, `onnxruntime-osx-universal2-*.tgz`], the CPU build, which also carries the CoreML provider, so installed `+cpu` tags load unchanged. The ordered-glob form carries the CUDA 12 rename. |
| `release` | `acquisitionConsumer` `runtime.onnx-runtime`, `compatibleVersions` at ADR 0009's C API floor, `versionTag` `v{upstream_tag}+{variant}`, `cudaLibraries` from the `onnxruntime-gpu` extras |
| `variants` | `cpu` (any OS); `cuda12` and `cuda13` (`arch` `x86_64` with no `os`, so one id covers the Linux and Windows builds and installed `+cuda12` and `+cuda13` tags load unchanged on both; asset matching keeps them off macOS; accelerator `cuda`, requiring `cudaDriverMajor` 12 and 13). None names a `source`: the `variant_selection` part chooses between `ort` or `ort-gpu` and the `gh` fallback (Notes). All are `qualified`, each citing the legacy evidence record (section 1). `cpu` declares no `deviceModes`, so it keeps `auto`, `cpu` and `gpu` (CoreML on macOS; refused at launch elsewhere, as today). The real list carries every build ADR 0009 lists, with its reasons: Windows and the arm64 builds, but no Intel Mac builds (section 1). |
| `worker` | `program` `pumas`, artifact `pumas-onnx-host` from source `host`, speaking protocol 4. Mode `onnx_serve`, not process-per-model and not launched on serve (`launchOnServe` false, as today). `private_socket`. Args `--socket {socket_path} --runtime-dir {runtime_dir}`, plus `--device-mode {device_mode}` when set. Auth is env `PUMAS_PROVIDER_TOKEN`. Readiness is `/health` returning 200. `runtime` admission, `protocol_unload`, `close_connection`. Privacy env is `ORT_DISABLE_TELEMETRY=1`, with `reviewedThrough` set at review. |
| `access` | Managed only: no external profiles, no native API, no default-profile fallback; `modelCatalog` true, as today |
| `adapter` | `pumas_protocol`, `library_model_id`, tasks `embedding` and `reranking`, gateway endpoints `embedding` and `rerank` (so `/v1/models` is implied, as today's `openai_endpoints` lists), with `custom` `{"id": "onnx-runtime", "parts": ["variant_selection"]}`; requests stay on Tier 2. Modalities come from the load result, falling back to `embedding` (text to embedding) and `reranker` (text to score). |
| `models`, `placement` | `onnx`, `package_directory`; device modes `auto`, `cpu`, `gpu`; no controls |

Notes:

- ONNX Runtime keeps today's whole-listing fallback in its
  `variant_selection` part: the package indexes list every build when the
  CPU index answers, a CUDA feed that misses its deadline adds no builds,
  and GitHub lists every build only when the indexes cannot.
- Embeddings and rerank are short requests, so a disconnect simply closes the
  connection.
- On Windows the telemetry switch is an API call (ADR 0009). The host makes
  it itself, which is possible only because the program is Pumas's.
- The host may open every online volume's payload directory (ADR 0013),
  passed through `PUMAS_PROVIDER_MODEL_ROOTS`. Today's host receives one
  root per load request. Protocol 4 moves the check to the worker's start,
  against the full set.
- `pumas-rpc` loses `--onnx-host` and stops linking `ort`, so
  `inference-plugins` no longer enables `pumas-library/onnx-runtime`.
- ONNX Runtime versions stay as ADR 0009 made them. A profile's launch
  combines the installed host program with the ORT version the profile pins.

## Appendix B: Per-backend migration

| Backend | Tier | What moves into the manifest | What stays custom |
| --- | --- | --- | --- |
| Basalt | 1 + 3 | The settings and Thinking tables, with the `xhigh` alias, out of `inference_defaults.rs` and `serving_basalt.rs`. Launch, the version floor (`compatibleVersions`) and readiness, including the `/health` report of `max_context` and `images`. The `reasoning_content` and vision special cases go into `pipeline` and modalities. The `serving_basalt.rs` merge code is deleted. The `basalt` feature selects whether `basalt.json` is embedded. | `prepare_launch`: the `--gpu-plan --gpu auto` pre-run that gates launch, `--engine-bin <path>`, and `LD_LIBRARY_PATH` from the checked `PUMAS_BASALT_CUDA_LIB_DIR` |
| Ollama | 1 + 3 | Chat on Tier 1. Launch, health (`/api/version`), the `keep_alive` unload (`worker.unloadRequest`), its native API as passthrough routes, and external profiles. A managed Ollama moves to a random port, and the persisted `11434` profile is honored as direct access. `ollama.json`'s `api` templates stay in `legacy.api` for `call_plugin_endpoint`. | Model registration (`/api/create`, `importCommand`), the `keep_alive` load (`ollama_client.rs` today) and the Ollama-name alias policy |
| llama.cpp | 1 + 3 | Dedicated-mode launch, chat, completions, embeddings, rerank, `systemone`, and modalities from `/v1/models` | Router mode and presets (`serving_llama_cpp_router.rs`), the MoE and layer placement planner (`llama_cpp_placement.rs`), the audio paths (`/props`, `/tts`), the per-model serving-mode arguments (`prepare_launch`), `mmproj` pairing, and `variant_selection` (build order and stable-release build pointers) |
| ONNX Runtime | 2 | The host becomes `pumas-onnx-host`, speaking protocol 4. The installer becomes per-source strategies: `python_index` for wheels, and `native_archive` for GitHub releases, used only when the indexes cannot list. The embedding client API stays in `pumas-core`. | `variant_selection` (build order and the whole-listing fallback from the indexes to GitHub); otherwise nothing in shared code, and the host program is Pumas's |
| Torch | 2 | The worker becomes a `worker-torch-v*` `pumas_release` artifact. Torch protocol 3 becomes Pumas provider protocol 4, over a private socket instead of a hash-derived TCP port (Windows variants keep `loopback_http` through their `transport` override while the named-pipe risk is open). `torch_works_for` and the `served.provider == Torch` checks become capability queries. The `torch_*` RPCs become shims. | Modality-set resolution (`resolve_runtime.py`), shipped in the worker archive and run by the Torch install strategy, and the host checks in `torch_alternatives.rs`, which become its `variant_selection` hook in phase 3 |
| trellis.cpp | 3 | Launch, variants, the driver check, readiness (log line, health and weight files), and `restart_process` cancellation | The log-line progress parser, the GLB check (`model_operations/mesh/`), and `variant_selection` (ROCm on AMD, Vulkan otherwise, CUDA 13 or 12 by compute capability) |
| sd.cpp (#235) | 3 | The `oci_layer` source, the ELF host-library check, variants and component slots | The job API (`/sdcpp/v1/jobs`), the recipe catalog, progress, and the `ExtraRule` component hook |
| Strata (#236) | 1 | Launch, readiness (`/health` reporting a loaded model and `/props?model=` answering), the official release source, the `prepare` step (`strata scan`, then Control's `setup.py --setup --no-start`, as ADR 0012 explains), and Strata's private state (`STRATA_SETTINGS_FILE`, `STRATA_PROFILE_DIR`, `STRATA_NO_ACQUIRE`) in the manifest env | `variant_selection` from the release's update feed, and the engine packages installed by Control's `components install-file` |

**The `launcher-data/plugins` files.** Each existing JSON file becomes that
plugin's full manifest in place. Its behavior sections come from the
`ProviderBehavior` constructors. Today's fields are kept or renamed one to
one:

| Today | Becomes |
| --- | --- |
| `githubRepo`, `versionFilter` | `release.sources` and `variants` |
| `connection` | `worker.readiness`. Managed workers no longer use `defaultPort`; it stays in `legacy.connection`, deprecated, for `get_plugins`. A port the user saved on a profile is kept as direct access. |
| `modelCompatibility.supportedFormats` | `models.formats` |
| `pythonConfig` | Torch's `pumasProgram` and venv options |
| `api.*` | Ollama's `worker.unloadRequest` and `presentation.stats` for serving; the whole map stays in `legacy.api` for `call_plugin_endpoint` |
| `sidebarPriority`, `enabledByDefault` | `presentation` |
| `panelLayout`, `capabilities` | `legacy`, deprecated: nothing renders them, but `get_plugins` keeps returning them (sections 10 and 12) |
| `installationType` | The sources' `installer` strategies and `worker.program`, and `legacy.installationType` for `get_plugins`. The unused `in-process` value is never produced; `InstallationType::InProcess` stays deprecated and is removed in phase 5 with the other deprecated items (section 12). |

Every row except identity and `presentation` is also copied verbatim into
`legacy`, so `get_plugins` and `call_plugin_endpoint` see today's values
(section 12), apart from the Intel Mac `platformAssets` entries.

`torch.json` already names `MrScripty/Pumas-Library` as its repository. It
becomes the Torch runtime's `python_index` source plus the worker's
`github_release` source (`tagPrefix` `worker-torch-v`, installer
`pumas_release`). `sd-cpp.json` and `strata.json` arrive with #235 and
#236 and are migrated the same way. The README is rewritten to describe the
manifest, the tiers and the review rule, replacing "a manifest alone cannot
establish support".
