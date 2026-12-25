# ADR 0012: Strata from its official releases, with component declarations

Status: Accepted (2026-12-18, by the owner; proposed 2026-12-15). The live proof is in [#236](https://github.com/MrScripty/Pumas-Library/pull/236).

The first draft of this ADR (2026-12-03) built the looped-adapter fork
`alesha-pro/Strata` (`feat/looped-qwen4exp`) from source. At that time
official Strata could not run loop adapters, and the owner had chosen the
fork for that reason. On 2026-12-15 the owner decided: "We should be using
official strata instead of the fork." Official Strata (`Niko1221/Strata`,
MIT) publishes signed binary packages with every release, so nothing needs
to be built on the user's machine. This version of the ADR installs those
packages. It drops the fork's loop features (`loop_passes`, the adapter slot
role and the catalog's adapter marking) before they were ever released.
Official Strata has merged loop-adapter support since then, first in
v0.2.26 ([Niko1221/Strata#7673](https://github.com/Niko1221/Strata/pull/7673)).
The engine flags keep the fork's names (`--loop-adapter FILE`,
`--loop-passes N`), as
[`docs/LOOPED_ADAPTER.md`](https://github.com/Niko1221/Strata/blob/v0.2.38/docs/LOOPED_ADAPTER.md)
documents. That page still describes the Flash-Next adapter, but the build rule
([`engine/cmake/strata_geometry.cmake`](https://github.com/Niko1221/Strata/blob/v0.2.38/engine/cmake/strata_geometry.cmake),
lines 36-43) compiles the adapter into the Qwen4-35B-A3B engine (`q4_lite`)
only. The Linux CUDA binaries of v0.2.38 bear this out: only `q4_lite` has the
flags. So setup's Loop (`--loop on|off`) is for that model.
Looped Qwen3.8-Flash-Next, which the fork was chosen for, is not in any
official release up to v0.2.38. Whether Pumas offers Loop again is a separate,
additive decision (see Consequences).

Builds on [ADR 0007](0007-model-declarations.md) (models declare how to use
them). It introduces component declarations, the record of which files a
multi-component model's runtime loads; other runtimes that load several files
per model register their own vocabularies in the same record.

Affected boundaries: the `strata` app and its installer
(`pumas-core/src/strata_distribution.rs`,
`pumas-app-manager/src/version_manager/installer/strata.rs`), the version
listing (`network/github.rs`), the `strata` provider and `strata_serve` mode
(`providers/mod.rs`, `runtime_profiles`), the component vocabularies
(`model_library/components.rs`) and the serving adapter
(`pumas-rpc/src/handlers/serving_strata.rs`).

## Context

Strata runs large mixture-of-experts models on one consumer GPU by keeping
the busiest experts in VRAM, the rest in RAM, and reading what does not fit
from the model files on the SSD.

Each release (`v0.2.x`) of `Niko1221/Strata` publishes:

- the desktop app installers (AppImage, dmg, Windows setup). Pumas does not
  use them;
- **Control** (`strata-control-<version>-<platform>.tar.gz|zip`), the headless
  terminal distribution: a private CPython, the `strata` CLI, setup, the
  OpenAI-compatible API server and its tools. Under Pumas it installs and
  downloads nothing: its scan and server run with acquiring forbidden, and
  setup's own fetches (a missing engine, an optional file) fail against an
  offline proxy (below);
- **engine packages**: the Strata engine (`strata-engine`) and one engine per
  Qwen4 model shape (`strata-q4-lite`, `strata-hy4`, ...). Each is built per
  platform, GPU backend (CUDA, HIP, SYCL, Metal), architecture set and
  minimum driver, with a manifest that lists every file's SHA-256 and is
  signed with Ed25519;
- **the update feed** (`strata-feed.json` and its signature;
  `strata-feed-linux-aarch64.json` for Linux ARM64). It names, for each
  platform, the Control package and every engine package with its address,
  size, SHA-256 and requirements. A release uploads only the packages that
  changed; the feed names the others by their address in the earlier release
  that published them.

On the reference machine (RTX 5090 Laptop GPU, compute capability 12.0,
driver 595.84, Linux x86-64), release v0.2.31 offers Control 0.1.80
(96,744,110 bytes) and the CUDA 13 builds of the Strata engine 0.1.73 and the
shape engines q4_lite 0.1.79, hy4 0.1.67, inkling2 0.1.73 and ling32 0.1.73:
2,457,857,288 bytes together.

## Decision

### The runtime is a release's headless packages

- **A version is a GitHub release of `Niko1221/Strata`**, listed as GitHub
  lists it. Nothing is pinned. A release without an update feed for this
  host is listed with that reason.
- **The headless Control package is the runtime**, never the desktop app.
  Control is what Pumas launches (`bin/strata`, `bin\strata.cmd` on
  Windows), and it holds the server,
  setup and the tools.
- **The feed chooses the packages.** It is a release asset, downloaded and
  checked against the SHA-256 GitHub publishes for it. Pumas takes the Control
  package for this host's platform. For each engine component it takes the
  newest package that fits the host, using Strata's own rules: same platform
  and backend, CUDA code for an NVIDIA device of the host (machine code of
  the same major version and an equal or older minor version, or PTX of an
  equal or older generation), the NVIDIA driver at or above the package's
  minimum, and Control at or above the package's minimum. Among equal
  versions, a package with code for every device of the host comes first,
  then the one that needs the newer driver (CUDA 13 beside CUDA 12). When the
  driver does not report its version, the one that needs the older driver
  comes first instead: it is the one most likely to run, and Control's
  install checks it. A component with no
  fitting package is skipped, and the reasons are logged and recorded. A
  release with no fitting engine at all refuses the install with every
  reason.
- **Every engine package that fits is installed**, not only the one a
  particular model needs. Strata picks the engine from the model's geometry
  when the model is prepared (below), so a version serves every model family
  has a setup family for in GGUF files, with no per-model rule in Pumas.
  (Strata's own `.strata` format is not a library artifact format, so a scan
  that chooses a `.strata` build is refused with the reason. A generic split
  set the scan names by its repository has no setup family and is refused
  too.) On the reference machine that
  is 2.46 GB of downloads with v0.2.31, and 3.43 GB with v0.2.38.
- **Every package is checked against two records before it is used.** Each
  must be a release asset of `Niko1221/Strata`. The SHA-256 and size GitHub
  publishes for it must equal the feed's, and the acquisition pipeline
  downloads it, resumably, and checks the bytes against that digest. Both
  records come from the same GitHub releases, over TLS: they prove the bytes
  are the ones published there, not who published them. Then Control installs
  each engine package with `strata components install-file`, which checks the
  manifest's signature against the keys Control ships (Strata's feed key, an
  Ed25519 key that signs `strata-feed.json` and every engine package
  manifest:
  [UPDATES.md](https://github.com/Niko1221/Strata/blob/v0.2.38/tools/packaging/UPDATES.md)), every file's hash and
  the package's fit, and test-starts the engine (`--version`, and the shape
  for a shape engine) before it is kept. Control checks the files again at
  every start.
- **The installed version** is Control, unpacked; `components/`, the engine
  packages as Control lays them out; and `STRATA.json`, which records the
  release, the feed's sequence and SHA-256, and every package chosen and
  skipped. The verified downloads are not kept.
- **Every platform Strata publishes for** (amended 2026-12-22): Linux
  x86-64 and ARM64, Windows x86-64 and macOS on Apple silicon. The feed is
  `strata-feed.json`, or `strata-feed-linux-aarch64.json` on Linux ARM64.
  The Control package is a `tar.gz` on Linux and macOS, started from
  `bin/strata` with Python at `python/bin/python3`, and a `zip` on Windows,
  started from `bin\strata.cmd` with Python at `python\python.exe` (Strata's
  [`terminal/bin/strata`](https://github.com/Niko1221/Strata/blob/v0.2.38/terminal/bin/strata)
  and [`terminal/bin/strata.cmd`](https://github.com/Niko1221/Strata/blob/v0.2.38/terminal/bin/strata.cmd)).
  On Windows, Strata's per-user folders (`APPDATA`, `LOCALAPPDATA`) are
  redirected into Pumas's Strata state as the XDG folders are on Linux, and
  Python runs in UTF-8 mode as Strata's launcher runs it.
  - **The backend comes from the host**: Metal on Apple silicon, CUDA with
    an NVIDIA GPU (the driver's compute capability and version choose the
    build, CUDA 13 or 12), else HIP with an AMD GPU, chosen by the card's
    LLVM target (`gfx1100`) against each package's `archs`. Pumas reads AMD
    targets from the kernel's KFD topology on Linux
    (`platform::amd_gpu`), as Strata's own setup does
    ([AMD_HIP.md](https://github.com/Niko1221/Strata/blob/v0.2.38/docs/AMD_HIP.md)),
    and reads none on Windows yet.
  - **The HIP engines are not offered yet.** Pumas chooses them, but a
    host whose GPU is AMD is refused with the reason: ROCm support is
    deferred, and Pumas's AMD detection has not been checked on an AMD
    card. Strata's Intel (SYCL) engines are not chosen: Pumas does not
    detect Intel GPUs for Strata. A host with no GPU Pumas finds is refused
    at listing time with the reason.
  - **What each platform's qualification rests on.** Linux x86-64 is
    qualified on live runs
    ([evidence](../../launcher-data/plugins/evidence/strata-linux-x86_64.json)).
    Windows, macOS and Linux ARM64 are qualified on Pumas's handling
    verified in CI against a stub. On the Windows and macOS legs that is
    package selection from a feed carrying the release's exact asset
    names, the Control archive unpacked, the engine installs through
    Control's launcher, and the serve process started, health-checked,
    restarted and stopped through a stand-in launcher; a model's
    preparation (scan and setup) is stubbed on macOS only, not on
    Windows. No CI leg is an ARM64 host: Linux ARM64 has only its package
    selection checked, on the other hosts, and shares the Linux code the
    x86-64 runs exercise. None has ever run on real Strata or a GPU on that
    platform
    ([Windows](../../launcher-data/plugins/evidence/strata-windows-x86_64.json),
    [macOS](../../launcher-data/plugins/evidence/strata-macos-aarch64.json),
    [Linux ARM64](../../launcher-data/plugins/evidence/strata-linux-aarch64.json)).
    GitHub's runners have no GPU and are not asked to download Strata's
    packages.
  - The NVIDIA driver belongs to the operating system; a driver older than
    a package needs is named in the refusal with the download page.

### Models declare their files: component declarations

- **A model records which file fills each of its runtime's component slots**
  (`components` in its metadata: `runtime`, an optional `recipe`, and one
  `{slot, model_id?, file}` per filled slot). A slot's file is in the model's
  own package, or in another library model's package (`model_id`), so a shared
  file is stored once. `set_model_components`, `get_model_components` and
  `clear_model_components` record, read and remove it; `get_model_parts`
  says which library files could fill each slot. Known limitation:
  deleting a model whose files another model's declaration names is not
  refused or warned about yet; the declaring model's next launch is refused,
  naming the missing model, until its declaration is set again.
- **The vocabulary is the runtime's.** Each runtime plugin that loads several
  files per model registers its slots (`model_library/components.rs`): each
  slot's id, whether it is required and the launch option that loads it,
  plus whether declarations name a recipe and any further rule of the
  runtime. Pumas holds no per-model rule about which files a model needs.
- **A record is checked when it is set and resolved again at every launch.**
  A stored record reads fields a later version adds; a request that sets one
  is read strictly. An unknown runtime or slot, a slot filled twice, two
  slots that load the same option, a missing required slot, a path with `..`
  or a root, a referenced package that is not a library model, or a file
  missing or resolving outside its package (after symlinks) is refused with
  the reason. A file the library placed on another library volume is a link
  out of the package by design, and resolves to its payload there when that
  volume is registered and online and the file stays in its own payload
  folder; otherwise the refusal names the volume.
- **Strata's slots are the files its setup takes by role**: `shard1`
  (required), `shard2` and `mmproj` (the vision projector). They have no
  launch option of their own: Strata takes them as `--gguf-file ROLE=PATH`.
  A Strata model needs no declaration when its package holds its shards. The
  vision projector is used only when declared: one the scan finds in the
  package is not passed on (`--vision no`); a declaration also names files
  kept elsewhere, such as a vision projector another library model holds. The draft layer (MTP) has no slot:
  setup never reads it from a file of its own; it builds it, and Pumas
  turns it off (below). Setup takes files by
  role only for Qwen4's split GGUF builds. Every other build names its model
  files `model` in the scan, and setup finds them in their folder by name.
  Pumas records as their first shard the build file whose header says it is
  shard 1 (the scan's `use.files` keeps one file per role, so it names only
  one of them). Such a build may declare its first shard and its own vision
  projector in its folder (which turns its pictures on); any other declared
  slot is refused, because setup would not use it. When the scanned folder
  has no build Strata can start, a build whose only missing required files
  have declared roles is taken (a shared second shard kept in another
  package), with the declared files in their place. A model that declares
  slots for another runtime is served by Strata from its package, as if it
  declared none. A build Strata has no pin for (a fine-tune) is installed
  as a custom build of the model, named by its first shard (`--gguf-dir
  <first shard> --custom-label <model id>`), as Strata's own runner
  installs it.

### Serving

- **Three steps, all run by the installed Control**, as owned child
  processes. None of them downloads anything: Pumas owns every download.
  The scan and the server run with acquiring forbidden
  (`STRATA_NO_ACQUIRE`). Setup cannot: Strata counts its own bundled
  preparation tools as install steps, which that switch refuses. So setup
  runs with its proxy set to a host that never resolves (an RFC 6761
  `.invalid` name). Strata reaches the network only through Python's urllib,
  which honors the proxy, so every fetch fails at once and setup carries on
  as offline, as it does for its offline users.
  1. `strata scan <file or folder> --output json --no-pictures --no-draft`
     identifies the model by content:
     its family, its build and the file of each role. It is given the
     declared `shard1`, else the library's primary file of the model when
     that is a GGUF file, else the model's package. Given one file, Pumas
     serves the build Strata can start that holds it, whatever build the
     scan's `use` names (its first): Strata keeps only the pinned builds of
     that file, but makes a custom build of every unpinned model file in the
     folder, planned from the first, so for a custom build Pumas names the
     picked file's own split set by its first shard, as setup itself takes a
     picked file. (That custom build's `--family` and `--model` are what
     Strata planned from the folder's first model file, the same for every
     quantization of one fine-tune; unrelated unpinned files belong in
     packages of their own.) A folder holding several builds therefore
     serves the one the library names; a file no build holds is refused
     with the reason.
     Nothing Strata can start is refused with what the scan reported.
  2. Control's setup, `python/bin/python3 setup.py --setup --family F
     --model M --gguf-dir D --gguf-file ROLE=PATH ... [--gpu N | --gpus N,M]
     [--context N] --data-dir <folder> --yes --no-start --output jsonl`,
     prepares the files
     the engine reads (for a Qwen4 GGUF build, a model view and an expert
     table) and writes a run configuration. Pumas runs it as Strata's own app
     runner does, and as `strata install` hands over to it: with Control's
     private Python, in the version's folder, in Control mode
     (`STRATA_CONTROL_INSTALL=1`, `STRATA_NEED_ENGINE=1`), with its install
     folder (`STRATA_INSTALL_DIR`) inside the model's prepared folder. So the
     run configuration, setup's logs and the prepared files stay in the
     model's folder. Setup keeps one thing in the version's folder: finish
     marks of the model files it checked (`marks/`), which it never writes
     beside a user's own files.
     They go with the version. (`strata install` cannot be given that
     folder: it reads the same variable as where to find setup.py.) Only the
     roles setup reads by name (Strata's slots) are passed as `--gguf-file`.
     Pumas keeps its own copy of the run configuration, which the
     server may rewrite. Setup's output is read a line at a time, however
     long it grows. A refusal quotes the last line of
     the preparation's log. A declared `shard1` must be the file the scan
     chose, because setup prepares the build the scan names. Declared slots replace
     the scan's file for their role. The vision projector is off unless the
     model declares one (`--vision no` without an `mmproj` file). Setup's
     Qwen4 GGUF path still looks for one whatever `--vision` says; given
     the model's own folder (`--gguf-dir`), it reports a missing file as an
     error and carries on without pictures instead of downloading it, which
     Pumas reads as recovered because setup's later events follow. The draft layer (MTP, which
     speeds up decoding) is off (`--mtp off`): setup builds it from tensors
     it fetches from Hugging Face for most builds, and with `--mtp auto` it
     tried that fetch on the reference machine even with the model's files
     present. (A build whose draft layer is inside its first shard needs no
     fetch; offering it is an owner decision.) Setup refuses, with its reason, a model whose
     engine is not installed. Pumas never changes the model's files; setup
     writes its prepared files into the model's prepared folder, except that
     it reuses in place a model view an earlier Strata install already wrote
     beside the files.
  3. `strata serve --config <run config> --ready-file <file> --offline
     --host 127.0.0.1 --port P` runs the API server and engine in the
     foreground as the profile's managed process.
- **One GPU, told to setup.** The GPU is the profile's own device when the
  profile pins one (a serve request's placement must match its profile's,
  as for every managed provider), as nvidia-smi
  numbers it (PCI bus order, as Pumas's GPU readings are). Setup is told it
  with `--gpu N` (`--gpus N,M` for several), as Strata's own runner tells
  it: setup counts the cards with nvidia-smi, which ignores
  `CUDA_VISIBLE_DEVICES`, and otherwise plans for the card with the most
  memory. The server runs its engine on the card the run configuration
  names, so Pumas refuses a plan that names another card than the one asked
  for. A device Strata cannot name by number (a UUID) is refused with the
  reason. Pumas adds no visibility variable to the scan and setup (they
  inherit Pumas's own environment, as under Strata's runner). The server's
  own environment names the card too, for Pumas's memory check of the
  launch.
- **Strata's state is Pumas's, and each model's is its own.** Strata runs as
  an embedded host, as its desktop app does, under
  `launcher-data/cache/strata/`. Each model is prepared in its own folder
  there for each GPU (a profile that pins no device has a folder of its
  own, apart from one pinned to the same card, since setup then picks the
  card), because Strata names prepared files after the build
  (two models of one build would otherwise share them) and setup plans for
  one card. Strata's settings file, profiles and XDG folders for that model
  are in the same folder: setup remembers the folders it prepared in its
  settings and looks for a build's prepared files in each, so shared
  settings would let one model's preparation take another model's files.
  The folder also keeps the scan's and setup's output and their log, the run
  configuration, and a record of the package it serves, the GPU, the model
  files it was derived from, the plan (version and context) and the files
  setup prepared.
- **Reuse.** A launch whose model files (each GGUF or `.strata` file the
  scan lists: those in the scanned folder, or, when it has none of its own,
  those in the folders below it, where the scan then looks; and each
  declared shard, by
  path, size and a digest of its first and last MiB, as Strata identifies a
  source file; not by modification time, so a copy is the same file; the
  library's own metadata and a declared vision projector do not count),
  plan and setup arguments are unchanged reuses the preparation while every
  prepared file is still there at its size, without the scan and setup
  re-reading the whole model. The setup arguments are worked out again from
  the saved scan, so a declaration that changes them (another vision
  projector) runs setup again in place, as a changed plan does; setup keeps
  what it can. Changed model files empty the folder, but only after the scan
  has chosen a build Strata can start: a model whose files are away (a
  library drive that is not there) is refused with its prepared files kept.
  Setup checks some prepared files against the model file they came from
  (Qwen4's model view, by the same identity), but it judges an expert pack
  finished by its marker files, so it would keep a pack of the old files.
  So a prepared file that is missing or has another size empties the folder
  too: setup would keep a damaged pack. A folder that cannot be removed while
  others of gone models are pruned is logged and the others are still
  removed. The plan's version is the version's folder and its install
  record, so reinstalling one tag with other engine packages prepares
  again. A folder whose model is gone from the library is removed at the
  next Strata serve; while the library's database is not there (an
  unmounted drive), nothing is removed. A folder of a model in another
  library (one the library was moved from) is removed once that library's
  database is at its place and the model is gone from it, or once its old
  place is gone and this same library (by the id in its
  `.pumas-library-id.json`) holds the same model id at another place (the
  folder records both ids), and kept while that library is not there. A
  model of the same id in another library is never taken for a move. Only
  a folder to remove is locked, and checked again under its lock, so
  pruning never refuses a serve of a model that is there. Two profiles serving one model on one GPU share its
  folder: when the model's files, the version or the context asked for
  change, the next launch prepares again there, under the files the other
  server reads, which then needs a restart as it would with Strata's own
  start script.
- **Preparation runs without the runtime's lease.** Starting a process
  holds the version's lifecycle lease, so that a version cannot be removed
  under it. Preparation can take minutes, so a serve prepares the model
  first, without the lease. Under the lease it only puts a record of the
  preparation in the version's folder: a PID file of Pumas's own process,
  which the version manager counts as a process running from that version,
  so it refuses to remove the version, with the reason, until the
  preparation and every Strata step of it have ended. The launch under the
  lease checks the version again and only reuses the preparation: one that
  is missing or out of date (a version changed meanwhile) is refused with
  the reason, never prepared under the lease. A serve keeps the model's
  lock from its preparation until its launch and load have returned, so no
  other serve prepares the folder again in between, and its launch reads
  the folder under that hold without waiting; a launch that finds the lock
  held by anything else is refused with the reason, never left waiting
  under the lease. Only the serve's own launch reads the folder under its
  hold (the launch runs in the hold's scope); any other launch of that
  folder finds the lock held and is refused. A Strata model is therefore
  prepared only by a serve. A generic profile launch with a model id may
  start a server on a finished preparation that no serve holds, but it is
  not registered as served and keeps no hold on the folder, so the serve
  path is the supported one. A profile that
  still runs a process is refused before preparing. One lock per model
  folder keeps two serves of one model on one GPU from preparing it at
  once: a serve that finds it held (another serve preparing or loading the
  model) is refused with the reason rather than left waiting through that
  load. The lock is held until a cancelled step's process has stopped. Saved tuning from
  another Strata install is not read: Strata keeps its presets beside its
  profiles, in the model's own state (`STRATA_PROFILE_DIR`). The installed
  Control runs, never a newer one it would hand over to
  (`STRATA_NO_HANDOVER=1`). Keep-awake is
  off (`prevent_sleep: false` in the run configuration). The server's
  "telemetry" is a local `/metrics` sampler and sends nothing.
- **Memory follows Strata's own plan.** The run configuration is setup's. A
  context the request names goes to setup (`--context`), which plans memory
  for it, fits it to the build's maximum and writes it in the engine's own
  spelling, as Strata's runner does. Pumas changes only the engine log and
  keep-awake, and adds the library's model id to the configuration's
  `aliases`. The configuration's `model_name` stays setup's: Strata's
  server reads it to tell which build it runs (whether it keeps pictures,
  its drafting), and answers requests for an alias as for that name. The served model reports the engine's
  context.
- **Readiness** is the owned process listening, `/health` reporting a
  loaded model, and `/props?model=<model id>` answering (Strata refuses a
  name that is neither the model's nor an alias). Loading streams the model from disk, so readiness is waited
  for while the owned process runs, with no fixed deadline. A process that
  stops ends the wait with the last line of the engine's (or else the
  server's) log and where the logs are. Each launch first clears the previous
  run's engine log and ready file, so the reason is this launch's.

## Alternatives considered

- **Keep the fork as a source build.** The owner chose official Strata.
  Official Strata also has binaries, signed packages and loop-adapter
  support now, so a build on the user's machine has no remaining reason.
- **Let Strata download its own engines** (`strata update`). Strata's updater
  verifies the same signatures, but its downloads would bypass Pumas's
  acquisition: no shared resume, progress, custody or cancellation. Pumas
  downloads, and Control installs and verifies what Pumas downloaded.
- **Install only the engine a model needs**, when it is first served. Serving
  would then download, which no runtime does in Pumas. A version would also
  be incomplete in ways the version list cannot show. The cost of installing
  every fitting engine is disk: on the reference machine, 1.6 GB beyond Control
  and the q4_lite engine with v0.2.31, and 2.75 GB with v0.2.38.
- **Check the feed's signature in Pumas.** Control's `install-file` checks
  each engine package's signed manifest, but with keys that Control itself
  ships, and Control comes from the feed. So the trust root is the
  `Niko1221/Strata` releases on GitHub: whoever can replace release assets
  there can replace Control and its keys together. Checking the feed's
  Ed25519 signature would need Strata's signing key in Pumas, a pinned key
  that a key rotation upstream would break. That is the owner's decision
  and is not taken here.
- **The desktop app.** It is a GUI, and its own updater and process ownership
  would compete with Pumas's.

## Consequences

- An install downloads Control and every fitting engine package (on the
  reference machine, 2.46 GB with v0.2.31 and 3.43 GB with v0.2.38) and
  builds nothing.
- The first serve of a model prepares Strata's files for it; for a Qwen4
  GGUF build that is a model view about the size of the first shard (23 GB
  for a 35B-A3B UD-Q4_K_M).
- Strata decides which models it can run. A model Strata does not recognize
  is refused with its scan's reason, not guessed at by Pumas.
- Loop adapters are not offered. Official Strata supports them through
  setup's `--loop on`. Per Control's `terminal/strata_control/qwen4_family.py`
  and `terminal/setup.py` at v0.2.38, setup takes the Loop file only under its
  own name (`Qwen4-35B-A3B-Loop.safetensors`, 147 MB, size checked against
  setup's table), from beside the model or Strata's data folder; otherwise it
  downloads the file itself. Loop counts only for the Qwen4-35B-A3B builds in
  setup's build table (its `.strata` tiers and the GGUF quants it lists, which
  include UD-Q4_K_M), not for a build setup installs as custom. On the GGUF
  builds it turns the draft layer off, and it serves one request at a time.
  The live run's model was recognized as UD-Q4_K_M, and setup offered Loop
  for it (off). Offering it
  again needs two decisions: where the file comes from (a library component
  slot, linked under Strata's name) and how a serve asks for it. It would be
  an additive option.
