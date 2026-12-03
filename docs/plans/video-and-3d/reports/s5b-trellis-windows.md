# S5b report: trellis.cpp serving on Windows

Date: 2026-12-02. Branch `feat/trellis-windows-serving` (#229). Decision:
[ADR 0010, 3D through trellis.cpp](../../../adr/0010-video-and-3d-modalities.md#3d-through-trelliscpp).

## Claims

| ID | Claim | Kind | Environment | Mode | Status |
| --- | --- | --- | --- | --- | --- |
| W1 | Every current trellis.cpp build is offered on Windows by its upstream zip, and the zip installs with `trellis-server.exe` beside every DLL it loads | `release-artifact` | `representative`: Windows CI (windows-2025) and the real GitHub listing | `automated` | `satisfied` |
| W2 | On Windows a trellis.cpp profile's process tree starts, owns its listener, answers `/health`, restarts and stops with nothing left running | `integration` | `simulated`: a stub server on Windows CI | `automated` | `satisfied` |
| W3 | macOS still refuses trellis.cpp, with the reason | `focused` | `simulated` | `automated` | `satisfied` |
| W4 | Linux serving did not regress: a GLB is generated through Pumas RPC | `system` | `required-real`: RTX 5090 Laptop GPU, Linux | `automated` | `satisfied` |
| W5 | trellis.cpp generates a GLB on a Windows GPU | `system` | `required-real`: Windows with an NVIDIA GPU | `manual` or `automated` | `blocked`: no Windows GPU machine |

## Upstream Windows assets

Releases since v0.6.0 publish
`trellis-{cuda,cuda12,vulkan,rocm}-windows-x64.zip`, with a GitHub SHA-256
digest per asset. Earlier releases have no `cuda12` build, and v0.2.0 has no
Windows archives; the listing offers only the builds a release publishes. The v0.8.1 zip central directories (read by HTTP range on
2026-12-02, without downloading the archives) are flat:

| Archive | Size | Entries |
| --- | --- | --- |
| `trellis-cuda-windows-x64.zip` | 715 MB | `trellis-server.exe`, `trellis-cli.exe`, `ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll`, `ggml-cuda.dll`, `cudart64_13.dll`, `cublas64_13.dll`, `cublasLt64_13.dll` |
| `trellis-cuda12-windows-x64.zip` | 642 MB | the same with `cudart64_12.dll`, `cublas64_12.dll`, `cublasLt64_12.dll` |
| `trellis-vulkan-windows-x64.zip` | 14 MB | `trellis-server.exe`, `trellis-cli.exe`, `ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll`, `ggml-vulkan.dll` |
| `trellis-rocm-windows-x64.zip` | 191 MB | `trellis-server.exe`, `trellis-cli.exe`, `ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll`, `ggml-hip.dll` |

So the CUDA builds bundle their CUDA runtime and cuBLAS, as on Linux. Serving
reads the CUDA major version from `cudart64_<N>.dll` and checks the host
driver against it. The Vulkan and ROCm zips bundle no loader: `vulkan-1.dll`
and the HIP runtime come with the host's GPU driver. Upstream builds ggml as
ordinary shared libraries, not loadable backends, so a missing driver DLL
stops `trellis-server.exe` from starting at all. The release also carries the
desktop app (`trellis-studio-*`), which the listing never offers.

The server is cpp-httplib 0.18.7, which sets `SO_REUSEADDR` on Windows, so a
restart can rebind the profile's port while the old connections are in
`TIME_WAIT`.

## What changed

- **Process owner.** `platform_launch_refusal` names, per platform, the
  managed runtimes the owner launches, and every refusal lists them.
  - Windows: Torch, ONNX Runtime and now trellis.cpp. The whole trellis.cpp
    lifecycle rests on the kill-on-close Job. The Job contains the process
    tree and dies with Pumas. The listener is attributed from the Job's TCP
    table. Terminating the Job stops the server, and restarting is stop
    followed by launch.
  - macOS: Torch and ONNX Runtime, unchanged.
  - Not added on Windows: llama.cpp (its router observation is Linux-only),
    Ollama and Basalt. They were not qualified there.
- **Paths.** `--models` and the scratch `TMP`/`TEMP` are passed in plain
  form. A canonical Windows path is verbatim (`\\?\`), and the server need not
  accept that.
- **Memory restart.** One reader in `pumas_library::system::memory` serves
  every platform: the resident set on Linux, the working set on Windows, and
  the installed physical memory. Before this change, reading procfs only left
  the policy off on Windows.
- Installer, listing, readiness, progress, cancel and the GLB check were
  already platform-neutral and are unchanged.

## Evidence

### CI (Build run 46965517901, `f86b49ad`)

- **W1, the real listing on Windows.** The `Native QA (windows-2025, torch)`
  job runs the live test
  `trellis_cpp_current_release_installs_from_the_real_listing`. It first
  reads today's trellis.cpp listing from GitHub; no tag is pinned. For both
  Windows and Linux, the newest release (v0.8.1) offers `+cuda`, `+cuda12`,
  `+vulkan` and `+rocm`, each by its upstream archive. The test then resolves
  the host's Vulkan archive with its publisher digest, downloads it, and
  installs it through the installer's extraction:

  ```
  installed trellis-vulkan-windows-x64.zip (14131887 bytes, sha256 d6c70678635f5367f9aa93261e9310e7c0c327ca8395399cf2ef869ccc2e72ba): 4 ggml libraries beside C:\Users\RUNNER~1\AppData\Local\Temp\.tmp9ruZz2\stage\trellis-server.exe
  ```

  The same test on Linux installed `trellis-vulkan-linux-x64.tar.gz`
  (16,128,213 bytes, SHA-256 `8c2ed7f7…`, 12 ggml libraries).
  `trellis_cpp_windows_zips_install_the_server_beside_its_dlls` installs all
  four v0.8.1 Windows layouts, entry for entry, on Windows. The CUDA major it
  reads is 13, 12, none and none.
- **W2, the process lifecycle on Windows.**
  `trellis_profile_starts_listens_restarts_and_stops_its_whole_tree` passes
  on windows-2025 and Linux. The test executable stands in for
  `trellis-server`: it starts a descendant, listens, prints the ready line and
  answers `/health`. On each of two rounds (the second is the restart):
  - the owner launches it in a `trellis_serve` profile;
  - the owner attributes the listener to it;
  - `/health` answers `ok`;
  - a generation-bound stop, the call the restart path makes, ends the leader
    and the descendant, removes the PID record and frees the port.

  The second launch rebinds the same port and gets a newer generation.
- **W3.** `each_platform_names_the_managed_runtimes_it_qualifies` covers the
  table and the refusal texts. On macos-15 the lifecycle test asserts the
  refusal.
- `system::memory` reports this process's resident memory and the host's
  physical memory on all three hosts.

Locally, on Linux and for the `x86_64-pc-windows-gnu` target, `cargo clippy
-p pumas-library -p pumas-app-manager -p pumas-rpc --tests -D warnings` is
clean. On the Windows target one lint in an unrelated test,
`permissions_set_readonly_false`, was already there. `cargo fmt` is clean.

### W4, Linux serving (live, RTX 5090 Laptop GPU, driver 595)

Setup:

- Scratch root `/media/jeremy/OrangeCream/pumas-agent-targets/ac035-trellis`,
  isolated like S5, with a debug `pumas-rpc` built from this branch.
- The runtime was installed through Pumas: `get_available_versions` listed
  `v0.8.1+cuda` first as "CUDA 13, recommended for this GPU", and
  `install_version` downloaded the publisher-verified 715 MB tarball. It took
  76 minutes on a slow link.
- The TRELLIS.2 Q8 weights came from the read-only library through the
  acceptance script's `link` phase.
  - Downloading them through `start_model_download_from_hf` ran at about
    300 KB/s, roughly 9 hours for 9.4 GB, so it was stopped.
  - A copy import through `import_model` (`repo_id` given) recorded no task:
    `model_type` was `llm`, and after `refetch_model_metadata_from_hf` it was
    `diffusion` with task `unknown`, although Hugging Face reports
    `pipeline_tag: image-to-3d`. Serving refuses a model without the
    image-to-3D task, so that route could not serve it. This is a finding
    for the library owner.

Two GPU sessions under `gpu.sh`. The input was the app icon
(`electron/build/icons/Pumas-Library_05.png`, 512×512 RGBA), because the S5
proof image had been removed.

| Check | Observed |
| --- | --- |
| Serve and discovery | The model loaded in 0.4 s. `mesh_generation` is available with `image` in and `mesh` out, the resolution, seed and image bounds, and `license` `{"declared":"other","model_card_file":"README.md"}`. |
| Streamed generation, seed 42, resolution 1024 | `completed` after 320.4 s with 59 progress events. The artifact is a `model/gltf-binary` of 9,875,336 bytes, read back with a matching SHA-256. |
| GLB | glTF 2.0, 1 mesh. 168,920 vertices and 286,928 faces, equal to the result. 0 boundary edges. PBR base-color and metallic-roughness textures (WebP). It has 3 position-welded components: the icon's separate shapes. The acceptance script's one-component check was written for the S5 goblin, so the script stopped there. |
| Memory reader | The artifact's facts record `runtime_rss_bytes` 2,911,891,456, read through the new reader. |
| Memory restart (second session, limit 1 GB) | A 512 generation took 40.7 s: 74,734 vertices and 144,122 faces, equal to the GLB. Resident memory was 1,232,244,736 bytes. Pumas logged "after a generation its resident memory is 1232244736 bytes, above the PUMAS_TRELLIS_MAX_RSS_BYTES limit" and restarted the server, PID 812130 → 812920. It was available again in 1.0 s. |
| Cancel | The stream was dropped after 18 events, at the first `shape SLAT` progress. The server restarted (PID 812920 → 813183) and was available again in 1.0 s. Artifacts stayed at 2 → 2. |
| Next request | 200 `mesh` in 41.6 s. |
| End state | No `trellis-server` left running. GPU used: 3.4–3.6 GB baseline (other users), peak 8.27 GB at 1024 and 5.74 GB at 512. |

## Not proven

- **No real generation on Windows (W5).** `trellis-server.exe` has not run on
  a Windows GPU. These remain unobserved there:
  - CUDA initialization with the bundled `cudart64_13.dll`;
  - the ready line and readiness;
  - stage-line progress parsing from a Windows log;
  - GLB output;
  - working-set growth against the default restart limit;
  - restart-as-cancel against the real server.
  The CI stub proves the owner's lifecycle around a process. It does not
  prove trellis.cpp's own behavior.
- **The Windows driver probe.** `nvcuda.dll` and its CUDA version check are
  not exercised against a real Windows driver.
- **The ROCm and Vulkan builds on Windows.** They depend on the host's HIP
  runtime or Vulkan loader. Upstream marks its Windows CUDA and ROCm builds
  `experimental`.
- **To close W5:** on a Windows machine with an NVIDIA GPU, run
  `scripts/acceptance/mesh_generation_acceptance.py`. Its `install` and
  `generate` phases use only the RPC and HTTP routes; the `Rpc` helper's
  `start_new_session`/`killpg` would need the Windows equivalents.
