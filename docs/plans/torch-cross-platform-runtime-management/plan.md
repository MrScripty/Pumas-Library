# Plan: Cross-Platform Torch Runtime Management

**Plan status:** `Accepted` (2026-12-01, with PR #189). X7 is deferred with an owner and trigger.

**Owner:** Pumas runtime integration

**Authorization:** The repository owner authorized Windows and macOS Torch
runtime management on 2026-09-24, keeping Linux support. On 2026-09-25 the
owner authorized Pumas-managed CPython and removed any need for a host Python
or a user Python choice. Owner decisions since then (recorded in the
[ledger](execution-ledger.md)) bind this plan:

- Every Torch install carries all general modalities (text, image, audio);
  there is no per-install adapter choice. Nunchaku is the only optional extra.
- The per-install hash lock is an integrity and identity record, not a pin.
  Installs resolve current package versions; verified combinations
  (`torch-server/runtime/verified-runtimes.json`) are evidence, opt-in only.
- The GPU driver belongs to the host. Pumas may detect a missing or too-old
  driver and link the official download; it never installs, updates or
  tracks it.
- Third-party telemetry is always disabled in runtime processes.

**Current phase:** Accepted. Every required claim (X1–X6, X8–X10) has native evidence on Linux x86_64 (CPU and CUDA), Windows x86_64 and macOS arm64; see the [hosted report](reports/v2.14.0-hosted-serve-restart-repair-acceptance/README.md) and the [CUDA report](reports/v2.14.0-linux-cu130-serve-restart-repair-acceptance/README.md).

**Next slice:** none. Follow-ups are listed under [Deferred](#deferred-with-owner-and-trigger) and [Decisions pending owner](#decisions-pending-owner).

**Acceptance status:** `satisfied` for every required claim; X7 (packaged desktop on Windows/macOS) deferred. See [Acceptance claims](#acceptance-claims).

**Composed-design review:** `applicable`; see
[Composed-design review](#composed-design-review). The 2026-12-01 slice adds
one host fact (the NVIDIA driver's own CUDA report) consumed by two runtime
owners; it changes no other composition.

## Objective and scope

Let a user install a stable upstream Torch release through Pumas on each
shipped desktop target, without a host Python: Pumas provisions a managed
CPython, installs official binary wheels into private staging, verifies the
result, and publishes the runtime. The installed runtime can be inspected,
selected, started and stopped by its owned generation; it survives a backend
restart; a damaged install refuses to start with its repair named, and
removing and reinstalling it repairs it; and the Torch sidecar shipped with
Pumas serves a library model through it. A selection the host cannot run
because of its GPU driver is refused with the reason and the driver's official
download page, before any install starts.

Out of scope: source builds; Windows ARM, Intel macOS, Linux ARM, XPU; image
generation qualification beyond its recorded tuples (FLUX.2/Nunchaku/Tuldok
evidence stays tied to the Torch 2.10 / CUDA 13.0 / Python 3.12 tuple in
`git show 78c52fcf:docs/plans/torch-diffusion-serving/`); packaged-desktop
installation on Windows/macOS (deferred, see [Deferred](#deferred-with-owner-and-trigger)).

## Binding support contract

| Pumas target | Rust target and shipped artifact | Torch runtime behavior | Explicit limits |
| --- | --- | --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-gnu`; AppImage and deb | CPU, CUDA and ROCm official wheels. `build=auto` tries up to four CUDA channels the NVIDIA driver's own CUDA report covers, newest first, then CPU; with no usable driver it plans CPU only and says why, with the download page. An explicit CUDA build the driver cannot run is refused with the driver's download page. | No Linux ARM. ROCm has no host-driver check (see XP-15). |
| Windows x86_64 | `x86_64-pc-windows-msvc`; NSIS and portable | The same rule as Linux (owner decision 2026-12-01): `build=auto` tries the CUDA channels the driver covers, then CPU, and plans CPU only with the reason and download page when the driver is missing or too old; an explicit CUDA build the driver cannot run is refused. | No Windows ARM, ROCm or XPU. |
| macOS arm64 | `aarch64-apple-darwin`; arm64 DMG | Native arm64 CPU wheels. Metal (MPS) is a runtime capability reported by the probe (`mps_tensor`) and used when a profile asks for the GPU; it is not a build channel. A CUDA build is refused with its reason. | Intel Mac and Rosetta are unsupported. No CUDA/ROCm. |

The interpreter comes from the pinned uv release's catalog (stable standard
CPython ≥ 3.10, newest first); only a conclusive missing wheel or dependency
incompatibility advances to an older candidate. Network, integrity, timeout
and ambiguous failures stop without downgrading. The resolver writes a
per-install hash lock that Pumas validates before pip installs exactly that
lock (`--require-hashes --no-deps --no-index`); staged files are checked
against pip's report before the runtime is published.

## Host GPU driver (2026-12-01)

- One probe owns the host fact: `pumas_library::platform::nvidia_driver`
  loads the driver library (`libcuda.so.1` / `nvcuda.dll`) and calls
  `cuDriverGetVersion`. ONNX Runtime's CUDA failure hint and the Torch
  selection both read it.
- A `cuXYZ` channel needs CUDA `XY` (or `X.Y`). From CUDA 11 on a driver runs
  every minor release of its major version, so only the major is compared;
  before CUDA 11 the minor must be supported too.
- `preview_torch_runtime` with an explicit CUDA build returns
  `{status: "rejected", reason: "host_driver", message, hostDriver: {vendor,
  state: missing|unreported|too_old, build, requiredCuda, driverCuda,
  downloadUrl}}` before any Python, package, task or runtime directory
  exists. The change is additive: a new reason value and an optional object.
- On macOS a CUDA build is refused with reason `unsupported` and a message
  naming Metal (MPS), instead of an invalid-selection error.

## Acceptance claims

| ID | Observable criterion | Kind / environment / mode | Status | Evidence |
| --- | --- | --- | --- | --- |
| X1 | Linux behavior keeps its accepted scope and passes its regression gates | focused + system / required-real Linux / automated | satisfied | Native QA (Linux) and `torch-native-e2e` (Linux) in runs 43533436826 and 46616859434; Tuldok image evidence unchanged at its recorded tuple |
| X2 | Each target provisions private stable CPython ≥ 3.10 without host Python, PATH or registry changes; identity persists across restart | system / required-real each OS / automated | satisfied | v0.8.0 tag run [43533436826](https://github.com/MrScripty/Pumas-Library/actions/runs/43533436826) (CPython 3.14.7 on all three, interpreter identity persisted across restart, backend `PATH` cleared) and the 2026-12-01 runs |
| X3 | Python candidates come from the pinned catalog newest-first; only conclusive wheel/dependency failures fall back | focused / not-applicable / automated | satisfied | Resolver and installer retry-classification tests (Native QA, every OS) |
| X4 | Windows and macOS install only official wheels matching the managed interpreter's tags; CPU automatic; CUDA an explicit, driver-checked Windows choice; MPS checked as a runtime capability | system / required-real each OS / automated | satisfied | Win `torch-2.14.0+cpu-cp314-cp314-win_amd64` and macOS `torch-2.14.0-cp314-cp314-macosx_14_0_arm64` (runs 43533436826, 46616859434). `mps_tensor` passed on hosted macOS 15 arm64 (run 46616859434). A Windows CUDA choice is refused without a driver (X10) |
| X5 | The install records upstream version, build, wheel URL/hash, Python provider identity, interpreter fingerprint and dependency report, and validates installed names/versions and the staged file manifest before publication | system / required-real each OS / automated | satisfied | `resolution.json`/`runtime.json`/`pip-resolution.json` in each run's `torch-native-*` artifact (75 hashed artifacts, all modalities, v0.8.0) |
| X6 | Installed versions are inspected, selected, started with health/protocol checks and stopped by their owned generation; restart keeps them; shutdown is graceful | system / required-real each OS / automated | satisfied | Session 1 and 2 of `torch-native-e2e` on each OS |
| X7 | The same choices and lifecycle are reachable through the packaged desktop on each OS | user-workflow / required-real each OS / manual | **deferred** | Linux AppImage UI install recorded 2026-09-26 (pre direct-install). Windows/macOS packaged installs not run; see Deferred |
| X8 | Network activity from integrated producers uses the shared transfer registry | focused / not-applicable / automated | satisfied for Torch pip and installer transfers; other producers deferred | Rust/Python tests (ledger 2026-09-26) |
| X9 | A Torch runtime serves a small library model through the sidecar on each OS, after restart, and after repair; on Linux it serves on a CUDA device | system / required-real each OS (+ NVIDIA GPU) / automated | satisfied | Hosted run [46616859434](https://github.com/MrScripty/Pumas-Library/actions/runs/46616859434): Linux and macOS passed all three sessions. Local CUDA: [report](reports/v2.14.0-linux-cu130-serve-restart-repair-acceptance/README.md). Windows: run [46625802551](https://github.com/MrScripty/Pumas-Library/actions/runs/46625802551) passed all three sessions ([report](reports/v2.14.0-hosted-serve-restart-repair-acceptance/README.md)) |
| X10 | A host GPU driver problem is reported with a reason and the driver download page, never an install attempt | system / required-real each OS / automated | satisfied | Hosted Linux and Windows refused `cu130` with `state: missing` and NVIDIA's page, and no Python, runtime or task was created; macOS refused with its MPS reason; locally the driver (CUDA 13) admitted it |

X9 and X10 come from the 2026-12-01 objective and absorb the transferred
Torch runtime/device tuple claim (former DRBT-I7, see
[Transferred items](#transferred-items)).

## Composed-design review

**Applicability:** `applicable` — target selection, interpreter provisioning,
runtime persistence and process lifecycle cross the resolver, manager,
platform and desktop owners.

1. **Independent concerns:** wheel identity and interpreter tags (resolver);
   managed CPython (interpreter owner); host GPU driver facts
   (`platform::nvidia_driver`); install identity and publication (installer);
   process supervision (platform lifecycle); choice presentation (RPC/desktop).
2. **Interleavings:** release/build/distribution version; target and wheel
   tags; Python provider identity; driver CUDA support; staged directory and
   cleanup; process generation. Each stays an explicit field or outcome.
3. **Caller knowledge:** RPC/desktop clients consume manager choices,
   selection tokens, typed refusals (with `hostDriver` when the driver is the
   reason) and lifecycle status. They do not parse paths, wheel names,
   drivers or PIDs to decide support.
4. **Representative changes:** a new target updates target facts, wheel
   fixtures, host detection, lifecycle evidence and native CI; a new CUDA
   major changes no table (the driver reports it); a new adapter does not
   change this contract.
5. **Stable interfaces:** resolver → manager artifact facts; post-install
   report → installer; generation-scoped lifecycle results; one driver probe.
6. **Independent verification:** resolver tags and the driver rule are
   fixture-tested; provisioning, paths, lifecycle, driver refusal and serving
   need native execution (`torch-native-e2e`).
7. **Deletion test:** POSIX process groups and Windows Jobs evolve behind one
   generation lifecycle. The non-Linux `venv_python` patch in the persistent
   owner was deleted once the launch config used the native path.
8. **Necessary complexity:** wheel-tag matching, private interpreters and
   process-tree ownership; uv owns CPython distribution, Pumas owns policy,
   identity, paths and cleanup.

## Constraints and re-plan triggers

- One platform/interpreter/wheel authority; the renderer is a projection.
- Keep staging/publication order, hash-locked installs, explicit selection,
  owned-generation stop and loopback exposure.
- Preview identifiers stay cryptographically random (`getrandom`), with a
  typed failure on RNG error.
- Windows children join a kill-on-close Job before running code; the Job is
  held until the generation drains.
- Re-plan if a target needs a change to persisted runtime identity, the
  dependency-lock semantics, public RPC shape beyond additive fields, or
  selection ownership.

## Milestones

| Milestone | Goal | State |
| --- | --- | --- |
| M0 | Contract and bounded design | Accepted (2026-09-24) |
| M1 | Native resolver, manager and process lifecycle | Accepted: implementation on main; three-OS native acceptance in run 43533436826 |
| M1b | Managed stable CPython | Accepted: provisioning and identity. CPython license supersets are no longer collected: Pumas downloads CPython from upstream and does not redistribute it, so release notices omit it (owner decision 2026-12-01; the former evidence is in Git history at `fcda237e`) |
| M2 | Native acceptance and inventory | Accepted: hosted runs 46616859434 (Linux, macOS) and 46625802551 (Windows); local CUDA report |
| M3 | Host driver refusal; serving, restart and repair acceptance (2026-12-01) | Accepted with PR #189 |

M3 write set: `pumas-core` `platform/nvidia_driver.rs` (new), `platform/mod.rs`,
`onnx_runtime/cuda_driver.rs` (re-export only), `process/launcher.rs`,
`runtime_profiles/process_owner.rs`, `runtime_profiles/launch_specs.rs`,
`api/declarations.rs` (XP-8, cross-lane), `Cargo.toml`; `pumas-app-manager`
`version_manager/{torch_preview.rs,mod.rs}`, `Cargo.toml`; `pumas-rpc`
`contract.rs`, `contract/export.rs`, `handlers/serving_torch.rs`,
`handlers/versions/torch_trial.rs`; generated `packages/desktop-contract`;
`torch-server/resolve_runtime.py` and its test (XP-16);
`torch-server/tests_native/test_nunchaku_compat.py`;
`frontend/src/components/TorchInstallPreview{,.test}.tsx`;
`electron/tests/preload-rpc-contract.test.mjs`; `torch-server/probe_runtime.py`
and its test; `scripts/release/torch-managed-python-acceptance.py`; release
attribution inventories; `CHANGELOG.md`, `docs/DEVELOPMENT.md`,
`torch-server/README.md`; this plan.

## Transferred items

The plan-hygiene review (PR #179) moved these into this plan:

| Item | Disposition |
| --- | --- |
| DRBT-I7 — no accepted Torch runtime/model/device tuple | Absorbed as X9. The accepted tuples are Torch 2.14.0 + managed CPython 3.14 + all-MiniLM-L6-v2 text embedding on CPU (Linux, Windows, macOS) and on CUDA (Linux, RTX 5090 Laptop, `cu130`). |
| DRBT-I8 — managed install did not install the sidecar; `venv/bin/python` hard-coded | Resolved: the sidecar ships with Pumas (#144) and the launch config uses the native venv path (M3). |
| DRBT-A5 — Torch HTTP subset, usage and responsiveness under overload, disconnect, cancellation, failure and shutdown | Partly evidenced (real ASGI + production loader + embeddings through the gateway); the overload/disconnect/responsiveness scenarios are deferred (XP-13). |
| SF-10 (Torch part) — `process/launcher.rs:74` | Resolved in M3. |
| SF-16 — `torch-server/tests_native` never ran on a GPU | Run locally on the CUDA runtime with `--native-tests`; result in the ledger. |

## Deferred with owner and trigger

- **X7 packaged desktop on Windows/macOS** — owner: release/desktop. Trigger:
  the 0.9.0 candidate build (`build_candidates`) produces installers; run the
  Torch install from the packaged UI on each OS. Not blocking runtime
  management acceptance; the RPC path the UI calls is accepted natively.
- **XP-13 (DRBT-A5 responsiveness)** — owner: Torch sidecar serving. Trigger:
  a consumer depends on Torch text generation or concurrent serving SLOs.
- **XP-15 ROCm/AMD driver check** — owner: runtime integration. Trigger: a
  ROCm user report or an AMD test host.
- **Showing the automatic plan in the desktop.** The preview returns
  `automatic.cpuOnlyReason` with the driver state and download page, but the
  current install panel starts installing right away without showing it.
  Owner: GUI redesign (the calm GUI replaces this panel). Trigger: the calm
  GUI's Torch install flow. Raised by Greptile on #201.
- **Serving on MPS** — `mps_tensor` passes on hosted macOS 15 arm64, and a
  GPU profile now loads on MPS there, but the hosted acceptance serves on the
  CPU. Owner: runtime integration. Trigger: the next `torch-native-e2e`
  change; pass `--device gpu` on macOS.

- **Nunchaku SVDQuant live check (XP-24)** — the declaration-driven loader
  is unit-tested and refuses correctly live. No runtime with the Nunchaku
  extra is installed here, and the multi-GB download waits for a usable
  network. Owner: runtime integration. Trigger: a Torch install with the
  `nunchaku` extra on an sm_120 host; serve `nunchaku-ai/nunchaku-z-image-turbo`
  over `Tongyi-MAI/Z-Image-Turbo` through Pumas.

## Decisions pending owner

1. *(Decided 2026-12-01: Windows `build=auto` picks CUDA by the Linux
   rule; implemented in PR #201.)*
2. **Removing the selected version.** M3 lets a *damaged* selected Torch
   version (its Torch no longer imports as installed) be removed so it can be
   reinstalled; a healthy selected version still cannot be removed.
   Afterwards the user's default becomes selected if it is installed (as at
   startup when the selection is invalid); otherwise none is. Open: whether
   any selected version may be removed, and whether the repair should leave
   nothing selected even when a default exists (Greptile raised this on
   #189).
3. **X7 deferral.** Packaged-desktop Torch installation on Windows and macOS
   is deferred to the 0.9.0 candidate build (the RPC path the desktop calls
   is accepted natively). If the owner wants it inside this plan, reopen the
   plan at `Verifying` for that claim.
4. **SF-06 release contract.** `scripts/release/artifact-plan.json` still lists
   the Torch sidecar under `excluded_outputs` ("Torch not shipped") although it
   is compiled into every inference artifact. This plan's acceptance is of the
   sidecar that ships; the release contract wording waits on the owner's SF-06
   decision and is not changed here.

## Dependencies on other work

- XP-8: the sentence-transformers declarations reactor raced the Hugging
  Face completion receipt, so a download with module files ended in `error`
  although the model was complete. It blocked the acceptance, so PR #189
  carries a minimal fix in `pumas-core/src/api/declarations.rs` (the reactor
  waits for the download to settle). That file belongs to the
  rerank/embed lane, which should review the change.
- XP-16 and XP-17 (torchvision on the cu130 index; Windows model roots) were
  found by this acceptance and fixed in its write set.
- PR #201 (owner decisions of 2026-12-01): Windows automatic CUDA,
  `compressed-tensors` in the text packages, and `sdnq`/`av` as image
  components left out alone. #184 (rerank) adds a refusal for a missing
  quantization backend; with `compressed-tensors` installed it no longer
  triggers for NVFP4/FP8 packages, except on runtimes installed before
  #201. #188 (video) adds `sdnq`/`av` to `IMAGE`; whichever of #188 and #201
  lands second keeps them as `COMPONENTS`.
- PR #174 (Dependabot pip bumps in `torch-server`) and PR #164
  (`transformers>=5.23`) change development inputs only; installs resolve
  current versions, so this plan does not depend on them.

## Linked artifacts

- [Execution ledger](execution-ledger.md)
- [Issues and dispositions](issues.md)
- [Hosted three-OS acceptance, 2026-12-01](reports/v2.14.0-hosted-serve-restart-repair-acceptance/README.md)
- [Local Linux CUDA acceptance, 2026-12-01](reports/v2.14.0-linux-cu130-serve-restart-repair-acceptance/README.md)
- [Automatic builds, compressed-tensors and image components (PR #201)](reports/v2.14.0-auto-build-and-components-acceptance/README.md)
- [Official target and wheel research](reports/target-wheel-research.md)
- [Managed Python provider admission](reports/managed-python-provider.md)
- Historical acceptance reports under [reports/](reports/) (v2.14.0 CPU RPC,
  packaged Linux backend, Linux AppImage UI)
- Standards applied (snapshot `snapshot:v1:bf03df32-b383-4505-bd9e-f2228d6d674f`):
  `core`, `workflow.planning`, `workflow.implementation`,
  `workflow.verification`, `workflow.verification.platforms`,
  `topic.cross-platform`, `profile.language.rust.cross-platform`,
  `topic.contracts`, `topic.diagnostics`, `topic.resilience`,
  `workflow.documentation`, `workflow.commit`, `workflow.tooling`.
