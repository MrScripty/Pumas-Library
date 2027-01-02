# Security

## Reporting a Vulnerability

Do not open a public issue for a suspected vulnerability. Report it through
the repository's [private vulnerability reporting](https://github.com/MrScripty/Pumas-Library/security/advisories/new)
form, or contact the maintainer privately.
Include affected versions, reproduction steps, impact, and any known mitigation.

Only the latest development/release line receives security fixes unless a
maintainer explicitly announces otherwise.

## Current Trust Boundaries

- The Electron renderer is sandboxed and isolated from Node. Privileged actions
  cross the preload/main IPC boundary.
- Electron validates RPC method names and some request shapes before forwarding
  to the Rust sidecar. Coverage is incomplete; renderer TypeScript types are not
  a security boundary.
- `pumas-rpc` refuses to bind any non-loopback address and limits body size
  and concurrent requests. It also bounds open connections: each connection
  must send its request head within 30 seconds (which also bounds idle
  keep-alive), and beyond 256 open connections a new one receives a reasoned
  `503` (`connection_capacity`) and is closed. The `/v1/*` gateway bounds
  its own in-flight requests apart from the desktop's, with separate bounds
  for inference and for artifact transfers so neither can starve the other;
  beyond its bound a request receives `503` (`gateway_capacity`) with
  `Retry-After`. Idle
  connections count against the shared connection bound until their header
  timeout. Every pre-handler refusal
  (fence, shutdown, retention, route and method) carries
  `{"error":{"code","message"}}`.
- The desktop launches `pumas-rpc` on `--port 0` with a fresh launch nonce in
  the child environment and accepts readiness only from a
  `PUMAS_RPC_READY` line and `health_check` that echo it, so another process
  on the port is never taken for its backend; `--exit-on-stdin-eof` stops the
  backend when the desktop dies.
- The main server of `pumas-rpc` has no LAN mode. Its receiving HTTP boundary rejects
  non-loopback Host values, non-loopback or malformed Origin values, duplicate
  authority/origin headers, and originless cross-site browser requests before
  dispatch. CORS controls response visibility and is not authorization.
- Direct local clients without browser headers remain supported. These checks
  do not authenticate hostile native processes with the same local privileges.
- Containers and other computers can use models only through a listener of its
  own, off by default; see [Network access](#network-access).
- The Torch sidecar is loopback-only by default. Non-loopback use requires both
  `PUMAS_TORCH_ALLOW_LAN=1` and `PUMAS_TORCH_API_TOKEN`; all routes except
  `/health` then require the token. A Pumas-managed launch always sets a random
  token, generated once per backend process and passed only through the
  environment, so every managed sidecar refuses requests without it. Pumas
  sends the token only to an endpoint where a Torch sidecar it launched is
  currently running; any other Torch server, including a caller-named
  `connection_url`, gets requests without it. The
  launch also confines model loads to the library root and the directories of
  known external-reference models (`PUMAS_TORCH_MODEL_ROOTS`), and passes the
  backend's pid so the sidecar exits when the backend is gone. See the
  [Torch provider protocol](contracts/torch-provider-protocol.md). Speech
  models (recognition and synthesis) load with the same trust as the other
  Torch models: from local
  files inside those roots, with Transformers' native implementation and no
  repository code (`trust_remote_code=False`). There is no separate audio
  sandbox.
- A library drive Pumas finds is untrusted until a person adds it. Pumas only
  reads it: it follows no symbolic links and no path out of the drive, limits
  sizes and time, and opens its database as immutable, or from a private copy if
  a journal was left. Before a drive is added or opened by itself, Pumas looks
  through all of it, and refuses it when its library holds a link, another mount
  or a model name that is no plain path. A database with a table, view, trigger or index Pumas does
  not make is refused before any of its data is read, and no SQL kept in the
  file runs. See
  [ADR 0019](adr/0019-self-contained-library-volumes.md).
- A model card is untrusted text. The renderer parses it as Markdown with raw
  HTML, keeps only a listed set of elements and attributes
  (`frontend/src/components/markdown/schema.ts`) and builds page elements from
  the result; no HTML string is inserted. Scripts, styles, event attributes,
  forms, frames, inline SVG and `javascript:` or `data:` links are removed. An
  SVG is shown only by `<img>`, where it cannot run script. Images, video and
  audio come only from the model's own folder, through a read-only route that
  serves nothing but files the card refers to, never follows links, decides a
  file's type from its bytes and sends it with a sandboxing CSP and `nosniff`.
  The page's CSP admits no remote image or media, so viewing a card contacts no
  server. Parsing runs in a worker that is stopped after ten seconds, and a text
  that would expand far past its own size (link definitions, table grids) is
  shown as written. The page lays out and paints what is left on its own
  thread, so an SVG is shown, and served, only when `model_library/card_svg.rs`
  accepts it: a list of allowed elements (shapes, text, gradients, clips, masks,
  embedded pictures, blurs and shadows, and `<use>` of a single shape), and a
  limit on fonts and on how often parts apply to others. Patterns, markers, dashes,
  animation, and style sheets with references or with selectors that combine
  elements are not on the list. Any other SVG gets a placeholder that says why.
  What an image may draw grows with its size, so a card with many or very large
  images is still slow to show.
- Fetching a card's media lets the card name an address Pumas contacts
  (`network/public_fetch.rs`). Only `http` and `https` addresses on the public
  internet are contacted: names are resolved by Pumas, every non-public result
  is dropped, the connection goes to the addresses that were checked, and each
  redirect is checked again. No proxy is used, because a proxy would resolve
  the name itself. No cookies, referrer or credentials from the address are
  sent; the Hugging Face token goes only to Hugging Face, and only for files of
  the model's own repository. A file is stored only when its first bytes are a
  known image, video or audio type, under a name Pumas makes, in
  `.pumas-card/` of the model's folder, within the per-model limits. The
  manifest there is read as untrusted input. Files that are refused count
  against limits of their own, so a card cannot keep Pumas downloading. A
  public address that belongs to this computer or its network, which IPv6
  allows, cannot be told from any other; what it answers never reaches the
  card's author.
- Model paths, import roots, URLs, archives, and generated runtime commands are
  privileged inputs and must be validated at their receiving boundary.

## Sensitive Data

### Secret storage

Pumas persists secrets only in the OS keychain (Keychain on macOS, Credential
Manager on Windows, a Secret Service such as GNOME Keyring or KWallet on
Linux), through one store in `pumas_library::secret_store`
([ADR 0016](adr/0016-one-secret-store.md)). It holds the Hugging Face token
(`pumas-library.huggingface-token`), a saved GitHub API token
(`pumas-library.github-token`), S3 source credentials
(`pumas-library.s3-source`), connector enrolment tokens
(`pumas-library.connector-token`), endpoint keys (`pumas-library.endpoint-key`)
and one API key per remote provider (`pumas-library.provider-credential`). No
secret is written to a file in plain text.
Without a keychain, saving is refused with the reason and the alternatives
(`HF_TOKEN` or the Hugging Face CLI login, `PUMAS_GITHUB_TOKEN`, AWS profiles
or one-off S3 credentials); there is no plain-text fallback.

Earlier versions wrote the Hugging Face token to `~/.config/pumas/hf_token`
(0600). At startup Pumas moves that token into the keychain, reads it back and
only then deletes the file. Saved tokens are read in the background after the
backend is up, so a keychain unlock prompt never holds up startup; until then
the file, `HF_TOKEN` or the CLI login is used. Resolution, saving and signing
out are serialized across Pumas processes by an advisory lock on an empty
file, `.hf_token.lock`, in the config directory. When the keychain is unavailable the file is left
in place and still used, and `get_hf_auth_status` reports it with the reason
(`legacy_token_file`). Pumas never writes that file again.

Per-process secrets are not persisted in the store: the Torch sidecar and
ONNX host tokens live in memory and in the child's environment for one
backend generation, and local-client connection tokens are kept in the
registry database row of the running instance (owner-only, 0600, removed on
clean exit). A GitHub token, saved or from `PUMAS_GITHUB_TOKEN`, is sent only
to `https://api.github.com`; a Hugging Face token only to Hugging Face hosts.

Test builds never use the developer's keychain or token files: in a build
with `cfg(test)` or the `isolated-secrets` feature (implied by `test-support`
and enabled for `pumas-core`'s own integration tests) the default store
reports no keychain and the Hugging Face client reads no token file or
variable; tests supply an in-memory store.

### Access policy

Who may use which model is decided in one place, `pumas_library::access`
([ADR 0018](adr/0018-remote-providers-access-policy.md), section 6). Grants
and the records of endpoint keys (id, label, user, dates) are in
`launcher-data/metadata/access_policy.json`. A key's value, or a digest of
it, is never in that file: the value is in the OS keychain and in the one
answer that makes or rotates it. A policy file that cannot be read is left as
it is and allows only the owner's use of local models. If the owner required an
endpoint key, or the file no longer says whether they did, a request without
one is then refused too.

`/v1` and model operations take a request without a key as the owner's, unless
the owner requires one (off by default). A key that is unknown, rotated or
revoked is refused with 401. The desktop's routes (`/rpc`, `/events/*`) refuse
endpoint keys, and stay limited to loopback callers without a browser origin.

### Network access

The owner can open the model endpoint to containers and other computers
([ADR 0020](adr/0020-network-model-endpoint.md)). It is a separate
listener with a router of its own (`pumas-rpc/src/network_listener/`), so
`/rpc`, `/events/*` and any route nobody decided to expose do not exist on it.

- Every request needs an endpoint key; no request there is the owner's. Wrong
  keys are answered more and more slowly, for the source that sends them only.
- Before a key is accepted, connections (in total and per source), the TLS
  handshake, the request head and all waiting times are bounded, and no body
  is read. A few sources cannot keep the others out.
- A key has its share of connections, requests and memory for bodies, and a
  client that does not read its answer is disconnected.
- Traffic that can leave the computer uses TLS. The private key of the
  certificate is in the OS keychain (`pumas-library.network-certificate-key`),
  or in the file the person names on the command line, which Pumas reads and
  does not copy. Plain HTTP is only for loopback, or for a bridge that the Linux
  kernel shows to have nothing but `veth` ports that lead to other network
  namespaces. What an administrator connects inside such a namespace is not
  visible to Pumas.
- A request with an `Origin` header, or a `Host` that is not one of the
  listener's names, is refused.
- A request body may hold only the fields listed for its route
  (`request_rules.rs`). Media must be in the request; a URL or a path is
  refused, so a caller cannot make Pumas or a runtime open one.
- Revoking or replacing a key, or turning access off, closes its connections.
- The settings are in `launcher-data/metadata/network_endpoint.json`, which holds
  no secret. Pumas never changes a firewall or a router.

### Loading models for requests

Loading a model on demand is off until the owner turns it on
([ADR 0021](adr/0021-request-scheduler.md)). An endpoint key may cause loads only
if the owner allows it for that key, and only of models the key may use. For any
other model it gets the same answer as for one that does not exist. The number of
waiting requests is limited, in total and per caller, and those from the network
to half of the network listener's places. A key that is revoked, or loses the
model or the owner's leave while its request waits, has nothing loaded. Requests
through a shared connector never load or unload a model. The status shows a
caller its own requests only, but it does say that a model it may use is in use.

A load can unload a model that Pumas loaded for someone else, but never one that is
in use. A key can keep a model loaded for the time the owner allows, by default
15 minutes at a time, and only when it may cause loads.

### Usage records

`launcher-data/usage/ledger.db` has one record for each request that runs a
model ([ADR 0018](adr/0018-remote-providers-access-policy.md), section 7): the
principal, model, operation, times, outcome, a refusal's code, the usage the
response reported, and the app and group labels the caller sent. It holds no
prompt, file or answer text, no error message and no key. Records stay on this
machine, are kept until the owner sets a retention or clears them, and are not
sent anywhere.

### Redaction

Hugging Face tokens and other secrets must never appear in logs, errors, URLs,
or diagnostics. `pumas-rpc` does not log request parameter values, including in
debug mode. Request diagnostics use an allowlisted method label, a numeric
request ID when present, and a stable outcome class/code.

JSON-RPC, typed HTTP and RPC-owned event errors pass through the Rust
producer's public error projection (`pumas-rpc/src/public_text.rs`). Callers
branch on its stable code and class. Its message carries the failure reason so
the local user and consuming applications can act on it (owner decision,
2026-11-02). Messages are bounded to 1,024 characters and single-line;
control characters become spaces before redaction, so a credential split by a
newline or tab is still found. Credential-shaped words, `Bearer` and `Basic`
values, secret `key=value` pairs, labelled values (`token: X`,
`Authorization: X`), JSON pairs (`"token":"X"`), URL user info and URL query
strings (which can hold signatures) are redacted; and the home directory is
shown as `~`. Messages may include other local paths and query-free URLs, which
the main server restricts to loopback clients of the same user. Endpoint-key
holders on the network listener may see them too.
Raw subprocess output is not forwarded. New transports must reuse the same
projection rather than serializing errors directly.

## Runtime Install Integrity

llama.cpp releases are installed only from bytes that match the
publisher's SHA-256 digest, which Pumas reads from a fresh GitHub release API
response. A release asset without a digest is refused, as is a download or a
cached archive that does not hash to it; a cached archive is re-hashed before
every reuse. Downloads are HTTPS-only. Archives are extracted into a private
stage under cumulative byte and entry limits that scale with the archive's
size, without setuid, setgid or sticky bits, and the stage is checked for
escaping links and special files before the launch binary is accepted. That
binary must be a regular file, not a link.

Managed Torch installs are trust-on-first-use, enforced and recorded per
install. The resolver first resolves once (a pip dry run against the official
PyTorch index for the selected build and PyPI), pinning the Torch wheel by the
URL and SHA-256 the official index publishes, and writes a hash lock,
`requirements.txt`, with one `name @ url --hash=sha256:...` line per wheel.
Pumas checks that lock (trusted wheel origins, one Torch wheel of the selected
release and build, required packages, and agreement with `resolution.json` and
pip's report) before anything is installed. pip then installs exactly the lock
with `--require-hashes --no-deps --no-index --only-binary=:all:`, the install
report must name exactly the locked wheels, every staged file must match its
wheel's RECORD digest, and Pumas re-hashes every staged file against
`installed-files.json` before any staged code runs. What is trusted on first
use is the set of versions current when the install was made; their bytes are
then bound to the lock. A user who picks a verified combination can opt into
its recorded versions as resolution constraints.

Provider clients that may reach a remote runtime profile keep the user's
`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` for remote hosts but never proxy a
loopback host (`127.0.0.0/8`, `::1`, `localhost`), so local prompts and models
do not leave the machine; clients that only ever talk to loopback (the Torch
sidecar, the llama.cpp router observer, plugin health probes) use no proxy at
all, and provider clients follow no redirects. External runtime profiles may
name a provider on another host over `http` or `https`; that is supported, and
a plain-`http` remote profile is logged as a warning (without its URL) because
prompts, images and outputs then cross the network unencrypted.

## Owned Runtime Processes

Runtime children Pumas starts (such as Torch and llama.cpp, from the legacy
launcher and the runtime-profile owner) start from an empty environment plus an
allowlist (`platform::child_environment`): process basics, locale, temporary
and XDG directories, GPU selection and driver discovery, and the proxy/TLS
transport set. Loader and interpreter injection
(`LD_PRELOAD`, `LD_AUDIT`, `DYLD_*`, `PYTHONPATH`, `PYTHONHOME`, other
`PYTHON*`), credentials such as `HF_TOKEN`, and the inherited
`LD_LIBRARY_PATH` are no longer passed; a launch that needs a library path sets
it explicitly. The backend removes `PUMAS_RPC_LAUNCH_NONCE` from its own
environment before any child starts.

Every launch writes its PID file plus a `<pid file>.identity` record (boot id,
start time and executable on Linux; seconds-resolution start time and
executable on macOS and Windows, a documented weaker check). Pumas signals or
reports a process as running only while its record matches the live process,
and re-checks before every signal. A bare PID file (no identity, for example
from an older Pumas), a reused PID or a record from before the current boot is
never signalled: the stop reports it as skipped with a reason
(`stop_torch` returns the skips) and discards the stale file.

## Dependency and Release Evidence

Authoritative dependency inputs are the checked-in Cargo and pnpm lockfiles plus
the Python requirements under `torch-server/`. Managed Torch runtimes are
optional add-ons: each install resolves current package versions when it is
created, and Pumas ships no lock for them, so their advisories belong to the
installed versions rather than to a Pumas release. The pip-audit input for an
installation is its venv's `site-packages` (`pip-audit --path <site-packages>`),
whose distributions are exactly those in its hash lock, `requirements.txt`; its
`resolution.json`, `pip-resolution.json`, `pip-install.json` and
`installed-files.json` record what was resolved and staged.
`torch-server/runtime/verified-runtimes.json` records verified combinations as
evidence: a runtime is verified when every package a record lists is installed
at exactly the recorded version (a recorded package that is absent fails the
match), which is a version comparison, not a hash or provenance claim. It installs nothing unless the user
opts into a record's versions. Every install resolves the general text, image
and audio packages at current versions; model families state only
compatibility floors (Cohere ASR needs Transformers 5.4 or newer), and a floor
that the selected Torch or a chosen record excludes is skipped, with the
install probe reporting that family unavailable and why.
`torch-server/requirements.txt` is an unpinned direct-development input, not a
shipped dependency set. Its lower bounds sit past the known advisories, because
scanners such as Scorecard read each bound as the installed version.

### Dependency scans

The `dependency-audit` job in `.github/workflows/build.yml` runs
`scripts/release/dependency-audit.mjs` on every pull request, push to `main` or a `dev/` branch,
version tag and manual dispatch. It produces the `current-vulnerability-results`
review that [the artifact plan](../scripts/release/artifact-plan.json) requires
for a release. The scanners are pinned: `cargo-deny` by release archive SHA-256,
`pip-audit` by the hash lock `scripts/dev/pip-audit-python.lock`, and `pnpm` by
the root `packageManager`.

| Scan | Input | Gates? |
| --- | --- | --- |
| `cargo-deny` advisories and licenses | `rust/Cargo.lock`: all features, the three release targets, policy in `rust/deny.toml` | Yes |
| `pnpm audit --prod` | `pnpm-lock.yaml`: production dependencies | Yes |
| `pnpm audit` | `pnpm-lock.yaml`: all dependencies | Only for Electron, which is a devDependency but ships in every desktop package; other findings are build-only and recorded |
| `pip-audit` | `torch-server/requirements-dev.lock` | No: development and CI tooling, not shipped |
| `pip-audit` | package versions in `torch-server/runtime/verified-runtimes.json` | No: install shortcuts that resolve current versions, so they are evidence, not pins |

The scan fails when a gating scan has a finding that is not accepted, when a
gating scan cannot audit one of its packages, or when any scanner fails to run.
On pull requests and branch pushes that failure is advisory: the scan step
may fail without failing the job, and the run shows a warning that points to the
results artifact. On version tags and `build_candidates`
dispatches it blocks: `release-candidate` needs the job, and it refuses a
review that did not pass or that scanned a different commit. The results
artifact holds each tool's raw report and a `summary.json` that names the
scanned commit, tool versions, each scan's outcome and every finding.

pnpm reports the `electron/` workspace directory as the npm package `electron`
at the workspace's version. The script drops a finding only when every one of
its paths is a workspace importer at that importer's own version, and lists
each dropped finding with that reason in `summary.json`.

To run the scan locally, install `cargo-deny` and the `pip-audit` lock as the
job does, then:

```bash
node scripts/release/dependency-audit.mjs run --output /tmp/pumas-vuln \
  --cargo-deny /path/to/cargo-deny --python /path/to/venv/bin/python
```

Torch's native test suite (`torch-server/tests_native`) is not run in CI. It
covers Flux 2 and Nunchaku, which need a CUDA Torch build plus diffusers and
model checkpoints. The CPU acceptance install in `torch-native-e2e` does not
include those packages, and a CPU-only subset would only skip.
`pip-audit` covers the Python inputs that Pumas pins; managed installs resolve
their own versions, so audit an installation as described above.

### Accepted advisory exceptions

A gating finding is accepted only with a recorded reason. Rust exceptions live
in `rust/deny.toml` (`[advisories] ignore`). npm and PyPI exceptions live in
`scripts/release/dependency-audit-exceptions.json`. List each one here as well.
Re-confirm each with the release's own scan, and drop it once the dependency
changes.

Last reviewed against `b091ac45` (2026-11-05, cargo-deny 0.20.2, pnpm 10.33.0,
pip-audit 2.10.1). `sprintf-js` 1.1.3 and `http-cache-semantics` 4.3.0 are still
in `pnpm-lock.yaml`, but the scan no longer reports their earlier advisories,
so their rows were dropped.

| Dependency | Advisory | Why it is accepted |
| --- | --- | --- |
| `bincode` 1.3.3, `paste` 1.0.15, `basic-toml` 0.1.10 | Unmaintained notices (RUSTSEC-2026-0374 for `basic-toml`) | Pulled in by UniFFI tooling, macro dependencies and UniFFI's `askama` templates respectively; no known vulnerability. `rust/deny.toml` does not fail on unmaintained notices. |

### Dependency currency

Dependabot (`.github/dependabot.yml`) proposes one grouped minor/patch update
per ecosystem each week (Cargo, npm, pip) and monthly action pins. Each major
version arrives as its own PR and is adopted deliberately, with its own
verification. Release attribution is generated from the lockfiles at build
time, so a lockfile update needs no committed notices; the `release-attribution`
CI job fails if an update brings a dependency without license text or with a
license outside `rust/deny.toml`.

An older major version is acceptable while it still receives fixes and the
scan reports nothing against it. A gating finding with no fix on the current
major makes the upgrade release-blocking. Known older majors at the last
review: `axum` 0.7, `rusqlite` 0.32, `sysinfo` 0.32, `notify` 7,
`dirs` 5, `uniffi` 0.28 and `rustler` 0.34. The lock also carries several
`rand` and `windows-sys` majors through transitive dependencies.

## Current Security Work

Open security and boundary findings are tracked in the
[standards follow-ups](plans/standards-follow-ups-2026-12/issues.md).
