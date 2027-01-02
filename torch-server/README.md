# Torch Inference Sidecar

The Torch sidecar is a provider process managed by Pumas, not a public
endpoint. External clients must use the Pumas `/v1` gateway
([public image contract](../docs/contracts/image-generation.md)); the
sidecar's own routes are private and defined by the
[Torch provider protocol](../docs/contracts/torch-provider-protocol.md).
Pumas installs Torch into a managed Python environment from official pinned
wheels; no Pumas-hosted runtime bundle is published (see
[Install and Run](#install-and-run)). Accepting a runtime for a platform
requires a resolved production dependency set and real ASGI, model-loader,
generation, device, responsiveness, and shutdown evidence.

## HTTP Surface

- `GET /v1/models`: OpenAI-shaped model-list response
- `POST /v1/chat/completions`: a text chat, whole or streamed
- `POST /v1/completions`: the continuation of one text, whole or streamed
- `POST /api/images/generate`: private single-PNG generation through the
  generic Diffusers image adapter (`model_type` `diffusers-image`): any
  package whose `model_index.json` declares a text-to-image pipeline, or an
  image-to-image one diffusers maps to text-to-image, with quantization read
  from each component's config; a package of single-file transformers that
  declare themselves (SVDQuant through the Nunchaku extra) loads over the base
  pipeline package its record declares
  ([provider protocol](../docs/contracts/torch-provider-protocol.md))
- `POST /api/videos/generate`: private video generation through the generic
  Diffusers video adapter (`model_type` `diffusers-video`), streamed as NDJSON
  progress plus one terminal line; the host `ffmpeg` encodes the clip into a
  staging directory under `PUMAS_TORCH_OUTPUT_ROOT`
  ([provider protocol](../docs/contracts/torch-provider-protocol.md))
- `/api/*`: Pumas load, unload, status, and device controls
- `/health`: process health with the provider protocol version and capabilities

Protocol 3 image generation is connection-bounded and duration-unbounded after
admission. Elapsed time and response silence do not fail valid work. Disconnect
requests cancellation, while the sidecar keeps worker and device custody until
cleanup actually finishes; a lost response remains uncertain and is never
automatically replayed. See the shared
[generation lifetime](../docs/contracts/generation-lifetime.md).

Image admission happens under the device lease, before any denoising. Each
adapter declares the largest output its recipe supports (`max_pixels`) and its
peak device memory per output pixel. A request above the adapter's limit is
refused with `400 dimensions_exceed_limit` (its detail carries
`max_pixels`); a request whose pixels exceed free
GPU memory (`torch.cuda.mem_get_info`) divided by that per-pixel estimate is
refused with `507 out_of_memory`. Both reasons name the limit and the value.

### Text generation

`text_generation.py` runs a loaded text model; `openai_api.py` owns the lease,
the worker thread and the wire format. What a model can do is read from the
model when it loads, never from a list of names, and the slot reports it as
`text_generation`:

- `chat`: whether the tokenizer has a chat template. Chats are rendered with
  that template. A model without one takes completions only.
- `template_variables`: what the template reads beyond the messages, such as
  `enable_thinking`, `reasoning_effort` or `tools`.
- `context_length`: `max_position_embeddings` or the equivalent config field.

A model whose first step needs code the runtime lacks is refused when it loads.
FP8 checkpoints are: Transformers runs them with compiled kernels from the
Hugging Face Hub, which Pumas keeps runtimes from fetching.

Both routes take these fields; `null` is the same as leaving one out:

- `model`, `max_tokens` (chat also `max_completion_tokens`), `stop` (one text or
  a list; a special token such as `<|im_end|>` stands alone), `stream` and
  `stream_options.include_usage`;
- `temperature`, `top_p`, `top_k`, `min_p`, `repetition_penalty`,
  `presence_penalty`, `frequency_penalty` and `seed`. An omitted one takes the
  model's generation config, then OpenAI's default. `temperature` 0 always
  takes the most likely token, and so does a model whose generation config turns
  sampling off, until the request sets a sampling field;
- chat: `messages` with the roles `system`, `user` and `assistant`, whose
  content is a text or a list of text parts; `reasoning_effort` and
  `chat_template_kwargs`, when the chat template reads what they set.
  `reasoning_effort` sets `enable_thinking` and `reasoning_effort`, whichever
  the template reads;
- completions: one `prompt`, as text.

Every other field is refused with its name and the reason, `tools`,
`response_format` and `logprobs` among them. The exceptions are values that ask
for nothing, such as `n` 1 or an empty `tools`, and OpenAI's fields that do not
change an answer, such as `user`.

The prompt and the answer must fit the model's context. Without `max_tokens` the
answer may use the rest of it. A request that does not fit is refused with
`400 context_length_exceeded` naming the lengths; input is never truncated.

A streamed answer is server-sent events in OpenAI's shape. It begins with the
first text, so a request that is refused or fails before then has its own HTTP
status. The last event of the answer carries `finish_reason` and `usage`, or with
`stream_options.include_usage` one more event carries the usage; then comes
`[DONE]`. A failure on the way ends the stream with an `error` event and no
`[DONE]`.

Generation runs on a worker thread under the slot's device lease, the same lease
image generation and loading use, so `/health` and the control routes keep
answering. A text request whose device is busy waits for its turn; other work is
refused with `409 runtime_busy`. When the caller leaves, a waiting request is
dropped and a running one stops at the next token (`499 cancelled`); the lease is
released only after the worker returns. Running out of GPU memory empties the
allocator cache and is refused with `507 out_of_memory`.

`usage` counts the token ids the model worked on: `prompt_tokens` is the
tokenized prompt with what the tokenizer or the chat template adds, and
`completion_tokens` every generated token, the end-of-sequence token included.
`finish_reason` is `length` when the token limit ended the answer, also where the
model's config forces an end token there, and `stop` when the model or a stop
sequence did.

Refusals from the text, image and control routes carry
`detail: {"code": ..., "message": ...}`; the `/v1` routes add the same as
OpenAI's `error`. The codes are stable; the messages are
written for the caller. Library error text, which can carry resolved paths,
is written to the runtime log, and the response says only that loading or
generation failed. Control codes: `slot_limit_reached`, `slot_limit_conflict`,
`slot_loading`, `runtime_busy`, `slot_not_found`,
`model_rejected` (a sidecar refusal with its reason), `model_unloadable` (a
library refusal), `out_of_memory`, `cancelled` and `internal_error`.

`/api/load` accepts `model_type` only from the implemented set
(`text-generation`, `dllm`, `sherry`, `speech-recognition`, `speech-synthesis`,
`speech`, `diffusers-image`, `diffusers-video`, `text-embedding`,
`text-rerank`); omitting it detects a text type from `config.json`.
`pipeline_path` (the base pipeline of a single-file transformer package) is
accepted only with `diffusers-image`. `model_path` and `pipeline_path` are
resolved (symlinks followed) and must sit inside a root listed in
`PUMAS_TORCH_MODEL_ROOTS`. Before a Diffusers package is loaded, every
`(library, class)` pair in its `model_index.json` must name a class the
installed `diffusers` or `transformers` exports, because Diffusers imports and
instantiates whatever the index names (`diffusers_package.py`).

`ModelManager` owns loaded model slots and eviction. `DeviceManager` owns
device discovery and selection. Loader modules own framework-specific loading;
route handlers must not duplicate those policies.

## Install and Run

Use the Python version pinned at the repository root. From the repository root:

```bash
python3 -m venv torch-server/.venv
torch-server/.venv/bin/pip install -r torch-server/requirements.txt
torch-server/.venv/bin/pip install --require-hashes -r torch-server/requirements-dev.lock
torch-server/.venv/bin/python torch-server/serve.py --host 127.0.0.1 --port 8400 --max-models 4
```

These commands are for direct development only. `requirements.txt` is an
unpinned list of the runtime packages (Torch and its serving stack) and is never
shipped. `requirements-dev.lock` is the hash-locked set CI installs for lint and
unit tests; the unit suite needs only that lock. Managed installs use no fixed
package lock: each resolves current package versions when it is installed and
records the exact versions and hashes it received. Pumas does not choose those
versions for the user, so it does not own their advisories.
`runtime/verified-runtimes.json` records combinations Pumas has verified, with
the package versions present at the time. It is evidence, never an install
constraint: the install dialog offers each record as a shortcut, and an
installed runtime shows a record as its evidence only when its packages still
carry the recorded versions. There is no record at present: those of Torch
2.9.1 were outdated and were withdrawn. A Torch release does not
declare one Python version for every install: its official wheels declare
compatible Python ABI and platform tags. For an upstream release, Pumas
provisions the newest stable native CPython candidate from its pinned provider
catalog, checks the exact official Torch wheel and complete dependency set, then
uses an older candidate only when the newer one is proven incompatible. Pumas
does not require Python on the host or a Python choice from the user. CPython
3.10 is the sidecar's minimum; there is no configured upper minor-version cap.
Provider, network, or incomplete-scan failures remain inconclusive and do not
silently select an older interpreter. The manager records the selected
distribution source, full version, target, provider pin, executable
fingerprint, exact wheel URLs, hashes, and package versions with the installed
runtime. Installation uses official binary wheels only and never falls back to
a source build.

Native install from scratch, restart, repair and serving of a small text
embedder through the sidecar are accepted on Linux x86_64, Windows x64 and
macOS arm64 (CPU), and on Linux x86_64 with CUDA; the
[cross-platform runtime plan](../docs/plans/torch-cross-platform-runtime-management/plan.md)
links the runs and their limits (no packaged-desktop install, MPS execution
or image-adapter claim). A CUDA build needs a host NVIDIA driver that
supports its CUDA version: without one, the selection is refused with the
reason and NVIDIA's download page before anything downloads. Pumas never
installs, updates or tracks the driver.
The sidecar is embedded in the Pumas app,
so no Pumas-hosted Torch release bundle is required (see
[Sidecar and runtime layout](#sidecar-and-runtime-layout)). Adapter dependencies are
outside the core automatic install; an unavailable adapter affects its feature,
not the installation of Torch itself.

Managed installation downloads official binary wheels only after the user
selects a supported upstream release. Model weights remain library-owned.
Existing installed `0.1.x` entries remain available.

Version rules:

- Release discovery lists stable `vMAJOR.MINOR.PATCH` tags from
  `pytorch/pytorch`; prereleases and nightlies are excluded. A failed page, or
  running past 20 pages or 120 seconds, is an error, never a partial list.
  Installed versions stay inspectable offline.
- Installing a version does not activate it. Selecting, setting the default,
  starting and stopping are separate explicit operations.
- A runtime profile may pin an installed Torch version; otherwise it uses the
  active one. Profiles pinned to different versions run side by side, each in
  its own sidecar process. A running instance keeps its version until it is
  restarted, and a version cannot be removed while an instance uses it.
- Nunchaku is installed from its project's `1.2.0+torch2.9` wheel, which is
  built only for Torch 2.9.1, CUDA 13.0, CPython 3.12 and Linux x86_64, so the
  `nunchaku` adapter installs only there. Runtimes installed by the former
  fixed `v2.9.1` preset keep working and show the Nunchaku record as evidence
  when their recorded packages match it.
- XPU builds are not offered, and Torch is never built from source.

Not yet supported: native NVFP4 encoder serving, LLaDA, image adapters outside
Linux, and upgrading in place between two upstream Torch tags.

## Sidecar and runtime layout

An installed runtime (`torch-versions/<tag>/`) supplies only the interpreter
environment (`venv/`), its packages and their records (`runtime.json`,
`resolution.json`, the hash lock and pip reports, `probe-results.json`). The
sidecar code always comes from the running Pumas:

- Every file of this directory that the sidecar needs (the `*.py` modules,
  `loaders/`, `resolve_runtime.py`, `probe_runtime.py`, `runtime_compat.py`)
  and the project `LICENSE` are compiled into `pumas-rpc`
  (`rust/crates/pumas-core/src/runtime_profiles/torch_sidecar.rs`). Desktop,
  no-inference and headless distributions therefore all carry it without a
  separate resource, and a source checkout runs whatever this directory
  held when the backend was built.
- Before an install or launch, Pumas writes those files once to
  `launcher-data/torch-sidecar/<pumas version>-<content digest>/`. The
  directory is published whole, never edited in place, compared with the
  embedded bytes before each use (a changed, missing or extra file replaces it)
  and directories of earlier builds are pruned. Upgrading Pumas therefore
  changes the sidecar for every installed runtime with no reinstall.
- Every Torch process runs `<runtime>/venv/.../python -B <sidecar>/serve.py`
  with the runtime directory as its working directory. Install-time checks run
  the resolver and `probe_runtime.py --runtime <runtime>` from the same
  directory. No process writes bytecode or state next to the shared scripts,
  so several Torch instances, of the same or different runtime versions, can
  run from it at once. PID records stay where they were (the profile's
  `runtime.pid`, or `torch.pid` in the runtime for the legacy Linux launch), and
  process identity is the interpreter's executable, so it does not depend on
  the script path.
- Before every launch Pumas runs `runtime_compat.py` under the runtime's
  interpreter (isolated, standard library only). It lists every package the
  sidecar imports at startup with the oldest release its code works with
  (floors, never pins). A runtime missing one, carrying an older release, or
  using an interpreter older than 3.10 is refused with each reason; remove and
  reinstall that version, or install another, to resolve current packages.

Runtimes installed before this layout still hold their own copy of the sidecar
files. Pumas no longer runs those copies; they are left in place, so an older
Pumas can still use the runtime, and are removed with the runtime.

## Network Safety

When Pumas launches the sidecar it sets, through the environment and never
argv:

- `PUMAS_TORCH_API_TOKEN`: a random token generated once per Pumas backend
  process and never persisted. All routes except `/health` then require it
  through `X-Pumas-Torch-Token` or a bearer authorization header; a request
  without it is refused with `401 unauthorized`. Pumas sends it only to a
  sidecar it launched and still owns, never to another server (such as one
  named by a caller's `connection_url`); its Torch clients never follow
  redirects and bypass proxies for loopback servers.
  The managed token replaces any `PUMAS_TORCH_API_TOKEN` in the user's own
  environment.
- `PUMAS_TORCH_MODEL_ROOTS`: the library's model root plus the directory of
  every external-reference model the library knows about at launch. Model and
  component paths outside them are refused. The set is read at launch: a model
  imported by external reference while Torch runs is refused, with that
  reason, until the Torch profile is restarted.
- `PUMAS_TORCH_PARENT_PID`: the launching process. A watchdog thread polls its
  identity (pid plus start time) once a second; when the launcher is gone the
  server stops itself, then exits forcibly if in-flight workers have not
  finished within 10 seconds. Polling is used instead of `PR_SET_PDEATHSIG`,
  which fires when the spawning thread exits rather than the process.

A direct development run without these variables has no token, no root
confinement and no watchdog, and stays on loopback. Binding to a non-loopback
address requires both:

```bash
PUMAS_TORCH_ALLOW_LAN=1
PUMAS_TORCH_API_TOKEN=<secret>
```

Do not expose a local model server to an untrusted network merely because it
has a token; also apply host firewall and network controls.

## Verification

```bash
python3 -m ruff check torch-server
python3 -m ruff format --check torch-server
python3 -m unittest discover -s torch-server/tests
```

The unit suite can install local fakes for missing Torch/runtime dependencies.
Those tests prove focused request and control logic only. They do not prove
ASGI middleware, production dependency resolution, device discovery, model
loading, inference, control responsiveness during inference, disconnect or
cancellation behavior, or bounded shutdown. Live image evidence for the
generic adapter is recorded in
`docs/plans/torch-cross-platform-runtime-management/` (XP-24).

The managed runtime lock is the production dependency candidate; the root
`requirements.txt` remains a direct-development input. Keep qualification,
vulnerability and license evidence attached to the exact managed lock. See [Releasing](../RELEASING.md), [Security](../docs/SECURITY.md), and
the [open standards follow-ups](../docs/plans/standards-follow-ups-2026-12/issues.md).

Native compatibility checks (using a qualified managed Python environment):

```bash
torch-versions/torch-runtime-0.1.2/venv/bin/python -I -m unittest discover -s torch-server/tests_native
```

`nunchaku_compat.py` holds isolated bridges between Nunchaku classes and the
installed Diffusers, keyed on the class a checkpoint declares and imported only
for it. The one bridge binds Diffusers' Z-Image forward options by name, which
Nunchaku 1.2.1 still passes positionally; it is removed once Nunchaku passes
them by name. Native dependency imports alone do not establish this
compatibility; the Nunchaku live check is pending (XP-24).

## Model-supplied Python code

Text loaders (standard Hugging Face, Sherry, and DLLM) explicitly pass
`trust_remote_code=False` and `local_files_only=True` to both tokenizer and
model loading, and `use_safetensors=True` to model loading. A text model
without `.safetensors` weights is refused with that reason instead of loading
a pickle checkpoint. Downloading,
importing, or selecting a model does not authorize executing Python supplied by
that model repository. [Transformers documents custom-model loading as a separate
trust decision](https://huggingface.co/docs/transformers/custom_models).

Models supported by the installed framework implementations remain eligible.
Models that require repository-supplied code now fail through the normal model
load error path; the server does not retry with elevated trust or prompt in the
background. This includes custom-code-only Sherry or DLLM models. There is no
global environment, command-line, or request toggle to bypass this boundary.

Supporting such models later requires a reviewed approval contract bound to an
immutable code revision/content identity, its provenance and execution scope,
with invalidation when the code changes. That contract is not implemented yet.
This restriction is not a general sandbox for model files, framework dependencies,
or native extensions; existing artifact validation and runtime isolation still
matter.
