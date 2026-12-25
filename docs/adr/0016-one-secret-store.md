# ADR 0016: One secret store, the OS keychain

Status: Accepted (2026-12-14, owner decision). Additive to every existing API.

Affected boundaries:

- `pumas-core`: `secret_store` (new), the Hugging Face client's token
  resolution and migration (`model_library::hf::auth`), S3 source secrets
  (`api::s3_sources`), and the GitHub client's API token
  (`network::github`, `api::github_token`);
- `pumas-rpc`: additive fields `token_store`, `legacy_token_file` and
  `pumas_token_saved` on `get_hf_auth_status`, and the additive methods `set_github_token`,
  `clear_github_token` and `get_github_token_status`;
- the desktop contract, Electron allowlist and the calm GUI token dialogs.

## Context

Pumas kept secrets in two ways. S3 source credentials were in the OS keychain
through the `keyring` crate, behind the `s3` feature. The Hugging Face token
was written in plain text to `~/.config/pumas/hf_token` (mode 0600). A GitHub
API token could only come from `PUMAS_GITHUB_TOKEN`. The owner decided:
"unify the secure layer for pumas and stop writing keys to plain text.
Everything that needs secret storage should be using the same system, like
the OS keyring."

## Decision

**One store.** `pumas_library::secret_store` is the only place Pumas persists
a secret. It is backed by the OS keychain (`keyring`: Secret Service on
Linux, Keychain on macOS, Credential Manager on Windows). Each kind of secret
has its own service name, `pumas-library.<kind>`:

| Kind | Service | Account |
| --- | --- | --- |
| S3 source credentials | `pumas-library.s3-source` (unchanged) | source ID |
| Hugging Face token | `pumas-library.huggingface-token` | `default` |
| GitHub API token | `pumas-library.github-token` | `default` |
| Remote provider credential ([ADR 0018](0018-remote-providers-access-policy.md)) | `pumas-library.provider-credential` | provider's plugin id |
| Connector enrolment token | `pumas-library.connector-token` | `<plugin ID>:<gateway origin>:<box>` |
| Endpoint key (ADR 0018) | `pumas-library.endpoint-key` | key ID |

S3 keeps its existing service name and entry format, so credentials saved by
earlier versions load unchanged. Secret values are held in a `Secret` type
that formats as `<redacted>` and zeroes its memory on drop. That covers the
stored and in-memory token; transient copies made to send it (request
headers handed to the HTTP client, which keeps its own copy, and the S3
entry's JSON) are not wiped. `keyring` is a
normal dependency of `pumas-core`, no longer gated on `s3`.

**No plain-text fallback.** Without a usable keychain, saving is refused with
the reason and the alternatives: `HF_TOKEN` or the Hugging Face CLI login
(`hf auth login`) for Hugging Face, `PUMAS_GITHUB_TOKEN` for GitHub, and an
AWS profile, the default credential chain or one-off credentials for S3. The
wording is the existing S3 refusal ("no OS keychain is available on this host
(on Linux, a Secret Service such as GNOME Keyring or KWallet must be running)
…"). S3 refusals for other keychain errors are no longer worded as a missing
keychain: an error from a keychain that is there (on macOS and Windows any
platform error, on Linux an operation the reachable Secret Service fails) is
"the OS keychain could not complete the request", and a platform the
`keyring` crate does not support is "no OS keychain". Status responses carry `token_store` (`available`, or `unavailable` with
the reason) so the GUI can say why before the user tries.

**Hugging Face token resolution:** the token in the Pumas keychain entry,
then `HF_TOKEN`, then the Hugging Face CLI login (where `huggingface_hub`
keeps it: `HF_TOKEN_PATH`, else `$HF_HOME/token`, else
`$XDG_CACHE_HOME/huggingface/token`, else `~/.cache/huggingface/token`; a
leading `~` is expanded, `$VAR` references are not, and an empty variable
counts as unset). The last two are read only; Pumas never
writes or deletes them. `token_source` gains the value `pumas_keychain`.
`pumas_config` is kept, for compatibility, with a narrower meaning: the token
comes from the plain-text file of an earlier Pumas that could not be
migrated.

**Migration of `~/.config/pumas/hf_token`.** When the Hugging Face client
starts and the file exists:

1. If the keychain already holds the same token, the file is the remainder of
   an interrupted migration: it is deleted.
2. If the keychain holds a different token, that token is used (usually it
   was saved later); the file is left in place and reported.
3. If the keychain holds none, the token is stored, read back and compared.
   Only a verified copy leads to deleting the file. An entry that does not
   match is never deleted (it may be a token another Pumas process saved
   meanwhile); the file is kept, used this session and reported, and the
   next start finds case 2. A copy that cannot be read back is left too; a
   later start that reads it back equal finds case 1. A file that
   disappeared since it was read is not stored again.
4. If the keychain cannot be read or written, the file is left in place and
   still used for this session, and `get_hf_auth_status` reports
   `legacy_token_file` with its path and the reason.

Startup never waits on the keychain, which can show an unlock prompt: the
backend starts with the legacy file, `HF_TOKEN` or the CLI login, and the
saved Hugging Face token (with the migration) and the saved GitHub token are
read in the background, then used. Resolution, saving and signing out are
serialized within the process and, through an advisory lock on an empty
file `.hf_token.lock` in the config directory, with other Pumas processes.
When the keychain refused at startup, the next status request resolves the
saved token again, so a keychain unlocked since is used without a restart.

The order store, verify, delete makes the migration crash-safe: killed before
the delete, the next start finds case 1. It is idempotent and runs at every
start until the file is gone. A failed delete is reported. A file that is a
symbolic link to a live target, or has other hard links, is not unlinked:
the token is moved and the other plain-text names are reported for the user
to delete. A link to the Hugging Face CLI login is not a Pumas copy: it is
removed without copying the login, which is then used (live) as the CLI
login, and the login is left alone. When the CLI login is itself a link to
the file (or the same file), the file is the login's data: it is read as the
CLI login and never copied, deleted or reported for deletion. Before the
file is deleted it is read again, and a token an earlier Pumas (which takes
no lock) saved there meanwhile is kept and reported. On Windows the
hard-link count is not checked, so a legacy file with another hard link is
moved and that other name is not reported. Pumas never writes
the file again: saving a token stores it in the keychain and removes the
file; signing out removes the file and the keychain entry. Signing out is
never reported as done while a saved entry may remain: when the keychain
cannot be reached (on Linux, no Secret Service on this session's bus) the
file is still removed, and the refusal says a token saved there earlier may
be used again, and to restart Pumas and sign out again once the keychain
runs. Only a platform the `keyring` crate reports as having no keychain
backend at all, where nothing can have been saved, counts as signed out. On
Linux a missing Secret Service is reported as unreachable, not as absent (the
connection is made when the store is first used), so there sign-out without
a Secret Service is refused with that reason; this is deliberate, because an
entry saved in a session that had one may still exist.

**GitHub token.** A saved token is used for GitHub API requests while
`PUMAS_GITHUB_TOKEN` is unset; the variable wins, even when its value is
unusable (requests are then anonymous). Like the variable, it is
sent only to the GitHub API origin (`https://api.github.com`), never to
loopback fixtures or other hosts, and never logged. The owning instance loads
it at startup and every GitHub client in the process uses it.

**Ephemeral secrets stay out of the store.** Per-process tokens (the Torch
sidecar and ONNX host tokens, local-client connection tokens) are generated
for one backend generation and are useless after it. They stay in memory, in
a child's environment, or (connection tokens) in the 0600 registry database
row that is removed on clean exit. They do not go into the keychain.

**Tests never touch the developer's keychain or token files.** Test builds
(`cfg(test)`, or the `isolated-secrets` feature, which `test-support` implies
and which `pumas-core`'s own integration tests enable through a dev-dependency
on the crate itself) default to an in-memory store that reports no keychain,
and the Hugging Face client in those builds reads no legacy file, `HF_TOKEN`
or CLI login. Tests that need a working store or files supply an in-memory
store and scratch paths. Guard tests in pumas-core's integration targets
assert this, the
OS keychain backend is not compiled into those builds, and their refusals say
"this is a test build of Pumas". A backend built that way also logs a warning
at startup. Local harnesses that run the product binary (the qualification,
acceptance and consumer scripts, the release smoke test and the GUI acceptance
harness) give it, on Linux, a session bus at an unreachable address, so they
never read the caller's Secret Service or raise its unlock prompt, and on
macOS a scratch home for the config directory; the smoke test, GUI harness
and consumer test (and the anonymous cached-search qualification) also drop
the caller's token variables and point `HF_HOME` and `HF_TOKEN_PATH` at
scratch paths, so the CLI login lookup cannot reach the caller's login. The macOS and
Windows keychains cannot be isolated through the environment, and on Windows
the config directory comes from the known-folder API, so a local Windows run
of a harness uses the caller's real config directory and keychain.
`./launcher.sh --release-smoke` checks startup of the release build as
installed: it uses the caller's config directory, token variables and CLI
login (it cannot reach the keychain, so a legacy file is kept, not moved).
Acceptance harnesses that isolate the config directory still read the
caller's `HF_TOKEN` and CLI login, as they did before. Packaging
smoke tests that only run on CI runners are left as they are. The pumas-rpc test harness sets
`PUMAS_TEST_REQUIRE_ISOLATED_SECRETS` on every backend it starts, and a
product build refuses to start with it.

Earlier versions staged a save in `.hf_token.*.tmp` next to the file; such
plain-text leftovers of a killed save are removed once ten minutes old (a
newer one may be an older Pumas's save in progress).

## Consequences

- No Pumas build writes a secret to disk in plain text.
- On a Linux host without a running Secret Service, a token cannot be saved
  from Pumas; `HF_TOKEN`, the Hugging Face CLI login and
  `PUMAS_GITHUB_TOKEN` keep working, and the GUI says so.
- A legacy token file that cannot be migrated keeps working and stays
  visible in the auth status until it is migrated or removed by signing out.
- Additional secrets use `SecretKind` and the same refusal wording; no new
  storage mechanism is added.
