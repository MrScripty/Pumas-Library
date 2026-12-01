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
