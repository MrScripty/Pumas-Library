# ADR 0021: A request scheduler in the gateway

Status: Accepted for v0.10.0. The owner decided on 2026-12-25 that it ships as
the release's last feature. The six decisions of 2026-12-24 under
[Owner decisions](#owner-decisions-2026-12-24) are the owner's. Every numbered
item under [Decisions](#decisions) is a **default chosen by the project, and the
owner may change it**; each says what changing it takes.
Issue: [#471](https://github.com/MrScripty/Pumas-Library/issues/471).

The [gateway brief](../brief/unified-inference-gateway.md) explains the design:
the rules, request headers, routes and stages. This record settles what it left
open and wins where the two differ.

It builds on the access policy, budgets and usage ledger of
[ADR 0018](0018-remote-providers-access-policy.md), the library volumes of
[ADR 0019](0019-self-contained-library-volumes.md) and the callers of
[ADR 0020](0020-network-model-endpoint.md).

Affected boundaries: a new crate `pumas-scheduler`; the gateway in `pumas-rpc`;
two files in the launcher data; additive `/scheduler` routes, `/v1` fields and
error codes, JSON-RPC methods and the desktop contract; the app's window.

## Context

A request for a model that is not loaded is refused, so people start and stop
models by hand. Two apps that need two large models cannot share one GPU, and a
cloud request is refused when running requests hold a budget for a moment.

What exists (`dev/v0.10.0`, 2026-12-29) and is reused:

| Exists | Used for |
| --- | --- |
| One lookup matches every request to a model and decides access (`find_selected_served_model`) | The one place a request waits |
| Endpoint keys, so callers have an identity | Who may cause a load, highest priority, fair turns |
| A usage record that lives as long as its request | Which requests are in flight on which model |
| `serve_model` and `unserve_model` of the serving manager | Every load and unload |
| Memory estimates and samples of the Run panel (`get_model_run_options`) | Whether a model fits |
| Budgets, reservations and spend caps in the ledger | Money. The ledger refuses at once; waiting is new |

Not there yet: the settings of a model's last run, a count of requests in flight
for each model, any queue, and a share of the gateway for local requests.

## Owner decisions (2026-12-24)

1. The scheduler lives in the gateway. Workflow scheduling stays in Pantograph.
2. A model loaded on demand uses the settings of its last successful run, or
   settings Pumas computes when there is none.
3. An owner's request that waits for a local load pauses connector sharing.
4. The cost and concurrency of cloud models are accounted for.
5. A request may wait instead of being refused.
6. An app may cap its own spending.

Also the owner's rules: off by default, and nothing changes while it is off; a
request is never moved to another model; a load with an unknown outcome is never
repeated; shared connector calls never load or unload anything.

## Decisions

### Loading

**D1. Which models can be loaded on demand.** Library models with a recorded
successful run, and any other library model Pumas can compute settings for when
it is asked for. `/v1/models` adds only those with a recorded run, marked as not
loaded, so that a library of hundreds of models does not flood a client's list.
`POST /scheduler/preview` answers for any model.
*To change:* one filter in the list.

**D2. Names.** The library id, and the alias of the recorded run. A name that
means two unloaded models is refused as ambiguous. A loaded model always wins.
*To change:* a list of extra names in the settings.

**D3. The last successful run.** Every successful start is recorded for its model
and runtime profile, also while scheduling is off, and nothing but the start's
settings is kept. The latest one is used. The owner can see and remove it.
Computed settings use the profile routed to the model, else the default profile,
else the first one whose runtime can run it, with the device that profile is set
to. A profile that another model fills comes after those with room, unless the
model is routed to it. *To change:* the order is one function.

A request that names no profile uses its model wherever it is loaded, also when
someone starts it on another profile while the request waits. When another model
takes a profile that Pumas had chosen, a profile is chosen again.

**D4. Who may cause a load.** The owner, and an endpoint key only when the owner
allows that key to. This holds on the local and the network listener, because
ADR 0020 lets a network caller only use what is served. A connector's callers
never. A key that may not is told so, and that the owner can allow it, with
`access_denied`. If it was not granted the model either, the answer stays what it
is without the scheduler, so it learns nothing about models it may not see.
*To change:* the default of one switch for each key.

**D5. One load or unload at a time.** Memory is sampled after each, before the
next is decided. *To change:* loads on different devices could overlap once
samples are kept for each device.

**D6. What fits.** The estimate of the Run panel is compared with the memory that
is free in a new sample, less what the owner keeps free (nothing by default). So
memory of other programs is never counted as available. Several GPUs count
together, and a model that can lie partly in system memory may use both kinds;
what is to stay free is taken from its own kind first. When the need or the free
memory is unknown, the load is tried and the runtime decides.
*To change:* the amount to keep free is a setting.

**D7. Not loadable.** A model on a drive that is away or open alone elsewhere, one
that is being moved, or one with missing files is refused with that reason
(`capability_unavailable`, `x-should-retry: false`), before anything is unloaded.

**D8. Failures.** A failed load is reported to every request that waited for it,
and only a new request tries again. That includes a load that failed for memory
although it seemed to fit, because another program took it: nothing more is
unloaded for it. The same holds for a load that someone else began: those who
waited for it are told that it failed, and it is not repeated for them.

The outcome of a load is unknown only when the runtime falls silent, its answers
say nothing, or it does not confirm that a load that was stopped ended. Then requests for that model are refused until the runtime tells what
became of it, the owner starts it by hand, or its profile is stopped or removed. A
router that nothing answers for any more is gone, and its loads with it. A start by
hand asks the router first, and is refused while it still does not answer. A
request stays with the router that has the model in memory. A llama.cpp
router is asked again at the next request, and one that Pumas started is asked all
the time, so this mostly settles without a person. Only an answer that the router
was asked for after the load ended counts: an earlier one may be from before the
load, however late it arrives.

**D8a. A load outlives its requests.** A large model on a hard disk can take longer
than a request may wait. The request is then refused with `wait_expired`, but the
load goes on, and the next request uses it. Requests for a model that is loading
join its load, so a client that keeps retrying never causes a second one. The same
holds when every waiting client leaves. The status shows the load, how long it has
run, and how long it took the last time.

A load on llama.cpp has no time limit, by hand or on demand. It is followed for as
long as the server says that it is loading and its process lives, and given up
after 60 seconds without such a sign. The status shows since when it runs, and the
owner can end it at any time by stopping the model, its profile, or Pumas. Until
then a router that Pumas started takes no other load or unload, and says so. The other
runtimes report no progress and keep their limits.

### Unloading

**D9. What may be unloaded.** Only a model the scheduler loaded. A setting extends
this to models the owner started. After a restart of Pumas, a running model counts
as the owner's. So does one that the owner started by hand after the scheduler had
loaded it, and one whose load the owner began and a request went on with. Never
one with a request in flight, a pin or a lease. The least recently used goes
first, and nothing is unloaded unless the new model then fits and can still be
loaded: its drive may have gone while its request waited. A runtime that works for
somebody who did not come through Pumas is left alone.

A model that can lie partly in RAM, as those of llama.cpp do with automatic
settings, runs many times slower there. So unused models make room for all of it
on the GPU, also when RAM would have room. For those in use it waits, by the turns
of D17 and D18, for half the time its request may wait; a switch takes seconds,
and a model in RAM stays slow. If there is still no room, or a lease, a pin or the
owner's own model is in the way, it takes what there is of both. What such a model
gives back is measured by the free memory before and after its load, because
llama.cpp makes the context as long as fits and so often fills the GPU. If another
program took memory in that time, too much is expected back. After an unload the
memory is therefore looked at again before anything else happens. What an unload
gave back can show late, so such a model loads some seconds after it, also when
there is room. *To change:*
prefer RAM to a switch, in one place.

All of this is asked again, with a new look at the memory and at what is served,
immediately before the runtime is told to unload. Until then the unload is only a
plan: a request that arrives runs on the model, and the plan is dropped. From then
on no new request runs on it: it waits, and has the model loaded again. One that
cannot have that, because it may not cause loads or because the drive of the model
is away, waits for the end of the unload, which the runtime can refuse. It runs if
the model stayed, and otherwise is refused with that reason. It takes no place in
the queue, and with `X-Pumas-Load: never` it does not wait at all. If the owner
starts a model during its unload, the start waits for the unload to end, so that
it is not undone. While the owner starts a model, nothing is loaded or unloaded on
demand.

An unload is over when the model is gone. A llama.cpp router accepts one at once,
calls the model loaded until its process has ended, and would load it again for a
request that arrives meanwhile. So Pumas asks the router until the model is gone,
for up to 15 seconds, and only then looks at the memory. A model that stays is
loaded as before and stays whose it was, and the reason is told. This goes on when
the client that asked for the unload has left.

**D9a. The owner's own unload always ends.** An unload by `unserve_model` is not
refused because the model is in use. From that moment the model takes no new
request, and the unload waits for those that run on it, also for shared connector
calls and for what the runtime says it does for others. The serving status shows it
under `unloads`, with the number it waits for. There is no time limit, because only
the owner knows whether an answer is worth the wait. With `force`, at once or later
while it waits, the running requests are ended: each gets an error that says so.
Meanwhile the scheduler counts the model as in use, so other models are still loaded
where there is room, and one that needs its memory waits for it.

If a runtime that Pumas started then does not let go of the model, Pumas ends its
process. When other models run in it, that takes `force`, and the answer to an
unload without it names them (`force_also_stops`). Pumas never ends a server it did
not start; there the owner is told why the model stayed. Until the model is loaded
or unloaded anew, the serving status keeps that reason (`failed_unloads`), for a
window that did not wait for the answer. A forced unload does not wait for a load on
the same runtime either: it is ended with the runtime. Two who unload the same
model get the same answer, and one of them can force it for both. With loading on
demand, a request that came during the unload waits for its end and then has the
model loaded again, as after any other unload.

A request is in flight until its answer has been delivered or its client has left.
Work that goes on after the client left does not keep a model loaded: Pumas cancels
it, and nobody gets its result. stable-diffusion.cpp is told to cancel the job.
trellis.cpp cannot cancel, so Pumas restarts it; the model counts as loading until
it is back, and stays whose it was. Torch refuses to unload while its device still
ends such work, and the unload is then tried again.

When only requests in flight or leases are in the way, the new request waits for
them. When a pin or the owner's own model is, it is refused, and the refusal names
the model. The status keeps the last loads and unloads with their reasons, in
memory only. *To change:* the default of one switch.

**D10. A pin is its own setting**, a list of models. `keep_loaded` does not count,
because the Run panel turns it on for every start.

**D11. Idle models stay loaded** until memory is needed. The owner can set a time
after which an idle model the scheduler loaded is unloaded, which gives the GPU
back to other programs. *To change:* a default for that time.

**D12. Leases** last 15 minutes unless renewed, or less if asked. The owner sets
the longest. Only a caller that may cause loads gets one. Asking again for the same
model renews it. A key that is revoked, or loses the model or the leave to cause
loads, loses its leases. An app that can no longer be reached so keeps a model
loaded for that time at most, and the owner can end any lease.

**D12a. There is no event stream.** The brief had `/scheduler/events`. The status
says the same, with the last changes and their reasons, and is cheap to read once a
second, as the Requests page does. A stream would hold a connection for each app
that watches. *To change:* it can be added later without changing anything else.

### Waiting and ordering

**D13. Time.** At most 10 minutes, the default read timeout of the OpenAI
clients. The owner can change the limit, and a request can ask for less. Loading
counts as waiting.

**D14. Places.** At most half of the requests the gateway admits may wait, so
model lists and requests for loaded models always find room. This follows from
the gateway's own bound. One caller gets half of the places, unless nobody else
can call. The owner can set fewer. A request from the network also holds one of the
network listener's places while it waits, so at most half of those, in all and for
each key, are for waiting. Its body stays in memory while it waits, so a few very
large bodies can fill the listener's share of memory before the places run out.

**D15. What a streaming client gets while it waits: nothing.** The status line is
sent when the request starts, so that a refusal still has its status. The wait
shows in `GET /scheduler/status`. *To change:* SSE comments, at the price of
refusals inside a stream with status 200.

**D16. When waiting cannot help,** the request is refused at once: the model would
not fit even if every model that may be unloaded were gone. If only requests in
flight or leases stand in the way, it waits.

**D17. Turns.** Highest priority first, then the caller served longest ago, then
first come first served. A caller is the owner or an endpoint key. The apps that a
caller names with `X-Pumas-App` take turns among themselves, so a label alone
never gives more than the caller has. Of callers served at the same moment, the one
whose waiting request came first goes first.

**D18. Switching.** Requests for a loaded model may go ahead of one that needs its
memory, eight times by default; then it is that request's turn whatever its
priority, and it makes way for nobody who came later. From then on new requests
for the loaded model wait too, so that it falls idle. If several models have to
go, that holds for each of them, also for one that is idle already; otherwise they
would hardly ever all be idle at once. They also wait at once when they matter
less than the request that needs the memory, except while something else is
loaded, because nothing could go on then. A model that has to go is chosen anew
each time something changes, a leased one last. After the loaded model falls idle,
the switch waits only if that model's requests have been following each other
faster than it takes to load it again, and no longer than that load took, and only
if they matter as much as the request that waits. Both times are measured. While a
lease, a pin or somebody who uses the runtime without Pumas is in the way, nobody
is held back or waits behind that request, because that would not help. If one of
several models in use would do, the one whose requests began last goes, and what
was held back for a request once is held back until it gets on, so that it does
not wait for one model and then for another without end.

A model for which there is room is loaded although others wait before it, unless
one of them has its turn and would then lack the memory. In the same way a model
that needs only others to go than those before it does not wait for them. A call
through a connector, and one that does not want to wait, is refused by a model
that makes way, as by one that is not loaded.
*To change:* the count is a setting.

**D19. Priority.** An endpoint key gets at most `normal`, unless the owner allows
`interactive`. A higher wish is lowered, and the response names the priority used.

**D20. Left out of v0.10.0: plans and ordering by group.** A plan is only advice.
It would load models that nobody has asked for yet, and a lease covers the case
that matters. D18 already keeps requests for one model together, and ordering by a
self-declared group would let an app overtake others. `X-Pumas-Group` stays for
spending and reports, and is shown in the queue. Both can be added later without
changing anything.

### Cloud

**D21. Requests at once for each provider:** no limit by default, because
providers do not state how many may run at once. Their 429 answers are obeyed.
The owner can set a limit. A request waits until the time a provider gave, when
that is within its own time, and is refused at once otherwise. The wait follows
the provider: another key ends it, a longer pause than the request may wait
refuses it, and so does a provider that is turned off. One that was sent
already is never sent again. A call through a connector does not wait, and counts
in the limit; one that would break it is refused. Turns are taken for each
provider by itself, by the rules of D17, and a request for one never waits for
another or for a local load. Waiting requests share the places of D14.

**D22. Gateway capacity.** While scheduling is on, a quarter of the generations
that run at once is kept for local models and a quarter for cloud models. The rest
goes to whoever comes first. The brief wanted this with scheduling off too; the
rule that nothing changes while it is off decides. *To change:* drop the condition.

**D23. Money.** The ledger says whether a budget is only held by running requests,
and when one settles. The scheduler counts nothing itself. A request that waits
holds no money. When some comes free, those that wait try again one after the
other, in the order of D17; one that finds too little keeps its place, and has not
had its turn. One that gets no answer from the keychain keeps the next one waiting
for some seconds only. After every wait its grant for what it asks, its price and the
provider are looked at again. One whose cost would never fit is refused at once. A
request with a high worst case can be passed by cheaper ones as long as they leave
too little for it, for its own waiting time at most: which budgets two requests
share is for the ledger to know.

### API

**D24. Codes** join the model-operations contract, for the OpenAI routes too:

| Code | Status | Retry |
| --- | --- | --- |
| `queue_full`, `wait_expired` | 503 | `Retry-After` |
| `model_does_not_fit` | 503 | `x-should-retry: false` |
| `load_failed`, `load_outcome_unknown` | 502 | `x-should-retry: false` |
| `cancelled` | 503 | `x-should-retry: false` |

The last header is the one the official OpenAI and Anthropic clients read. Without
it they would repeat a load that failed.

**D25. `/scheduler`** is served on the local listener. The owner sees every
request; a key sees its own, and only models it was granted. The network listener
withholds these routes in v0.10.0; its requests are still scheduled.

**D26. Settings** are the owner's, through the window's JSON-RPC, in one file in
the launcher data. A file that cannot be read turns scheduling off and is kept.
The settings that models last ran with are in a file of their own. While that one
cannot be read, nobody can tell which models have such settings, so every load on
demand is refused with that reason instead of using others silently. Models that
are loaded still answer, and the Requests page shows the problem.

A permission counts when the load begins, not only when the request arrives. If a
key is revoked, or loses the model or the leave to cause loads, its waiting
requests are refused at once.

**D27. Without the usage ledger there is no scheduling,** because requests in
flight cannot be seen then. The status says so.

**D28. Backends are not isolated.** Another local program can still call a runtime
directly. The scheduler therefore plans from what it observes: a model that
appears without it is treated as the owner's, and a runtime that reports a busy
slot is not idle. *To change:* keys for the runtimes themselves, which is later
work.

## Structure

`pumas-scheduler` holds the rules and the queue, in memory only. It is told facts
with a time and answers with decisions. It has no I/O, no clock, no async and no
other Pumas crate, so every rule is tested with simulated time. `pumas-rpc` holds
one driver that observes, asks and carries out, and the place where requests wait.

Only the driver tells the rules what is served, one look after the other, so that
no older look can take back what is known since. The status, the preview and the
page answer from a copy of the rules with a look of their own.

The driver never waits for a model's files, because a drive can hang. It asks, and
decides on. Until the answer comes nothing is loaded or unloaded for that model,
and after two seconds the others go on without it. An answer from before a load
or unload ended counts for nothing. A time limit does not end the read itself, so
there is one read at a time of each model's files, and one of the free memory, on
threads of their own. Just before an unload it is asked once more whether the next
model can be loaded. Nothing else is loaded meanwhile, for ten seconds when the
drive hangs just then, and for at most thirty when it is slow.

A restart loses the queue: its clients lose their connection too. Nothing that
was waiting or loading is taken up again.

## Alternatives

- **An outside scheduler, or Pantograph's.** Apps that call Pumas directly would
  bypass it, and if it stopped it would stall every request.
- **Refuse, and let clients retry.** Each client would then guess when, and no
  order or fairness would be possible.
- **llama.cpp's router alone.** It loads on demand and unloads the least recently
  used, but only GGUF models of one profile, by count and not by memory.
- **Unload on any shortage of memory.** It would stop models the owner started.

## Consequences

- With scheduling on, a request can take minutes where it was refused at once.
  Clients with short timeouts should send `X-Pumas-Max-Wait`.
- `/v1/models` can list a model that is not loaded, which its contract excluded.
  This happens only with scheduling on.
- Estimates leave out what a runtime needs besides weights and context, so a load
  that seems to fit can fail. It is then reported and not repeated.
- Without memory telemetry, as on computers without an NVIDIA GPU, models are not
  unloaded to make room on the GPU; only a runtime that holds one model at a time
  is switched.
