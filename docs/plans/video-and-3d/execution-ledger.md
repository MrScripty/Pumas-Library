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
