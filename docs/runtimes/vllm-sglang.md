# Managed vLLM and SGLang

Pumas installs [vLLM](https://github.com/vllm-project/vllm) and
[SGLang](https://github.com/sgl-project/sglang) from their official releases
and serves one server per model. Both are Tier 1 plugins
([ADR 0014](../adr/0014-inference-backend-plugin-system.md), section 4): each upstream server
already speaks the OpenAI API, so Pumas adds no adapter code for either. The
manifests are [`vllm.json`](../../launcher-data/plugins/vllm.json) and
[`sglang.json`](../../launcher-data/plugins/sglang.json).

## One mechanism, two manifests

Everything that runs a Tier 1 server is shared, and neither plugin is named in
it.

- **Install.** The managed Python environment code that installs Torch
  ([`installer/torch.rs`](../../rust/crates/pumas-app-manager/src/version_manager/installer/torch.rs))
  now serves all three. The staging, cancellation, crash recovery and
  publication skeleton is shared. Torch's behaviour, messages and tests are
  unchanged. A Tier 1 server stages its environment in
  [`installer/python_server.rs`](../../rust/crates/pumas-app-manager/src/version_manager/installer/python_server.rs).
- **Launch.** The manifest's `worker.launch` names the Python module, its
  arguments, the telemetry-off environment, the readiness paths and the GPU
  memory fraction argument. Pumas renders them in
  [`providers/openai_server.rs`](../../rust/crates/pumas-core/src/providers/openai_server.rs).
- **Readiness and serving.** A model is ready when its server answers
  `/health` and its `/v1/models` lists the model's library id
  ([`serving_openai_server.rs`](../../rust/crates/pumas-rpc/src/handlers/serving_openai_server.rs)).
  Pumas waits as long as the owned process runs, with no fixed deadline.
  Launching, the launch refusals, the readiness wait, stopping a server that
  never became ready and recording the served model are the serve flow
  Strata and Basalt use too
  ([`serving_owned_server.rs`](../../rust/crates/pumas-rpc/src/handlers/serving_owned_server.rs)). Chat
  and completions pass through the gateway to the server's own endpoints.
- **Profiles and placement.** One refusal set checks every Tier 1 profile
  (managed, in a declared mode, on a declared device mode). GPU, CPU and
  device selection use `placement.deviceModes`. The CPU build hides every GPU
  with the shared `CPU_HIDDEN_DEVICE_VARIABLES`.

Each manifest holds only what differs between the two: the module, flags,
builds, sources, environment and device modes.

## Torch without pins

Pumas writes no version of Torch or of anything else for either server. Each
installed version is its own virtual environment. Pumas asks pip to resolve
only the chosen release (`vllm==0.x.y`, `sglang==0.x.y`), and the release's
own metadata decides which Torch, CUDA libraries and kernels come with it.
That resolution is checked and written as a hash lock: binary wheels only,
each with a SHA-256, each from an origin the manifest declares (same host,
inside the origin's path). Pumas downloads the locked wheels through the same
shared, resumable download that Torch's wheels use: a lost connection resumes
from the bytes it has, and each wheel is verified against its SHA-256. The
environment is then installed from those files alone (`--no-deps --no-index
--require-hashes`), and pip's install report must match the lock. Torch's
installs check theirs with the same check. A newer
release brings the Torch that release needs, in its own environment.
Installing it changes neither the Torch plugin nor any other installed
version.

## Builds, platforms and placements

| Plugin | Build | Device modes | Source |
| --- | --- | --- | --- |
| vLLM | `cuda` | GPU, specific device | `vllm` on PyPI |
| vLLM | `cpu` (x86-64) | CPU | the release's `vllm-*+cpu-*_x86_64.whl`, with the PyTorch CPU index |
| SGLang | `cuda` | GPU, specific device | `sglang` on PyPI (prerelease dependencies allowed, as upstream installs it) |

The versions list shows each release once per build, for example
`v0.35.0 (cuda)` and `v0.35.0 (cpu)`. A release without a CPU wheel for this
machine says so. A CPU build's wheel is verified against GitHub's published
SHA-256 before pip may use it. It is downloaded first, through the same
shared, resumable download, and pip resolves from that copy, so it is fetched
once. The CPU build preloads the `libiomp5.so` that
its environment installs, as upstream requires.

- **vLLM** runs on Linux, including WSL2, which is never refused. Upstream
  builds macOS only from source, CPU only, so Pumas does not offer it there.
  Windows is not offered either.
- **SGLang** runs on Linux with an NVIDIA GPU, as upstream supports it. Its
  CPU backend is built from source or shipped in Docker, so Pumas does not
  offer it.

The GPU driver belongs to the operating system. Pumas does not install it.

The GPU memory fraction is computed from the GPU's free memory at launch,
less the manifest's headroom: a share of the GPU or a fixed size, whichever
is larger. A GPU with no room is refused with its reading. vLLM's CPU build
sizes its own memory.

## Telemetry

Every owned runtime already starts with Hugging Face telemetry and Hub access
off (`HF_HUB_DISABLE_TELEMETRY`, `HF_HUB_OFFLINE`, `DO_NOT_TRACK`).
vLLM's manifest adds `VLLM_NO_USAGE_STATS=1` and `VLLM_DO_NOT_TRACK=1`.
Both add `TRANSFORMERS_OFFLINE=1`. SGLang has no usage reporting to turn
off.

## What a served model reports

`/v1/models` names the engine (`vLLM` or `SGLang`) and its installed version,
for example `v0.35.0+cuda`. It also names the device of the build serving the
model (`cuda` or `cpu`).

## Known limits

- SGLang compiles some CUDA kernels when a model first runs, so it needs the
  CUDA toolkit's compiler (`nvcc`) on the host. The manifest declares it
  (`hostPrograms`), and Pumas looks for it where SGLang's libraries do, in
  the environment the server runs with: in `$CUDA_HOME/bin`, or
  `$CUDA_PATH/bin`, when that is set, and otherwise on `PATH` and in
  `/usr/local/cuda/bin`. An install without it is refused before anything is
  downloaded, and so is a launch, with the reason naming `nvcc` and the CUDA
  toolkit. Pumas does not install the toolkit; like the driver, it is the
  host's.
- Saved generation settings are not sent to either server. Pumas applies
  saved settings to GGUF models (llama.cpp, Ollama), Basalt packs, and the
  image and video pipelines Torch serves. The
  Transformers models these servers load have no settings surface for any
  runtime yet: their saved settings are stored for other apps, as for every
  runtime that serves them.
- A dependency that pip reports without a SHA-256, such as a direct-URL
  wheel, refuses the install and names the artifact.
