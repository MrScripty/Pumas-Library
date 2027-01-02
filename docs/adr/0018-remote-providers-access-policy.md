# ADR 0018: Remote model providers, one access policy, and metered cloud usage

Status: Accepted for implementation in v0.10.0 (2026-12-25; proposed
2026-12-18). On 2026-12-25 the owner asked for the cloud work to be built,
with Community Tokens as a provider too
([Owner decisions 2026-12-25](#owner-decisions-2026-12-25)). The owner has not
answered the open questions one by one; the build uses the
[defaults recorded for them](#defaults-used-for-the-open-questions), and the
owner may change any of them. It records the owner's
decisions of 2026-12-18 and the owner's two corrections of the same day
(providers are peers; Anthropic publishes a price list)
([Owner decisions](#owner-decisions-2026-12-18)), and the owner's direction
of 2026-12-22: local Ollama inference is removed in v0.10.0 and Ollama
becomes a cloud provider, Ollama Cloud
([Owner decisions 2026-12-22](#owner-decisions-2026-12-22)). On 2026-12-24
the owner decided that requests may wait instead of being refused, and that
an app may cap its own spending
([Owner decisions 2026-12-24](#owner-decisions-2026-12-24)).
It adds a third plugin kind to the plugin system of
[ADR 0014](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md),
which is itself proposed (its phase 1 manifest registry is merged), and it
generalizes parts of
[ADR 0017](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0017-connector-plugins/docs/adr/0017-connector-plugins.md)
(connector plugins, proposed in
[#320](https://github.com/MrScripty/Pumas-Library/pull/320)), whose connector
kind, listener, supervisor and sharing view are already on `main`.

## Summary

**Decision.** Pumas can describe and call models that run at a cloud
provider, such as OpenAI, Anthropic, Google Gemini, OpenRouter or Ollama
Cloud, through the same discovery and request contracts it uses for local models. Providers
are peers: none is privileged, and none is reached through another by
default. A **remote provider** is a new
plugin kind, `remote_provider`. Every model, local or remote, is reached
under **one access policy** that decides which principal (a plugin, the
gateway endpoint, or a key or user of the endpoint) may use which model.
Every request is **metered** and attributed to the principal that made it,
and **owner-set budgets** refuse a remote request that could take spending
over a limit.

| Concern | Decision | Section |
| --- | --- | --- |
| Invariant | Pumas owns the description and access contract for every model, and claims ownership only of bytes in the Pumas library | 1 |
| Execution location | A property of a serving (`local` or `remote`), not a model category; modalities and capabilities are described the same way for both | 2 |
| Plugin kind | `remote_provider`, beside `inference_backend` and `connector`. It reuses the adapter tiers, the capability projection, the pipeline stages and the ADR 0016 secret store, and has no `release`, installer, `worker` or `placement` sections | 3 |
| API families | One adapter per API family, not per provider: OpenAI-compatible (Tier 1: OpenAI, OpenRouter, Ollama Cloud and other OpenAI-compatible APIs), Anthropic Messages (Tier 3) and Gemini (Tier 3). OpenAI, Anthropic, OpenRouter and Ollama Cloud ship together, and Gemini with them if its adapter fits | 3 |
| Remote catalog | Separate from the library index, refreshed per provider with a recorded `observed_at`, merged into `/v1/models`, `/v1/served-models` and `/v1/capabilities` with `execution_location` and `provider` explicit | 4 |
| Identity | Remote ids carry the provider (`openrouter:anthropic/claude-x`, `anthropic:claude-x`) and are never merged with each other or with library ids | 4 |
| Availability | Remote states are `reachable`, `missing_credential`, `rate_limited` and `provider_error`, never "loaded" | 4 |
| Pricing | From the source the manifest declares: a field of the provider's catalog API (OpenRouter) or the provider's published price list (Anthropic, OpenAI, Gemini, Ollama Cloud), refreshed and stamped with `source` and `observed_at`. Pumas holds no hand-maintained price table; an owner-entered price is only an override or a fallback | 5 |
| Access policy | One policy over principals and models, with a decision API and refusals that carry reasons. It replaces the connector's own model picks and eligibility | 6 |
| Metering and budgets | A usage record per request; owner-set budgets per provider and per principal over a period; reservation against the request's upper bound before the call; an app may add spend caps of its own, which only tighten | 7 |
| Attribution | Every request is tied to the connection that made it; reports break usage down by principal | 8 |
| Privacy | Remote execution is marked in the API and the GUI; nothing is sent beyond the request itself | 9 |
| Boundary | Pumas reports what is reachable and what it can do, and enforces access and spend. Pantograph or the client chooses | 10 |
| Local Ollama | Local Ollama inference is removed in v0.10.0; llama.cpp serves local GGUF models. The Ollama plugin carries over as the Ollama Cloud remote provider, proposed under a new id, `ollama-cloud`. Migration moves Ollama servings to llama.cpp and deletes nothing in the library | 11 |

## Relationships and affected boundaries

- **[ADR 0004](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0004-model-category-as-metadata.md)
  (category is metadata).** Unchanged. A remote model's category is derived
  with the same rule, "output decides the use", from the modalities its
  provider's catalog declares. It has no storage bucket, so nothing about it
  ever moves, and `set_model_category` does not apply to it. "Local" and
  "remote" are not categories (section 2).
- **[ADR 0005](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0005-modality-primitives.md)
  (modality primitives).** Unchanged. A remote model declares input and
  output sets in the same primitives, read from its catalog entry. A
  provider's modality name with no Pumas primitive (OpenRouter's `file`) is
  left out and recorded on the entry, and a part in an undeclared modality is
  refused with `unsupported_modality` as for a local model.
- **[ADR 0007](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0007-model-declarations.md).**
  A provider catalog is a declaration. Pumas holds no per-model code for
  remote models either.
- **[ADR 0013](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0013-library-volumes.md)
  (library volumes).** Unchanged. A remote model occupies no volume. Volume
  moves, the consistency check, duplicate cleanup and deletion never see it,
  because it is not in the library index (section 4).
- **[ADR 0014](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md)
  (plugin system).** Amended additively. The manifest's `kind` gains
  `remote_provider`. Identity, the
  [adapter tiers](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md#4-adapter-tiers)
  (Tier 1 and Tier 3; Tier 2 needs a worker Pumas launches), the
  [shared pipeline stages](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md#5-shared-request-pipeline-stages),
  the [trust model](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md#9-trust-model)
  and `presentation` apply as written. The usage stage gains a cost field
  (section 7). `release`, `variants`, `storage`, `worker`, `models`,
  `placement` and `access` do not apply. The
  [external profiles](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0014-inference-backend-plugin-system.md#3-native-engine-access)
  of ADR 0014 section 3 are a different thing: they serve library models on
  an engine the user runs, and a remote provider serves models whose bytes
  Pumas does not hold. The `ollama` inference backend, one of ADR 0014's
  built-in plugins, is removed in v0.10.0 (section 11).
- **[ADR 0015](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0015-accelerators-and-memory-topology.md)
  (accelerators).** Unchanged. A remote model has no device, memory pool,
  placement or fit estimate. Its entries omit `device`.
- **[ADR 0016](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0016-one-secret-store.md)
  (one secret store).** Two new secret kinds: a provider credential and an
  endpoint key (sections 3 and 6). No plain-text fallback.
- **[ADR 0017](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0017-connector-plugins/docs/adr/0017-connector-plugins.md)
  (connector plugins).** Amended on acceptance. A connector instance becomes
  a principal of the access policy. Its
  [sharing policy](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0017-connector-plugins/docs/adr/0017-connector-plugins.md#3-sharing-policy)'s
  model picks and allowed endpoints become grants of that principal, and the
  `policy.models[{model_id, eligible, reason}]` list added for
  [#347](https://github.com/MrScripty/Pumas-Library/issues/347) becomes a
  projection of the policy's decisions. The
  [connector listener](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0017-connector-plugins/docs/adr/0017-connector-plugins.md#4-the-connector-listener)'s
  per-launch key ([#339](https://github.com/MrScripty/Pumas-Library/pull/339))
  stays; it is what identifies the principal. Its usage totals become a view
  of the usage ledger (section 7). Community Tokens may share remote models
  (section 6).
- **[Unified inference gateway brief](https://github.com/MrScripty/Pumas-Library/blob/main/docs/brief/unified-inference-gateway.md)
  and [ADR 0021](0021-request-scheduler.md).** The brief proposes advertising unloaded library models, with
  "catalog presence distinct from loaded state". Remote entries are the
  first entries in `/v1/models` that are not loaded models, and the remote
  availability states are that distinction for them. The brief owns
  on-demand loading of local models and the request scheduler, which decides
  when an allowed remote request is sent. This ADR owns whether it is allowed
  and what it may cost, and works the same without the scheduler.
- **[Capability discovery fabric brief](https://github.com/MrScripty/Pumas-Library/blob/main/docs/brief/capability-discovery-fabric.md).**
  It lists remote provider routing as a gateway benefit and keeps Pumas from
  becoming a workload scheduler ("Pumas answers where; Pantograph answers
  where and when"). Section 10 holds to that.
- **[Model operations contract](https://github.com/MrScripty/Pumas-Library/blob/main/docs/contracts/model-operations-v1.md).**
  Additive under its compatibility rules: new response fields, new
  `load_state` and availability reason values, and two new error codes,
  `access_denied` and `budget_exceeded` (sections 4, 6 and 7). The request
  grammar does not change.

| Area | Paths |
| --- | --- |
| `pumas-core` | [`plugins/manifest.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-core/src/plugins/manifest.rs) (`PluginKind::RemoteProvider` and its section); the plugin registry; [`secret_store.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-core/src/secret_store.rs) (two kinds); a remote catalog store (new); the access policy and its persisted grants (new); the usage ledger and budgets (new); the connector settings' model picks, migrated to grants |
| `pumas-rpc` | [`handlers/openai_gateway.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/handlers/openai_gateway.rs) (`/v1/models` and the proxy); [`handlers/model_operations.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/handlers/model_operations.rs) (`/v1/served-models`, `/v1/capabilities`, admission); [`connector_listener/`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/connector_listener/mod.rs) and [`connector_supervisor/policy.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/connector_supervisor/policy.rs) (decisions from the policy); [`contract/connector_status.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/contract/connector_status.rs) (unchanged shape); the Tier 1 adapter's remote transport; the API family modules `plugins/anthropic_messages/` and `plugins/gemini/` (Tier 3, new); the price list readers; additive JSON-RPC methods; the desktop contract export |
| Other | `launcher-data/plugins/openai.json`, `anthropic.json`, `openrouter.json`, `ollama-cloud.json` and `gemini.json`; the removal of the local Ollama backend, inventoried in [#378](https://github.com/MrScripty/Pumas-Library/issues/378); the Electron allowlist; the frontend's provider, access, usage and budget views |
| Contracts | [model-operations-v1.md](https://github.com/MrScripty/Pumas-Library/blob/main/docs/contracts/model-operations-v1.md) (additive fields and codes); [generation-lifetime.md](https://github.com/MrScripty/Pumas-Library/blob/main/docs/contracts/generation-lifetime.md) (applies to remote calls unchanged) |

## Context

### Models are local files today

Every model Pumas knows is a set of files in its library. The library index is
built from those files: a row exists because a model directory exists, and
it is pruned when the directory goes. A model's id is its storage path
(`<bucket>/<family>/<name>`), its category is read from its files (ADR 0004),
its bytes live on a library volume (ADR 0013), and serving means a runtime
Pumas launched, or one the user runs, has loaded those files. Discovery
follows: `/v1/models` lists models a profile has loaded and can route to
now, and `/v1/served-models` lists every served (model, profile) pair with
its `load_state`
([`models/serving.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-core/src/models/serving.rs):
`requested`, `loading`, `loaded`, `unloading`, `unloaded`, `failed`).

A cloud model breaks each of these assumptions:

- **No files.** Its weights are not on this machine and Pumas cannot read,
  move, verify or delete them. Indexing it as a library model would make the
  index claim bytes it does not hold, and every file-based walker would need
  an exception.
- **Another source of truth.** What the model is, what it accepts, its
  context window and its price come from the provider, and change without
  any local event. Providers publish these facts in different places, as
  read on 2026-12-18:

  | Provider | Model list | Prices |
  | --- | --- | --- |
  | OpenAI | [`GET /v1/models`](https://developers.openai.com/api/reference/resources/models/methods/list): `id`, `created`, `owned_by`, `shutdown_date`; no modalities, context or price | The published [pricing page](https://developers.openai.com/api/docs/pricing), per 1M tokens, by service tier |
  | Anthropic | [Models API](https://platform.claude.com/docs/en/api/models/list): `display_name`, `capabilities`, `max_input_tokens`, `max_tokens`, `lifecycle`, `line`; no price | The published [pricing page](https://platform.claude.com/docs/en/about-claude/pricing), also served as [Markdown](https://platform.claude.com/docs/en/about-claude/pricing.md): USD per million tokens for base input, 5-minute and 1-hour cache writes, cache hits and output, with modifiers (batch, fast mode, `inference_geo`, long-context tiers, web search per 1,000 searches) |
  | Google Gemini | [`GET /v1beta/models`](https://aistudio.google.com/api-reference/models): `displayName`, `inputTokenLimit`, `outputTokenLimit`, `supportedGenerationMethods`; no price | The published [pricing page](https://aistudio.google.com/docs/pricing), USD per 1M tokens, by tier and prompt length |
  | OpenRouter | [`GET /api/v1/models`](https://openrouter.ai/docs/api-reference/list-available-models): 475 models, each with modalities, context length and per-unit prices | In the catalog itself; each response's `usage.cost` |
  | Ollama Cloud (read 2026-12-22) | [`GET https://ollama.com/v1/models`](https://docs.ollama.com/api/openai-models) (the OpenAI shape: `id`, `object`, `created`, `owned_by`) or the native [`GET https://ollama.com/api/tags`](https://docs.ollama.com/cloud/models) (name, size, digest, family, parameter size, quantization); no modalities, context or price in either. Capabilities and context are in the native [`/api/show`](https://docs.ollama.com/api-reference/show-model-details), which the docs show only against a local server | The published [pricing page](https://ollama.com/pricing), USD per million tokens for input, cached input and output, with separate off-peak rows. No per-request cost; [`GET /api/usage`](https://docs.ollama.com/api/cloud-usage) reports `usage_usd` only per hour or day, per model, after the fact |

  Anthropic's [Usage and Cost API](https://platform.claude.com/docs/en/manage-claude/usage-cost-api)
  reports an organization's cost per day, after the fact, with an Admin API
  key. It is not a price list.
- **No load state.** It is never loaded or unloaded by Pumas. It is
  reachable or not, depending on the network, a credential, the provider's
  rate limits and the provider's own health.
- **It costs money per request.** Usage turns directly into spending on the
  owner's account. Local use has no such cost.
- **Data leaves the machine.** Prompts, images and files go to a third party.
- **More than the owner may use it.** The owner decided (2026-12-18) that
  Community Tokens may share cloud models. A stranger's call through a
  connector would then spend the owner's money, so access and spend need
  control per caller, not only per model.

### What exists to build on

- **Plugin kinds.** The manifest registry reads two kinds,
  `inference_backend` and `connector`
  ([`PluginKind`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-core/src/plugins/manifest.rs)).
  A connector manifest that declares a backend-only section is invalid, so a
  kind already selects which sections apply.
- **Adapter tiers and pipeline stages** (ADR 0014 sections 4 and 5). Tier 1
  forwards OpenAI-compatible requests to declared paths, maps modalities and
  applies the settings, Thinking Level, usage and error stages. Usage is
  projected from the response and never estimated.
- **One secret store** (ADR 0016). Every persistent secret is in the OS
  keychain, with refusals that carry reasons when there is none.
- **Per-caller identity exists only for connectors.** The `/v1` listener has
  no client identity, so ADR 0017 counts every request there as the owner's.
  The connector listener requires a per-launch key
  ([#339](https://github.com/MrScripty/Pumas-Library/pull/339)), tags each
  call with the connector's origin, and counts calls and tokens per session
  and enrolment
  ([`connector_listener/usage.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/connector_listener/usage.rs)).
- **Access control exists only for connectors.** The connector's settings
  hold picked models and allowed endpoints, and
  [`model_eligibility`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/connector_supervisor/policy.rs)
  reports each library model as eligible or not, with a reason
  ([#347](https://github.com/MrScripty/Pumas-Library/issues/347)). Adding a
  second list for endpoint keys and a third for remote providers would be
  the duplicate systems the owner rules out.

## Decision

### 1. The invariant

Pumas owns the **description and the access contract** of every model it
lists: its id, modalities, capabilities, availability, price where known,
and who may call it. Pumas claims **ownership of bytes** only for models whose
files are in the Pumas library. Everything else in this ADR follows from that
split:

- A remote model is described in the same discovery responses, with the same
  descriptors, and called through the same routes.
- A remote model is never a library row, never on a volume, and never the
  subject of a file operation, a download, a consistency repair or a
  deletion.
- What Pumas says about a remote model is an observation of the provider's
  catalog, with the time and source of that observation.

### 2. Execution location is a property

`execution_location` is a property of a serving, with two values:

- `local`: the work runs on this machine (managed workers, and external
  profiles on this machine);
- `remote`: the work runs elsewhere. Every remote provider model is remote.
  An external profile (ADR 0014 section 3) whose address is not on this
  machine is reported as `remote` too, because its data leaves the machine,
  even though the model's files are library files.

It is not a model category and it adds no category value. A cloud chat model
is an `llm` and a cloud image model is a `diffusion` model, by ADR 0004's
rule. Modalities (ADR 0005), capability descriptors, option bounds and
availability are described the same way for both locations. A consumer that
ignores `execution_location` sees remote models as ordinary entries; a
consumer that cares about privacy or cost reads it.

### 3. The `remote_provider` plugin kind

A remote provider is one manifest with `"kind": "remote_provider"`, reviewed
and compiled in like every other manifest (ADR 0014 section 9).

| Section | Fields |
| --- | --- |
| Identity | As ADR 0014: `manifestVersion`, `id` (`openai`, `anthropic`, `gemini`, `openrouter`, `ollama-cloud`), `providerId`, `displayName`, `description`, `icon`, `maintainer` |
| `remote` | `baseUrl` (the API's HTTPS origin); `terms` and `privacyPolicy` (links shown in the notice); `credential` (`header` and `scheme`, such as `Authorization: Bearer`, `x-api-key` or `x-goog-api-key`, and an optional read-only `env` variable); `headers` (fixed request headers, such as `anthropic-version`); `catalog` (below); `pricing` (below); `availabilityProbe` (an authenticated read, usually the catalog itself); `dataControls` (below); `priceCap` (below); `currency` (the unit prices and reported costs are in) |
| `adapter` | ADR 0014's section: `tier` (`openai_compatible` or `custom`), `family` (`openai_compatible`, `anthropic_messages` or `gemini`), `tasks`, `endpoints`, and `custom` for Tier 3. `pumas_protocol` is invalid for this kind |
| `pipeline` | ADR 0014's section unchanged: `settings`, `thinking`, `reasoningField`, `usage` (now with `cost`), `errors` |
| `presentation` | ADR 0014's section |

**Not present:** `release`, `variants`, `storage` (nothing is installed),
`worker` (nothing is launched), `models` and `placement` (no files, no
devices) and `access` (no managed process, no native passthrough). A
`remote_provider` manifest that declares any of them, or lacks `remote`, is a
build defect, as for connectors.

**Catalog mapping.** `remote.catalog` names the list path, its pagination
(cursor or none), the refresh interval the provider suggests, and JSON
pointers from an entry to the fields Pumas reads: `id`, `name`,
`context_length`, `max_output_tokens`, `input_modalities`,
`output_modalities` (with a map from provider names to primitives),
`lifecycle` (`active`, `deprecated`, `retired`), `expires_at`, an optional
`model_family` (Anthropic's `line`), an optional `weights_repo` (OpenRouter's
`hugging_face_id`), and `alias_target` for rolling aliases (OpenRouter's
`~google/gemini-…-latest`). Fields with no pointer are absent, and the entry
says which. Pumas never infers one from the id. Some model lists carry
almost no facts (OpenAI's has no modalities or context window); what then
supplies them is open question 11.

**Data controls.** `remote.dataControls` declares the provider's request
fields that limit data handling, as typed owner settings with the arguments
they emit. For OpenRouter these are `provider.data_collection` (`allow` or
`deny`) and `provider.zdr`
([provider selection](https://openrouter.ai/docs/guides/routing/provider-selection)).
The owner sets them per provider. They are applied to every request and shown
on every entry of that provider (section 9).

**Prices.** `remote.pricing` declares where prices come from (section 5).

**Price cap.** `remote.priceCap` names a request field that makes the
provider refuse or reroute a request whose price would exceed a given price,
such as OpenRouter's `provider.max_price`. Section 7 uses it to keep the
reservation an upper bound.

**Credentials.** ADR 0016's store gains one kind:

| Kind | Service | Account |
| --- | --- | --- |
| Provider credential | `pumas-library.provider-credential` | `<plugin id>` |

It is held in the `Secret` type, sent only to `remote.baseUrl`, never logged,
never in a response, and never passed to another plugin. Resolution is the
saved entry, then the manifest's `credential.env` variable (read only, as
`HF_TOKEN` is for Hugging Face). Without a usable keychain, saving is refused
with ADR 0016's wording and the variable keeps working.

**Providers are peers.** The `remote_provider` kind and its adapters are
the product, not any one provider. OpenAI, Anthropic, Google Gemini,
OpenRouter, Ollama Cloud and other OpenAI-compatible APIs are each a manifest of the same
kind, each with its own credential, catalog, prices and ids. None is reached
through another by default: a Claude model is reached directly as
`anthropic:<id>`, and through OpenRouter only as a separate model,
`openrouter:anthropic/<id>`, that the owner grants on its own (section 4).

**One adapter per API family, not per provider.** An adapter speaks one API
family, and every provider that speaks it reuses that adapter:

| API family | Adapter | Providers | Why |
| --- | --- | --- | --- |
| OpenAI-compatible | Tier 1, ADR 0014's generic adapter, manifest only | OpenAI; OpenRouter; Ollama Cloud; other OpenAI-compatible APIs | Chat, completions, embeddings and images on the OpenAI paths, which Tier 1 already forwards. A provider differs only in data: its origin, catalog pointers, price source, usage and cost pointers and error map |
| Anthropic Messages | Tier 3, `pumas-rpc/src/plugins/anthropic_messages/` | Anthropic | The native [Messages API](https://platform.claude.com/docs/en/api/messages) has its own request, stream and usage shapes. Anthropic's OpenAI compatibility layer is documented as "primarily intended to test and compare model capabilities" and drops prompt caching, file and audio input and the thinking output ([OpenAI SDK compatibility](https://platform.claude.com/docs/en/cli-sdks-libraries/libraries/openai-sdk)), so it is not used |
| Gemini | Tier 3, `pumas-rpc/src/plugins/gemini/` | Google Gemini | The native [`generateContent`](https://aistudio.google.com/api-reference/generate-content) API. Gemini's [OpenAI-compatible endpoint](https://aistudio.google.com/docs/openai) is described as beta ("still in beta while we extend feature support") and lacks some native features, so it is not the family adapter |

**Ollama Cloud is Tier 1.** Read on 2026-12-22, Ollama's
[API introduction](https://docs.ollama.com/api/introduction) gives three
base URLs for direct cloud access: the native API at
`https://ollama.com/api`, an OpenAI-compatible API at
`https://ollama.com/v1`, and an Anthropic-compatible one at
`https://ollama.com`. All three take an
[API key](https://docs.ollama.com/api/authentication) as
`Authorization: Bearer` (the Anthropic one also takes `x-api-key`). Its
[OpenAI compatibility](https://docs.ollama.com/api/openai-compatibility)
page says this about `https://ollama.com/v1` with a key:

- `/v1/chat/completions` supports streaming, tools, vision (base64 images
  only), JSON mode, reasoning control and `stream_options.include_usage`;
- `/v1/completions` and a stateless `/v1/responses` are there too;
- `/v1/models` lists the cloud catalog.

That covers the chat path Tier 1 already forwards. What it lacks is
documented: `tool_choice`, image URLs, logprobs, `n`, stateful Responses and
custom tool-call replay are unsupported, and
[cloud models](https://docs.ollama.com/cloud) do not support structured
outputs. Ollama-native fields (`think`, `format`, `keep_alive`,
`options.num_ctx`) have no place on that path, and none needs one:
- reasoning is set through `reasoning_effort`;
- the context and residency are the provider's;
- a structured-output request is refused by the provider with its reason.

So Ollama Cloud is a manifest of the OpenAI-compatible family, with no
module of its own. The native API stays unused, as Anthropic's and Gemini's
OpenAI layers are unused for the opposite reason. The documented
`/v1/embeddings` is for a local server only, so the manifest declares
`chat` and `completion` and not `embedding`. Its `credential.env` is
`OLLAMA_API_KEY`, the variable Ollama's docs use.

A Tier 3 family adapter is one module implementing the request parts of ADR
0014's `ServingAdapter` (`execute`, `cancel`, `describe`) plus the `catalog`
and `price_list` parts named in `adapter.custom.parts`. The launch and load
functions do not apply. A second provider that speaks the same family (an
Anthropic Messages API served by another host, for example) is a manifest
that names the same adapter.

**Errors are data.** Each manifest maps its provider's statuses through
`pipeline.errors` onto the availability states and the contract's codes. For
OpenRouter ([errors](https://openrouter.ai/docs/api-reference/errors)): 401
to `missing_credential` ("the provider rejected the credential"), 402 to
`provider_error` with the reason that the account has insufficient credits,
429 to `rate_limited`, and 403 for moderation or guardrails to
`provider_failure` with the provider's reason. Each other manifest declares
its own map the same way. Ollama Cloud's map follows its
[errors](https://docs.ollama.com/api/errors) page:

- 401 to `missing_credential`;
- 402 (a model that needs paid usage, credits used up, or a failed payment)
  to `provider_error` with that reason;
- 403 (cloud disabled, account suspended) to `provider_failure`;
- 404 to an unknown model;
- 410 to the entry's `lifecycle` `retired`;
- 429 to `rate_limited`, with `Retry-After` when sent;
- 502 and 503 to `provider_error`.

### 4. The remote catalog, identity and availability

**A separate store.** Each enabled provider has its own catalog in a remote
catalog store beside, not inside, the library index. An entry holds the
mapped fields, the provider's own id, `observed_at` (when Pumas read it) and
`source` (the provider and catalog path). Pumas refreshes a provider's
catalog when the provider is enabled, at the manifest's suggested interval
(the owner may change it), and when the owner asks. A failed refresh keeps
the last successful catalog with its `observed_at`, and the provider's state
records the failure. An entry the provider no longer lists is removed at the
next successful refresh.

**Ids carry the provider.** A remote model's id is
`<provider id>:<provider's model id>`: `openrouter:anthropic/claude-x` is
Claude through OpenRouter, and `anthropic:claude-x` is Claude through
Anthropic. They are two models with two ids, prices, policies and usage
records, even when the provider declares the same `model_family` or
`weights_repo`, and even when the weights are also in the local library.
Pumas never merges them and never routes a request for one to the other.
A provider's own model id may contain `:` (Ollama Cloud's `gemma4:31b`);
the id splits at the first `:`, because provider ids never contain one, so
`ollama-cloud:gemma4:31b` is that model.
`model_family` is optional, comes only from the catalog, and is for display
and grouping by clients. It is not the library's `family` field (the
architecture), and it identifies nothing.

Library ids cannot collide: their segments never contain `:`
([`naming.rs`](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-core/src/model_library/naming.rs)
removes it). Served aliases can (Ollama-style names such as `qwen3:8b`,
which servings migrated from local Ollama keep, section 11), so an
alias that begins with a registered provider id and `:` is refused when it
is set, with that reason, and the registry refuses a provider id that equals
a storage bucket name.

**Availability states.** A remote model is never `loaded`. Its provider has
one state, which every entry of that provider shows:

| State | Meaning | Discovery | A request |
| --- | --- | --- | --- |
| `reachable` | The last probe, refresh or request succeeded | Listed as routable | Sent |
| `missing_credential` | No credential, or the provider rejected it | In `unavailable` with the reason | Refused `capability_unavailable` before any call |
| `rate_limited` | The provider answered 429, with the time it stated | In `unavailable` with the reason and the retry time | Refused with the provider's reason and `Retry-After` until that time; without a stated time, the next request is sent. With the request scheduler on, it may wait for that time instead (section 7) |
| `provider_error` | The last refresh, probe or request failed for another reason (network, 5xx, insufficient credits) | Listed, with the state and the reason | Sent, because only the provider can say it has recovered; its error maps through `pipeline.errors` |

One model can be `rate_limited` by itself: when the body of a 429 shows that the
limit counts that model alone (`pipeline.modelLimit`), only that entry has the
state, until the stated time. An answer without such a sign holds for the
provider, because the limit may be the account's. OpenRouter documents two kinds
of sign ([limits](https://openrouter.ai/docs/api_reference/limits.md),
[errors](https://openrouter.ai/docs/api_reference/errors-and-debugging.md)): the
name of a limit that counts each model by itself, and the code of the company
that runs the model, after OpenRouter tried the others that the request allows.

The state is an observation with its time. A successful request makes it
`reachable` again. Consumers must ignore states they do not know, under the
contract's rules. A model's catalog `lifecycle` (`deprecated`, `retired`) is
reported beside the state, and a `retired` entry is unavailable with that
reason.

**Merged into discovery, additively.**

- `/v1/served-models`: one entry per remote model the caller may use (section
  6), with `model` (its id), `profile` (the provider's id, the provider
  connection; `profile_required` is false), `model_id` (the same id),
  `provider` (the provider id; for local entries it stays the runtime
  provider), `load_state` `remote` (a new value; a consumer that selects
  `loaded` entries keeps seeing only local ones), `context_tokens`,
  `modalities` and `capabilities`. New fields on every entry:
  `execution_location`; on remote entries also `remote` (`provider_model_id`,
  `state`, `state_reason`, `retry_at`, `lifecycle`, `model_family`,
  `weights_repo`, `observed_at`, `source`), `pricing` (section 5) and
  `data_controls` (section 9).
- `/v1/capabilities?model=<id>`: the same descriptors and fields for one
  remote model. Availability is `unavailable` with reason
  `missing_credential`, `rate_limited` or `retired` when the state says so.
- `/v1/models`: a `reachable` or `provider_error` remote model is in `data`,
  with `id`, `object`, `created` (the catalog's, when it has one),
  `owned_by` (the provider id; a local entry keeps `"pumas"`),
  `capabilities`, `operations`, `context_length`, and the additive
  `execution_location` and `provider`. `engine` and `device` are omitted. A
  `missing_credential` or `rate_limited` model is in `unavailable` as
  `{"id", "profiles", "code", "reason"}`, as a local model that cannot be
  routed is today.

**Remote entries are listed only when granted.** The OpenRouter catalog
alone would add hundreds of entries to `/v1/models`. Discovery lists the
remote models the caller's principal is granted (section 6). The whole
catalog of an enabled provider is browsable through `get_remote_catalog`
(JSON-RPC) and the GUI, where the owner grants models to principals,
including the owner.

### 5. Pricing

**Prices come from the provider's own source, which the manifest declares.**
`remote.pricing.source` is one of three kinds:

- `catalog`: prices are fields of the provider's catalog API, read with the
  catalog and mapped by pointers per unit. OpenRouter's entries carry
  `pricing.prompt`, `pricing.completion`, `pricing.input_cache_read`,
  `pricing.image`, `pricing.web_search` and others, as USD per unit.
- `price_list`: prices are on the provider's published price list, a
  document at a declared HTTPS URL. Anthropic's
  [pricing page](https://platform.claude.com/docs/en/about-claude/pricing)
  (read as its [Markdown](https://platform.claude.com/docs/en/about-claude/pricing.md)),
  OpenAI's [pricing page](https://developers.openai.com/api/docs/pricing) and
  Gemini's [pricing page](https://aistudio.google.com/docs/pricing) are of
  this kind, and so is Ollama Cloud's
  [pricing page](https://ollama.com/pricing), whose model pricing table gives
  USD per million tokens for input, cached input and output by model name.
  Rows are named by model, sometimes with a size tag (`gpt-oss:120b`) and
  sometimes without (`gemma4`, where the catalog id is `gemma4:31b`). The
  proposed join is the exact id first, then the id without its tag. A row
  that joins no entry, or more than one, gives no price, with the reason. The manifest declares the URL, the section and table to read,
  which column holds which unit, the scale (`$ / MTok` is per million
  tokens), the currency, and how a row joins a catalog entry. Anthropic's
  rows are named by display name ("Claude Opus 5.5"), which joins on the
  Models API's `display_name`. What a table mapping cannot express
  (footnoted multipliers, prices by prompt length) is read by the family
  adapter's `price_list` part, from the same document.

- `free`: the provider charges no money for any model, with `terms_url`, the
  page where it says so. It is a statement about the provider, not a price
  value, so the rule below holds. Every unit then costs zero, the entry's
  `pricing` says `free` with that source, and the ledger records a cost of
  zero with the source `free`, not `unknown`. If a response from a `free`
  provider reports a cost, that cost is recorded and shown as an overrun, and
  later requests are treated as unpriced until the manifest is corrected.

A catalog or price list is refreshed like the catalog, at the manifest's
suggested interval, when the owner asks, and when the provider is enabled.
Each price is stored as `{"unit", "per", "amount", "condition"?}` (amounts
are decimal strings, so no precision is lost), with `observed_at` and
`source` (the URL, and the section or catalog field). `condition` keeps a
tier or modifier the source states, such as a higher price for prompts over
a stated length, a batch discount, a fast-mode price, a data-residency
multiplier (Anthropic's `inference_geo: "us"`, 1.1x), a per-search price
for a server tool, or a time window (Ollama Cloud's "(Off-Peak)" rows,
which apply "outside 12:00–18:00 UTC on weekdays and all day on weekends").

**Pumas never holds a hand-maintained price table**, in code, manifests or
fixtures shipped as data. A manifest says where prices are and how to read
them, never a value.

**Reading can fail, and says so.** A source that cannot be fetched, a table
that is not found, a row that does not join a catalog entry, or a unit that
cannot be read gives that model no price from the source, with the reason
(`pricing_reason`). The last successfully read prices stay, with their
`observed_at`, so their age is visible. A price the catalog marks as dynamic
(OpenRouter's `"-1"` for routers) is absent, with that reason.

**Owner prices are an override or a fallback, never a table Pumas ships.**
The owner may enter a price for a model, recorded with source `owner` and
its time, and choose whether it overrides the source or applies only while
the source cannot be read. It is the owner's configuration, shown as such on
the entry and in every cost computed from it.

**Work nobody asks for.** Some models do paid work by themselves, such as a web
search before every answer, and no request can turn it off or limit it. The
manifest says how the provider's own list shows which ones they are, never a
model's name: on OpenRouter a price for web searches together with the
parameter `web_search_options`, on OpenAI's price page the category `Search`. A
price for searches alone does not mean this. On OpenRouter most models with one
search only with a tool of the request. A model with a dynamic price is meant
too. It passes the request on, and some routers, such as OpenRouter's Fusion,
ask several models and let them search. The entry then has the reason in
`charges_unasked`. It is a fact about the model and not about its price, so an
owner's price leaves it, and it stays while the source cannot be read.

**Optional.** A model with no price from any source has no `pricing`, and
section 7 says what a cost budget does then. With the sources above,
OpenAI, Anthropic, Gemini, OpenRouter and Ollama Cloud models are all
priced, so cost budgets work for each of them in the same way.

### 6. One access policy

One policy, owned by the backend, decides whether a principal may use a
model. It is not specific to Community Tokens or to remote models.

**Principals.** Who is calling, established at the connection, never from
the request body:

| Principal | Established by | Default grants |
| --- | --- | --- |
| `owner` | A `/v1`, model-operations or `/rpc` request with no endpoint key, on the main loopback listener (as ADR 0017 counts it today) | Every local model; no remote model |
| `plugin:<plugin id>` | The plugin's own listener key. For a connector, the connector listener's per-launch key; the principal also records the enrolment | None |
| `endpoint_key:<key id>` | `Authorization: Bearer <key>` on `/v1` or model operations, with a key the owner created | None |

An endpoint key has an id, a label and an optional `user` label that groups
keys in reports ("a user of the endpoint"). Pumas has no user accounts; the
user is the owner's name for whoever holds the key. Keys are generated by
Pumas, stored in ADR 0016's store (kind `pumas-library.endpoint-key`, account
the key id), shown once and then on request, rotatable and revocable. A
request with an unknown or revoked key is refused with 401 and the reason; it
is never treated as the owner. A request without a key stays `owner`, so
every existing client keeps working.

**Resources.** A model, local or remote, by its id, and optionally the
operations on it: capability names from the contract (`chat_generation`,
`image_generation`, …) or the OpenAI endpoint names (`chat`, `images`,
`speech`, `transcriptions`).

**Grants.** A grant is `(principal, selector, operations?)`. A selector is
one model id, every model of one provider (`provider:openrouter`), every
local model, or every remote model. Without `operations`, every operation the
model offers is granted. There are no deny rules: what is not granted is
refused. Grants are settings, persisted by the backend, and take effect at
the next admission; calls in flight are not affected.

**Decision.** One function answers `(principal, model, operation)` with
`allow` (naming the grant) or `deny` (with a code and a reason). It runs, in
this order, and the first failing step gives the reason:

1. the principal is known and current (a revoked key, a removed enrolment);
2. the model exists (in the library's served set, or in a provider's
   catalog as of its `observed_at`);
3. a grant covers the model and the operation;
4. for a remote model, a budget covers the call where one is required, and
   the reservation fits every budget and spend cap (section 7).

A request that waits is decided twice: when it arrives, so one that cannot
succeed is refused at once, and again when it is about to be sent, because a
grant, a price or a balance may have changed. Budget is reserved only at the
second.

Availability (a model not loaded, a provider `rate_limited`) is not access.
It keeps its own refusal, `capability_unavailable`, so a caller can tell "you
may not" from "it cannot now".

Every route calls the same function: `/v1`, model operations, the connector
listener, and discovery, which lists only what the principal is granted. A
denial at steps 1 to 3 is `access_denied` (403) on model operations and on
the OpenAI-compatible routes, with the reason; step 4 is `budget_exceeded`
(section 7). To a connector's callers the
reason follows ADR 0017's disclosure rule: a code and a short reason with no
library id, path or name of a model that is not shared.

**JSON-RPC, additive.** `get_access_policy` (principals, grants and keys
without their secrets), `set_access_grant`, `remove_access_grant`,
`check_access` (the decision and its reason, for the GUI's "why not"),
`create_endpoint_key`, `rotate_endpoint_key`, `revoke_endpoint_key`,
`get_remote_providers`, `set_remote_provider` (enable, credential, data
controls, refresh interval), `get_remote_catalog` and
`refresh_remote_catalog`. Every refusal carries a reason. They join the
desktop contract and the Electron allowlist.

**What it replaces.** The connector's picked models and allowed endpoints
become grants of `plugin:<connector id>`, migrated once from the connector
settings. `set_connector_policy` keeps its request shape and writes those
grants. `get_connector_status`'s `policy.picked_models`,
`policy.allowed_endpoints` and `policy.models[{model_id, eligible, reason}]`
keep their shapes and are computed from the policy: a model is eligible when
the decision would allow it and the connector can route one of its
operations, and the reason is the decision's or the route's. The
[contract](https://github.com/MrScripty/Pumas-Library/blob/main/rust/crates/pumas-rpc/src/contract/connector_status.rs)
does not change for them; cloud models have their own list,
`policy.picked_cloud_models`. No other mechanism decides model access.

**Sharing remote models through a connector.** The owner may grant remote
models to a connector. ADR 0017's other rules stay as they are for local
models: only served local models are offered, the owner-active pause and the
device-busy pause guard local devices, and concurrency comes from the local
capacity. For a remote model none of those facts exists. It is offered while
its provider is `reachable` or `provider_error`, it is not paused by owner
activity (open question 3), and the budgets of section 7 bound it. A remote
model can be shared only under a budget that covers the connector's principal
(section 7), and the sharing notice gains what the owner accepts: strangers'
prompts are sent to the provider on the owner's account and paid by the
owner.

As built in phase R5, where the callers are strangers and each request costs
the owner money:

- **One by one.** Only a grant that names the model shares it. A grant of a
  whole provider or of all remote models is refused for a plugin, and does not
  count if the file holds one.
- **The connector's own budget.** A budget in US dollars whose principal is the
  connector itself has to exist, for the provider or for all of them. One for
  everybody would let strangers use up what the owner needs, and one in tokens
  or requests does not limit the cost. Every other budget that covers the
  connector still applies.
- **A largest request.** A model is offered only when the longest prompt and
  answer it takes have a known cost. A model without a price of today, or whose
  provider states no context window, is not offered: today that is every model
  of OpenAI and of Ollama's cloud. Nor is one that can do paid work by itself:
  a model with a price for web searches, and one that OpenRouter lists without
  a fixed price because it passes the request on to a model of its choice. A
  web search that the owner's OpenRouter account adds to each request is turned
  off (section 7), unless the account forbids that.
- **No tools with Gemini.** Its tool calls go back only with a signature that
  Google adds, which would show callers whose model it is. A shared request
  with tools is refused for it with the reason. The same models behind
  OpenRouter would need this too. They cannot be shared today only because
  they have a price for web searches.
- **Withdrawn before it refuses.** The model leaves the connector's list as
  soon as what is spent leaves no room for that largest request, and returns
  when the budget resets, is raised, or the price or provider comes back. What
  running requests hold does not withdraw it: a caller is told to try again. A
  request whose caller leaves early is charged at all it could have cost, so a
  few of them can use up a small budget.
- **Chat with text only.** The listener writes each request anew from a closed
  list of fields, and each answer too, so a caller can neither add to the cost
  nor read the cost, the provider or its words.
- **A notice for each provider and connector**, beside the connector's own. The
  owner accepts that strangers' prompts go to that provider under their
  account, that they pay and answer for them, and that its terms may forbid
  sharing.
- **Taken back at once.** A call that runs ends when the owner turns off the
  provider, the grant, the budget or sharing, also when its caller has stopped
  reading. A notice whose text changes has to be accepted again.
- **No loop.** Besides a provider that names the network it shares
  (`remote.sharedNetwork`), no model is shared from an address the owner
  entered for a provider, or from one that belongs to the connector's network.
  A library model on an external server is not shared when that server is this
  Pumas or the network. Only addresses are compared: another gateway or another
  Pumas that leads back behind an address of its own cannot be told.

### 7. Usage metering and spend limits

**A usage record per request.** Every request admitted on any route, local or
remote, gets one record in a local usage ledger:

- the Pumas request id, start and end times, and the route it entered by;
- the principal (section 8), the model id, `execution_location`, the
  provider, the operation, and the provider's own request id when it returns
  one;
- the outcome (`completed`, `failed`, `cancelled`, `refused` with its code,
  `unknown` when the provider received the call and its result cannot be
  established);
- usage by unit, as the response reports it: input, output, cached input
  and reasoning tokens, images, audio seconds, requests, search calls. Never
  estimated (ADR 0014 section 5);
- cost, with `amount`, `unit` and `source`: `provider_reported` (the
  response's own cost, such as OpenRouter's `usage.cost`), `computed`
  (reported usage multiplied by the prices in effect, naming their source,
  `catalog`, `price_list` or `owner`, and their `observed_at`), or
  `unknown`;
- the app label and group the request declared, if any (section 8);
- the reservation made before the call and how it was settled.

The ledger never holds prompt, file or answer content. It is persisted as
records and counts. ADR 0017's per-session and per-enrolment usage totals
become queries over it, so there is one count, not two. So that the ledger does
not grow with every request for ever, the records of days more than 35 days ago
become one total for each day and each combination of what reports, connector
totals and budgets tell apart; their answers do not change.

**Budgets.** The owner sets budgets. A budget has:

- a scope: a provider, a principal (or an endpoint key's `user` label), or
  both; a budget without either covers all remote use;
- a period: a calendar day, week or month in the owner's time zone, a
  rolling number of days, or no reset;
- a limit in a currency (USD), or in a usage unit (tokens, images,
  requests).

There are no default amounts and no built-in limits. Budgets are the owner's
configuration. A request is checked against every budget that covers it, and
all must fit.

**Where a budget is required.** A principal other than `owner` may use a
remote model only while at least one budget covers that principal and that
model's provider. Without one, the decision is `deny` with that reason. The
owner's own remote use may run without a budget, and the GUI then shows "no
limit set" (open question 1).

**Reservation before the call.** The cost of a request is unknown until the
response ends. Before Pumas sends a remote request, it reserves the request's
**upper bound** against each covering budget, atomically, so concurrent
requests cannot together pass a limit:

- input tokens are bounded by the model's context window from the catalog,
  which the provider enforces;
- output tokens are bounded by the request's `max_tokens` (the caller's, or
  the saved setting the settings stage fills), else the catalog's maximum
  output, else the context window. `max_tokens` limits one answer, so the
  bound is multiplied by the answers the request asks for (`n`, `best_of`).
  A field that can multiply the work in a way the adapter cannot count makes
  the request unbounded, and a cost budget refuses it;
- per-image and per-request prices are added for what the request asks for;
- work of the provider's own that has a price, such as a web search, a hosted
  tool or code it runs, has no bound. Where a provider has a cap (Anthropic's
  `max_uses`), it limits the searches and not the text they add to the prompt.
  What only an account's setting adds is turned
  off by a field in the manifest's `defaults`, where the provider documents one
  (OpenRouter's web plugin), for every caller that does not send that field.
  What the caller asks for, or the model does by itself (section 5), leaves the
  request without a bound, so a budget in dollars or tokens refuses it;
- where prices are tiered by prompt length, the highest tier the bound reaches
  applies, and a modifier the request selects (Anthropic's
  `inference_geo: "us"`, fast mode) is applied; a time-windowed price
  (Ollama Cloud's off-peak rows) is not relied on, so the reservation takes
  the higher, peak price (open question 15);
- where the manifest declares `remote.priceCap`, Pumas sets it to the prices
  the reservation used, so the provider cannot charge more per unit than was
  reserved (for OpenRouter, whose upstream prices vary by route).

If the bound does not fit a budget's remainder, the request is refused before
any call with `budget_exceeded` (HTTP 402) and a reason naming the budget, its
period, what is spent and reserved, its limit and when it resets. 402 is used
rather than 429 because OpenAI clients retry 429 automatically, and a retry
cannot succeed before the period resets.

**Waiting for held budget.** Reservations are worst cases, so a few requests
at once can fill a budget that is mostly unspent. With the request scheduler
on, a request that would fit if the running requests' reservations were
released waits for them to settle, within its wait limit. It holds no
reservation while it waits. If the budget is spent, or the request would not
fit even with those reservations released, it is refused at once as above. An
`unsettled` charge is not waited for, because it may never be released. When
the wait limit passes, the refusal is the scheduler's `wait_expired`, with the
budget as its reason. With the scheduler off, the request is refused at once.

**Spend caps an app sets for itself.** A request may carry caps of its own, in
USD. They are optional and only tighten: the owner's budgets apply as well,
and a cap never grants access or replaces a required budget.

| Header | Caps |
| --- | --- |
| `X-Pumas-Max-Cost` | This request |
| `X-Pumas-Group-Max-Cost` | Everything in the request's `X-Pumas-Group`, such as one workflow run |
| `X-Pumas-App-Max-Cost` | Everything under the request's `X-Pumas-App` label in a period, for example `5.00; period=day` |

- A cap applies to the request that carries it. Pumas compares the cap with the
  ledger's total for that group or app, plus reservations held, plus this
  request's own reservation. Nothing is stored, so one program cannot block
  another by setting a low cap under the same name.
- Totals are counted within one principal. The labels are self-declared, so two
  programs that both call as `owner` and use the same label share a total. An
  endpoint key separates them.
- A cap that cannot be met refuses the request before any call with
  `budget_exceeded` and a reason naming the cap. A group or app cap that only
  running requests' reservations fill can be waited for, like a budget.
- A cap behaves as a cost budget when the cost cannot be bounded: the request is
  refused with that reason.
- A cap without its label or period, or with an invalid amount, is refused as
  `invalid_request`. A local request costs nothing, so caps never refuse it.
- A connector's shared callers cannot set or see caps.

A cost budget that covers a request whose cost cannot be bounded refuses it
with that reason. That happens only when its price source could not be read
and no owner price applies, when a price is dynamic (an owner's price does not
change that, since the router decides how much work is done), when the request
uses a unit or modifier its source gives no price for, or when the provider can
do paid work of its own for it. A budget in requests can still admit it. This is
how "cost cannot go over" holds: a call is never sent unless its worst case
fits. It works the same way for every provider: with the price sources of
section 5, a dollar budget covers Anthropic, OpenAI, Gemini, OpenRouter and
Ollama Cloud alike. Two settings of an account can still make a request cost
more than was reserved, and the provider offers no certain way to turn them off
for a request: OpenRouter's web plugin with "Prevent overrides", and US
inference as the default of an Anthropic workspace (1.1x). The
[guide](../cloud-models.md#web-searches) names both.

**Settlement after the call.** When the response ends with usage, the record
takes the reported cost, or the cost computed from the reported usage and
the reserved prices, and the rest of the reservation is released. When the
call ends without usage (a broken stream, a cancellation, an `unknown`
outcome), the whole reservation stays charged and the record is marked
`unsettled`, because the provider may still bill it. The same holds when the
answer shows that the provider did paid work of its own and does not say what
it cost. Where that was to be expected, nothing was reserved, and the cost is
`unknown`. Where the manifest
declares a provider's per-request cost lookup, Pumas settles such records
from it later. A reported cost above the reservation (a provider that
charged more than its catalog said) is recorded as it is, counted against the
budget, and shown as an overrun with both figures. The next requests see the
smaller remainder.

Ollama Cloud reports no cost per response, only tokens:

- the native API's `prompt_eval_count`, `prompt_eval_cached_count` and
  `eval_count` ([usage](https://docs.ollama.com/api/usage));
- on `/v1`, OpenAI's `usage`, with `stream_options.include_usage` when
  streaming.

Its cost is therefore `computed`. Its
[`GET /api/usage`](https://docs.ollama.com/api/cloud-usage) gives
`usage_usd` only per hour or day and per model, is limited to 10 requests a
minute, and lags ("new usage may take time to appear"). It is not a
per-request cost lookup, so the manifest declares none. Unsettled Ollama
Cloud records stay charged.

**Provider-side limits** (an OpenRouter key's credit limit, an Anthropic
workspace limit, Ollama Cloud's included and purchased credits from
[`GET /api/balance`](https://docs.ollama.com/api/balance) and its plan's
concurrency, where requests over the limit queue and a full queue refuses)
are a second guard, not the first. Where the provider's API reports them,
the provider view shows them. Pumas does not rely on them.

### 8. Attribution

Every request is tied to the connection to Pumas that made it, at the point
it entered:

- a connector call to the connector's principal and enrolment, from the
  listener key;
- a keyed `/v1` or model-operations call to its endpoint key, and the key's
  `user` label;
- any other `/v1`, model-operations or GUI call to `owner`.

A caller may also declare an app label (`X-Pumas-App`) and a group
(`X-Pumas-Group`), which the
[gateway brief](../brief/unified-inference-gateway.md) defines.
They are recorded for reports and for the app's own spend caps (section 7).
They are not a principal and are never trusted for access or for the owner's
budgets.

The principal is recorded on the usage record and on any refusal. A plugin
that reports its own callers (a network's account id, if a connector ever
sends one) may add it as an opaque attribute. It is recorded for reports
only and never trusted for access.

`get_usage_report` (JSON-RPC, additive) answers for a period, grouped by
principal, user label, app label, group, provider, model, operation or day,
with filters, and
gives usage by unit, cost by unit with each source, reservations still held,
unsettled records and refusals by code. The GUI's usage view and each
budget's status are projections of it. Usage is shown per principal, so the
owner can see which connections make up the cloud spend.

Pumas sends no principal identity, app label or group to a provider. It does
not fill a provider's `user` field or attribution headers.

### 9. Privacy

- **Marked in the API.** Every entry carries `execution_location`. Remote
  entries also carry `provider` and `data_controls` (the owner's settings for
  that provider's data handling, such as OpenRouter's `data_collection` and
  `zdr`).
- **Marked in the GUI.** Remote models show a remote badge with the provider
  wherever models are listed or picked, and the run and chat surfaces show it
  before a request is sent.
- **A notice per provider.** Enabling a provider requires accepting a notice:
  prompts, images and files sent to its models leave this machine and are
  handled under the provider's terms and privacy policy (linked from the
  manifest); the provider sees the owner's account and credential; Pumas
  logs no prompt or answer text. Pumas records the accepted version and time,
  and a changed notice asks again.
- **No telemetry beyond the request.** Pumas contacts only the manifest's
  `baseUrl`, for the catalog, the availability probe, the cost lookup if
  declared, and the requests themselves, and the declared price list URL,
  which it fetches without the credential or any identifying header. It sends no analytics, no
  attribution headers (OpenRouter's app-ranking headers are not sent) and no
  principal identity. The rule of ADR 0014 section 9 holds: third-party
  telemetry is always off.
- Provider credentials and endpoint keys are redacted from every log, error
  and event, by the gateway's existing redaction.

### 10. Boundary: Pumas reports, the client chooses

Pumas reports what is reachable and what it can do: entries, modalities,
capabilities, availability, prices with their source and age, and the
caller's remaining budget. Pantograph or the client chooses which model to
use. Pumas enforces only access (section 6) and spend (section 7).

- It never routes a request for one id to another model: not from local to
  remote when a local model is busy or missing, not from remote to local when
  a provider fails, and not between providers.
- It does not rank local against cloud models by quality, speed or price.
- A provider's own routing (OpenRouter's choice of upstream, or its `auto`
  router) is the provider's behaviour behind one id, reported as such.

### 11. Local Ollama is removed; Ollama becomes a cloud provider

**Direction (owner, 2026-12-22).** Pumas drops local Ollama inference in
v0.10.0. llama.cpp serves local GGUF models. The Ollama plugin carries over
as a remote provider for [Ollama Cloud](https://docs.ollama.com/cloud), a
Tier 1 peer of the other providers (section 3). Everything on `main` that
depends on local Ollama, the removal order and the consumer check are in
[#378](https://github.com/MrScripty/Pumas-Library/issues/378).

**Announced in v0.9.0 (owner, 2026-12-22).** The v0.9.0 release notes and the
CHANGELOG say that local Ollama inference is dropped in v0.10.0 and that
from then on Ollama is supported for cloud models only.

**What is removed:**

- the `ollama` `inference_backend` manifest;
- its installer, release listing and legacy process lifecycle;
- its serving adapter and model registration (the blob upload of library
  GGUFs into Ollama's store);
- the gateway's Ollama dialect and the `ollama-default` seed profile;
- the GUI's Ollama sections.

The `ollama_*`, `launch_ollama`, `stop_ollama` and `is_ollama_running`
methods and the `ollama_running` status field stay in the contract. They
refuse with a reason naming the removal, and `ollama_running` is `false`. The
contract stays additive, and a later contract revision drops them.

**The plugin id: proposed `ollama-cloud`, with the display name "Ollama".**
The owner's direction is that the plugin id carries over. Taking the same
id, `ollama`, for a `remote_provider` would confuse the state of existing
installs:

- **State keyed by `ollama` means local.** On an upgraded install, `ollama`
  keys the runtime profiles (`provider: "ollama"`, `ollama-default`),
  `seeded_default_providers`, served-model rows, the version metadata, the
  `ollama-versions` directory and the plugin's enabled flag. Under the same
  id, the registry would have to read every one of them as possibly local
  and possibly remote, by the release that wrote it. The migration could not
  tell an old local serving from a new cloud entry.
- **A discovery value would change meaning.** `provider: "ollama"` on a
  `/v1/served-models` entry names a local runtime today, and consumers'
  fixtures use it that way. The additive rule allows new values, not a new
  meaning for an old one.
- **One id, one kind.** The registry keys plugins by id. `ollama` stays
  known as a retired `inference_backend` id for one release, so that old
  state is recognized and refused with its reason. It cannot also be the
  live remote provider.

A new id avoids all three. What carries over is the plugin as the owner sees
it: the name "Ollama", its icon, its place in the GUI. The id is open
question 12. If the owner keeps `ollama`, the migration has to rewrite every
persisted `ollama` reference to a retired-local marker before the remote
provider is registered.

**Migration. Nothing in the library is deleted.**

- **A served model moves to llama.cpp.** Every model Ollama served is a
  library GGUF Pumas registered into Ollama, so the library still holds it.
  For each served (model, `ollama` profile) pair, Pumas proposes a llama.cpp
  serving of the same library GGUF, with:
  - the same device mode, context size and saved settings;
  - the same gateway alias, so a client calling `qwen3:8b` keeps working.
- **What cannot move says why.** Without llama.cpp installed, the entry says
  so and the GUI offers the install. A model llama.cpp cannot serve stays
  unserved with the reason.
- **Old profiles are kept as records.** An `ollama` profile, managed or
  external, can no longer start, and starting it is refused with the reason.
- **Ollama's own files are not the library.** Ollama's store holds Ollama's
  copies of the registered GGUFs, and Pumas never deletes it. Pumas's own
  `ollama-versions` directory holds binaries Pumas downloaded; Pumas reports
  its size and removes it only when the owner asks. An Ollama that Pumas
  launched is stopped on the first v0.10.0 start, and a user's own
  `ollama serve` is never touched.

Whether this is automatic or proposed, and what happens to the old profiles
and files, are open questions 13 and 14.

## Phases for v0.10.0

The work lands on `main` phase by phase. No remote request can be sent before
phase R4, so metering and budgets ship with the first remote call. Providers
ship as peers: OpenAI, Anthropic, OpenRouter and Ollama Cloud reach
discovery together in R3 and requests together in R4, and Gemini with them if
its adapter fits. If
the Gemini adapter is not ready when R4's exit criteria are met, it ships in
the next release that it is ready for, not in R5.

| Phase | Work | Exit criteria |
| --- | --- | --- |
| R0 | This ADR accepted; ADR 0014 and ADR 0017 accepted | Status Accepted |
| R1. Access policy | Principals, grants, the decision function on every route, `access_denied`; endpoint keys and their secret kind; connector picks migrated to grants with `policy.models` projected; the access JSON-RPC methods and GUI view | `/v1` fixtures without a key are unchanged; a keyed request sees only its grants and is refused with reasons; a revoked key gets 401; the connector listener's behaviour and `get_connector_status` are unchanged on the existing fixtures; a test build's in-memory store holds the keys |
| R2. Usage ledger | A record per request on every route, with its app label and group; connector totals as ledger queries; `get_usage_report`; the usage view | Records for completed, failed, cancelled, refused and `unknown` local calls; connector totals equal the earlier counters on the same fixtures; no record holds content |
| R3. Remote providers, discovery only | The `remote_provider` kind and its registry checks; the provider credential kind; the catalog store and refresh; both price sources (`catalog` and `price_list`) and owner prices; availability states; merged discovery fields; the provider notice; the catalog and price list parts of the Anthropic Messages and Gemini family adapters; the OpenAI, Anthropic, OpenRouter, Ollama Cloud and Gemini manifests | Against fixture servers for each provider's model list, price list and error shapes: entries appear only when granted, with `observed_at`, `source` and `pricing` for every provider; a price list whose table or row cannot be read gives its reason and keeps the last prices with their age; a missing credential, 429 with a retry time, and a failed refresh give their states; an alias with a provider prefix is refused; only `baseUrl` and the price list URL are contacted |
| R4. Remote requests, metered and bounded | The Tier 1 remote transport (OpenAI, OpenRouter, Ollama Cloud); the Anthropic Messages adapter's requests; the Gemini adapter's requests if it fits; cost in the usage stage; budgets, spend caps, reservation, settlement, `budget_exceeded`; OpenRouter's `max_price`; the budget view | For each of OpenAI, Anthropic, OpenRouter and Ollama Cloud (and Gemini when included), on fixtures: a chat request is answered and metered; concurrent requests cannot together pass a dollar limit; requests carrying a group or app cap cannot together pass it, and a cap never admits what a budget refuses; a request whose bound does not fit is refused before any call; a request whose price cannot be read under a cost budget is refused with the reason; a broken stream stays charged and `unsettled`; provider-reported and computed costs carry their sources. Live runs are the owner's, on the owner's keys and desktop |
| R5. Sharing remote models | Remote models granted to a connector, with the notice change | A connector fixture shares a remote model only under a budget covering its principal, and its usage is reported under that principal |
| O1. Local Ollama removed (section 11) | The new default seed (no `ollama-default`); the upgrade migration and its proposals; removal of the Ollama serving adapter, gateway dialect, provider behaviour, launch and process code, installer, release listing and `ollama` `inference_backend` manifest; the `ollama_*` RPCs and `ollama_running` kept as refusals with reasons; the GUI's Ollama sections; docs. Order and inventory in [#378](https://github.com/MrScripty/Pumas-Library/issues/378). It does not depend on R0–R5 and lands before the v0.10.0 tag. The Ollama Cloud manifest is not part of it; it ships in R3 and R4 with the other providers | On an upgrade fixture with an `ollama` profile and two servings: each serving gets a llama.cpp proposal with the same alias, context and settings, or a reason; no library file, row or `ollama-versions` file is deleted; a start of the old profile and every `ollama_*` call are refused with the reason; a recorded Pumas-launched Ollama is stopped and no other process is; a fresh install has no `ollama-default` profile |

Agent test runs stay headless, with a scratch home and an in-memory secret
store, and never spend on a real provider account.

## Design admission

- **New permanent mechanisms:** the `remote_provider` kind, the remote
  catalog store, the access policy with its decision function, the usage
  ledger and budgets. The deletion test holds for each. Without the catalog
  store, remote models would be library rows. Without the policy, each
  consumer of models would carry its own list. Without the ledger, the
  connector counters, provider costs and budget checks would be three
  counts. Without budgets, a stranger's call could spend without bound.
- **Representative changes:**

  | Change | Touches |
  | --- | --- |
  | Add an OpenAI-compatible provider | One manifest |
  | Add a provider with its own API | One manifest and one Tier 3 module |
  | Let a key, user or plugin use a model | Settings only (a grant) |
  | Cap a connector's cloud spend | Settings only (a budget) |
  | A provider changes its prices | Nothing; the next refresh observes them |
  | A new consumer of models (a future plugin kind) | Its principal, then grants |

- **Authority.** Model access has one owner, the backend's policy. Spending
  has one owner, the ledger and its budgets. Descriptions of remote models
  have one source, the provider's catalog, observed with its time. Process
  lifecycle stays with ADR 0014's owner, secrets with ADR 0016's store, and
  the connector's sharing rules for local devices with ADR 0017.

## Alternatives considered

- **Rename `inference_backend` to "model provider", with a local or remote
  flag.** Rejected. An inference backend's manifest is mostly about
  installing, launching and placing a worker, none of which a remote
  provider has, so most sections would become conditional on the flag and
  validated per flag anyway, which is what a kind already does. Renaming the
  persisted kind would also break manifests and the registry's `SUPPORTED`
  list, against the additive rule. The parts both share (identity, adapter,
  pipeline, presentation) are reused by reference.
- **Put remote models in the library index.** Rejected. The index is built
  from files: rows are pruned when a directory is missing, ids are storage
  paths, categories place folders, and volumes, the consistency check and
  deletion walk payloads. Each would need a remote exception, and the index
  would claim bytes Pumas does not hold, against the invariant. Catalogs also
  change on the provider's schedule, with prices, which the index has no
  place for.
- **Per-connector allow-lists, and one more per new consumer.** Rejected by
  the owner's rule against duplicate systems. Endpoint keys, connectors and
  future plugins would each grow a list, and budgets and attribution would
  have to join across them. One policy with principals covers all of them,
  and the connector's existing shapes become projections.
- **An external profile pointed at a cloud API** (ADR 0014 section 3).
  Rejected. External profiles serve library models on an engine the user
  runs, one profile per serving, with a health probe. They have no catalog,
  credential, price or off-machine marking.
- **Hand-maintained price tables, or cost estimated from a tokenizer.**
  Rejected by the owner's rule: prices are read from the provider's catalog
  or published price list, and usage is never estimated. The reservation is a
  bound from the provider's facts, not an estimate, and it is settled from
  reported usage.
- **A privileged provider, or one provider as the way to reach the others.**
  Rejected (owner correction, 2026-12-18). Reaching Claude, GPT or Gemini
  models only through OpenRouter would put a second party between the owner
  and each provider, with its own terms, prices and failures, and would make
  one provider's catalog the description of every model. Each provider is a
  peer manifest, and an aggregator is one more peer.
- **One adapter per provider.** Rejected. Providers that speak the same API
  family differ only in data, which a manifest carries, so the code is one
  adapter per family.
- **Rely on the provider's own spend caps.** Rejected as the only guard. They
  are per account or key, not per principal, not every provider has them,
  and they refuse after the request is made, without Pumas's reasons.
- **Fall back automatically between local and remote models.** Rejected by
  the boundary of section 10. The client chooses.

## Risks

- **Provider terms may not allow sharing.** A provider's terms may restrict
  letting third parties use the owner's account, which sharing through
  Community Tokens does. Pumas does not judge terms; the notice links them,
  and the owner decides.
- **Price lists are documents, not APIs.** A provider can change its pricing
  page's layout without notice, and a reader then fails. It fails visibly:
  the model keeps its last prices with their age and the reason, cost budgets
  refuse once no price applies, and the owner can set a fallback price. The
  scheduled job of ADR 0014 section 9 that re-checks manifests also re-reads
  each declared price list and opens an issue when a reader fails.
- **Catalog facts can be stale or wrong.** A price or context window may
  change between refresh and request. The price cap, where a provider has
  one, keeps the reservation a bound; elsewhere an overrun is recorded and
  shown, and the next requests see the smaller remainder.
- **Unsettled calls hold budget.** A broken stream keeps its whole
  reservation charged until a cost lookup settles it, which can refuse later
  requests early. That errs toward the limit, as the owner asked.
- **Context-window bounds are large.** A model with a 1M-token window
  reserves for 1M input tokens unless the request is smaller in a way Pumas
  can prove, so small budgets and spend caps may refuse large-context models:
  at $3 per million input tokens, such a request reserves $3 for input alone,
  so a $2 cap refuses it however short the prompt is. A saved or
  caller `max_tokens` narrows only the output side (open question 6).
- **Any local program is the owner.** Unkeyed `/v1` requests spend under the
  `owner` principal. A budget on `owner` bounds that, and requiring keys is
  open question 2.
- **Data leaves the machine.** That is the purpose of a remote model. The
  marking, the notice and the data controls make it visible and limited; they
  cannot make it private.

## Consequences

- Clients find cloud models in the same lists, with the same descriptors, and
  call them on the same routes. Consumers that ignore the new fields see
  ordinary entries; consumers that select `loaded` entries see only local
  ones.
- The library, its index, volumes and file operations are unchanged.
- Model access, for every caller, has one policy with reasons, and the
  connector's sharing view keeps its contract.
- Every request is counted and attributed. Remote spending cannot pass an
  owner-set budget except by a provider overrun, which is shown.
- Dollar budgets work the same way for every provider whose prices can be
  read from its catalog or price list, which includes OpenAI, Anthropic,
  Gemini and OpenRouter.
- Adding a provider that speaks a known API family is one manifest. A new API
  family is one Tier 3 module. Ollama Cloud is one manifest.
- Pumas no longer runs Ollama locally. Local GGUF models are served by
  llama.cpp, and models that Ollama served move to llama.cpp under their
  aliases, with nothing in the library deleted (section 11).

## Owner decisions (2026-12-18)

1. Pumas owns the description and access contract for every model, and
   claims ownership only of bytes in the Pumas library.
2. Execution location is a property (local or remote), not a model category.
3. A new manifest kind, `remote_provider`, beside `inference_backend` and
   `connector`, reusing the adapter tiers, the capability projection and the
   ADR 0016 store, with no release, installer, worker or placement sections.
   OpenRouter is manifest only; Anthropic's native API needs a `Custom`
   adapter. (Corrected the same day; see below.)
4. The remote catalog is separate from the library index, refreshed per
   provider with `observed_at`, and merged into `/v1/models`,
   `/v1/served-models` and the capability API with `execution_location` and
   `provider`. Ids include the provider and are never merged. Remote models
   have their own availability states.
5. Pricing comes only from the provider, with `observed_at` and `source`.
   No hardcoded price tables; optional when a provider gives none.
   (Corrected the same day; see below.)
6. One generic access policy for plugins (connectors included), the gateway
   endpoint, and keys or users of the endpoint. Community Tokens may share
   cloud models. It replaces per-plugin mechanisms, and refusals carry
   reasons.
7. Usage is metered per request, and owner-set limits per provider and per
   principal over a period keep cost from going over. Unknown cost is handled
   before the response. No flat limits.
8. Every remote call is attributed to the connection that made it, and
   reports break usage down by principal.
9. Remote execution is marked in the API and the GUI, with no third-party
   telemetry beyond the request.
10. Pumas reports what is reachable and what it can do; Pantograph or the
    client chooses. Pumas is a policy engine only for access and spend.

Corrections (2026-12-18):

11. **"Anthropic does provide an API price list."** A provider's prices come
    from the source its manifest declares: a field of its catalog API
    (OpenRouter) or its published price list (Anthropic, OpenAI, Gemini),
    refreshed and stamped with `source` and `observed_at`. Pumas never holds
    a hand-maintained price table; an owner-entered price is only an
    override or a fallback when the source cannot be read. Dollar budgets
    then work for Anthropic as for OpenRouter.
12. **"We do want to be able to connect to the Anthropic API, but we also
    need equal support for other providers."** No provider is privileged,
    and none is reached through another by default. There is one adapter per
    API family: OpenAI-compatible (OpenAI, OpenRouter and similar),
    Anthropic Messages, and Gemini. Direct Anthropic ships with OpenRouter
    and OpenAI in phase R4, and Gemini with them if its adapter fits.

## Owner decisions (2026-12-22)

13. **Ollama becomes a cloud provider.** The Ollama plugin becomes a remote
    provider for Ollama Cloud, and Pumas drops local Ollama inference in
    v0.10.0. llama.cpp covers local GGUF serving (section 11).
14. **Announced in v0.9.0.** The v0.9.0 release notes and the CHANGELOG
    announce that local Ollama inference is dropped in v0.10.0, and that from
    then on Ollama is supported for cloud models only (Ollama Cloud).

## Owner decisions (2026-12-24)

15. **A request may wait instead of being refused.** When a provider is rate
    limited, or running requests hold the remaining budget, a request may wait
    within its limit (section 7). This needs the request scheduler of the
    [gateway brief](../brief/unified-inference-gateway.md).
16. **An app may set a spend cap for itself.** The scopes, headers and rules in
    section 7 are proposed.

## Owner decisions (2026-12-25)

17. **Build it for v0.10.0.** Cloud models are told apart from local ones,
    their usage cost is tracked, and plugins connect to OpenRouter, Ollama
    Cloud and the AI labs' APIs.
18. **Community Tokens is a provider as well as a connector.** Pumas can use
    models that others share on the network, not only share its own
    ([Community Tokens as a provider](#community-tokens-as-a-provider)).

## Community Tokens as a provider

The network's gateway serves one OpenAI-compatible router over every shared
box, at `https://gateway.communitytokens.org/v1`, with a consumer key as
`Authorization: Bearer ctk_…`
([its ADR 0016](https://github.com/economyofwisdom/communitytokens.org/blob/main/docs/adr/0016-unified-gateway-router-and-gateway-subdomain.md)).
So it is one more manifest of the OpenAI-compatible family, with no adapter of
its own:

- **Its own id.** `community-tokens` is the connector that shares models, and
  one id has one kind. The provider takes a separate id. The GUI shows both
  under the one name, as "use" and "share".
- **Its own credential.** The consumer key is a provider credential
  (section 3). It is never the connector's box token or owner key.
- **The gateway is the owner's choice.** A person may choose another gateway
  of the network, so `baseUrl` is the default of an owner setting, under the
  same rule the connector uses for its server.
- **Free is a price.** Calls cost no money. The manifest declares that as its
  price source (`free`, section 5), so a cost budget admits them at zero
  instead of refusing them as unpriced. Usage is still metered.
- **No loop.** A model reached through this provider is never offered by the
  Community Tokens connector, whatever the grants say. The refusal gives that
  reason.
- **The notice says who reads it.** Prompts go through the network's gateway
  to a computer run by a stranger.

## Defaults used for the open questions

| Question | Default |
| --- | --- |
| 1. The owner's own budget | Optional. Without one, the GUI shows "no limit set" |
| 2. Keys on `/v1` | An owner setting, off by default |
| 3. Owner activity | Shared remote calls ignore it |
| 4. Owner prices | Allowed for any remote model, as an override or a fallback |
| 5. Cost units | A budget spans providers only when they share a unit |
| 6. Reservation size | The input bound is the smaller of the context window and the UTF-8 byte length of the whole serialized request, because a text token covers at least one byte. A request with media, or one that lets the provider add input (web search, server tools, stored conversations), uses the context window |
| 7. Accounts per provider | One |
| 8. Endpoint users | A label on keys |
| 9. `owned_by` | The provider id |
| 10. Ledger retention | Kept until the owner clears it or sets a retention. Days more than 35 days ago are kept as daily totals, and after 400 days without the app and group labels |
| 11. Facts the list does not give | Left absent. A cost budget admits a request only when it can be bounded, which question 6 allows for text with a stated `max_tokens` |
| 12. Ollama plugin id | `ollama-cloud`, shown as "Ollama" |
| 13. Ollama servings | Proposed for the owner to accept. Old profiles stay as refused records until the owner deletes them |
| 14. Ollama's files | Pumas offers to remove its own `ollama-versions`, with its size, and says where Ollama's store is. It deletes neither by itself |
| 15. Time-windowed prices | The peak price |

## Open questions for the owner

1. **The owner's own budget.** Non-owner principals need a budget to use a
   remote model. Should the owner's own remote use (unkeyed `/v1` and the
   GUI) also need one, or may it run with "no limit set" shown?
2. **Keys on `/v1`.** Unkeyed requests stay `owner` so existing clients keep
   working. Should there be an owner setting that requires an endpoint key on
   `/v1` and model operations, so local programs must identify themselves?
   Off by default?
3. **Owner activity and shared remote calls.** ADR 0017 pauses sharing while
   the owner is active, to protect local devices. A remote model uses no
   local device. Should shared remote calls ignore owner activity (proposed),
   or also yield, for example so the owner's calls meet the provider's rate
   limit first?
4. **Owner prices.** An owner-entered price is recorded with source `owner`
   and used as an override or as a fallback while a price list cannot be
   read. Should it also be allowed for a model whose source states no price
   at all, or only for models whose source normally prices them?
5. **Cost units.** OpenRouter reports cost in credits; other providers may
   report a currency. Should one budget span providers only when they share a
   unit (proposed), or should Pumas take an owner-set conversion?
6. **Reservation size.** Reserving against the full context window is safe
   but large. Should requests from non-owner principals to remote models be
   required to carry `max_tokens`, or should a principal's grant be able to
   set a maximum request size that narrows the bound?
   Small spend caps (section 7) make this matter more. Can Pumas prove a
   tighter input bound from the size of the prompt itself?
7. **Several accounts per provider.** v0.10.0 has one credential and
   connection per provider. Is a second (a personal and a shared OpenRouter
   key, for example) needed?
8. **Endpoint users.** Is a `user` label on keys enough, or should a user be
   a named principal that holds several keys and its own grants and budgets?
9. **`owned_by` for remote entries.** Proposed: the provider id, while local
   entries keep `"pumas"`. Or `"pumas"` for every entry?
10. **Ledger retention.** The ledger holds counts and costs, no content.
    Keep it until the owner clears it, or apply an owner-set retention? A group
    or app cap is only as complete as the records still kept.
11. **Model facts the list does not give.** OpenAI's model list has no
    modalities or context window, and the context window bounds the
    reservation. Should the OpenAI-compatible adapter read them from a
    source the provider publishes (as prices are read from its price list),
    or should such entries stay without them, so a cost budget refuses them
    until the owner states a context window?
12. **The Ollama plugin id.** The direction is that the Ollama plugin id
    carries over. Proposed: a new id, `ollama-cloud`, with the display name
    "Ollama", because `ollama` keys local state in every existing install
    and names a local runtime in discovery today (section 11). Or keep
    `ollama`, with a migration that first rewrites every persisted `ollama`
    reference?
13. **Migrating Ollama-served models.** Should the llama.cpp servings that
    replace Ollama's be created automatically on upgrade, or proposed for the
    owner to accept (proposed)? Once a model's servings have moved, should
    its old `ollama` profiles be removed, or kept as refused records until
    the owner deletes them?
14. **An install that has Ollama installed.** Pumas stops an Ollama it
    launched and never deletes Ollama's store. Should Pumas offer to remove
    its own `ollama-versions` directory (proposed: an owner action, shown
    with its size), and should it say where Ollama's store is and how large
    it is? A user who ran their own Ollama as an external profile loses that
    profile. Is a notice that names the removal enough?
15. **Time-windowed prices.** Ollama Cloud prices some models lower off-peak,
    a window stated in prose on its pricing page. Ollama does not document
    whether a request is charged by its start or end time, and gives no
    per-request cost. Proposed: reserve and compute at the peak price, which
    can overstate the cost and never understates it. Or read the window and
    use the off-peak price for a request admitted and finished inside it?
