# Electron Desktop Shell

Electron owns the privileged desktop boundary between the React renderer and
the local Rust sidecar.

## Responsibilities

- create and secure application windows;
- expose the narrow preload API available to the renderer;
- start, monitor, and stop `pumas-rpc`;
- validate renderer IPC requests before forwarding them;
- own native dialogs and other desktop-only operations; and
- package the renderer, RPC binary, and platform icons.

Electron does not own model-library rules or durable runtime truth.

```text
React renderer
  -> preload API
    -> validated Electron IPC
      -> loopback HTTP/JSON-RPC
        -> pumas-rpc
```

## Security Boundary

Renderer windows use context isolation and sandboxing. Do not enable direct
Node access or add a generic IPC/RPC escape hatch. The executable RPC method
contract (request and reply decoders) is `src/rpc-method-registry.ts`;
`src/ipc-validation.ts` applies it before dispatch.

The preload exposes the whole desktop bridge to any document it runs in, so
`src/window-security.ts` keeps every renderer on the bundled application
(installed for each `web-contents-created`, not only the main window):

- child windows are always denied; an http/https URL is handed to the system
  browser after `validateExternalUrl`, anything else is refused with a logged
  reason;
- `will-navigate` and `will-redirect` are denied unless the target is the
  bundled entry document (or, unpackaged with `--dev`, the dev-server origin);
  webview attachment is denied;
- browser permissions and device access are denied, except
  `clipboard-sanitized-write` for the application document (copy buttons);
- every `ipcMain` handler checks that the sender is the main window's top frame
  showing an application document; a refused `api:call` never reaches the
  backend.

The renderer opens external URLs only through `ExternalLink` /
`openExternalUrl` (`frontend/src/components/ui/`), which call `api.open_url`.
Frontend lint forbids `target` on links and `window.open`.

`--dev` (dev server) and `--debug` (DevTools, debug sidecar logging) apply only
to unpackaged builds. Packaged builds disable DevTools and install a menu
without DevTools or reload accelerators.

TypeScript interfaces are compile-time projections, not validation of runtime
messages. A contract change must update the receiver decoder, producer,
consumer, and negative tests together. Treat sidecar logs as sensitive: they
can contain backend diagnostics and must not expose credentials. Electron logs
sidecar stdout/stderr at `debug`, below the persisted file level (`info`), and
an unparseable RPC response is reported by method, HTTP status and size, never
by its body.

### Backend setup observation

`start_backend_setup(backend, expectedPreviousOperationId?)` and
`get_backend_setup(backend)` expose the retained Rust setup owner for
`python_conversion`, `llama_cpp`, `nvfp4`, `fp8` and `sherry`, independently of inference
plugin support. Preload and main IPC validate requests with the Rust-generated
decoders; preload validates the existing redacted setup outcomes. Neither layer
installs, retries or falls back automatically. A missing/unsupported RPC method
remains an error, not a request to use blocking setup instead.

Keep the selected backend alongside its snapshot; JSON-RPC request correlation
associates the response with that selection. Null setup is an owner-local absence,
not a readiness result. Omitted/null retry tokens attach without retrying; only a
matching terminal operation ID can admit a successor. Reads never install and
remain available after setup shutdown. IDs do not survive owner/process restart.
Core excludes setup and managed conversions at the same stable root; contention
becomes a failed operation, without queuing or automatic retry. Direct backend
calls, independent readiness probes and external tools remain caller-coordinated
(see the [core contract](../rust/crates/pumas-core/README.md)). This bridge
contract does not add quantization controls or establish real tool/GPU readiness.

### Generated catalog and download contract

The selected catalog, FTS, download, and recovery declarations remain in Rust
`pumas-rpc/src/contract.rs`. The optional `export-contract` feature derives
Draft 7 schemas with Schemars 1.2.0: serialization contracts for results and
deserialization contracts for requests. Its export module selects existing
wire invariants, including UTF-8 byte limits and recovery-result correlations.
It does not confer filesystem or recovery authority.

Request projections describe the canonical desktop outbound spelling accepted
by Electron's registry and Rust. They do not promise every standalone Rust
deserialization alias; methods still dispatched through the `Legacy` command
remain outside the generated contract. A request may nest a type that a reply
also carries (a runtime profile, a model route): Rust reads a defaulted field
as optional but always writes it, so the request-side definition is exported as
`<Name>Input` when the two differ.

`src/rpc-method-registry.ts` is the renderer's RPC contract: one entry per
method a preload bridge method calls, each with the decoder for its request
and for its reply. Main refuses any other method, and a bridge method with no
renderer caller is deleted together with its entry (the backend keeps the RPC
method for its other consumers). Preload decodes the request before IPC and the
reply before the renderer sees it; a value that fails either is a
`DesktopContractError`, never a fallback value. Main decodes the request again,
because a renderer can bypass preload. Methods that take no parameters decode
with `EmptyParams`. Saved S3 sources use the closed Electron decoders in
`src/s3-sources-contract.ts`; every other decoder is generated from the Rust
export.

There is no undecoded path: every registered method has both decoders, and
the request and reply types are the ones the Rust handler reads and writes
(producer fixtures in `desktop_contract_fixtures()` are checked by
`test:desktop-contract-conformance`). `tests/rpc-contract-coverage.test.mjs`
calls every registered method once through the compiled preload and, for each
one, proves a malformed reply is refused without a retry; a new bridge method
fails that test until it has a coverage entry (SF-01 in the
[standards follow-ups](../docs/plans/standards-follow-ups-2026-12/issues.md)).

The generated contract is build output and is never committed.
`scripts/generate-desktop-contract.mjs` runs that exporter
(`cargo run --locked --profile contract-export -p pumas-rpc
--no-default-features --features export-contract`) and writes the contract to
the ignored `packages/desktop-contract/generated/` directory (the
`@pumas/desktop-contract` workspace package): decoders as JavaScript with
TypeScript declarations, and the standalone validators they call. The
`contract-export` profile builds into `rust/target/contract-export/`, so the
inference-free exporter never replaces the development backend in
`rust/target/debug/`. Beside the files, `desktop-contract.inputs.json` records
the identity of the inputs (`rust/`, `rust-toolchain.toml`,
`electron/contracts/`, the generator and `pnpm-lock.yaml`: their Git object
ids plus any uncommitted diff and untracked files) and the hash of each file.

Generation runs on its own: `pnpm install` runs it once (the package's
`prepare` script), and every frontend and Electron script that reads the
contract (`dev`, `build`, `lint`, `validate`, `check:types`, the test
scripts, `watch`) first runs `ensure:desktop-contract`. That step does nothing
when the recorded inputs match the working tree and the directory holds
exactly the recorded files; otherwise it exports again. Editing Rust therefore
costs one export per change, not one per script. The first export in a
checkout compiles the exporter, so a Rust toolchain is required for any UI
build. Without a Git repository, or while an untracked nested repository sits
inside the inputs (Git does not report its contents), the inputs cannot be
identified and every
script exports. `pnpm --dir electron run generate:desktop-contract` always
exports again.

In CI, `build-frontend` generates the contract once and uploads it as the
`generated-desktop-contract` artifact for the packaging jobs, whose clean
checkouts match the recorded inputs on every platform, so they never compile
the exporter. Install-time generation is skipped when `CI` is set. Those jobs
set `PUMAS_DESKTOP_CONTRACT_REQUIRE_CURRENT=1`, which makes `ensure` and
`check:desktop-contract` fail rather than export when the files are not
current. `check:desktop-contract` exports the contract and generates it twice,
once through a relocated dependency workspace, and fails unless the output is
identical and contains no host path; if the generated directory is current for
the checkout, its bytes must also equal the fresh output.

The frontend imports the package directly. Electron imports it through
`src/desktop-contract.ts`; `scripts/bundle-preload.mjs` replaces that module's
tsc output with a self-contained CommonJS bundle and bundles it into preload,
so the packaged app ships no workspace package.

Payloads that Electron owns (the launcher-root startup state, selection and
library-upgrade payloads, the model-import selection and update-stream errors)
are declared in `electron/contracts/*.schema.json`. The generator
merges them with the Rust export, so main, preload and the frontend share one
generated type and validator; a name declared by both sources is an error.
These declarations ship with their consumers and stay closed.

The response and stream validators generated from the Rust export are closed
as well (`additionalProperties: false`): the desktop and its backend ship and
upgrade as one unit. A packaged desktop ignores `PUMAS_RPC_BINARY` and always
runs the `pumas-rpc` in its own resources (`src/backend-path.ts`), so a newer
backend is never paired with older validators; the override remains for
source checkouts (`./launcher.sh`). An additive backend field reaches the
desktop only after regeneration. The "additive changes are non-breaking" rule
applies to external RPC consumers, whose clients ignore unknown fields; it
does not apply to this bundled pairing.

Update streams (model library, downloads, runtime profiles, serving status and
status telemetry) are declared by the backend and decoded in preload. Each
subscription takes a required `onError`: a payload that fails its contract is
never dropped silently. Its reason, naming the failed rule and location, goes
to `onError`, and the renderer reloads from the RPC snapshot. Decoders never
put a field's value in a rejection reason. Transport loss reaches the same
`onError`: main forwards each stream's "ended"/"failed" outcome on
`<stream>:error` (an `UpdateStreamError`), and a refused subscribe or
unsubscribe is reported there too. Who owns a subscription is described under
[Sidecar and Events](#sidecar-and-events).

The backend's startup diagnostic is the exception to closed declarations. Rust
writes one `PUMAS_STARTUP_FAILURE=` line holding a `StartupFailureFrame`
(`pumas-rpc/src/startup_failure.rs`) for every fatal startup error, with a
bounded `detail`. An unpackaged Electron may run a backend from another build, so the frame's
schema is open: readers ignore unknown fields and treat an unknown `reason` as
`backend-unavailable`. The detail reaches the recovery screen as the startup
state's `detail`.

The export uses `cargo run --locked` and cannot update dependency resolution.
It may download missing crates pinned by `rust/Cargo.lock`, which Cargo checks
against the lockfile's checksums, so a fresh clone needs no separate fetch.
CI runs `cargo fetch --locked --manifest-path rust/Cargo.toml` first anyway.

`test:desktop-contract-conformance` uses a private temporary producer fixture
through `scripts/with-desktop-contract-fixtures.mjs`. The frontend's dedicated
`test:desktop-contract` command crosses the real bundled preload and renderer.
Both gates run in CI; selecting a conformance test without its required fixture
fails. Fixtures retain real temporary filesystem identity and are retired after
the command, rather than checking in or normalizing recovery tickets.

AJV 8.20.0 owns Draft 7 validation and compiles standalone validators. The thin
type generator rejects unsupported reachable constructs and format vocabulary.
Named Pumas refinements preserve product-specific wire consistency, not JSON
Schema semantics. Generated wrappers return copied, frozen values, or a
diagnostic naming the failed rule and its location. Preload is bundled with esbuild while retaining Electron's
sandbox; validators require neither runtime code generation nor Node imports.

The older cached Schemars 0.8 candidate was rejected because its default
deserialization view loses emitted-null versus omitted-field distinctions.
AJV 6 would require the archived `ajv-pack` for standalone output; AJV 8's
[maintained standalone generator](https://ajv.js.org/standalone.html) avoids
that dependency and runtime evaluation. Both tools are generation-only owned
dependencies; checked outputs are coordinated replacements, not a promise of
support for older backend cohorts.

## Launcher Root and First Frame

`src/launcher-root.ts` decides which library the desktop opens. An explicit
root always wins: first `PUMAS_LAUNCHER_ROOT`, then `--launcher-root`. Next
comes the root persisted in user data. Only when there is neither does the
shell use discovery, the AppImage portable folder, or a packaged or
development default. An explicit or persisted path must name a launcher root,
its `shared-resources` directory or `shared-resources/models`. Anything else,
or a persisted record that is malformed or unreadable, returns
`recovery-required` with its reason. The shell never falls through to another
library that discovery happens to find: an empty or invalid explicit value
does not create a new root, and neither does a bad saved one. A new selection
is persisted atomically (temporary file, file sync, rename, parent-directory
sync).

The renderer shows no backend-consuming content until it has decoded the
committed launcher-root state. Main reveals the window only after the frame
for that state has been painted (`src/window-presentation.ts`). Main inserts a
marker stylesheet, removes it once the renderer commits, and calls `show()`
only after it captures a frame without the marker. A hidden window's repaint
request can produce no subscription frame, so while it waits main repeats the
request every 100 ms together with a copy of the page's current surface
(`capturePage` with `stayHidden`); a copy counts only for the step it was
requested in, so one taken before the marker was seen never stands in for the
proof. Only one copy is pending at a time: on a slow renderer the repaint
request keeps repeating while the copy finishes. A copy still pending after
three retries is abandoned for a new one (the wait doubles each time), so a
copy that never settles cannot stall the reveal; a late copy still counts
for its own step. This costs about one second before the first reveal. The owner accepted that cost on 2026-09-05 instead of
revealing a frame that might be stale or blank. If the renderer has not
committed by the presentation deadline, main tells it the visibility timed out.
If it still has not committed after a further grace period, main ends the
application as a fatal startup failure rather than showing a window it cannot
vouch for. The presentation deadline is the backend's readiness deadline
(`BACKEND_READINESS_TIMEOUT_MS`, 30 seconds, which also bounds the startup
health check) plus 15 seconds, so a slow or hung backend ends startup with
its own reason ("did not finish starting within 30 seconds") before the
watchdog can replace it with the reasonless bridge-unavailable screen. A start
that opens a library volume by itself has `LIBRARY_VOLUME_READINESS_TIMEOUT_MS`
(120 seconds), and may then stop and start the selected library. `startupLimitMs`
adds these up, and the presentation deadline is that sum plus the 15 seconds.

## Sidecar and Events

Electron owns process lifecycle and forwards backend event streams to the
renderer. It must make startup, ready, timeout, exit, and shutdown outcomes
distinct. Events coordinate or invalidate cached state; they do not transfer
durable ownership into Electron.

Update-stream subscriptions are owned per window (`src/stream-subscriptions.ts`).
Each `onXUpdate` in preload sends `<stream>:subscribe`, and its returned
function sends `<stream>:unsubscribe`; main counts both against the sending
window's webContents. This holds for all five streams, the model library
included. A backend stream runs only while some window holds a subscription to
it. An unsubscribe that the window does not hold is refused with its reason,
and preload passes that reason to the subscription's `onError`. When a
window's webContents is destroyed or its renderer process is gone, only that
window's subscriptions are released, so a reopened window starts from zero.

Within a window the subscriptions belong to the page (document) that made
them. Both messages carry a page identity that preload generates once per
document (128 random bits as 32 lowercase hexadecimal characters); a request
without one is refused with its reason. When a full-page navigation commits
(Electron's `did-navigate`: main frame, cross-document, such as a reload from
the development reload keys, a Vite full reload, `location.reload()` or a
crash-recovery reload), the previous page is retired and its subscriptions are
released. The new page starts from zero; if it subscribes to nothing, the
streams stay stopped. Hash and history navigations within the document
(`did-navigate-in-page`) keep the page and its counts. A subscribe or
unsubscribe from a retired page is refused with its reason, so a late message
from the old document cannot release the new page's subscriptions. On
Electron 45, `did-navigate` reaches main before any message from the new
document, even one sent while its preload is evaluated, and messages the old
document sends while it unloads arrive before it; releasing on `did-navigate`
therefore never drops the new page's first subscription. Should a page the
window has not seen subscribe without an observed commit, it is still taken
as the newer page and the previous page is retired first.

Transport loss never releases a subscription. If a stream ends or fails while
the backend runs, every subscribed window gets `<stream>:error`, and the
forwarder keeps running while the bridge reconnects it (from its cursor where
the stream has one). If the backend exits, main stops every forwarder, tells
each subscribed window on `<stream>:error`, and keeps the counts. Once a
backend is ready again, including after a crash restart, each stream that
still has subscribers starts afresh. If the backend does not return, the
streams stay stopped with their counts held. The renderer resynchronizes from
its RPC snapshot on every such error.

A ready backend is health-checked every 30 seconds. Three consecutive failed
checks mark it hung: Electron sends SIGTERM (SIGKILL after the force-wait on
Unix; Windows terminates directly), and the exit takes the normal crash
restart path, bounded by `maxRestarts`.

Electron launches `pumas-rpc` with `--port 0`, so the backend binds and
reports its own port; no port is chosen, released and raced for. Each launch
passes a fresh 256-bit `PUMAS_RPC_LAUNCH_NONCE` in the child environment (never
argv). Electron takes the port only from a
`PUMAS_RPC_READY={"version":1,"port":N,"nonce":...}` stdout line that echoes
that nonce, and treats the backend as ready (and, later, healthy) only when
`health_check` also echoes it, so another process on the same port is never
mistaken for its child. A readiness line with another nonce refuses startup.
The child's stdin stays piped and unwritten, and `--exit-on-stdin-eof` makes
the backend drain and exit when Electron dies and the pipe closes.

The RPC server binds loopback only and has no LAN mode; see
[Security](../docs/SECURITY.md) for its Host/Origin admission checks.

## Commands

From the repository root:

```bash
npm run -w electron lint
npm run -w electron validate
npm run -w electron test
npm run -w electron build
npm run -w electron dev
```

The direct development command expects a built renderer and an available
sidecar.

### GUI acceptance runs

`pnpm --dir electron test:gui-acceptance` drives the built desktop entry
(`electron/dist` with a built renderer beside it) with Playwright for Electron
against a real `pumas-rpc`. It needs `pnpm --dir electron build` first and
three inputs, as absolute paths: `PUMAS_GUI_ACCEPTANCE_BACKEND` (the `pumas-rpc` to run),
`PUMAS_GUI_ACCEPTANCE_RENDERER` (a built renderer directory) and
`PUMAS_GUI_ACCEPTANCE_VARIANT` (`default` or `library-only`, its build mode);
`PUMAS_GUI_ACCEPTANCE_EVIDENCE` optionally keeps each scenario's probe
timeline, Electron log and screenshot. A missing input fails the run.

```bash
pnpm --dir electron build
PUMAS_GUI_ACCEPTANCE_BACKEND="$PWD/rust/target/release/pumas-rpc" \
PUMAS_GUI_ACCEPTANCE_RENDERER="$PWD/frontend/dist" PUMAS_GUI_ACCEPTANCE_VARIANT=default \
  xvfb-run -a pnpm --dir electron test:gui-acceptance
```

Every launch gets its own Electron user data, home and XDG directories (on
Windows, `APPDATA` and `LOCALAPPDATA`), its own library registry
(`PUMAS_REGISTRY_DB_PATH`) and a scratch library, so the run never touches
your library, settings, registry or a running Pumas window. On Windows the
backend still finds its Hugging Face token file through the system's known
folder, which ignores `APPDATA`, so a local run there reads (never writes) a
token you saved in Pumas. On Linux, run it under `xvfb-run` (or another X
display of its own); it refuses a Wayland session. Chromium's sandbox stays
on, so Ubuntu 24.04 needs unprivileged user namespaces
(`sysctl kernel.apparmor_restrict_unprivileged_userns=0`), as CI sets.

`gui-acceptance/main-probe.cjs` is loaded into main with Node's `-r` (so the
installed package, which refuses `-r`, is out of scope). It records the
window lifecycle and reveal barrier, and stands in at the operating-system
boundary: `shell.openExternal` records the URL instead of opening a browser,
the directory chooser returns a scratch library, `app.relaunch` is recorded
and a fatal dialog is logged instead of blocking. Two scenarios inject a
fault there: a backend that never becomes ready, and main never answering the
renderer's startup-state request (the only way to reach the presentation
watchdog now that it waits out the backend deadline). CI runs the suite in
the candidate desktop jobs on Linux, macOS and Windows, for both renderer
build modes; see [Development](../docs/DEVELOPMENT.md). For the supported end-to-end workflow, use:

```bash
./launcher.sh --build
./launcher.sh --run
```

Packaging requires `frontend/dist` plus a matching `pumas-rpc` staged under
`electron/resources/bin/`. Packages carry the compiled JavaScript only:
`dist/**/*.map` and `dist/**/*.d.ts` are excluded. CI packages with
`CSC_IDENTITY_AUTO_DISCOVERY=false`, so installers are unsigned and the
config declares no signing identity. Do not treat a successful package assembly as proof
that the application runs on that platform. See [Releasing](../RELEASING.md)
and the [open standards follow-ups](../docs/plans/standards-follow-ups-2026-12/issues.md).
