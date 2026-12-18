# Report: Qwen4-35B-A3B on llama.cpp with MoE expert offload

Date: 2026-12-18. `main` at `8655e416`. This is the live evidence for
R-QWEN4 in the [0.9.0 release plan](../plan.md). The claim is that
Qwen4-35B-A3B GGUF serves on the latest llama.cpp (v1.x tags) with MoE expert
offload. The code is in
[#240](https://github.com/MrScripty/Pumas-Library/pull/240) (CUDA builds
bring their own CUDA libraries; versioned release listing) and
[#252](https://github.com/MrScripty/Pumas-Library/pull/252) (offload MoE
expert weights instead of whole layers).

## Owner evidence

On 2026-12-18 the owner reported running Qwen4 on llama.cpp: "it works".

## Agent run

| Item | Value |
| --- | --- |
| Host | RTX 5090 Laptop GPU, 24 GB, shared with other projects (`gpu.sh` held for the run), 62 GB RAM |
| Pumas | debug `pumas-rpc` built from `8655e416`, run headless with a scratch HOME, XDG dirs, TMPDIR, `PUMAS_REGISTRY_DB_PATH` and launcher root, and no D-Bus session |
| Model | the owner's Qwen4-35B-A3B abliterated UD-Q4_K_M (two shards, 35.2 GB), hard-linked read-only from the library into the scratch library. No model files were downloaded. Size, mtime and inode were unchanged after serving |
| Profile | dedicated llama.cpp profile, `device.mode: gpu`, `gpu_layers: -1` (every layer, the GUI's GPU default), `cpu_moe_layers` unset, so [#252](https://github.com/MrScripty/Pumas-Library/pull/252) picks the expert offload itself |
| Requests | four `POST /v1/chat/completions` through the Pumas gateway at temperature 0: a short reasoning prompt (80 tokens) without and with streaming, then a 3,813-token prompt without and with streaming |

Pumas logged its placement decision and launched llama.cpp with
`--n-gpu-layers 42 --fit-target 1024 --fit-ctx 4096 --ubatch-size 512
--n-cpu-moe N`. Both builds got the same placement; on v1.1.1 it logged:

> every layer on the GPU with the routed experts of 25 of 41 layers in system
> memory (--n-cpu-moe 25): 22343 MiB on the GPU of 22383 MiB available, 11472
> MiB of experts in system memory

Tokens/s are llama.cpp's own `timings` returned through the gateway. The
first request after load is slower on v1.1.1 because the experts in system
memory were mapped from the SSD and not yet read; v1.2.0 ran second and found
them in the page cache, which also flatters its prompt rate. The newest stable release, v1.2.0 (2026-12-16), was
installed into the scratch root through Pumas's `install_version` (966 MB
with its CUDA 13 libraries); v1.1.1 was a copy of the owner's install.

| Runtime | Offload Pumas chose | Load s | Generation tokens/s (short prompt) | Prompt tokens/s (long prompt) | Peak VRAM (server) | Peak RSS (server) |
| --- | --- | --- | --- | --- | --- | --- |
| `v1.2.0+cuda-13` (1.2.0-dev (build 13368, commit 7b923e60a)) | `--n-cpu-moe 25` | 21.8 | 32.2 first request, 35.2 streamed next (first token 0.15 s) | 596.2 (3813 tokens, uncached); 33.3 generation after it | 22,000 MiB (22,893 free before) | 22.8 GiB; host never below 49.4 GiB available |
| `v1.1.1+cuda-13` (1.1.1-dev (build 12977, commit 1579b0254)) | `--n-cpu-moe 25` | 31.2 | 15.2 first request, 34.1 streamed next (first token 0.16 s) | 218.4 (3813 tokens, uncached); 29.4 generation after it | 22,048 MiB (22,903 free before) | 22.8 GiB; host never below 46.5 GiB available |

Answers were correct: the sheep puzzle answered 18 in every run, and the long
prompt was summarised in two sentences.

## Limits of this run

- One host: Linux with an NVIDIA GPU. Expert offload on Windows was never run
  (L5 in the [llama.cpp on Windows and macOS report](llama-cpp-windows-macos.md)).
- `--fit` sizes the context from the memory left after placement. Pumas
  reports no context size for this launch (`context: null`).
- The raw JSON lines are in the owner's
  `pumas-agent-targets/qwen4-proof/`.
