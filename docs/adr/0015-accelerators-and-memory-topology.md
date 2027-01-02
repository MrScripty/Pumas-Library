# ADR 0015: Accelerators and memory topology

Status: Accepted (2027-01-02) with the [0.11.0 plan](../plans/release-0.11.0/plan.md),
which sets the order. Owner answers of 2026-12-14 are included. Nothing in it
is implemented yet. Each phase merges to `dev/v0.11.0` when it is finished.
The plugin system has shipped since. Local Ollama was removed in v0.10.0
([ADR 0018](0018-remote-providers-access-policy.md), section 11), so the parts
about Ollama no longer apply.

## Summary

Pumas knows one kind of accelerator: an NVIDIA GPU with its own memory, read
through `nvidia-smi`. This ADR makes accelerators and memory vendor-neutral,
so runtimes, placement and the "will it fit" estimate also work on
unified-memory machines, AMD and Intel GPUs, NPUs and other accelerators.

The host report lists memory pools and devices, found by probes that each
report facts or a reason. An integrated device draws from the host pool up
to a limit, and every byte of an estimate is charged to exactly one pool. A
device that is present but unusable is reported with its reasons and
host-owned guidance. Builds are matched to backends, an unknown backend is
not treated as absent, device selection is per backend, the API change is
additive, and evidence is recorded rather than shown as a label.

Priority, set by the owner: (1) unified memory on Apple Silicon; (2) unified
memory elsewhere: AMD Ryzen AI APUs, NVIDIA DGX Spark and Jetson; (3) AMD
discrete GPUs; (4) Intel GPUs and NPUs, Huawei Ascend and other Chinese
accelerators. A foundation phase comes first: NVIDIA moves onto the model,
and the owner's Intel NPU is reported as present but not accessible.

## Relation to other ADRs

**The dependency is one-way.** [ADR 0014](https://github.com/MrScripty/Pumas-Library/pull/290)
(inference backend plugins, #290) depends on this ADR for fit and placement
on unified memory, non-NVIDIA accelerators and CPU variants. This ADR does
not depend on ADR 0014. Today's providers (llama.cpp, Ollama, Torch, ONNX
Runtime, Basalt, trellis.cpp) use the new model directly.

On acceptance it amends [ADR 0009](0009-onnx-runtime-downloaded-runtime.md)
(ONNX Runtime's execution provider reads the report; it gains the
`specific_device` mode on macOS builds, an added element in its
`device_modes` and run options' `placements` there, with a row "Specific
device: CoreML with `MLComputeUnits` from the selected accelerator";
`auto` keeps today's
CoreML default (all compute units, ANE included), and so does `gpu`, so
saved profiles launch as before; CPU and GPU only is `specific_device` on
the Metal GPU; section 4) and
[ADR 0010](0010-video-and-3d-modalities.md) (trellis.cpp's build reads the
report). ADR 0014's own text is changed on its branch; the points it takes
from here are:

- `variants[].accelerator` and `placement.controls[].accelerators` use the
  backend set of section 1, whose classes give ADR 0014's order. A build
  needing several backends is several variants sharing one asset, which are
  one install. Each Ollama add-on set is its own asset key (the base glob
  with that add-on as a companion) under its own build tag, so an add-on is
  fetched only when that set is chosen; the base set keeps today's plain
  release tag, so existing installs and the profiles naming them stay valid.
  A build's backend set is the union of the accelerators of every variant
  whose asset is in the installed set, and section 6 uses it.
- ADR 0014's device observations, and its phase-3 move of the NVIDIA, Torch
  and llama.cpp probes, become this report, delivered in this ADR's phase 0.
  Observations still rank variants and never gate install (section 5). ADR
  0014's default follows section 5's tiers exactly: a backend accessible, or
  `unknown` on a device the system probes found, counts as observed, so no
  default moves when the manifests land; one that is only `not_accessible`,
  `none_found`, or `unknown` with no such device is never the default while
  a higher tier has a build (a render node whose `sycl` is `not_accessible`
  no longer observes `sycl`); it is listed with its warning.
- `requires` keys read this report (section 5).
- `deviceSelection` gains `{"kind": "backend", "entry": "<id>"}`, applying
  one of section 6's entries (`sycl` has two), and can carry a runtime's
  hide-all value.
- Placement reads pools, which gives CPU variants a fit. ADR 0014's
  per-NUMA-node free-memory observation and CPU tensor-parallel fit are
  this report's per-node host pools and free figure (section 1, phase 0),
  so the estimate and ADR 0014's launch check read the same node. This
  figure deliberately replaces the vLLM-derived definition in ADR 0014;
  for a runtime that applies its own check (vLLM), the launch check and
  the free figure ADR 0014 turns into that runtime's memory fraction use
  the stricter of the two.
- An `env` `deviceSelection` naming a variable section 6 owns is that
  backend's entry and gets its id form and companions (UUIDs, or PCI-order
  indices with `CUDA_DEVICE_ORDER=PCI_BUS_ID`); ADR 0014's "device indices
  for a GPU" becomes "the backend's ids per ADR 0015 section 6".
- `versionTag`'s `{variant}` becomes the asset key's build, so variants
  sharing an asset share one tag.
- ADR 0014's "today's selection" for existing providers means the order
  this ADR's latest merged phase gives, and Ollama has a base build plus
  add-on sets (section 5).
- Open question 15 (a Linux aarch64 build) is answered by this ADR's phase
  2: the owner's 2026-12-14 decision to support DGX Spark and Jetson needs
  a Linux aarch64 Pumas.

Affected boundaries: `pumas-core` `system/`, `platform/nvidia_driver.rs`,
`platform/child_environment.rs`, `serving/` (including `run_options.rs`),
`runtime_profiles/`, `api/state_runtime_profiles.rs`, `models/responses.rs`,
`models/runtime_profile.rs`, `models/serving.rs`, `onnx_runtime/`
(`real.rs`, `host_protocol.rs`), `onnx_runtime_distribution.rs`,
`trellis_cpp_distribution.rs`, `network/github.rs`; `pumas-app-manager`'s
installers, `torch_alternatives.rs`, `torch_preview.rs`, `torch_client.rs`
and `managed_python.rs`; `pumas-rpc` (methods, contract export,
`TorchGpuVendor`, `handlers/serving_torch.rs`); `pumas-uniffi`;
`torch-server/device_manager.py` and `validation.py`; the frontend
`MemoryBand.tsx`, `calm/engines.ts`, `Rail.tsx`, `EnginePage.tsx`,
`RunPanel.tsx`, `runPanelModel.ts`, `RuntimeProfileSettingsFields.tsx`,
`App.tsx`, `LibraryOnlyApp.tsx` and their types;
`.github/workflows/build.yml` (Linux aarch64, phase 2).

## Context

### What exists today

- **One monitor.** `GpuMonitor` has one real implementation,
  `NvidiaSmiMonitor`, else `NoOpGpuMonitor`. The status bar and the
  run-options fit read `get_gpu_info`, which parses only the first output
  line (`gpu.rs`, `api/serving.rs`). Only llama.cpp's placement reads every
  GPU (`get_devices`). Zero means both "no GPU" and "read failed", so
  `api/serving.rs` treats zero as unknown.
- **Unified NVIDIA machines vanish.** On DGX Spark `nvidia-smi` shows
  "Memory-Usage: Not Supported" [N3]; `parse_device_memory` skips the line.
- **One RAM and one VRAM pool** (`FreeMemoryObservation`). On a Mac `gpu`
  placements are `unknown`, `hybrid` charges all to RAM, and the Torch
  sidecar reports `mps` with the host's RAM.
- **CUDA syntax goes to every vendor.** `apply_device_visibility_env`
  (`launch_specs.rs`) and `apply_device_visibility_override_env`
  (`state_runtime_profiles.rs`) copy one `device_id` into
  `CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES` and `ROCR_VISIBLE_DEVICES`;
  ROCm documents indices only for HIP [A3]. Basalt's override sets CUDA
  only. Saved ids include `0`, `GPU-…` UUIDs and `cuda:0`, and
  `serving/placement.rs` matches a request to a profile by `device_id`
  equality. When `visible_devices` cannot parse an id, llama.cpp's MoE
  planner logs the reason and launches anyway.
- **Host GPU facts are probed in several places**, besides the Torch
  driver-version reads in `torch_preview.rs` and `probe_runtime.py`:
  `nvidia_driver.rs` (CUDA driver version, compute capability); Torch's
  Windows `nvidia_driver_probe` (`nvidia-smi`, `torch_alternatives.rs`);
  trellis.cpp's `HostGpu` (compute capability, `/dev/kfd`); Torch's
  `pci_display_vendors` (sysfs PCI vendor IDs, `detectedGpuVendors`); the
  llama.cpp installer's `host_prefers_llama_cpp_gpu_asset`
  (`/proc/driver/nvidia`, `/dev/nvidia0`, `/dev/kfd`, `/dev/dri/renderD*`,
  then a fixed flavour order: Linux `vulkan`, `rocm`, `sycl`; Windows
  `cuda-13`, `cuda-12`, `vulkan`, `hip`, `sycl`; the device check reads
  Linux paths only, so Windows installs the CPU archive by default); and the
  Torch sidecar. No code looks for NPUs.
- **Build matching is partial.** The llama.cpp classifier
  (`network/github.rs`) ranks archives in a fixed order (Vulkan above ROCm)
  and drops unknown flavours such as OpenVINO [L2]. Ollama's installer takes
  only the base archive. Torch hides `cu*` without an NVIDIA device and
  `rocm*` without an AMD one, and rejects `xpu` (`valid_torch_channel`).
- **The GUI** draws RAM and, when `gpu.memory_total > 0`, one VRAM bar.
- **The owner's host** (checked read-only 2026-12-14): an NVIDIA RTX 5090
  Laptop GPU; an Intel Arrow Lake integrated GPU (`8086:7d67`, `i915`,
  render node usable through a uaccess ACL, Mesa Vulkan installed); and an
  Intel Arrow Lake NPU (`8086:ad1d`, `intel_vpu` loaded, firmware present,
  `/dev/accel/accel0` `root:render 0660`). The user is not in `render`, and
  neither the Level Zero loader nor its NPU driver is installed.

### Constraints

- The NVIDIA GPU is shared with other projects' agents.
- No local Mac, AMD, Ascend or other accelerator hardware. Intel Macs are
  never supported.
- Drivers, device permissions, groups and host memory settings belong to
  the host. Pumas detects and explains them and may link to the vendor's
  instructions; it never installs or changes them, and never runs the
  guidance.
- API changes are additive, every refusal carries a reason, runtimes are not
  pinned, and devices are discovered, never listed in tables.

## Decision

### 1. Device model

The **host accelerator report** for the owner's host (free figures
illustrative, Vulkan ordinals omitted, `probes` abridged; fields snake_case
like the existing resource types):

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
    {"id": "pci:0000:02:00.0", "kind": "gpu", "vendor": "nvidia", "integrated": false,
     "name": "NVIDIA GeForce RTX 5090 Laptop GPU",
     "identity": {"pci_bus_id": "0000:02:00.0", "uuid": "GPU-..."},
     "backends": [
       {"api": "cuda", "ordinal": 0, "access": {"state": "accessible"},
        "facts": {"cuda_driver_major": "13", "compute_capability": "12.0"}},
       {"api": "vulkan", "access": {"state": "accessible"}}],
     "memory": [{"pool": "local:pci:0000:02:00.0", "role": "local"}],
     "access": {"state": "accessible"},
     "sources": ["nvidia-smi", "cuda-driver", "sysfs-pci", "vulkan"]},
    {"id": "pci:0000:00:02.0", "kind": "gpu", "vendor": "intel", "integrated": true,
     "name": "Intel Graphics (Arrow Lake-S)", "driver": "i915",
     "backends": [
       {"api": "vulkan", "access": {"state": "accessible"}},
       {"api": "sycl", "access": {"state": "not_accessible", "reasons": [
         {"code": "user_space_driver_missing",
          "detail": "Intel's GPU compute runtime (libze_intel_gpu.so.1) is not installed",
          "guidance": "https://github.com/intel/compute-runtime"}]}},
       {"api": "openvino", "access": {"state": "not_accessible", "reasons": [
         {"code": "user_space_driver_missing",
          "detail": "no Intel GPU compute runtime (Level Zero or OpenCL) is installed",
          "guidance": "https://github.com/intel/compute-runtime"}]}}],
     "memory": [{"pool": "host", "role": "shared"}],
     "access": {"state": "accessible"}, "sources": ["sysfs-pci", "i915", "vulkan"]},
    {"id": "pci:0000:00:0b.0", "kind": "npu", "vendor": "intel", "name": "Intel NPU (8086:ad1d)",
     "driver": "intel_vpu", "node": "/dev/accel/accel0",
     "backends": [{"api": "openvino", "access": {"state": "not_accessible", "reasons": [
       {"code": "permission",
        "detail": "/dev/accel/accel0 is root:render 0660 and this user is not in group render",
        "guidance": "https://github.com/intel/linux-npu-driver"},
       {"code": "user_space_driver_missing",
        "detail": "the Intel NPU user-mode driver (libze_intel_npu.so.1) is not installed",
        "guidance": "https://github.com/intel/linux-npu-driver"}]}}],
     "memory": [{"pool": "host", "role": "shared"}],
     "access": {"state": "not_accessible"},
     "sources": ["sysfs-accel"]}
  ],
  "probes": [
    {"probe": "nvidia-smi", "state": "found"},
    "... (abridged: one entry per probe)",
    {"probe": "amdgpu-sysfs", "state": "none_found"},
    {"probe": "amd-smi", "state": "unavailable", "reason": "amd-smi not on PATH"}
  ]
}
```

- **Kind**: `gpu`, `npu` (Ascend included) or `accelerator` (e.g.
  Cambricon). **Vendor** is an open string from the PCI vendor ID. Candidate
  PCI functions are display (`0x03xx`) and processing accelerator (`0x12xx`)
  classes, and a function of any other class (AMD's XDNA NPUs report signal
  processing, `0x1180`) only when it is bound to a DRM accel driver or,
  unbound, its `modalias` matches an accel driver in the kernel's
  `modules.alias`; every other function (Intel's `0x1180` thermal and
  telemetry functions, audio, USB, bridges) is ignored. Kind follows the
  backends: a GPU-class backend makes it `gpu` whatever its PCI class (AMD
  Instinct reports `0x1200`), an NPU-class one `npu`, otherwise
  `accelerator`; with no backend listed, a display function is `gpu`, and
  any other takes its kind from the driver its `modalias` matches
  (`amdgpu` gives `gpu`, `amdxdna` `npu`), else `accelerator`.
  A PCI display device from a vendor with no backend in the set (a server's
  ASPEED BMC, QEMU, Bochs, virtio or Hyper-V video, WSL2's Microsoft vPCI
  adapter) is not an accelerator: it is left out of `devices`, so it changes
  neither topology nor the `integrated` rule. A device from a vendor with a
  backend is kept whatever driver is bound; unbound (an NVIDIA GPU whose
  module failed to load) or bound to a non-compute driver (`vfio-pci`,
  `radeon`), it is `not_accessible` with `kernel_driver_missing` and an
  empty backend list, and Torch's vendor detection counts it as today.
  Vulkan devices of CPU type (llvmpipe) never become devices; one without
  PCI bus info joins a device only by `VkPhysicalDeviceIDProperties`
  `deviceUUID` matching its CUDA UUID (Jetson), and otherwise (Mesa's `dzn`
  on WSL2) never becomes one.
- **Backends** are a closed set that grows only by a Pumas change that
  amends this ADR, each with a class: GPU `cuda`, `rocm` (HIP), `metal`,
  `vulkan`, `sycl` (Level Zero), `musa`; NPU `openvino`, `coreml`, `xdna`
  (XRT), `cann`; accelerator `bang`, which ranks with GPUs; CPU `cpu`, a
  host backend that is always present. `openvino` and `coreml` rank as NPU
  class even when they target a GPU, since NPUs are why Pumas selects them.
  A device lists the backends that its driver or a probe says it supports
  (not every backend of its vendor, so an old GPU is not sent to install a
  driver that cannot help), each with its own access. `ordinal` is the
  device's index in that backend's enumeration, when a probe establishes it;
  for `cuda` it is PCI bus order (from `cuDeviceGetPCIBusId`), matching
  launches, and launches write UUIDs where they can. `facts` is a string map
  so UniFFI can carry it.
- **Host** facts: `glibc`, `cpu_features`, and `wsl`, which ADR 0014 uses
  for notes only.
- **Identity** survives a reboot: the PCI address (on Windows from
  `DEVPKEY_Device_BusNumber` and `DEVPKEY_Device_Address` [W8], with
  `DEVPKEY_Device_LocationPaths` [W6] as a fallback key) or a vendor UUID.
  The Windows LUID and Metal `registryID` join probes within one observation
  and are never stored; an Apple Silicon Mac's one GPU is `apple:gpu` and
  its Neural Engine `apple:ane`. PCI
  domains are parsed as numbers and printed with at least four hex digits,
  so `nvidia-smi`'s `00000000:02:00.0` and sysfs's `0000:02:00.0` merge, and
  a VMD domain `10000` keeps five.
- **Memory** roles: `local` (a discrete GPU's VRAM, an APU's carve-out,
  Ascend HBM) or `shared` (allocates from the host pool, up to `limit_bytes`
  when known).
- **Integrated** (`true`, `false` or `null`) comes from a documented signal,
  never from shared-memory figures, which discrete GPUs also report (amdgpu
  GTT, DXGI `SharedSystemMemory`): DXCore's `IsIntegrated` [W7]; amdgpu's fusion
  flag `AMDGPU_IDS_FLAGS_FUSION` [A7]; xe's `HAS_VRAM` config flag clear
  [I4]; i915's memory regions without a device region [I7]; CUDA's
  `CU_DEVICE_ATTRIBUTE_INTEGRATED` through `nvidia_driver.rs`'s existing
  attribute call [N6]; `hasUnifiedMemory` [P1]; otherwise Vulkan's
  `INTEGRATED_GPU` type [V4]. Among GPUs, only an integrated GPU gets a
  shared role. A
  discrete GPU's GTT or shared range is ignored. When no signal is readable
  (no render-node access), `integrated` is `null` and estimates involving
  that device are `unknown` with that reason; other devices' fits, such as
  a discrete GPU's local pool, are unaffected.
- **Topology**: `discrete`, `unified` (every GPU shared), `mixed`, `none`,
  or `unknown` when a GPU's `integrated` is `null`. NPUs and `accelerator`
  devices do not change it, even with local pools (Ascend HBM). Until
  phase 4's xe query, an xe-bound Intel GPU's signal comes from the Vulkan
  child probe alone, so without it topology stays `unknown`.
- **Access** is per backend: `accessible`, `unknown` (no capable probe
  result), or `not_accessible` with one reason per cause, each with its
  guidance link (section 2). A device is `accessible` when any backend is;
  the GUI shows the rest.

**Host free memory.** This ADR owns the figure, and ADR 0014's launch check
reads it. From phase 0 every OS has a `host` pool from today's sysinfo
figure; on Linux, `MemAvailable`, today's figure and NVIDIA's baseline
[N3], on every host; swap is never counted. Under a cgroup v1 or v2 memory
limit (the smallest `memory.max`, or v1 limit, on the path to the root),
`host` total is at most the limit and `host` free at most the limit minus
the usage that is not reclaimable cache (v2 `memory.current` less
`memory.stat` `inactive_file`; v1 `usage_in_bytes` less
`total_inactive_file`); the cap applies to `host` only, since it is not
per node.

**NUMA.** On a Linux host with more than one NUMA node, the host pool is
split into one pool per node (`host:node<n>`, from
`/sys/devices/system/node/node<n>/meminfo` [K2], which has no
`MemAvailable`: `host` free is shared out in proportion to each node's
`MemFree + Active(file) + Inactive(file) + SReclaimable`, and each share is
capped at that node's own sum and its total, floored at 0). Like
`MemAvailable`, `host` free counts page cache, including a running
runtime's mapped weights. Node free figures are shares of the capped
`host` free and never exceed it; node totals are reported uncapped,
so under a cgroup limit they need not sum to `host` total. Node pools
partition `host`; they are not further pools. A runtime is bound to the
nodes in its launch's effective `cpuset.mems` (its cgroup's) or an
inherited `MPOL_BIND` memory policy (`numactl --membind`, read with
`get_mempolicy`), so Pumas configures nothing new; ADR 0014 adds
explicit binding. A CPU charge goes to the node the runtime is bound to,
or to `host` when it is unbound, and `host` counts
both; a launch bound to several nodes (CPU tensor parallelism) charges each
node its rank's share of the runtime's split. A shared role draws from
`host`.

**No double counting** (later sections refer to this rule). Each pool is
counted once. Bytes a device takes through a shared role are charged to the
host pool and checked against the device's limit; they are never also free
device memory, and the host's "used" already includes them. On a device
with no local pool, `gpu`, `hybrid` and `cpu` draw from one pool, so
`hybrid` frees nothing and the estimate says so.

### 2. Detection

`AcceleratorProbe` replaces `GpuMonitor` inside Pumas, one implementation
per source; the public `GpuMonitor`, `GpuInfo`, `NvidiaSmiMonitor`,
`GpuDeviceMemory`, `parse_device_memory` and `ResourceTracker::gpu_devices`
stay as deprecated adapters over the report (`GpuInfo`'s `usage` and
`temp` keep today's `nvidia-smi` read, first NVIDIA GPU only), so no public
item is removed
(new struct fields are the accepted break of section 7). Each probe reports
a state: `found` (devices and pools), `none_found` (it ran and saw no
device), or `unavailable` with a reason ("`amd-smi` not on PATH", "parse
failed at line 3", "built without the `gpu-monitor` feature"). `gpu-monitor`
gates only vendor-tool runs (`nvidia-smi`, `amd-smi`, `xpu-smi`,
`tegrastats`), as documented today; system sources stay ungated, the CUDA
driver probe stays under `nvidia-driver`, and the Vulkan child probe, which
loads every driver, runs only under `process-manager`; phase 0 updates
`rust/README.md` to say so. A missing source is never a silent zero.
Sources, in order of preference:

1. **System sources without a vendor SDK**: Linux sysfs (PCI, DRM, accel
   [K1]) and DRM queries, Windows DXGI and DXCore, macOS `sysctl`, Metal
   and Core ML.
2. **Vendor tools** (UUIDs, per-process memory, devices without a DRM or
   accel node), only when on `PATH`, with a timeout, through the owned
   child environment.
3. **The Vulkan loader**, in a child probe with a timeout (it loads every
   installed driver), under the same environment the runtime gets; devices
   are matched by `VK_EXT_pci_bus_info` [V3] and the ordinal is the raw
   enumeration index, which llama.cpp's variable uses [V2]. The CUDA
   driver probe runs in the same kind of child, with visibility variables
   cleared, so Pumas holds no GPU handle and sees every GPU. Child probes
   run Pumas's own registered executable; an embedding host that registers
   none keeps today's in-process CUDA attribute read, and gets the Vulkan
   probe as `unavailable` with that reason.
4. **Runtime self-reports** after install (llama-server `--list-devices`
   [L3], OpenVINO devices [O1], Torch) enrich that runtime's view.

**WSL2.** The GPU is reached through `/dev/dxg`; sysfs PCI shows only
Microsoft's paravirtual adapter (vendor `1414`), whose address is not the
host bus id, so it is left out as above and the CUDA driver probe through
`/usr/lib/wsl/lib` supplies the device, with its identity from
`cuDeviceGetPCIBusId` [N6].

**Access checks**, before a device is offered:

- `permission`: the node the bound driver uses (`/dev/accel/accelN`,
  `/dev/kfd`, `/dev/davinciN`; for Vulkan, `sycl` and OpenVINO's GPU,
  `/dev/dri/renderD*` on Mesa and Intel drivers, or `/dev/nvidiactl` and
  `/dev/nvidia<N>` on `nvidia`)
  fails `access(2)` for read and write, so nothing is opened; the detail
  names the node's group and mode, and the guidance says that joining the
  group takes effect after a new login and a Pumas restart. When the group
  database lists the user but the process lacks the group, the detail says
  a restart is needed.
- `user_space_driver_missing`: the kernel driver is bound but a host-owned
  user-space driver is not found (by the dynamic loader for libcuda, Intel's
  compute runtime and the NPU driver; for Vulkan only the child probe
  decides, and without it a missing ICD leaves Vulkan `unknown`; a host
  Vulkan loader, `libvulkan.so.1`, that the dynamic loader cannot find is
  this reason, not `unavailable`). Libraries
  a build may bundle (HIP and ROCr, the SYCL runtime, the Level Zero loader,
  OpenVINO) are never checked here; a build's own library check runs at
  launch under that build's environment and its reason attaches to that
  launch only.
- `kernel_driver_missing`: the PCI device has no bound driver, or one with
  no compute path (`vfio-pci`, `radeon`).
- `resource_limit`: a documented limit is too low, such as XDNA's locked
  memory [X1].
- `user_override`: the user marked the backend unusable; the probe's own
  state is shown beside it.
- `unsupported_device`: the device cannot run the backend's builds, such as
  a Metal device without the GPU family its runtimes require, or a GPU
  whose `gfx` target an installed ROCm build lacks (section 5).

Guidance quotes the vendor (for Intel's NPU: membership of `render` or
`video`, and the driver packages [IN1]).

| Device | Detection | Pool and limit | Backends |
| --- | --- | --- | --- |
| NVIDIA discrete | sysfs PCI; DXGI; `nvidia-smi` [N1], NVML [N2] | local VRAM | `cuda`, `vulkan` |
| NVIDIA DGX Spark, Jetson | CUDA driver; `nvidia-smi` without memory [N3]; `tegrastats` [N5] | host pool from `/proc/meminfo` | `cuda`, `vulkan` |
| Apple Silicon | `sysctl hw.memsize` [P2]; Metal [P1]; Core ML devices [P5] | host pool; `recommendedMaxWorkingSetSize` [P1] | `metal`, `coreml` |
| AMD discrete | amdgpu sysfs `mem_info_vram_*`, `unique_id` [A1]; DXGI; `amd-smi --json` [A2] | local VRAM | `rocm`, `vulkan` |
| AMD APU | fusion flag [A7]; `mem_info_vram_*`, `mem_info_gtt_*` [A1]; DXGI [W1], DXCore `IsIntegrated` [W7] | carve-out local; GTT shared, limit `mem_info_gtt_total` | `rocm`, `vulkan` |
| AMD XDNA | accel `amdxdna` [A6]; `xrt-smi` [X1] | host | `xdna` |
| Intel Arc, iGPU | xe memory regions [I4]; i915 regions [I7]; DXGI; `xpu-smi -j` [I1]; Sysman [I3] | Arc local; iGPU shared | `sycl`, `openvino`, `vulkan` |
| Intel NPU | accel `intel_vpu` [K1], [IN1]; DXCore NPU type [W5] | host | `openvino` |
| Huawei Ascend | sysfs PCI; `/dev/davinciN` [C8]; `npu-smi info` [C2] | local HBM | `cann` |
| Moore Threads, Cambricon, Hygon | sysfs PCI; `mthreads-gmi` [C1], `cnmon` [C4], `hy-smi` [C5] | local | `musa`, `bang`, `rocm` (DTK) |

Other Chinese accelerators (Biren, Iluvatar, MetaX, Kunlunxin, Enflame
[C6]) are added **by declaration**: when a runtime for one is proposed, a
Pumas change adds its backend to section 1's set, its probe and a fixture.
The user override covers only devices and backends already in the set.
Intel and Kunlunxin both ship `xpu-smi`, so the probe checks the vendor
first.

**Intel on i915.** Without `CAP_PERFMON`, i915 reports `unallocated_size`
equal to the probed size [I7], so it is never read as free memory; an Arc
card's use comes from xe, Sysman or `xpu-smi`, else it is `unavailable`.

**Windows.** DXGI gives each adapter's memory; DXCore enumerates NPUs by
hardware type [W5]. DXGI `CurrentUsage` [W2] and Vulkan `heapUsage` [V1]
are the calling process's own use, so for non-NVIDIA GPUs on Windows the
fit uses the OS budget DXGI reports and says "OS budget" (owner default,
2026-12-14); device-wide use is `unavailable`. Windows derives the shared
maximum from RAM [W4]; Pumas reads it from DXGI, never computes it.

**User override** (owner default, 2026-12-14). A user can declare a device
or backend the probes missed, mark one unusable, or mark a `not_accessible`
backend usable; launch then proceeds with a note, and the probe's finding
stays shown beside the override. Overrides are host
settings in a new `accelerator-overrides.json` in Pumas's data directory,
which older versions never read, read and written through additive
`get_accelerator_overrides` and `set_accelerator_overrides` methods (JSON-RPC
and native). Status, fit and build matching see them; their devices carry
`"sources": ["user"]`, and they never hide a probe's finding.

### 3. Unified memory

**Apple Silicon** (priority 1). One `metal` GPU with a shared role; the
Neural Engine is a `coreml` NPU (section 4).

- Host total from `hw.memsize` [P2], free from the OS's available memory
  through `sysinfo`. `recommendedMaxWorkingSetSize` [P1] is the limit for
  one runtime process: a model's bytes are checked against it, and
  system-wide headroom against host-pool free memory, with the reason
  naming both. `currentAllocatedSize` covers only the calling process, so
  device-wide Metal use is `unavailable`, as on Windows.
- The memory-pressure dispatch source [P3] refreshes the report; while
  pressure is warning or critical, the estimate's `reason` names it.
- `iogpu.wired_limit_mb` raises the limit, as MLX documents [P4]; a refusal
  names it.
- llama.cpp's Metal build and Torch's MPS use this; the sidecar's `mps`
  device maps onto the host pool.

**Other unified memory** (priority 2):

- **AMD APUs on Linux.** The carve-out is the BIOS reservation, which AMD
  recommends keeping small; GTT defaults to about half of RAM and is raised
  through TTM's `pages_limit` [A4]; `gttsize` is deprecated [A5].
- **AMD APUs on Windows.** `DedicatedVideoMemory` and `SharedSystemMemory`
  [W1]; on a `UMA` adapter the local segment is system memory [W3], so the
  probe never adds the two.
- **DGX Spark (GB10).** The NVIDIA probe keeps a GPU whose memory is "Not
  Supported" and gives it `integrated: true` and a shared role: [N3]'s UMA
  memory, reported that way, is GB10's documented integrated signal,
  alongside the CUDA attribute. NVIDIA suggests reading
  `/proc/meminfo` and considering swap reclamation, and free huge pages
  when huge pages are configured [N3]. The host pool keeps section 1's
  `MemAvailable` without swap; when `HugePages_Total` is above zero, the
  free huge pages become a separate limit on this GPU's shared role only,
  following NVIDIA's sample formula.
- **Jetson (Orin, Thor; JetPack).** CPU and GPU share memory [N5]; the
  device comes from the CUDA driver probe, use from `tegrastats` when
  present.
- **Linux arm64 providers.** llama.cpp ships arm64 CUDA 13 and Vulkan
  builds [L2] and Ollama a `jetpack6` archive. An upstream archive's glibc
  floor is the highest `GLIBC_x.y` its ELF files need, recorded per release
  when first downloaded; a build above the host's glibc is refused at
  install with that reason (llama.cpp's arm64 archives are built on Ubuntu
  24.04, so on JetPack 6 they are refused and Ollama's `jetpack6` stays the
  working default); Pumas's ONNX Runtime CUDA,
  trellis.cpp and Basalt builds are x86_64 only. PyTorch publishes Linux
  aarch64 CUDA wheels [PT1], so phase 2 discovers Torch for DGX Spark from
  the index as on x86_64. Jetson Orin (JetPack 6) needs JetPack-specific
  wheels and stays refused; Jetson Thor (JetPack 7, CUDA 13) uses the same
  index, and a wheel whose architecture list (`torch.cuda.get_arch_list()`)
  lacks its compute capability is refused at launch with that reason. Each
  refusal says so; the support record lists the rest.

**Fit.** The local pool first when the runtime puts weights there, then the
host pool within the shared limit. The reason names the failing limit ("GTT
limit 64 GB", "Metal working set 96 GB") and the host setting that raises
it.

### 4. NPUs

NPUs are reported like GPUs, with a `shared` role on the host pool (Ascend:
local HBM). Without a runtime-reported limit, an NPU's fit is the host
pool's.

| NPU | Runtime paths | Limits |
| --- | --- | --- |
| Intel NPU | OpenVINO device `NPU` [O1]; OpenVINO GenAI LLMs with symmetric 4-bit weights [O2]; llama.cpp OpenVINO archives, `GGML_OPENVINO_DEVICE` [L4] | needs the Level Zero NPU driver [IN1]; llama.cpp's OpenVINO backend has no CPU fallback [L4] |
| AMD XDNA | Ryzen AI: ONNX Runtime GenAI, NPU-only and hybrid on Windows 11 [X2], [X3]; Linux NPU-only, Ubuntu 24.04, kernel ≥ 6.10, Strix Point or newer [X2] | locked-memory limit [X1] |
| Apple ANE | Core ML via `MLComputeUnits` [P5]; ONNX Runtime CoreML option `MLComputeUnits=CPUAndNeuralEngine` [O3] | no memory or use figure [P5] |
| Huawei Ascend | TorchNPU [C9]; vLLM-Ascend on Atlas 800I A2/A3, 300I Duo, 950PR/950DT [C8]; MindIE, container images with CANN [C13]; llama.cpp CANN source build [L1] | `ASCEND_RT_VISIBLE_DEVICES` is trial-use [C3] |

For builds that can also target a GPU or CPU (`openvino`, `coreml`), an NPU
is chosen explicitly through `specific_device` with its `accelerator_ids`,
and `gpu` and `hybrid` never include NPUs, with two exceptions: builds that
cannot target a GPU (below), and ONNX Runtime CoreML's `gpu` keeps today's
default (all compute units) so saved profiles do not change, and its
`reason` says the ANE may be used; `specific_device` on the Metal GPU gives
CPU and GPU only. `auto` keeps each runtime's own default: CoreML's includes
the ANE, OpenVINO's is the CPU [L4], and the estimate's `reason` says which.
An OpenVINO build in `gpu` mode with no selection writes
`GGML_OPENVINO_DEVICE` with the GPU names from the runtime's self-report, as
a list (`GPU.0,GPU.1`) when the mode uses several [L4]. For builds whose
backends cannot target a GPU (`cann`, `xdna`), `auto` and `gpu` mean that
NPU set, and several devices are selected as for GPUs. Run options gain an
additive estimate per accessible accelerator for that selection. Selecting
the ANE for an ONNX Runtime CoreML launch sets
`MLComputeUnits=CPUAndNeuralEngine`, and the reason says the ANE is
requested, not guaranteed [O3].

**Xiaomi: tracked, not implemented.** The XRING O1 is a phone and tablet
SoC [C7]; the XRING O100 accelerator was announced for 2027 with no product
or SDK [C10]; MACE has had no release since 2022 [C11]; MiMo is a model
family that runs through existing providers [C12].

### 5. Build selection

Selectors read the report instead of probing. Flavours map to backends:

| Provider | Mapping |
| --- | --- |
| llama.cpp | `cpu` → `cpu`; `metal`; `cuda-*` → `cuda`; `rocm`, Windows `hip` → `rocm`; `sycl*` → `sycl`; `vulkan`; `openvino` (phase 4). Qualcomm `snapdragon` and `opencl-adreno` builds are tracked, not listed. No MUSA or CANN archives exist [L1], [L2]. |
| Ollama | base → `cpu` plus its runners' GPU backends; base plus the `-rocm` add-on → adds `rocm`; base plus the `-jetpack6` add-on → `cuda` (Jetson), each installed as one set, like llama.cpp's Windows CUDA archive with its cudart archive; `-mlx` tracked, not listed |
| Torch | `detectedGpuVendors` comes from the report's GPUs on any bus (Jetson's GPU is a platform device), keeping only NVIDIA, AMD and Intel (on Windows, NVIDIA only when `cuda` is accessible, as today's driver probe requires), so `TorchGpuVendor` is unchanged; a report whose GPU probes were all `unavailable` gives today's "inconclusive" status, while a Windows host whose probes ran and found no NVIDIA GPU now gets `matches` (CPU wheels) or `none` instead of `inconclusive`, and WSL2, whose only PCI display device today is vendor `1414`, now gets `cu*` from the CUDA-probed GPU (both in the release notes); `cu*` → `cuda`; `rocm*` → `rocm`; `xpu` → `sycl` (official XPU wheels [I5]; phase 4 work); `cpu` → `cpu`, and on macOS also `metal`. Its host filter (`visible_build`) is kept as today, an explicit exception to "observations never gate install", until ADR 0014's manifests replace Torch's install strategy. |
| ONNX Runtime | `+cuda*` → `cuda`; `+cpu` → `cpu`, and on macOS also `coreml` and `metal` |
| trellis.cpp | `cuda*` → `cuda`; `rocm`; `vulkan` |
| Basalt | every build → `cuda` |

- **Observations rank; they never gate install** (as ADR 0014). Install is
  refused for `os`, `arch` or install `requires` (`cpuFeatures`, `glibc`)
  and by today's artifact-availability checks (ONNX Runtime CUDA library
  wheels, a missing upstream build), which stay; observations never add a
  refusal, so every build that installs today still does. A build whose
  backend is `none_found` or `unknown` (no probe yet, or `unavailable`)
  installs with that warning; a `not_accessible` device's reasons are
  shown. Launch refuses only an explicit `accelerator_ids` selection of a
  device that a probe tried and found `not_accessible` for the build's
  backend, naming the user override (section 2) as the remedy; a
  static-only finding, no selection, or a legacy `device_id` launches as
  today with the reasons as a warning, so a wrong access check never
  breaks a working profile.
  Section 6 lists the other launch refusals, all for new selections.
- **Backend state.** A backend is `unknown` when every probe able to
  establish it did not run or was `unavailable`; a capable probe's
  `none_found` wins over another's `unavailable` (such as `amd-smi` not on
  `PATH`). Vulkan, `cuda` on WSL2 and `openvino` have no system-source
  probe: system access checks can still make them `not_accessible`, but only
  their child or runtime probe makes them `accessible`, and a probe that
  opened the device wins over a static check, whose finding stays as a note.
  For Vulkan, whose ICDs may not need the checked node, a failed static
  check with no probe result leaves it `unknown` with the finding as a note.
- **Ranking.** From phase 0, three tiers: accelerator builds whose backend
  is accessible, or `unknown` on a device the system probes found; then
  `cpu` builds, followed by every other `unknown` build (so on Windows
  before phase 2 a build that is only `unknown` does not displace the CPU
  default); then builds whose backend is `none_found` or only
  `not_accessible`, or whose `requires` the report already fails on every
  device (`cudaDriverMajor`, `computeCapability`), each with its reason and
  still installable. Within a tier, both the install default and the ranked
  version list follow the installer's flavour order (Linux gains `cuda-13`,
  `cuda-12` after `vulkan`; on Windows upstream's `rocm` archive takes
  `hip`'s place), and the GUI's first entry is the default; a host whose
  Vulkan is only `unknown` (an embedding host without child probes, or a
  probe timeout) keeps Vulkan ahead of an accessible `sycl`, and of `rocm`
  until phase 3. The default build is the first ranked; when only tier 3 has
  builds (trellis.cpp on a host with no matching GPU), the first is
  preselected with its warning, as trellis.cpp's Vulkan is today. When an
  OS's system probes exist and are themselves `unavailable` (sysfs
  unreadable in a sandbox), the installer keeps today's heuristic (device
  nodes, then its flavour order) and says so. On an OS with no system probe
  yet (Windows before phase 2, macOS before phase 1), the vendor and child
  probes decide, and "found by the system probes" means found by any probe
  that reports a PCI identity. These defaults change on purpose, and the
  release notes list them: on Windows, llama.cpp's installer today picks the
  CPU archive and now picks the first GPU build the driver can run (a CUDA
  12 driver gets `cuda-12`); on Linux, a host whose Vulkan is `none_found`
  or `not_accessible` (an NVIDIA server with no Vulkan ICD) moves from the
  Vulkan archive to its accessible backend's build, or to CPU when none is;
  trellis.cpp without `/dev/kfd` access moves from ROCm to Vulkan (below);
  WSL2, which today gets the CPU archive (or Vulkan where WSLg exposes a
  render node), moves to CUDA when the CUDA child probe finds a GPU; and
  from phase 3, Linux hosts whose default GPU is AMD (an AMD discrete GPU,
  or an APU with no other discrete GPU) move from Vulkan to ROCm when the
  downloaded build covers their GPU's target (Ollama's `-rocm` add-on
  included; a GPU it does not cover has downloaded ROCm before Vulkan is
  recommended, which the notes say). Ranked lists also reorder other
  providers (ONNX Runtime `+cuda*` above `+cpu` on NVIDIA hosts). So that
  ranking never shows a variant of an installed version as an update,
  `latestStable` is chosen by version and, among that version's variants,
  prefers an installed one, else the classifier's unranked order;
  `is_newer_than_installed` compares llama.cpp build numbers without the
  `+flavour`; and EnginePage reads the backend's `newer_than_installed`
  instead of comparing tags. From phase 0, `rocm` is established on Linux by
  an amdgpu-bound PCI device plus an `access(2)` check on `/dev/kfd`
  (stricter than `HostGpu`'s existence test today: a user without kfd
  access, who cannot run ROCm, now gets Vulkan recommended with the
  `permission` reason), so trellis.cpp keeps recommending its ROCm build
  first wherever ROCm can run. From phase 3, llama.cpp and Ollama also rank
  `rocm` above `vulkan` when an AMD device is one the runtime uses by
  default (an AMD discrete GPU is present, or no other vendor's discrete GPU
  is), with Vulkan the fallback when ROCm is unknown or refused; a host with
  an AMD iGPU and an NVIDIA discrete GPU keeps today's order. Once an
  installed ROCm build has recorded `unsupported_device` for a device, later
  rankings for it put Vulkan first. The ROCm target check runs at launch:
  the device's effective target (its `gfx` name from the KFD topology or
  amdgpu sysfs, or `HSA_OVERRIDE_GFX_VERSION` when the launch environment
  sets it) is compared with the targets compiled into the installed build's
  code objects (offload bundles or per-`gfx` rocBLAS files), a generic
  target (`gfx11-generic`) covering its family. A GPU the build lacks gets
  `unsupported_device` for `rocm`; under the launch rule above, an explicit
  `accelerator_ids` selection is refused, and a launch with no selection or
  a legacy id launches as today with the warning, each offering the Vulkan
  build; when the check cannot decide, the state is `unknown`. The same
  check runs on a freshly downloaded ROCm archive before it becomes the
  default or a profile's build: when its targets lack the device's (only
  devices the runtime uses by default count), Vulkan is recommended instead
  and the ROCm build stays installed with that reason. NVIDIA keeps today's
  order.
- **Requires.** `cudaDriverMajor` and `computeCapability` read device facts
  `cuda_driver_major` and `compute_capability`; `cpuFeatures` and `glibc`
  read `host`. Numbers and versions compare numerically, lists by
  membership. Today's providers use `requires` for ranking only, with no
  new launch check (trellis.cpp keeps its own); once ADR 0014 lands, driver
  keys are checked at launch against the selected device, or with no
  selection every device the build would use. A
  build's CUDA major comes from its archive name; upstream llama.cpp
  archives declare no compute capability, so on Jetson and DGX Spark they
  are offered with that note. trellis.cpp keeps its own minimum (CUDA 13
  only when every NVIDIA device meets it), and its order within a tier is
  `recommended_build`, read from the report, first, then
  `TrellisBuild::ALL`. Today an arm64 CUDA build of llama.cpp is refused at
  install, because Pumas supplies CUDA libraries for Linux x64 and Windows
  x64 only (`llama_cpp_cuda_selection`); that stays until phase 2 adds
  aarch64 libraries (sbsa wheels or upstream's arm64 `cudart` companion).

When ADR 0014's manifests land, `variants` replace these mappings and the
manifest's order replaces the fixed order, matched by the same code. New
NPU runtimes (OpenVINO GenAI, Ryzen AI, vLLM-Ascend, MindIE) arrive as
plugins.

### 6. Visibility and placement

| Backend | Variable | Id form | Hide all |
| --- | --- | --- | --- |
| `cuda` | `CUDA_VISIBLE_DEVICES`, `CUDA_DEVICE_ORDER=PCI_BUS_ID` | UUID or index [N4] | empty [N4]; Ollama `-1` [OL1] |
| `rocm` | `HIP_VISIBLE_DEVICES` (llama.cpp, Torch, trellis.cpp); Ollama: `ROCR_VISIBLE_DEVICES` [OL1] | HIP index; for ROCR a `GPU-` UUID [A3] | Ollama: `ROCR_VISIBLE_DEVICES=-1` [OL1] |
| `sycl` | SYCL runtimes (llama.cpp): `ONEAPI_DEVICE_SELECTOR` | `level_zero:<n>` [I6] | none documented |
| `sycl` | Level Zero, used for Torch `xpu`: `ZE_AFFINITY_MASK` | Level Zero device index [I2] | none documented |
| `openvino` | llama.cpp `GGML_OPENVINO_DEVICE` [L4] | a name from the runtime's device list (`CPU`, `GPU`, `GPU.<n>`, `NPU`) [O1] | `CPU` |
| `vulkan` | `GGML_VK_VISIBLE_DEVICES` (llama.cpp [V2], Ollama [OL1], trellis.cpp, which is GGML-based) | raw enumeration index | Ollama: `-1` or `OLLAMA_VULKAN=0` [OL1] |
| `musa` | `MUSA_VISIBLE_DEVICES` [C1] | index | none documented |
| `cann` | `ASCEND_RT_VISIBLE_DEVICES` [C3] | device IDs, ascending | none documented |
| `bang` | `MLU_VISIBLE_DEVICES` [C4] | index | none documented |
| `metal`, `coreml`, `xdna`, `cpu` | none | — | — |

- A launch with a selection, or in CPU mode, writes an entry for every
  backend in its build's backend set: the selected device's id where the
  device has that backend, otherwise the
  hide-all value, which may be per runtime (provider code carries it until
  ADR 0014's `deviceSelection` does). An `accelerator_ids` selection in
  which any selected device lists no backend of the build's set is refused
  with that reason, never launched on the CPU or on hidden devices; the
  picker lists only devices with the profile build's backend. No launch
  writes a backend's variable
  that its build does not use, with two exceptions: the CPU-mode fallback
  below and the legacy fallback under saved selections. Where
  neither a hide-all value nor a flag (llama-server `--device none` [L3],
  used only when the build's `--help` lists it, as `llama_cpp_fit_defaults`
  already parses)
  exists, CPU mode keeps today's empty CUDA, HIP and ROCR writes with a note
  and is never refused; a device selection that needs one is refused with
  that reason. `ZE_AFFINITY_MASK` is written only for a `sycl` GPU
  selection, never for an OpenVINO NPU launch. When a build has both `cuda`
  and `rocm` and an AMD GPU is selected, the `cuda` hide-all value is not
  written, because HIP also reads `CUDA_VISIBLE_DEVICES` [A3]; the NVIDIA
  GPU is left out through the runtime's device flag (`--device` [L3]) or,
  for a runtime without one (Ollama), the selection is refused with that
  reason. Phase 3's mixed fixture covers it.
- A new selection on a backend whose ordinal no probe establishes uses the
  runtime's own device name from its self-report (llama-server
  `--list-devices`, `--device` [L3]), matched to the report's device by
  identity when the self-report carries one, otherwise only when name and
  total memory are unique among that backend's devices, or is refused with
  that reason, except that when the device is reached through another
  backend of the build whose ids are established, the unestablished
  backend gets its hide-all value (Ollama `GGML_VK_VISIBLE_DEVICES=-1`)
  instead; a
  legacy `device_id` in that case keeps today's writes with a note.
- With a selection, Pumas's entries replace inherited values, and other
  allowlisted visibility variables are removed (ROCm honours
  `CUDA_VISIBLE_DEVICES` [A3]). With no selection, inherited values pass
  through as today and the report notes them; the MoE planner, fit and
  `memory_bands` resolve them through the report to the device subset the
  runtime will see, as the planner does today, and an inherited value that
  does not resolve keeps today's behaviour (the reason is logged and
  llama.cpp places on its own). The one no-selection write is OpenVINO's
  `gpu` mode (section 4), since its runtime default is the CPU. New
  variables join the child
  environment's allowlist in the phase that adds their backend.
- ADR 0014's `deviceSelection` names the entry it uses, or its own
  variable or flag.
- **Saved selections.** Profiles, per-model serve overrides, the serve
  request (`ModelServingConfig`) and served status (`ServedModelStatus`)
  gain optional `accelerator_ids` (clients also send `device_id` where one
  exists, since an older Pumas ignores the new field; a list, so
  multi-device selections and `tensor_split` keep working), which store a
  device's vendor UUID where it has one (NVIDIA `GPU-`, amdgpu `unique_id`),
  since PCI addresses move when cards do, and its report id otherwise;
  resolution accepts either; the GUI picks them from the report's devices
  instead of a free-text id, and status and `memory_bands` use them. For a
  backend whose ordinal no probe establishes yet (`rocm` before phase 2),
  the free-text `device_id` entry stays and is written as today; `device_id`
  is kept, so an older Pumas launches them as before. A legacy `device_id`
  with no `accelerator_ids` is read entry by entry (comma lists included) in
  the namespace it was written for: a CUDA index in PCI order, a `GPU-` UUID
  or `cuda:N`, or on a host with no NVIDIA GPU a HIP index. Basalt's
  override indices were written without `CUDA_DEVICE_ORDER=PCI_BUS_ID`, so
  they are treated as not resolving. It resolves through the report to a
  device, which then gets the build's backend ordinal (on this host, `0`
  with a Vulkan build gives the RTX 5090's Vulkan index) only when that
  device is one the runtime already uses by default (for llama.cpp, not an
  iGPU beside a discrete GPU [L5]); otherwise the launch keeps today's
  writes, with a note suggesting a re-save from the picker. If any entry
  does not resolve, or resolves to a device without the build's backend (a
  ROCm build with a saved `0` that names an NVIDIA GPU on a mixed host), the
  launch keeps today's exact writes for that path (CUDA, HIP and ROCR;
  Basalt's override, CUDA only), with a note. A raw legacy value is never
  copied into a Vulkan, oneAPI or OpenVINO variable; only the resolved
  device's own ordinal is written. llama.cpp's MoE planner takes its devices
  from the resolved selection. A selection saved with `accelerator_ids` that
  resolve to no device is refused, never launched on all devices, but only
  when a probe able to establish that id form ran (`found` or `none_found`);
  when those probes are `unavailable` (an `nvidia-smi` timeout), the launch
  uses the stored `device_id` as today, with a note, or, with no `device_id`
  stored, is refused with that reason; a `specific_device` profile with
  neither field shows a note. When every selected device is NVIDIA, a new
  Pumas writes their `GPU-` UUIDs, comma-separated, to `device_id`, which an
  older Pumas resolves; otherwise it keeps the profile's previous
  `device_id` while the selection still resolves to the same device, or
  while the legacy id cannot be resolved (a HIP index before phase 2), so
  legacy requests keep matching, and omits it for a new selection (never an
  empty string, which an older Pumas rejects), so an older Pumas never sends
  a new id to CUDA variables. A profile re-saved from the new picker may
  thus change its `device_id` from `0` to UUIDs, which consumers of
  `ServedModelStatus` see. Request matching in `serving/placement.rs`
  resolves both sides to a device, legacy ids as above, and compares the
  devices; when either side does not resolve, it compares the strings
  exactly, as today.

**Placement and fit** read pools:

- With no selection, `gpu` and `hybrid` use the accessible devices that
  list the build's backend, inherited visibility allows, and the runtime
  uses by default: llama.cpp
  adds integrated GPUs only when no discrete GPU is found [L5], so on this
  host its Vulkan build uses the RTX 5090 alone under the default split.
  A new method, `get_model_run_options_for_profile` (JSON-RPC and Rust),
  takes a `profile_id`; `get_model_run_options` keeps its signature and
  params (`ModelIdParams` denies unknown fields), and an older Pumas
  answers the new method as unknown, with a reason. With
  it, the new fields use that profile's installed build, list only the
  modes it supports and report `unknown` with a reason when none is
  installed. Through `get_model_run_options`, existing fields are computed
  as today, `pools`
  is filled, and the per-build fields (per-accelerator estimates,
  `pool_fit`, `charges`) are absent.
- `gpu` charges each device's local pool, then the host pool within its
  shared limit. `hybrid` splits between them; with no local pool it equals
  `gpu`. CPU builds and CPU mode charge the host pool.
- `PlacementFit` keeps its values. `PlacementEstimate` gains `pool_fit`
  (the `PlacementFit` under the pool rules, beside today's `fit`),
  `charges` (`[{pool, bytes}]`, every pool it uses), `pool` (the pool or
  limit that
  did not fit) and `reason` (the limit, the setting that raises it, the "OS
  budget" basis, pressure, or that `hybrid` frees nothing). A shared limit
  reports as `exceeds_gpu_memory` in the new fields. The pool rules above
  apply to `charges` and the new estimates; the existing `vram_bytes`,
  `ram_bytes`, `fit` and `placements` keep today's values (section 7).
- The estimate stays advisory. At launch, today's planners re-run with fresh
  readings and refuse only where they already refuse (llama.cpp's MoE
  planner in `gpu` mode); no new memory-fit refusal is added, and the
  planner never refuses a launch whose legacy id never reached it before
  (`cuda:N`, or an id newly mapped to a non-CUDA backend; llama.cpp places,
  with a warning); a legacy id that resolves today keeps today's refusal.
  The MoE planner receives only devices with a `local` pool and no `shared`
  role (discrete GPUs, Ascend HBM); on a device with a shared role (Mac, APU
  even with its carve-out, DGX Spark, Jetson) moving experts to the CPU
  frees nothing, so llama.cpp always places on its own and the reason is
  logged, as today where the planner has no GPU reading. The planner refuses
  only on a device whose free figure is device-wide and from a probe the
  support record lists as checked (today NVIDIA's); on any other device
  (AMD, Intel, a Windows OS budget) it places the experts when they fit and
  otherwise lets llama.cpp place, with the reason logged.

### 7. Contract and GUI

Additive in the JSON contract:

- `SystemResources` gains `accelerators` (the report of section 1, probe
  states included) and
  `memory_bands`, the band layout the backend computes: one bar per pool
  ("Memory" for the host pool, with a marker for each integrated device's
  shared limit and, on a NUMA host, a segment per node rather than a bar
  per node pool; one bar per local pool, an APU's carve-out labelled as
  reserved for it), each with its segments (served models and their bytes,
  attributed from placement and `accelerator_ids`). An integrated GPU's
  shared use never gets its own bar. On this host: Memory and the RTX
  5090's VRAM.
- A JSON-RPC method `get_accelerator_report` re-runs every probe, replaces
  the cache and returns the report, so a user-space driver the user
  installed shows without a restart (a group change needs one, section 2);
  the native binding gains the same function and a `memory_bands` accessor,
  so native consumers get the backend's bands rather than computing them.
- `get_runtime_profile_devices(profile_id)`: the profile's installed
  build's backend set, its device modes, and the accelerators it can
  select, each other one with its reason; the profile editor's picker and
  modes read it, so the frontend never derives a build's backends.
- `get_accelerator_overrides` and `set_accelerator_overrides` (section
  2), and a native call that registers the executable child probes run,
  generalizing today's `register_onnx_host_executable`.
- A ROCm build's recorded `unsupported_device` results are stored beside
  that install, not in the overrides file, which holds only user choices.
- `ModelRunOptions` gains `pools` and per-accelerator estimates;
  `PlacementEstimate` gains `pool_fit`, `charges`, `pool` and `reason`.
- Existing fields keep today's values exactly: `gpu` and `vram_*` stay the
  first NVIDIA GPU as `nvidia-smi` reports it (DGX Spark and Jetson
  included), and existing estimate fields and `placements` are computed as
  today (on macOS, ONNX Runtime's `placements` gain one `specific_device`
  element). Every new meaning (other vendors, shared pools, splits, carve-outs,
  per-build modes) appears only in new fields, so no resource or
  run-options value changes. Elsewhere: a profile re-saved from the new
  picker may change its `device_id` to UUIDs (section 6); Torch
  discovery's `status` (Windows `inconclusive` to `none`) and
  `detectedGpuVendors` (`0x12xx` AMD Instinct cards, Windows from the
  report); and the ranked build lists (section 5).
- New fields are `Option<T>`; where `Deserialize` is derived they take
  `#[serde(default)]`, and under the `uniffi` feature `#[uniffi(default =
  None)]`, with each type deriving its UniFFI record. Sets that grow
  (backend `api`, reason `code`, device `kind`, `topology`) are strings in
  the native records, as `facts` already is, so additions never break native
  consumers. `FfiSystemResources` is unchanged. New public fields break Rust
  struct literals; that is accepted for this workspace (the contract
  export). Pantograph was checked and builds none of these types; any other
  native Rust consumer is checked before phase 0 merges.
  `FreeMemoryObservation` stays `Copy` and unchanged, so pools go on
  `ModelRunOptions`.

`memory_bands` segments carry their provider, so `MemoryBand.tsx`,
`Rail.tsx` and `EnginePage.tsx` show per-engine bytes per bar from them, and
`RunPanel.tsx` draws the estimate's `charges`. `servedMemoryPool` and
`engineMemory` in `calm/engines.ts`, which map device modes to bars today,
are removed, and `App.tsx` stops passing `gpu.memory_total` to the rail. A
device whose memory is unavailable shows the reason, not an empty bar; a
`not_accessible` device shows "present, not accessible" with its reasons and
guidance links.

### 8. Evidence

The GUI and API carry no verification label (owner decision). Evidence is
recorded in a hand-written support record, `docs/accelerator-support.md`
(phase 0), listing each device kind and backend with what CI proves and
what users check, and for Torch combinations in
`torch-server/runtime/verified-runtimes.json`; ADR 0014's records join when
they land. Release notes claim no more than these records.

CI proves:

- every parser, access check and visibility rule, on Linux runners, from
  fixtures of documented output and synthetic device nodes;
- on GitHub's arm64 macOS runners (`macos-latest`, `macos-15`, `macos-26`)
  [G1]: the macOS probe end to end (`hw.memsize`, Metal properties,
  pressure events, Core ML devices), the budget arithmetic on the runner's
  values, the ANE option reaching ONNX Runtime, and llama.cpp Metal and
  Torch installs, recording whatever the probe reports for the runner's
  Metal device. These runners are VMs with an "Apple Paravirtual device"
  [G2]; llama.cpp runs Metal on them with known problems [G4], MPS failed
  in a GitHub larger macOS runner VM [G3], and MLX tests Metal on
  self-hosted Macs [G5], so GPU inference is not counted on there;
- Windows DXGI and DXCore calls against the runner's adapters.

Owner-host acceptance, outside CI: the report for this host (RTX 5090
local, iGPU shared, NPU present, not accessible) at each phase exit; NVIDIA
inference end to end when the owner allows downloads.

Users check inference and real limits on Apple Silicon GPUs and the ANE, AMD
APUs, XDNA and discrete GPUs, DGX Spark, Jetson, Intel GPUs and NPUs, Ascend
and every other accelerator, plus Windows OS-budget figures on real
non-NVIDIA hardware, the WSL2 CUDA probe and PCI-order selection on hosts
with several NVIDIA GPUs. Their reports update the support record.

### 9. Point-in-time observations

- Every report carries `observed_at`; the GUI shows its age.
- Device enumeration, backends and topology are cached; the estimate and
  launch re-read only free-memory figures, which may come from a vendor
  tool (`nvidia-smi`), so the Vulkan and CUDA child probes do not re-run per
  request.
- No consumer computes free memory as a cached total minus Pumas's own use.

## Rollout

Each phase merges to `dev/v0.11.0` at its exit. No phase removes
an existing field.

**Phase 0, foundation.**
- Work: report types and `AcceleratorProbe`; NUMA host pools; `nvidia-smi`,
  CUDA driver, sysfs PCI, accel, i915 and Vulkan probes merged by normalized
  identity; the amdgpu and `/dev/kfd` check for `rocm`; integrated
  signals; access checks; `nvidia_driver.rs`,
  `HostGpu`, Torch's vendor scan and Windows driver probe, and the llama.cpp
  installer read the report (Torch's saved-check staleness test keeps
  `torch_preview.rs`'s inline `nvidia-smi` read, the same source as
  `probe_runtime.py`, so saved results stay comparable); build mapping and
  ranking; per-backend
  visibility (Ollama included); `accelerator_ids` with legacy resolution;
  the user override store and methods; `get_runtime_profile_devices`;
  child-probe executable
  registration; `get_accelerator_report`,
  `memory_bands` and `MemoryBand.tsx` (macOS and Windows fixtures show the
  Memory bar), including "present, not accessible";
  `get_model_run_options_for_profile`, per-build device modes, `charges` and
  per-accelerator estimates; fresh free-memory reads; support record.
- Exit: existing resource, observation and run-options fields unchanged on
  this host and on macOS, APU and multi-GPU fixtures (contract fixtures); a
  two-node fixture whose effective `cpuset.mems` or bound memory policy is
  one node charges a CPU launch to that node; a multi-GPU fixture shows
  every GPU; a CUDA build with an Intel or AMD device selected, and a
  profile switched from a Vulkan to a CUDA build with an AMD selection, are
  refused with that reason; an APU plus discrete GPU fixture with a legacy
  `0` and a Vulkan build keeps the discrete GPU; two identical GPUs with no
  established ordinal refuse a selection that the self-report cannot tell
  apart; an NVIDIA server with an ASPEED BMC reports `discrete`, and a WSL2
  fixture exactly one GPU; this host reports `mixed` with the RTX 5090
  local, the iGPU shared and no byte counted twice; its `0x1180` functions
  (`proc_thermal_pci`, `intel_vsec`) are not devices; the NPU is present,
  not accessible, with both reasons; on this host and fixtures of a macOS
  arm64, a Windows AMD and a Linux Intel host every build offered today is
  still offered, in today's order within each tier, and any newly offered
  build carries its warning; an NVIDIA GPU with no bound driver is reported
  with `kernel_driver_missing` and Torch still offers `cu*`; on a Linux AMD
  fixture with `/dev/kfd` accessible, trellis.cpp's ROCm build stays first
  and labelled; a Windows NVIDIA fixture with `bN+cpu` installed and an
  NVIDIA fixture with ONNX Runtime `+cpu` installed show no update; an AMD
  fixture with a legacy index profile launches as before; on this host a
  Vulkan build with a saved `0` or `cuda:0` uses the RTX 5090; on a two-GPU
  fixture with no selection and an inherited `CUDA_VISIBLE_DEVICES=1` and
  `CUDA_DEVICE_ORDER=PCI_BUS_ID` (without it, today's logged fallback to
  llama.cpp's own placement stays), the planner and fit use GPU 1 only; the
  default llama.cpp build is unchanged on this host and on an embedding host
  without child probes, on AMD and Intel Linux embedding-host fixtures, and
  on a Linux fixture with the sysfs probe `unavailable` (Vulkan stays the
  default), and a Windows NVIDIA fixture picks `cuda-13`, or `cuda-12` on a
  CUDA 12 driver; an NVIDIA Linux fixture without a Vulkan ICD picks the
  CUDA build; on both, the ranked version list's first entry is the
  installer's default; an AMD legacy-index profile still accepts a matching
  request; with `nvidia-smi` and the CUDA child probe unavailable, a
  UUID-saved profile launches; a WSL2 fixture with a CUDA GPU picks the CUDA
  build; a headless NVIDIA fixture with an inaccessible render node and no
  child probe keeps the Vulkan default; a declared device appears with
  `"sources": ["user"]`, and a probed device marked unusable keeps its probe
  finding; Ollama and llama.cpp CPU mode launch on this host and on an AMD
  fixture as today, except that Ollama's CUDA write becomes its hide-all
  `-1` and llama.cpp's Vulkan, SYCL, Metal and ROCm builds get `--device
  none`; a CPU launch writes only its build's backends' variables, or
  today's writes where section 6 keeps them; Ollama CPU mode sets its
  documented Vulkan hide-all value (and ROCm's once the `-rocm` add-on is
  installed, phase 3).

**Phase 1, Apple Silicon.** (Until then, phase 0 marks `metal` accessible on
`apple:gpu` and `coreml` on `apple:ane` for every macOS arm64 host, so
today's macOS builds carry no new warning.) macOS probe, shared-pool fit,
`mps` on the host pool, ONNX Runtime's `specific_device` mode and ANE option
on CoreML builds. Exit: a property test that no estimate charges a byte to
two pools (a node pool counts as part of `host`), over every topology; macOS
arm64 CI as in section 8. MLX joins when ADR 0014 adds it, outside this
exit.

**Phase 2, other unified memory.** A Linux aarch64 Pumas artifact, built
on GitHub's `ubuntu-22.04-arm` runners [G1] so its glibc floor is 2.35
(JetPack 6 on Orin is Ubuntu 22.04; DGX Spark and JetPack 7 on Thor are
24.04), and smoke-tested there, so DGX Spark and Jetson can run Pumas at
all; amdgpu VRAM and GTT; Windows DXGI and
DXCore with `IsIntegrated`; ROCm ordinals from HIP's own enumeration
matched by PCI bus id (not `amd-smi`'s list index), in a child probe under
the installed ROCm build's environment (with none installed the ordinal
stays unestablished and section 6's self-report rule applies), so APU
`rocm` selections work; XDNA detection; DGX Spark and Jetson; Ollama
`jetpack6`; Torch's aarch64 CUDA wheels on DGX Spark, with Linux aarch64
added to `managed_python.rs`'s `NativeTarget` and its managed uv artifact,
`torch_alternatives.rs`'s `TorchHostTarget`, `valid_wheel_platform` and
`visible_build_for_target`, and `torch_preview.rs`'s
`supported_torch_build`;
llama.cpp's arm64 CUDA build with aarch64 CUDA libraries (section 5); other
Linux arm64 builds matched or refused with a reason. Exit:
fixtures for an APU on Linux and Windows, DGX Spark's `nvidia-smi` output
and a Jetson, each naming the failing limit; an APU `gpu`-mode MoE launch
is placed by llama.cpp, not refused; an APU `rocm` selection sets
its HIP index; a DGX Spark fixture installs llama.cpp's arm64 CUDA build
with its libraries; on a Linux aarch64 fixture Torch lists `cu*` aarch64
wheels from the index, and a wheel lacking the device's compute capability
is refused with that reason; an unbound XDNA NPU (`1022:17f0`) is reported with
`kernel_driver_missing`; on a JetPack 6 (glibc 2.35) fixture llama.cpp's
arm64 builds are refused with their glibc floor and Ollama's `jetpack6` is
the default; the aarch64 artifact passes the release smoke test, and
no symbol it needs is newer than glibc 2.35.

**Phase 3, AMD discrete.** Discrete AMD on the phase 2 probes;
native-backend ranking; ROCm target check; Ollama's `-rocm` add-on. Exit:
a GPU outside the build's targets with `HSA_OVERRIDE_GFX_VERSION` set
launches as today; an AMD GPU whose `gfx` is not in the downloaded ROCm
build's targets keeps a working Vulkan default, and a saved no-selection
ROCm profile on it launches as today with the warning; a Ryzen
APU with an NVIDIA discrete GPU keeps the
Vulkan default; AMD-only and mixed AMD-discrete/NVIDIA fixtures give `rocm`
above `vulkan`, with
reasons; on the AMD-only fixture an Ollama `-rocm` selection is written as a
ROCR UUID; on the mixed fixture an Ollama AMD selection, which has no device
flag to leave the NVIDIA GPU out, is refused with that reason; a mixed-host
ROCm build with a legacy `0` keeps today's writes with a note.

**Phase 4, Intel and other accelerators.** xe query, `xpu-smi`, `sycl`;
Torch `xpu` (`valid_torch_channel`, `supported_torch_build`, `BUILDS`,
`visible_build` and its Windows arm, `ComputeDevice`, `profile_device`,
`validation.py` and `device_manager.py`); OpenVINO archives; Ascend; other
vendors as runtimes declare them; their variables in the child environment.
Exit: each lands with a documented-output fixture and a support-record
entry.

When ADR 0014's manifests land, build matching and visibility read
`variants` and `deviceSelection` from them; this branch needs no change for
that.

## Consequences

The changes to saved profiles below go in the release notes with section
5's list of default changes.

- One device and memory model serves every vendor; unified-memory machines
  get a real fit, and present-but-unusable hardware says why.
- No launch sends CUDA ids to another vendor's variables, except section
  6's legacy and CPU-mode fallbacks, which keep today's writes with a note.
- On AMD and Intel hosts, once their device-wide free figure lands (AMD in
  phase 2), the MoE planner places experts when they fit, adding its launch
  arguments (`--n-gpu-layers`, `--fit-target`, `--fit-ctx`,
  `--ubatch-size`) to profiles where llama.cpp placed them before.
- CPU mode now hides the GPU from Vulkan, SYCL, Metal and llama.cpp ROCm
  builds too (`--device none` or the runtime's hide-all value), where today
  it passes `-ngl 0` and hides only CUDA, HIP and ROCR; saved CPU-mode
  profiles stop touching the GPU, which frees VRAM but can slow prompt
  processing.
- Each probe is code with fixtures to maintain, and much of the hardware is
  checked by users, not CI.
- Windows non-NVIDIA fit uses the OS budget, not device-wide use; the ANE
  can be requested, not placed on.
- A saved `cuda:N` (the form the run panel's hint suggests) resolves to
  its GPU and is written as a UUID; today CUDA rejects it, so such a
  profile that ran on the CPU (llama.cpp) or failed to load (Torch) now
  loads into VRAM. As a legacy id it follows the legacy launch rule: the
  MoE planner never refuses it; llama.cpp places, with a warning.
- A saved legacy `0` with a Vulkan build now writes
  `GGML_VK_VISIBLE_DEVICES` when it resolves to a default device, so a
  multi-GPU host uses that one GPU where today Vulkan ignores the CUDA and
  HIP writes and uses its default set (every discrete GPU, or the iGPU when
  there is none [L5]).
- An older Pumas drops `accelerator_ids` and launches a non-NVIDIA selection
  with every device visible; a newer Pumas then finds neither field and
  shows a note rather than guessing.

## Alternatives considered

- **Add vendors as special cases.** Rejected: that produced several host
  probes and CUDA ids sent to HIP.
- **Vulkan as the only source.** Rejected: it needs a Vulkan driver, its
  usage is per process [V1], it gives no CUDA or ROCm ordinals, and NPUs
  have no Vulkan. Kept as one probe.
- **Ask the runtime.** Fit and build choice are needed before install. Kept
  as enrichment.
- **Report unified memory as VRAM.** Rejected (section 1's rule).
- **Hide devices Pumas cannot use, or fix their access.** Rejected: the
  user needs the reason, and the fix is host-owned.
- **A table of known cards and memory sizes.** Rejected: discovery only.
- **Wait for the plugin system.** Rejected by the owner.

## Revisit when

- Xiaomi ships an XRING O100 SDK or product.
- Microsoft or a GPU vendor documents device-wide memory use on Windows for
  non-NVIDIA GPUs.
- Apple publishes an API for Neural Engine memory or placement, or for
  device-wide GPU memory use.
- PyTorch publishes JetPack 6 (Orin) wheels on its index.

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
- [K2] https://www.kernel.org/doc/Documentation/ABI/stable/sysfs-devices-node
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
- [W7] https://learn.microsoft.com/en-us/windows/win32/api/dxcore_interface/ne-dxcore_interface-dxcoreadapterproperty
- [W8] https://learn.microsoft.com/en-us/windows-hardware/drivers/install/devpkey-device-busnumber,
  https://learn.microsoft.com/en-us/windows-hardware/drivers/install/devpkey-device-address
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
- [OL1] https://github.com/ollama/ollama/blob/main/docs/gpu.mdx
- [PT1] https://download.pytorch.org/whl/cu130/torch/ (`manylinux_2_28_aarch64` CUDA 13 wheels)
- [L5] https://github.com/ggml-org/llama.cpp/blob/master/src/llama.cpp (device list: "add integrated GPUs only if no discrete GPUs were found")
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
- [G4] https://github.com/ggml-org/llama.cpp/pull/19802#issuecomment-4013704023
- [G5] https://github.com/ml-explore/mlx/blob/main/.github/workflows/build_and_test.yml
