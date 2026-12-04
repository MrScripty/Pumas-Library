# Issues: Cross-Platform Torch Runtime Management

## XP-1 — Manager and resolver hard-code Linux wheel identity

- **Severity:** High; blocks Windows/macOS exact resolution.
- **Evidence:** `torch-server/resolve_runtime.py:254–271` accepts only Linux
  x86_64 interpreter tags; `:302–305`, `:578–580`, and `:745–749` assume a
  `release+build` distribution version. macOS official CPU wheels can use the
  plain upstream release version. Rust repeats the Linux identity check in
  `torch_preview.rs:798–800` and resolver validation at `:949–957`.
- **Owner/boundary:** Python resolver and app-manager retained-preview boundary.
- **Disposition:** Fix in M1. Retain upstream distribution version separately
  from selected release/build and compare full official wheel tags.
- **Verification:** Resolver fixture/native wheel checks, serialized resolver
  manifest tests, and retained-preview validation.
- **Status:** Closed. Native installs resolved the official `+cpu` (Linux,
  Windows) and plain-version (macOS arm64) wheels in v0.8.0 tag run
  43533436826.

## XP-2 — Host detection and interpreter discovery are Linux-only

- **Severity:** High; blocks exact host-aware choices.
- **Evidence:** `torch_alternatives.rs:83–121` scans Linux PCI paths;
  `:150–160` encodes Linux CUDA floors; `:224–245` and `:478–495` invoke
  `python3.10`–`python3.13` and require Linux x86_64.
- **Owner/boundary:** `pumas-app-manager` release-options discovery.
- **Disposition:** Fix in M1 with target-native Python discovery and
  conservative evidence-backed host recommendations. Keep CPU as Windows
  default until Windows driver compatibility evidence exists.
- **Verification:** Native Windows/macOS interpreter and hardware fixtures;
  live official index scan on each target.
- **Status:** Closed for interpreter discovery (managed CPython on all three
  targets, run 43533436826). Driver detection for CUDA selections now reads
  the driver's own CUDA report (XP-6).

## XP-3 — Runtime paths and lifecycle reject or assume Linux

- **Severity:** Critical; blocks safe install cleanup and sidecar ownership.
- **Evidence:** Torch install/identity paths contain `venv/bin/python` in
  `torch_preview.rs:684,730,1067`, `installer/torch.rs:361,697`,
  `installer.rs:1636`, and `state.rs:663`; app manager resolver/installer
  process groups are Linux-only (`torch_preview.rs:543–639`,
  `installer/torch.rs:783–830`); persistent sidecar ownership rejects every
  non-Linux target in `pumas-core/src/runtime_profiles/process_owner.rs:166–175`
  and puts `process_group` under Linux-only code at `:718–756`.
- **Owner/boundary:** Native path utility, installer/resolver owners, and
  `pumas-core` persistent process owner.
- **Disposition:** Fix in M1 using OS-native venv path APIs and process-tree
  ownership that retains one exact process generation through cancellation,
  stop, and shutdown.
- **Verification:** Native process-tree/Job lifecycle and path tests plus real
  RPC start/health/stop on Windows and macOS.
- **Status:** Closed. Native start/health/stop and restart passed on all three
  targets (run 43533436826); the launch config's last hard-coded
  `venv/bin/python` is removed (XP-9).

## XP-4 — Current model evidence does not establish Windows/macOS inference

- **Severity:** Scope risk, not a Torch runtime-management blocker.
- **Evidence:** The existing runtime inventory and Tuldok report qualify
  distinct Linux-only Torch tuples; MPS availability and successful CPU import
  do not qualify the configured image adapters.
- **Owner/boundary:** Torch model adapter and Tuldok image-serving acceptance.
- **Disposition:** Explicitly defer image generation by FLUX.2, Nunchaku, or
  any model on Windows/macOS. Keep the accepted exact tuples unchanged.
- **Verification:** Do not add or infer image-generation claims in M1. Any
  future platform/model support requires target-specific dependency and real
  image evidence.
- **Status:** Deferred as designed; no Windows/macOS adapter or image-generation
  claim is added by this plan.

## XP-5 — Preview identifiers use a Linux-only random source

- **Severity:** High; blocks secure retained previews on Windows.
- **Evidence:** `torch_preview.rs` currently opens `/dev/urandom` to create
  retained preview identifiers. That device path does not exist on Windows.
- **Owner/boundary:** Torch preview token creation in `pumas-app-manager`.
- **Disposition:** Fix in M1 using `getrandom 0.3.4`, already present in the
  workspace lockfile, declared directly at the app-manager consumer. Preserve
  cryptographic randomness and return a typed failure if the OS RNG fails.
- **Verification:** Token generation tests on Linux, Windows, and macOS; no
  time-, process-, or hostname-derived fallback.
- **Status:** Closed. Every native install on Windows and macOS created and
  consumed a selection token (run 43533436826).

## XP-6 — A CUDA selection was attempted on a host whose driver cannot run it

- **Severity:** High; a multi-gigabyte install that can never use the GPU.
- **Evidence:** `preview_torch_runtime` admitted any explicit `cu…` build.
  Linux `auto` read `nvidia-smi`, but an explicit choice was never checked,
  and Windows had no check at all.
- **Owner/boundary:** `pumas-app-manager` selection; the host fact lives in
  `pumas-core::platform::nvidia_driver`.
- **Disposition:** Fixed in M3. The selection is refused with `host_driver`,
  the CUDA versions involved and NVIDIA's download page; nothing installs.
- **Verification:** unit tests for the CUDA rule; RPC projection tests;
  `torch-native-e2e` refusal check on each OS.
- **Status:** Implemented; native evidence in the ledger.

## XP-7 — Linux `auto` and explicit CUDA checks read the driver differently

- **Severity:** Low.
- **Evidence:** `auto` still maps `nvidia-smi`'s driver version to channels
  through a floor table (`installer/torch.rs::cuda_build_for_driver`); the
  explicit-build refusal uses the driver's own CUDA report. They agree on
  every CUDA major from 10 on, but they are two authorities.
- **Disposition:** Fixed in PR #201 (`e93644a8`). `auto` reads the driver's
  own CUDA report through the same rule as explicit builds, on Linux and
  Windows; the `nvidia-smi` floor table is removed.

## XP-8 — Sentence-transformers declarations race the download completion receipt

- **Severity:** High for embedder and reranker downloads; outside this plan.
- **Evidence:** downloading `sentence-transformers/all-MiniLM-L6-v2` with
  `modules.json`, `1_Pooling/config.json` and the other module files ends in
  `error: Validation error for downloads.hf_completion_receipts: Required
  pinned package-facts output is stale or unsupported`. The library lists the
  model as complete and clean, and the backend's shutdown then fails. The
  declarations reactor (`pumas-core/src/api/declarations.rs`) writes
  `sentence_transformers` into `metadata.json` as soon as
  `download_incomplete` clears, before the receipt is validated and settled.
  Without the module files the same download completes.
- **Owner/boundary:** model library declarations and HF acquisition.
- **Disposition:** Fixed on this branch (`b2920d61`), minimally, because it
  blocked the acceptance on hosted Windows. The reactor waits (at most ten
  minutes) while an unfinished download still targets the model, then
  records the declarations. A real download of the model with its module
  files then completes, and its declarations are recorded afterwards. Called
  out to the coordinator: the reactor belongs to the rerank/embed lane.
- **Revisit:** if receipt settlement gains its own completion event, the
  reactor can follow that instead of polling the download list.

## XP-9 — Torch launch config named `venv/bin/python` on every OS

- **Severity:** Medium (former DRBT-I8 and the Torch part of SF-10).
- **Evidence:** `process/launcher.rs:74`; the persistent owner patched the
  path for non-Linux Torch profiles.
- **Disposition:** Fixed in M3. The config uses `platform::venv_python`, the
  patch is removed, and a test pins the native path.

## XP-10 — A GPU profile on macOS asked the sidecar for CUDA

- **Severity:** Medium.
- **Evidence:** `serving_torch.rs::audio_device` mapped GPU modes to
  `cuda:0` on every OS.
- **Disposition:** Fixed in M3: GPU modes load on MPS on macOS.

## XP-11 — MPS was not reported as a capability

- **Severity:** Low.
- **Evidence:** the probe folded `mps_available` into the hardware
  fingerprint only.
- **Disposition:** Fixed in M3: an `mps_tensor` capability with a reason when
  unavailable. MPS execution is not claimed.

## XP-12 — A damaged selected Torch runtime could not be repaired

- **Severity:** High for recovery.
- **Evidence:** trial and serving refuse a runtime whose Torch no longer
  imports as its version, but `remove_version` refused the selected version
  and nothing can deselect Torch. With one installed version the only repair
  (remove and reinstall) was unreachable. The start-time identity check also
  does not rehash files: a change that keeps `import torch` working is not
  detected at start (the first local repair attempt appended a comment to
  `torch/version.py` and the runtime still started).
- **Disposition:** Fixed in M3 for damaged runtimes; the general case is
  decision pending owner 2. The refusal message names the repair. A
  whole-file rehash at start is not added: the install-time staged-file check
  plus the start-time identity check are the accepted contract.

## XP-13 — DRBT-A5 Torch HTTP responsiveness scenarios (transferred)

- **Severity:** Medium; outside runtime management.
- **Disposition:** Deferred; see the plan's Deferred section.

## XP-14 — Release contract says Torch is not shipped (SF-06)

- **Severity:** High for release docs; owner decision.
- **Disposition:** Not changed here; decision pending owner 4 in the plan.

## XP-15 — ROCm builds have no host-driver check

- **Severity:** Low.
- **Disposition:** Deferred; see the plan.

## XP-16 — PyPI's newer torchvision displaced the official CUDA build

- **Severity:** High; every Linux `cu130` install of Torch 2.14.0 failed.
- **Evidence:** pip resolved torchvision 0.29.2 (a `py3-none` wheel on PyPI,
  built for another CUDA version) over the official index's 0.29.1+cu130, and
  the lock refused it: "Untrusted or non-binary artifact for torchvision".
  CPU and cu132 were unaffected because their official indexes carry 0.29.2.
- **Disposition:** Fixed in `0ed82361`. The resolver repeats the resolution
  without such versions until torchvision comes from the official index (at
  most eight times). If the index has none, image support is left out with
  its reason. Verified by the local cu130 run (torchvision 0.29.1+cu130 from
  the official index).

## XP-17 — The Windows sidecar refused every library model

- **Severity:** High; no model could be served through Torch on Windows.
- **Evidence:** hosted Windows run 46616859434: "model_path must be inside an
  approved model root: \\?\C:\...\shared-resources\models". The root was
  passed in its canonical verbatim form, the model path in its ordinary form.
- **Disposition:** Fixed in `e82edba4`. `PUMAS_TORCH_MODEL_ROOTS` entries go
  through `platform::child_process_path`; a Windows unit test pins the form.

## XP-18 — One missing image package could drop all image support

- **Severity:** Medium; raised by the video lane (#188 adds `sdnq` and `av`).
- **Evidence:** a package the resolver could not find for a platform took its
  whole modality out (`omitted_modalities`), so a missing `av` wheel would have
  removed torchvision and diffusers as well.
- **Disposition:** Fixed in PR #201 (`53a6bed8`). `sdnq` and `av` are image
  components: each is left out alone with its reason in `omitted_packages`,
  the Rust report check accepts exactly that, and the probe reports
  `sdnq_backend` and `video_io` with the reason.

## XP-19 — Importing a sharded Transformers package breaks it

- **Severity:** High for sharded models; outside this plan (import lane).
- **Evidence:** a copy import of `alexliap/Qwen3-Embedding-8B-NVFP4` renamed
  `model.safetensors.index.json` to `model_safetensors_index.json`
  (`importer/staging.rs` applies `naming::normalize_filename` to every file
  of a directory import unless it is a Diffusers bundle), so Transformers
  found no weights. An in-place import of a directory outside the library
  was refused with "download recovery path is outside its verified
  filesystem authority".
- **Owner/boundary:** model-library importer (import-via-download lane).
- **Disposition:** Reported. The NVFP4 live check loaded the package with
  the sidecar loader directly instead.
- **Revisit:** when directory imports keep their file names, serve the
  package through Pumas end to end.

## XP-20 — Transformers fetched kernels from the Hub at load time

- **Severity:** High; found by the GUI lane. whisper-tiny did not load.
- **Evidence:** Transformers 5 depends on `kernels`, and `from_pretrained`
  turns `use_kernels` on unless `USE_HUB_KERNELS` is off. It then fetches
  `kernels-community/activation` and other layers from the Hub for CUDA,
  ROCm and XPU devices. With `HF_HUB_OFFLINE=1` the fetch failed, and the
  load failed with it.
- **Disposition:** Fixed in PR #231. Children that load third-party
  libraries get `USE_HUB_KERNELS=0` and `DIFFUSERS_DISABLE_REMOTE_CODE=1`
  beside `HF_HUB_OFFLINE=1`. Diffusers' other kernel fetches already need
  one of these, none of which the sidecar has:
  - `DIFFUSERS_TRUST_REMOTE_KERNELS`, which is off and not inherited.
  - An explicit attention backend.
  - The NATTEN LTX2 processor.

## XP-21 — A retry after a failed load reported "already occupies a Torch slot"

- **Severity:** Medium; it hid the failed load's own reason.
- **Evidence:** the sidecar keeps a failed load's slot in the `error` state.
  The serving path counted any slot of the model as occupying it.
- **Disposition:** Fixed in PR #231. Before a load, the model's `error`
  slot is unloaded. A `loading` or `ready` slot still occupies the model.

## XP-22 — Torch presets offered only GPU modes

- **Severity:** High for hosts without an NVIDIA driver. The automatic
  plan installs a CPU build there, and no preset could use it.
- **Evidence:** the Torch provider listed `gpu` and `hybrid` only.
- **Disposition:** Fixed in PR #231. `get_runtime_providers` offers for
  Torch the modes its installed builds run:
  - Every build: `cpu`.
  - CUDA and ROCm builds: also `gpu` and `hybrid`.
  - A CPU build: `gpu` only where the probe ran Metal.

  The acceptance script checks the offer against the installed build.

## XP-23 — A dead download connection could wait forever

- **Severity:** Medium; raised by the trellis lane during a Torch install
  that spanned a host suspend.
- **Evidence:**
  - Torch wheel transfers already bound silence. `wheel_http_client` sets a
    60 s `read_timeout`, and the acquisition loop retries from the bytes
    received, with backoff, within its attempt budget. The 19-hour wait
    happened while the host was suspended, so wheels need no change.
  - Hugging Face model downloads had only a connect timeout. A scratch
    `facebook/mms-tts-eng` download sat with no bytes for hours.
- **Disposition:** Fixed in PR #231. The model download client uses the
  same 60 s read timeout. There is still no deadline on the whole transfer.

## XP-24 — Torch image generation was per-model code

- **Severity:** High; owner rule (no per-model code, ADR 0007).
- **Evidence:** the image path hard-coded two adapters. Nunchaku Z-Image
  was matched by model id, a checkpoint file name and a Z-Image class
  allowlist. FLUX.2 Klein 9B KV FP8 was assembled by hand from named
  repositories, with flat RAM and GPU-memory floors.
- **Disposition:** Fixed in PR #239.
  - One generic Diffusers image adapter, shared with video's package
    checks. It loads a package from its `model_index.json` classes, each
    component's `quantization_config`, its weight variant and its pipeline
    call defaults. Placement follows the preset.
  - Single-file transformers load over the declared `base_model` from
    their own safetensors header. Nunchaku's SVDQuant is chosen by
    `quantization_config.method`, and its requirement comes from the
    declared weight format.
  - Klein FP8 is no longer served by Torch (owner decision; FLUX.3 Klein
    Q8 goes through stable-diffusion.cpp).
- **Live evidence (scratch root, Pumas RPC, `gpu.sh`):**
  - `cc-nms/tiny-sd-turbo` generated on a GPU preset and on a CPU preset
    of the cu134 build.
  - On the CPU-only build: the same model generated on a CPU preset of torch 2.14.0+cpu (863 s, 256×256, byte-identical to the cu134 build's CPU result).
  - Nunchaku is refused with its declared requirement on a CPU preset,
    and with the missing extra on a GPU preset.
- **Pending:** the Nunchaku live check on a runtime with the extra
  (deferred below).
