# ADR 0012: Strata as a managed source build, with loop adapters as components

Status: Proposed (2026-12-03). The owner chose the runtime: "If strata official
has a plugin for the loop then use that, if it doesnt then use the fork."
Official Strata (`Niko1221/Strata`, releases to v0.2.24) cannot run loop
adapters; the support is only in the fork `alesha-pro/Strata`, branch
`feat/looped-qwen4exp` (MIT), which publishes no binaries.

Builds on [ADR 0007](0007-model-declarations.md) (models declare how to use
them) and [ADR 0011](0011-stable-diffusion-cpp-runtime.md) (component
declarations).

Affected boundaries: the `strata` app and its installer
(`pumas-core/src/strata_distribution.rs`,
`pumas-app-manager/src/version_manager/installer/strata.rs`), the version
listing (`network/github.rs`), the `strata` provider and `strata_serve` mode
(`providers/mod.rs`, `runtime_profiles`), the component vocabularies
(`model_library/components.rs`), serving validation and run options
(`serving/mod.rs`, `serving/run_options.rs`), the serve request
(`ModelServingConfig.loop_passes`), the model catalog's `adapter` flag
(`pumas-rpc/src/contract.rs`) and the serving adapter
(`pumas-rpc/src/handlers/serving_strata.rs`).

## Context

Looped Qwen3.8-Flash-Next is a recurrent-depth adapter: a 268 MB FP32 overlay
(`ckpt_final.safetensors`, with `ckpt_final.json` beside it) for the frozen
Qwen3.8-Flash-Next (125B-A6B MoE plus a 51.2B n-gram table). It runs the core
layers 16-31 two or more times. Strata runs the model on one consumer GPU by
keeping the busiest experts in VRAM, the rest in RAM, and reading what does not
fit from the model files on the SSD. The fork adds `--loop-adapter FILE
--loop-passes N` (2-8) to its engine; without the option the engine runs the
base model.

Strata serves through its own API server (`terminal/serve/server.py`,
OpenAI-compatible, `/health`, a ready file, `--offline`), which starts the
engine from a run configuration. Before a GGUF can be served, Strata prepares a
"pack" from it (`tools/iq_pack.py`): the float tensors, an index and the
tokenizer. The experts stay in the GGUF. The pack is derived from the model
files and changes nothing in them.

The fork's engine was built unmodified at `aebf1cfa` on this project's
reference machine (RTX 5090 Laptop GPU, compute capability 12.0, driver
595.84): CMake configure 4 s, compile 5 min 50 s with 8 jobs, peak memory of
one compile job 2.1 GiB, a 55 MB binary that needs `libcudart.so.13`,
`libcublas.so.13` and `libcublasLt.so.13`. The host's CUDA toolkit (12.0)
could not target compute capability 12.0; NVIDIA's CUDA 13 wheels could.

## Decision

### A managed source build is a runtime source kind

Runtimes are managed downloads, never bundled and never pinned. Until now
every source delivered upstream's binaries: publisher-verified release
archives (llama.cpp, trellis.cpp, Basalt), package-index wheels (ONNX
Runtime, Torch and NVIDIA's CUDA libraries, ADR 0009) and container image
layers (stable-diffusion.cpp, ADR 0011). This ADR adds a fourth kind, the
**managed source build of a declared git ref**, and states when it applies:

- **Only when upstream publishes no binary for the needed capability.** Here
  the owner chose the fork for loop adapters, and the fork has no releases.
  A runtime with usable binaries keeps using them; ADR 0011's rejection of a
  stable-diffusion.cpp source build stands.
- **The source is a declared repository and ref**, listed at its current head
  (no pin) and fetched at the exact listed commit, content-addressed.
- **Every download goes through the verified, resumable acquisition** where
  the publisher states a digest (the toolkit wheels). The source itself is
  checked by git against its commit hash.
- **Host-owned build tools are checked before any download**, and a missing
  or old tool is refused with its name, like the GPU driver. Pumas installs no
  compiler, CMake or system Python.
- **The build is recorded** (`BUILD.json`): source, commit, every downloaded
  input and digest, tool versions and build options. A verified combination
  is evidence, not a pin.
- **The installed version contains only what runs**: build trees and
  toolchains are removed, and nothing built is published or redistributed by
  Pumas, so no notices are added.

### The runtime is built on the user's machine from a declared ref

- **The declared source is `alesha-pro/Strata` at `feat/looped-qwen4exp`.**
  The versions list shows the ref's current head, never a pinned commit, as
  `feat-looped-qwen4exp-<12 hex>+cuda13`. The full commit is kept with the
  listing, so an install builds exactly the commit that was listed.
- **Host tools are checked before anything is downloaded.** git, CMake 3.24 or
  newer, a C++20 compiler (GCC 11 or Clang 14 or newer) and Python 3.10 or
  newer with venv. A missing or old tool refuses the install, naming it and
  the package that provides it. These are host-owned, like the GPU driver.
- **The CUDA toolkit is a verified download set.** NVIDIA's wheels on PyPI
  (`nvidia-cuda-nvcc`, `-nvvm`, `-cuda-crt`, `-cuda-runtime`, `-cublas`,
  `-cuda-cccl`), each with the SHA-256 its index publishes, downloaded and
  resumed like every runtime download. The compiler wheels are the newest
  CUDA 13 release all three have; the runtime is the newest of the compiler's
  minor release; cuBLAS and CCCL are the newest CUDA 13 releases. This follows
  the existing rule that CUDA libraries belong to the runtime install.
- **The source is fetched with git** at the listed commit (`fetch --depth 1`),
  which checks every object against the commit's hash; the checked-out HEAD
  must be that commit. GitHub's source archives have no published digest or
  length and cannot be resumed, so they are not used.
- **The engine is compiled for this host's GPUs** (`<arch>-real` for each
  distinct compute capability, so nothing is compiled at run time), with
  compile jobs bounded by the memory available when the build starts. It loads
  its CUDA libraries from `cuda/lib` beside it (`$ORIGIN`).
- **The installed version keeps** the engine, Strata's `terminal/` (server and
  pack tool), a Python environment with the fork's own requirements (binary
  wheels only), the three CUDA libraries, and `BUILD.json`: the commit, every
  toolkit wheel and digest, the host tool versions, the CMake options, the
  compile jobs and the build time. The toolkit and build tree are removed.
- **CUDA 13 hosts only for now.** A host whose GPUs or driver cannot run CUDA
  13, or that is not Linux x86-64, sees the listing's reason before installing.

### Models declare their files; the adapter is a component

- **Strata registers a component vocabulary** (ADR 0011): `native`
  (required, the model's first GGUF shard), `ple` (the shard with the n-gram
  table, when the engine cannot find it beside the first) and `loop_adapter`
  (role *adapter*). A declaration has no recipe. A slot may name a file in
  another library model's package, so the adapter is stored once as its own
  library model and named by the base model's declaration.
- **The declaration is the authority on what an adapter is.** The adapter's
  own package does not say it (no PEFT files, no `lora` in its names, and its
  card relates it to its base as a fine-tune), so Pumas files it as an
  ordinary model. A package that a declaration uses in an adapter slot is an
  adapter of the declaring models: the catalog marks it `adapter`, the run
  options offer it on no provider, and serving it alone is refused with
  `model_not_executable`, naming the models to serve instead.
- **Looping is chosen per serve.** `ModelServingConfig.loop_passes` (optional,
  additive) runs the declared adapter with that many passes; absent or `1`
  serves the base model from the same declaration. The engine fixes the passes
  at launch, so changing them relaunches the model. A count above 8, a count
  for a model without a declared adapter, or a count on another provider is
  refused with the reason.

### Serving

- **One server and engine per model**, launched by the version's Python with
  `--offline` (the server fetches no image URLs and starts no tool processes),
  listening on loopback. Its state directories are the profile's own, and
  tuning saved by another Strata install is ignored (`STRATA_NO_PRESET`).
  Keep-awake stays off; the server's "telemetry" is a local `/metrics`
  sampler and sends nothing.
- **The pack is prepared at the first launch** of a model with the installed
  version's pack tool, in the launcher's cache
  (`launcher-data/cache/strata-packs`), keyed by the native file's identity
  and the runtime version. It is disposable and rebuilt when missing.
- **Memory follows the engine's own policy.** `--expert-cache auto` and
  `--prefill auto`, and no RAM option: the engine keeps every expert in RAM
  when they fit, and otherwise a RAM copy of the most used ones sized from the
  memory available at its start, reading the rest from the model files. Pumas sets no context unless the request names one; the served
  model reports the engine's context.
- **Readiness** is the owned process listening and `/health` reporting this
  model loaded. Loading a 94 GB model streams it from disk, so readiness is
  waited for while the owned process runs, with no fixed deadline; a process
  that stops ends the wait with the reason and its logs.
- **The MTP draft layer is not used.** Strata's own launcher downloads it
  (about 6 GB) at first start; Pumas lets no runtime download, and a declared
  MTP component needs a format decision first.

## Alternatives considered

- **Official Strata releases.** They have no loop support. They can become a
  second source of the same provider once upstream merges loop adapters
  (Strata PR #7673), for plain serving.
- **Pumas builds and publishes the fork's binaries.** Pumas would redistribute
  a runtime (bundling, notices, a CUDA toolchain in CI). Rejected: runtimes are
  managed downloads, never bundled.
- **The host's CUDA toolkit.** It is often absent or too old (12.0 on the
  reference machine cannot target compute capability 12.0). Rejected as the
  source; the wheels make the build reproducible from recorded inputs.
- **The fork's vLLM plugin.** It needs FP8 on H100/H200-class GPUs.
- **Classify the adapter from its own files** (its `loop_config` sidecar). It
  would add per-format detection for one adapter format; the base model's
  declaration already says what the package is.

## Consequences

- Installing Strata costs a build on the user's machine: about 545 MB of
  toolkit wheels (cuBLAS is 423 MB of it, and is needed at run time anyway),
  about 50 MB of source, the server's Python packages, minutes of compilation,
  and about 2-3 GiB of memory per compile job.
- The listed version moves with the ref's head; a verified combination of
  commit, toolkit and model is evidence in `BUILD.json`, not a pin.
- Hosts without the build tools are told which tools to install.
