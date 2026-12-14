# ADR 0015: Accelerators and memory topology

Status: Proposed (2026-12-14). Nothing in it is implemented. The work gets
its own implementation branch, `feat/memory-topology`, which merges to `main`
at each phase exit. It does not wait for the plugin system.

**Dependency is one-way.** [ADR 0014](https://github.com/MrScripty/Pumas-Library/pull/290)
(inference backend plugins, proposed in #290) depends on this ADR: its
`variants[].accelerator`, `variants[].requires` and
`placement.deviceSelection` take their values from the vocabulary defined
here. This ADR does not depend on ADR 0014. Today's providers (llama.cpp,
Torch, ONNX Runtime, Basalt, trellis.cpp) consume the new device and memory
model directly, through today's fit, placement and install code.

On acceptance this ADR would amend:

- [ADR 0009](0009-onnx-runtime-downloaded-runtime.md): its execution-provider
  choice reads the device report;
- [ADR 0010](0010-video-and-3d-modalities.md): trellis.cpp's "build that fits
  this host" comes from the device report, not its own probe.

Affected boundaries:

- `pumas-core`:
  - `system/` (`GpuMonitor`, `NvidiaSmiMonitor`, `ResourceTracker`, memory);
  - `platform/nvidia_driver.rs`, `trellis_cpp_distribution.rs` (`HostGpu`);
  - `serving/run_options.rs` (`FreeMemoryObservation`, `PlacementFit`),
    `serving/placement.rs`;
  - `runtime_profiles/launch_specs.rs`, `api/state_runtime_profiles.rs`
    (device visibility), `platform/child_environment.rs`;
  - `models/responses.rs` (`SystemResources`, `GpuResources`);
  - `network/github.rs` (the llama.cpp asset classifier).
- `pumas-app-manager`: the installers and Torch build selection.
- `torch-server/device_manager.py`.
- The frontend memory band (`frontend/src/components/calm/MemoryBand.tsx`).

## Summary

Pumas knows one kind of accelerator: an NVIDIA GPU with its own memory, read
through `nvidia-smi`. This ADR makes accelerators and memory vendor-neutral
facts, so runtimes, placement and the "will it fit" estimate also work on
unified-memory machines, AMD and Intel GPUs, and other accelerators.

The decisions:

1. **One device model.** The host report lists *memory pools* and *devices*.
   A device has a vendor, the backend APIs that reach it, a stable identity
   and its memory. A discrete GPU has a local pool. A unified-memory GPU draws
   from the host pool up to a limit. Each byte in a fit estimate is charged
   to exactly one pool, so unified memory is never counted as RAM plus VRAM.
2. **Detection is a set of probes** behind the existing `GpuMonitor` seam.
   Each probe reports facts, or `unavailable` with a reason. Probes prefer
   sources that need no vendor SDK and use vendor tools only to add facts.
   No list of card models exists anywhere.
3. **Runtime builds are matched to devices.** Each build declares the backend
   it uses. Pumas offers the builds whose backend a detected device supports
   and gives a reason for every build it does not offer. Vulkan is the broad
   fallback where a runtime publishes it.
4. **Device selection is per backend.** Each backend has one entry for its
   visibility variable and the id form it accepts. A launch sets only the
   entry of the backend it runs. ADR 0014 manifests reference these entries
   or declare a flag instead.
5. **Telemetry is additive.** The resource API gains devices, pools and the
   topology. Existing fields keep their meaning. The GUI draws one bar for a
   unified pool, or RAM plus one bar per GPU.
6. **Recognised is not verified.** Every probe, backend and build carries its
   evidence: `hardware`, `ci` or `declared`. The GUI shows it. It never blocks
   use.
7. **Observations are point-in-time.** Other software loads and frees memory
   at any moment. Fit and placement use free memory read just before the
   decision.

Priority, set by the owner: (1) unified memory on Apple Silicon; (2) unified
memory elsewhere, chiefly AMD Ryzen AI APUs; (3) AMD discrete GPUs; (4) Intel
GPUs and Chinese accelerators, by declaration. A foundation phase that moves
NVIDIA onto the new model comes first. The owner has NVIDIA hardware only, so
every other combination starts at `ci` or `declared` evidence.

## Context

### What exists today

- **One monitor.** `GpuMonitor` has one real implementation,
  `NvidiaSmiMonitor`. `create_gpu_monitor` falls back to `NoOpGpuMonitor`
  when `nvidia-smi` is missing or the `gpu-monitor` feature is off.
  `get_devices` reads every GPU. `get_gpu_info`, which feeds the status bar,
  reads only the first line of output, so a multi-GPU host shows one GPU.
- **Zero means two things.** The monitor returns zeros both for "no GPU" and
  for a failed read, so `api/serving.rs` treats zero GPU memory as unknown.
- **Unified NVIDIA machines would vanish.** On DGX Spark, `nvidia-smi`
  prints "Memory-Usage: Not Supported" because the GPU has no dedicated
  framebuffer [N3]. `parse_device_memory` skips a line whose memory does not
  parse, so such a GPU is not reported at all.
- **One RAM pool and one VRAM pool.** `FreeMemoryObservation` has
  `ram_*_bytes` and `vram_*_bytes`. `estimate_placement` charges `gpu` mode
  to VRAM and `cpu` to RAM, and splits `hybrid` across both. On a Mac there
  is no VRAM reading, so every GPU placement is `unknown`. The Torch sidecar
  reports the `mps` device with the host's total and available RAM
  (`device_manager.py`), a second view of the same memory.
- **CUDA syntax goes to every vendor.** `apply_device_visibility_env`
  (`launch_specs.rs`) and `apply_device_visibility_override_env`
  (`state_runtime_profiles.rs`) copy one `device_id` into
  `CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES` and `ROCR_VISIBLE_DEVICES`.
  The id is an NVIDIA index in PCI order or a `GPU-` UUID, which HIP does
  not accept: `HIP_VISIBLE_DEVICES` takes indices only [A3]. Basalt sets
  `CUDA_VISIBLE_DEVICES` only. `visible_devices` parses CUDA's syntax. The
  child environment already lets the ROCm, Level Zero and Vulkan variables
  through (`child_environment.rs`).
- **Host facts are probed in three places.** `nvidia_driver.rs` loads the
  CUDA driver library for its CUDA version and compute capabilities.
  `HostGpu` (trellis.cpp) adds `/dev/kfd` to choose CUDA, ROCm or Vulkan.
  The Torch sidecar lists `cuda:N` and `mps`.
- **Build lists already span vendors, but nothing matches them to the
  hardware** except `HostGpu`. The llama.cpp classifier lists CPU, Metal,
  Vulkan, ROCm, CUDA 12/13, HIP and SYCL archives in a fixed order. It drops
  archive flavours it does not know, such as upstream's OpenVINO builds [L2].
  trellis.cpp publishes `cuda`, `cuda12`, `vulkan` and `rocm`. ONNX Runtime
  offers CPU, CUDA and CoreML (ADR 0009). Torch build tags include `cu*` and
  `rocm*`, and `runtime_device_modes` turns on GPU modes for those or for a
  passing MPS probe.
- **The GUI** draws RAM and, when `gpu.memory_total > 0`, one VRAM bar.

### Constraints

- The host has one NVIDIA GPU, shared with other projects' agents, which
  load and free memory without notice.
- The owner has no Mac, AMD, Intel or other accelerator hardware. Intel Macs
  are deprecated and never supported.
- GPU drivers and host memory settings belong to the host. Pumas detects
  them and explains them; it never installs or changes them.
- API changes are additive, consumers ignore unknown fields and values, and
  every refusal carries a reason. Runtimes are not pinned.

## Decision

### 1. Device model

The **host accelerator report** is one observation:

```json
{
  "observedAt": "2026-12-14T10:00:00Z",
  "topology": "discrete",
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
- **Backend API** names how a runtime reaches the device: `cuda`, `hip`,
  `metal`, `vulkan`, `sycl`, `musa`, `cann`, `cpu`, or another value a probe
  declares (`bang` for Cambricon, for example). `ordinal` is the device's
  position in that backend's own enumeration, when a probe can establish it.
  `facts` holds what build requirements test: driver CUDA version, compute
  capability, `gfx` target.
- **Identity** is the most stable identifier available: PCI address, vendor
  UUID, Windows adapter LUID, then Metal `registryID`. Probes that see the
  same device merge on it. Profiles persist the device `id`. A saved
  `device_id` from today (a CUDA index in PCI order, or a `GPU-` UUID) is
  read as an NVIDIA device and rewritten on save.
- **Memory** is a list of pool references with a role:
  - `local`: memory only this device uses (a discrete GPU's VRAM, an APU's
    firmware carve-out, Ascend HBM);
  - `shared`: the device allocates from the **host** pool, up to
    `limitBytes`.
- **Topology** is derived: `discrete`, `unified` (every accelerator shares
  the host pool), `mixed`, or `none`.

**No double counting.** A pool is counted once. Bytes a device takes through
a `shared` role are charged to the host pool and checked against that
device's limit. They are never also counted as free device memory. On a
device with no local pool, `gpu`, `hybrid` and `cpu` all draw from one pool,
so `hybrid` frees nothing and the estimate says so.

### 2. Detection

`GpuMonitor` becomes `AcceleratorProbe`, one implementation per source. A
probe returns the devices and pools it sees, or `unavailable` with a reason
("`amd-smi` not on PATH", "no Metal device", "parse failed at line 3"). The
report merges probes by identity. A missing source is a reason, never a
silent zero.

Sources, in order of preference:

1. **System sources that need no vendor SDK**: Linux sysfs and DRM queries,
   Windows DXGI, macOS `sysctl` and Metal.
2. **Vendor tools that add facts** (UUIDs, per-process memory, accelerators
   without a DRM device). They run only when on `PATH`, with a timeout,
   through the owned child environment. Pumas never installs them.
3. **Runtime self-reports** after install (llama-server `--list-devices`
   [L3], Torch's device list) enrich the report for that runtime.

Each parser is a small module with fixtures built from the vendor's
documented output. Which probes exist is code; which devices exist is
discovered.

| Vendor / kind | System source | Vendor tool | Backends (builds) | Visibility |
| --- | --- | --- | --- | --- |
| NVIDIA discrete | sysfs PCI; DXGI | `nvidia-smi` [N1], NVML [N2] | `cuda`, `vulkan` | `CUDA_VISIBLE_DEVICES` (index or `GPU-` UUID prefix) with `CUDA_DEVICE_ORDER=PCI_BUS_ID` [N4] |
| NVIDIA unified (DGX Spark, Jetson) | `/proc/meminfo` [N3] | `nvidia-smi` lists the GPU without memory [N3]; `tegrastats` [N5] | `cuda` | as above |
| Apple Silicon | `sysctl hw.memsize` [P2]; Metal [P1] | none | `metal` | none (one GPU) |
| AMD discrete | amdgpu sysfs `mem_info_vram_*`, `unique_id` [A1]; DXGI | `amd-smi --json` [A2] | `hip`, `vulkan` | `ROCR_VISIBLE_DEVICES` (index or UUID), `HIP_VISIBLE_DEVICES` (index) [A3] |
| AMD APU (Ryzen AI) | sysfs `mem_info_vram_*` (carve-out), `mem_info_gtt_*` [A1]; DXGI UMA [W1–W3] | `amd-smi` | `hip`, `vulkan` | as AMD discrete |
| Intel Arc, Intel iGPU | xe query ioctl `DRM_XE_DEVICE_QUERY_MEM_REGIONS` [I4]; DXGI | `xpu-smi -j` [I1]; Level Zero Sysman [I3] | `sycl`, `vulkan`, Torch `xpu` [I5] | `ZE_AFFINITY_MASK` [I2], `ONEAPI_DEVICE_SELECTOR` [I6] |
| Moore Threads | sysfs PCI | `mthreads-gmi` [C1] | `musa` | `MUSA_VISIBLE_DEVICES` [C1], [L1] |
| Huawei Ascend | sysfs PCI | `npu-smi info` (HBM usage) [C2] | `cann` | `ASCEND_RT_VISIBLE_DEVICES` (marked trial-use) [C3] |
| Cambricon | sysfs PCI | `cnmon` [C4] | `bang` | `MLU_VISIBLE_DEVICES` [C4] |
| Hygon DCU | sysfs PCI | `hy-smi` [C5] | `hip` (DTK) | `HIP_VISIBLE_DEVICES` [C5] |

Others found with primary sources and admitted the same way when asked for:
Biren (`brsmi`, `SUPA_VISIBLE_DEVICES`), Iluvatar CoreX (`ixsmi`,
`CUDA_VISIBLE_DEVICES`), MetaX (`mx-smi`), Kunlunxin (`xpu-smi`,
`XPU_VISIBLE_DEVICES`) and Enflame (`efsmi`, `TOPS_VISIBLE_DEVICES`) [C6].
Two tools share the name `xpu-smi` (Intel and Kunlunxin), so a probe checks
the vendor before it parses.

Limits found while verifying:

- DXGI `CurrentUsage` [W2] and Vulkan `heapUsage` [V1] are the calling
  process's own usage, not the device's. On Windows, device-wide used memory
  for non-NVIDIA GPUs has no cited source yet; the probe reports the OS
  budget and marks device-wide usage `unavailable`.
- The Linux xe driver has no sysfs file for VRAM size; the query ioctl is
  the supported route [I4].

### 3. Unified memory

**Apple Silicon** (priority 1). One `metal` device with a `shared` role.

- Host pool total from `hw.memsize` [P2]. Free from the OS's available
  memory, as `system/memory.rs` already reads it through `sysinfo`.
- GPU limit from `recommendedMaxWorkingSetSize`, "how much memory ... this
  GPU device can allocate without affecting its runtime performance" [P1].
  The GPU's own use from `currentAllocatedSize` [P1]. `hasUnifiedMemory`
  confirms the topology.
- Live pressure from the documented dispatch memory-pressure source [P3]. A
  `warning` or `critical` event refreshes the report and marks the host pool
  as under pressure in the fit. Undocumented counters
  (`kern.memorystatus_level`) are not used.
- The limit can be raised with `sysctl iogpu.wired_limit_mb`, as MLX
  documents [P4]. That is a host setting: Pumas reads the resulting limit and
  may explain the setting in a refusal; it never changes it.
- llama.cpp's Metal build and Torch's MPS use this now; an MLX runtime later.
  The Torch sidecar's `mps` device is projected onto the same pool, not
  added as a second one.

**Other unified memory** (priority 2), chiefly AMD Ryzen AI APUs (Strix
Point, Strix Halo):

- **Linux.** `mem_info_vram_total/used` is the firmware carve-out and
  becomes a `local` pool. `mem_info_gtt_total/used` is system memory mapped
  for the GPU and becomes a `shared` role on the host pool with
  `limitBytes = mem_info_gtt_total` [A1]. AMD's RDNA 3.5 guide says the GTT
  limit defaults to about half of system RAM, is raised through the TTM
  `pages_limit` parameter, and recommends a small carve-out [A4]. The amdgpu
  `gttsize` parameter is deprecated [A5]. Pumas reads the effective
  `gtt_total`; it never sets either.
- **Windows.** `DedicatedVideoMemory` is the carve-out and
  `SharedSystemMemory` is the most system memory the adapter may use [W1]. Windows sizes the shared range as
  `MIN(80%, MAX(total − 16 GB, 50%))` of RAM minus dedicated system memory
  [W4], so it is read, not assumed. D3D12's `UMA` flag identifies a unified
  adapter, and on one, the local segment group is the same memory as system
  memory [W3], so the probe never adds local and non-local together.
- **NVIDIA DGX Spark and Jetson.** The NVIDIA probe treats "Not Supported"
  memory as a `shared` role on the host pool, sized from `/proc/meminfo` as
  NVIDIA advises [N3], instead of dropping the GPU.
- **Fit.** A model is charged to the carve-out first when a runtime places
  it there, and the rest to the host pool within the shared limit. The
  estimate names the limit that failed ("GTT limit 64 GB", "Metal working
  set 96 GB") and, where the host can raise it, says which host setting does.
- The AMD XDNA NPU is a separate accelerator with its own driver
  (`amdxdna`) [A6]. It is not a GPU memory pool and is out of scope for fit.

### 4. Build selection

Today's selectors read the report instead of probing for themselves:

- **llama.cpp.** The listing marks each archive flavour with its backend
  (`+metal` → `metal`, `+rocm` → `hip`, `+sycl*` → `sycl`, `+vulkan` →
  `vulkan`, `+cuda-*` → `cuda`). Builds whose backend a device reports come
  first; the others stay listed with a reason ("needs `hip`; no device
  reports it"). Upstream builds many backends (Metal, CUDA, HIP, MUSA, SYCL,
  Vulkan, CANN, OpenVINO, OpenCL and others) but publishes archives only for
  CPU, Metal, Vulkan, CUDA, ROCm, SYCL, OpenVINO and some ARM targets; MUSA
  and CANN need a source build [L1], [L2].
- **trellis.cpp.** `HostGpu::recommended_build` is replaced by the same
  matching over `cuda`, `cuda12`, `rocm` and `vulkan`.
- **ONNX Runtime.** ADR 0009's provider choice keys on the backend: CUDA
  builds need a `cuda` device, CoreML needs a `metal` device.
- **Torch.** Build tags map to backends (`cu*` → `cuda`, `rocm*` → `hip`,
  `xpu` → `sycl`), and an MPS-capable macOS build → `metal`. Intel's `xpu`
  wheels are official (labelled prototype) and come from PyTorch's own index
  [I5].
- **Refusal and override.** When no GPU build matches, every build is listed
  with its reason. An explicit install of an unmatched build is allowed
  after a confirmation, because detection can be wrong.
- **Vulkan** matches any GPU whose driver exposes it, including vendors with
  no dedicated build.

When ADR 0014's manifests land, these mappings move into each manifest's
`variants` (`accelerator`, `requires`), matched by the same code against the
same report. The manifest's order replaces the fixed preference order.

### 5. Device visibility and placement

Each backend has one visibility entry, defined with the backend vocabulary:

| Backend | Variable | Id form |
| --- | --- | --- |
| `cuda` | `CUDA_VISIBLE_DEVICES`, plus `CUDA_DEVICE_ORDER=PCI_BUS_ID` | UUID, or index in PCI order [N4] |
| `hip` | `ROCR_VISIBLE_DEVICES` | UUID or index [A3] |
| `sycl` | `ONEAPI_DEVICE_SELECTOR` | `level_zero:<n>` [I6]; `ZE_AFFINITY_MASK` for plain Level Zero [I2] |
| `vulkan` | `GGML_VK_VISIBLE_DEVICES` (llama.cpp source) [V2] | index |
| `musa` | `MUSA_VISIBLE_DEVICES` | index [C1] |
| `cann` | `ASCEND_RT_VISIBLE_DEVICES` | index [C3] |
| `metal`, `cpu` | none | — |

- A launch sets only the entry of the backend its build uses. A CPU-mode
  launch sets that backend's variable empty. No launch writes another
  vendor's variable, which fixes today's three-variable copy.
- A vendor may override its backend's entry where its documentation names
  another variable: Hygon documents `HIP_VISIBLE_DEVICES` for its HIP-based
  DTK [C5].
- A backend whose ordinal order no probe establishes refuses a
  specific-device request with that reason, as `visible_devices` does for
  CUDA today.
- An ADR 0014 manifest's `placement.deviceSelection` names a backend entry,
  or declares a flag instead (llama-server `--device` [L3]).

**Placement and fit** read pools:

- `gpu` and `specific_device` charge the selected device's pools: its local
  pool, then the host pool within its shared limit.
- `hybrid` splits between the device's local pool and the host pool. On a
  device with no local pool it equals `gpu`.
- Multi-device placement (`tensor_split`) sums only selected devices that
  list the build's backend. On a mixed host, a CUDA build sees the NVIDIA
  devices; a Vulkan build may see all.
- `PlacementFit` keeps its values. A new `pool` field names the pool or
  limit that did not fit; a shared device's limit reports as
  `exceeds_gpu_memory` with the limit in the reason.

### 6. Telemetry and GUI

Additive in the JSON contract:

- `SystemResources` gains `accelerators` (devices with live used and total
  memory, utilization and evidence) and `topology`.
- `FreeMemoryObservation` and `ModelRunOptions` gain `pools`.
- Existing fields keep their meaning. `gpu` stays the first discrete GPU and
  is zero on a host without one. `vram_*` stay the selected discrete
  device's local pool and are absent on a unified-only host, so an old
  client shows RAM only, which is correct, instead of counting memory twice.
- The UniFFI binding derives records from these types, and adding a field
  to a UniFFI record changes its generated constructor. The binding gets the
  report through a new function and record instead.

The memory band shows one "Memory" bar with a GPU-limit marker on a unified
host, and RAM plus one bar per GPU otherwise. A device whose memory is
unavailable shows the reason, not an empty bar. Devices and builds show
their evidence label.

### 7. Evidence

ADR 0014's `qualification` says whether Pumas supports a build. `evidence`
says what supports the claim, per probe, backend and build:

| Evidence | Meaning | GUI label |
| --- | --- | --- |
| `hardware` | Run on real hardware of that kind; the record names device, date and report. | "Verified on <device>" |
| `ci` | Exercised in CI or against recorded fixtures only. | "Tested in CI; not verified on real hardware" |
| `declared` | Known from vendor documentation only. | "Recognised; not tested" |

Evidence never blocks or pins. A `declared` build installs like any other.
It becomes `hardware` when someone with the device runs the acceptance
procedure and reports the result.

What CI can and cannot cover:

- **Every parser**, on Linux runners, from fixtures of documented output.
- **Apple Silicon.** GitHub's arm64 macOS runners (`macos-latest`,
  `macos-15`, `macos-26`) are virtual machines [G1]. Metal returns an "Apple
  Paravirtual device" there [G2], and MPS cannot run inside the VM [G3].
  llama.cpp and MLX run their real Metal tests on self-hosted Macs [G4]. So
  CI proves that the macOS probe runs and reads `hw.memsize`, the Metal
  properties and pressure events; that the llama.cpp Metal build and Torch
  install; and that their handshakes work. The working-set value it reads
  belongs to a paravirtual device and says nothing about real hardware.
  Metal inference and real limits need `hardware` evidence.
- **Windows DXGI** on Windows runners proves the API calls and parsing
  against whatever adapter the runner has, not a GPU.
- **Hardware owners** are needed for Apple Silicon inference, AMD APU and
  discrete GPUs, Intel GPUs and every Chinese accelerator.

### 8. Shared GPUs

- Every report carries `observedAt`; the GUI shows its age.
- The run-options estimate reads a fresh report. Launch planning reads
  another just before launch and refuses with `insufficient_memory` and both
  numbers when free memory has fallen.
- No consumer computes free memory as a cached total minus Pumas's own use.
- A unified pool is shared with every application, so its fit uses the
  pool's free memory now, not the GPU limit alone.

## Rollout

On `feat/memory-topology`, merged to `main` at each exit. No phase removes or
changes an existing field.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| 0. Foundation | Report types, `AcceleratorProbe`, the `nvidia-smi` and sysfs PCI probes, merge by identity; `nvidia_driver` and `HostGpu` read the report; per-backend visibility replaces the three-variable copy; additive `accelerators`, `pools`, `topology`; evidence field. | Existing `SystemResources`, `FreeMemoryObservation` and run-options output unchanged on this host (contract fixture). A multi-GPU fixture shows every GPU. A CPU launch sets no other vendor's variable. NVIDIA evidence `hardware`. |
| 1. Apple Silicon | macOS probe (`hw.memsize`, Metal working set and allocation, pressure events); shared-pool fit; unified memory band; Torch `mps` projected onto the host pool; llama.cpp Metal and Torch MPS read it. | Property test: no estimate charges one byte to two pools, over all topologies. macOS arm64 CI runs the probe and the llama.cpp Metal and Torch installs. Evidence `ci`. |
| 2. Other unified memory | amdgpu carve-out plus GTT; Windows DXGI probe with the UMA rule; NVIDIA "Not Supported" memory as shared. | Fixtures for an APU on Linux and Windows and for DGX Spark output; the estimate names the failing limit. Evidence `ci`. |
| 3. AMD discrete | amdgpu sysfs and `amd-smi` enrichment; `hip` and `vulkan` build matching for llama.cpp, trellis.cpp and Torch `rocm*`. | Fixtures for single and mixed AMD/NVIDIA hosts give the expected builds and reasons. Evidence `ci` until a hardware report. |
| 4. Intel and other accelerators | Intel Arc and iGPU (xe query, `xpu-smi`, `sycl` and Torch `xpu` builds); MUSA, CANN, Cambricon, Hygon and others as runtimes ask for them. | Each lands with a fixture of documented output and evidence `declared` or `ci`. |

ADR 0014 hand-off: when its manifests land (its phase 3), build matching and
visibility read `variants` and `deviceSelection` from manifests. This branch
needs no change for that.

## Alternatives considered

- **Add vendors as special cases.** Rejected. That path produced three host
  probes and CUDA ids sent to HIP.
- **One cross-vendor source (Vulkan) for everything.** Rejected as the only
  source: it needs a Vulkan driver, its usage figure is per process [V1], it
  does not give CUDA or HIP ordinals, and it misses accelerators without
  Vulkan. Kept as one probe.
- **Ask the runtime.** Fit and build choice are needed before a runtime is
  installed. Kept as enrichment.
- **Report unified memory as VRAM.** Rejected: the same bytes would be free
  RAM and free VRAM, and every hybrid estimate would be wrong.
- **A table of known cards and memory sizes.** Rejected: discovery only.
- **Wait for the plugin system.** Rejected by the owner: today's providers
  need the model now, and manifests only need its vocabulary.

## Consequences

- Adding an accelerator takes a probe parser with fixtures, a backend entry
  and build mappings. Serving, gateway and frontend do not change.
- Saved device ids migrate on save; old ids stay readable.
- Most combinations ship as "Tested in CI" or "Recognised". Release notes
  must claim no more than the evidence.
- Vendor tools are optional. Without them a host has fewer facts (no
  per-process memory), not a failure.

## Open questions for the owner

1. The request mentioned "xiami accelerators". Which vendor was meant:
   Huawei Ascend, Cambricon, Hygon, Xiaomi, or another? (Xiaomi announced an
   AI chip, the XRING O100, in August 2026, with no public SDK or PC product
   found [C7].) Any of them fits by declaration in phase 4; the answer sets
   which comes first.
2. Are Linux unified-memory NVIDIA machines (DGX Spark, Jetson) worth
   fixtures in phase 2, or out of scope?
3. Who can provide `hardware` evidence for Mac, AMD and Intel? Would a
   self-hosted Apple Silicon runner be acceptable, as llama.cpp and MLX use?
   If not, is "Tested in CI" the shipped label?
4. Should a user be able to override detection (name a device or backend the
   probes missed), shown as an override?
5. On Windows, device-wide memory use for non-NVIDIA GPUs has no cited
   source. Accept the OS budget, labelled, or research another source first?
6. NPUs (AMD XDNA, Intel NPU, Apple Neural Engine): out of scope here
   (recommended)?

## References

Read 2026-12-14.

- [N1] nvidia-smi: https://docs.nvidia.com/deploy/nvidia-smi/index.html
- [N2] NVML device queries: https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceQueries.html
- [N3] DGX Spark known issues: https://docs.nvidia.com/dgx/dgx-spark/known-issues.html
- [N4] CUDA environment variables: https://docs.nvidia.com/cuda/cuda-programming-guide/05-appendices/environment-variables.html
- [N5] Jetson memory and tegrastats: https://docs.nvidia.com/cuda/cuda-for-tegra-appnote/index.html,
  https://docs.nvidia.com/jetson/archives/r36.4.4/DeveloperGuide/AT/JetsonLinuxDevelopmentTools/TegrastatsUtility.html
- [P1] Metal `MTLDevice`: https://developer.apple.com/documentation/metal/mtldevice
  (`recommendedMaxWorkingSetSize`, `hasUnifiedMemory`, `currentAllocatedSize`, `registryID`)
- [P2] `hw.memsize`, XNU `sysctl.h`: https://github.com/apple/darwin-xnu/blob/main/bsd/sys/sysctl.h
- [P3] Memory-pressure dispatch source: https://developer.apple.com/documentation/dispatch/dispatchsource/makememorypressuresource(eventmask:queue:)
- [P4] MLX `set_wired_limit`: https://ml-explore.github.io/mlx/build/html/python/_autosummary/mlx.core.set_wired_limit.html
- [A1] amdgpu sysfs memory and `unique_id`: https://docs.kernel.org/gpu/amdgpu/driver-misc.html
- [A2] amd-smi CLI: https://rocm.docs.amd.com/projects/amdsmi/en/latest/how-to/amdsmi-cli-tool.html
- [A3] ROCm GPU isolation: https://rocm.docs.amd.com/en/develop/reference/system-optimization/gpu-isolation.html
- [A4] ROCm RDNA 3.5 system optimization: https://rocm.docs.amd.com/en/latest/reference/system-optimization/rdna3-5.html
- [A5] amdgpu module parameters: https://docs.kernel.org/gpu/amdgpu/module-parameters.html
- [A6] amdxdna: https://docs.kernel.org/accel/amdxdna/amdnpu.html
- [W1] `DXGI_ADAPTER_DESC`: https://learn.microsoft.com/en-us/windows/win32/api/dxgi/ns-dxgi-dxgi_adapter_desc
- [W2] `QueryVideoMemoryInfo`: https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/ns-dxgi1_4-dxgi_query_video_memory_info
- [W3] UMA segments: https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ne-d3d12-d3d12_memory_pool,
  https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ns-d3d12-d3d12_feature_data_architecture
- [W4] Graphics memory sizing: https://learn.microsoft.com/en-us/windows-hardware/drivers/display/calculating-graphics-memory
- [I1] xpu-smi: https://github.com/intel/xpumanager
- [I2] Level Zero `ZE_AFFINITY_MASK`: https://oneapi-src.github.io/level-zero-spec/level-zero/latest/core/PROG.html
- [I3] Level Zero Sysman `zesMemoryGetState`: https://oneapi-src.github.io/level-zero-spec/level-zero/1.11/sysman/api.html
- [I4] xe uAPI memory regions: https://github.com/torvalds/linux/blob/master/include/uapi/drm/xe_drm.h
- [I5] PyTorch on Intel GPUs: https://docs.pytorch.org/docs/2.15/notes/get_start_xpu.html
- [I6] `ONEAPI_DEVICE_SELECTOR`: https://intel.github.io/llvm/EnvironmentVariables.html
- [V1] `VK_EXT_memory_budget`: https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceMemoryBudgetPropertiesEXT.html
- [V2] `GGML_VK_VISIBLE_DEVICES`: https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-vulkan/ggml-vulkan.cpp
- [L1] llama.cpp build guide: https://github.com/ggml-org/llama.cpp/blob/master/docs/build.md
- [L2] llama.cpp releases: https://github.com/ggml-org/llama.cpp/releases
- [L3] llama-server `--device`, `--list-devices`: https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
- [C1] Moore Threads: https://github.com/MooreThreads/tutorial_on_musa/blob/master/FAQ/environment_FAQ.md,
  https://github.com/MooreThreads/torch_musa/blob/main/torch_musa/core/memory.py
- [C2] Ascend `npu-smi`: https://github.com/Ascend/pytorch/blob/master/docs/en/developer_notes/memory_management/memory_faq.md
- [C3] `ASCEND_RT_VISIBLE_DEVICES`: https://www.hiascend.com/doc_center/source/en/CANNCommunityEdition/910/maintenref/envvar/envref_07_0028.html
- [C4] Cambricon: https://github.com/Cambricon/cambricon-k8s-device-plugin/blob/master/device-plugin/README.md,
  https://github.com/Cambricon/torch_mlu/blob/master/torch_mlu/mlu/device.py
- [C5] Hygon DCU: https://github.com/HYGON-AI/inference-cookbook-das/blob/main/docs/troubleshooting/common-issues.md
- [C6] Biren https://github.com/BIRENSUPA/sglang-supa; Iluvatar https://github.com/Deep-Spark/DeepSparkHub;
  MetaX https://github.com/MetaX-MACA/vLLM-metax; Kunlunxin https://github.com/baidu/vLLM-Kunlun;
  Enflame https://github.com/EnflameTechnology/vllm-gcu
- [C7] Xiaomi XRING O100 (Xinhua): https://www.news.cn/finance/20260825/fd5eb2e3b382445497caf5375921a739/c.html
- [G1] GitHub-hosted runners: https://docs.github.com/en/actions/reference/runners/github-hosted-runners
- [G2] PyTorch "[MPS] Skip virtualized devices": https://github.com/pytorch/pytorch/pull/111576
- [G3] PyTorch issue on MPS in GitHub's VMs: https://github.com/pytorch/pytorch/issues/125197
- [G4] llama.cpp Apple CI and paravirtual Metal: https://github.com/ggml-org/llama.cpp/pull/19802;
  MLX CI: https://github.com/ml-explore/mlx/blob/main/.github/workflows/build_and_test.yml
