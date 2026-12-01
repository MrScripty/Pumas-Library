# ADR 0010: Video and 3D modalities, and generated artifacts

Status: Proposed (2026-12-01). Implementation is tracked in the
[video and 3D plan](../plans/video-and-3d/plan.md).

Builds on [ADR 0005](0005-modality-primitives.md) (modality primitives) and
[ADR 0002](0002-torch-image-provider-protocol.md) (Torch provider protocol),
and follows [ADR 0007](0007-model-declarations.md): Pumas reads each model's
own declarations and holds no per-model code.

Affected boundaries: the typed model operations in
`rust/crates/pumas-rpc/src/handlers/model_operations*` (grammar, primitives,
descriptors, results, stream events), the
[model operations contract](../contracts/model-operations-v1.md), the private
[Torch provider protocol](../contracts/torch-provider-protocol.md) and its
sidecar (`torch-server/`), the Torch install modality sets
(`torch-server/resolve_runtime.py`), and a new generated-artifact store under
the launcher data directory with its `/v1/artifacts` routes.

## Context

ADR 0005 defined `video` as a content primitive but gave it no transport, and
Pumas had no generation output larger than one PNG. Release 0.9.0 needs:

- **Video understanding.** llama.cpp (b9562 and later; Pumas ships b12099)
  accepts a video content part in `/v1/chat/completions`. libmtmd runs the
  external `ffmpeg` and `ffprobe` executables, samples frames at the session's
  `--video-fps` (default 4), and interleaves text timestamps. Any GGUF vision
  model with its projector works; Qwen3-VL and Gemma 4 are the tested families.
  There is no frame cap: a clip costs context tokens in proportion to its
  length and the sampling rate. A loaded model reports `video` in
  `/v1/models` `architecture.input_modalities`; an unloaded one does not.
- **Video generation.** The current open models that fit 24 GB run as
  diffusers pipelines. LTX-2.x (22B) fits only quantized: diffusers loads a
  package whose components declare their quantization (`quantization_config`,
  for example SDNQ int4) through `from_pretrained`. GGUF has no package
  declaration in diffusers and LTX-2.3/2.5 GGUFs fail to load in diffusers
  0.43 (diffusers#14145).
- **3D generation.** Open image-to-3D models (TripoSG, TRELLIS.2,
  Hunyuan3D-2.1) produce glTF binary (GLB) meshes. None runs on plain diffusers
  or transformers: each needs its family's own Python package and usually CUDA
  extensions. Few open text-to-3D models exist; the common route is
  text-to-image then image-to-3D.
- **3D understanding.** No mesh or point-cloud model is servable through
  transformers or llama.cpp today. PointLLM-class models are research code.

Generated videos and meshes are files of several to tens of MB. Inline base64
in a JSON response inflates them by a third and runs into the 32 MiB response
bound.

## Decision

### Primitives

- **`video` is an encoded clip.** A video part is
  `{"kind":"video","encoding":"mp4"|"webm","data_base64":"..."}`. Pumas checks
  canonical base64, the byte budget and the container signature the encoding
  names (an ISO-BMFF `ftyp` box for `mp4`, the EBML header for `webm`). Pumas
  never decodes or samples a clip; the runtime that serves the model does, by
  its own declared sampling. This mirrors audio (ADR 0005), where Pumas never
  parses a container, except that a video is passed in its container because
  raw frames would not fit any request budget.
- **`mesh` is a new content primitive**: a 3D asset as a glTF 2.0 binary
  (`model/gltf-binary`). The library's `3d` modality and the Hugging Face
  `*-to-3d` tasks map to it. Point clouds and Gaussian splats would be separate
  primitives if a runtime ever produces them.
- Video parts are accepted wherever image and audio parts are (user message
  parts and content items), subject to the served model's declared set.

### Video understanding

- **llama.cpp serves it.** The chat encoder packs a video part as llama.cpp's
  native `input_video` part. Torch/transformers video understanding is not in
  0.9.0: llama.cpp already serves the current VL families.
- **Readiness is a runtime fact plus a host tool.** A chat descriptor accepts
  `video` when the loaded session declares it and the `ffmpeg` and `ffprobe`
  executables llama.cpp uses are present. They are host-owned tools; Pumas
  does not install them. When the model declares video but the tools are
  missing, the served model's `modalities` reports `video` as unavailable with
  that reason, and a video part is refused with it.
- **Budgets come from the runtime.** The descriptor reports the video bytes a
  request may carry. llama.cpp samples at its `--video-fps` (default 4) and
  does not report the rate, so Pumas advertises none. Clip length is bounded
  by the model's context: llama.cpp refuses a clip whose frames exceed it, and
  its reason reaches the caller.

### Generation capabilities

- **`video_generation`** (semantic task `text_to_video`): input `text`, or a
  new `prompt` input (one item of text and image parts) for image-conditioned
  generation when the model declares image input. Options
  `{"kind":"video_generation","width","height","frames","fps","seed"}`.
- **`mesh_generation`** (semantic task `image_to_3d`): input `image`; a model
  that declares text input may also take `text` or `prompt`. Options
  `{"kind":"mesh_generation","seed"}`.
- **Option bounds are the adapter's declarations.** Dimensions and frame
  counts must be multiples the pipeline's own components declare (VAE spatial
  and temporal compression, transformer patch size). Bounds gain an optional
  additive `multiple_of`. A size the free GPU memory cannot hold is refused at
  admission with `out_of_memory` and the budget, as image generation is.
- **Torch serves video generation through one generic diffusers adapter.** It
  reads the package's `model_index.json`: the pipeline class must be a diffusers
  pipeline that generates frames (its call signature takes `num_frames`), and
  every component must name a class that the installed diffusers or
  transformers library implements. Nothing from the repository is executed.
  This replaces per-repository allowlists with a check of the package's own
  declaration.
- **Declared quantization is honoured, generically.** When a component's
  `config.json` declares `quantization_config`, the adapter imports the
  backend its `quant_method` names (for example `sdnq`) before loading, so
  every component, including transformers ones, loads quantized. A backend
  the install lacks refuses the load with its name. GGUF components are not
  supported in 0.9.0.
- **Image conditioning uses the declared pipeline's sibling.** When the
  declared class takes no `image`, the adapter looks in the installed diffusers
  for a pipeline class with the same components whose call takes `image` and
  `num_frames` (for LTX-2, `LTX2ImageToVideoPipeline`), and builds it from the
  loaded components without reloading. The slot declares image input only
  when such a class exists.
- **Sampling settings the package does not declare are request options.**
  `steps` and `guidance` are optional; omitted, the pipeline's own call
  defaults apply.
- **3D generation needs a model family's package.** Pumas cannot serve an
  image-to-3D model without executing that family's code. The 0.9.0 adapter
  serves one family. The owner chose TRELLIS.2, likely through trellis.cpp
  (a C++/GGML port) as a managed native runtime with its own provider adapter,
  like llama.cpp, rather than a Torch extra; the design follows its feasibility
  proof. Until it lands,
  `mesh_generation` is reported unavailable with `unsupported_adapter`.
- **Text-to-3D is composition.** A caller chains `image_generation` and
  `mesh_generation`. Pumas offers text input for `mesh_generation` only when a
  served model declares it.
- **3D input is out of scope for 0.9.0.** No runtime serves it. `mesh` input is
  refused as an undeclared modality.

### Generated artifacts

- **Videos and meshes are returned as artifact references, not inline.** The
  outputs are `video_artifact` and `mesh_artifact`. The result carries
  `artifact: {id, media_type, bytes, sha256}` plus the generation facts
  (`width`, `height`, `frames`, `fps`, `seed`; mesh `vertices` and `faces`).
- **Pumas owns the store.** Artifacts live under
  `<launcher-data>/generated-artifacts/<id>/`. The Torch sidecar writes the
  output into a staging directory Pumas names in the private request. Pumas
  then checks the size, the container signature and the declared facts,
  computes the digest, and publishes by atomic rename. An unpublished staging
  directory is disposable and is removed at startup.
- **Routes:** `GET /v1/artifacts` lists artifacts and their total bytes;
  `GET /v1/artifacts/{id}` streams the bytes with their media type; and
  `DELETE /v1/artifacts/{id}` removes one.
- **Retention (owner decision, 2026-12-01).** Artifacts are evicted by age and
  by total size. The limits are process settings
  (`PUMAS_GENERATED_ARTIFACTS_MAX_BYTES`, `PUMAS_GENERATED_ARTIFACTS_MAX_AGE_SECONDS`,
  following the existing `PUMAS_*` settings); an invalid value is refused with
  its reason, never replaced. Unset, the size limit is one tenth of the
  store volume's capacity and the age limit is 30 days, named policies in one
  owner (`artifacts/retention.rs`). Eviction runs after each publication and
  at startup: by age first, then oldest first by size. It never touches an
  artifact being written (staging) or streamed (a read lease held by the
  response body), and delete by id still works. It is observable: the listing
  reports `retention` (each limit, its source, or its
  `*_unavailable_reason`) and `recent_evictions` with their reason, which are
  also logged and kept in a bounded `evictions.jsonl`.
- **Budgets, not flat limits.** The artifact size budget is the adapter's
  declared output bound for the requested options, reported in the
  descriptor's bounds. JSON results stay within the existing response bound
  because they carry no media bytes.

### Long-running generation

- **Synchronous with progress, not detached jobs.** Generation follows the
  [generation lifetime](../contracts/generation-lifetime.md): there is no
  deadline, and a disconnect requests cancellation at the next denoising
  checkpoint. `stream: true` is accepted for `video_generation` and
  `mesh_generation`. The stream sends `started`, then `progress`
  (`phase`, `step`, `total_steps`), then `completed` with the `result`, or
  `failed`. These are additive event names and fields. The private Torch
  endpoint streams the same progress as NDJSON.
- Durable jobs that outlive the caller's connection are not in 0.9.0. They are
  a revisit trigger for ADR 0002.

### Compatibility

All changes are additive under contract v1: new content-part kinds, input
kind, outputs, capabilities, semantic tasks, modality, option names, option
`multiple_of`, availability reasons, stream events and fields, routes, and the
Torch `video_generation`/`mesh_generation` handshake capabilities. Torch
protocol stays `3`.

Clips are encoded by the host's `ffmpeg`, the same host tool llama.cpp needs
for video input: H.264 MP4 when the host build has libx264, VP9 WebM
otherwise. Pumas bundles no encoder. Existing requests, results and stream events keep their
meaning.

## Alternatives considered

- **Video as a frame sequence of image parts.** Rejected as the primitive: the
  caller (or the GUI) would decode and sample video, which is backend
  functionality, and the model's own temporal processing and timestamps would
  be lost. llama.cpp already decodes clips with the model's declared sampling.
- **Pumas decodes video itself (ffmpeg libraries or a Rust decoder).** Rejected:
  it duplicates the runtime's decoder and adds a large native dependency that
  the runtime already invokes.
- **Inline base64 results** (`mp4_base64`, `glb_base64`). Rejected: a third
  larger, held in memory twice, and bounded by the JSON response limit, which
  textured meshes and longer clips exceed.
- **Asynchronous jobs with durable identity and polling.** Deferred: it needs a
  job store, ownership after disconnect, retention and a cancellation API,
  which no consumer needs yet. Streamed progress covers the desktop's need.
- **One adapter per video model** (the image adapters' pattern). Rejected: it
  puts per-model code in Pumas. The diffusers package declares its pipeline and
  components.
- **A `3d` primitive name.** Rejected: one primitive is one data definition,
  and "3D" covers meshes, point clouds and splats, which have different shapes.

## Consequences

- Any GGUF VL model whose projector declares video works for video questions
  with no Pumas change, once `ffmpeg` is installed on the host.
- Any diffusers video pipeline whose classes the installed diffusers knows can
  be served, within its declared memory policy and the device's memory.
- Generated outputs use disk until a caller deletes them. The desktop is
  expected to offer deletion.
- 3D generation depends on one family package and its CUDA extensions; it is
  the riskiest slice and may ship as unavailable with a reason.
