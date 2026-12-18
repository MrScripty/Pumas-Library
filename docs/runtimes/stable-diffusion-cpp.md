# Managed stable-diffusion.cpp

Pumas downloads [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp)
releases and serves one `sd-server` process per image or video model. The
runtime is a managed download that is never bundled. The decisions are in
[ADR 0011](../adr/0011-stable-diffusion-cpp-runtime.md).

## Builds

The versions list shows every release once per build, the build that fits
this GPU first:

| Platform | Builds |
| --- | --- |
| Linux x64 | `cuda` (upstream's container image server layer plus NVIDIA's CUDA 12 wheels, newest release only), `vulkan`, `rocm`, `cpu` |
| Windows x64 | `cuda12` (with upstream's CUDA runtime archive), `vulkan`, `rocm`, `cpu` |
| macOS arm64 | `metal` |

Upstream builds its Linux zips on Ubuntu 26.04, so they need that release's C
and C++ runtime versions. After extraction Pumas checks every library the
build loads: it must ship in the version or be a host-owned system library,
and the host's copy must define the symbol versions the build needs. An
older host is refused with the library and both versions; on an NVIDIA host,
install the `cuda` build there. The NVIDIA driver is the operating system's:
a CUDA build is refused on a driver older than its CUDA runtime, with
NVIDIA's download link.

## Declare the components

stable-diffusion.cpp loads a model from several files. Record which file
fills each slot of the runtime's recipe for that model:

```json
{"jsonrpc": "2.0", "id": 1, "method": "set_model_components", "params": {
  "model_id": "diffusion/flux3/unsloth--flux-3-image-klein-gguf__...",
  "components": {"runtime": "sd-cpp", "recipe": "flux3-klein", "slots": [
    {"slot": "diffusion_model", "file": "flux-3-image-klein-Q8_0.gguf"},
    {"slot": "llm", "model_id": "vlm/qwen3vl/qwen--qwen3-vl-4b-instruct-gguf__...", "file": "Qwen3VL-4B-Instruct-Q8_0.gguf"},
    {"slot": "vae", "model_id": "diffusion/flux2/comfy-org--flux2-dev__files_7432f8b613b4", "file": "split_files/vae/flux2-vae.safetensors"}
  ]}}}
```

A slot without `model_id` names a file in the model's own package. Recipe ids
and slots are the runtime's (`GET /sdcpp/v1/recipes` of a running server, or
upstream's [model guides](https://github.com/leejet/stable-diffusion.cpp/tree/master/docs/models)).
Serving refuses a declaration the recipe does not accept and names the slot.

### Example: MiniMax-H3-Image

Upstream's `minimax-h3-image` recipe takes a diffusion model, a text encoder
(`llm`), the MiniMax-H3-Image VAE, and optionally a separate vision tower
(`llm_vision`) and text connector (`embeddings_connectors`). A Q8 set of
about 28 GB, downloaded through Pumas:

| Slot | Library model (repository) | File |
| --- | --- | --- |
| `diffusion_model` | `unsloth/MiniMax-H3-Image-GGUF` | `minimax_h3_image_pruned-Q8_0.gguf` (22.0 GB) |
| `llm` | `PrunaAI/P-Image-OSS-Comfy` (formerly `P-H3-Image-Comfy`) | `text_encoders/p-h3-image_text_encoder_int8_convrot.safetensors` (5.1 GB) |
| `vae` | `Comfy-Org/MiniMax-H3-Image` | `vae/minimax_h3_image_vae_fp16.safetensors` (1.2 GB) |

The P-H3 encoder is Qwen3-VL-4B with its vision tower (`model.visual.*`) and
the P-H3 text connector (`text_connector.*`) in one file, so it serves both
text-to-image and reference-image editing without the two optional slots.
With a plain Qwen3-VL-4B encoder instead, fill `embeddings_connectors` with
the separate text connector and, for editing, `llm_vision` with the vision
tower. The recipe fixes a six-step sigma schedule; a `sampling_method` such as
`lcm` keeps it, while a `scheduler` or another step count replaces it.

## Samplers and schedulers

`image_generation` and `video_generation` take `steps`, `guidance`,
`sampling_method` and `scheduler`. The allowed sampler and scheduler names
are the installed build's own (its `/sdcpp/v1/capabilities`), reported in the
capability descriptor and offered in the **Try it** panel; others are
refused with the list.

## Serve and generate

1. Open **stable-diffusion.cpp** in the sidebar, install a build and activate
   it.
2. In **Runtime Profiles**, add a managed `sd_serve` profile.
3. Choose the profile's placement options (below), then serve the model with
   that profile.
4. Use the model's **Try it** panel or `POST /v1/model-operations` with
   `image_generation` (a reference image makes it an edit) or
   `video_generation` (a start image makes it image-to-video). A request
   option left out takes the model's saved inference setting (seed, inference
   steps, guidance scale, frame rate), then the runtime's default.

## Placement options

The plugin manifest ([`sd-cpp.json`](../../launcher-data/plugins/sd-cpp.json),
`placement.presetOptions`) declares the launch options a managed profile may
set. The desktop renders them from `get_runtime_providers`
(`preset_options`); a profile stores the chosen values in `options`, and each
launch appends the arguments the manifest gives them. Saving a profile with
an undeclared option or value is refused with the accepted ones.

| Option | Values | Arguments |
| --- | --- | --- |
| `weight_placement` | `auto` (default), `gpu`, `offload` | none, none, `--offload-to-cpu` |
| `cpu_components` | `none` (default), `text_encoder`, `vae`, `text_encoder_and_vae` | none, `--backend te=cpu`, `--backend vae=cpu`, `--backend te=cpu,vae=cpu` |
| `attention` | `auto` (default), `flash`, `off` | none, `--attn-type flash`, `--attn-type off` |
| `vae_tiling` | on or off | `--vae-tiling` |
| `mmap` | on or off | `--mmap` |

With `weight_placement` `auto`, Pumas places the weights from the memory free
at launch on the GPU the runtime uses: resident when they fit, otherwise kept
in host memory and loaded one component at a time (`--offload-to-cpu`) within
the free memory (`--max-vram`). When Pumas cannot read that GPU's free memory,
the runtime places the weights itself. Any other value replaces that choice.

```json
{"jsonrpc": "2.0", "id": 2, "method": "upsert_runtime_profile", "params": {"profile": {
  "profile_id": "sd-flux3", "provider": "sd_cpp", "provider_mode": "sd_serve",
  "management_mode": "managed", "name": "FLUX.3 text encoder on CPU",
  "device": {"mode": "gpu"},
  "options": {"cpu_components": "text_encoder", "attention": "flash", "mmap": true}
}}}
```

## Live proof

FLUX.3 Image Klein Q8_0 with the Qwen3-VL-4B-Instruct Q8_0 text encoder and
the FLUX.2 VAE, on an RTX 5090 Laptop GPU (24 GB, shared) with build
`master-1257-9496c7b+cuda`, three 1024x1024 images at the recipe's defaults
(16 steps). The record is
[`evidence/sd-cpp-linux-x86_64.json`](../../launcher-data/plugins/evidence/sd-cpp-linux-x86_64.json).

| Placement | Options | Peak VRAM | Peak RSS | Seconds per image |
| --- | --- | --- | --- | --- |
| Automatic (resident) | none | 12.2 GiB | 3.3 GiB | 94 (first, with load), 30, 31 |
| Split | `weight_placement: offload`, `cpu_components: text_encoder`, `attention: flash`, `mmap` | 6.5 GiB | 9.5 GiB | 42, 35, 38 |
