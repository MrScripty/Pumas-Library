# ADR 0015: Accelerators and memory topology

Status: Proposed (2026-12-14). Owner answers of 2026-12-14 are included.
Nothing in it is implemented. The work gets its own implementation branch,
`feat/memory-topology`, which merges to `main` at each phase exit. It does
not wait for the plugin system.

## Summary

Pumas knows one kind of accelerator: an NVIDIA GPU with its own memory, read
through `nvidia-smi`. This ADR makes accelerators and memory vendor-neutral,
so runtimes, placement and the "will it fit" estimate also work on
unified-memory machines, AMD and Intel GPUs, NPUs and other accelerators.

The host report lists memory pools and devices (GPUs, NPUs, other
accelerators), found by probes that each report facts or a reason. A
unified-memory device draws from the host pool up to a limit, and every byte
of a fit estimate is charged to exactly one pool. A device that is present
but unusable is reported with its reason and host-owned guidance. Builds are
matched to detected backends, device selection is per backend, the API change
is additive, evidence is recorded rather than shown as a label, and every
observation is point-in-time.

Priority, set by the owner: (1) unified memory on Apple Silicon; (2) unified
memory elsewhere: AMD Ryzen AI APUs, NVIDIA DGX Spark and Jetson; (3) AMD
discrete GPUs; (4) Intel GPUs and NPUs, Huawei Ascend and other Chinese
accelerators, by declaration. A foundation phase comes first: NVIDIA moves
onto the model, and NPU detection reports the owner's Intel NPU as present
but not accessible.

## Relation to other ADRs

**The dependency is one-way.** [ADR 0014](https://github.com/MrScripty/Pumas-Library/pull/290)
(inference backend plugins, proposed in #290) depends on this ADR: it defers
fit and placement on unified memory, non-NVIDIA accelerators and CPU variants
to it. This ADR does not depend on ADR 0014. Today's providers (llama.cpp,
Ollama, Torch, ONNX Runtime, Basalt, trellis.cpp) consume the new device and memory
model directly, through today's fit, placement and install code.

On acceptance this ADR would amend:

- [ADR 0009](0009-onnx-runtime-downloaded-runtime.md) and
  [ADR 0010](0010-video-and-3d-modalities.md): ONNX Runtime's execution
  provider and trellis.cpp's build choice read the device report;
- ADR 0014:
  - `variants[].accelerator` and `placement.controls[].accelerators` take
    this ADR's backend values. An asset key such as `linux-x86_64+cuda12`
    keeps `cuda12` as a build name, matched as backend `cuda`.
  - `requires` keys read this report: `cudaDriverMajor` and
    `computeCapability` from device `facts` (`cuda_driver_major`,
    `compute_capability`), `cpuFeatures` and `glibc` from `host`. Each key
    maps to one fact; numbers and versions compare numerically, lists by
    membership.
  - GPU facts may also come from the CUDA driver library and sysfs PCI,
    which DGX Spark and Jetson need, not only from `nvidia-smi` and NVML.
  - `deviceSelection` gains `{"kind": "backend"}`, which applies this ADR's
    entry for the variant's backend (section 6).
  - The accelerator set is section 1's closed vocabulary, each value with a
    class. A build that needs several backends (an Ollama install, Torch's
    macOS build) is several variants sharing one asset.
  - Placement reads this ADR's pools instead of `FreeMemoryObservation`, and
    CPU variants get the host-pool fit (section 6) instead of no fit check.
  - For "requires an observed device of that kind", a `not_accessible`
    device counts for install, with its reasons shown; launch refuses it
    (section 5).

Affected boundaries: `pumas-core` `system/` (`GpuMonitor`,
`ResourceTracker`), `platform/nvidia_driver.rs`, `trellis_cpp_distribution.rs`,
`serving/run_options.rs`, `runtime_profiles/launch_specs.rs`,
`api/state_runtime_profiles.rs`, `platform/child_environment.rs`,
`models/responses.rs`, `network/github.rs`; `pumas-app-manager`'s installers
and `torch_alternatives.rs`; `pumas-uniffi`'s resource records;
`torch-server/device_manager.py`; the frontend `MemoryBand.tsx`.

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
- **Host GPU facts are probed in four places.** `nvidia_driver.rs` (CUDA
  driver version, compute capability); trellis.cpp's `HostGpu` (compute
  capabilities and `/dev/kfd`); Torch's `pci_display_vendors` (`torch_alternatives.rs`,
  sysfs PCI display-class vendor IDs, reported as `detected_gpu_vendors`);
  and the Torch sidecar (`cuda:N`, `mps`). No code looks for NPUs.
- **Build lists span vendors; matching is partial.** The llama.cpp
  classifier (`network/github.rs`) lists CPU, Metal, Vulkan, ROCm, CUDA
  12/13, HIP (Windows) and SYCL archives in a fixed order and drops flavours
  it does not know, such as upstream's OpenVINO builds [L2]. trellis.cpp
  picks among `cuda`, `cuda12`, `rocm` and `vulkan` with `HostGpu`. Torch
  hides `cu*` builds without an NVIDIA device and `rocm*` builds without an
  AMD one. ONNX Runtime offers CPU, CUDA and CoreML (ADR 0009).
- **The GUI** draws RAM and, when `gpu.memory_total > 0`, one VRAM bar.
- **The owner's host** has a discrete NVIDIA RTX 5090 Laptop GPU, an Intel
  Arrow Lake integrated GPU (PCI `8086:7d67`, driver `i915`, render node
  usable by the user, Mesa's Vulkan driver installed) and an Intel Arrow
  Lake NPU (PCI `8086:ad1d`). Checked read-only on 2026-12-14: `intel_vpu` is
  loaded, `/dev/accel/accel0` exists as `root:render 0660`, and the NPU
  firmware is present. The user is not in the `render` group and no
  user-space Level Zero NPU driver is installed, so no application can use
  it yet.

### Constraints

- The NVIDIA GPU is shared with other projects' agents, which load and free
  memory without notice.
- There is no local Mac, AMD, Ascend or other accelerator hardware. Intel
  Macs are never supported.
- Drivers, device permissions, group membership and host memory settings
  belong to the host. Pumas detects and explains them, and may link to the
  vendor's instructions; it never installs or changes any of them. Later
  sections rely on this rule without repeating it.
- API changes are additive, consumers ignore unknown fields and values, and
  every refusal carries a reason. Runtimes are not pinned.

## Decision

### 1. Device model

The **host accelerator report** is one observation. This one is the owner's
host (free figures illustrative). Contract fields are snake_case, like the
existing resource types:

```json
{
  "observed_at": "2026-12-14T10:00:00Z",
  "topology": "mixed",
  "host": {"glibc": "2.39", "cpu_features": ["avx2"], "wsl": false},
  "pools": [
    {"id": "host", "kind": "host", "total_bytes": 66815025152, "free_bytes": 41000000000},
    {"id": "local:pci:0000:02:00.0", "kind": "device_local",
     "total_bytes": 25651314688, "free_bytes": 22000000000}
  ],
  "devices": [
    {"id": "pci:0000:02:00.0", "kind": "gpu", "vendor": "nvidia",
     "name": "NVIDIA GeForce RTX 5090 Laptop GPU",
     "identity": {"pci_bus_id": "0000:02:00.0", "uuid": "GPU-..."},
     "integrated": false,
     "backends": [{"api": "cuda", "ordinal": 0,
                   "facts": {"cuda_driver_major": "13", "compute_capability": "12.0"}},
                  {"api": "vulkan"}],
     "memory": [{"pool": "local:pci:0000:02:00.0", "role": "local"}],
     "access": {"state": "accessible"}, "sources": ["nvidia-smi", "sysfs-pci", "vulkan"]},
    {"id": "pci:0000:00:02.0", "kind": "gpu", "vendor": "intel",
     "name": "Intel Graphics (Arrow Lake-S)", "driver": "i915", "integrated": true,
     "backends": [{"api": "vulkan"}],
     "memory": [{"pool": "host", "role": "shared"}],
     "access": {"state": "accessible"}, "sources": ["sysfs-pci", "vulkan"]},
    {"id": "pci:0000:00:0b.0", "kind": "npu", "vendor": "intel", "name": "Intel NPU (8086:ad1d)",
     "driver": "intel_vpu", "node": "/dev/accel/accel0",
     "backends": [{"api": "openvino"}],
     "memory": [{"pool": "host", "role": "shared"}],
     "access": {"state": "not_accessible",
       "reasons": [
         {"code": "permission", "detail": "/dev/accel/accel0 is root:render 0660 and this user is not in group render"},
         {"code": "user_space_driver_missing", "detail": "the Level Zero NPU driver (libze_intel_npu.so.1) is not installed"}],
       "guidance": "https://github.com/intel/linux-npu-driver"},
     "sources": ["sysfs-accel"]}
  ],
  "unavailable": [{"probe": "amdgpu-sysfs", "reason": "no amdgpu device under /sys/class/drm"}]
}
```

- **Kind** is `gpu`, `npu` (including Huawei Ascend) or `accelerator`
  (cards that are neither, such as Cambricon's).
- **Vendor** is an open string (`nvidia`, `amd`, `intel`, `apple`, `huawei`,
  `mthreads`, ...), from the PCI vendor ID where there is one.
- **Backend API** is ADR 0014's `accelerator` value, from a closed set that
  grows only by a change to this ADR. GPU class: `cuda`, `rocm` (HIP),
  `metal`, `vulkan`, `sycl` (Level Zero), `musa`. NPU class: `xdna` (XRT),
  `cann`. Accelerator class: `bang` (Cambricon). `openvino` and `coreml`
  take the class of the device they target (OpenVINO's `CPU`, `GPU`, `NPU`;
  Core ML's compute units). `cpu` is a host backend, always present. A build
  may need several backends: one Ollama install carries several GPU
  runners. `ordinal` is the device's position in that backend's
  enumeration, when a probe can establish it. `facts` is a string map, so
  UniFFI can carry it: device facts such as the driver's CUDA major version
  and compute capability, which ADR 0014's `requires` keys test. `host`
  carries `glibc` and `cpu_features` for `requires`, and `wsl`, which ADR
  0014 uses for notes only, never as a requirement.
- **Identity** is a key that survives a reboot: the PCI address (on Windows
  from the adapter's `DEVPKEY_Device_LocationPaths` [W6]) or a vendor UUID.
  The Windows LUID and Metal `registryID` join probes within one
  observation only and are never stored; an Apple Silicon Mac has one GPU,
  keyed `apple:gpu`. PCI domains are parsed as numbers and printed with at
  least four hex digits before merging (`nvidia-smi` prints
  `00000000:02:00.0`, sysfs `0000:02:00.0`; an Intel VMD domain such as
  `10000` keeps five).
- **Saved selections.** Profiles and per-model serve overrides store the
  device `id` in a new `accelerator_id` field and keep `device_id`, so an
  older Pumas launches them as before. For a non-NVIDIA device a new Pumas
  leaves `device_id` empty, so an older Pumas never copies a non-CUDA id
  into CUDA variables; that older Pumas launches it with every device
  visible, as it does today for an empty id. A new Pumas re-derives a
  missing `accelerator_id` for the backend of the build being launched: a
  `GPU-` UUID names its device; a bare index goes through that backend's
  ordinal order and is refused with a reason when no probe establishes the
  order or no device has the index. A `specific_device` selection that
  resolves to no device is refused with a reason, never launched on all
  devices.
- **Memory** is a list of pool references with a role:
  - `local`: memory only this device uses (a discrete GPU's VRAM, an APU's
    firmware carve-out, Ascend HBM);
  - `shared`: the device allocates from the host pool, up to `limit_bytes`
    when one is known.
- **Access** is `accessible`, or `not_accessible` with one reason per cause
  and a guidance link (section 2).
- **Topology**: `discrete` (GPUs with local memory only), `unified` (every
  GPU has a shared role, with or without a small carve-out, as on an APU),
  `mixed` (both), or `none`. NPUs do not change the topology.
- **Integrated or discrete** (`integrated`) comes from a documented
  signal, never from shared-memory figures, which discrete GPUs report too
  (amdgpu GTT, DXGI `SharedSystemMemory`). The signals: D3D12's `UMA` flag
  [W3]; amdgpu's fusion flag, `AMDGPU_IDS_FLAGS_FUSION` [A7]; xe's
  `DRM_XE_QUERY_CONFIG_FLAG_HAS_VRAM` clear [I4]; i915's
  `DRM_I915_QUERY_MEMORY_REGIONS` with no device-memory region [I7]; CUDA's
  `CU_DEVICE_ATTRIBUTE_INTEGRATED`, through `nvidia_driver.rs`'s existing
  attribute call (DGX Spark, Jetson) [N6]; `hasUnifiedMemory` on Apple
  Silicon [P1]; and otherwise Vulkan's `VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU`
  [V4]. Only an integrated GPU gets a shared role. A discrete GPU's fit
  uses its local pool alone; its GTT or shared range is ignored.

**No double counting** (the one statement of this rule; later sections
refer to it). Each pool is counted once. Bytes a device takes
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

1. **System sources that need no vendor SDK**: Linux sysfs (PCI, DRM and the
   accel class `/sys/class/accel/accel*` [K1]), Windows DXGI and DXCore,
   macOS `sysctl`, Metal and Core ML.
2. **Vendor tools that add facts** (UUIDs, per-process memory, accelerators
   without a DRM or accel device), run only when on `PATH`, with a timeout,
   through the owned child environment.
3. **The Vulkan loader**, where installed, enumerates physical devices in a
   small child probe with a timeout, so no driver loads into Pumas; each is
   matched to its PCI address through `VK_EXT_pci_bus_info` [V3]
   and gains the `vulkan` backend. Without a loader, `vulkan` is
   `unavailable` with that reason.
4. **Runtime self-reports** after install (llama-server `--list-devices`
   [L3], OpenVINO's available devices [O1], Torch's device list) enrich the
   report for that runtime.

**Access checks.** A device found by a system source is checked before it
is offered:

- `permission`: the device node (`/dev/accel/accelN`, `/dev/kfd`,
  `/dev/davinciN`) is not readable and writable by this user. The probe uses
  `access(2)`, so it opens nothing, and names the node's group and mode.
- `user_space_driver_missing`: the kernel driver is bound but the user-space
  library is not found. The probe asks the dynamic loader for the named
  library, as `nvidia_driver.rs` does for the CUDA driver.
- `kernel_driver_missing`: the PCI device has no bound driver.
- `resource_limit`: a documented limit is too low, such as the locked-memory
  limit XDNA needs [X1].

Each reason carries guidance: the vendor's instructions, quoted as the
vendor states them (for Intel's NPU, membership of the `render` or `video`
group, `usermod -a -G render <user>`, and the driver packages [IN1]). The
reason itself names only the node's owning group, which is what `access(2)`
tests. Pumas shows guidance only and never runs it.

Each parser is a small module with fixtures built from documented output.
Which probes exist is code; which devices exist is discovered.

| Vendor / kind | System source | Vendor tool | Backends |
| --- | --- | --- | --- |
| NVIDIA discrete | sysfs PCI; DXGI | `nvidia-smi` [N1], NVML [N2] | `cuda`, `vulkan` |
| NVIDIA DGX Spark | `/proc/meminfo` [N3]; CUDA driver | `nvidia-smi` without memory [N3] | `cuda` |
| NVIDIA Jetson | `/proc/meminfo`; CUDA driver | `tegrastats` [N5] | `cuda` |
| Apple Silicon GPU and ANE | `sysctl hw.memsize` [P2]; Metal [P1]; Core ML compute devices [P5] | none | `metal`, `coreml` |
| AMD discrete | amdgpu sysfs `mem_info_vram_*`, `unique_id` [A1]; DXGI | `amd-smi --json` [A2] | `rocm`, `vulkan` |
| AMD APU (Ryzen AI) | sysfs `mem_info_vram_*`, `mem_info_gtt_*` [A1]; DXGI UMA [W1]–[W3] | `amd-smi` | `rocm`, `vulkan` |
| AMD XDNA NPU | sysfs accel, driver `amdxdna` [A6] | `xrt-smi` [X1] | `xdna` |
| Intel Arc, Intel iGPU | xe `DRM_XE_DEVICE_QUERY_MEM_REGIONS` [I4]; i915 memory regions [I7]; DXGI | `xpu-smi -j` [I1]; Level Zero Sysman [I3] | `sycl`, `openvino`, `vulkan` |
| Intel NPU | sysfs accel, driver `intel_vpu` [K1], [IN1]; DXCore NPU type [W5] | none | `openvino` |
| Huawei Ascend | sysfs PCI; `/dev/davinciN` [C8] | `npu-smi info` [C2] | `cann` |
| Moore Threads | sysfs PCI | `mthreads-gmi` [C1] | `musa` |
| Cambricon | sysfs PCI | `cnmon` [C4] | `bang` |
| Hygon DCU | sysfs PCI | `hy-smi` [C5] | `rocm` (DTK) |

Biren, Iluvatar CoreX, MetaX, Kunlunxin and Enflame publish comparable tools
[C6] and are admitted the same way when a runtime needs them. Intel and
Kunlunxin both ship a tool named `xpu-smi`, so a probe checks the vendor
before parsing.

**Windows.** DXGI gives each adapter's memory. DXCore enumerates NPUs: each
adapter reports exactly one hardware type (GPU, NPU, compute or media
accelerator), and NPUs without Direct3D support appear only through
`CreateAdapterList` with the hardware-type attribute [W5].

Limits found while verifying:

- DXGI `CurrentUsage` [W2] and Vulkan `heapUsage` [V1] are the calling
  process's own use, not the device's. For non-NVIDIA GPUs on Windows,
  the fit uses the OS budget DXGI reports, and the reason says "OS budget"
  (owner default, 2026-12-14). Device-wide use is `unavailable`.
- The Linux xe driver has no sysfs VRAM file; its query ioctl is the
  supported route [I4].
- No public API reports Apple Neural Engine memory or use; Core ML reports
  only that it exists and its core count [P5].

**User override** (owner default, 2026-12-14). A user can declare a device
or backend the probes missed, or mark a detected one unusable. Overrides are
host settings, stored with the launcher's settings rather than a profile, so
status, fit and build matching all see them. They are shown as overrides,
their devices carry `"sources": ["user"]`, and they never hide a probe's own
finding.

### 3. Unified memory

**Apple Silicon** (priority 1). One `metal` GPU with a shared role, and the
Neural Engine as a `coreml` NPU (section 4).

- Host total from `hw.memsize` [P2]; free from the OS's available memory
  through `sysinfo`.
- GPU limit from `recommendedMaxWorkingSetSize`, "how much memory ... this
  GPU device can allocate without affecting its runtime performance"; GPU
  use from `currentAllocatedSize`; `hasUnifiedMemory` confirms the topology
  [P1].
- Live pressure from the documented memory-pressure dispatch source [P3]. A
  warning or critical event refreshes the report; while it lasts, the
  estimate's `reason` names the pressure, and the fit uses the fresh free
  figure. Undocumented counters are not used.
- `sysctl iogpu.wired_limit_mb` raises the limit, as MLX documents [P4]. It
  is a host setting: Pumas reads the resulting limit and names the setting
  in a refusal.
- llama.cpp's Metal build and Torch's MPS use this now; MLX later (ADR
  0014). The sidecar's `mps` device maps onto the host pool.

**Other unified memory** (priority 2):

- **AMD Ryzen AI APUs on Linux** (the fusion flag set). `mem_info_vram_*`
  and `mem_info_gtt_*` give the VRAM and GTT sizes in bytes [A1]. On an APU the VRAM is the BIOS
  reservation, which AMD recommends keeping small, and GTT is system memory
  the GPU may map; its limit defaults to about half of RAM and is raised
  through the TTM `pages_limit` parameter [A4]. The amdgpu `gttsize`
  parameter is deprecated [A5]. The VRAM becomes a `local` pool and GTT a
  shared role with `limit_bytes = mem_info_gtt_total`, read as effective
  values.
- **AMD Ryzen AI APUs on Windows.** `DedicatedVideoMemory` is memory not
  shared with the CPU, and `SharedSystemMemory` the most system memory the
  adapter may use [W1]. Windows computes the maximum shared memory as
  `MIN(80%, MAX(total − 16 GB, 50%))` of RAM minus dedicated system memory
  [W4], so it is read, not assumed. D3D12's `UMA` flag identifies a unified
  adapter, and on one the local segment group is system memory [W3], so the
  probe never adds local and non-local together.
- **NVIDIA DGX Spark (GB10).** The NVIDIA probe keeps a GPU whose memory is
  "Not Supported" and gives it a shared role on the host pool. NVIDIA notes
  that `cudaMemGetInfo` ignores reclaimable memory and estimates from
  `/proc/meminfo`, counting `MemAvailable` and `SwapFree` [N3]. The host
  pool uses `MemAvailable` without swap, a stricter figure.
- **NVIDIA Jetson (Orin, Thor; L4T and JetPack).** CPU and GPU share the
  SoC's memory [N5]. The device comes from the CUDA driver probe
  (`nvidia_driver.rs`), the pool from `/proc/meminfo`, and live use from
  `tegrastats` when present [N5]. CUDA comes with JetPack. A build's CUDA
  major comes from its archive name (`cuda-13.5`, Ollama's `jetpack6`) and
  is checked against the driver's. Upstream llama.cpp archives declare no
  compute capability, so on Jetson and DGX Spark such a build is offered
  with that note, not claimed to match; trellis.cpp keeps its own minimum.
  Exact matching comes with ADR 0014's manifests.
- **Providers on Linux arm64 today.** Both machines are Linux arm64, where
  most providers have no CUDA build. llama.cpp publishes a CUDA 13 build and
  a Vulkan build for arm64 [L2], and Ollama a `linux-arm64` and a
  `jetpack6` archive; a driver without CUDA 13 support matches Vulkan or
  CPU. Pumas's Torch targets are Linux x86_64, Windows x86_64 and
  macOS arm64 only (`torch_alternatives.rs`); its ONNX Runtime CUDA builds,
  trellis.cpp and Basalt are x86_64 only. Phase 2 reports these as reasons; adding
  arm64 builds is each provider's own work. The support record lists what
  each provider offers there.
- **Fit.** The estimate fills the local pool first when the runtime places
  weights there, then the host pool within the shared limit. It names the
  limit that failed ("GTT limit 64 GB", "Metal working set 96 GB") and the
  host setting that raises it, where there is one.

### 4. NPUs

NPUs are reported like GPUs: kind `npu`, access state, backends, and a
`shared` role on the host pool (Ascend: a `local` HBM pool). A shared NPU
has no separate limit unless its runtime reports one, so its fit is the host
pool's.

| NPU | Detection | Runtime paths | Notes |
| --- | --- | --- | --- |
| Intel NPU (Core Ultra) | `intel_vpu` accel device [K1]; user-space Level Zero driver `libze_intel_npu.so.1`; access through the `render` or `video` group [IN1]; DXCore on Windows [W5] | OpenVINO device `NPU`, which needs the NPU driver [O1]; OpenVINO GenAI runs LLMs on NPU with symmetric 4-bit weights [O2]; llama.cpp's OpenVINO archives with `GGML_OPENVINO_DEVICE` [L4] | llama.cpp's OpenVINO backend has no CPU fallback and documented NPU limits [L4]. |
| AMD XDNA (Ryzen AI) | `amdxdna` accel driver [A6]; XRT user space and `xrt-smi` [X1] | Ryzen AI Software: ONNX Runtime GenAI with NPU-only and hybrid modes [X2], on Windows 11 [X3]; on Linux NPU-only, Ubuntu 24.04, kernel 6.10 or newer, Strix Point or newer [X2] | XRT needs a raised locked-memory limit [X1], reported as `resource_limit`. |
| Apple Neural Engine | Core ML `MLComputeDevice.allComputeDevices`, `MLNeuralEngineComputeDevice.totalCoreCount` [P5] | Core ML only, through `MLComputeUnits` [P5]; ONNX Runtime's CoreML provider option `MLComputeUnits=CPUAndNeuralEngine` [O3] | No ANE memory or use figure, and models run through Core ML. The provider can only request the ANE; its documentation warns that even its ANE-only flag does not guarantee the whole model runs there [O3]. Pumas can request the ANE, not place on it. |
| Huawei Ascend | device nodes `/dev/davinciN`, as vLLM-Ascend's container instructions pass them [C8]; `npu-smi info` (HBM usage) [C2] | TorchNPU (`npu` device) [C9]; vLLM-Ascend on Atlas 800I A2/A3, 300I Duo and 950PR/950DT, on Linux [C8]; MindIE (MindIE-LLM), Huawei's serving engine for Atlas hardware, shipped as container images with CANN [C13]; llama.cpp CANN, source build only [L1] | `ASCEND_RT_VISIBLE_DEVICES` is marked trial-use [C3]. |

On the owner's host this phase-0 detection gives the report shown in
section 1: present, not accessible, with both reasons. That path has real
hardware behind it from the first phase.

**Xiaomi: tracked, not implemented.** Xiaomi's XRING O1 is a phone and
tablet SoC [C7]. Its XRING O100 AI accelerator was announced in August 2026
for commercial use in 2027, with no product or SDK named [C10]. MACE, its
mobile inference framework, has had no release since 2022 [C11]. MiMo is a
model family, not hardware, and runs through the existing providers [C12].
Nothing exists today for a desktop provider to target.

### 5. Build selection

Today's selectors read the report instead of probing for themselves:

- **llama.cpp.** Each archive flavour maps to a backend: `metal`; `cuda-*`
  → `cuda`; `rocm` and Windows `hip` → `rocm`; `sycl*` → `sycl`;
  `vulkan`; `openvino` once phase 4 lists it. Builds whose
  backend an accessible device reports come first; the others stay listed
  with a reason ("needs `rocm`; no device reports it", or a present
  device's access reasons). Upstream publishes no MUSA or CANN archives;
  they need a source build [L1], [L2]. Its Qualcomm builds
  (`linux-arm64-snapdragon`, `win-opencl-adreno-arm64`) are tracked, not
  listed; listing them adds a backend value.
- **Ollama.** The base archive maps to `cpu` and the GPU backends of the
  runners it ships, `-rocm` adds `rocm`, and `-jetpack6` is the `cuda`
  build for Jetson. Today's installer takes only the base archive
  (`find_ollama_asset_for_platform`).
- **trellis.cpp.** `HostGpu::recommended_build` becomes the same matching.
- **ONNX Runtime.** CUDA builds need a `cuda` device; CoreML a `metal` or
  `coreml` one.
- **Torch.** `cu*` → `cuda`, `rocm*` → `rocm`, `xpu` → `sycl` (Intel's
  official wheels, labelled prototype [I5]). On macOS arm64 the one build,
  named `cpu`, maps to `cpu` and `metal` (MPS). `detectedGpuVendors` keeps
  its meaning, now derived from the report. Builds hidden today are listed
  with their reason instead, in an additive field, camelCase like the rest
  of `TorchReleaseOptionsDiscovery`.
- **Unknown is not absent.** A backend whose probe does not exist yet, or
  reported `unavailable`, is unknown: its builds stay installable with that
  note, so macOS `metal`, Windows `rocm` and Intel `sycl` builds keep
  installing while their probes arrive. Pumas refuses a build only when the
  probe for its backend ran and found no device, and the user override
  (section 2) declares none. A `not_accessible` device counts for install,
  with its reasons shown; launch refuses it (section 6).
- **CPU and Vulkan.** CPU builds always match. Vulkan builds match any GPU
  the Vulkan probe found, so this host keeps its Vulkan builds of llama.cpp
  and trellis.cpp.
- **Phase 0 keeps today's choices.** Each selector keeps its current
  signal, now read from the report: Torch's PCI vendor scan, `HostGpu`'s
  compute capabilities and `/dev/kfd`, llama.cpp's fixed order. Phase 3
  refines AMD.

When ADR 0014's manifests land, these mappings become each manifest's
`variants` and are matched by the same code against the same report; the
manifest's order replaces the fixed order. New NPU runtimes (OpenVINO GenAI,
Ryzen AI, vLLM-Ascend) arrive as plugins.

### 6. Device visibility and placement

Each backend has one default visibility entry, defined with the vocabulary:

| Backend | Variable | Id form |
| --- | --- | --- |
| `cuda` | `CUDA_VISIBLE_DEVICES`, with `CUDA_DEVICE_ORDER=PCI_BUS_ID` | UUID or PCI-order index [N4] |
| `rocm` | `HIP_VISIBLE_DEVICES` (`ROCR_VISIBLE_DEVICES` also takes UUIDs) | index [A3] |
| `sycl` | `ONEAPI_DEVICE_SELECTOR`; `ZE_AFFINITY_MASK` for plain Level Zero | `level_zero:<n>` [I6]; `<n>` [I2] |
| `openvino` | none; llama.cpp reads `GGML_OPENVINO_DEVICE` [L4] | `CPU`, `GPU.<n>`, `NPU` [O1] |
| `musa` | `MUSA_VISIBLE_DEVICES` | index [C1] |
| `cann` | `ASCEND_RT_VISIBLE_DEVICES` (marked trial-use) | index [C3] |
| `bang` | `MLU_VISIBLE_DEVICES` | index [C4] |
| `vulkan` | none common; llama.cpp reads `GGML_VK_VISIBLE_DEVICES` [V2] | index |
| `metal`, `coreml`, `xdna`, `cpu` | none | — |

- A launch sets the entry of each backend its build uses (several for an
  Ollama install); CPU mode sets each empty. No launch writes another vendor's variable, which ends today's
  three-variable copy. New variables join the child environment's allowlist
  in the phase that adds their backend.
- An ADR 0014 manifest's `placement.deviceSelection` names the entry it
  uses, or declares its own variable or a flag (llama-server `--device`
  [L3]). A vendor may do the same where its documentation differs.
- A backend whose ordinal order no probe establishes refuses a
  specific-device request with that reason, as `visible_devices` does for
  CUDA today. A `not_accessible` device is refused with its access reasons.

**Placement and fit** read pools:

- `gpu` and `specific_device` charge the selected device's local pool, then
  the host pool within its shared limit. `hybrid` splits between local and
  host pools; with no local pool it equals `gpu`.
- Multi-device placement (`tensor_split`) sums only selected devices that
  list the build's backend. A CUDA build sees the NVIDIA devices; a Vulkan
  build may see all.
- `PlacementFit` keeps its values. `PlacementEstimate` gains `pool`, naming
  the pool or limit that did not fit, and `reason`, a sentence that names
  the limit, the host setting that raises it, the "OS budget" basis, or
  that `hybrid` frees nothing on this device. A shared limit reports as
  `exceeds_gpu_memory`. Bytes charged to the host pool go in `ram_bytes`
  and only local-pool bytes in `vram_bytes` (section 1's rule).
- CPU builds and CPU-mode launches charge the host pool, which gives ADR
  0014's CPU variants their fit.

### 7. Telemetry and GUI

Additive in the JSON contract:

- `SystemResources` gains `accelerators`, the report of section 1
  (`observed_at`, `topology`, pools with limits, devices with utilization,
  access reasons and guidance, `unavailable`), and `memory_bands`, the band
  layout the backend computes, so the GUI draws without deciding layout.
- A new JSON-RPC method, `get_accelerator_report`, returns a fresh
  `AcceleratorReport` (section 9); the native binding gains the same
  function.
- `ModelRunOptions` gains `pools`. `FreeMemoryObservation` is unchanged:
  it derives `Copy`, which a `Vec` field would remove from the public Rust
  API.
- `PlacementEstimate` gains `pool` and `reason` (section 6).
- Existing fields keep their meaning: `gpu` and `vram_*` stay the first
  NVIDIA GPU, as today. On a host with no discrete GPU they are zero and
  `null`, so an old client shows RAM only (section 1's rule).
- Value changes, listed in the release notes: on a host without an NVIDIA
  GPU, `gpu` and `vram_*` show the first discrete GPU by PCI address instead
  of nothing; on Apple Silicon a `gpu` placement's bytes move from
  `vram_bytes` to `ram_bytes`.
- `SystemResources` derives `Deserialize`, so the new fields take
  `#[serde(default)]`. It also derives `uniffi::Record` under the `uniffi`
  feature, so each new field is an `Option` with `#[uniffi(default = None)]`,
  keeping generated constructors source-compatible, and its type derives
  its UniFFI record or enum. The native binding's `FfiSystemResources`
  mirror is unchanged.

`memory_bands` has one bar per pool: "Memory" for the host pool, with a
limit marker for each integrated GPU's shared limit, and one bar per local
pool. An integrated GPU never gets its own bar. On this host: Memory and the
RTX 5090's VRAM. A device whose memory is unavailable shows the reason, not
an empty bar. A `not_accessible` device
shows "present, not accessible" with its reasons and guidance links.

### 8. Evidence

The owner rejected a "not yet verified" tag, here as in ADR 0014, so the GUI
and API carry no verification label. Evidence for builds is recorded where
ADR 0014 records it (`BUILD.json`, `verified-runtimes.json`, a plugin's
evidence record). A hand-written support record
(`docs/accelerator-support.md`, created in phase 0) lists each device kind
and backend with what CI proves and what users check. Release notes claim
no more than these records say.

What CI proves:

- **Every parser and access check**, on Linux runners, from fixtures of
  documented output and synthetic device nodes.
- **Apple Silicon**, on GitHub's arm64 macOS runners (`macos-latest`,
  `macos-15`, `macos-26`) [G1]. These are virtual machines: Metal returns an
  "Apple Paravirtual device" [G2] and MPS cannot run there [G3]. CI proves
  the macOS probe end to end (`hw.memsize`, the Metal properties, pressure
  events, Core ML compute devices) and the unified-memory budget arithmetic
  on the values the runner reports. It proves that llama.cpp's Metal build
  and Torch install and hand-shake (MLX too, once ADR 0014 adds it). MLX or Metal inference runs there
  only if the runner exposes a usable Metal device; llama.cpp and MLX run
  their own Metal tests on self-hosted Macs [G4]. GitHub's larger M2 runners
  list GPU hardware acceleration [G1], but MPS failed in exactly such a VM
  [G3], so they are not counted on.
- **Windows DXGI and DXCore** calls, against the runner's adapters.
- **The owner's host**: NVIDIA end to end, and the Intel NPU's
  "present, not accessible" report.

What users check: inference and real limits on Apple Silicon GPUs and the
Neural Engine, AMD APUs, XDNA and discrete GPUs, DGX Spark, Jetson, Intel
GPUs and NPUs (once accessible), Ascend and every other accelerator. Their
reports update the support record.

### 9. Shared memory and GPUs

- Every report carries `observed_at`; the GUI shows its age.
- The run-options estimate reads a fresh report, not the 2-second cache.
  Launch planning reads another just before launch and refuses with
  `insufficient_memory` and both numbers when free memory has fallen.
- No consumer computes free memory as a cached total minus Pumas's own use.

## Rollout

On `feat/memory-topology`, merged to `main` at each exit. No phase removes or
changes an existing field.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 0. Foundation | Report types; `AcceleratorProbe`; `nvidia-smi`, CUDA driver, sysfs PCI, accel and Vulkan probes, merged by normalized identity; integrated signals (CUDA attribute, i915, Vulkan device type); `cpu` as a host backend; unknown backends kept installable; access checks with reasons and guidance; `nvidia_driver`, `HostGpu` and Torch's vendor scan read the report; build matching with reasons; per-backend visibility, Ollama included; `accelerator_id` with refusal of unresolvable selections; `get_accelerator_report` and `memory_bands`; host-level user override; fresh reads for fit; a launch-time recheck in llama.cpp's planner and a new one for Basalt, which has none today; additive fields; support record. | Existing resource, observation and run-options fields unchanged on this host (contract fixture). A multi-GPU fixture shows every GPU in status and fit. A CPU launch sets no other vendor's variable. This host is offered the same builds as today, Vulkan included, and reports topology `mixed`: the RTX 5090 local, the Intel iGPU shared on the host pool, no byte counted twice. Fixtures for a macOS arm64, a Windows AMD and a Linux Intel host offer the same installable builds as today. An older profile launches unchanged. On this host the Intel NPU is reported present, not accessible, with both reasons. |
| 1. Apple Silicon | macOS probe (`hw.memsize`, Metal working set and allocation, pressure events, Core ML compute devices); shared-pool fit; unified memory band; `mps` on the host pool; llama.cpp Metal and Torch MPS read it. | Property test: no estimate charges a byte to two pools, over every topology. macOS arm64 CI runs the probe and the llama.cpp Metal and Torch installs. MLX is added when ADR 0014 lands, outside this exit. |
| 2. Other unified memory | amdgpu VRAM plus GTT; Windows DXGI and DXCore probe with the UMA rule; XDNA detection; DGX Spark and Jetson as shared-memory NVIDIA devices, Ollama's `jetpack6` archive, with each provider's Linux arm64 builds matched or refused with a reason. | Fixtures for an APU on Linux and Windows, DGX Spark's `nvidia-smi` output and a Jetson; the estimate names the failing limit; a Linux arm64 fixture gives each provider's build or reason. |
| 3. AMD discrete | amdgpu sysfs and `amd-smi`; `rocm` and `vulkan` matching for llama.cpp, trellis.cpp and Torch. | Fixtures for AMD-only and mixed AMD/NVIDIA hosts give the expected builds and reasons. |
| 4. Intel and other accelerators | Intel Arc and iGPU (xe query, `xpu-smi`, `sycl`, Torch `xpu`); Intel NPU runtime paths (`openvino`; llama.cpp's OpenVINO archives listed and matched); Huawei Ascend (`cann`); Moore Threads, Cambricon, Hygon and others as runtimes ask; their variables in the child environment. | Each lands with a documented-output fixture and its support-record entry. |

When ADR 0014's manifests land (its phase 3), build matching and visibility
read `variants` and `deviceSelection` from them. This branch needs no change
for that.

## Consequences

- One device and memory model serves every vendor; unified-memory machines
  get a real fit, and hardware that is present but unusable says why.
- No launch sends CUDA ids to another vendor's variables.
- Each probe is code with fixtures to maintain, and much of the hardware is
  checked by users, not CI (section 8).
- Windows non-NVIDIA fit uses the OS budget, not device-wide use; the ANE
  can be requested, not placed on.
- An older Pumas drops `accelerator_id` and launches a non-NVIDIA selection
  with every device visible.

## Alternatives considered

- **Add vendors as special cases.** Rejected: that path produced four host
  probes and CUDA ids sent to HIP.
- **Vulkan as the only source.** Rejected: it needs a Vulkan driver, its
  usage is per process [V1], it gives no CUDA or ROCm ordinals, and NPUs and
  some accelerators have no Vulkan. Kept as one probe.
- **Ask the runtime.** Fit and build choice are needed before install. Kept
  as enrichment.
- **Report unified memory as VRAM.** Rejected (section 1's rule).
- **Hide devices Pumas cannot use, or fix their access** (groups,
  drivers). Rejected: the user needs the reason, and the fix is host-owned.
- **A table of known cards and memory sizes.** Rejected: discovery only.
- **Wait for the plugin system.** Rejected by the owner.

## Revisit when

- Xiaomi ships an XRING O100 SDK or product.
- Microsoft or a GPU vendor documents device-wide memory use on Windows for
  non-NVIDIA GPUs.
- Apple publishes an API for Neural Engine memory or placement.

## References

Read 2026-12-14.

- [N1] https://docs.nvidia.com/deploy/nvidia-smi/index.html
- [N2] https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceQueries.html
- [N3] https://docs.nvidia.com/dgx/dgx-spark/known-issues.html
- [N4] https://docs.nvidia.com/cuda/cuda-programming-guide/05-appendices/environment-variables.html
- [N5] https://docs.nvidia.com/cuda/cuda-for-tegra-appnote/index.html,
  https://docs.nvidia.com/jetson/archives/r36.4.4/DeveloperGuide/AT/JetsonLinuxDevelopmentTools/TegrastatsUtility.html
- [N6] https://docs.nvidia.com/cuda/cuda-driver-api/group__CUDA__TYPES.html (`CU_DEVICE_ATTRIBUTE_INTEGRATED`)
- [K1] https://docs.kernel.org/accel/introduction.html
- [P1] https://developer.apple.com/documentation/metal/mtldevice
- [P2] https://github.com/apple/darwin-xnu/blob/main/bsd/sys/sysctl.h
- [P3] https://developer.apple.com/documentation/dispatch/dispatchsource/makememorypressuresource(eventmask:queue:)
- [P4] https://ml-explore.github.io/mlx/build/html/python/_autosummary/mlx.core.set_wired_limit.html
- [P5] https://developer.apple.com/documentation/coreml/mlcomputeunits,
  https://developer.apple.com/documentation/coreml/mlcomputedevice,
  https://developer.apple.com/documentation/coreml/mlneuralenginecomputedevice
- [A1] https://docs.kernel.org/gpu/amdgpu/driver-misc.html
- [A2] https://rocm.docs.amd.com/projects/amdsmi/en/latest/how-to/amdsmi-cli-tool.html
- [A3] https://rocm.docs.amd.com/en/develop/reference/system-optimization/gpu-isolation.html
- [A4] https://rocm.docs.amd.com/en/latest/reference/system-optimization/rdna3-5.html
- [A5] https://docs.kernel.org/gpu/amdgpu/module-parameters.html
- [A6] https://docs.kernel.org/accel/amdxdna/amdnpu.html
- [A7] https://github.com/torvalds/linux/blob/master/include/uapi/drm/amdgpu_drm.h
- [X1] https://github.com/amd/xdna-driver
- [X2] https://ryzenai.docs.amd.com/en/latest/llm/overview.html,
  https://ryzenai.docs.amd.com/en/latest/linux.html
- [X3] https://ryzenai.docs.amd.com/en/latest/inst.html
- [W1] https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_adapter_desc
- [W2] https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/ns-dxgi1_4-dxgi_query_video_memory_info
- [W3] https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ne-d3d12-d3d12_memory_pool
- [W4] https://learn.microsoft.com/en-us/windows-hardware/drivers/display/calculating-graphics-memory
- [W5] https://learn.microsoft.com/en-us/windows/win32/dxcore/dxcore-adapter-attribute-guids,
  https://learn.microsoft.com/en-us/windows/win32/dxcore/dxcore-enum-adapters
- [W6] https://learn.microsoft.com/en-us/windows-hardware/drivers/install/devpkey-device-locationpaths
- [I1] https://github.com/intel/xpumanager
- [I2] https://oneapi-src.github.io/level-zero-spec/level-zero/latest/core/PROG.html
- [I3] https://oneapi-src.github.io/level-zero-spec/level-zero/1.11/sysman/api.html
- [I4] https://github.com/torvalds/linux/blob/master/include/uapi/drm/xe_drm.h
- [I5] https://docs.pytorch.org/docs/2.15/notes/get_start_xpu.html
- [I6] https://intel.github.io/llvm/EnvironmentVariables.html
- [I7] https://github.com/torvalds/linux/blob/master/include/uapi/drm/i915_drm.h
- [IN1] https://github.com/intel/linux-npu-driver/blob/main/docs/overview.md
- [O1] https://github.com/openvinotoolkit/openvino/blob/master/docs/articles_en/openvino-workflow/running-inference/inference-devices-and-modes/npu-device.rst
- [O2] https://github.com/openvinotoolkit/openvino/blob/master/docs/articles_en/openvino-workflow-generative/inference-with-genai/inference-with-genai-on-npu.rst
- [O3] https://onnxruntime.ai/docs/execution-providers/CoreML-ExecutionProvider.html
- [V1] https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceMemoryBudgetPropertiesEXT.html
- [V2] https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-vulkan/ggml-vulkan.cpp
- [V3] https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDevicePCIBusInfoPropertiesEXT.html
- [V4] https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceType.html
- [L1] https://github.com/ggml-org/llama.cpp/blob/master/docs/build.md
- [L2] https://github.com/ggml-org/llama.cpp/releases
- [L3] https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
- [L4] https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/OPENVINO.md
- [C1] https://github.com/MooreThreads/tutorial_on_musa/blob/master/FAQ/environment_FAQ.md
- [C2] https://github.com/Ascend/pytorch/blob/master/docs/en/developer_notes/memory_management/memory_faq.md
- [C3] https://www.hiascend.com/doc_center/source/en/CANNCommunityEdition/910/maintenref/envvar/envref_07_0028.html
- [C4] https://github.com/Cambricon/torch_mlu/blob/master/torch_mlu/mlu/device.py
- [C5] https://github.com/HYGON-AI/inference-cookbook-das/blob/main/docs/troubleshooting/common-issues.md
- [C6] https://github.com/BIRENSUPA/sglang-supa, https://github.com/Deep-Spark/DeepSparkHub,
  https://github.com/MetaX-MACA/vLLM-metax, https://github.com/baidu/vLLM-Kunlun,
  https://github.com/EnflameTechnology/vllm-gcu
- [C7] https://newsroom.arm.com/blog/xiaomi-xring-o1
- [C8] https://docs.vllm.ai/projects/ascend/en/latest/getting_started/installation.html,
  https://github.com/vllm-project/vllm-ascend
- [C9] https://github.com/Ascend/pytorch
- [C10] https://www.equalocean.com/news/2026082522135-xiaomi-unveils-xring-o100-1-22tb-s-ai-accelerator-device-models,
  https://www.news.cn/finance/20260825/fd5eb2e3b382445497caf5375921a739/c.html
- [C11] https://github.com/XiaoMi/mace
- [C12] https://github.com/XiaomiMiMo
- [C13] https://gitcode.com/Ascend/MindIE-LLM/blob/master/docker/OVERVIEW.md,
  https://www.hiascend.com/document/detail/en/mindie/230/envpre/instg/mindie_instg_0021.html
- [G1] https://docs.github.com/en/actions/reference/runners/github-hosted-runners,
  https://docs.github.com/en/actions/reference/runners/larger-runners
- [G2] https://github.com/pytorch/pytorch/pull/111576
- [G3] https://github.com/pytorch/pytorch/issues/125197
- [G4] https://github.com/ggml-org/llama.cpp/blob/master/.github/workflows/build-apple.yml,
  https://github.com/ml-explore/mlx/blob/main/.github/workflows/build_and_test.yml
