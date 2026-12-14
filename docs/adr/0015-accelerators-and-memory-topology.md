# ADR 0015: Accelerators and memory topology

Status: Proposed (2026-12-14). Nothing in it is implemented. The work gets
its own implementation branch, `feat/memory-topology`, which merges to `main`
at each phase exit. It does not wait for the plugin system.

**The dependency is one-way.** [ADR 0014](https://github.com/MrScripty/Pumas-Library/pull/290)
(inference backend plugins, proposed in #290) depends on this ADR. Its
`variants[].accelerator`, `requires` and `placement.deviceSelection` take
their values from the vocabulary defined here, and it already defers unified
memory and non-NVIDIA placement to this ADR. This ADR does not depend on ADR
0014. Today's providers (llama.cpp, Torch, ONNX Runtime, Basalt, trellis.cpp)
consume the new device and memory model directly, through today's fit,
placement and install code.

On acceptance this ADR would amend [ADR 0009](0009-onnx-runtime-downloaded-runtime.md)
and [ADR 0010](0010-video-and-3d-modalities.md): ONNX Runtime's execution
provider and trellis.cpp's build choice read the device report.

Affected boundaries: `pumas-core` `system/` (`GpuMonitor`,
`ResourceTracker`), `platform/nvidia_driver.rs`, `trellis_cpp_distribution.rs`,
`serving/run_options.rs`, `runtime_profiles/launch_specs.rs`,
`api/state_runtime_profiles.rs`, `platform/child_environment.rs`,
`models/responses.rs`, `network/github.rs`; `pumas-app-manager`'s installers
and `torch_alternatives.rs`; `pumas-uniffi`'s resource records;
`torch-server/device_manager.py`; the frontend `MemoryBand.tsx`.

## Summary

Pumas knows one kind of accelerator: an NVIDIA GPU with its own memory, read
through `nvidia-smi`. This ADR makes accelerators and memory vendor-neutral,
so runtimes, placement and the "will it fit" estimate also work on
unified-memory machines, AMD and Intel GPUs, and other accelerators.

1. **Device model.** The host report lists memory pools and devices. A
   unified-memory GPU draws from the host pool up to a limit; every byte of
   a fit estimate is charged to exactly one pool.
2. **Detection** is a set of probes behind the existing `GpuMonitor` seam,
   each reporting facts or `unavailable` with a reason. SDK-free sources
   come first. There is no list of card models.
3. **Builds are matched** to the backends detected devices support, with a
   reason for every build not offered. Vulkan is the broad fallback.
4. **Device selection is per backend.** A launch sets only its own
   backend's variable.
5. **Telemetry is additive.** Devices, pools and topology are new fields;
   existing fields keep their meaning.
6. **Recognised is not verified.** Probes, backends and builds carry their
   evidence, shown in the GUI, never blocking.
7. **Observations are point-in-time,** because other software allocates GPU
   memory at any moment.

Priority, set by the owner: (1) unified memory on Apple Silicon; (2) unified
memory elsewhere, chiefly AMD Ryzen AI APUs; (3) AMD discrete GPUs; (4) Intel
GPUs and Chinese accelerators, by declaration. A foundation phase moving
NVIDIA onto the model comes first. The owner has NVIDIA hardware only, so
every other combination starts without hardware evidence.

## Context

### What exists today

- **One monitor.** `GpuMonitor` has one real implementation,
  `NvidiaSmiMonitor`; `create_gpu_monitor` falls back to `NoOpGpuMonitor`
  when `nvidia-smi` is missing or the `gpu-monitor` feature is off. The
  status bar and the run-options fit both read `get_gpu_info`, which parses
  only the first output line (`gpu.rs`, `api/serving.rs`), so a multi-GPU
  host is seen as its first GPU. Only llama.cpp's placement reads every GPU
  (`get_devices`).
- **Zero means two things.** The monitor returns zeros for "no GPU" and for
  a failed read, so `api/serving.rs` treats zero GPU memory as unknown.
- **Unified NVIDIA machines vanish.** On DGX Spark, `nvidia-smi` shows
  "Memory-Usage: Not Supported" because the GPU has no dedicated framebuffer
  [N3]. `parse_device_memory` skips such a line, so the GPU is not reported.
- **One RAM pool and one VRAM pool.** `FreeMemoryObservation` has
  `ram_*_bytes` and `vram_*_bytes`; RAM free is total minus used from a
  cached `sysinfo` sample. On a Mac there is no VRAM reading, so `gpu`
  placements are `unknown` and `hybrid` charges everything to RAM. The Torch
  sidecar reports its `mps` device with the host's RAM (`device_manager.py`),
  a second view of the same memory.
- **CUDA syntax goes to every vendor.** `apply_device_visibility_env`
  (`launch_specs.rs`) and `apply_device_visibility_override_env`
  (`state_runtime_profiles.rs`) copy one `device_id`, an NVIDIA index in PCI
  order or a `GPU-` UUID, into `CUDA_VISIBLE_DEVICES`,
  `HIP_VISIBLE_DEVICES` and `ROCR_VISIBLE_DEVICES`. ROCm documents indices
  only for `HIP_VISIBLE_DEVICES` [A3]. Basalt's per-model device override
  sets `CUDA_VISIBLE_DEVICES` only. `visible_devices` parses CUDA's syntax.
  The child environment already passes the ROCm, Level Zero and Vulkan
  variables (`child_environment.rs`).
- **Host GPU facts are probed in four places.** `nvidia_driver.rs` (CUDA
  driver version, compute capability); trellis.cpp's `HostGpu` (that plus
  `/dev/kfd`); Torch's `pci_display_vendors` (`torch_alternatives.rs`,
  sysfs PCI display-class vendor IDs, reported as `detected_gpu_vendors`);
  and the Torch sidecar (`cuda:N`, `mps`).
- **Build lists span vendors; matching is partial.** The llama.cpp
  classifier (`network/github.rs`) lists CPU, Metal, Vulkan, ROCm, CUDA
  12/13, HIP (Windows) and SYCL archives in a fixed order and drops flavours
  it does not know, such as upstream's OpenVINO builds [L2]. trellis.cpp
  picks among `cuda`, `cuda12`, `rocm` and `vulkan` with `HostGpu`. Torch
  hides `cu*` builds without an NVIDIA device and `rocm*` builds without an
  AMD one. ONNX Runtime offers CPU, CUDA and CoreML (ADR 0009).
- **The GUI** draws RAM and, when `gpu.memory_total > 0`, one VRAM bar.

### Constraints

- The host has one NVIDIA GPU, shared with other projects' agents, which
  load and free memory without notice.
- The owner has no Mac, AMD, Intel or other accelerator hardware. Intel Macs
  are never supported.
- GPU drivers and host memory settings belong to the host. Pumas detects and
  explains them; it never installs or changes them.
- API changes are additive, consumers ignore unknown fields and values, and
  every refusal carries a reason. Runtimes are not pinned.

## Decision

### 1. Device model

The **host accelerator report** is one observation:

```json
{
  "observedAt": "2026-12-14T10:00:00Z",
  "topology": "discrete",
  "host": {"glibc": "2.39", "wsl": false},
  "pools": [
    {"id": "host", "kind": "host", "totalBytes": 137438953472, "freeBytes": 91268055040},
    {"id": "local:pci:0000:01:00.0", "kind": "device_local",
     "totalBytes": 34190917632, "freeBytes": 30064771072}
  ],
  "devices": [
    {"id": "pci:0000:01:00.0", "vendor": "nvidia", "name": "NVIDIA GeForce RTX 5090",
     "identity": {"pciBusId": "0000:01:00.0", "uuid": "GPU-..."},
     "backends": [{"api": "cuda", "ordinal": 0, "facts": {"computeCapability": "12.0"}}],
     "memory": [{"pool": "local:pci:0000:01:00.0", "role": "local"}],
     "sources": ["nvidia-smi"], "evidence": "hardware"}
  ],
  "unavailable": [{"probe": "amdgpu-sysfs", "reason": "no amdgpu device under /sys/class/drm"}]
}
```

- **Vendor** is an open string (`nvidia`, `amd`, `intel`, `apple`,
  `mthreads`, `huawei`, ...), from the PCI vendor ID where there is one.
- **Backend API** is ADR 0014's `accelerator` value: `cuda`, `rocm` (HIP),
  `metal`, `vulkan`, `sycl` (Level Zero), `musa`, `cann`, `cpu`, or another
  value a probe declares (`bang` for Cambricon). `ordinal` is the device's
  position in that backend's own enumeration, when a probe can establish it.
  Device `facts` and `host` facts are what ADR 0014's `requires` keys test
  (`cudaDriverMajor`, `computeCapability`, `glibc`, `wsl`).
- **Identity** is the most stable identifier available: PCI address, vendor
  UUID, Windows adapter LUID, then Metal `registryID`. Probes that see one
  device merge on it. Profiles store the device `id` in a new
  `accelerator_id` field; the existing `device_id` is kept unchanged, so an
  older Pumas reading the profile still launches as before.
- **Memory** is a list of pool references with a role:
  - `local`: memory only this device uses (a discrete GPU's VRAM, an APU's
    firmware carve-out, Ascend HBM);
  - `shared`: the device allocates from the host pool, up to `limitBytes`.
- **Topology**: `discrete` (local roles only), `unified` (every accelerator
  has a shared role, with or without a small carve-out, as on an APU),
  `mixed` (both kinds present), or `none`.

**No double counting.** Each pool is counted once. Bytes a device takes
through a shared role are charged to the host pool and checked against the
device's limit; they are never also free device memory. The host's "used"
already includes them, so the GUI never adds a device's shared use on top.
On a device with no local pool, `gpu`, `hybrid` and `cpu` draw from one
pool, so `hybrid` frees nothing and the estimate says so.

### 2. Detection

`GpuMonitor` becomes `AcceleratorProbe`, one implementation per source. A
probe returns the devices and pools it sees, or `unavailable` with a reason
("`amd-smi` not on PATH", "no Metal device", "parse failed at line 3"). The
report merges probes by identity. A missing source is a reason, never a
silent zero.

Sources, in order of preference:

1. **System sources that need no vendor SDK**: Linux sysfs and DRM queries
   (reusing Torch's PCI scan), Windows DXGI, macOS `sysctl` and Metal.
2. **Vendor tools that add facts** (UUIDs, per-process memory, accelerators
   without a DRM device), run only when on `PATH`, with a timeout, through
   the owned child environment. Pumas never installs them.
3. **Runtime self-reports** after install (llama-server `--list-devices`
   [L3], Torch's device list) enrich the report for that runtime.

Each parser is a small module with fixtures built from the vendor's
documented output. Which probes exist is code; which devices exist is
discovered.

| Vendor / kind | System source | Vendor tool | Backends |
| --- | --- | --- | --- |
| NVIDIA discrete | sysfs PCI; DXGI | `nvidia-smi` [N1], NVML [N2] | `cuda`, `vulkan` |
| NVIDIA unified (DGX Spark, Jetson) | `/proc/meminfo` [N3] | `nvidia-smi` without memory [N3]; `tegrastats` [N5] | `cuda` |
| Apple Silicon | `sysctl hw.memsize` [P2]; Metal [P1] | none | `metal` |
| AMD discrete | amdgpu sysfs `mem_info_vram_*`, `unique_id` [A1]; DXGI | `amd-smi --json` [A2] | `rocm`, `vulkan` |
| AMD APU (Ryzen AI) | sysfs `mem_info_vram_*`, `mem_info_gtt_*` [A1]; DXGI UMA [W1]–[W3] | `amd-smi` | `rocm`, `vulkan` |
| Intel Arc, Intel iGPU | xe `DRM_XE_DEVICE_QUERY_MEM_REGIONS` [I4]; DXGI | `xpu-smi -j` [I1]; Level Zero Sysman [I3] | `sycl`, `vulkan` |
| Moore Threads | sysfs PCI | `mthreads-gmi` [C1] | `musa` |
| Huawei Ascend | sysfs PCI | `npu-smi info` [C2] | `cann` |
| Cambricon | sysfs PCI | `cnmon` [C4] | `bang` |
| Hygon DCU | sysfs PCI | `hy-smi` [C5] | `rocm` (DTK) |

Biren, Iluvatar CoreX, MetaX, Kunlunxin and Enflame publish comparable tools
[C6] and are admitted the same way when a runtime needs them. Intel and
Kunlunxin both ship a tool named `xpu-smi`, so a probe checks the vendor
before parsing.

Limits found while verifying:

- DXGI `CurrentUsage` [W2] and Vulkan `heapUsage` [V1] are the calling
  process's own use, not the device's. For non-NVIDIA GPUs on Windows,
  device-wide use has no cited source yet; the probe reports the OS budget
  and marks device-wide use `unavailable`.
- The Linux xe driver has no sysfs VRAM file; its query ioctl is the
  supported route [I4].

### 3. Unified memory

**Apple Silicon** (priority 1). One `metal` device with a shared role.

- Host total from `hw.memsize` [P2]. Free from the OS's available memory
  through `sysinfo`, read fresh (today's fit uses total minus used from a
  cached sample).
- GPU limit from `recommendedMaxWorkingSetSize`, "how much memory ... this
  GPU device can allocate without affecting its runtime performance"; GPU
  use from `currentAllocatedSize`; `hasUnifiedMemory` confirms the topology
  [P1].
- Live pressure from the documented memory-pressure dispatch source [P3]. A
  warning or critical event refreshes the report and marks the host pool as
  under pressure in the fit. Undocumented counters are not used.
- `sysctl iogpu.wired_limit_mb` raises the limit, as MLX documents [P4]. It
  is a host setting: Pumas reads the resulting limit and may name the
  setting in a refusal, but never changes it.
- llama.cpp's Metal build and Torch's MPS use this now; an MLX runtime later.
  The sidecar's `mps` device maps onto the host pool, not a second pool.

**Other unified memory** (priority 2), chiefly AMD Ryzen AI APUs (Strix
Point, Strix Halo):

- **Linux.** `mem_info_vram_*` and `mem_info_gtt_*` give the VRAM and GTT
  sizes in bytes [A1]. On an APU the VRAM is the BIOS reservation, which AMD
  recommends keeping small, and GTT is system memory the GPU may map; its
  limit defaults to about half of RAM and is raised through the TTM
  `pages_limit` parameter [A4]. The amdgpu `gttsize` parameter is deprecated
  [A5]. The VRAM becomes a `local` pool and GTT a shared role with
  `limitBytes = mem_info_gtt_total`. Pumas reads the effective values and
  never sets them.
- **Windows.** `DedicatedVideoMemory` is memory not shared with the CPU, and
  `SharedSystemMemory` the most system memory the adapter may use [W1].
  Windows computes the maximum shared memory as
  `MIN(80%, MAX(total − 16 GB, 50%))` of RAM minus dedicated system memory
  [W4], so it is read, not assumed. D3D12's `UMA` flag identifies a unified
  adapter, and on one the local segment group is system memory [W3], so the
  probe never adds local and non-local together.
- **NVIDIA DGX Spark and Jetson.** The NVIDIA probe keeps a GPU whose memory
  is "Not Supported" and gives it a shared role on the host pool. NVIDIA
  notes that `cudaMemGetInfo` ignores reclaimable memory and suggests
  estimating from `/proc/meminfo` [N3].
- **Fit.** The estimate fills the local pool first when the runtime places
  weights there, then the host pool within the shared limit. It names the
  limit that failed ("GTT limit 64 GB", "Metal working set 96 GB") and the
  host setting that raises it, where there is one.
- The AMD XDNA NPU is a separate accelerator with its own driver [A6]. It is
  not a GPU memory pool and is out of scope for fit.

### 4. Build selection

Today's selectors read the report instead of probing for themselves:

- **llama.cpp.** Each archive flavour maps to a backend: `metal`; `cuda-*`
  → `cuda`; `rocm` and Windows `hip` → `rocm`; `sycl*` → `sycl`; `vulkan`;
  `openvino` and `opencl` once listed. Builds whose backend a device reports
  come first; the others stay listed with a reason ("needs `rocm`; no device
  reports it"). Upstream publishes archives for CPU, Metal, Vulkan, CUDA,
  ROCm, SYCL, OpenVINO and OpenCL (Adreno), but none for MUSA or CANN, which
  need a source build [L1], [L2].
- **trellis.cpp.** `HostGpu::recommended_build` becomes the same matching.
- **ONNX Runtime.** CUDA builds need a `cuda` device; CoreML a `metal` one.
- **Torch.** `cu*` → `cuda`, `rocm*` → `rocm`, `xpu` → `sycl` (Intel's
  official wheels, labelled prototype [I5]), and an MPS-capable macOS build
  → `metal`. `detected_gpu_vendors` keeps its meaning, now derived from the
  report. Builds hidden today are listed with their reason instead, in an
  additive field.
- **Override.** An unmatched build can still be installed after a
  confirmation, because detection can be wrong.
- **Vulkan** matches any GPU whose driver exposes it, including vendors with
  no dedicated build.

When ADR 0014's manifests land, these mappings become each manifest's
`variants` and are matched by the same code against the same report; the
manifest's order replaces the fixed order.

### 5. Device visibility and placement

Each backend has one default visibility entry, defined with the vocabulary:

| Backend | Variable | Id form |
| --- | --- | --- |
| `cuda` | `CUDA_VISIBLE_DEVICES`, with `CUDA_DEVICE_ORDER=PCI_BUS_ID` | UUID or PCI-order index [N4] |
| `rocm` | `HIP_VISIBLE_DEVICES` (`ROCR_VISIBLE_DEVICES` also takes UUIDs) | index [A3] |
| `sycl` | `ONEAPI_DEVICE_SELECTOR`; `ZE_AFFINITY_MASK` for plain Level Zero | `level_zero:<n>` [I6]; `<n>` [I2] |
| `musa` | `MUSA_VISIBLE_DEVICES` | index [C1] |
| `cann` | `ASCEND_RT_VISIBLE_DEVICES` (marked trial-use) | index [C3] |
| `bang` | `MLU_VISIBLE_DEVICES` | index [C4] |
| `vulkan` | none common; llama.cpp reads `GGML_VK_VISIBLE_DEVICES` [V2] | index |
| `metal`, `cpu` | none | — |

- A launch sets only the entry of the backend its build uses; CPU mode sets
  it empty. No launch writes another vendor's variable, which ends today's
  three-variable copy. Phase 4 adds the new variables to the child
  environment's allowlist.
- An ADR 0014 manifest's `placement.deviceSelection` names the entry it
  uses, or declares its own variable or a flag (llama-server `--device`
  [L3]). A vendor may do the same where its documentation differs.
- A backend whose ordinal order no probe establishes refuses a
  specific-device request with that reason, as `visible_devices` does for
  CUDA today.

**Placement and fit** read pools:

- `gpu` and `specific_device` charge the selected device's local pool, then
  the host pool within its shared limit. `hybrid` splits between local and
  host pools; with no local pool it equals `gpu`.
- Multi-device placement (`tensor_split`) sums only selected devices that
  list the build's backend. A CUDA build sees the NVIDIA devices; a Vulkan
  build may see all.
- `PlacementFit` keeps its values. `PlacementEstimate` gains `pool`, naming
  the pool or limit that did not fit. A shared limit reports as
  `exceeds_gpu_memory` with the limit in the reason.

### 6. Telemetry and GUI

Additive in the JSON contract:

- `SystemResources` gains `accelerators` (devices with live memory,
  utilization and evidence) and `topology`.
- `FreeMemoryObservation`, which `ModelRunOptions.memory` already carries,
  gains `pools`.
- Existing fields keep their meaning: `gpu` and `vram_*` stay the first
  discrete GPU, as today. On a host without one they are zero and `null`, so
  an old client shows RAM only instead of counting unified memory twice.
- `SystemResources` derives `Deserialize`, so the new fields take
  `#[serde(default)]`. It also derives `uniffi::Record` under the `uniffi`
  feature, so every new field type derives its UniFFI record or enum. The
  native binding's own `FfiSystemResources` mirror is unchanged; it gains a
  separate function for the report.

The memory band shows one "Memory" bar with a GPU-limit marker on a unified
host, and RAM plus one bar per GPU otherwise. A device whose memory is
unavailable shows the reason, not an empty bar.

### 7. Evidence

For builds, ADR 0014's `qualification` carries the claim: `qualified` needs
hardware evidence, and `unverified` means CI evidence only. Until manifests
exist, today's providers record the same two values for their builds. Probes
and backends carry `evidence`:

| Evidence | Meaning | GUI label |
| --- | --- | --- |
| `hardware` | Run on real hardware of that kind; names device, date and report. | "Verified on <device>" |
| `ci` | Exercised in CI or against recorded fixtures only. | "Not yet verified on real hardware" |
| `declared` | Known from vendor documentation only. | "Recognised; not tested" |

None of these blocks or pins anything.

CI can cover every parser (fixtures on Linux runners) and Windows DXGI calls
(against the runner's adapter). GitHub's arm64 macOS runners (`macos-latest`,
`macos-15`, `macos-26`) are virtual machines [G1]: Metal returns an "Apple
Paravirtual device" [G2], MPS cannot run there [G3], and llama.cpp and MLX
run real Metal tests on self-hosted Macs [G4]. So macOS CI proves that the
probe runs and reads `hw.memsize`, the Metal properties and pressure events,
and that llama.cpp's Metal build and Torch install and hand-shake. The
working-set value it reads is a paravirtual device's. Metal inference, real
limits, AMD, Intel and every Chinese accelerator need hardware owners.

### 8. Shared GPUs

- Every report carries `observedAt`; the GUI shows its age.
- The run-options estimate reads a fresh report, not the 2-second cache.
  Launch planning reads another just before launch and refuses with
  `insufficient_memory` and both numbers when free memory has fallen.
- No consumer computes free memory as a cached total minus Pumas's own use.
- A unified pool is shared with every application, so its fit uses the
  pool's free memory now, not the GPU limit alone.

## Rollout

On `feat/memory-topology`, merged to `main` at each exit. No phase removes or
changes an existing field.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 0. Foundation | Report types; `AcceleratorProbe`; `nvidia-smi` and sysfs PCI probes, merged by identity; `nvidia_driver`, `HostGpu` and Torch's vendor scan read the report; build matching with reasons and the confirmed override; per-backend visibility; `accelerator_id`; fresh reads for fit and a launch-time recheck in the llama.cpp and Basalt planners; additive fields; evidence. | Existing resource, observation and run-options fields unchanged on this host (contract fixture). A multi-GPU fixture shows every GPU in status and fit. A CPU launch sets no other vendor's variable. An older profile round-trips unchanged. NVIDIA evidence `hardware`. |
| 1. Apple Silicon | macOS probe (`hw.memsize`, Metal working set and allocation, pressure events); shared-pool fit; unified memory band; `mps` on the host pool; llama.cpp Metal and Torch MPS read it. | Property test: no estimate charges a byte to two pools, over every topology. macOS arm64 CI runs the probe and the llama.cpp Metal and Torch installs. Evidence `ci`. |
| 2. Other unified memory | amdgpu VRAM plus GTT; Windows DXGI probe with the UMA rule; NVIDIA "Not Supported" memory as shared (if in scope, question 2). | Fixtures for an APU on Linux and Windows; the estimate names the failing limit. Evidence `ci`. |
| 3. AMD discrete | amdgpu sysfs and `amd-smi`; `rocm` and `vulkan` matching for llama.cpp, trellis.cpp and Torch. | Fixtures for AMD-only and mixed AMD/NVIDIA hosts give the expected builds and reasons. Evidence `ci`. |
| 4. Intel and other accelerators | Intel Arc and iGPU (xe query, `xpu-smi`, `sycl`, Torch `xpu`); MUSA, CANN, Cambricon, Hygon and others as runtimes ask; their variables in the child environment. | Each lands with a documented-output fixture and evidence `declared` or `ci`. |

When ADR 0014's manifests land (its phase 3), build matching and visibility
read `variants` and `deviceSelection` from them. This branch needs no change
for that.

## Alternatives considered

- **Add vendors as special cases.** Rejected: that path produced four host
  probes and CUDA ids sent to HIP.
- **Vulkan as the only source.** Rejected: it needs a Vulkan driver, its
  usage is per process [V1], it gives no CUDA or ROCm ordinals, and some
  accelerators have no Vulkan. Kept as one probe.
- **Ask the runtime.** Fit and build choice are needed before install. Kept
  as enrichment.
- **Report unified memory as VRAM.** Rejected: the same bytes would count as
  free RAM and free VRAM.
- **A table of known cards and memory sizes.** Rejected: discovery only.
- **Wait for the plugin system.** Rejected by the owner.

## Consequences

- Adding an accelerator takes a probe parser with fixtures, a backend entry
  and build mappings; serving, gateway and frontend do not change.
- Most combinations ship as "not yet verified on real hardware", and release
  notes must claim no more than the evidence.
- Without vendor tools a host has fewer facts (no per-process memory), not a
  failure.

## Open questions for the owner

1. The request mentioned "xiami accelerators". Which vendor was meant:
   Huawei Ascend, Cambricon, Hygon, Xiaomi, or another? Any of them fits by
   declaration in phase 4; the answer sets which comes first. (Xiaomi
   announced an AI chip, the XRING O100, in August 2026; no public SDK was
   found [C7].)
2. Are Linux unified-memory NVIDIA machines (DGX Spark, Jetson) in scope for
   phase 2?
3. Who can provide hardware evidence for Mac, AMD and Intel? Would a
   self-hosted Apple Silicon runner be acceptable, as llama.cpp and MLX use?
4. Should a user be able to override detection (name a device or backend the
   probes missed), shown as an override?
5. Windows has no cited source for device-wide memory use on non-NVIDIA
   GPUs. Accept the OS budget, labelled, or research further first?
6. NPUs (AMD XDNA, Intel NPU, Apple Neural Engine): out of scope here
   (recommended)?

## References

Read 2026-12-14.

- [N1] https://docs.nvidia.com/deploy/nvidia-smi/index.html
- [N2] https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceQueries.html
- [N3] https://docs.nvidia.com/dgx/dgx-spark/known-issues.html
- [N4] https://docs.nvidia.com/cuda/cuda-programming-guide/05-appendices/environment-variables.html
- [N5] https://docs.nvidia.com/cuda/cuda-for-tegra-appnote/index.html
- [P1] https://developer.apple.com/documentation/metal/mtldevice
- [P2] https://github.com/apple/darwin-xnu/blob/main/bsd/sys/sysctl.h
- [P3] https://developer.apple.com/documentation/dispatch/dispatchsource/makememorypressuresource(eventmask:queue:)
- [P4] https://ml-explore.github.io/mlx/build/html/python/_autosummary/mlx.core.set_wired_limit.html
- [A1] https://docs.kernel.org/gpu/amdgpu/driver-misc.html
- [A2] https://rocm.docs.amd.com/projects/amdsmi/en/latest/how-to/amdsmi-cli-tool.html
- [A3] https://rocm.docs.amd.com/en/develop/reference/system-optimization/gpu-isolation.html
- [A4] https://rocm.docs.amd.com/en/latest/reference/system-optimization/rdna3-5.html
- [A5] https://docs.kernel.org/gpu/amdgpu/module-parameters.html
- [A6] https://docs.kernel.org/accel/amdxdna/amdnpu.html
- [W1] https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_adapter_desc
- [W2] https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/ns-dxgi1_4-dxgi_query_video_memory_info
- [W3] https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ne-d3d12-d3d12_memory_pool
- [W4] https://learn.microsoft.com/en-us/windows-hardware/drivers/display/calculating-graphics-memory
- [I1] https://github.com/intel/xpumanager
- [I2] https://oneapi-src.github.io/level-zero-spec/level-zero/latest/core/PROG.html
- [I3] https://oneapi-src.github.io/level-zero-spec/level-zero/1.11/sysman/api.html
- [I4] https://github.com/torvalds/linux/blob/master/include/uapi/drm/xe_drm.h
- [I5] https://docs.pytorch.org/docs/2.15/notes/get_start_xpu.html
- [I6] https://intel.github.io/llvm/EnvironmentVariables.html
- [V1] https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceMemoryBudgetPropertiesEXT.html
- [V2] https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-vulkan/ggml-vulkan.cpp
- [L1] https://github.com/ggml-org/llama.cpp/blob/master/docs/build.md
- [L2] https://github.com/ggml-org/llama.cpp/releases
- [L3] https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
- [C1] https://github.com/MooreThreads/tutorial_on_musa/blob/master/FAQ/environment_FAQ.md
- [C2] https://github.com/Ascend/pytorch/blob/master/docs/en/developer_notes/memory_management/memory_faq.md
- [C3] https://www.hiascend.com/doc_center/source/en/CANNCommunityEdition/910/maintenref/envvar/envref_07_0028.html
- [C4] https://github.com/Cambricon/torch_mlu/blob/master/torch_mlu/mlu/device.py
- [C5] https://github.com/HYGON-AI/inference-cookbook-das/blob/main/docs/troubleshooting/common-issues.md
- [C6] https://github.com/BIRENSUPA/sglang-supa, https://github.com/Deep-Spark/DeepSparkHub,
  https://github.com/MetaX-MACA/vLLM-metax, https://github.com/baidu/vLLM-Kunlun,
  https://github.com/EnflameTechnology/vllm-gcu
- [C7] https://www.news.cn/finance/20260825/fd5eb2e3b382445497caf5375921a739/c.html
- [G1] https://docs.github.com/en/actions/reference/runners/github-hosted-runners
- [G2] https://github.com/pytorch/pytorch/pull/111576
- [G3] https://github.com/pytorch/pytorch/issues/125197
- [G4] https://github.com/ggml-org/llama.cpp/blob/master/.github/workflows/build-apple.yml,
  https://github.com/ml-explore/mlx/blob/main/.github/workflows/build_and_test.yml
