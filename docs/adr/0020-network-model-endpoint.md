# ADR 0020: Network access to the model endpoint

Status: Accepted for v0.10.0 (2026-12-25). The owner asked for this access. The
owner has not yet answered the issue's design questions, so every choice in
[Decisions](#decisions) is a **default chosen by the project, and the owner may
change it**. Each one says what changing it takes.
Issue: [#377](https://github.com/MrScripty/Pumas-Library/issues/377).

It builds on the endpoint keys, grants, usage records and budgets of
[ADR 0018](0018-remote-providers-access-policy.md) and the secret store of
[ADR 0016](0016-one-secret-store.md).

Affected boundaries: a new listener in `pumas-rpc` (`network_listener`), a new
kind of secret in `pumas-core`, additive JSON-RPC methods, `pumas-rpc` flags,
the desktop contract and the Access page.

## Context

Pumas answers only programs on the same computer. An app in a Docker container
or on another computer cannot use its models, and the desktop app's port
changes at every start.

The existing server cannot simply be opened. It carries `/rpc`, the
unauthenticated administration of the whole app, and it takes a `/v1` request
without a key as the owner's. The
[intent and distribution brief, section 17](../brief/intent-discovery-distribution.md#17-do-not-simply-expose-the-existing-rpc-server-over-the-network)
rules that out.

## Decisions

### 1. Interfaces

Off by default. The person picks one address from a list that Pumas discovers.
Each entry says in plain words who can reach it: programs on this computer,
containers on it, the devices of a network or VPN, or the internet. Nothing is
preselected, and there is no "all interfaces": `0.0.0.0` and `::` are refused.

The setting names the interface as well as the address. If the pair is not
present, Pumas does not listen, says so, and starts once it is back. Access that
was on when Pumas closed is on again at the next start.

- *To change:* listening on several addresses needs a list in the settings and
  one listener for each. "All interfaces" would also need the plain-HTTP rule
  below to refuse it.

### 2. Encryption

Traffic that can leave the computer always uses TLS, with one of:

- a certificate Pumas makes, whose SHA-256 fingerprint and PEM text are shown so
  that clients can trust exactly that certificate;
- a certificate and key that the person supplies.

Plain HTTP must be chosen explicitly. It is accepted only for a loopback
address or a virtual network that exists only on this computer, such as
Docker's bridge. Pumas proves the latter from the kernel: the address belongs to
a bridge, and every port of that bridge is one end of a `veth` pair whose other
end is in another network namespace, as a container's is. The proof is repeated
for each connection. Without it, plain HTTP is refused with the reason. A
caller must also have an address on such a network, because Linux answers for a
bridge's address on its other interfaces too; with TLS on such an address that
holds as well, so who can connect is always what the list says.

The proof ends at the other namespace. Someone with administrator rights who
connects a container's end of the pair to a network card inside the container
makes a way out that Pumas cannot see. Docker does not do this. Only Linux can
give this proof; on macOS and Windows, plain HTTP is for loopback only, which is
where Docker Desktop delivers `host.docker.internal`.

The private key is kept only in the OS keychain. Without a keychain, TLS is
refused with the reason.

- *To change:* plain HTTP on a trusted LAN would take one more accepted case in
  the address check, and would send keys and prompts in the clear. Mutual TLS
  or a Pumas certificate authority belongs to node identity, which is later
  work.

### 3. Keys

Every request needs one of ADR 0018's endpoint keys, whatever the owner's
setting for `/v1` on loopback says. That includes reading one artifact by its
id, which loopback allows without a key. No caller is ever the owner. There is
one key system.

- *To change:* unkeyed access would need a principal of its own in the access
  policy, with its own grants and budgets.

### 4. Scope

A remote caller can list and call models that are already served, or cloud
models it was granted, and can read or delete the artifacts it made. It cannot
serve, unserve, install or administer anything.

The listener has its own router, built from an allow list. `/rpc`, `/events/*`
and the window's other routes do not exist on it. Every route of the main server
must be listed as exposed, or as withheld with a reason; a test fails when one
is not.

- *To change:* letting a key serve models needs a new kind of grant in the access
  policy, then a route.

### 5. Firewall

Pumas never changes a firewall or a router. It says what the system may ask and
how to check, for the platform it runs on.

- *To change:* adding a rule needs elevated rights and an undo, on each
  platform.

### 6. Headless

`pumas-rpc` takes the same settings as flags. Flags apply to that run, are not
saved, and cannot be changed from the window. If they cannot be met, `pumas-rpc`
exits with the reason instead of running without the access it was asked for.
A certificate and key given as files are read at start and not copied: the
person already keeps that key in a file of their own.

- *To change:* saving the flags means writing them to the settings file at
  start.

### 7. Address

The person sets the port, and it stays the same across restarts. A port in use
is an error with a reason; Pumas never picks another.

- *To change:* a fallback port would break saved base URLs, so clients would
  first need discovery.

## How it is kept safe

**Before a key is accepted**, everything is bounded: connections in total and
for each source, the TLS handshake, the time to send a request head, and the
size of that head. When connections without a key fill every place, the source
with the most gives one up, so a few sources cannot keep the others out. No
body is read. A source is the peer's IPv4 address or IPv6
`/64`, taken from the connection; headers such as `X-Forwarded-For` are never
read. Answers to wrong keys are delayed, longer each time, for that source only.
A right key is never delayed by someone's wrong ones. Keys are compared in
constant time.

**Web pages.** A request that carries an `Origin` header is refused, and there
is no CORS. `Host` must be the address, or a name the person listed, so DNS
rebinding does not work.

**The owner comes first.** Network requests have their own admission, smaller
than the gateway's, with a share for each key. For each local model, they leave
the owner a slot when its runtime has more than one, and run one at a time when
it has not. Others wait their turn in the listener, not in the runtime's queue.
Turns are given in the order they were asked for. llama.cpp runs each text to
embed or rerank, and each question to a decision model, as a request of its own,
so it gets a list in parts of that size, and no further part once the caller has
left.

**One key cannot hold up another.** Memory for bodies is counted as they
arrive, with a share for each key. A client that takes nothing of its answer
for 30 seconds is disconnected.

**Ending access.** Revoking or replacing a key, or turning the listener off,
closes the connections that use it at once. The request then ends as it does
when a caller leaves. Turning it off does not wait for a change under way or a
keychain that does not answer. If "off" cannot be saved, the listener is still
closed, and the answer says that it would be on again at the next start.

**What a request may contain.** The runtimes' own servers stay on loopback, and
nothing is relayed to them except a request Pumas built or checked. On this
listener, a body may hold only the fields listed for its route, and media must be
inside the request. A part that names a URL or a file is refused. A runtime never
gets such media as it was sent: Pumas decodes each picture and recording and
passes on a PNG or a WAV that it wrote. It does so only once the key may use the
model. Large pictures are scaled down, and what reading them takes in memory is
counted beforehand. A picture's colour profile is not passed on. Reading ends when
the caller leaves or Pumas quits, and these requests do not wait for the files of
a connector's callers. Video is refused, because Pumas cannot decode it. Files for
a cloud model go to the provider by the rules of its plugin. The same rules hold
for calls to local models that a connector brings. Their clients add fields of
their own, so there a field Pumas does not know is left out rather than refused,
at the top level as inside a message, and never reaches the runtime. The caller is
not told, except of a field that Pumas knows to ask for another answer: media
where the route takes none, `n` above 1, and those that the
[contract](../contracts/model-operations-v1.md#through-a-connector) lists, such as
`negative_prompt` for an image, `instructions` for speech and `json_schema` for a
chat. Those are refused by name. Numbers by which a runtime makes room are held to
the model's context. Waiting too long for the files of other requests is answered
as being busy (503), and a file that itself takes too long is refused.

**Records.** Requests are in the usage ledger under the key that made them, and
count against its budgets. Logs hold no keys, prompts, answers or bodies.

## Alternatives

- **Open the main server with keys on `/v1` only.** One mistake in a route or a
  middleware would then expose the administration of the app.
- **A reverse proxy the person runs.** It still works, but `Host` checks and
  streaming make it hard to set up, and it cannot see grants.
- **SSH or a VPN only.** Good advice for access over the internet, but no answer
  for a container on the same computer.
- **Let the connector listener of ADR 0017 do it.** It serves strangers under
  aliases, one connector for each listener, and gives way to the owner by
  cancelling calls.

## Consequences

- Clients must be told to trust the certificate Pumas made. A new certificate,
  needed when the address or names change or the old one expires, has a new
  fingerprint.
- A headless computer needs a keychain, such as GNOME Keyring, because endpoint
  keys and the certificate's key live only there.
- Clients that send fields Pumas does not list for a route are refused with the
  field's name.
- Node identity, discovery on the network and Pumas-to-Pumas use stay later
  work ([capability discovery fabric, sections 14 to 17](../brief/capability-discovery-fabric.md#14-give-every-node-a-durable-cryptographic-identity)).
