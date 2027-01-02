# ADR 0011: stable-diffusion.cpp runtime and multi-component models

Status: Proposed (2026-12-02). The owner approved stable-diffusion.cpp "if it
is implemented as a plugin the same way Basalt and llama.cpp are".

Builds on [ADR 0005](0005-modality-primitives.md) (modality primitives),
[ADR 0007](0007-model-declarations.md) (models declare how to use them) and
[ADR 0010](0010-video-and-3d-modalities.md) (video primitive, artifacts,
long-running generation).

Affected boundaries: the `sd-cpp` app and its installer
(`pumas-core/src/sd_cpp_distribution.rs`,
`pumas-app-manager/src/version_manager/installer/sd_cpp.rs`), the `sd_cpp`
provider and `sd_serve` mode (`providers/mod.rs`, `runtime_profiles`), model
metadata (`components`, `model_library/components.rs`, shared with Strata's
slots of [ADR 0012](0012-strata-runtime.md); the sd-cpp slot table is
`sd_cpp_distribution::COMPONENT_SLOTS`) and its RPC methods
(`set_model_components`, `get_model_components`, `clear_model_components`,
and `get_model_parts`, which says what could fill each slot),
the serving adapter (`pumas-rpc/src/handlers/serving_sd_cpp.rs`,
`sd_cpp_runtime.rs`), and the typed model operations
(`handlers/model_operations/sd_cpp.rs`,
[model operations contract](../contracts/model-operations-v1.md)).

## Context

Current image and video models that fit one 24 GB GPU are distributed as
GGUF quantizations split across several files: FLUX.3 Image Klein needs its
diffusion transformer, the Qwen3-VL 4B text encoder and the FLUX.2 VAE; LTX-2.5
needs its 22B transformer, an LTX-specific Gemma 4 12B encoder with its
projection, a video VAE and an audio VAE. diffusers cannot load these GGUFs
(ADR 0010). stable-diffusion.cpp (`leejet/stable-diffusion.cpp`, MIT) loads
them, publishes prebuilt releases, and its server declares, per model family,
which component slots a model has and what it can do (its built-in
"recipes").

## Decision

### Runtime

- **A managed download, never bundled.** `sd-cpp` is a version-managed app.
  Every release is listed as one entry per build, `<tag>+<build>`, none
  pinned; the build that fits the host is listed first.
  - Linux: `vulkan`, `rocm` and `cpu` from the release zips, and `cuda` (see
    below).
  - Windows: `cuda12` (its zip plus upstream's separate CUDA runtime zip,
    downloaded and verified as one set), `vulkan`, `rocm`, `cpu`.
  - macOS (Apple silicon): `metal`. Other platforms are refused with the
    reason.
- **Linux CUDA comes from upstream's container image.** Upstream publishes no
  Linux CUDA zip, and its Linux zips are built on Ubuntu 26.04 and need GNU C
  library 2.43, which older distributions (Ubuntu 24.04, Mint 22) lack. Its
  CUDA image `ghcr.io/leejet/stable-diffusion.cpp:master-cuda` is built on
  Ubuntu 24.04 with CUDA 12.6 and labels the commit it was built from
  (`org.opencontainers.image.revision`). Pumas lists it as the `+cuda` build of
  the newest release, checks at install that the image still carries that
  release's commit (upstream rebuilds it for its newest commit only), and
  downloads only the layer its build history names as the copy of
  `/sd.cpp/bin` (the server and its own libraries), a content-addressed blob
  whose SHA-256 is its digest. The CUDA runtime is the install's own (owner
  decision, 2026-12-03): NVIDIA's CUDA runtime, cuBLAS (with cuBLASLt) and
  NCCL wheels, in the CUDA major version the image configuration declares
  (`CUDA_VERSION`) and at least the versions it was built against
  (`NV_CUDA_CUDART_VERSION`, `NV_LIBCUBLAS_VERSION`, `NCCL_VERSION`; for the
  current image 12.6.77, 12.6.4.1 and 2.23.4). The newest such release of each
  is resolved from PyPI with no pin and installed into the version's
  `cuda/lib`, as ONNX Runtime's CUDA builds get theirs. The server runs with
  that directory first on its library path, then the host's `LD_LIBRARY_PATH`
  (on NixOS and in some containers the driver's `libcuda.so.1` is reachable
  only through it); the image's 1.4 GB CUDA layer is
  not downloaded.
- **Host requirements are checked, not assumed.** After extraction the
  installer follows every `DT_NEEDED` library from the version's executables,
  libraries and backends through the version and its `cuda/lib`. Each must be
  there or be a host-owned library: the C runtime and loader (libc, libm,
  libpthread, libdl, librt, ld-linux), the C++ runtime (libstdc++, libgcc_s),
  OpenMP (libgomp) and the GPU driver's library (libcuda for CUDA, libvulkan
  for Vulkan). Anything else is refused by name, so the host's CUDA
  libraries are never loaded. ROCm builds expect the host's ROCm
  installation, so their other libraries must merely exist on the host. The
  host's copy of each host library, found as the loader finds it, must define
  every symbol version the build needs (`GLIBC_*`, `GLIBCXX_*`, `CXXABI_*`);
  otherwise the install is refused with both versions. The NVIDIA
  driver stays host-owned: a CUDA build is refused on a driver older than its
  bundled CUDA runtime, with NVIDIA's download link (the trellis.cpp check).

### Component declarations

- **A model declares which file fills each slot.** The record is
  `components: {runtime: "sd-cpp", recipe, slots: [{slot, model_id?, file}]}`
  in the model's metadata. A slot's file is in the model's own package, or in
  another library model's package (`model_id`), so a shared component such as
  the FLUX.2 VAE is stored once. Slot ids are the runtime's own vocabulary.
  Pumas holds no rule about which files a model needs.
- **The runtime's recipe is the authority on slots.** When a model is
  served, Pumas reads the recipe catalog of the running `sd-server` and refuses
  the model, with the reason, when the declaration fills a slot the recipe
  does not have, leaves a required slot empty, or fills none of an
  alternative group (`required_any`, such as VAE or TAE).
- **The same catalog says what a model needs before it is served.**
  `get_model_parts` reads it from the installed version, started without a
  model on the CPU, and compares each slot with the headers of the library's
  files (`model_library/parts.rs`). A file is proposed only when it is the
  one file whose header names what the slot asks for; a file that matches by
  shape alone, or that says nothing, is offered as unconfirmed with the
  reason. There is no table of model names, and nothing is recorded until a
  person saves it.
- **Every file is resolved at every launch** and must stay inside its package
  after symlinks are resolved, or be the payload the library placed on one of
  its volumes that is online ([ADR 0013](0013-library-volumes.md)); a missing
  package or file, or a volume that is away, is named in the refusal.

### Serving and operations

- **One process per model**, like trellis.cpp: `sd-server` with the declared
  component files, a per-launch key (`--api-key-file`, so other local users
  cannot drive it), its catalog, output and script directories in the
  profile's own scratch, and the media view off.
- **Weights are placed from the GPU memory free at launch** on the GPU a
  CUDA build computes on: CUDA's first device among those the profile's
  device visibility leaves it, read per device, when that device can be told
  (one visible GPU, or `CUDA_DEVICE_ORDER=PCI_BUS_ID`). When the weights and an activation headroom fit, they stay
  resident; otherwise `--offload-to-cpu` keeps them in host memory and loads
  each component while it runs (so the text encoder is never resident beside
  the transformer), and `--max-vram` bounds the runtime to what is free,
  leaving other processes' memory alone. Without a reading (a GPU whose free
  memory Pumas cannot read yet, unified memory, a CPU build) Pumas adds
  nothing and the runtime places the weights; the launch log records why.
- **Capabilities follow the runtime's declaration.** `image_generation` and
  `video_generation` are offered as the loaded model's modes allow. Image
  input follows the recipe's features: reference images (`ref_images`) make
  an image generation an edit, and a start frame (`init_image`) makes video
  generation image-to-video. A model that offers image-to-image and masks
  (the recipe's `img2img` and `mask_image`, the loaded model's `init_image`
  and `mask_image`) takes a [mask](../contracts/model-operations-v1.md#masks)
  beside the image: the image is then the generation's source, and also a
  reference where the model takes them. Such a model takes image input even
  without reference images, so inpainting recipes work. A video carries sound when the declaration fills
  the audio VAE slot, and its descriptor then lists `audio` among its outputs.
  Sizes, frame alignment and defaults come from the recipe.
- **A masked edit keeps the original pixels outside the mask.** The owner
  decided this on 2026-12-26 ("image edits keep the original pixels outside the
  masked area"). It replaces this ADR's earlier choice to leave the area as the
  runtime returned it, a few levels off, because pasting would show a seam at
  the mask's edge. Pumas now puts the source's pixels back after the engine
  returns, in one step that every engine shares (Torch's too), and the answer
  says what was done ([contract](../contracts/model-operations-v1.md#masks)).
  The seam is dealt with inside the marked area, over its first three pixels,
  so what is kept stays exact. On real edits a cut without that fade showed a
  line, a fade of 8 pixels or more let the old picture show through, and
  spreading the colour difference into the marked area discoloured the edit.
  A model that paints a plain area in another colour still shows the mask's
  shape; no fade that keeps the edit whole hides that.
  There is no option for the engine's untouched picture: a black pixel means
  "keep", no known caller wants it changed, and an option can be added later
  without breaking anyone.
- **Generations are runtime jobs.** Pumas submits a job to the native API,
  streams its progress (stage, step, total), cancels it through the job API
  when the caller leaves, and publishes videos (WebM, written by the runtime
  with its audio track) into the artifact store.

## Alternatives considered

- **Per-model code that knows FLUX.3 or LTX file names.** Rejected: owner rule;
  the runtime already declares slots.
- **Building stable-diffusion.cpp from source on Linux.** Rejected: runtimes are
  upstream's binaries.
- **One model per component file.** Rejected: a VAE or text encoder alone is
  not runnable, and the library would show unusable models.

## Consequences

- A model a runtime recipe covers works once its declaration is recorded; no
  Pumas change is needed per family.
- On a Linux host older than upstream's build distribution, only the CUDA
  image build runs.
- macOS and Windows builds are implemented from upstream's published asset
  names but have no live GPU evidence yet.
