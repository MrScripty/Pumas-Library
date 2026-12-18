# Report: llama.cpp as a managed runtime on Windows and macOS

Date: 2026-12-09. Branch `feat/llama-cpp-windows-macos` (#269), stacked on
#240 (Windows CUDA runtime DLLs, versioned-release listing). This follows the
pattern of [S5b, trellis.cpp on Windows](../../video-and-3d/reports/s5b-trellis-windows.md).

## Claims

Owner decision 2026-12-18: L5 and L6 are accepted as known limitations for
0.9.0, because no Windows NVIDIA GPU or Apple silicon Mac is available to
test on. Both stay in the release notes' known limitations. The steps below
still close them when such hardware is available.

| ID | Claim | Kind | Environment | Mode | Status |
| --- | --- | --- | --- | --- | --- |
| L1 | Today's llama.cpp release installs through Pumas on Windows (`+cpu`, and `+cuda-12` with its CUDA runtime DLLs beside the server) and macOS (`+metal`) | `release-artifact` | `representative`: `windows-2025` and `macos-15` CI, the real GitHub listing | `automated` | `satisfied` |
| L2 | A dedicated and a router profile serve a GGUF, answer `/health` and a completion, restart with new processes, and stop, leaving no `llama-server` and freeing both ports | `system` | `representative`: Windows and macOS CI, CPU or Metal | `automated` | `satisfied` |
| L3 | A killed `pumas-rpc` leaves no `llama-server`: the Windows Job on Windows, the new process-group watcher on macOS | `system` | `representative`: Windows and macOS CI | `automated` | `satisfied` |
| L4 | Linux with CUDA did not regress: the same L2 and L3 checks pass | `system` | `required-real`: RTX 5090 Laptop GPU, `gpu.sh` | `automated` | `satisfied` |
| L5 | llama.cpp generates on a Windows NVIDIA GPU (the CUDA backend with the bundled cudart) | `system` | `required-real`: Windows with an NVIDIA GPU | either | `accepted` as a known limitation (owner decision 2026-12-18): no Windows GPU machine |
| L6 | Metal offload and memory placement on real Apple silicon | `system` | `required-real`: an Apple silicon Mac | either | `accepted` as a known limitation (owner decision 2026-12-18): Metal ran in the `macos-15` VM only |

## Upstream assets (b13104, 2026-12-09)

On Windows x64, Pumas lists `+cpu`, `+vulkan`, `+rocm`, `+cuda-13`, `+cuda-12`
and `+sycl` from the `llama-<tag>-bin-win-*-x64.zip` archives. A CUDA
variant also carries `cudart-llama-bin-win-cuda-<toolkit>-x64.zip` (#240).
Every Windows zip unpacks flat: `llama-server.exe` sits beside its `ggml*.dll`
backends.

On macOS, `llama-<tag>-bin-macos-arm64.tar.gz` is the only arm64 build, and it
runs on Metal. It is now listed as `+metal` instead of `+cpu`.

## Evidence

`scripts/acceptance/llama_cpp_managed_acceptance.py` drives a real
`pumas-rpc` on a scratch root, through RPC and the `/v1` gateway only. The
model is stories15M Q4_0 (`ggml-org/tiny-llamas`, 19 MB), downloaded through
Pumas. CI runs it in the `llama.cpp native RPC E2E` job.

- **Windows** (`windows-2025`, job 148551863221)
  - `b13104+cpu` installed. `b13104+cuda-12` installed with
    `cudart64_12.dll`, `cublas64_12.dll` and `cublasLt64_12.dll` beside
    `ggml-cuda.dll` and `llama-server.exe`.
  - Serving used the CPU build. The dedicated and router profiles both
    answered.
  - The router started its model as a child process (three
    `llama-server.exe` processes in all).
  - A restart produced new PIDs; after the stop none were left.
  - After `TerminateProcess` of `pumas-rpc` none were left.
  - A second backend served again and shut down; none were left.
- **macOS** (`macos-15`, job 148551863263)
  - `b13104+metal` installed.
  - The server log shows the model's layers on `MTL0`. Generation, restart
    and stop behaved as on Windows.
  - After a SIGKILL of `pumas-rpc`, the watcher ended all three
    `llama-server` processes.
- **Linux CUDA** (local, RTX 5090 Laptop, `gpu.sh`)
  - Run with `b12969+cuda-12`, installed through Pumas by #240 and reused,
    so nothing large was downloaded.
  - The checks above passed with GPU layers. The dedicated server ran as PID
    955393 and the router as 955452, with its model child 955482.
  - Three servers were running when `pumas-rpc` was SIGKILLed; none were
    left afterwards.
- **Ubuntu CI**: `b13104+cpu` passes the same run.

Native QA runs these on all three hosts:

- `platform_tests::*`: the trellis.cpp, llama.cpp dedicated and llama.cpp
  router lifecycles, with a stub server. The router commits a preset edit
  through its owning worker, and refuses one, leaving the preset unchanged,
  once its server has exited.
- `preset_version_detects_replacement_and_edit`: a preset replaced by rename
  is detected by file identity (inode on Unix; volume serial and file index on
  Windows, which NTFS creation-time tunnelling does not affect), and an edit
  in place by size and modification time.
- `managed_child`: on macOS, a group bound to a supervisor that exits is
  ended; a watcher whose pipe another process holds open still ends its group
  once reparented to launchd; and a stop reaps the watcher.
- The three `registry_override` launch tests.

## Not proven

- **No GPU generation on Windows (L5).** Hosted runners have no NVIDIA GPU.
  The following are unobserved:
  - CUDA initialization with the bundled `cudart64_12.dll`;
  - `--n-gpu-layers` and llama.cpp's `--fit` against real VRAM;
  - the GPU monitor's `nvidia-smi` samples;
  - #252's expert offload on Windows.

  The Vulkan, ROCm and SYCL builds depend on host runtimes and were not run.
- **Real Apple silicon (L6).** Metal ran in the `macos-15` VM with a tiny
  model. Placement of a large model in unified memory relies on llama.cpp's
  `--fit`. Pumas has no GPU-memory sample on macOS.
- **The window before the macOS watcher starts.** The watcher starts right
  after the server is spawned. A Pumas crash in that window would leave the
  server running. Its live PID record would then block the next launch of
  that profile, with the reason.
- **To close L5:** on a Windows machine with an NVIDIA GPU, run
  `llama_cpp_managed_acceptance.py <pumas-rpc.exe> <scratch> --variant cuda-12 --device gpu`.
