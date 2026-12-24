# Unified Pumas Inference Gateway

**Status:** Direction, targeted at Pumas v0.10.0 (owner decision of 2026-12-24).
It does not itself authorize feature development, and nothing under [Request scheduler](#request-scheduler) or
[Scheduler API](#scheduler-api) is implemented. On 2026-12-24 the owner agreed
to the split between a request scheduler inside the Pumas gateway and workflow
scheduling in Pantograph. The crate, routes, headers and stages below are
proposals under that split.

The target replaces the open-ended deferral past 0.8.0 (user decision of
2026-09-12). 0.8.0 shipped
typed served-model and capability discovery (see the
[model operations contract](../contracts/model-operations-v1.md)), but not the
unloaded-model advertisement or on-demand loading proposed here. It is not in the
[0.9.0 scope](../plans/release-0.9.0/plan.md). Settle the
[open decisions](#open-decisions) and acceptance before the implementation plan.
No release date is set.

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
  Library and serving manager → provider adapters → inference backends
```

## Current Behavior

Pumas's `/v1/models` advertises currently loaded models with usable serving
observations, each ID once with its serving profiles. `GET /v1/served-models`
lists every served (model, profile) pair with its `load_state` and typed
capabilities. Requests for unloaded models are rejected; gateway requests do not
trigger loading. The llama.cpp router separately advertises the
Pumas-generated GGUF catalog and can load models requested directly by clients.
Pumas observes those external loads and unloads in the library UI.

These facts of `main` (read on 2026-12-24) shape the design:

- One lookup, `find_selected_served_model` in
  [`openai_gateway.rs`](../../rust/crates/pumas-rpc/src/handlers/openai_gateway.rs),
  resolves the requested model for the OpenAI-compatible routes and model
  operations, and considers only loaded servings.
- A gateway request holds an admission permit from routing until its response is
  delivered, and model listings share those permits
  ([`gateway_admission.rs`](../../rust/crates/pumas-rpc/src/gateway_admission.rs)).
- `/v1` has no client identity. Every generation there counts as the owner's and
  pauses connector sharing while it is in flight
  ([`owner_activity.rs`](../../rust/crates/pumas-rpc/src/connector_listener/owner_activity.rs)).
- Shared connector calls run through the same handlers as `/v1`
  ([`serving_path.rs`](../../rust/crates/pumas-rpc/src/connector_listener/serving_path.rs)).
- A serving already records `keep_loaded`, but the Run panel turns it on by
  default, so it does not show that the owner chose to pin the model.

## Request Scheduling And Workflow Scheduling

| | Pumas request scheduler | Pantograph |
| --- | --- | --- |
| Decides | Which models are loaded, and which waiting request goes next | Which workflow steps run, when, and with which model |
| Works on | Single inference requests | Workflow runs and their dependencies |
| Also owns | Load, unload and eviction policy | Workflows, their provenance and their editor |

This refines the rule in the
[capability discovery fabric](capability-discovery-fabric.md) that Pumas should
not become a general workload scheduler. Ordering requests for local models is
part of serving them. Pumas does not learn about workflows, steps or
dependencies.

Pantograph is a client of the Pumas endpoint. It calls Pumas over HTTP, and
Pumas does not depend on Pantograph.

The scheduler sits in the gateway because it must see every request. In front
of Pumas, any app that calls Pumas directly would bypass it, and it could unload
a model that app is using.

## Request Scheduler

The scheduler is a small workspace crate in this repository, provisionally
`pumas-scheduler`. It takes facts (waiting requests, loaded models, memory,
pins, reservations and settings) and returns decisions (load, unload, admit,
wait or refuse, each with a reason). It does no I/O, starts no process and
stores nothing. The gateway supplies the facts, and the serving manager carries
out the decisions through its existing serve and unserve operations. Keeping it
free of other Pumas crates leaves it testable alone and movable later.

A separate repository would add version coordination while Pumas is its only
direct consumer. Pantograph's existing scheduler is built around workflow tasks,
so its rules are reused rather than its code: priority then first come first
served, a limit on how often a request can be passed over, and a preference for
models that are already loaded.

Scheduling is an owner setting, off by default. While it is off, the gateway
behaves as described under [Current Behavior](#current-behavior).

### Rules

1. **Loading.** A request for an eligible unloaded model waits while Pumas loads
   it. Simultaneous requests for one model share one load. The load uses a saved
   default for that model (engine, profile, device, context size), because a
   request does not carry one. A model without a usable default is not eligible.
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
6. **Substitution.** A request is never moved to a different model. Remote models
   are not loaded or unloaded and stay outside the scheduler.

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
| `X-Pumas-Max-Wait` | The most seconds to wait for a turn and a load, capped by the owner's limit |
| `X-Pumas-Load` | `allow` (default), or `never` to use the model only if it is already loaded |
| `X-Pumas-Group` | An opaque ID tying related requests together, such as one workflow run |

An invalid value is refused with a reason. `X-Pumas-App` is self-declared: it is
never trusted for access or limits. The gateway does not forward these headers to
a backend. Browser apps can send them only once the gateway's CORS policy lists
them; that policy also allows only `GET` and `POST` today, which affects the
`PUT` and `DELETE` routes below.

### Routes

| Route | Purpose |
| --- | --- |
| `GET /scheduler/status` | Loaded models, the queue, reservations and memory use |
| `GET /scheduler/events` | Live changes, including why a model was loaded or unloaded |
| `DELETE /scheduler/requests/{id}` | Cancel a waiting request; disconnecting does the same |
| `POST /scheduler/preview` | Whether a model would fit, and what would be unloaded |
| `POST /scheduler/reservations` | Ask to keep a model loaded for a limited time |
| `PUT`, `DELETE /scheduler/reservations/{id}` | Renew or release a reservation |
| `POST /scheduler/plans` | Announce models that will be needed, in order |

- A **reservation** expires unless renewed, so an app that crashes cannot hold
  memory. It can be refused.
- A **plan** is advice for preloading and for choosing what to unload. It holds no
  memory, promises nothing and expires.
- Status and events may name other apps' labels and models, but never contain
  prompts or answers. Event streams need their own bound, because each one
  occupies a listener connection.

### Results

A scheduled response reports how long it waited and whether it caused a load.
Refusals carry a stable code, provisionally:

| Code | Meaning | Worth retrying |
| --- | --- | --- |
| `queue_full` | Too many requests are waiting | Yes, with `Retry-After` |
| `wait_expired` | The wait limit passed first | Yes |
| `model_does_not_fit` | It cannot fit without unloading something protected | After something is released |
| `load_failed` | The load failed, with the backend's reason | Not automatically |

A load whose outcome is uncertain is reported as such and never retried by Pumas.
`X-Pumas-Load: never` on an unloaded model gets today's "not served" refusal.

### Owner settings

The on/off switch, pins, memory limits, load defaults, wait and queue limits, and
each app's highest priority and longest reservation belong to the owner. They are
set in the Pumas GUI through the desktop's JSON-RPC, not under `/scheduler`. The
GUI also shows the queue. Until callers are identified this separation is a
convention: any local program can reach the loopback listener.

Enforcing limits per app needs caller identity. The endpoint keys proposed in
[ADR 0018](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0018-remote-providers-access-policy/docs/adr/0018-remote-providers-access-policy.md)
would provide it, and its usage records are where per-request provenance should
build, not a second ledger in the scheduler.

An external app cannot replace the scheduler's decisions. If it stopped
answering, it would stall every request.

### Pantograph's own interface

Workflow and provenance routes belong to Pantograph. Pumas could forward
`/pantograph/...` to a running Pantograph so that clients need one address. That
is optional and is not needed by any stage below.

## Stages

1. **Load on demand:** shared loads, load defaults, `X-Pumas-App`,
   `X-Pumas-Max-Wait`, `X-Pumas-Load`, unloaded models in `/v1/models`, status,
   cancellation and the refusal codes. A model that does not fit is refused.
2. **Automatic unloading:** idle eviction, pins, reservations, preview and events.
3. **Ordering:** switch limits, priorities, groups and plans.

Stage 1 removes most manual starting and stage 2 most manual stopping. Each is
useful without the next. All three are targeted at v0.10.0 and land in this
order.

Two other changes aimed at v0.10.0 affect them:

- Local Ollama inference is removed, so the scheduler does not need to load or
  unload Ollama models. If a stage lands before the removal, Ollama models are
  not eligible for on-demand loading.
- [ADR 0018](https://github.com/MrScripty/Pumas-Library/blob/docs/adr-0018-remote-providers-access-policy/docs/adr/0018-remote-providers-access-policy.md)
  (proposed) adds endpoint keys and a usage ledger. No stage waits for them. Per-app
  limits are enforced only once the keys exist.

## Gateway Direction

- Advertise configured, compatible library models that are eligible for serving,
  including unloaded models with a valid backend/profile route. Catalog presence
  must remain distinct from loaded state, resource availability and readiness.
  Today `/v1/models` lists only models a request can be routed to now, so this
  changes a documented promise and needs a contract update.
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
  Gateway exposure and client authentication also need an explicit policy.
- Preserve provider capabilities and clear unsupported-operation errors rather
  than implying every engine supports the same inference operations.

## Constraints To Preserve

Backend/library use remains standalone; GUI and inference plugins remain
optional. Uncertain loading outcomes must not trigger automatic mutation retries.
New llama.cpp catalog entries may be added live, while removals and changed paths
remain pending until profile restart, as explicitly approved by the user.

## Open Decisions

- Which models are eligible, and how their identities stay stable.
- Where load defaults come from: the last successful run, a value Pumas
  computes, or one the owner must confirm.
- How a pin is recorded, given that `keep_loaded` is on by default today.
- Whether a request waiting for a load counts as owner activity and pauses
  connector sharing.
- The default wait and queue limits, and what a streaming client receives while
  it waits.
- Whether the refusal codes join the model operations contract, and their HTTP
  statuses.
- The required access-isolation boundary for backends.
