# Execution ledger: video and 3D

## 2026-12-01

- **S0 (design):** ADR 0010 and the plan, in #180. Candidate models were
  researched from current open weights; see the plan's table.
- **S1 (grammar), #181:**
  - Shipped: the video part with its container-signature check, the `mesh`
    modality, the `video_generation` and `mesh_generation` capabilities,
    `prompt` input, artifact outputs, `multiple_of`, `modalities.unavailable`
    and `total_video_bytes`.
  - Evidence: `cargo test -p pumas-rpc --features export-contract model_operations`
    (105 pass); clippy `-D warnings`; consumer tests.
  - The descriptor schema pin moved to `b50ca5cd`.
  - Deviation: the artifact result types (`video`, `mesh`, `ArtifactRef`) are
    documented in the contract but enter the code with the adapters (S4/S5).
    Until then nothing constructs them.
- **S2 (llama.cpp video), #182:**
  - The model was acquired through Pumas RPC: `Qwen/Qwen3-VL-2B-Instruct-GGUF`
    Q8_0 and its projector, 2.2 GB.
  - Direct runtime probe: `input_video` works. llama.cpp reports video even
    without ffmpeg, then fails every clip, so Pumas now detects `ffmpeg` and
    `ffprobe` on its runtimes' `PATH` and reports the reason.
  - Live acceptance through Pumas passed A1, A2, and A3's container case. The
    model-mismatch case of A3 is unit-tested.
  - Deviation from the ADR: llama.cpp does not report its sampling rate, so no
    `video_fps` bound is advertised.
  - Report: [s2-video-llama-cpp.md](reports/s2-video-llama-cpp.md).
- **S3 and S4 (artifact store, Torch video generation), #188:**
  - Rust: the artifact store and its routes, `TorchClient::{load_video_model,
    generate_video}` with NDJSON progress, the video serving path, the
    `video_generation` descriptor built from slot facts, and dispatch with SSE
    progress.
  - Python (sidecar): the generic diffusers video adapter and
    `/api/videos/generate`.
  - Evidence: `cargo test` (pumas-rpc 125 model-operations, artifact and
    generation tests; Torch client video tests), clippy `-D warnings`, Torch
    unit suite (278 OK, repo `.venv`), ruff.
  - Deviation: encoding uses the host's ffmpeg instead of PyAV (D5 revised),
    so the Torch install needs no new package.
  - Finding: Wan2.2-TI2V-5B's `model_index.json` names `WanPipeline`, which
    takes no image, so the generic adapter reports `accepts_image: false`.
    A5 (image-conditioned video) needs a package that declares an
    image-to-video pipeline.
- **S4 live (system path):**
  - `scripts/acceptance/video_generation_acceptance.py` passed on the GPU with
    `pruna-test/wan-t2v-tiny-random`, a random-weight `WanPipeline`:
    descriptor bounds from the slot; a 256x256, 17-frame H.264 clip
    published, its digest matched, and ffprobe reported 256x256, 17 frames;
    50 monotonic progress events; a disconnect after the first progress event
    published nothing, and the next request succeeded; delete then 404.
  - Wan2.2-TI2V-5B download paused at 0.9 GB: it ran at about 0.7 MB/s and
    held the library lock.
  - Finding (library owner): in-place import of a diffusers directory files
    `WanPipeline` as `diffusion`/text-to-image. Downloads with the `text-to-video`
    tag are filed as `video`.
  - Report: [s4-video-generation.md](reports/s4-video-generation.md).
- **Owner decisions (2026-12-01):**
  - **Video model:** Wan2.2 is dropped and its partial download cancelled (a
    1.5 MB metadata stub remains under `video/wan2_2`). Use the latest LTX,
    quantized.
  - **Why LTX-2.3, not LTX-2.5:** no quantized LTX-2.5 package loads through
    diffusers 0.43 by declaration and fits in 24 GB. Its GGUFs fail
    (diffusers#14145), and its diffusers text encoder exists only in bf16.
  - **Chosen package:** `OzzyGT/LTX-2.3-Distilled-1.1-sdnq-dynamic-int4`
    (28 GB). Every component declares SDNQ in its `config.json`, and
    `LTX2ImageToVideoPipeline` handles image-to-video. The download through
    Pumas has started. The repository tags itself `text-to-audio`, so the
    download requests it as `video`/`text-to-video`.
  - **Misfiled library models:** `Lightricks/LTX-2.3-fp8` and `-nvfp4` sit
    under `audio/`. This is a library classification issue: reported, not
    fixed here. Diffusers 0.43 cannot load those single-file checkpoints
    either.
  - **D1, retention:** implemented in `e7458861`. Eviction runs by age and
    size, the limits come from settings with derived defaults, artifacts
    being streamed hold leases, and every eviction is recorded. 38 artifact
    and generation tests pass.
  - **D2, 3D:** the owner chose TRELLIS.2. S5 is held until the
    coordinator's CuMesh findings arrive.
- **S4b, LTX-2.3 live (2026-12-01), #188:**
  - The generic adapter now:
    - imports declared quantization backends (`c8cae467`);
    - builds the image-to-video sibling;
    - accepts `steps` and `guidance`;
    - accepts components from diffusers' pipeline packages (`fdcb6067`);
    - reports a missing call-time package by name (`fdcb6067`).
  - `sdnq` and `av` were added to the Torch image package set (`c8cae467`, `fdcb6067`).
  - Runtime installed through Pumas on an isolated root.
  - A4, A5 and A6 passed on LTX-2.3 SDNQ int4:
    - text-to-video: 768x512, 121 frames, 24 fps, 172 s;
    - image-conditioned: 144 s, frame 0 is the conditioning image;
    - cancel then busy for under 10 s, then the next request succeeded.
  - VRAM peaked at about 18.8 GB.
  - Report: [s4b-ltx-video-generation.md](reports/s4b-ltx-video-generation.md).
  - Finding (library owner): the LTX package was filed under `audio/` despite
    the `video` request, because its repository tags it `text-to-audio`.
- **S5, image-to-3D through trellis.cpp (2026-12-01), `feat/mesh-generation`:**
  - Design: the feasibility proof showed trellis.cpp v0.8.1 serving the
    TRELLIS.2 Q8 GGUFs on the RTX 5090 Laptop GPU, with a textured GLB in
    about 5–6 min at resolution 1024. ADR 0010 now records the decisions
    under "3D through trellis.cpp".
  - `6537effe`: trellis.cpp is the version-managed `trellis-cpp` app. Each
    current release is listed per build (`+cuda`, `+cuda12`, `+vulkan`,
    `+rocm`), and the build that fits the host GPU comes first. There is no
    macOS build. The installer uses the shared native-archive path.
  - `18c5a1cf`: the `trellis_cpp` provider and `trellis_serve` profiles, the
    serving adapter and `mesh_generation`:
    - readiness: ready line, `/health`, and the weight files present;
    - one generation at a time per profile; another request is refused as
      busy;
    - progress parsed from the runtime's stage lines;
    - cancel by restarting the runtime;
    - restart when memory exceeds `PUMAS_TRELLIS_MAX_RSS_BYTES`;
    - the GLB is checked before it is published;
    - an optional `license` field on served models.
    The desktop contract was regenerated (additive enum values).
  - Live A7 passed on an isolated root with the runtime installed through
    Pumas:
    - streamed generation: 292 s, 76 progress events, 264,848 vertices and
      299,452 faces, one component, PBR WebP textures;
    - memory restart at 3.40 GB (limit set to 3.0 GB for the run);
    - cancel: the runtime restarted in 1.0 s and nothing was published;
    - next request: 243 s with a reported random seed;
    - retention: the limit evicted by size.
  - GPU peak was 5.9 GB.
  - Report: [s5-trellis-mesh-generation.md](reports/s5-trellis-mesh-generation.md).
  - Finding (library owner, not fixed): after the trellis download
    completed, reclassification moved the model from `diffusion/trellis/` to
    `diffusion/trellis2-slat-flow/` and left the empty `diffusion/trellis/`
    directory behind. The completed download record also shows
    `libraryModelId: null`. The adapter resolves the weights from the model
    id at each launch.
  - Finding (harness): `pnpm --dir electron generate:desktop-contract`
    rebuilds `rust/target/debug/pumas-rpc` without inference features.
    Rebuild it before a live run.
  - Open: managed trellis.cpp processes are Linux-only, because the process
    owner qualifies only Torch and ONNX Runtime on other platforms. The
    desktop GUI does not yet project the new provider, its options or the
    `license` field (GUI agent).
- **S5 (trellis.cpp image-to-3D), #198:** implemented and accepted live (see
  [s5-trellis-mesh-generation.md](reports/s5-trellis-mesh-generation.md)).
  Serving is Linux-only for now (the process owner launches only Torch and
  ONNX Runtime elsewhere); the GUI projection is pending the GUI agent.
- **S6:** plan moved to `Verifying`; A9 needs the stack merged with CI green.

## 2026-12-02

- **S5b, trellis.cpp on Windows, #229:**
  - Upstream's Windows zips are flat: `trellis-server.exe` sits beside the
    ggml DLLs and, in a CUDA build, the bundled `cudart64_<N>.dll` and cuBLAS.
    The installer already handled them.
  - The process owner now qualifies trellis.cpp on Windows, using the same
    kill-on-close Job Torch and ONNX Runtime use. Every refusal lists the
    runtimes a platform qualifies. macOS stays refused.
  - `--models` and the scratch temp directory are passed in plain form.
  - The restart policy reads memory through one platform-neutral reader.
  - Windows CI ran a live install of today's listing and the stub lifecycle
    (start, listener, `/health`, restart, stop of the whole tree).
  - Linux live on this machine:
    - a 1024 GLB in 320 s;
    - the memory restart at 1.23 GB;
    - cancel restarted the server in 1.0 s and published nothing.
  - Report: [s5b-trellis-windows.md](reports/s5b-trellis-windows.md).
  - Blocked: a real generation on a Windows GPU (no machine).
  - Finding (library owner, not fixed): a copy import of the TRELLIS.2 files
    with `repo_id` recorded no task. `refetch_model_metadata_from_hf` set
    `model_type` to `diffusion` but left the task `unknown`, although Hugging
    Face reports `pipeline_tag: image-to-3d`. Such an import cannot be served
    as image-to-3D.
