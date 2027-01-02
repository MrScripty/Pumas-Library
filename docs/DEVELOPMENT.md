# Development

## Setup

Use the versions pinned by `rust-toolchain.toml`, `.node-version`,
`.python-version`, and the root `package.json`.

```bash
corepack enable
corepack pnpm install --frozen-lockfile
./launcher.sh --build
./launcher.sh --run
```

On Windows, use the same actions through `launcher.ps1`.

`pnpm install` also generates the desktop contract
(`packages/desktop-contract/generated/`) from the `pumas-rpc` export, so it
needs the Rust toolchain and compiles the exporter on its first run. The
generated files are build output and never committed; frontend and Electron
scripts regenerate them when their inputs change. See
[Electron](../electron/README.md#generated-catalog-and-download-contract).

Both wrappers require Node and delegate to `scripts/launcher/cli.mjs`; neither
wrapper owns release-specific parsing or environment policy. The shared
launcher accepts `linux`, `darwin`, and `win32` and returns exit code 5 for an
unsupported operating system.

## Standards

The standards source is:

```text
/media/jeremy/OrangeCream/Linux Software/repos/owned/developer-tooling/Coding-Standards/
```

Read `CORE-STANDARDS.md`, then use `STANDARDS-ROUTER.md` to select the canonical
workflow, topic, language, application, and boundary owners for the change.
Repository docs explain Pumas-specific facts; they do not replace the standards.

File length, directory count, and the existence of a `src/` directory are
diagnostic facts, not design or documentation requirements.

## Common Commands

### Rust

Cargo builds never download ONNX Runtime. Default core/RPC builds keep the
optional ONNX execution APIs and load the native library only when execution is
requested. Missing or invalid runtime files return a `runtime_library` backend
error that says how to install a compatible version; metadata/library-only use
needs no native SDK.

ONNX Runtime is a downloaded, version-managed runtime like llama.cpp. The
version manager (app id `onnx-runtime`) lists official ONNX Runtime releases
that export the C API the `ort` binding requests (C API 24, so 1.24 or newer),
one entry per build the host has a package for (`+cpu`, `+cuda12`, `+cuda13`),
installs them into `onnx-runtime-versions/<tag>` through the shared acquisition
service (resumable, publisher SHA-256 verified), and tracks installed, active
and default versions. Releases come from Microsoft's Python wheels first
(`onnxruntime` on PyPI, `onnxruntime-gpu` on PyPI and its `onnxruntime-cuda-12`
and `onnxruntime-cuda-13` feeds), of which only the native libraries are kept,
and from the `microsoft/onnxruntime` GitHub release archives only when the
package indexes cannot list any; a failed listing names every source and its
reason. Each ONNX Runtime profile runs its own
ONNX host (`pumas-rpc --onnx-host`) that loads `lib/` of the version the
profile launches, so profiles on different versions serve at once; see
[ADR 0009](adr/0009-onnx-runtime-downloaded-runtime.md). 1.24.2 is the
combination that was verified end to end; it is evidence, not a required
version.

A CUDA build needs no CUDA toolkit or cuDNN on the host: installing it also
installs the NVIDIA libraries its `onnxruntime-gpu` metadata names, resolved
to current NVIDIA wheels on PyPI, into `onnx-runtime-versions/<tag>/cuda/lib`,
and its host's `LD_LIBRARY_PATH` (Linux) or `PATH` (Windows) points there.
Only the NVIDIA driver must be installed. Tests resolve and install against
loopback package indexes and fixture wheels and never download real ones.

`ORT_DYLIB_PATH` remains an explicit developer override: set it to an absolute
`.so`/`.dylib`/`.dll` file before process startup and it wins over the installed
version. No Pumas package bundles the library, headless archives included.
For example, with an already verified Linux SDK:

```bash
ORT_DYLIB_PATH=/absolute/onnxruntime-1.24.2/lib/libonnxruntime.so \
  cargo test --locked --offline --manifest-path rust/Cargo.toml -p pumas-library
```

If its dependent libraries require an OS loader path, supply that only to the
invocation; do not change system loader configuration. `ORT_LIB_PATH` and
`ORT_PREFER_DYNAMIC_LINK` belonged to build-time linking and are not runtime
selectors in this mode. The binding retains its process-wide loaded library,
which is why each profile has its own host: a load whose verified library
differs from the one ORT already adopted in that process (or whose file changed
after verification) is refused with that reason. Applications embedding
`pumas-library` keep ownership of ORT environment settings and must select the
same library before any other direct ORT calls.

Consumers that only need model metadata can declare `pumas-library` with
`default-features = false` to omit ONNX Runtime; add `s3` only when they call
the S3 reader. The [Rust guide](../rust/README.md#features-and-variants) owns
what each feature actually gates. Cargo features unify
additively, so audit the entire consumer graph: another dependency enabling ORT
defaults can reintroduce its optional download capability and is unsupported.
`scripts/release/check-dependency-features.py` guards the workspace's default,
all-feature, binding and explicit ONNX graphs on all declared desktop targets.

```bash
./scripts/rust/check.sh
cargo test --manifest-path rust/Cargo.toml -p pumas-library <test-filter>
```

The aggregate script runs formatting, all-target/all-feature Clippy (which also
compiles every target), workspace tests and docs, and no-default compilation. It
excludes `pumas_rustler`, which needs an Erlang/OTP host.

Integration tests are modules of a few test executables rather than one
executable per file, because each executable links the whole library:

- `pumas-library`: `tests/integration/` (add a file and declare it in
  `main.rs`), `tests/registry_override/` for tests that set
  `PUMAS_REGISTRY_DB_PATH` (serialized by its `RegistryOverride`), and the
  focused `tests/physical_store_lifetime.rs` harness.
- `pumas-rpc`: `tests/integration/`.

A backend you start for a test looks at this computer's drives for other
libraries, and marks the top of the drive its own library is on. Start it with
`PUMAS_VOLUME_ROOTS=` (empty) to prevent both, or list folders in it, separated
as in `PATH`, to stand in for drives. The test harnesses set it.

Filter by module, for example
`cargo test -p pumas-library --test integration intent_ipc_tests::`. A test that
re-runs its executable as a child names itself with
`support::exact_test_name(module_path!(), "...")`.

### Frontend

```bash
npm run -w frontend lint
npm run -w frontend check:types
npm run -w frontend test:run
npm run -w frontend build
npm run -w frontend build:library-only
```

`pnpm --dir frontend test:desktop-contract` also exercises the model import UI,
built privileged preload, native S3 RPC and owned loopback HTTPS objects. It
builds the locked, inference-disabled S3 RPC offline and uses Cargo's reported
executable; the locked dependencies must already be cached. For an independently
pinned candidate, set `PUMAS_S3_PUBLIC_RPC_BIN` to that exact executable. This
mounted React/jsdom and native-process check establishes import behavior, not a
native browser/Electron window, hosted S3 service, or model inference.

### Electron and Launcher

```bash
npm run -w electron lint
npm run -w electron test
npm run -w electron validate
npm run test:launcher
node scripts/launcher/cli.mjs --help
```

The release smoke owns the process tree it starts. At maximum uptime it requests
graceful POSIX process-group termination, escalates to a forced group kill after
the grace window, and fails if forced cleanup is not observed by the final
deadline. Windows does not expose an equivalent graceful tree operation to this
launcher, so it reports that mechanism unavailable and escalates to bounded,
observed `taskkill.exe /t /f`. These are failure/cleanup semantics, not evidence
that the packaged application works on a target OS.

### Torch Sidecar

```bash
python3 -m ruff check torch-server
python3 -m ruff format --check torch-server
python3 -m unittest discover -s torch-server/tests
```

The unit suite can install local fakes for missing runtime packages. Use a real
resolved Torch environment for ASGI, middleware, loading, or inference claims.

## Frontend Conventions

- Backend responses and persisted browser data remain `unknown` until decoded.
- Hooks own async work, cancellation, current-invocation checks, and cleanup.
- Components render backend-owned state; they do not invent durable success.
- Prefer native semantic controls. When richer interaction is needed, use an
  established accessible pattern with keyboard, focus, naming, dismissal, and
  state behavior verified together.
- The ESLint policy requires `useHover` from `frontend/src/hooks/useHover.ts`
  rather than raw mouse hover handlers.

Theme tokens live in `frontend/src/index.css` as CSS custom properties. Use
semantic tokens rather than hard-coded colors. Do not claim contrast or
reduced-motion compliance without current representative evidence.

## Verification Design

Every permanent gate needs a named claim, proof boundary, adequate oracle,
known overlap, and enough marginal value to justify its maintenance. Examples:

- a typecheck proves static type consistency, not runtime payload validity;
- jsdom component tests do not prove real focus or layout behavior;
- a cross-platform build does not prove runtime behavior on that platform;
- a startup smoke proves startup, not a user workflow; and
- generated bindings do not prove that a host can load and call them.

Choose targeted evidence first, then broaden where the changed boundary or
release risk requires it.

## Permanent Verification Inventory

Repository hooks provide optional early local feedback when a contributor
installs them. They can block that local Git operation, but Git bypass remains
operator authority and the hooks do not establish repository acceptance.

The `Build` workflow runs on pull requests targeting every branch, pushes to
`main` and `dev/` branches, `v*` tag pushes, and manual dispatches. Source quality and contract jobs
run for every trigger, except that a pull request runs only the jobs its
changed paths can affect and skips the macOS legs, the optimized inference
candidate and the Arm64 legs unless asked
([below](#pull-request-job-selection)). A *candidate run* is a `v*` tag push or a manual dispatch
with `build_candidates=true` (which also requires `expected_source`): only
candidate runs build optimized releases, packages, package smoke checks and the
release candidate. Pull requests, branch pushes and ordinary manual
dispatches instead run the bounded review jobs, so the merged commit gets the
same gates as its pull request (a `dev/` push leaves out
`review-inference-linux`). A failing step blocks its workflow and dependants; whether
a workflow is required to merge is external branch-protection state and is not
asserted here.

Setup, cache, download, upload, and artifact-transport steps are prerequisites,
not independent evidence claims. The table lists the semantic gates that are
intended to decide a property.

| Gate and schedule | Claim and deciding oracle | Overlap and marginal value | Blocking authority and environment |
| --- | --- | --- | --- |
| `check-commit-message` at installed `commit-msg` | The first non-comment subject follows the project conventional-commit grammar in `CONTRIBUTING.md`; the repository shell matcher is the executable oracle. | Earlier feedback than review/CI; it does not prove change quality. | Blocks the local commit unless bypassed; representative local Bash/Git environment. |
| `trailing-whitespace` and `end-of-file-fixer` at installed `pre-commit` | Selected text files contain no trailing whitespace and end with the tool's normalized final newline; the post-transform bytes are the oracle. | Covers docs/config formats outside language formatters; mutation is exposed for restaging. | Blocks the local commit until changes are restaged unless bypassed; supported local pre-commit environment. |
| `check-yaml` at installed `pre-commit` | Selected YAML parses as YAML; the pinned hook parser is the oracle. | Actionlint is deeper for GitHub workflows, while this covers other YAML syntax only. | Local/bypassable; supported local pre-commit environment. |
| `check-merge-conflict` at installed `pre-commit` | Selected text has no unresolved merge-marker pattern; the pinned scanner is the oracle. | Git already rejects unresolved index entries; this catches accidentally staged marker text. | Local/bypassable; supported local pre-commit environment. |
| `check-json` at installed `pre-commit` | Selected strict-JSON files outside the declared frontend/`.vscode` exclusions parse; the pinned parser is the oracle. | Package/tool consumers also parse files they read; this supplies earlier staged-file diagnosis for the remaining scope. | Local/bypassable; supported local pre-commit environment. |
| `detect-private-key` at installed `pre-commit` | Selected staged text has no key signature recognized by the pinned detector. | Low-cost defense for known signatures; it does not prove secret absence or safe diagnostics. | Local/bypassable; supported local pre-commit environment. |
| Changed-path classification in `changes` (`scripts/ci/classify_changes.py`) | A pull request gets `code`, `rust`, `macos`, `package` and `arm64` from its changed paths since the merge base and its current labels, as [Pull request job selection](#pull-request-job-selection) states; every other trigger gets `true` for all five. `scripts/ci/test_classify_changes.py` in `lint-workflows` tests the rule against real scratch repositories. | Skips jobs only; it proves nothing about the skipped jobs' claims for that pull request, which the push to `main` then checks. | Workflow-blocking on Linux CI for every trigger: a classifier failure fails the run instead of choosing a scope. |
| Actionlint in `lint-workflows` | GitHub workflow structure and expressions satisfy Actionlint's model; Actionlint is the independent parser/static oracle. | Deeper than generic YAML parsing for `.github/workflows`; does not execute jobs. | Workflow-blocking on Linux CI for every trigger. |
| `check:dependency-ownership` in `lint-workflows` | Root owns no runtime/dev packages and each workspace declares the tool set the repository policy assigns it; manifests are inputs and the repository checker owns the mapping. | Package installation proves resolution, not declaration ownership. | Workflow-blocking, deterministic Node check on Linux CI; local on demand. |
| `check:release-versions` in `lint-workflows` and release preparation | Root, frontend, Electron, and Rust workspace release versions are identical and version tags match them; their manifest values are the authoritative inputs. | Packaging may expose a mismatch later; this provides direct causal diagnosis before builds. | Workflow-blocking, deterministic Node check on Linux CI; locally required before release. |
| Release-script tests in `lint-workflows` (`node --test scripts/release/*.test.mjs`, `test_s3_build_provenance.py`) | Release scripts satisfy their unit assertions, including the attribution checker, the generator's license policy and the workflow's attribution wiring. | Unit evidence only; the `release-attribution` job runs the generator on the real locked graph. | Workflow-blocking on Linux CI for every trigger. |
| `release-attribution` (`generate-notices.py` default and `--features s3`, then `check-attribution.cjs` for each) | Every dependency in the locked default and S3 Rust closures (all three desktop targets), the production JavaScript closure and Electron has readable license text and a declared license allowed by `rust/deny.toml`; the generated collections match the checked-out inputs. Components Pumas downloads at run time (CPython, Torch, llama.cpp, ONNX Runtime) are not redistributed and not collected. The collections are uploaded as the `release-attribution` artifact that every packaging job embeds. | `cargo-deny` checks Rust licenses on the whole workspace graph but is advisory on reviews; this blocks on the shipped closures, including JavaScript. Declared licenses are package metadata, not a legal review of each text. | Workflow-blocking on Linux CI for every trigger. |
| `scripts/rust/check.sh` in `rust-quality` | Formatting, all-target/all-feature Clippy (which includes compilation), workspace tests (with `pumas-rpc/test-support`, for the RPC tests that drive a real native download), doctests, and no-default compilation each satisfy their named tool/assertion contract. | Complements release target builds with static, debug, docs, and feature evidence; excludes the separately owned Rustler host claim. It is the Linux run of the default-feature tests that `torch-quality` selects on Windows and macOS. | Workflow-blocking on representative Linux CI; local aggregate command. |
| No-default and S3 tests in `headless` | `pumas-library` passes all its tests with no features, and also with `s3` and `test-support` (which includes `hf-client`): the S3 reader, acquisition, prefix and import-workflow tests and the Hugging Face tests, without inference plugins. `pumas-rpc` passes all its tests with only `s3`, as its backend without inference ships; the S3 import tests over HTTPS exist only there. The library with only `s3` lints clean; the Linux audio read-confinement proof passes; the inference-disabled release backend builds and `smoke-rpc.py --inference-disabled` sees health without inference routes. | The no-default graph is otherwise compiled only by `check.sh`; this executes it. Each feature set recompiles the library, so S3 and Hugging Face share one. | Workflow-blocking on Linux CI for every trigger. |
| Frontend ESLint, `check:types` and `test:run` in `build-frontend` | Lint rules, the no-emit TypeScript program and Vitest component/unit assertions pass; each tool is the oracle for only its own rules. | Decides local renderer behavior only; representative browser/Electron workflows remain separately owned. | Workflow-blocking on representative Linux CI for every trigger; local on demand. |
| Desktop contract gates in `build-frontend` (`generate:desktop-contract`, `check:desktop-contract`, `test:desktop-contract-generator`, `test:desktop-contract-conformance`, frontend `test:desktop-contract`) | The decoders every later step and packaging job uses are generated from the current Rust export and `electron/contracts/` (they are build output, never committed); generating the real contract twice, once through a relocated dependency workspace, gives identical output with no host path; constructor-produced fixtures pass the generated validators through the real bundled preload and renderer. Packaging jobs download the `generated-desktop-contract` artifact; with `PUMAS_DESKTOP_CONTRACT_REQUIRE_CURRENT=1` (also set in `build-frontend`), any `ensure:desktop-contract` or `check:desktop-contract` that finds the files not current for its checkout fails instead of exporting again. | Typecheck proves only static consistency; these prove the shipped decoders match the producer. | Workflow-blocking on representative Linux CI for every trigger; the `generated-desktop-contract` upload and its downloads are candidate runs only. |
| Electron ESLint, `validate` and `test` in `build-frontend` | Electron TypeScript satisfies lint and type rules; Node tests prove the IPC allowlist/request, launcher, and process-boundary assertions. | Packaging jobs re-run `test` on each packaging OS for target-specific value. | Workflow-blocking on representative Linux CI for every trigger; also on each packaging OS in candidate runs. |
| `test:launcher` in `build-frontend` and packaging jobs | Shared CLI parsing, closed platform selection, action delegation, package-manager invocation, wrapper delegation, and controlled max/grace/force/process-tree outcomes satisfy their Node and child-process assertions. | Release smoke traverses a real startup path; Linux execution does not prove Windows or macOS process behavior. | Workflow-blocking on Linux CI for every trigger; also on each packaging OS in candidate runs. |
| Frontend default and library-only builds in `build-frontend` (`test:library-only`, `check-frontend-variant.mjs`) | The library-only Vitest suites pass; Vite emits both renderer bundles; the library-only bundle, built into its own directory, lacks string literals unique to the inference-plugin modules that its mode replaces, and the default bundle has them. The default bundle is the input to every Electron package job. | Does not prove renderer behavior. | Workflow-blocking on Linux CI for every trigger; the `frontend-dist` upload is candidate runs only. |
| `dependency-audit` (`scripts/release/dependency-audit.mjs`) | `cargo-deny` (advisories and licenses, `rust/deny.toml`), `pnpm audit` and `pip-audit` find no unaccepted advisory in the gating scans listed in [Security](SECURITY.md#dependency-scans); results are the `current-vulnerability-results` artifact. | Attribution checks prove notices match the graph, not that it is free of advisories. Results depend on the advisory databases on the day of the scan. | Advisory (`continue-on-error`) on pull requests and pushes to `main`; blocking for version tags and `build_candidates` runs, where `release-candidate` also needs a passing review of the same commit. Linux CI. |
| Torch Ruff, release-contract and unit tests in the `torch` shard of `torch-quality` | `torch-server`, `scripts/release` and `scripts/rust` satisfy Ruff lint and format; release-metadata and headless-owner unit tests pass; sidecar unit assertions pass with their declared fakes. | Does not prove ASGI, middleware, model loading, GPU, or inference in a resolved Torch environment. | Workflow-blocking on native Linux, Windows and macOS for every trigger; pull requests run macOS only when [selected](#pull-request-job-selection). |
| Native cargo tests in `torch-quality` (`scripts/rust/native_qualification.py`) | Focused `pumas-library`, `pumas-app-manager` and `pumas-rpc` tests for Torch selection, acquisition and import custody, retained-download reconciliation, registry ownership, process ownership, HTTP drainage and RPC shutdown pass on Windows and macOS, as do stable-diffusion.cpp's fixture checks (asset selection, zip extraction, command line, refusals and a stand-in server's lifecycle; no real build or model is downloaded), the installs of a connector's program from a loopback site and, on macOS, a stand-in connector's whole life. Each filter matches at least one runnable test on that host. | On Linux, `rust-quality` and `headless` run every one of these tests, so no Linux leg repeats them; these expose Windows and macOS path, handle and process behavior on every trigger rather than only in candidate runs. Three shards (`torch`, `default-features`, `inference-disabled`) each build a package with one feature set, because another one recompiles it. Windows runs them in parallel; macOS runs all three in one job (`all`), because GitHub drops a job that waits too long for one of its few macOS machines. Every build here and in `llama-cpp-native-e2e` denies warnings, so a cfg-specific warning in the product or its tests fails the review instead of a candidate run; warnings only in examples or the UniFFI tests still wait for the candidate run's all-target check. | Workflow-blocking on native Windows and macOS for every trigger; pull requests run macOS only when [selected](#pull-request-job-selection). |
| `review-inference-linux` | The exact review head builds through the strict inference producer, the extracted archive bundles no runtime and matches its authenticated build identity, its Pumas installs the newest stable `+cpu` ONNX Runtime through the version manager, and a deterministic untrained ONNX graph imports, loads, executes and unloads on a profile pinned to that version, with the loaded library observed in the installed version directory. | A review-only archive; it cannot satisfy the release inventory or qualify pretrained models or other OSes. The runtime version is resolved at run time and needs network access to GitHub. | Pushes to `main`, ordinary manual dispatches and [selected](#pull-request-job-selection) pull requests, on Linux CI. |
| `torch-native-e2e` | Through the real native RPC (`torch-managed-python-acceptance.py`): a CUDA selection on a host without an NVIDIA driver is refused with the driver's download page and starts no install (macOS refuses CUDA with its reason); managed Python and Torch CPU install from scratch; a small embedder downloaded through Pumas is served by the Torch sidecar and its embeddings rank a paraphrase above an unrelated sentence; after a restart it serves again; a damaged install refuses to start naming its repair, and removing and reinstalling it serves again. | Real-network install and serving evidence on CPU; not CUDA/MPS device execution (run locally with `--build cu130 --device gpu`) or image adapters, and `torch-server/tests_native` is not run (see [Security](SECURITY.md#dependency-scans)). The acceptance tooling runs on the exact CPython in `scripts/release/acceptance.python-version`, because its process-group runner uses `os.waitid`, which macOS CPython has only from 3.13. | Ordinary manual dispatches and `v*` tags (not `build_candidates` runs) on native Linux, Windows and macOS. |
| Release target builds and tests in `build-rust`, `rust-release-tests` and `windows-release` | The non-Rustler workspace compiles warning-free and in release mode for each target, its tests pass under the `ci-test` profile, and the staged backend starts (`smoke-rpc.py`). Desktop packages do not bundle ONNX Runtime. | Linux debug tests overlap; runner-specific execution exposes OS behavior; startup is not inference. | Candidate runs only: Linux x64 and macOS arm64 build in `build-rust`, Windows x64 builds in `windows-release`; the tests of all three run beside them in `rust-release-tests`. |
| Headless archives in `headless-rpc` and `headless-inference` | Each no-inference and inference headless archive is produced with exactly the inventory entry `check-artifacts.mjs` expects and bundles no runtime; the inference producer binds source and schema bytes and runs authenticated owner startup and graceful shutdown, and each extracted inference archive installs ONNX Runtime through its own Pumas and runs an untrained synthetic ONNX graph on it. | No pretrained-model or embedding-quality evidence; the runtime version is resolved at run time. | Candidate runs only, native on Linux x64, macOS arm64 and Windows x64. |
| Electron-builder package steps in `build-electron`, `build-electron-no-inference`, `windows-release` and `windows-no-inference` | Each runner produces the full or no-inference installers the artifact plan names; `check-artifacts.mjs` rejects missing, empty, duplicate, and unexpected files. | Does not prove installation, startup, contents, signing, or user behavior. | Candidate runs only, on Linux, macOS, and Windows. |
| Package smoke checks (`smoke-linux-packages.py`, `smoke-macos-package.py`, `smoke-windows-packages.py`, each with `--variant no-inference` for that line) | Linux installers extract with resources matching build inputs and start their RPC; the macOS DMG copy and Windows NSIS install match build inputs and start RPC and desktop (Windows also the portable executable); no-inference packages lack inference routes. | Native startup evidence; signing, notarization, SmartScreen, interactive workflows, and packaged inference require separate acceptance. | Candidate runs only, on each native OS. |
| Desktop GUI acceptance (`pnpm --dir electron test:gui-acceptance`) in `build-electron` and `windows-release` (default renderer, default backend) and `build-electron-no-inference` and `windows-no-inference` (library-only renderer, inference-disabled backend) | Through the built desktop entry, Playwright for Electron and a real `pumas-rpc` on scratch libraries: each launcher-root state (ready, recovery from an invalid environment root, recovery from an invalid saved root through to the saved selection and restart request, bridge-unavailable from the watchdog, no preload) is revealed only after main's marker frame and the renderer's committed presentation, with the expected screen at reveal; the renderer's build mode shows or omits the inference engines; a backend-reported degraded subsystem, a backend refusal and a backend that never becomes ready each show their reason; a link click hands its URL to `shell.openExternal` (stubbed, so no browser opens) without navigating or opening a window. Evidence (probe timeline, Electron log, screenshot per scenario) is uploaded as `gui-acceptance-*`. | Built entry, not the installed package (packaged Electron refuses the `-r` probe). Watchdog and never-ready cases inject their fault at main's IPC and process boundary (`gui-acceptance/main-probe.cjs`). Playwright adds Chromium switches (background throttling and paint holding off); Linux runs under Xvfb with Chromium's user-namespace sandbox enabled by sysctl; there is no GPU. | Candidate runs only, on Linux (Xvfb), macOS and Windows. |
| Staged release backend plus `launcher.sh --release-smoke` in `verify-launcher` | The Linux release layout builds and the Electron process starts under the recorded Xvfb smoke conditions for its bounded observation. | Build/startup only; no user workflow or non-Linux runtime claim. | Candidate runs only, on Linux Xvfb CI. |

`release-candidate` runs only after every candidate-run QA job succeeds. It
checks that the downloaded set is exactly the sixteen files in
`scripts/release/artifact-plan.json`, then writes the license, notices
and SHA-256 checksums over the final files. The Build
workflow stays read-only. After a successful version-tag build, the separate
`draft-release.yml` workflow checks those checksums and that the tag still
names the built commit. It then attaches the files to the tag's **draft**
GitHub release, creating the draft if needed. It never publishes, and it
refuses to touch a release that is already published. See
[Releasing](../RELEASING.md) for the remaining publication obligations.

### Pull request job selection

The first job, `changes` ("Classify changed paths"), runs
`scripts/ci/classify_changes.py` on the paths a pull request changes since the
merge base of its base and head, and on the pull request's current labels. It
answers five questions; branch pushes, `v*` tags and manual dispatches
(including `build_candidates`) get `true` for all five without diffing, so
they run every job, macOS included. Shared jobs wait for `changes` alone: under
load each extra job in a chain is another wait for a runner.

**`code`: is anything not documentation?** A path is documentation when it is
under `docs/` or is a `*.md` file, with these exceptions, which always count as
code:

- anything under `.github/` or `scripts/`, Markdown included, because those
  directories drive CI and releases;
- Markdown inside a `test`, `tests`, `__tests__`, `fixtures`, `__fixtures__` or
  `testdata` directory, because tests may read it (Pumas reads `README.md` as a
  model card);
- every other path: code, configuration, lockfiles and manifests;
- an empty diff, which cannot prove anything.

A rename counts both its old and its new path, so moving code into `docs/` is
not docs-only. A docs-only pull request runs only `changes` and
`lint-workflows` ("Workflow and release contracts"). The repository has no link
or prose checker; the `lint-workflows` release tests include the check that
generated notices are never committed under `docs/`.

**`rust`: is any code path outside the frontend workspaces?** The frontend
workspaces are `frontend/`, `electron/` and `packages/desktop-contract/`. A
pull request whose code paths are all inside them skips `rust-quality`,
`headless`, `torch-quality`, `llama-cpp-native-e2e`,
`community-tokens-windows-e2e`, `basalt-arm64` and `review-inference-linux`.
It still runs `release-attribution`,
`dependency-audit` and `build-frontend` (which builds the Rust contract
export). Root manifests such as `package.json` and `pnpm-lock.yaml` are not
frontend-only, so they run the Rust jobs too. A Rust-only pull request still runs
`build-frontend`, because the desktop contract it checks is generated from the
Rust export.

**`macos`: do the macOS legs run?** The macOS legs of `torch-quality` and
`llama-cpp-native-e2e` are the slowest to get a runner, so a pull request
skips them unless one of these holds:

- it carries the `ci:macos` label (add the label, then push or re-run all jobs
  of the Build run: the label is read when `changes` runs, not from the event);
- it changes `.github/workflows/`, `rust-toolchain.toml` or the platform layer
  `rust/crates/pumas-core/src/platform/`;
- it changes a code file whose name contains `macos` or `darwin` (for example
  `scripts/launcher/platform-macos.mjs`).

**`package`: does the optimized inference candidate build?**
`review-inference-linux` builds the shipped configuration with whole-program
optimization, which takes longer than any other review job. A pull request
runs it only when it carries the `ci:package` label or changes an input of the
candidate: `.github/workflows/`, `scripts/release/`, `rust-toolchain.toml`,
`LICENSE`, any `Cargo.toml`, `Cargo.lock`, `build.rs` or `build_info.rs`, the
owner discovery code, or a path containing `onnx`.

**`arm64`: do the Basalt Arm64 legs run?** A pull request runs `basalt-arm64`
only when it carries the `ci:arm64` label or changes `.github/workflows/`,
`rust-toolchain.toml`, the platform layer, `native_*` in the library's `src/`,
or a path containing `basalt`.

Frontend workspace paths never select `package` or `arm64`. Every push to
`main` runs both, so a regression from an unexpected path shows there: add the
label to a pull request whose risk the paths do not show.

macOS packaging and release jobs never run on pull requests anyway. The push
to `main` runs every macOS leg, and every candidate run builds and tests macOS
before `release-candidate`, which needs all of them; no candidate job reads the
`changes` outputs, so nothing ships without macOS.

Every skipped job reports *skipped*. GitHub counts a skipped job as passing, so
the Build run still concludes `success`. `draft-release.yml` reacts only to a
successful `push` run on a `v*` tag, so a pull request's scope cannot start
release work. If the classifier cannot answer, for example because git or the
label lookup fails, `changes` fails and so does the run; it does not fall back
to either answer. The job summary states the chosen scope and why.

A new push to a pull request cancels that pull request's running Build
(`concurrency` keyed on the workflow and pull request number). Tags and
dispatches each get their own group and are never cancelled.

Pushes to `main`, and to each `dev/` integration branch, share one group per
branch. A running build of the branch is never stopped, but of the builds
waiting behind it GitHub keeps only the newest and marks the others
*cancelled*. The newest contains every merge before it, so all merged code is
still tested. A failure can therefore come from any merge since the branch's
last completed build; to find which, dispatch the Build workflow on a branch at
the commit in question. Two things stay with `main`: a `dev/` push does not run
`review-inference-linux`, and it reads the Rust build caches without saving any.

### Pending Higher-Fidelity Claims

| Claim gap | Implementation owner |
| --- | --- |
| Closed request/response contracts for every RPC method, desktop stream ownership, download teardown and crash recovery | [Standards follow-ups](plans/standards-follow-ups-2026-12/issues.md) SF-01, SF-02, SF-11 |
| Target runtime support for Torch | [Torch cross-platform runtime management](plans/torch-cross-platform-runtime-management/plan.md) |

These gaps remain pending until their owners record the required
contract, system, user-workflow, required-real, or release-artifact evidence.
A lower-fidelity row above cannot close them.

## Documentation Lifecycle

Update the nearest current owner document. Add a new document only when it has
a distinct durable audience or decision owner. Do not create per-directory
READMEs, duplicate command guides, or permanent implementation diaries.

Plans are temporary execution authority. Once complete or abandoned, preserve
durable decisions in an ADR/current guide and remove the plan. Audits are dated
snapshots and must name their code and standards baselines.

## Retained-download recovery qualification

The [contract](contracts/download-location-reconciliation.md) owns local acceptance;
[Opening an older library](library-upgrade.md#recover-a-failed-download-whose-files-moved)
describes the user action.
Run `cargo test --locked --manifest-path rust/Cargo.toml -p pumas-library retained_location`
with default features and `--no-default-features`. The native CI matrix runs both.
`scripts/acceptance/download_location_reconciliation.py RPC --temporary-parent PATH`
qualifies actual RPC and reopen using tiny authored fixtures. The companion
`download_location_reconciliation_ui.mjs ELECTRON FIXTURE [SOURCE_ELECTRON_DIRECTORY]`
requires that helper's authored marker and uses the actual renderer/preload/IPC/RPC
in the normal Electron sandbox. Qualify display/session and process isolation;
never direct these helpers at a real library.
