# Model operations, contract version 1

This is the additive v0.8 HTTP contract. Existing `/v1` OpenAI-compatible
routes and model identities remain supported. Capability availability describes
the selected served model and exact runtime, not the mere presence of a loader.

The routes are `GET /v1/served-models` (discovery), `GET /v1/capabilities`
(one selected serving identity) and `POST /v1/model-operations` (typed finite
or streamed operations). Request IDs correlate responses; they do not authorize
retries or imply idempotency. Errors use fixed public codes and distinguish
`not_admitted` from an admitted operation whose outcome is `unknown`.
Unsupported or unqualified capabilities fail before provider admission. Never
replay generation after caller loss, transport failure, redirects, or ambiguous
provider completion.

Existing chat/completion `stream: true` requests progressively forward provider
SSE bytes. They retain the upstream transport and an admission permit until
body completion, failure, or disposal. The existing 32 MiB cumulative response
bound remains. There is no generation total, read, idle, or elapsed deadline.
Disconnect or body disposal closes transport. Server shutdown and exact
managed-session stop terminate header waiting and finite buffering immediately,
and terminate a streaming body when it is next polled. An unpolled or downstream
blocked body retains its transport and permit until polling or disposal; HTTP
shutdown also closes connections under the existing shutdown grace policy.
Closure requests cancellation without establishing provider cessation. A fault
after headers ends the body with a transport error, rather than a successful
terminal result.

## Compatibility rules

These rules apply to every route in this contract.

- **Responses grow additively.** Pumas may add response fields, capability
  descriptors, enum values (capabilities, formats, option names, availability
  reasons, error codes) and list entries within `contract_version` 1.
  Consumers must ignore fields and values they do not use and must not reject
  a response because it contains them. A consumer that only uses
  `text_embedding` keeps working when Pumas adds a new capability.
- **Existing operations do not change.** Changing the meaning, required fields
  or result shape of an existing operation requires a new `contract_version`.
  Pumas then advertises both versions in `supported_contract_versions` for an
  announced overlap.
- **Requests stay closed.** Pumas rejects unknown request fields, so a typo is
  reported instead of silently ignored.

## Models at cloud providers

A model of a cloud provider the owner turned on
([ADR 0018](../adr/0018-remote-providers-access-policy.md)) is listed like a
served model, only to callers the owner granted it. A fresh install grants
none, not even to the owner. A caller that is not the owner also needs a
[budget](#cost-and-limits) that covers it.

- Its id is `<provider id>:<the provider's model id>`, split at the first `:`.
  A served alias cannot begin with a provider's id and `:`. Its `profile` is
  the provider's id and is never required.
- Every entry of `/v1/served-models` and `/v1/capabilities` has
  `execution_location`: `local`, or `remote` when the work runs at a cloud
  provider or at an external profile's server on another machine. Every entry
  in the `data` of `/v1/models`, and each cloud model in its `unavailable`,
  has it too, with `provider`; an ID whose profiles differ in one of them
  omits it.
- `load_state` is `remote`. `remote` holds the provider's name and `state`
  (`reachable`, `missing_credential`, `rate_limited` with `retry_at`,
  `provider_error`, `unknown`), the model's lifecycle, and when (`observed_at`)
  and where (`source`) its facts were read.
- `pricing` holds what the provider charges: exact decimal amounts per
  `per` units, each with its condition, plus the source and `observed_at`.
  `stale_reason`, or `old` on one price, marks a price that could not be read
  again. Without a price, `pricing_reason` says why. `pricing.source` `free`
  means that the provider charges nothing.
- `capabilities` and `modalities` hold what the provider states of the model:
  the work it names, or else what follows from its modalities. For a provider
  that states nothing, `remote.capabilities_stated` is false and `capabilities`
  are those of the provider's endpoints; it refuses what the model cannot do.
  Work that Pumas has no adapter for is `unsupported_adapter`.
- In `/v1/models` a model whose provider has no accepted API key or asked to
  wait, for all its models or this one, or that is retired, is in
  `unavailable` with the code `missing_credential`, `rate_limited` or
  `retired`. Its capabilities are unavailable for the same reason. A provider that asked to wait without
  saying how long does not count: the next request can find out.
- Reasons for an endpoint key name the state only. How the owner's API key is
  set up is told to the owner.

A request goes to the provider's own API and comes back in the form of the
route it was made on, also when it is streamed. `/v1/chat/completions` works
for every provider. `/v1/completions`, `/v1/embeddings` and
`/v1/images/generations` work where the provider has them, and take the
provider's own fields. The typed operations are `chat_generation`,
`image_to_text`, `text_embedding` and `image_generation`; an image result has no
`seed`. Connectors cannot use cloud models.

- Pumas sends a request once. It never sends it again, or to another model or
  provider, because the first may have been charged. An error carries
  `x-should-retry: false`, which the official OpenAI and Anthropic clients
  follow, unless `Retry-After` says when to ask again.
- A field that a provider has no place for is refused with its name, unless it
  asks for nothing (`n: 1`). A field Pumas does not know can be sent only by the
  owner, and leaves the cost without a bound. Fields that choose another model
  (`models`, `route`, `preset`) are always refused.
- `rate_limited` (429): the provider asked Pumas to wait. `Retry-After` says how
  long. Until then Pumas sends the provider nothing, or nothing for this model
  when the provider said that only its limit was reached. `/v1/models` shows
  which models are `rate_limited`.
- A stream that breaks off ends with an `error` event and without `[DONE]`.
- The provider's own message is shown to the owner only, without the API key.

### Cost and limits

The most a request can cost is known before it is sent: its size, and the
output limit it states or the model has, times the number of answers it asks
for, at the prices in `pricing`. When that does not fit a budget that covers
the request, it is refused with 402 `budget_exceeded`. The message says which
budget, what is left and when it resets; a caller other than the owner is not
told what others spent. A request whose cost has no bound, because a price or a
limit is not stated, does not fit a budget in dollars. One for which the
provider can search the web or use other tools of its own fits no budget in
dollars or tokens. Setting `max_tokens` lowers what a request needs.

A caller can also cap its own spending. A cap only tightens: it admits nothing
that a budget refuses. An invalid cap refuses the request (`invalid_request`).
Local models cost nothing, so caps do not concern them.

| Header | Limits |
| --- | --- |
| `X-Pumas-Max-Cost: 0.50` | this request, in US dollars |
| `X-Pumas-Group-Max-Cost: 2.00` | everything recorded under the request's `X-Pumas-Group` |
| `X-Pumas-App-Max-Cost: 5.00; period=day` | everything recorded under its `X-Pumas-App` in the `day`, `week` or `month` |

## Models that are not loaded

By default a request for a local model that is not loaded is refused. The owner
of a Pumas can turn on loading on demand
([ADR 0021](../adr/0021-request-scheduler.md)). A request for a library model then
waits while Pumas loads it, on every route that names a model. `GET /v1/models`
also lists the models that ran before, with `"loaded": false`.

| Header | Meaning |
| --- | --- |
| `X-Pumas-Max-Wait: 90` | wait at most so many seconds, less than the owner allows |
| `X-Pumas-Load: never` | do not wait: a model that is not loaded, is being unloaded or makes way for another one (see below) is refused at once |
| `X-Pumas-Priority: interactive` | somebody waits for the answer. Also `normal`, the default, and `background`, which lets others go first. An endpoint key gets at most `normal` unless the owner allows it more; the response names the one that was used |

A response to a request that waited has `X-Pumas-Waited-Ms`, and
`X-Pumas-Loaded: true` when a load was what it waited for. Nothing is sent before
the wait is over, also for a stream. A request whose model cannot be loaded for it,
because it may not cause a load or the model's drive is away, waits only while the
model is being unloaded, and runs if the model stays after all. When the drive is
away and the model only makes way for another one (see below), the request waits its
turn, and is refused with that reason once the model is gone.

Waiting requests take turns: the highest priority first, then the caller that was
served longest ago, then in the order they came. `X-Pumas-App` tells the apps of
one caller apart. A request can also have to wait for a model that is loaded, when
that one makes way for a model that others have waited for long enough, or that a
higher priority asks for. An endpoint key that may not have models loaded is
refused then (`access_denied`).

| Code | Status | Meaning |
| --- | --- | --- |
| `queue_full` | 503 | too many requests wait, in all or from this caller; see `Retry-After` |
| `wait_expired` | 503 | the longest wait is over; see `Retry-After`. A load that began goes on, and a later request uses it |
| `model_does_not_fit` | 503 | there is too little free memory, or its runtime profile holds another model |
| `load_failed` | 502 | the runtime could not load it; the message says why |
| `load_outcome_unknown` | 502 | the runtime fell silent, or did not confirm that a stopped load ended, so nobody knows whether it was loaded. It can be asked for again when the runtime tells, or when the owner started it by hand or stopped its runtime profile |
| `cancelled` | 503 | the owner or the caller cancelled the request, or Pumas quits |

All but the first two carry `x-should-retry: false`. Pumas never repeats a load by
itself and never moves a request to another model. A model whose files cannot be
read, because its drive is away or it is being moved, is `capability_unavailable`
with that reason. An endpoint key needs the owner's leave to have models loaded;
without it the answer is `access_denied`. Calls from a connector never load
anything.

`GET /scheduler/status`, on the local address only, says what is loading, what
runs and which requests wait. The owner sees all requests, an endpoint key its
own. `DELETE /scheduler/requests/{id}` cancels one that waits.

When the owner unloads a model (`unserve_model`), running requests finish first and
new ones are treated as for a model that is not loaded. The owner can also force the
unload, which ends the running requests. A stream of an OpenAI route then closes with
an `error` event whose code is `cancelled`. Any other request fails with status 502,
on `POST /v1/model-operations` with `transport_lost` and the outcome `unknown`. The
message names this as a possible reason.

When memory is needed, Pumas unloads a model that it loaded for a request and that
nobody uses, least recently used first. The status says of each loaded model why it
is kept (`kept`): it is `pinned`, `started_by_owner`, `in_use` or `leased`. A key
sees the count of its own requests only, but `in_use` also when someone else uses
the model. Two more local routes help an app to plan:

| Route | Meaning |
| --- | --- |
| `POST /scheduler/preview` with `{"model", "profile"?}` | what a request for the model would take now: whether it is `loaded`, which models it `unloads`, which it `waits_for`, or its `refusal`; how long its load took the last time; and how many requests are `waiting`, of a key only its own. Nothing is held for the caller. A model the caller may not use is `null`. For a cloud model, `cloud` has `most_cost` in `currency` for the longest prompt and answer (`input_tokens`, `max_tokens`; absent: as long as the model allows), or why that has no bound in `cost_unknown`, and `closed_ms` while the provider wants to be left alone |
| `POST /scheduler/leases` with `{"model", "profile"?, "seconds"?}` | keep a loaded model loaded, at most as long as the owner allows. Asking again renews the lease; `DELETE /scheduler/leases/{id}` ends it. A key needs the owner's leave to have models loaded |

## Request grammar

`POST /v1/model-operations` has one request shape:

| Field | Required | Meaning |
| --- | --- | --- |
| `contract_version` | yes | `1` |
| `request_id` | yes | Caller correlation ID, 1–128 of `A-Za-z0-9-_.:`. Echoed in every response. |
| `model` | yes | Served model alias. |
| `profile` | no | Exact serving profile; needed only when the alias is served by more than one profile. |
| `input` | yes | Tagged by `kind`: `text`, `text_batch`, `messages`, `image_messages`, `image`, `content_batch`, `decision`, `rerank`, `prompt`, or the reserved `audio`. |
| `output` | yes | `text`, `embeddings_float32`, `png_base64`, `decisions`, `relevance_scores`, `video_artifact`, `mesh_artifact`, `pcm_s16le`, `pcm_f32le` (speech), or the reserved `labels`. |
| `capability` | no | Selects one capability explicitly. |
| `semantic_task` | no | Narrows resolution to one semantic task. |
| `options` | no | Tagged options; defaults apply per capability. `image_generation` requires width and height. |
| `stream` | no | `true` for streamed text generation. |

Pumas resolves the operation from the selected model's current capability
descriptors, the input kind and the output. `capability` and `semantic_task`
narrow that resolution and must agree with the input and output. When several
available capabilities accept the same request, Pumas returns
`ambiguous_operation` and the caller adds `capability`. Message content may be
a string or a list of `text`/`image` parts; `image_messages` is the same
messages-with-parts shape.

## Errors

Every error response has the same shape:

```json
{
  "contract_version": 1,
  "request_id": "example:1",
  "error": {
    "code": "invalid_request",
    "outcome": "not_admitted",
    "message": "request does not match the contract: unknown field `optoins` ..."
  }
}
```

- `code` is the stable value consumers branch on.
- `outcome` is `not_admitted` (no provider effect happened) or `unknown` (the
  provider received the operation and its result cannot be established).
- `message` is a human-readable reason for the caller or operator. It names
  the field, limit, model, unavailable capability reason, or the provider's own
  reported reason. Credential-shaped text is redacted. Its wording may change;
  do not parse it. When the engine that ran the request stopped by itself, the
  message says so, and that it ran out of GPU memory if its own output did. It
  holds no local path and none of that output. The model must be loaded again
  before the next request.
- `request_id` is the caller's ID whenever the body was JSON with a valid
  `request_id`, including schema rejections; otherwise it is `null`.

The HTTP status matches the code: `invalid_request`, `unsupported_contract` →
400; `unauthenticated` → 401; `budget_exceeded` → 402; `access_denied` → 403; `model_not_found` → 404;
`ambiguous_model`, `ambiguous_operation` → 409; `request_limit` → 413; `unsupported_modality` → 422; `rate_limited` → 429; `capability_unavailable`
→ 503; `provider_failure`, `invalid_provider_result`, `response_limit`,
`transport_lost` → 502.

## Authentication and access

A request without an endpoint key runs as the owner of this Pumas, who may use
every local model. The owner can also make endpoint keys, each limited to the
models and operations it is granted
([ADR 0018](../adr/0018-remote-providers-access-policy.md), section 6). A
caller sends its key as `Authorization: Bearer <key>` on any `/v1` route.

- An endpoint key starts with `pumas_`. A bearer token without a word that
  starts so, such as the placeholder many OpenAI clients send, is not one and is
  ignored.
- `unauthenticated`: the key is unknown, incomplete, not sent as
  `Bearer <key>`, rotated or revoked, or the owner requires a key and the
  request has none. Such a request never runs as the owner. The response carries `WWW-Authenticate: Bearer`.
- `access_denied`: the caller may not use the model, or not for this
  operation. The message says which. A caller that is not the owner gets the
  same answer for a model that is not served, where the owner gets
  `model_not_found`.
  Retrying does not help; the owner of this Pumas decides it.
- `capability_unavailable`: also when Pumas cannot check the key now, for
  example because the OS keychain is locked.
- Discovery (`/v1/served-models`, `/v1/models`, `/v1/capabilities`) lists only
  the models and capabilities the caller may use. A request that names another
  model is refused; Pumas never substitutes one.
- A key lists, reads and deletes only the generated artifacts it made
  (`principal` in the artifact's record). One artifact can still be read
  without a key by its id, also when the owner requires keys: the id is a
  random 128-bit value that only its maker and the owner are given.
- The OpenAI-compatible routes use the same codes and statuses in their own
  error shape: `{"error": {"message", "type": "pumas_error", "code"}}`.
- An endpoint key is refused with 403 on `/rpc` and `/events/*`.

### Over the network

The owner can open these routes to containers and other computers
([ADR 0020](../adr/0020-network-model-endpoint.md)). There:

- Every request needs an endpoint key, also to read an artifact by its id.
- `Host` must be the listener's address or one of its names, and a request with
  an `Origin` header is refused (403).
- A body may hold only the fields Pumas lists for the route; another one is
  refused with its name (400). Media must be in the request, never a URL or a
  path.
- Pumas decodes each picture and recording itself and gives the runtime a PNG or
  a WAV that it wrote. A picture of more than 4096 pixels a side or 4,194,304 in
  all is scaled down, and its mask alike. It loses its colour profile, so one in a
  wide colour space, as some phones take, looks slightly paler to the model. A file
  it cannot read, or not within 60 seconds, is refused with the reason (400), and
  so is video. So is a lossless WebP that needs more memory than there is for it.
  Waiting as long for the files of other requests ends in 503 with `Retry-After`.
  Requests for a cloud model follow the provider's rules instead.
- The number of requests at once is lower, in total and for each key: 503 with
  `Retry-After`.

When a runtime refuses a chat, completion, embedding or rerank request, its own
reason is the answer's message. For every caller but the owner, each path in it
reads `[path]`.

### Through a connector

A connector such as Community Tokens brings requests of other people for chat,
images, speech and transcriptions with the models the owner shares. Their clients
add fields of their own, so for a local model:

- Only the fields Pumas lists for the route reach the runtime. An unknown field is
  left out, at the top level, in a message and in any other object, and the caller
  is not told.
- A field is refused with its name (400, `field_not_allowed`) when the answer
  would be another one without it: media where the route takes none; `n` other
  than 1; for a chat `format`, `json_schema`, `structured_outputs`, `guided_json`,
  `guided_choice`, `guided_grammar` and `guided_regex` (send `response_format` or
  `grammar`); for an image `negative_prompt`, `steps`, `num_inference_steps`,
  `guidance`, `guidance_scale`, `cfg_scale`, `sampler`, `scheduler`, `strength`,
  `quality` and `style`; for speech `instructions` and `language`. One that is
  empty or `"auto"` is left out.
- An image's `size`, such as `"512x768"`, is read as
  [everywhere else](image-generation.md). It may have up to 32 characters.
- An image request that the route would refuse, for example without a width and
  height or with a `size` that contradicts them, is refused with that reason (400,
  `field_not_allowed`).
- Of any other failure the caller learns the status and `call_failed`, not the
  reason, which can name something local. The message advises to retry only when
  that can help: not for 400, 413, 415 and 422.
- Of Ollama's `options`, those that shape the answer are kept. Those that say how
  a model is loaded, such as `num_ctx`, are left out.
- `repeat_last_n` and `dry_penalty_last_n` are lowered to the model's context, or
  to 131,072 tokens when that is not known. -1 stands for the whole context: it
  is passed on as the length of the context, or left out when that is not known,
  and stays as it is in Ollama's `options`.
  `top_logprobs` may be up to 20. `samplers` and `dry_sequence_breakers` may hold
  up to 32 names.
- The rules for media are those of the network, with places and memory of its own.

## Usage records

Pumas records each request that runs a model, on every `/v1` route and over
JSON-RPC, in a ledger that only the owner reads
([ADR 0018](../adr/0018-remote-providers-access-policy.md), section 7). A
record holds who asked, the model, the operation, times, how it ended and the
usage that the response reported. It holds no prompt, file or answer text.

A caller may say which app and which group a request belongs to. These labels
are for the owner's reports only; Pumas does not check them, and they change
nothing about access.

| Header | Value |
| --- | --- |
| `X-Pumas-App` | one line of UTF-8 text, up to 128 characters |
| `X-Pumas-Group` | one line of UTF-8 text, up to 128 characters |

A value that is not such a line is left out of the record; the request runs.

## Endpoints

`GET /v1/served-models` is the discovery entry point. It returns
`supported_contract_versions`, the byte bounds, and `models`: one entry per
served (model, profile) pair with `model` (the alias to send), `profile`,
`model_id` (library identifier), `provider`, `load_state`, optional
`context_tokens`, `profile_required` (the alias is served by more than one
profile, so requests must name `profile`), optional `license`, `modalities` (see
[Modalities](#modalities)), and `capabilities` (the same descriptors as
below). `license` is what the library records for the model's files:
`declared` (the publisher's declaration as recorded, for example `mit`, or
`other` when the model card states the terms; a placeholder the library
records while the license is unknown, such as `license_unknown`, is not a
declaration, and `license` is omitted when nothing declares one), and `license_file` and
`model_card_file` (paths inside the model's directory) when the library
stores them. Pumas downloads weights for its user and does not
redistribute them; the terms are the publisher's, and the consumer decides
whether its use complies. Consumers select models from this list instead of
configuring aliases or profiles by hand. `/v1/models` remains the
OpenAI-compatible list: each ID appears once, with its `profiles`, and
`data` holds only models a request can be routed to now. A loaded model
that cannot be routed now (its llama.cpp router's model observation is
reconnecting or uncertain, or its Torch runtime is not ready) is left out of
`data` and listed in the additive `unavailable` array as
`{"id", "profiles", "code", "reason"}`, so one lost runtime never hides the
others. `unavailable` has one entry per ID and profile, each with its own
reason, so an ID served by several profiles may appear more than once.
`unavailable` is absent when every loaded model is routable. Only when
nothing can be routed while a router observation reconnects does the list
answer `503` `endpoint_unavailable` with `Retry-After`. An OpenAI-compatible
request for a model its llama.cpp router cannot route now is refused `503`
`endpoint_unavailable` with the same reason; it carries `Retry-After` only
while the router's observation reconnects (not for an uncertain catalog,
which needs its runtime profile restarted). `/v1/capabilities` and
`/v1/model-operations` refuse it `503` `capability_unavailable` with
`<model> cannot be routed now: <the same reason>`, without `Retry-After`.

Each `/v1/models` entry keeps OpenAI's `id`, `object`, `created` and
`owned_by` (`"pumas"`) and adds what serves the model and what it can do,
each field omitted when unknown:

| Field | Meaning |
| --- | --- |
| `engine` | `{"name", "version"}`: the runtime serving the model as its provider names it (`llama.cpp`, `ONNX Runtime`, `Basalt`, `Torch`, `trellis.cpp`, `Strata`, `stable-diffusion.cpp`) and the installed runtime version the serving instance was launched from. Each is at most 64 bytes; a longer value is omitted, not cut. `version` is omitted when Pumas did not launch the instance or does not know it. |
| `capabilities` | The OpenAI chat and media endpoints the model can be called through now, using only these names: `chat` (`/v1/chat/completions`), `images` (`/v1/images/generations`), `transcriptions` (`/v1/audio/transcriptions`) and `speech` (`/v1/audio/speech`). They are the capabilities this contract reports `available` for the model, whose endpoint this gateway serves for its provider. `videos` is reserved for an OpenAI video route, which this gateway does not have. `capabilities` also holds the work label of each available capability, from one closed vocabulary that is the same on every runtime: `image_generation`, `video_generation`, `audio_transcription`, `speech_generation`, `text_embedding`, `rerank` and `mesh_generation` (trellis.cpp), each the capability's name in this contract. A capability is available when the model declares the work (its modalities or task) and the serving runtime's provider manifest declares the serving task (`get_runtime_providers` `serving_tasks`: `image_generation`, `video_generation`, `speech_generation`, `speech_recognition`, `embedding`, `reranking`), so any runtime that serves a speech or video model reports the same label. A Torch model's entry keeps its slot's label first, as before; see [image generation](image-generation.md). |
| `operations` | Every other capability available now, by its name in this contract, such as `text_generation`, `text_embedding`, `rerank`, `mesh_generation`, `video_generation` or `decision`. Each can be called through `POST /v1/model-operations`, and the text ones also through their OpenAI endpoint. A work label in `capabilities` is listed here too when the capability has no endpoint name, so `operations` reads the same on every runtime. Models are described at once; each runtime status probe is bounded by its own budget and then answered from the session's last answer, so the list waits at most as long as `/v1/capabilities` does for its slowest model. |
| `context_length` | The context window in tokens, as an integer, that the model is served with: the context size its serving was launched with, which is what `context_tokens` reports here. Omitted when the serving does not set one (the runtime's own default applies). |
| `device` | Where the model runs: `cpu`, or the GPU kind (`cuda`, `rocm`, `vulkan`, `metal`, `sycl` or `opencl`). It is `cpu` when the serving's device mode is CPU on llama.cpp (launched with `--device none` and `--n-gpu-layers 0`, so no backend, Vulkan, Metal, SYCL or OpenCL included, can offload), Torch or ONNX Runtime. A GPU, hybrid or specific-device serving that offloads layers (a hybrid one with a layer count set) reports the kind its device ID names (`cuda:0`), else the only GPU backend its llama.cpp runtime build carries. Omitted when unknown (auto placement, zero offloaded layers, hybrid with no layer count, no or several GPU backends found, or nothing names the device). An empty backend scan never yields `cpu`: Pumas installs official release archives with separate backend libraries, so preset seeding treats an empty scan as CPU-only (never seeding a GPU preset that cannot run), but only a confirmed CPU launch reports `cpu` here; Pumas never guesses. Community Tokens' ct-agent leaves the host GPU off the box card when every shared model is `cpu`. |

An entry for an ID served by several profiles states only what is true of
all of them: `engine` loses its `version`, or is omitted, when they differ;
`context_length` and `device` are omitted when they differ; `capabilities` and
`operations` keep only the names every profile has, and are omitted when
none is shared.

Every response from the Pumas HTTP listener, the gateway included, carries
`Server: Pumas/<version>`, where `<version>` is the release of the
`pumas-rpc` server. A response a runtime produced carries it too, because
Pumas is the server the client reached.

An OpenAI-compatible answer names the model by the ID the request used (the
`id` `/v1/models` lists), as OpenAI-compatible servers echo it, not by the
runtime's own name for it (a library ID or file path). For a proxied runtime
the gateway rewrites the top-level `model` of a JSON object answer, and of
each streamed `data:` event; every other field keeps its bytes and order.

`GET /v1/capabilities?model=<served-alias>&profile=<optional-exact-profile>`
requires an explicitly selected serving identity. It returns
`supported_contract_versions`, `model`, `profile`, `max_request_bytes`,
`max_response_bytes`, `max_stream_event_bytes`, optional `context_tokens`,
optional `license`, `modalities`, and `capabilities`. Each capability
has `capability`, `semantic_task`, `input_formats`, `output_formats`,
`input_modalities`, `output_modalities`, `streaming`, `availability`, and
`option_bounds`. Availability is tagged as
`{"state":"available"}` or `{"state":"unavailable","reason":"...","detail":"..."}`,
where `reason` is the code callers branch on and `detail` (added later, so
absent from older servers) says it in words for people.
An option bound may add `default`, the value the runtime uses when the
option is omitted, when the adapter declares one (a loaded video pipeline's
own width, height, frames and frame rate). A descriptor may add
`option_choices`: options that take one of a set of named values, each
`{"option", "values", "default"?}` with the values the serving adapter
accepts (trellis.cpp's `background_removal`, `uv_unwrap` and
`texture_format`; stable-diffusion.cpp's `sampling_method` and `scheduler`).
Both are additive: consumers that do not read them see the
same contract.
Explicit source-task evidence takes precedence over broad modality signatures.
Availability requires both compatible semantics and the selected runtime's
actual adapter/readiness checks. It is a current observation; admission checks
the same serving identity again before handing work to a provider.

The implemented capabilities are `chat_generation`, `text_generation`,
`text_embedding`, `image_generation`, `image_to_text`, `multimodal_embedding`,
`decision`, `rerank`, `audio_transcription` and `speech_generation`. Vision-language models (`image-text-to-text`) offer chat,
text generation and image-to-text where the provider supports each operation.
Non-text input for llama.cpp needs an active session (dedicated or router)
with the model's projector loaded. Basalt provides chat and reports whether
the loaded pack supports image input. A model with no
recorded task is described by its runtime: when llama.cpp publishes the
model's architecture and it declares text output, the model offers chat and
text generation, and image-to-text if it declares image input.
`decision` is offered only when llama.cpp reports the model as a native
decision model (`decisions` output modality); such models offer no text
generation. `rerank` is offered for models recorded as rerankers
(`text-ranking`) served by llama.cpp, by ONNX Runtime (cross-encoder graphs
with a single relevance logit) or by Torch; serving refuses a reranker GGUF
without a ranking head (`cls.output.weight`). Torch serves text embedders and
rerankers from local Safetensors packages when its runtime advertises the
`text_embedding`/`rerank` capabilities (an install with Transformers and
Jinja): what it computes comes from the model's recorded sentence-transformers
declarations (causal `LogitScore` scoring under the declared template,
sequence-classifier logits otherwise, declared pooling and normalization for
embedders), and an architecture the installed Transformers does not know is
refused at load with the runtime's reason. Torch applies the Dense and
LayerNorm modules an embedder declares after pooling, from the weights in the
model's package; a declared module it does not implement is refused at load
with the reason. ONNX Runtime embeddings of such a model read the pooled
`sentence_embedding` output the graph computes them into; a graph without one
is refused. Torch and ONNX Runtime rerank scores are the model's logit under
its declared activation (`Sigmoid` or `Identity`; raw logits when none is
declared; another activation is refused at load). llama.cpp returns its
ranking head's output whatever the declared activation: the raw logit of a
classifier head, and for a derived head the value described below. Scores
order documents the same way on every runtime but compare in value only
within one runtime. A causal-LM reranker GGUF without a ranking head can
be given a head by the `gguf_to_ranking_gguf` conversion
([ADR 0006](../adr/0006-derived-ranking-heads.md)); its scores are
`σ(ℓ_true − ℓ_false)` (or `σ(ℓ_true)` for a one-token contract), which orders
documents as the model's reference scorer does. llama.cpp computes that in
float32, so scores above a logit of about 16 saturate at 0.99999988 and tie,
keeping document order; ADR 0006 records why this is accepted. `audio_transcription` and
`speech_generation` are described in [Speech](#speech).
`audio_classification` is reserved and unavailable. `video_generation` and
`mesh_generation` are described under [Modalities](#modalities). Build/protocol identity is reported by
`pumas-rpc --build-info`; these endpoints define no competing identity type.

For example, a finite text operation is:

```json
{
  "contract_version": 1,
  "request_id": "example:1",
  "model": "served-alias",
  "profile": "optional-exact-profile",
  "capability": "text_generation",
  "input": {"kind": "text", "text": "Hello"},
  "output": "text",
  "options": {"kind": "text_generation", "max_tokens": 32},
  "stream": false
}
```

`profile` may be omitted when selection is unambiguous. All request records and
tagged options reject unknown fields. `request_id` is 1–128 ASCII letters,
digits, or `-_.:`; `model` is a nonempty, trimmed serving alias of at most 256
bytes with no control characters. Request and response bounds are 32 MiB.

Capability inputs and outputs:

| Capability | Input `kind` | Output | Options `kind` |
| --- | --- | --- | --- |
| `chat_generation` | `messages` (or `text`, sent as one user message), with image and audio parts where declared | `text` | `text_generation` |
| `text_generation` | `text` | `text` | `text_generation` |
| `text_embedding` | `text` or `text_batch` | `embeddings_float32` | `embeddings` |
| `multimodal_embedding` | `image` or `content_batch` (text, image and declared audio parts) | `embeddings_float32` | `embeddings` |
| `image_generation` | `text`, or `prompt` with text and one image where declared (editing), and its mask where declared | `png_base64` | `image_generation` |
| `image_to_text` | `image`, `image_messages`, or `messages` with image (not audio) parts | `text` | `text_generation` |
| `decision` | `decision` | `decisions` | `decision` (optional) |
| `rerank` | `rerank` | `relevance_scores` | `rerank` (optional) |
| `audio_transcription` | `audio` | `text` | `audio` (optional) |
| `speech_generation` | `text` | `pcm_s16le` or `pcm_f32le` | `speech` (optional) |
| `video_generation` | `text`, or `prompt` with text and image parts where declared | `video_artifact` | `video_generation` |
| `mesh_generation` | `image` | `mesh_artifact` | `mesh_generation` (optional) |

Limits come from the serving runtime, not from Pumas. Each descriptor's
`option_bounds` reports them: `max_tokens` is bounded by the served context
window when the runtime reports one. Text options are optional positive
`max_tokens`, `temperature` in [0, 2], and `top_p` in [0, 1]. Embedding options
accept optional positive `dimensions`; when the provider ignores it (such as
llama.cpp), Pumas keeps the leading values and renormalizes (Matryoshka
truncation), and a request for more dimensions than the model produces fails.
ONNX Runtime pools and normalizes embeddings as the model's recorded
sentence-transformers declarations say (mean, CLS, last token or max; see
[ADR 0007](../adr/0007-model-declarations.md)); a model with none recorded is
mean-pooled and L2-normalized. Embeddings holding NaN or infinity, such as an fp16 graph whose
activations overflow on one device, are refused with that reason instead of
being returned. A served ONNX model computes either embeddings
or rerank scores, chosen from its record when it is served, and the other
capability is unavailable. ONNX rerank scores are the cross-encoder's raw
logits; its descriptor reports the document (`input_count`), character and
per-pair token (`input_tokens`) limits.
The in-process ONNX adapter has fixed batch, length and dimension limits,
which its descriptor reports, plus the loaded model's own per-input token
limit (`input_tokens`, including special tokens) when the model config declares
`max_position_embeddings` or `n_positions`; an input over it is refused with
the limit named. Proxied providers enforce their own context and
batch limits and their reported reason reaches the caller. Image inputs share
decode-safety bounds (8 MiB per image and 16 MiB per request, 4 images, 4096 px
per side, 4 megapixels per image; `image_messages` also 128 messages and 128
content parts). Image-bearing descriptors advertise them in `option_bounds`
(`image_bytes`, `total_image_bytes`, `image_count`, `image_pixels`, `width`,
`height`, `message_count`, `content_parts`), and a `request_limit` refusal
names the bound and the request's value. The Torch image adapter bounds prompts at 4,000 characters and
validates its supported dimensions and the returned PNG.

`content_batch` is `{"kind":"content_batch","items":[{"parts":[...]}]}`: each
item's `text` and `image` parts produce one vector, in the same space as the
model's text embeddings. Task prefixes recommended by a model (for example
EmbeddingGemma's `task: search result | query: `) are part of the caller's text.

`decision` input is `{"kind":"decision","state":...,"questions":{...},
"images":[...],"audio":[...]}`; `images` and `audio` are optional, and `audio`
holds clips in the [audio part](#modalities) shape without `kind`. `state` is a string or any JSON value. Each question has
`type` (`choice`, `score` or `noul`), `instructions`, and `criteria`: an
object of option to description (or `null`) for `choice`, a list of level
descriptions (lowest first) for `score`, and optional `true`/`false`
descriptions for `noul`. Option and level counts are model limits reported by
the runtime. The result is `{"kind":"decisions","answers":{...},
"input_tokens":...}`; each answer has the question's `type`: `choice` with
`choice`, `probabilities` and `confidence`; `score` with `score` (a
probability-weighted level index), `legend`, `probabilities` and
`confidence`; `noul` with `noul`, the probability that the answer is true.
Probabilities are scaled by the model's stored temperatures and are not
calibrated for any particular data.

`rerank` input is `{"kind":"rerank","query":"...","documents":["...",...]}`;
the query and every document must be nonblank. Options are
`{"kind":"rerank","top_n":N}` with optional positive `top_n`. The result is
`{"kind":"relevance_scores","results":[{"index":...,"relevance_score":...}],
"input_tokens":...}`, ordered most relevant first (ties keep document order)
and cut to `top_n`. `index` is the document's position in `documents`.
Pumas checks that the provider scored every document exactly once with a
finite score. Scores are on the model's own scale and comparable only within
one model. Document count and query-document length are runtime limits: a
pair longer than the session's micro-batch is refused with the runtime's
reason. The same served reranker answers the Jina/Cohere-style
`POST /v1/rerank` route (`model`, `query`, `documents`, optional `top_n`),
which is proxied unchanged.

A finite success has `contract_version`, the original `request_id`, and a
tagged `result`: `text` with `text` and `finish_reason`; `embeddings` with finite
float32 `vectors`; `image` with `png_base64`, `seed` and, for a masked edit,
[`kept_area`](#masks); `decisions` as above;
`relevance_scores` as above; or `audio`, the [audio primitive](#speech). Only recognized text
finish reasons (`stop`, `length`, `content_filter`) are accepted. The projection
checks a single text choice, embedding count/index/dimension coherence, and
rejects incoherent provider results. Provider envelopes and internal errors are
not exposed.

For Basalt, a normal stop or token-limit finish without visible answer text
returns an empty `text` string with the reported finish reason. The typed
response omits reasoning.

Errors follow [Errors](#errors). A request ID is never forwarded as a provider
idempotency key, and generation is never replayed.

Only text generation accepts `stream: true`. SSE names are `started`, `delta`,
`completed`, and `failed`; JSON `data` records include the matching `kind` and
original `request_id`. `started` also includes contract version, capability,
model, and exact profile. `delta` contains text. `completed` contains the
recognized finish reason. `failed` contains the fixed error/outcome record.
Completion requires a coherent provider terminal choice, `[DONE]`, and clean
HTTP body EOF. Truncation, malformed events, transport failure, or a missing
terminal cannot become successful completion. Incremental UTF-8, CRLF, SSE
comments, and multiline data are handled within a 256 KiB event bound and the
32 MiB cumulative bound. Buffered projected events still observe cancellation
on each downstream body poll. A silent or hung provider has no invented idle or
drain deadline; disposing the body closes the retained transport.

## Modalities

A modality is a primitive kind of content or result: `text`, `image`,
`audio`, `video` and `mesh` (a glTF 2.0 binary 3D asset) for content, `json`
for structured results (decisions, rankings) and `vector` for embeddings. Each served model's `modalities` is
`{"input":[...],"output":[...]}` as its runtime declares it; for llama.cpp
that is `/v1/models` `architecture` (from the GGUF and its projector), with
embedders reported as producing `vector` and rerankers and decision models
as producing `json`. Other providers report a fixed set. This is a runtime
declaration, not attestation of model bytes or quality. An empty
declaration means the runtime has not answered; the affected capabilities
are unavailable for that reason.

Each descriptor's `input_modalities` is what its protocol can carry
intersected with the model's declared inputs, and `output_modalities` is what
it produces. Requests compose parts freely within those sets. A part in a
modality no available capability accepts is refused with
`unsupported_modality`, naming what each capability accepts. An unavailable
capability keeps its availability reason instead.

Image parts are described above. An audio part is
`{"kind":"audio","encoding":"pcm_s16le"|"pcm_f32le","sample_rate_hz":...,
"channels":1|2,"sample_count":...,"data_base64":"..."}`: raw little-endian
PCM, 8–192 kHz, one or two channels, at most 30 seconds, with `data_base64`
exactly `sample_count × channels × sample size` bytes in canonical padded
base64. Float samples must be finite and in [-1, 1]. A request holds at most
4 clips and 16 MiB of audio; descriptors that declare audio advertise these
as `audio_count`, `total_audio_bytes`, `audio_seconds` and `sample_rate`.
Pumas wraps the declared PCM in a WAV header for the runtime. Audio parts
are accepted in user messages only.

Any audio input, part or clip may instead be an audio file:
`{"kind":"audio","encoding":"file","data_base64":"..."}` with no
`sample_rate_hz`, `channels` or `sample_count`. The file is a WAV,
MP3, AAC, AC-3, FLAC, WavPack, Ogg, M4A or MP4, WebM or Matroska, AIFF, AU, CAF,
W64, AMR or WMA file, known by its first bytes. A conversion may take 60 seconds.
Playlists, manifests and anything else are refused: they can name other files and
addresses. Once the model is found to take the request and the caller may use it,
Pumas decodes the file to `pcm_s16le` at its own sample rate, so every runtime
receives PCM; more than two channels are averaged to one, and the decoded audio
must meet the bounds above. 16-bit or float WAV needs no FFmpeg. FFmpeg is
host-owned, as for video (ADR 0010): Pumas looks for `ffmpeg` on the `PATH` it
passes to runtimes and never installs it. Without it, any other format is refused
with `capability_unavailable` and a reason naming FFmpeg; a file FFmpeg cannot
read is refused with `invalid_request` and FFmpeg's reason. A request holds at
most 4 audio files. Transcription descriptors list `audio_file` among their input
formats.

Messages that contain an audio part resolve to `chat_generation`, and so do
image messages when the request names `chat_generation`. Image-only
messages without that request still resolve to `image_to_text`, as in
earlier releases. `vector` input is not available in this release; a model
may still declare it. Speech output is the `speech_generation` capability.

A video part is `{"kind":"video","encoding":"mp4"|"webm","data_base64":"..."}`:
an encoded clip in canonical padded base64 whose bytes start with the named
container's signature (an ISO-BMFF `ftyp` box, or the WebM EBML header).
Pumas never decodes or samples a clip; the serving runtime does, with its own
sampling. Video parts are accepted in user messages only, and messages that
contain one resolve to `chat_generation`. Descriptors that accept video
advertise `total_video_bytes`, the decoded video a request can carry within the
request bound. Clip length is bounded by the model's context, which the
runtime enforces with its reason. A served model's `modalities` may add
`unavailable`: a list of declared modalities that cannot be used now, each
with a `reason`. llama.cpp (b9562 and later) serves video for GGUF vision
models whose projector declares it, as its `input_video` part; it decodes clips
by running the host's `ffmpeg` and `ffprobe`. When either is missing from the
`PATH` Pumas gives its runtimes, `video` is listed unavailable with that reason,
chat does not advertise it, and a video part is refused with
`capability_unavailable` naming the missing tool. FFmpeg is a host tool; Pumas
does not install it.

`prompt` input is `{"kind":"prompt","parts":[...]}`: one generation prompt of
text and media parts, for example text and a conditioning image. An image part
may carry a `role`; see [Masks](#masks).
`video_generation` and `mesh_generation` return their output as an artifact
in the Pumas artifact store: the result is `{"kind":"video","artifact":...,
"width","height","frames","fps","seed"}` or `{"kind":"mesh","artifact":...,
"vertices","faces","seed"}`, where `artifact` is `{"id","media_type","bytes",
"sha256"}`. `video_generation` options are `{"kind":"video_generation",
"width","height","frames","fps"?,"seed"?,"steps"?,"guidance"?,
"sampling_method"?,"scheduler"?}`, `image_generation` options are
`{"kind":"image_generation","width","height","seed"?,"steps"?,"guidance"?,
"sampling_method"?,"scheduler"?,"strength"?}` (the fields after `seed` are additive and
refused, with the reason, by runtimes that do not offer them; Torch takes
`steps` and `guidance`, over the model's saved ones, and refuses `guidance` for a
pipeline that has none), and `mesh_generation` options are
`{"kind":"mesh_generation","seed"?,"resolution"?,"background_removal"?,
"uv_unwrap"?,"texture_format"?}`. An option bound may carry
`multiple_of` when the adapter accepts only multiples of a step, and
`offset` when accepted values are `offset + k * multiple_of`. See
[ADR 0010](../adr/0010-video-and-3d-modalities.md).

`video_generation` is served by Torch for diffusers video pipeline packages
(`model_index.json` naming a diffusers pipeline that takes `num_frames`, with
only diffusers and transformers components; no repository code runs). Its
descriptor reports the loaded pipeline's declarations: `width` and `height`
in its dimension multiple, `frames` as `1 + k * frame_multiple`, `fps`, `seed`,
`steps`, `guidance` and the 4,000-character prompt bound. A model with no
declared frame rate needs `options.fps`. `steps` (at least 1) and `guidance`
(finite, at least 0) are optional sampling settings the package does not
declare; omitted, the pipeline's own call defaults apply, and their bounds
state only that domain (maximum 4,294,967,295), not a model limit. A pipeline
whose call takes no `num_inference_steps` or `guidance_scale` refuses the
corresponding option with `invalid_request`. A component that declares a
quantization method loads through that method's backend, which the Torch
install provides (`sdnq` is part of the image package set); a package whose
method or backend is unavailable is refused at load with the method named.
`input_modalities` includes `image` only when the pipeline takes a
conditioning image, either itself or through the one installed diffusers
pipeline class with the same components whose call takes `image` and
`num_frames` (for LTX-2, its image-to-video class); with no such class, or
several, the model is text-only. The sidecar encodes the clip with the
host's `ffmpeg` (H.264 MP4 when available, VP9 WebM otherwise; the artifact's
`media_type` says which); without it the request is refused with
`capability_unavailable` and the reason. `stream: true` sends `started`,
`progress` (`phase`, `step`, `total_steps`) per denoising step, then
`completed` with `result`, or `failed`. A disconnect cancels at the next step
and nothing is published.

`mesh_generation` (semantic task `image_to_3d`) is served by trellis.cpp, a
managed native runtime ([ADR 0010](../adr/0010-video-and-3d-modalities.md)),
for models recorded with the task `image-to-3d` whose directory holds the
weight files trellis.cpp loads (the TRELLIS.2 GGUF set: `dinov3`, `birefnet`,
`ss_flow`, `ss_dec`, `shape_flow_512`, `shape_flow_1024`, `shape_dec`,
`tex_flow_512`, `tex_flow_1024`, `tex_dec`). Other providers report it
unavailable with `unsupported_adapter`; a trellis.cpp model without that task
with `model_task_mismatch`; and a runtime that is not running, does not answer
`/health`, or lacks a weight file with `runtime_unavailable`. Its input is one
`image` (PNG or JPEG, within the image bounds; a `prompt` of exactly one image
part is accepted too). Text is not taken: the model declares none. The
descriptor's `option_bounds` report `resolution` (512–1536 in multiples of
512: 512 is the light path, 1024 the cascade, 1536 the high-resolution
cascade), `seed` and the image bounds. Every option is optional:

- `seed`: omitted, Pumas picks a random seed, sends it, and reports it in the
  result, so any result can be reproduced.
- `resolution`: omitted, the runtime's default (1024).
- `background_removal`: `auto` (default: keep an image's own alpha, otherwise
  remove the background with the model's matting network), `matting` (always
  use it) or `threshold` (key out a plain light background).
- `uv_unwrap`: `atlas` (default; charted atlas) or `box` (six-way projection,
  faster, looser packing).
- `texture_format`: `webp` (default; `EXT_texture_webp`) or `png` (readable by
  every glTF 2.0 viewer).

The result is `{"kind":"mesh","artifact":...,"vertices","faces","seed"}`.
Before publishing, Pumas checks the GLB: glTF 2.0 container with a matching
length, a JSON chunk within the 32 MiB JSON bound, asset version 2.x, at
least one mesh and nonzero faces. `vertices` and `faces` are counted from
the GLB's own POSITION and index accessors. A GLB larger than the artifact
store's size limit is refused with `response_limit`. The artifact's `facts`
also record the resolution, the material, texture and extension counts, and
the runtime's resident memory after the generation (`runtime_rss_bytes`).

A generation takes minutes (about 5–6 at resolution 1024 on a 24 GB GPU).
trellis.cpp runs one generation at a time and has no queue, progress or
cancel interface, so:

- **Requests are serialized.** While one generation (or the restart after
  one) runs, another request to the same served model is refused before
  admission with `capability_unavailable`, its message starting `busy`.
  Retry after it finishes.
- **Progress comes from the runtime's own output.** With `stream: true`,
  `progress` events report each pipeline stage (`phase` is the stage name,
  `step` its number, `total_steps` the runtime's current stage count, which
  it may raise once, for example from 6 to 7, when the cascade adds a stage),
  and each flow-sampler step within a stage (`phase` is `<stage> sampling`,
  `step` of `total_steps`).
- **Cancellation restarts the runtime.** When the caller disconnects, Pumas
  closes the request and restarts the trellis.cpp process (on Linux SIGTERM,
  then SIGKILL after the process owner's grace; on Windows its Job is
  terminated), because the runtime would
  otherwise finish the cancelled work. Nothing is published. While it
  restarts, the model is briefly not listed in `/v1/served-models`, and
  requests are refused.
- **Memory restart.** After each generation, completed or failed, Pumas
  reads the process's resident memory and restarts it when it is above
  `PUMAS_TRELLIS_MAX_RSS_BYTES` (a positive whole number of bytes; unset, half
  of the host's physical memory; an invalid value is refused with its reason
  in the log and no limit runs). The runtime's memory was observed to grow
  between identical requests.
- **A restart never undoes a user's stop.** A restart applies only to the
  process the generation ran on. If that process was already stopped or
  replaced (by `stop_runtime_profile`, `unserve_model`, `serve_model` or
  `launch_runtime_profile`, or by exiting), nothing is restarted. Those calls
  are ordered with a restart of the same profile: one that arrives while a
  restart runs waits for it and then applies, so a stop issued during a
  restart stops the restarted process.

trellis.cpp is a version-managed runtime (`trellis-cpp`): the listing offers
every build of every current release as `<tag>+cuda` (CUDA 13, compute
capability 7.5 and newer), `+cuda12` (Pascal/Volta), `+vulkan` and `+rocm`,
with the build that fits the host's GPU first and marked recommended. Linux
installs the `.tar.gz` archives and Windows the `.zip` archives; there is no
macOS build, and on macOS serving is refused with that reason. A CUDA build
bundles its CUDA runtime; serving refuses a host whose NVIDIA driver is
missing or does not support that CUDA major version, naming the official
driver download (the driver is the operating system's; Pumas does not install
it). The memory restart reads the resident set on Linux and the working set
on Windows.

Generated artifacts are kept until deleted or evicted: `GET /v1/artifacts`
lists them (`artifacts` with `id`, `media_type`, `bytes`, `sha256`, `file`,
`created_unix`, `facts`, and `total_bytes`), `GET /v1/artifacts/{id}` returns
the bytes with their media type and an `x-pumas-artifact-sha256` header, and
`DELETE /v1/artifacts/{id}` removes one (204; 404 `artifact_not_found`,
including for an artifact already evicted).

Pumas evicts artifacts by age and size after each publish and once at
startup: first every artifact older than the age limit, then the oldest until
`total_bytes` is within the size limit. The limits are the settings
`PUMAS_GENERATED_ARTIFACTS_MAX_AGE_SECONDS` and
`PUMAS_GENERATED_ARTIFACTS_MAX_BYTES` (environment variables, positive whole
numbers). Unset, the age limit is 30 days and the size limit is one tenth of
the total capacity of the volume holding the store. A set value that is not a
positive whole number is refused, not replaced: that limit does not run, and
the listing and the startup log give the reason. If the volume's capacity
cannot be read, the default size limit does not run either. Eviction never
removes an artifact while a `GET /v1/artifacts/{id}` response is streaming it,
nor the artifact whose publication triggered the pass; such an artifact is
reconsidered on the next pass. Unpublished staging output is never evicted.
The listing adds `retention`: `{max_bytes, max_bytes_source,
max_age_seconds, max_age_source}`, where a source is `setting` or `default`
and a limit that is not in force has null value and source plus
`max_bytes_unavailable_reason` or `max_age_unavailable_reason`; and
`recent_evictions`, newest first (at most the last 100): `{id, media_type,
bytes, created_unix, evicted_unix, reason}` with `reason` `age` or `size`.

## Speech

Speech has two capabilities, discovered like every other one: each served
model's descriptors say whether it can transcribe or speak now, and why not.

| Capability | Runtime | Served when |
| --- | --- | --- |
| `audio_transcription` | llama.cpp | the model declares audio input and text output (`/v1/models` architecture) and its loaded session has the projector's audio ready (`/props`). llama.cpp transcribes through its own `/v1/audio/transcriptions`, so it owns the prompt. |
| `audio_transcription` | Torch | the model is loaded for speech recognition. |
| `speech_generation` | llama.cpp | the model declares audio output and its loaded session lists voices (`/props` `voices`). Pumas calls llama.cpp's `/tts`. |
| `speech_generation` | Torch | the model is loaded for speech synthesis. |

Torch loads an audio model for the task its library record declares
(`automatic-speech-recognition`, or `text-to-speech`/`text-to-audio`); a
record with no task lets the runtime take the one task the package's
architecture implements. The package's `config.json` `model_type` must be a
speech-to-text or CTC architecture (recognition) or a text-to-waveform
architecture (synthesis) in the installed Transformers; otherwise the load
is refused with that reason, as it is when the runtime lacks a package the
architecture needs (for example librosa; the message says whether reinstalling
the runtime brings it), or when its processor needs
something for a recording that Pumas does not have. Models load from local files only,
without repository code. Pumas holds no per-model code.

Availability reasons: `model_task_mismatch` when the model does the other
speech task, is a decision model, or its recorded task or runtime
declaration rules the operation out; `runtime_unavailable` while the runtime,
slot or session is not ready (llama.cpp: no audio projector loaded, or no
voices listed); `unsupported_adapter` for providers without a speech adapter
(ONNX Runtime).

**Transcription input** is `kind: "audio"`, `encoding` (`pcm_s16le` or
`pcm_f32le`), `sample_rate_hz`, `channels`, `sample_count` (frames per
channel), and `data_base64`. Supported input is 8–192 kHz, one or two
channels, and at most 30 seconds; float32 samples must be finite and in
[-1, 1]. Options are `{"kind":"audio"}` with an optional `language`
(`en de fr it es pt el nl pl vi zh ar ja ko`) and, on Torch only, an
optional `max_output_tokens`. Torch converts input to mono 16 kHz PCM16LE
without relabelling samples, and passes the language (default `en`) to the
model's processor or generator when the model takes one. It generates up to
512 tokens, fewer when the model's decoder declares fewer positions; its
descriptor advertises `max_output_tokens` 512–512 and any other value is
refused. A result that reached the bound reports `finish_reason: "length"`.
llama.cpp takes the language as given and no `max_output_tokens`; it does not
report whether its own limit cut a transcript, so its results report
`stop`.

**Speech input** is `{"kind":"text","text":"..."}` with output `pcm_s16le`
or `pcm_f32le`, and options `{"kind":"speech","voice":"..."}` with `voice`
optional. A descriptor that offers voices lists them in `voices`; a voice
outside that list (or any voice when none is listed) is refused before the
provider. Voices come from the runtime or from the model's own files, never
from a list in Pumas:

- llama.cpp: the voices its loaded session lists in `/props`.
- Torch: the speakers the package declares in a `config.json` speaker map
  (`id2speaker`/`id2spk`, or `speaker_id`/`spk2id`/`speaker2id`); a named
  voice is passed to the model as its speaker id, for a model whose forward
  pass takes one.

A model that declares no voices takes only its default voice. The result is
the audio primitive:

```json
{"kind":"audio","encoding":"pcm_s16le","sample_rate_hz":24000,"channels":1,
 "sample_count":61440,"data_base64":"..."}
```

The sample rate is the model's own; `sample_count` counts frames per
channel. Pumas converts the runtime's samples to the requested encoding
(float to 16-bit by scaling, rounding and saturating; 16-bit to float
exactly) and refuses non-finite or out-of-range float samples as
`invalid_provider_result`. The result must fit the 32 MiB response bound.

Before this capability existed, a request for `pcm_s16le` or `pcm_f32le`
output was refused with `unsupported_modality`. It now resolves to
`speech_generation`, so a model that cannot speak refuses with
`capability_unavailable` and that capability's reason.

### OpenAI-compatible speech routes

Both routes run the typed operation above and project its result or error;
errors keep the typed `code`, `outcome` and reason in
`{"error":{"message","type":"pumas_error","code","outcome"}}` with the same
HTTP status.

- `POST /v1/audio/transcriptions` takes `multipart/form-data` with `file`
  (an audio file in one of the formats above; WAV needs no FFmpeg), `model` (a
  served alias) and optional `language` and `response_format` (`json`, the
  default, answering `{"text":"..."}`, or `text`). Other or repeated fields and
  other formats are refused with the supported ones named.
- `POST /v1/audio/speech` takes a JSON object (`Content-Type: application/json`)
  with `model`, `input`, optional `voice`, and optional `response_format` and
  `speed` (`1` only). The audio is 16-bit PCM at the model's sample rate:
  `wav` (the default, `audio/wav`) and `pcm` (raw samples, `audio/pcm`, with
  the rate and channels in `x-pumas-sample-rate` and `x-pumas-channels`) need
  no FFmpeg; `mp3` (`audio/mpeg`), `opus` (Ogg, `audio/ogg`), `flac`
  (`audio/flac`) and `aac` (ADTS, `audio/aac`) are encoded with the host's
  FFmpeg and are refused with `capability_unavailable` naming FFmpeg without
  it. Unlike OpenAI's `pcm`, the raw samples are at the model's own rate,
  not 24 kHz.

### JSON-RPC

The desktop reaches the same operations over JSON-RPC, always as the owner:
`run_model_operation` (`{"request": <model operation request>}`), `get_served_models` and
`get_model_capabilities` (`{"model", "profile"?}`). Each returns the HTTP
route's JSON body as its result, including the typed error envelope. A JSON-RPC
reply is one value, so `stream: true` is refused there (`invalid_request`,
`not_admitted`); stream through `POST /v1/model-operations`.

Generated artifacts are listed with `list_generated_artifacts` (no params; the
`GET /v1/artifacts` body) and deleted with `delete_generated_artifact`
(`{"id"}`; `{"deleted": true}`). Either answers `{"error": {code, message}}`
with the reason when it cannot (`invalid_request`, `artifact_not_found`,
`artifact_store_unavailable`). The desktop reads an artifact's bytes through
its main process, which streams `GET /v1/artifacts/{id}` to the renderer as
`pumas-artifact://<id>` and saves one where the user chooses.

The desktop manages access with these methods. Each answers `success`, and a
refused change has its `reason`.

| Method | Params | Answer |
| --- | --- | --- |
| `get_access_policy` | none | `principals`, `grants`, `keys` (without their values), `require_endpoint_key`, the `operations` a grant can name (each once; the name of an OpenAI endpoint works too), and `unavailable_reason` when the saved policy cannot be read |
| `set_access_grant` | `principal`, `selector`, `operations`?, `alias`? | `grant`; it replaces the grant of the same principal and selector |
| `remove_access_grant` | `grant_id` | the removed `grant` |
| `check_access` | `principal`, `model_id`, `operation`? | `allowed`, with `grant_id`, or `code` and `reason` |
| `set_access_settings` | `require_endpoint_key`? | `require_endpoint_key` |
| `create_endpoint_key` | `label`, `user`? | `key` and its `value`, given only here |
| `rotate_endpoint_key` | `key_id` | `key` and its new `value`, given only here |
| `revoke_endpoint_key` | `key_id` | `key` |

A principal is `owner`, `plugin:<plugin id>` or `endpoint_key:<key id>`. A
selector is `{"kind": "model", "model": <id>}`, `{"kind": "provider",
"provider": <id>}`, `{"kind": "all_local"}` or `{"kind": "all_remote"}`. An
operation is a capability of this contract, or an OpenAI endpoint name such as
`chat`. Without `operations`, a grant covers everything the models do. An
OpenAI route asks for the main capability of its endpoint: `/v1/chat/completions`
needs `chat_generation` or `chat`, also when a request has an image.

A connector's callers get cloud models one by one only, for chat with text.
`list_connector_cloud_models` (`connector_id`) returns the `providers` that are
on, each with the `notice` to accept, the `budget_missing`, or why it is
`refused` altogether; and their `models`, each `eligible` or with the `refusal`
(`code` and `reason`) and the `most_per_request` in US dollars. The notice is
accepted with `accept_sharing_notice` (`connector_id`, `version`) of
`set_remote_provider`. `picked_cloud_models` of `set_connector_policy` replaces
the shared cloud models and leaves the library's, as `picked_models` leaves
these. The connector's status then has them in `policy.picked_cloud_models`,
with whether each is `offered` now and, if not, the `refusal`: `unknown_model`,
`leads_back`, `not_text_chat`, `cost_unknown`, `notice_not_accepted`,
`no_budget`, `budget_too_small`, `budget_spent` or `unavailable`.

The usage ledger has these methods:

| Method | Params | Answer |
| --- | --- | --- |
| `get_usage_report` | `from`?, `to`? (RFC 3339), `group_by`?, `filter`? | `report` with `totals`, one row for each combination of the groupings, and `oldest`; the `settings`; `incomplete` with the reason when some requests could not be recorded |
| `set_usage_settings` | `retention_days`; null keeps records until they are cleared | `settings`; older records are deleted at once |
| `clear_usage_records` | none | `cleared`, the number of requests the deleted records stood for |
| `get_budgets` | none | `budgets`, each with what is `spent`, `reserved` and `left`, and when it `resets_at` |
| `set_budget` | `limit`, `period`, `id`?, `provider`?, and `principal`? or `user`? | `budgets` as they are now; an `id` changes that budget |
| `remove_budget` | `id` | `budgets` as they are now |

`group_by` takes `principal`, `user`, `app`, `group`, `provider`, `model`,
`operation` and `day` (in the machine's time zone). `filter` takes the same
names except `day`, and `outcome` and `execution_location`. Totals hold the
number of `requests`, how many ended in each way (`outcomes`), refusals by
code, and `usage` by unit: `input_tokens`, `output_tokens`,
`cached_input_tokens`, `reasoning_tokens`, `images`, `audio_seconds` and
`search_calls`. Usage is what the responses reported. It is never estimated:
`without_usage` counts the requests that ran and reported none. A refusal's code
is kept when Pumas gave it; any other error is `http_` and its status.

For cloud requests the totals also hold what they cost: `cost`, one amount for
each currency and `source` (`provider_reported`, `computed` with where the
`prices` came from, or `free`); `known_cost`, their sum for each currency;
`unknown_cost`, how many requests ran at a cost nothing states, which no amount
includes; `unsettled`, those that ended without saying what they used, with what
stays charged to budgets for them; `held`, those that are running; and
`overruns`, those that cost more than was reserved, with both amounts. Amounts
are exact decimal text.

A budget limits cloud use, and only its owner sets it. Its `limit` is `{"unit":
"usd", "amount": "12.50"}`, or `tokens`, `images` or `requests` with a whole
number. Its `period` is a `kind` of `day`, `week` (from Monday), `month`,
`rolling_days` with `days`, or `none`, which never resets; days are those of the
machine's time zone. It covers one `provider`, one `principal` or one `user`
label of endpoint keys, or everything when it names none. Before a request is
sent, the most it can use is reserved in every budget that covers it, on the
disk, so requests at the same time cannot pass a limit together. A chat with a
model that can put images in its answer fits no budget in images, because
nothing says how many will come; one that neither its provider nor its price
says makes images is not held back, and its images count afterwards. A price
that is not today's (`stale_reason`) neither fits a budget in money nor makes a
cost known. After a request, what it did use stays charged. When Pumas is killed
or the provider does not say what was used or what it cost in the budget's
currency, the whole reservation stays charged. A request that the provider
refused with a 4xx other than 408, or with 503 or 529, is not charged; its
record in the ledger keeps the status as `refused_with`. A cloud request counts,
in budgets and in reports, from the time it is sent. A budget that never resets
counts from when it was made. Clearing records, or a retention that deletes
them, does not clear what budgets count in their present periods. It does clear
what the `X-Pumas-Group-Max-Cost` and `X-Pumas-App-Max-Cost` caps count, because
the groups and apps are deleted with the records.

The ledger does not grow with every request for ever. Records of days more than
35 days ago become daily totals: one row for each combination of a day, the
groupings above, the connector's enrolment and session, how the requests ended
and where their cost came from. Reports, connector totals and budgets give the
same answers from them. A total no longer has each request's route and the
provider's request id, and a report whose `from` or `to` lies within such a day
counts the whole day by the time of its first request. After 400 days the
totals no longer name the `app` and the `group`, which callers choose freely; a
group's spend cap then counts from there.
The space this frees goes back to the disk.

A request ends as `completed`, `failed`, `cancelled` (the caller left, or
Pumas stopped it), `refused` (before a model ran, with its code) or `unknown`
(the runtime had the request and its answer was lost or broke off, or Pumas was
killed while it ran). A running request is not counted yet. A request that is refused
before Pumas knows its caller, such as one with an unknown key, has no record.

The totals of a connector (`get_connector_status`) are read from the same
records, so deleting records also lowers them.

## Basalt generation defaults

A loaded Basalt profile advertises chat generation and the modalities its owned session reports. Set per-model defaults through the model inference settings JSON-RPC methods. For a single operation, `options.kind` is `text_generation`. Alongside `temperature`, `top_p`, and `max_tokens`, the optional `sampling` object accepts `reasoning_effort`, `top_k`, `min_p`, `repetition_penalty`, `presence_penalty`, `frequency_penalty`, and `seed`. Pumas rejects sampling objects for providers that have not enabled these settings. Explicit values override saved settings. See [Managed Basalt](../runtimes/basalt.md).

Saved settings also apply to typed operations served by llama.cpp, Strata and Torch: `text_generation` requests receive the saved sampling and Thinking Level, and `image_generation` and `video_generation` options the request omits take the saved values. `options.sampling` stays Basalt-only. See [Saved inference settings](../runtimes/inference-settings.md).

## Masks

An image part of a `prompt` may carry `"role": "mask"`. The mask belongs to the
prompt's other image part, the source, and says where it may change. **White
changes, black is kept.** An image part without a role means what it did before
masks, and a request without a mask reaches the runtime unchanged.

```json
{
  "contract_version": 1,
  "request_id": "example:2",
  "model": "served-alias",
  "capability": "image_generation",
  "input": {"kind": "prompt", "parts": [
    {"kind": "text", "text": "a red front door"},
    {"kind": "image", "encoding": "png", "data_base64": "..."},
    {"kind": "image", "encoding": "png", "data_base64": "...", "role": "mask"}
  ]},
  "output": "png_base64",
  "options": {"kind": "image_generation", "width": 1024, "height": 1024}
}
```

The descriptor's `image_roles` lists the roles the served model takes
(`["mask"]`) and is absent when it takes none. Pumas derives it from what the
running runtime declares: stable-diffusion.cpp models have it when both the
model's recipe and the loaded model offer image-to-image and masks, and Torch
models when Diffusers has an inpainting pipeline for the loaded package
([how it is found](torch-provider-protocol.md#image-edits)).

A model may take only some of these requests. One whose `input_formats` leave
out `text` edits images and makes none from text alone. One that takes only
masked edits, or only unmasked ones, refuses the other kind with its reason
(`invalid_request`).

A mask is an image under the same bounds as any other and counts towards the
request's totals. It must also satisfy these rules, each refused with its reason:

| Request | Code |
| --- | --- |
| A role in messages, `image_messages` or `content_batch`, or for a capability or model that does not list it | `unsupported_modality` |
| A mask without a source image, or more than one mask | `invalid_request` |
| A source or mask that is not a complete, still PNG or JPEG | `invalid_request` |
| A mask whose pixel size differs from the source's | `invalid_request` |
| A mask with transparent pixels (runtimes read brightness and drop transparency) | `invalid_request` |
| A mask that marks nothing to change, in the image or in the pixels the output keeps after cropping and scaling | `invalid_request` |

A pixel is marked from 50% brightness (128 of 255). Soft masks are accepted,
but every runtime cuts them at that level, so grey gives no gradual blend.
stable-diffusion.cpp does so itself; for Torch, Pumas cuts the mask before it
reaches the pipeline.

**The kept area is the source's own pixels.** Runtimes decode the whole
picture again, so what they return is slightly off everywhere. After any
runtime, Pumas puts the source back: where the mask is below 50% brightness, the
answer's pixel equals the source's, bit for bit. The change begins inside the
marked area. Its first three pixels from the edge are mixed with the source (a
quarter, a half and three quarters of the runtime's picture), so the edge shows
no line; from the fourth on, the pixel is the runtime's. The result says what
became of the kept area:

```json
{"kind": "image", "png_base64": "...", "seed": 7, "kept_area": {"state": "exact"}}
```

| `kept_area.state` | The area the mask keeps |
| --- | --- |
| `exact` | Equals the source, pixel for pixel. A mask that is white everywhere keeps nothing: this state, and the runtime's picture as it is. |
| `scaled` | The source, scaled to the output because their sizes differ. It has the source's colours, but not its exact pixels. |
| `not_kept` | The runtime's pixels, slightly off. The output has more pixels than Pumas decodes (the `image_pixels` bound, 4096 on a side), or the runtime returned another size than was asked for. |

`scaled` and `not_kept` come with a `reason`. `kept_area` is absent from a result
whose request had no mask, and from versions before 0.10.0.

- **Transparency** of the source is kept, and the marked area is opaque.
- **16-bit** sources give a 16-bit PNG. **Grey** sources give a colour PNG with
  the same greys.
- **Colour profile.** The PNG carries the source's profile (or gamma and the
  like). Runtimes read and return the stored numbers without applying a
  profile, so the marked area is in the source's colours too. A profile for
  grey is left out, as it cannot describe a colour picture, and so is a broken
  one.
- **JPEG** pixels are those the file decodes to. **WebP** is not an accepted
  encoding, so convert it first.
- One request gives one image, so there is no batch to consider.

**Output size.** `width` and `height` may differ from the source's. The runtime
crops the centre of the source and of the mask to the output's shape and scales
both alike, so they stay aligned; an output of another shape loses the edges.
Ask for the source's own size to keep all of it exactly. An output that only
crops the source, such as 1024x640 of a 1024x1024 picture, is `exact` too. An
unmasked image that a model takes as a reference is not cropped: the model sees
all of it.

**Orientation.** Exif orientation tags are not applied to a source or a mask;
both are read as their pixels are stored. The answer is stored the same way and
carries no Exif, so a photo that relies on its tag comes back unrotated. Turn it
before you send it.

`strength` (0 to 1) sets how far the source may change where it may change at
all: near 0 the masked area stays close to the source, at 1 it is redrawn from
noise. When it is left out Pumas sends none and the runtime's own default
applies; the descriptor's `strength` bound reports that default when the model's
recipe declares one (FLUX.1 Fill: 1), or, for Torch, when the pipelines for
masked and unmasked edits share one. A strength so low that no inference step is
left to run fails with that reason. It is refused
where the runtime would ignore it: without a source image, on a model that
starts from none, or for an unmasked image that a model takes as a reference.

## stable-diffusion.cpp generation

Models served by stable-diffusion.cpp ([ADR 0011](../adr/0011-stable-diffusion-cpp-runtime.md))
offer `image_generation` or `video_generation` as their runtime's loaded mode
allows. Their descriptors come from the runtime: `width` and `height` are
multiples of the recipe's size increment within the runtime's limits, with the
recipe's defaults; video `frames` follow the recipe's alignment
(`offset + k * multiple_of`, for LTX `1 + 8k`), and `fps` and `steps` report the
recipe's defaults. `input_modalities` include `image` only when the runtime
declares it: reference images, or image-to-image with masks, for
`image_generation` (an edit: send a `prompt` with text and one image part), a
start frame for `video_generation` (image-to-video). A video's `output_modalities` include `audio` when the model
declares an audio VAE, and its WebM artifact then has a sound track. Both
capabilities stream `started`, `progress` (`phase` is the runtime's stage, such
as `conditioning`, `sampling` or `vae_decode`) and a terminal event; a caller
that disconnects cancels the runtime's job.

An image reaches the runtime as the model takes it. A model that takes
reference images gets an unmasked edit as `ref_images`. With a
[mask](#masks) the image is the generation's source (`init_image`, with
`mask_image`), and also a reference where the model takes them. A model with
image-to-image and masks but no reference images, such as FLUX.1 Fill or
SDXL inpainting, gets the image as the source, with or without a mask.

Both capabilities report `steps` and `guidance` bounds with the recipe's
defaults, and `option_choices` for `sampling_method` and `scheduler` with the
values the installed build offers (its `/sdcpp/v1/capabilities` `samplers` and
`schedulers`) and the recipe's default sampler. A value the build does not
offer is refused with the offered list. Some recipes fix the sigma schedule
(MiniMax-H3-Image's six steps): a sampler choice keeps that schedule, while a
`scheduler` or a different `steps` replaces it with the schedule they generate.
