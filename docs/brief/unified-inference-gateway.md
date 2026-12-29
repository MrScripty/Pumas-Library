# Unified Pumas Inference Gateway

**Status:** Accepted for v0.10.0 as
[ADR 0021](../adr/0021-request-scheduler.md), which settles what this brief left
open and wins where the two differ. The brief explains the design. The
[changelog](../../CHANGELOG.md) says which [stages](#stages) are built.

The owner decided on 2026-12-24:

- a request scheduler lives inside the Pumas gateway, and workflow scheduling
  stays in Pantograph;
- a model loaded on demand uses the settings of its last successful run, or
  settings Pumas computes when there is none;
- a request waiting for a local model to load pauses connector sharing;
- the scheduler must account for the cost and concurrency of the cloud models
  that v0.10.0 introduces;
- a request may wait instead of being refused when a cloud provider is rate
  limited or running requests hold the remaining budget;
- an app may set a spend cap for itself.

## Intent

Give clients one Pumas API for inference across llama.cpp and other backends,
and let several apps use it without anyone starting and stopping models by
hand. Pumas owns model discovery, backend selection and model-loading policy.
Backend servers become execution details behind provider adapters.

```text
Apps, agents, Pantograph workflows
              ↓
      Pumas API gateway → request scheduler (optional)
              ↓
  Library and serving manager → provider adapters → local backends, cloud APIs
```

## Behavior Without The Scheduler

Pumas's `/v1/models` advertises currently loaded models with usable serving
observations, each ID once with its serving profiles. `GET /v1/served-models`
lists every served (model, profile) pair with its `load_state` and typed
capabilities. Requests for unloaded models are rejected; gateway requests do not
trigger loading. The llama.cpp router separately advertises the
Pumas-generated GGUF catalog and can load models requested directly by clients.
Pumas observes those external loads and unloads in the library UI.

These facts shape the design:

- One lookup, `find_selected_served_model` in
  [`openai_gateway.rs`](../../rust/crates/pumas-rpc/src/handlers/openai_gateway.rs),
  resolves the requested model for the OpenAI-compatible routes and model
  operations, and considers only loaded servings.
- A gateway request holds an admission permit from routing until its response is
  delivered, and model listings share those permits
  ([`gateway_admission.rs`](../../rust/crates/pumas-rpc/src/gateway_admission.rs)).
- A `/v1` request without an endpoint key is the owner's, and pauses connector
  sharing while it is in flight
  ([`owner_activity.rs`](../../rust/crates/pumas-rpc/src/connector_listener/owner_activity.rs)).
- One limit, `ACTIVE_GENERATIONS` in
  [`gateway_stream.rs`](../../rust/crates/pumas-rpc/src/handlers/gateway_stream.rs),
  bounds generations across all runtimes together.
- Shared connector calls run through the same handlers as `/v1`
  ([`serving_path.rs`](../../rust/crates/pumas-rpc/src/connector_listener/serving_path.rs)).
- A serving already records `keep_loaded`, but the Run panel turns it on by
  default, so it does not show that the owner chose to pin the model.

## Request Scheduling And Workflow Scheduling

| | Pumas request scheduler | Pantograph |
| --- | --- | --- |
| Decides | Which local models are loaded, and which waiting request goes next | Which workflow steps run, when, and with which model |
| Works on | Single inference requests | Workflow runs and their dependencies |
| Also owns | Load, unload and eviction policy | Workflows, their provenance and their editor |

This refines the rule in the
[capability discovery fabric](capability-discovery-fabric.md) that Pumas should
not become a general workload scheduler. Ordering the requests sent to the
gateway is part of serving them. Pumas does not learn about workflows, steps or
dependencies.

Pantograph is a client of the Pumas endpoint. It calls Pumas over HTTP, and
Pumas does not depend on Pantograph.

The scheduler sits in the gateway because it must see every request. In front
of Pumas, any app that calls Pumas directly would bypass it, and it could unload
a model that app is using.

## Request Scheduler

The scheduler is a small workspace crate in this repository, `pumas-scheduler`.
It takes facts (waiting requests, loaded models, memory,
pins, leases, provider limits and settings) and returns decisions (load, unload, admit,
wait or refuse, each with a reason). It does no I/O, starts no process and
stores nothing on disk. The gateway supplies the facts, and the serving manager carries
out the decisions through its existing serve and unserve operations. Keeping it
free of other Pumas crates leaves it testable alone and movable later.

A separate repository would add version coordination while Pumas is its only
direct consumer. Pantograph's existing scheduler is built around workflow tasks,
so its rules are reused rather than its code: priority then first come first
served, a limit on how often a request can be passed over, and a preference for
models that are already loaded.

Scheduling is an owner setting, off by default. While it is off, the gateway
behaves as described under [Behavior Without The Scheduler](#behavior-without-the-scheduler).

### Rules

1. **Loading.** A request for an eligible unloaded model waits while Pumas loads
   it. Simultaneous requests for one model share one load. The load uses the
   settings of the model's last successful run (engine, profile, device, context
   size), or settings Pumas computes when there is none, because a request does
   not carry them. The owner can see and change them. A model with no usable
   settings is not eligible.
2. **Unloading.** When memory is needed, Pumas unloads the least recently used
   idle model. It never unloads a model with a request in flight, a pinned model,
   or a model the owner started, unless the owner allows it.
3. **Switching.** Requests for the loaded model may go ahead of requests that
   need a switch, up to a limit, so two apps alternating between large models
   cause few reloads and neither starves.
4. **Waiting.** Queue length and waiting time are both bounded. Waiting requests
   must not take every gateway permit, so model lists and requests for loaded
   models keep working while others wait. A wait is always visible in the
   scheduler's status.
5. **Connector calls.** Shared calls, such as Community Tokens, never trigger a
   load or an unload, and are never offered an unloaded model. Because they run
   through the `/v1` handlers, this needs an explicit exclusion.
   While an owner's request waits for a local load, connector sharing is paused,
   as it is while a generation runs.
6. **Substitution.** A request is never moved to a different model, including
   between a local and a cloud model.

## Cloud Models

[ADR 0018](../adr/0018-remote-providers-access-policy.md) adds models that run at
a cloud provider. It owns access, prices, budgets, the usage ledger and provider errors. The scheduler owns
only when an allowed request is sent. It keeps no second price, budget or usage
count.

A cloud model has no load, unload, pin or lease. Its scarce resources are the
provider's limits and the owner's money, not local memory:

1. **Separate queues.** Each provider connection has its own queue and its own
   limit on requests at once. A cloud request never waits for a local load or for
   another provider.
2. **Shared gateway capacity.** Local and cloud generations share the gateway's
   permits, so many slow cloud streams could block local requests. Each side
   needs a guaranteed share.
3. **Rate limits.** A request to a rate-limited provider waits until the time the
   provider gave, if that falls within its wait limit. Otherwise it is refused at
   once, as it is with scheduling off. Pumas does not resend a request that
   already reached a provider.
4. **Budget at the right moment.** Access and budget are checked when a request
   arrives, so one that cannot succeed is refused at once. The budget is reserved
   only when the request is about to be sent, so waiting requests hold no money.
   That step decides again, because a price, a grant or a balance may have
   changed.
5. **Budget held by running requests.** ADR 0018 reserves each request's worst
   case, which can be far above its real cost, so a few requests at once can fill
   a budget that is mostly unspent. When only those reservations stand in the way,
   a request waits for them to settle, within its wait limit. When the money is
   spent, it is refused with `budget_exceeded` as ADR 0018 says.
6. **Spend caps.** An app may cap the cost of one request, one group or itself
   over a period. Caps only tighten the owner's budgets. ADR 0018 defines them
   and counts the spending; the scheduler treats them like any other budget.
7. **Sharing.** A cloud request uses no local device, so neither waiting for nor
   running one should pause connector sharing of local models.

The choice between local and cloud stays with the client, as ADR 0018 decides.
The scheduler gives it the facts through `POST /scheduler/preview`: the expected
wait and load for a local model, or the worst-case cost and any provider wait for
a cloud one. Pantograph can then apply a rule such as "use the cloud model if the
local one needs a reload".

With scheduling off, cloud requests follow ADR 0018 alone.

## Scheduler API

Apps ask and the scheduler decides, within limits the owner sets. An app that
sends none of the following is still scheduled, with defaults.

### Request hints

Optional headers on the inference routes. They are headers because Pumas rejects
unknown fields in model-operations bodies, and OpenAI-compatible bodies should
stay standard.

| Header | Meaning |
| --- | --- |
| `X-Pumas-App` | A label for the calling app, used for display and fair turns |
| `X-Pumas-Priority` | `interactive`, `normal` (default) or `background` |
| `X-Pumas-Max-Wait` | The most seconds to wait before the request runs, capped by the owner's limit |
| `X-Pumas-Load` | `allow` (default), or `never` to use a local model only if it is already loaded |
| `X-Pumas-Group` | An opaque ID tying related requests together, such as one workflow run; for spending, reports and display, not for ordering |
| `X-Pumas-Max-Cost`, `X-Pumas-Group-Max-Cost`, `X-Pumas-App-Max-Cost` | Spend caps for cloud requests, defined in ADR 0018 section 7 |

An invalid value is refused with a reason. `X-Pumas-App` is self-declared: it is
never trusted for access or for the owner's limits, and otherwise serves display,
fair turns and the app's own spend cap. The gateway does not forward these headers to
a backend.

### Routes

| Route | Purpose |
| --- | --- |
| `GET /scheduler/status` | Loaded models, the queues, leases, memory use, and each provider's running requests and retry time |
| `GET /scheduler/events` | Live changes, including why a model was loaded or unloaded |
| `DELETE /scheduler/requests/{id}` | Cancel a waiting request; disconnecting does the same |
| `POST /scheduler/preview` | What a request would need: fit, unloads and wait for a local model; worst-case cost and wait for a cloud one |
| `POST /scheduler/leases` | Ask to keep a local model loaded for a limited time |
| `PUT`, `DELETE /scheduler/leases/{id}` | Renew or release a lease |

- A **lease** expires unless renewed, so an app that crashes cannot hold
  memory. It can be refused. It is unrelated to ADR 0018's budget reservations.
- The owner's status and events name every app's label and model. A caller with
  an endpoint key sees only its own. Neither ever contains prompts or answers.
  Event streams need their own bound, because each one occupies a listener
  connection.

### Results

A scheduled response reports how long it waited and whether it caused a load.
Refusals carry a stable code. [ADR 0021, D24](../adr/0021-request-scheduler.md#api)
lists them with their statuses.

Cloud requests also keep ADR 0018's own refusals, such as `access_denied`,
`budget_exceeded` and a rate-limited provider's reason and `Retry-After`.

A load whose outcome is uncertain is reported as such and never retried by Pumas.
`X-Pumas-Load: never` on an unloaded model gets today's "not served" refusal.

### Owner settings

The on/off switch, pins, memory limits, load settings, wait and queue limits, each
provider's limit on requests at once, and each app's highest priority and longest
lease belong to the owner. They are set in the Pumas GUI through the desktop's
JSON-RPC, not under `/scheduler`. The GUI also shows the queue.

Limits for one app need it to use an endpoint key of ADR 0018. A local program
without a key counts as the owner.

An external app cannot replace the scheduler's decisions. If it stopped
answering, it would stall every request.

### Pantograph's own interface

Workflow and provenance routes belong to Pantograph. Pumas could forward
`/pantograph/...` to a running Pantograph so that clients need one address. That
is optional and is not needed by any stage below.

## Stages

1. **Load on demand:** shared loads, load settings, `X-Pumas-Max-Wait`,
   `X-Pumas-Load`, unloaded models in `/v1/models`, status,
   cancellation and the refusal codes. A model that does not fit is refused.
2. **Automatic unloading:** idle eviction, pins, leases, preview and events.
3. **Ordering:** switch limits and priorities.
4. **Cloud turns:** the per-provider queues, budget timing and cost preview of
   [Cloud models](#cloud-models).

Stage 1 removes most manual starting and stage 2 most manual stopping. Each is
useful without the next.

## Gateway Direction

- Advertise configured, compatible library models that are eligible for serving,
  including unloaded models with a valid backend/profile route. Catalog presence
  must remain distinct from loaded state, resource availability and readiness.
  `/v1/models` lists an unloaded model only while scheduling is on.
- Route requests through the existing provider registry and serving manager.
  Merely expanding `/v1/models` is insufficient.
- Keep llama.cpp's router behind Pumas initially. Dedicated mode may also be
  supported, but it still uses backend HTTP endpoints; disabling router mode
  does not enforce gateway-only access. Models the router loads for direct
  clients use memory the scheduler did not assign, so it must plan from observed
  state.
- Define backend access controls. Loopback binding blocks remote access but
  does not prevent other local applications from bypassing Pumas. Enforced
  gateway-only access needs backend authentication or process/network isolation.
- Preserve provider capabilities and clear unsupported-operation errors rather
  than implying every engine supports the same inference operations.

## Constraints To Preserve

Backend/library use remains standalone; GUI and inference plugins remain
optional. Uncertain loading outcomes must not trigger automatic mutation retries.
New llama.cpp catalog entries may be added live, while removals and changed paths
remain pending until profile restart, as explicitly approved by the user.
