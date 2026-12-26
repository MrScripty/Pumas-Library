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

Pumas runs stable-diffusion.cpp on Apple silicon Macs only, and upstream
publishes no Windows on Arm build. On such a host the versions list offers no
build, and an install or serve is refused with the reason.

## Platform qualification

| Platform | What has been verified |
| --- | --- |
| Linux x64 | A live run of the `cuda` build on an NVIDIA GPU ([evidence](../../launcher-data/plugins/evidence/sd-cpp-linux-x86_64.json)). |
| Windows x64 | Pumas's install, launch, health and stop handling verified in CI against a stub; never run on real sd.cpp or a GPU on this platform ([evidence](../../launcher-data/plugins/evidence/sd-cpp-windows-x86_64.json)). |
| macOS arm64 | Pumas's install, launch, health and stop handling verified in CI against a stub; never run on real sd.cpp or a GPU on this platform ([evidence](../../launcher-data/plugins/evidence/sd-cpp-macos-aarch64.json)). |

The Windows and macOS checks run in the `windows-2025` and `macos-15` Native
QA legs of the Build workflow
([`scripts/rust/native_qualification.py`](../../scripts/rust/native_qualification.py)).
They download no sd.cpp release and no model: hosted runners have no GPU and
too little disk and bandwidth for either. They cover asset selection by OS,
architecture and GPU against upstream's current and past asset names,
extraction of fixture zips laid out as upstream packs them (`sd-server.exe`
at the version root on Windows, beside its DLLs and the CUDA runtime), the
command line Pumas builds, the refusals (no build for the host, a zip
without the server, a CUDA build without a fitting NVIDIA driver), and start,
health, restart and stop of a stand-in server's whole process tree. Whether a
real build generates images on those platforms is not tested.

Older upstream releases, such as `master-506-c9cd497`, split the Windows CPU
build by instruction set (`win-avx2-x64` and others) instead of one
`win-cpu-x64` zip; for those releases the versions list offers the `cuda12`,
`vulkan` and `rocm` builds only.

Upstream builds its Linux zips on a recent Ubuntu (24.04 or 26.04, by
release), so they need that release's C
and C++ runtime versions. After extraction Pumas checks every library the
build loads: it must ship in the version or be a host-owned system library,
and the host's copy must define the symbol versions the build needs. An
older host is refused with the library and both versions; on an NVIDIA host,
install the `cuda` build there. The NVIDIA driver is the operating system's:
a CUDA build is refused on a driver older than its CUDA runtime, with
NVIDIA's download link.

## Connect the parts

stable-diffusion.cpp loads a model from several files: the diffusion model,
its text encoders, a VAE. In the app, choose which library file is each one
under **Parts** in the model's details, or with **Connect parts** where you
run the model. **Parts** shows:

- the parts the model's recipe needs, and which are optional;
- what is connected, and why a connected file no longer works;
- the library files that could fill each part, grouped by how well they fit,
  each with the reason;
- what kind of file is missing when the library has none.

The recipes come from the stable-diffusion.cpp version your preset uses, or
the active one in the model's details. The first time you ask, Pumas starts
that version without a model, on the CPU, and reads its catalog. Pumas
compares each part with what the files' own headers say. A file that names
the model or encoder the recipe asks for fits. A VAE does not name its model,
so one whose channels match is offered as "Likely fits" and you choose it.
Files Pumas cannot place are offered as unconfirmed.

`get_model_parts` returns the same answer, for every runtime that loads a
model from several files. Beside `model_id` it takes `runtime`, `recipe`,
`profile_id` (the preset whose runtime version decides) and `candidates`
(`false` leaves out the search for files that fit, so only the model's own
and connected files are read).

### Declare them through the API

Record which file fills each slot of the runtime's recipe for that model:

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
and slots are the runtime's (`get_model_parts`, or upstream's [model guides](https://github.com/leejet/stable-diffusion.cpp/tree/master/docs/models)).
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

## Edit part of an image

A mask limits an edit to part of the picture: white changes, black is kept.
Models whose runtime offers it list `"image_roles": ["mask"]` in their
capability descriptor. In **Try it**, choose the image to edit, then paint over
what should change, or load a mask file of the same size. Through the API, add
a second image part with `"role": "mask"`; the rules are in the
[contract](../contracts/model-operations-v1.md#masks).

What the mask keeps stays exactly as it was, pixel for pixel, when the output
has the source's own size or only crops it. The new picture starts inside the
marked area, over three pixels, so mark a little more than you want changed. An
output of another size holds a scaled copy of the source there, and the answer
says so.

- Reference-image models (FLUX.2, FLUX.3, Qwen-Image-Edit) see the whole
  picture as a reference while they redraw the masked part.
- Inpainting recipes (`flux1-fill`, `sdxl-inpainting`, `sd1-inpainting`) and
  other image-to-image models take the picture as the source only.
- Upstream's `qwen-image-layered` recipe declares masks, but the runtime
  refuses a source image for that model. A masked edit with it fails with the
  runtime's reason; edit without a mask.
- `strength` sets how far the masked part may move from the source. Raise it
  towards 1 when the old look shows through. Left out, the runtime's default
  applies: 0.75 in upstream's documentation, unless the recipe declares another
  (`flux1-fill` declares 1).

Measured with FLUX.3 Image Klein Q8_0 on build `master-1257-9496c7b+cuda`: a
1024x1024 photo of a cottage, the prompt "Change the front door to a bright red
door", 16 steps, cfg 1 and the same seed. The mask covers the door, about 5% of
the picture. The numbers are the mean difference from the source per channel,
out of 255. "From the runtime" is the picture before Pumas puts the source back:

| Edit | In the mask | Outside, from the runtime | Outside, in the answer |
| --- | --- | --- | --- |
| No mask | 63.8 | 11.7 | 11.7 |
| Mask, strength left out | 43.8 | 4.2 | 0 |
| Mask, `strength` 1 | 61.5 | 4.4 | 0 |
| Mask, `strength` left out, 1024x640 output | 62.5 | 4.7 | 0 |

With the strength left out the door turned a muted red and its frame stayed
blue; at 1 both were bright red; at 0.3 the door stayed blue. The mask's edge
shows no line, neither here nor around a mask in the flat grey sky. The
1024x640 output cropped the top and bottom of the source and of the mask alike,
so the mask still sat on the door. No inpainting recipe has been run live: what
Pumas sends for them is tested against the runtime's own recipe declarations
only.

## Placement options

The plugin manifest ([`sd-cpp.json`](../../launcher-data/plugins/sd-cpp.json),
`placement.presetOptions`) declares the launch options a managed profile may
set. The desktop renders them from `get_runtime_providers`
(`preset_options`); a profile stores the chosen values in `options`, and each
launch appends the arguments the manifest gives them. Saving a profile with
an undeclared option or value is refused with the accepted ones.

A model runs GPU only, split, or CPU only:

- **GPU only**: a GPU preset with `weight_placement` `gpu`. Every component
  stays resident in GPU memory.
- **Split**: a GPU preset with `weight_placement` `split`. The weights stay in
  host memory and each component is loaded onto the GPU while it runs
  (`--offload-to-cpu`), within the GPU memory free at launch less 1 GiB for
  other processes (`--max-vram`, the same budget the automatic split sets).
  `cpu_components` also splits by component: the text encoder, the VAE or
  both run on the CPU from host memory.
- **CPU only**: a preset with device mode `cpu`. Every component computes on
  the CPU with its parameters in host memory (`--backend cpu --params-backend
  cpu`), and the GPUs are hidden from the process (`CUDA_VISIBLE_DEVICES`,
  `HIP_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES` and ggml's
  `GGML_VK_VISIBLE_DEVICES` empty, as for every runtime's CPU preset), as
  llama.cpp's CPU preset runs with `--device none`. Only the CUDA build is
  measured staying off the GPU; an empty `GGML_VK_VISIBLE_DEVICES` was checked
  to leave a ggml Vulkan build no device. Intel's SYCL selector is not set,
  because an empty one is not verified to hide every device. The GPU
  placement options do not apply to it, and saving one for a CPU preset is
  refused with the reason.

| Option | Device modes | Values | Arguments |
| --- | --- | --- | --- |
| `weight_placement` | GPU | `auto` (default), `gpu`, `split` | none, none, `--offload-to-cpu` (plus `--max-vram`) |
| `cpu_components` | GPU | `none` (default), `text_encoder`, `vae`, `text_encoder_and_vae` | none, `--backend te=cpu`, `--backend vae=cpu`, `--backend te=cpu,vae=cpu` |
| `attention` | all | `auto` (default), `flash`, `off` | none, `--attn-type flash`, `--attn-type off` |
| `vae_tiling` | all | on or off | `--vae-tiling` |
| `mmap` | all | on or off | `--mmap` |

GPU means the `gpu` and `specific_device` device modes. With
`weight_placement` `auto`, Pumas places the weights from the memory free at
launch on the GPU the runtime uses: resident when they fit, otherwise split
as above. The weights it fits leave out the components `cpu_components` runs
on the CPU (each choice names its slots in the manifest, `hostSlots`). When
Pumas cannot read that GPU's free memory, the runtime places the weights
itself. `gpu` and `split` replace that choice.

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
`master-1257-9496c7b+cuda`, at the recipe's defaults (20 steps, cfg 1): three
1024x1024 images per GPU placement, and one 512x512 image CPU only. The record
is
[`evidence/sd-cpp-linux-x86_64.json`](../../launcher-data/plugins/evidence/sd-cpp-linux-x86_64.json).

| Placement | Preset | Peak VRAM | Peak RSS | Seconds per image |
| --- | --- | --- | --- | --- |
| Automatic (chose GPU only) | device mode `gpu`, no options | 12.2 GiB | 3.3 GiB | 94 (first, with load), 30, 31 |
| Split | device mode `gpu`; `weight_placement: split`, `cpu_components: text_encoder`, `attention: flash`, `mmap` | 6.5 GiB | 9.5 GiB | 42, 35, 35 |
| CPU only, 512x512 | device mode `cpu`; `attention: flash`, `mmap` | none | 10.6 GiB | 1558 |

Unproven: LTX-2.5 video generation and MiniMax-H3-Image have not been run
live and are not part of the Linux qualification. When saved or requested
steps replace a recipe's fixed schedule, Pumas sends an empty
`custom_sigmas`; that this leaves the sampler's own schedule in place is not
verified against a live server.
