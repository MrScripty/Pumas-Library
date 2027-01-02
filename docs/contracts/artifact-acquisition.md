# Artifact acquisition contract

**Status:** Q1 (shared HTTP) and Q3 (S3) are implemented and ship in 0.8.0. Their acceptance gates (AQ-HTTP, AQ-S3) are not yet accepted. Q2 (runtime packages) is implemented after 0.8.0 for the existing Torch installer (see §11); its gate (AQ-PACKAGES) is not accepted. After 0.8.0, S3 import of a whole `s3://bucket/prefix` with credential-chain, profile and loopback-MinIO support, parallel ranged transfer and reasoned refusals is implemented and enabled in every release build (§6, Prefix model import); local MinIO and anonymous AWS evidence is recorded, authenticated AWS and a remote non-AWS service are not.
**Canonical owner:** Pumas acquisition integration.
**Implementation authority:** [Acquisition plan](../plans/artifact-acquisition/plan.md).
**Consumer:** [Runtime installation and model-adapter plan](../plans/runtime-installations-and-model-adapters/plan.md), plus the existing model-library and native/package integrations.

This document owns the semantic handoff. Names below describe required domain values and obligations, not a preapproved Rust signature, JSON schema, endpoint collection or permanent type per row. Choose the smallest API that preserves these facts. The first implementation supplies exact typed constructors/decoders and fixtures here or through linked canonical generated sources before integration.

## 1. Authority and promise

A consumer provides an accepted immutable artifact specification and current authority to obtain/store it. Acquisition produces ordinary local files matching the requested evidence and retains them for the agreed consumption lifetime. It does not import models, install packages, choose runtime builds, execute code, allocate model slots or publish runnable state.

Three boundaries remain distinct:

1. **Resolution:** choose exactly which files and source versions are required.
2. **Acquisition:** obtain and verify those files under owned transfer and storage custody.
3. **Consumption:** validate/import a model, or extract/install/probe a runtime, then publish that consumer's result.

A consumer can fail after bytes are ready. That is not a failed HTTP transfer. The combined UI must preserve both states without marking the overall operation complete early.

## 2. Domain values

| Value | Required meaning | Excluded authority |
| --- | --- | --- |
| Artifact specification | Complete logical file set; source-object/revision evidence; sizes when known; required verification policy; non-sensitive provenance | Transient credentials, runtime readiness, package-solving logic |
| File identity | Selected representation, expected digest/algorithm when available, source-scoped immutable identity/validator, logical destination role/name | URL alone, filename alone, size alone |
| Source reference | Stable provider/configuration reference plus object locator and pinned version/evidence; refreshed access must preserve identity | Permission to change selection or execute a retrieved file |
| Authorization reference | Owned credential/policy handle and allowed destinations/redirect/retrieval behavior | A persisted bearer token, presigned URL in the artifact identity |
| Acquisition demand | The consumer's operation identity and retained request for these bytes, including policy and destination grant | Ownership of another consumer's demand |
| Attempt generation | Exact admitted execution generation; stale work cannot mutate a successor | A timestamp or arbitrary current process assumption |
| Workspace grant | Capability-backed authority to a bounded destination owned by the composition/consumer; mutation rights scoped to acquisition | An arbitrary caller path revived after restart |
| Verified file set | Validated files plus actual evidence, provenance and live use custody; optional per-file verified observations while set remains partial | A boolean promising the model or installation works |
| Consumer settlement | Explicit release or transfer of acquisition custody after consumer completion/failure and required cleanup | Automatic deletion of consumer-published files |

The same file digest may satisfy multiple specifications only when the receiving policy permits it. RuntimeInstallationId and ModelRef remain consumer identities. Do not replace them with acquisition IDs or digests. A source revision is not necessarily a byte digest; retain the distinction in the evidence.

## 3. Resolution and completeness

HF selection pins one concrete repository commit for the selected file set and preserves current file/variant intent. A runtime driver selects the native archive/build. A package owner resolves distribution artifacts. S3 supports explicit object references and explicit multi-file manifests; bounded prefix enumeration must complete and pin each selected object before it can claim completeness. Listings do not promise an atomic package snapshot without a source contract proving one.

Reject duplicate/colliding local logical paths, including collisions between any selected final path and a derived `.part` staging path, as well as file/directory prefix conflicts across that composed namespace. Validate the complete namespace before workspace mutation, independent of manifest entry order, using the same staging-path mapping as workspace operations. The portable collision key normalizes each component to NFC, applies lowercase mapping, then normalizes to NFC again; preserve the original logical path and source key. This rejects canonically equivalent spellings under that comparison but does not claim to reproduce every target filesystem's identity rules. Also reject incomplete source manifests, unsupported representation kinds, contradictory size/digest evidence and unsupported versions. Validate additional target-platform filename collisions at materialization without changing the source key. Encode object keys according to the source protocol, not by treating them as filesystem paths.

An object with only weak/no stable identity can be acquired as one complete transfer under an explicitly weaker caller policy, but cannot silently acquire strong resume/reproducibility or executable-origin guarantees. If the caller requires strong identity, return insufficient-evidence. Preserve current explicitly supported legacy policies without silently upgrading their claims or weakening strict new requests.

## 4. Public surface and state

A deep interface owns submit/acquire, observe/wait, pause/resume, cancel, open verified files, release/settle, and shutdown as necessary to current consumers. Reuse current operation/control handles and public domain facades where possible. No new public planning-session protocol is needed just because internal manifests are immutable.

Validate inbound and outbound wire/persistence representations at their receiving/destination boundaries. In-process consumers retain constructed validated values rather than re-decoding the same JSON. Status/progress is a projection of one owner, not another mutable store.

Illustrative lifecycle:

`Admitted → Transferring ↔ Paused/WaitingForAccess → Verifying → FilesReady → Settled`

Failures and cancellation retain their exact generation and move through owned cleanup or an explicit RecoveryRequired/Uncertain state. These labels do not replace existing domain states or mandate a single enum. Do not claim Paused until no worker still writes the affected destination. FilesReady requires complete selected content and required verification; a partly verified file set can only produce explicitly partial observations.

A disconnected observer does not cancel durably admitted work. Explicit cancellation records the decision, prevents new effects, signals workers, and observes terminal/cleanup effects. Dropping a future or lease wrapper does not prove executor I/O stopped. Synchronous Drop can release a safe local handle or enqueue cleanup with a retained supervisor, not detach required cleanup.

## 5. HTTP representation rules

### Authenticated transport and caller migration

`AcquisitionConsumer::acquire_http` accepts `Into<AcquisitionHttpClient>`.
Existing `reqwest::Client` arguments retain their configuration for requests
without an explicit `AcquisitionHttpSource.authorization` value or URL userinfo. Passing an
opaque existing client with explicit source authorization or detected URL
userinfo now returns a typed
validation refusal before a network request, including for an HTTPS URL. This
is a deliberate behavioral change for authenticated external callers; source
compatibility alone does not preserve their authenticated behavior.

Authenticated callers must construct
`AcquisitionHttpClient::https(their_configured_reqwest_builder)` and pass that
client. This retains proxy, custom CA, timeout, user-agent and redirect options,
but enforces HTTPS on the initial request and every followed redirect. A
custom redirect policy cannot authorize a plaintext downgrade. No global trust
store or caller client is rewritten. Credentials embedded in a caller's opaque
client configuration remain that caller's responsibility; the explicit source
credential channel must use the HTTPS-only constructor. Plaintext literal-IP
loopback credential fixtures exist only in unit-test builds and are not enabled
by the public `test-support` feature or a production constructor.

### Plaintext sources prefer HTTPS

A credential-less `http://` artifact source on a network host is requested over
`https` first: the same URL with scheme `https`, where a default port becomes
443 and an explicit non-default port is kept. Any HTTP response to that attempt,
including an error status such as `404`, is the source's answer. The original
`http://` URL is requested only when the HTTPS attempt gets no HTTP response:
connect failure, refused or reset connection, TLS handshake or certificate
failure, or a timeout of the caller's own client. Certificate failures fall
back too: the caller asked for plaintext, so the fallback is never weaker than
the source URL itself, and artifact integrity comes from the manifest's
size/digest verification, not TLS. Each fallback logs a warning with the host,
the HTTPS port and the reason, never the path, query or credentials. No probe
deadline is added; the caller's client timeouts and the acquisition elapsed
budget bound the HTTPS attempt. An `AcquisitionHttpClient::https` transport
upgrades a plaintext source but never falls back.

Not upgraded: `https://` sources, literal loopback IP sources (`127.0.0.0/8`,
`::1`), whose traffic never leaves the machine, and credentialed plaintext
sources, which remain refused before any connection. `localhost` is a name,
not a literal address, and is upgraded. The scheme is a transport choice only:
Range, strong-ETag, resource-identity and digest checks are unchanged and apply
to whichever response is used.

Continuation still requires a matching strong ETag and total length. For
`github` on `release-assets.githubusercontent.com`, only SAS expiry/signature
and JWT transport-grant fields are ignored in effective-resource comparison.
For `huggingface` on the recognized HTTPS delivery hosts
`cdn-lfs.huggingface.co`, `cdn-lfs.hf.co`, `cas-bridge.xethub.hf.co`, and
`us.aws.cdn.hf.co`, only the known AWS signing/expiry fields are ignored. Origin, port, path, version/query
selectors, response overrides and every unknown query field remain part of
resource identity. Other providers and hosts retain exact URL comparison.
This is bounded HTTP adapter behavior, not S3 acquisition support. Signing
parameter semantics are documented by [AWS SigV4](https://docs.aws.amazon.com/AmazonS3/latest/API/sigv4-query-string-auth.html)
and [Azure SAS](https://learn.microsoft.com/en-us/rest/api/storageservices/create-service-sas).


Source readers use established HTTP parsing/transport facilities and preserve status, headers and representation facts needed by acquisition. Request exact bytes (normally identity content encoding); decompression must not silently alter offsets or the representation being hashed. Inspect every `Content-Encoding` field before exposing the response body: accept no field or exactly one `identity` field, and refuse duplicate fields or unsupported encodings with typed response validation.

Resume requires verified local partial identity, an exact offset/length, and source identity evidence appropriate to that source. With strong HTTP validators, apply the relevant conditional request. Validate the returned range, total length where known, actual byte count and current validator. A `200` full-body response to a ranged request is a refused continuation that preserves the partial file, never data to append or permission to truncate it. A `206` with wrong/missing range evidence is invalid and must contain exactly one `Content-Range` field; duplicate fields are ambiguous even when one value matches the selected offset and length. `304` and `416` are refused in this slice; neither is completion evidence. Any future completion path after `416` must independently verify selected length and the entire local file. Short successful bodies, extra bytes and changed representations retain their owning result rather than becoming success.

The Q1 HTTP continuation checkpoint is private runtime evidence under the same live acquisition service and workspace capability. It binds the acquisition, exact demand and manifest/file selection, workspace owner, initial request URL and effective response resource, strong ETag, observed total, and regular-file prefix identity/length/SHA-256. The prefix digest records bytes actually streamed; hashing an arbitrary existing partial cannot create this evidence. Recheck the prefix through the held parent capability before the request and after the HTTP wait, retaining the same checked descriptor for append. Continue with `Range` and `If-Match` using the checkpoint's strong ETag. A successful continuation response must have that same strong ETag and effective response resource, including origin and path; identical ETag text on another resource is not equivalence. Changed, missing or weak validators, changed resources and `412` refuse continuation without append. A `200` to a conditional range request is refused without altering the prefix, even when validator/resource match. Weak ETags and Last-Modified do not authorize partial continuation in this slice. Loss of either runtime owner, or a missing/conflicting/mutated checkpoint, never authorizes truncation. HTTP may continue an incomplete file when the exact selected manifest supplies a whole-file SHA-256: reopen its regular-file descriptor through the held workspace, observe its actual prefix and offset, validate the returned range and selected length, and verify the supplied SHA-256 over the complete assembled file before publication. This prefix observation binds local bytes only; it does not certify them as remotely verified chunks. Without the supplied digest or a valid live checkpoint, refuse continuation and retain the partial for explicit recovery. Oversized partials also remain retained and refused. A full-size digestless partial is never completion evidence; the only whole-partial shortcut independently verifies the selected expected SHA-256 before publication.

Warm-checkpoint retention is optional and bounded per acquisition service. The number of retained file checkpoints cannot exceed its validated worker capacity, and one checkpoint's encoded metadata is limited to 64 KiB before its record is cloned. These limits are shared by all consumers and service views. Capacity or metadata pressure preserves live checkpoints, the durable demand, and the partial file while skipping retention; it does not change the transfer's pause, cancellation, or failure result. An incomplete later attempt without its exact checkpoint follows the digest-qualified continuation rule or refuses while preserving the partial. Dead workspace owners are pruned during lookup and insertion without extending their lifetime. This bounds checkpoint metadata only; it is not a peak-memory or full resource-envelope qualification.

A source can explicitly decline resume. The download then fails with its partial retained. Starting a fresh transfer that discards retained bytes requires an explicit user-authorized restart; ordinary start, retry and resume never grant that authority. Unknown size is represented as unknown and bounded by consumer capacity; percentage progress is not invented. Zero-byte files and selected file-set completeness have explicit tests.

RFC authority: [HTTP Semantics, RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html), particularly conditional requests, Range, Content-Range and 206/416. These rules are an acquisition use of the protocol, not a new HTTP implementation.

## 6. S3 and other source readers

Source configuration includes endpoint, region where applicable, bucket, addressing style, TLS/approved local-development policy, and explicit credential-provider identity. Preserve object version IDs and conditional reads. Treat ETag as an opaque source validator unless its specific documented checksum semantics are established. A multipart or encrypted-object ETag must not be relabeled SHA-256/MD5 evidence.

The native model facade has two explicit selection contracts. Existing
`PumasApi::import_s3_model(S3ModelImportRequest, control)` requires VersionIds for
every declared member. `PumasApi::import_s3_conditional_model` accepts a
`S3ConditionalModelImportRequest` for one ordinary non-versioned object: caller
endpoint/bucket authority, exact `source_key`, mandatory `Sha256Evidence`, the
logical file path in `import.path`, held `AcquisitionWorkspace`, finite retry
policy and the existing operation UUID/control. It requires HEAD size and a
strong quoted HTTP ETag (rejecting the `W/` weak-validator prefix), and sends
If-Match on every fresh GET. `RevisionStrength::Weak` classifies mutable source
provenance; it does not permit HTTP weak validators. ETag and size are not content
integrity evidence: the required whole-file SHA-256 must match before verified
handoff or receipt issuance. Selection, cancellation, byte verification, descriptor custody and
receipt-bound model publication use the existing owners. Downloaded bytes are
classified and recorded by the download pipeline (below); an incomplete shard
set, a primary that is not a weight file or whose header cannot be read, and an
unacknowledged pickle are refused with the reason. Publication does not establish
backend compatibility or inference.

The conditional single-object request cannot hydrate a prefix, discover or
substitute a VersionId, or supply missing package companions.
Existing versioned manifests/discovery retain their mandatory VersionId contract.
The existing single-object RPC starts accept explicit `read_mode: "conditional"`
with VersionId omitted and mandatory SHA-256. Omitted mode preserves VersionId
requirements. Conditional bundles use explicit authored members as described
below; conditional prefix discovery remains explicitly unsupported.
The existing dialog still submits VersionId selections.
See the [conditional-read contract](../plans/artifact-acquisition/reports/s3-conditional-read-contract-2026-10-09.md)
for response, empty-object and recovery requirements.

The additive native `PumasApi::import_s3_conditional_bundle` accepts
`S3ConditionalBundleModelImportRequest` with 2–32 caller-authored
`S3ConditionalManifestEntry` members. Every member declares its exact object key,
logical path, strong quoted HTTP ETag, SDK-representable size and mandatory
whole-file SHA-256. Pure complete-set validation precedes HEAD: shared manifest
rules check namespace, source size/digest consistency, aggregate size and revision
bounds; an explicit check rejects conflicting ETags for the same raw object key.
Importer-owned paths and exact primary membership are checked before source I/O.
Sequential scope-owned HEAD resolution must match every authored ETag/size before
it can return the entire unchanged authored manifest. It never returns a shortened
selection. This records Weak `s3.explicit_conditional_objects` revision evidence;
the declared hashes supply integrity, and a listing supplies no authority.

The existing shared acquisition owner verifies every selected file before issuing
the complete-set receipt. GET uses the exact per-object If-Match; empty members
require an actual conditional GET as well. The shared model importer proves the
selected package's required companion/index/shard relationships and retains unsafe
format/custom-code policy. Publication uses its existing held descriptors, copied
byte verification, exact receipt and atomic publisher. This is an authored package
selection, not an atomic snapshot of the bucket or a backend/inference admission.
Exact retained demand/manifest/workspace must still match on replay. Cancellation
discards continuation evidence; pause can retain checked live prefix custody, and
cold reopen preserves partial bytes and resumes from the held observed offset under the declared digest and exact conditional/versioned selection. See the
[authored conditional manifest qualification](../plans/artifact-acquisition/reports/s3-authored-conditional-manifest-2026-10-09.md).

The existing anonymous/authenticated bundle RPC starts expose this exact native
capability with explicit `read_mode: "conditional"`. Every one of the 2–32 `files`
members supplies `key`, `logical_path`, `sha256`, `expected_etag` and
`expected_size`; VersionId must be omitted. Size is a canonical decimal string
from `"0"` through `"9223372036854775807"`, preserving the SDK range across JS.
Omitted or `version_id` mode retains the closed existing VersionId member shape;
mixed sets and conditional facts in versioned members are invalid. Pure wire,
shared-manifest and native-reader preflight precede job admission/reservation.
Generated contracts project these closed alternatives for both consumers.

The existing worker retains a typed complete selector, original import intent,
exact record and held physical reservation across explicit same-process retry.
Authenticated retry requires fresh credentials; it cannot silently fall back.
Cancellation drains and clears the live continuation proof; incomplete members
keep their retained bytes and continue from the observed offset under the declared
digest (never silently from zero), while complete files require retained receipt
and current ownership checks. Changed
authored source facts refuse before GET and preserve retained work. A reopened
process can inspect persisted custody, but cannot invent live reservation/retry
authority or start another import over the existing demand. The existing dialog
continues to select VersionId entries; conditional prefix discovery remains
unsupported. See the [RPC qualification](../plans/artifact-acquisition/reports/s3-authored-conditional-rpc-2026-10-09.md).

The optional S3 reader retains `S3ReaderConfig` and anonymous `S3Reader::new`.
`S3Reader::new_authenticated(config, S3Credentials)` consumes explicitly supplied
access-key ID, secret and optional session token for a bounded acquisition.
`S3Credentials::new` admits nonempty printable ASCII without whitespace; access-key
IDs additionally exclude SigV4 credential-field delimiters `/`, `,`, and `=`.
Authenticated signing regions use ASCII alphanumerics and hyphens. Invalid
credentials/configuration fail before I/O with non-sensitive configuration errors.
(The explicitly selected ambient modes of `S3Reader::connect` are described under
[Prefix model import](#prefix-model-import-s3bucketprefix); they do not change this constructor.)
Authentication requires HTTPS regardless of `allow_http`; plaintext literal-IP
loopback signing fixtures exist only in unit-test builds, never via `test-support`.
No ambient discovery, persistence, automatic refresh, anonymous fallback, or
receiving-origin expansion is allowed. Redirects and proxies remain disabled.
The maintained SDK supplies SigV4; Pumas marks credential headers sensitive and
contains remote diagnostics before public errors or durable status can expose
them. Existing anonymous constructors, source identity, VersionId/If-Match,
receipt formats, retry budgets and byte-verification policy remain unchanged.
Selections retain their credential capability in memory through their existing
ownership lifetime; callers scope them to the authorized acquisition.

The optional native `PumasApi::import_s3_model` facade consumes explicit source
facts, pinned manifest entries, a model import spec, a reserved workspace, finite
retry budgets, a retained operation UUID and optional ephemeral credentials.
Its request is not Debug/serde-enabled; only phase/current-file byte progress is
serializable. Selection runs under the same bounded acquisition consumer scope
as transfer. Model publication delegates to the shared descriptor/receipt-bound
`ModelImporter::import_acquired_model` and the existing atomic copied-import
publisher. S3 remains a generic object store: acquisition success, model
publication and backend compatibility are separate outcomes. Since 2026-12-01
every `import_acquired_*` call classifies and records the copied package through
the download pipeline, exactly as an S3 prefix import or a Hugging Face download
does (see *Same pipeline as a Hugging Face download* under Q3-U): the package's
own `config.json` and `README.md` card and the caller's `model_type` hint feed
the same resolver and record builder, and companions (card, license, code) are
recorded. The earlier bounded qualifier ([acceptance contract](../plans/artifact-acquisition/reports/acquisition-model-bridge-2026-10-08.md),
[ONNX structural extension](../plans/artifact-acquisition/reports/acquired-onnx-package-2026-10-08.md))
and its allowlist of model types, layouts and member formats are removed; those
reports are historical. Public signatures, the receipt payload, receipt-bound
publication and the read-only `reconcile_acquired_*` proofs are unchanged. The
vision entry point still cross-checks its two declared GGUF roles and records its
explicit image-to-text selection. Publication never executes package code. The stable demand owner is
`model.s3.workflow`. Neither source access nor credentials enter the importer
payload or progress; no account/source-configuration persistence is introduced.

Control cancellation and finalization have one atomic admission winner.
Cancellation can win through verification but is refused before receipt issuance
once finalization starts. A cancellation acknowledgement is not a stopped-effects
result. Final success follows durable settlement; a drain error preserves any
published result and original failure. Dropping the waiter is interruption, with
shared shutdown responsible for registered effect drainage. Retained custody must
be reconciled under the same operation identity, never implicitly replayed with
new demand identity. Desktop/RPC composition and live-provider acceptance remain
unqualified by this native entry point.

The optional RPC/desktop composition delegates selected bytes to the shared
model facade. The anonymous `start_s3_model_import` retains its existing method; the distinct
`start_authenticated_s3_model_import` takes the same source facts plus explicitly
supplied request-scoped access key, secret and optional session token. Both
require caller-supplied HTTPS origin, bucket, region, addressing, exact key,
SHA-256 and either an immutable VersionId or explicit conditional mode with
VersionId omitted; neither accepts HTTP opt-outs. The closed
credential DTO is Deserialize-only and bounds each value to 4096 printable ASCII
characters without whitespace, with the native access-key delimiter restrictions.
The actual authenticated constructor validates before job/workspace admission.

The backend retains one process-local UUID-correlated safe job/result and drains
it before shared acquisition shutdown. Credentials move into the native job,
never its safe snapshot, receipts, model metadata, caches, telemetry or saved
defaults. One-use password inputs clear before submission waits, on close, mode
replacement and unmount; hooks retain no credentials in task state or refs.
Lost acknowledgement observes the same UUID without resubmitting. Existing local
IPC and direct loopback HTTP carry transient serialized request copies; secure
memory erasure and protection from privileged inspection are not claimed.
The source-only transport bounds/correlates responses, bypasses no security
controls, disables proxies/redirects and contains reflected remote diagnostics
before IPC. Credentialed S3 requires normally verified HTTPS.

Current-file byte observations use decimal strings; cancellation acknowledgement
is distinct from the owned terminal result. Existing import validation,
classification, registration and exact receipt identity remain authoritative.
Retained custody requires explicit reconciliation, never implicit replay.
Controlled HTTPS/RPC and DOM/preload fixtures support this secret boundary;
packaged/browser behavior and real-provider acceptance remain separate.

The additive desktop bundle starts take 2–32 explicit per-file key/VersionId/
logical-path/SHA-256 pins and one exact selected primary weight logical path.
Safe nested primaries and additional weight shards/components are admitted as
source selections; extensions grant no model authority. Native and desktop S3
imports delegate package classification to the shared acquired-model importer.
Complete structural preflight uses
`S3Reader::validate_manifest_entries` plus shared manifest validation before
job/workspace admission; it grants no selection or byte-verification authority.
Importer-owned reserved roots and their normalized aliases/descendants are
refused by `ModelImporter::validate_acquired_payload_paths` before RPC job
admission or native source resolution. The final acquired copy plan reuses
that same rule; wire decoding alone grants no destination authority.
Object existence and returned metadata remain the native resolver's responsibility.
A checked HEAD for the exact immutable VersionId and explicit size zero yields
an empty acquisition stream without GET or an impossible byte range. The shared
workspace writer, SHA-256 verifier and receipt owner still verify and publish
every selected member. Missing/invalid Content-Length or an absent/wrong-version
object fails selection; an empty file never stands for unknown length. GGUF
retains its existing inert auxiliary policy, including empty auxiliary files. Safetensors files and bounded
complete supported packages must satisfy shared config/tokenizer/processor/index/
shard/component closure before registration. ONNX graphs must satisfy the shared
bounded structural class and exact external-tensor closure. Unsupported packages
and custom code remain refused; registration does not establish backend
compatibility or inference readiness.
Public range reads remain nonempty; selection and `s3/manifest.rs` identity
implementation are unchanged. Anonymous/authenticated single-object wire shapes remain unchanged;
bundle authentication uses the same ephemeral credential DTO and constructors.

`S3ModelImportControl::subscribe_bundle` adds safe aggregate observations without
changing the existing native progress struct or subscribe method. Optional
`AcquisitionHost::file_started`/`file_acquired` callbacks default to no-op and
observe the existing sequential acquisition loop; they neither mutate custody
nor own retry, verification or publication. Explicit file boundaries avoid
inferring transitions from resetting byte counts. Acquired staging bytes plus
current attempt bytes form total observed progress, with known total size only
after complete selection. Retries may decrease observed bytes. File counts and
full totals do not prove complete-set verification, registration or receipt
settlement. The additive bundle getter wraps the existing outcome with this safe
running progress; terminal results keep existing exact custody/publication facts.

Explicit multi-file S3 selections identify each object by the pair of its exact key and VersionId. Their manifest files encode that pair as a JSON tuple in the opaque `source_key`, so different versions of one key may have different size/digest evidence. Conflicting evidence for the same key and version remains invalid. Per-object revision pins and reader requests preserve the raw protocol key and VersionId; single-object selections retain their existing raw `source_key`. Retained manifests are not rewritten.

Use one range per S3 GetObject call and bounded parallel calls only when the supported reader and identity contract permit them. Pagination failures or capacity limits produce incomplete/unavailable manifests, not silently shortened file sets. Recheck the exact version/evidence when refreshing credentials or location. Capability differences of compatible endpoints produce explicit unsupported results.

The optional `S3Reader::enumerate_prefix` is an additive, in-memory discovery
operation for an explicitly authorized raw prefix on a general-purpose versioned
bucket. `S3PrefixLimits` supplies positive page, object, per-page XML byte and
total XML byte bounds; page size is 1–1000, each XML response is at most 1 MiB,
and the reviewed XML guard additionally limits parsing to 4096 nodes and refuses
DTDs. The reader's existing caller-supplied operation timeout covers the complete
pagination and subsequent HEAD pinning, rather than restarting a service-wide
deadline per page. Requests remain sequential, with SDK retries disabled and no
delimiter, encoding conversion, Requester Pays or source/credential discovery.

Each listing uses the same SDK/closed transport/diagnostic scope as reads. The
transport permits only an annotated ListObjectsV2 GET with HTTP 200, bounding the
stream before SDK buffering. The promoted reviewed XML guard requires exact
agreement with SDK-decoded completion, tokens, selection/count fields and every
key/size/ETag. Missing, duplicate, ambiguous or contradictory completion evidence,
changed scope echoes, grouped/encoded results, cyclic tokens, duplicate or
non-lexicographic keys and out-of-prefix or unsupported keys fail closed. Raw
prefixes are not turned into directory prefixes. Tokens are ephemeral and never
part of a manifest, receipt, debug representation or log.

Only a complete final page can proceed to sequential conditional HEAD observations.
Each HEAD must match the listed size/ETag and supply an immutable, non-null
VersionId under the existing validation policy. Missing/racing objects or failed
pages return no listing; exhausted capacity is typed `S3PrefixError::Incomplete`.
Other failures wrap the unchanged reader error contract. `S3PrefixListing`
contains ordered immutable observations, no credentials or read capability;
its Debug shows counts, and each object's Debug is redacted. A successful listing
is still not an atomic multi-object snapshot or a ready artifact set. Callers
choose exact logical paths and supply authoritative SHA-256 evidence, then use
the existing explicit manifest/acquisition/import path. Its VersionId range pins,
namespace validation, verification, receipts, retry policy and persistence formats
remain unchanged.

The additive desktop prefix discovery starts (`start_s3_prefix_discovery` and
`start_authenticated_s3_prefix_discovery`) require an explicit HTTPS origin,
region, bucket, addressing, raw prefix, operation UUID and 100–30000 ms deadline.
`get_s3_prefix_discovery` observes that same UUID; lost acknowledgement never
resubmits source access. `cancel_s3_prefix_discovery` requests cancellation;
Running remains nonterminal until the existing owned S3 worker finishes. Imports
and discovery share one bounded worker admission, and shutdown cancels and drains
it. The facade applies the requested whole-discovery deadline around enumeration;
the native reader is configured with a bounded one-second margin to prevent its
transport timeout from racing the typed Deadline result. Credentials use the existing Deserialize-only one-request channel and are
held only by the transient native reader, never safe observations or persistence.

Discovery reuses core enumeration with page size 16, eight pages, 32 objects,
64 KiB per-page XML and 256 KiB total XML. Complete alone contains ordered exact
key/VersionId/opaque-ETag/decimal-u64-size observations and page count, including
an empty complete listing. Projection additionally bounds ETag to 1024 bytes and
serialized result to 60 KiB within the existing 64 KiB transport envelope.
Incomplete (capacity), Deadline, Cancelled and Unavailable expose no partial
objects; rejected/not-found/idle observations grant no selection. Output schemas
are closed, including object entries, before privileged IPC forwarding. No
continuation token, reflected provider error or credential is returned.

The existing import dialog uses a 15-second discovery deadline. Users explicitly
choose each primary/auxiliary object, enter logical output paths and authoritative
SHA-256 values, then submit the unchanged single/bundle import commands. ETags and
listing sizes never stand in for digests. Selected pins are scoped to the exact
endpoint/region/bucket/addressing and are cleared when it changes. Source query
changes discard/cancel stale discovery; close/unmount cancels discovery without
cancelling an existing import. Discovery opens no workspace/acquisition consumer,
creates no receipt or model, and installs nothing. No automatic import, source
configuration persistence, core reader policy change or real-provider acceptance
is implied by this additive RPC/desktop facade.

Desktop retained-transfer retry is explicit and same-process only.
`get_s3_transfer_retry` reports availability for the observed operation;
`retry_s3_model_transfer` accepts only that operation UUID and optional fresh
one-use credentials. It cannot replace the source, key/VersionId/path/digest pin
set, acquisition identity or import intent. The process must still hold its
original physical reservation, and both the core operation and outer workspace
scope must have drained before retry becomes available. A distinct attempt token
fences late completion even though the operation UUID remains unchanged.

Before source work, retry rechecks the exact durable acquisition record,
receipt absence, admissible Transferring/FilesReady phase and held root/stage
identity. Publication or uncertain custody does not authorize retry. Completed
files retain their acquisition receipts on reuse; incomplete files resume under the selected digest and exact conditional/versioned read, or remain retained with a refusal. Prior
credentials are discarded and authenticated retries require new inputs. A lost
acknowledgement causes observation of the same operation, never automatic replay.

`inspect_persisted_s3_imports` is a bounded read-only projection of at most 32
owned records and recorded publication bindings. It cannot recreate physical
custody, admit retry, reconcile publication or prove that a model is available.
Cold retry remains unsupported; restart preserves retained work for inspection.

Files of an S3 import that did not finish stay in its working folder
(`launcher-data/.s3-import-<operation>`, or the prefix import's library stage)
until someone discards them; nothing removes them on its own, because they may be
the only copy a retry could continue from. `PumasApi::s3_import_leftovers` and the
RPC `list_s3_import_leftovers` find them on the disk, also after a restart or a
killed process, with their size and state. `PumasApi::discard_s3_import(operation)`
and the RPC `discard_s3_import` remove one of them:

- The request names an operation, never a path. The folder is opened through the
  authority that made it, its identity has to equal the one in the acquisition
  record, and links in it are removed, not followed.
- A running import is refused (`running`; `publishing` once its files are being
  added to the library), as is a second discard at the same time (`discarding`).
- A folder with files but no record (`no_record`), or whose record names another
  drive or library (`record_mismatch`), is listed with its path and the reason,
  and is never removed. A desktop import's record without a folder can be
  discarded whatever drive it names, so it does not hold back other imports after
  `launcher-data` moved.
- A folder that cannot be read (`unreadable`) is listed and not removed. It does
  not hide the others.
- The record is settled before its folder is removed, so it never promises files
  that are partly gone. It becomes `Withdrawn`, and a receipt that was issued for a
  refused publication goes with it; it then no longer keeps new imports from
  starting. When the library proves that the model was published, the use is
  settled as `Adopted` instead. When the library cannot be read, the request fails
  and nothing is removed. When it can be read but does not settle the question,
  because the model changed since or another model's receipt is damaged, the files
  are listed as `unknown`, with the model when it is known, and can be discarded.
  The model library is never changed.
- A prefix import whose files were adopted into its stage but never published also
  becomes `Withdrawn`: a later request with its operation must not publish them.
- When a removal fails, the remaining files stay listed and the same request can be
  repeated.
- A desktop import that is refused before its folder exists, for example because of
  an earlier one's files, reports `retained_work: false`. The next one can start as
  soon as the reason is gone. So does a prefix import that fails after its stage was
  moved into the library.

### Prefix model import (`s3://bucket/prefix`)

`PumasApi::import_s3_prefix_model(S3PrefixModelImportRequest, control)` and the
RPC `start_s3_prefix_import` import the model found under one explicitly
authorized prefix. They exist alongside the explicit pin/digest contracts
above; those remain unchanged.

- **Location.** `S3Uri::parse` splits `s3://bucket/prefix`. A prefix without a
  trailing `/` names a directory, or one exact object when a key equals it.
  `S3ReaderConfig::aws(region, bucket, timeout)` derives the AWS regional origin
  (virtual-hosted for dotless buckets, path otherwise). Any other origin
  (MinIO, Cloudflare R2, Backblaze B2, Wasabi, Ceph RGW) is a custom endpoint
  with explicit path or virtual-hosted addressing and region (`auto` for R2).
  A wrong-region refusal on an AWS-derived origin is followed once to the
  region the store names in `x-amz-bucket-region`; custom endpoints never are.
- **Authentication.** `S3Reader::connect(config, S3ReaderOptions)` takes one
  explicit `S3Authentication`: `Anonymous`, `Explicit(S3Credentials)`
  (request-scoped, never stored), `DefaultChain` (environment, shared
  config/credentials files including SSO and `credential_process`, web
  identity, ECS and EC2 instance metadata) or `Profile(name)`. Ambient modes
  use the maintained `aws-config` providers over Pumas' own reqwest transport
  (no proxy, no redirects, bounded bodies; the `aws-config` default HTTPS
  client is excluded), are resolved once before any object request, and are
  refreshed by the SDK's default identity cache for the reader's lifetime. When
  a refresh of instance-role credentials fails, the last ones stay in use. A
  mode that yields no credentials fails with `CredentialsUnavailable`. In
  `DefaultChain`, an `AWS_PROFILE` that names no existing profile is skipped and
  the later sources are tried; `Profile(name)` never falls back. Pumas never
  writes credentials; a saved source refers to a profile, not a secret.
  Signed plaintext is admitted only to a literal loopback origin (`127.0.0.0/8`,
  `::1`, `localhost`) with `allow_http`; remote plaintext signing stays refused.
- **Selection.** One complete, checked ListObjectsV2 pagination (100 keys per
  page, at most 20,000 objects; a larger prefix is `Incomplete` and asks the
  caller to narrow it, never a shortened set). Zero-byte `name/` folder markers
  that consoles create are skipped here; explicit prefix discovery still
  refuses them. The layout is decided from the
  listed names and the package's own declarations only: a root
  `model_index.json` with safetensors is diffusers; otherwise safetensors, then
  ONNX, then GGUF. The caller may name the primary; several GGUF or ONNX
  candidates without one are refused with that reason. Selected members are the
  weights (one file per component: the chosen primary's `fp16`/`bf16`/`fp32`/`fp8`
  precision variant where that component has it, else the default file),
  inert documents (`json`, `txt`, `md`, `model`, `tiktoken`, `vocab`, `merges`)
  and, for ONNX, the graph's same-stem external data. A Transformers
  safetensors package is the primary's directory tree (nested modules such as
  sentence-transformers `1_Pooling/` included, sibling model directories not);
  diffusers components are nested by declaration. Hidden paths and other files
  (pickles, code, images) are not selected.
- **Pinning and integrity.** Every selected object gets a conditional HEAD
  (If-Match on its listed ETag) that records size, strong ETag and, on a
  versioned bucket, the current VersionId. Reads always send If-Match; prefix
  selections check but do not request the VersionId, because public buckets
  commonly grant `s3:GetObject` without `s3:GetObjectVersion`. A stored
  whole-object `x-amz-checksum-sha256` (not a composite multipart checksum)
  becomes declared `s3.checksum.sha256` evidence; otherwise the file's SHA-256
  is computed at custody and bound into its verified-file receipt. The
  manifest revision is `s3.prefix_objects.sha256` (a digest of every key,
  version, ETag and size pin) with Weak strength.
- **Same pipeline as a Hugging Face download.** S3 is only the transport. The
  verified files are acquired into a library-private stage
  (`.tmp_import_s3-<digest of operation>`, reopened by a retry of the same
  operation so a retained transfer resumes there; a finished transfer whose
  finalization failed before publication is retained too, and a retry resumes
  at finalization from the adopted staged files), published as the model
  directory, and finalized by the in-place download finalization
  (`import_in_place` in `FinalizeDownload` mode) that finishes every Hugging
  Face download. Model type, task, metadata and companions therefore come from
  the files and the package's own declarations exactly as for a download:
  `config.json` (architectures, model type) and the model card front matter
  in `README.md` (pipeline tag, tags, license) feed the same resolver the Hub's
  copies of those facts feed. Without a card, card fields are recorded as
  absent, not as an error. The record matches a Hugging Face download of the
  same files except source/provenance fields (`download_url` is the S3
  location, `match_source` is `download`, there is no repo ID, publisher,
  revision, release date or Hub-computed tags). The 0.8.0 explicit-pin S3
  imports and `import_acquired_*` classify and record through the same
  resolver and record builder; they keep their receipt-bound copied-import
  publication. A diffusers bundle with no declared task records
  `text-to-image`, as a Hugging Face download of a bundle does.
- **Model-type and task hints.** `start_s3_prefix_import`,
  `start_s3_source_import` and `S3PrefixModelImportRequest` take optional
  `model_type` and `pipeline_tag`, the fields `start_model_download_from_hf`
  takes. They are medium hints to the same resolver: a task the package's own
  card (or `config.json`) declares outranks the requested one, as the Hub's
  tag does; file facts such as a GGUF decision or ranking head outrank both;
  blank and `unknown` carry nothing. The record keeps them as
  `huggingface_evidence.requested_model_type` / `requested_pipeline_tag`.
  S3 records keep `pending_online_lookup: true` (owner decision 2026-12-01):
  one automatic online lookup runs, and a not-found result is recorded.
- **Transfer.** Objects larger than one chunk are read as ordered ranged GETs,
  `S3TransferParallelism` (default 4 × 16 MiB) in flight, each fully received and
  length-checked before it is written in order, so the memory bound is
  `connections × chunk_bytes`. Each request is bounded by the reader's request
  budget (120 s over RPC); the whole file is bounded by the acquisition elapsed
  budget, which the prefix path derives from the largest selected object: ten
  minutes plus one second per 256 KiB, with five attempts plus one per GiB. A
  failed range resumes from the last written byte under the live continuation
  checkpoint: S3 selections always pin a strong validator, so the shared owner
  admits continuation for them even when the manifest's own resume rule (Weak
  revision, no declared digest) would not. A cold restart without a live
  checkpoint still refuses to continue a partial that has no declared digest.
- **Refusal reasons.** HTTP status, the store's documented error code and
  `x-amz-bucket-region` map to `S3ReaderError::Refused(S3RefusalReason)`:
  `AccessDenied`, `InvalidCredentials`, `SignatureMismatch`, `ClockSkew`,
  `WrongRegion { region }`, `BucketNotFound`, `Throttled` (retryable) and
  `CredentialsUnavailable`. NoSuchKey stays `Unavailable` and 412 stays
  `Changed`. Provider message text is never read or forwarded; RPC failures
  carry the reason and its corrective action.
- **RPC.** `start_s3_prefix_import` takes `operation_id`, `uri`, optional
  `endpoint` (+ required `addressing`), `region`, `allow_loopback_http`,
  `primary`, `family`, `official_name`, optional `model_type` and
  `pipeline_tag`, and `credentials` as
  `{"mode":"anonymous"|"default_chain"}`, `{"mode":"profile","profile":…}` or
  `{"mode":"explicit","access_key_id":…,"secret_access_key":…,"session_token":…}`.
  It shares the single S3 job slot: observe it with `get_s3_model_bundle_import`,
  cancel it with `cancel_s3_model_import`, and retry retained work with
  `retry_s3_model_transfer` (explicit mode needs fresh credentials).
- **Saved sources.** `create_s3_source`, `list_s3_sources`, `update_s3_source`
  and `delete_s3_source` keep non-secret configuration (`name`, `uri`,
  `endpoint`, `region`, `addressing`, `allow_loopback_http`, credential `mode`
  and `profile`) in `launcher-data/metadata/s3-sources.json`. A `keychain`
  source's access key, secret and session token are stored only in the OS
  keychain (Keychain on macOS, Credential Manager on Windows, Secret Service
  over D-Bus on Linux, through the shared secret store of
  [ADR 0016](../adr/0016-one-secret-store.md)) under service
  `pumas-library.s3-source` and the source ID. Results report
  `has_stored_secret`, never the secret; the keychain's own error text is
  never forwarded. `list_s3_sources` also reports the keychain status. Every
  read-change-write of the file is serialized in the owner process, and a
  secret is deleted only after the configuration that stops using it is
  committed; non-keychain sources never touch the keychain. Without
  a keychain (for example headless Linux with no Secret Service) saving a
  secret is refused with that reason, and anonymous, default-chain, profile and
  one-import credentials keep working. Leaving `keychain` mode or deleting the
  source deletes the stored secret. `start_s3_source_import` imports from a
  saved source, reading its secret from the keychain for that one import; it
  takes `primary`, `family`, `official_name`, `model_type` and `pipeline_tag`
  like `start_s3_prefix_import`.
- **Builds.** `s3` is a default feature of `pumas-rpc`, and the inference-disabled
  and headless release builds enable it explicitly, so every shipped backend
  carries S3 import.

[AWS GetObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html) and [Object metadata](https://docs.aws.amazon.com/AmazonS3/latest/API/API_Object.html) provide source semantics. A maintained SDK supplies signing and request mechanics. Pumas owns selected identity, allowed access, acquisition attempts, destination custody and verification.

A new source implementation can register behind the internal source-reader interface without changing model-adapter IDs or installation-state variants. This plan does not enable untrusted executable source plugins or assume all providers obey identical APIs.

## 7. Integrity, provenance and trust

Record separately: requested origin and revision, actual retrieval location, expected evidence and its authority, observed evidence, and consumer approval. Verify a supplied expected SHA when acquiring the file, before issuing its acquisition receipt. A locally computed hash alone proves neither publisher origin nor permission to install.

Stored checksums are historical acquisition evidence. Startup, library reopen,
reconciliation, runtime preparation, publication, cleanup and ordinary reads must
not rehash already acquired file contents automatically. Retain the original SHA
for an explicit integrity-verification request. An installed file may legitimately
differ from the acquired artifact. Ownership checks still require regular files,
current physical/path bindings, required-member closure, recorded lengths and
valid receipt state; a checksum does not grant ownership. Pending or missing
receipts cannot be promoted by observing matching files.

An unfinished (`Transferring`) acquisition records a published-file receipt
(path, length, SHA-256 of the verified staged bytes) durably before it renames
each staged file into place, in a separate `acquisition_published_files` store
partition that is pruned when the record leaves `Transferring`. A resumed
operation admits a final file named by its own receipt through the same binding
and length checks as a reopened `FilesReady` acquisition, without transferring
or rehashing it; a staged file left by an interruption between recording and
renaming is published only if it still hashes to the recorded receipt. An
acquisition created with this ledger refuses an unreceipted final file without
a supplied checksum as not its own, before any request. Only a transfer that
began before receipts were recorded (no ledger, or one marked incomplete) may
admit such a file, from an immutable revision, when it is byte-identical to a
complete fresh transfer of that file; the duplicate staged copy is then
discarded. Before each attempt of that transfer, a retained partial without a
live checkpoint is discarded only when every one of its bytes is already at the
start of the final file and the name still binds the file that was compared.
Any difference keeps both files unresolved, preserved for reconciliation, with
a refusal naming both lengths and SHA-256 values. An owned rewrite invalidates prior acquisition
verification before a new download can succeed. Partial-transfer checkpoint
checks belong to unfinished acquisition, not post-download use.

Persisted receipt schemas and checksum fields are unchanged. Rust and Python
consumers in this repository change together. The public Rust
`RuntimeReadFile::sha256` now returns `Option<&str>`; `observed` constructs a member
without checksum evidence and `new` retains supplied evidence. Direct Rust
consumers must handle that optional evidence when adopting this candidate.
`RetainedRuntimeReadSource::verify_checksums` is explicit and refuses missing
checksum evidence. The former fixed installed-tree validation helper is removed.
JSON-RPC receipt shapes are unchanged; an upgraded RPC server applies this policy
without requiring its clients to scan installed files.

Expiring locators are refreshable access material. Keep them in ephemeral/scoped storage rather than ordinary manifests/logs; when they cannot be recovered after restart, report WaitingForAccess. A refreshed credential/URL may access only the previously selected object, unless a new explicit selection creates a new request. Forward credentials across redirects only under the configured receiving-origin policy. Public progress identifies safe source labels, not query secrets or private object paths by default.

Private MinIO/enterprise endpoints can be explicitly allowed. Untrusted model metadata cannot authorize arbitrary host access, turn off TLS verification, change registries or expand credential scope. Local-cache access follows its retained consumer/policy scope; remote token expiry is not an instruction to delete already authorized local content, and possession of shared cached bytes is not authorization for another consumer.

Initial multi-location support means one selected source plus explicit complete-content reuse. A permitted mirror can satisfy the same expected digest, but matching ETag text from different origins is not equivalence. Cross-origin reuse of partial ranges is deferred until an independently verified chunk/range contract is implemented. Full re-acquisition may be offered explicitly instead.

## 8. Filesystem and handoff lifetime

The composition supplies trusted root capabilities; source metadata supplies only validated logical names. Maintain no-follow/containment and actual file/directory identity through effectful operations, including creation, replacement, deletion and reopening. Serialized paths/IDs are equality/context only, not filesystem authority.

Write only into owned staging. Finish and flush owned writes and apply the required durability barrier before exposing a ready handoff. Verify the selected file set. Seal its mutation grant and issue a read/use capability; consumers may obtain ordinary paths while retaining that capability. Partial observation can expose verified auxiliary files to the existing model workflow without exposing the entire model as ready.

Prefer same-filesystem staging/adoption for large models where the consumer can safely publish it. Provide ordinary copying when different storage or immutable-cache requirements demand it; support reflink only as an optimization. No unconditional cache-plus-full-model duplication, guaranteed zero-copy, or mandatory CAS. If a file/directory is adopted into a consumer's authority, record the transfer and exact identity before acquisition cleanup can reclaim the old workspace. A move that has unknown visibility remains an uncertainty state.

An installer holds the handoff until package/extraction workers and their cleanup finish. Mutation of installed outputs cannot modify shared cached inputs. Eviction considers durable demands, active read leases and uncertain handoffs. Release of one demand does not release another. If coalescing is not implemented, do not add an idle global demand scheduler just to prepare for it.

## 9. Persistence and consumer finalization

Persist the selected manifest/specification identity, current demand/attempt, source-scoped nonsecret revision evidence, workspace identity, observed progress and lifecycle dispositions. Observed or persisted progress does not authorize ranged continuation. Reuse the owned atomic store/publication machinery after separating model-specific records. Runtime artifacts must not require a fake repo/model/library UUID. One shared acquisition implementation can retain a supported legacy decoding boundary, but two stores must not both authorize the same transfer.

The HF model-download partition supports format 5, with format 4 as its legacy input. Explicit retained-file acceptance introduces separately scoped HF format 6 inside envelope 7; its `hf_model_partition_version` discriminator is distinct from the acquisition envelope’s pre-receipt schema 6. See [retained-download reconciliation](download-location-reconciliation.md) for acceptance, old-HF-reader refusal and opaque-writer preservation. Q1 initially added neutral acquisition facts to that same physical store under schema 6; the exact importer-receipt extension advances the acquisition document to schema 7. This does not create a second transfer store or reinterpret old model records as neutral manifests. Schema 7 retains the complete legacy model-download, recovery, queue, hidden-admission, release-proof and quarantine partitions, including unresolved dispositions, alongside neutral acquisition state and a separate versioned model-consumer receipt partition. That partition is not part of the strict HF model projection. New empty roots use schema 7. Ordinary open of schema 4, 5, or pre-receipt schema 6 reports that explicit migration is required and does not publish or authorize neutral work. A separate, explicit offline migration may convert supported schema 4/5 state or pre-receipt schema 6 to schema 7, preserving all model and neutral acquisition facts, leases, queues, revocations, hidden admissions, quarantines, and cleanup dispositions while creating no historical consumer receipts. Every old reader/writer, including one holding cached state, must be stopped before conversion; the new file lock does not exclude an old process that resumes later. Unsupported, corrupt, or unknown state fails closed without guessed conversion. The canonical `downloads.json` reader also rejects repeated JSON object member names at any nesting depth, including names that become equal after JSON string unescaping, before exposing acquisition, model, or receipt state. This strict rule is scoped to that store; unrelated JSON readers retain their own decoding contract. All supported readers reject unknown schema/receipt versions without rebuilding or publishing. Pending cleanup remains non-authorizing and is never replayed by migration. No automatic downgrade or old-binary rollback is supported after schema 7 publication; older strict readers must reject it without rewriting it. Actual deployed schema-6 population and writer/rollback state are unknown; only disposable fixtures qualify this transition here.

Q1 does not persist its HTTP continuation checkpoint, validator, access URL or prefix proof. Schema 7 and consumer receipt versions are unchanged, and no checkpoint sidecar is introduced. Reopened service/workspace owners retain durable demand and selected-manifest custody. Ordinary HF pause/resume constructs a new workspace capability, then continues from the actual retained partial length when the selected manifest supplies a whole-file SHA-256. Error recovery and process restart follow the same rule. The completed acquisition must verify that supplied digest before publication. Neither a saved counter nor observation of `.part` bytes reconstructs a historical HTTP validator or verified chunk proof. Without digest-qualified continuation or a valid live checkpoint, refuse with the partial preserved; never silently restart from zero. No workspace execution lease is retained merely to keep a checkpoint alive. The shared schema does not fence an older schema-7 binary that still trusts partial length; exclusion of older concurrent writers and rollback remains a deployment obligation and unqualified evidence gap.

Persisting progress is not the same as making the file bytes durable. After a crash, validate source identity and actual partial files under reopened authority; do not trust a saved byte counter as proof. Complete-file recovery must establish current ownership and a valid acquisition receipt; a missing receipt remains unresolved unless acquisition can verify a supplied checksum. Unsupported recovery remains non-authorizing.

Acquisition FilesReady and model/runtime publication are distinct commits. The managed HF importer issues receipt version 1 only after complete finalization and durable metadata, index and applicable pinned package-facts outputs. The receipt binds the acquisition ID, persisted `Using` lease, HF demand and operation, current queue admission, manifest and ordered verified-file receipts, destination/workspace identity, resulting model ID, and a versioned canonical output projection. Canonical JSON sorts object keys recursively, preserves array order and explicit nulls, and rejects unsupported values. Its projection contract explicitly lists metadata, model-index and package-facts fields; package-facts content includes its independent contract version. Cold recovery compares current read-only outputs to the issuer-published proof, never computes new proof from current outputs alone. Partial imports and ordinary model-import callers have no receipt authority. A crash before receipt publication, unsupported/malformed receipt, or changed/missing output remains recovery-required and never replays import effects. Unknown publication visibility is failure, not success.

The current Q1 candidate also routes llama.cpp archive acquisition through the shared consumer. Its native receipt binds the exact tag/metadata and hashes of the extracted output tree and launcher. The installer claims its cancellation/publication arbitration before returning the prepared receipt payload, so an accepted cancellation cannot later be replayed as an installation; after the claim, cancellation is refused and restart may finish the exact staged publication. If cancellation wins before receipt issuance, the installer durably revokes the exact attempt, drains and removes its owned workspace under the native lock, then withdraws only the unchanged, receipt-free `Using` lease. Cleanup or withdrawal failure retains recovery custody and prevents same-tag retry from selecting the unresolved attempt. Cold recovery checks the required regular output and closed native namespace against a committed receipt, retaining its historical hashes without recomputing them, and verifies or completes publication, settles the same acquisition, and explicitly reclaims its owned workspace. A retained `Using` acquisition without a receipt or exact withdrawal remains unresolved.

Receipt publication conditionally validates the exact durable `Using` lease, demand/manifest/files, non-revoked queue admission, workspace/destination, and held root grant in the same canonical store transaction. A cold worker does not renew or replace that lease before checking its receipt. Only after read-only validation may it obtain a private receipt-qualified settlement capability. Acquisition transition to `Adopted` and exact queue release are one atomic `AcquisitionStore` document publication; the immutable receipt remains paired with the adopted acquisition as completion history. Thus recovery has no intermediate acknowledgement-with-unreleased-queue state. An identical already-published receipt is idempotent; conflicting, orphaned, duplicated, malformed, or unknown-version receipts fail closed. No implicit receipt pruning exists; any future terminal-record compaction must remove the exact acquisition and receipt together under a separately selected retention policy. Migration never manufactures receipts, so pre-receipt `Using` remains unresolved even if output files match. No cross-store exactly-once remote-I/O guarantee is assumed.

Consumer settlement is idempotent for its exact generation. A matching visible receipt does not establish durability: retries of receipt issuance or settlement must complete a successful durable publication before reporting success, including after reopening a store whose earlier rename succeeded but parent-directory sync failed. Old acknowledgements cannot release a successor. Durable unfinished consumption retains custody across restart even though in-memory RAII handles no longer exist. If confirmation is unavailable, surface recovery-required and bounded retained state, not deletion by age.

Every effectful in-place model import, including orphan adoption, acquires the configured model-root execution authority and rechecks current durable model/acquisition custody immediately before metadata-present shortcuts, index publication, Diffusers delegation, or other importer effects. A scan is advisory and does not reserve the target. Ordinary imports receive no custody exemption. Managed Hugging Face has two private, operation-scoped stages: its partial metadata/index stub may proceed only under the current exact queue admission, `Transferring` generation, manifest/demand, workspace, destination, and held root grant; full finalization may proceed only under the current verified-file use lease and exact matching model admission. The partial-stage capability authorizes only the existing stub upsert and its index projection, including any metadata projection performed by indexing; it cannot authorize full import, package-fact resolution, another target, or a caller-supplied path or operation string. Neither stage bypasses unrelated queue/hidden custody or unresolved Pending/quarantined state. The held root grant and existing operation owner remain live until all importer/index effects settle, including after a caller stops waiting. Missing configured authority or unresolved custody fails closed. The current candidate's HF receipt now permits a reopened `Using` record to settle only after exact receipt and read-only output validation; missing or mismatched proof remains recovery-required and never replays importer effects.

Primary API and local IPC model deletion may share that primary's live HF native
root grant. Another destination's HF transfer is not a reason to refuse deletion.
Before deletion begins, retain exact-destination transfer-effect and admission
exclusion, validate the grant's physical root and selected destination, and apply
the library's existing durable download/acquisition custody and intent-deletion
claims. Keep both destination exclusions through owned filesystem/index/link
effects and claim settlement, including when the caller stops waiting. Admission
rechecks intent custody under the same destination admission exclusion before
its durable write. A refused admission with no write is an ordinary policy
outcome, not a background write failure. Transfer-effect exclusion is separate:
an active transfer may still have later admissions queued at its destination.
Native exclusion against independent owners remains intact. Direct standalone
library deletion retains its existing native-grant acquisition. Other library
mutations, unresolved quarantine and download-location reconciliation retain
their existing rules; this does not authorize deleting a retained download.

The primary's cloned link registry serializes load, cache mutation/snapshot and
durable publication in one shared mutation turn. Register, unregister, cascade
removal, clear and explicit save cannot let an older snapshot publish after a
newer mutation. Retain that turn in the actual blocking file operation when its
waiter disappears; a load retains it through cache replacement as well. Registry
serialization is independent of model transfer execution and does not make a
download hold the link-registry turn. Persistent link format is unchanged.

### Durable handoff transition ownership

| Transition | Durable writer and exact identity | Filesystem authority and cancellation | Restart and reclamation |
| --- | --- | --- | --- |
| Admission → transfer | Acquisition records the selected manifest, demand, and attempt generation before starting network work. | The acquisition workspace grant is scoped to this generation; the caller cannot revive a serialized display path. | An admitted record without a live worker is recovered only after reopening its grant and revalidating the source identity. No input is reclaimed while the demand is retained. |
| Transfer → paused, waiting, or verifying | Acquisition records the observed transition; saved byte counts are progress only. | Pause is published only after the generation's write-capable worker and nested file effects have drained. Cancellation prevents successor writes and retains cleanup custody until they drain. | Reopen validates the actual held partial and uses the matching live source validator or selected whole-file digest before a range request; otherwise it refuses with the partial preserved. |
| Verification → FilesReady | Acquisition durably flushes and verifies the complete selected set before it publishes FilesReady and a sealed read/use lease. | The live lease refers to the held workspace authority and exact attempt generation. A path string alone does not keep inputs alive. | Reopen re-establishes required byte evidence before issuing a new lease. No consumer may observe a set as complete before FilesReady is durable. |
| FilesReady → consumer using | Acquisition records the consumer demand and operation generation before handing out a lease; the model or runtime consumer remains authoritative for its own operation state. | The consumer holds the lease through importer/extractor work and its cleanup. Cancel is routed through that consumer and does not release acquisition custody early. | An unfinished durable demand retains the files after process restart even though the in-memory lease is gone. |
| Consumer using → committed | The consumer writes its own publication record; acquisition records the exact-generation settlement acknowledgement separately. | The consumer's publication authority owns installed/imported output. Acquisition may reclaim only its own workspace after it observes that output identity and the consumer's worker cleanup. | If consumer commit precedes acquisition acknowledgement, reconcile against the consumer's exact durable generation; do not repeat import/install or remove uncertain inputs. |
| Consumer committed/failed → settled | Acquisition settles only the acknowledged demand and attempt generation; the consumer does not rewrite acquisition state. | Adopted output is recorded before workspace release and is never deleted by acquisition cleanup. Failure retains uncertain input until required cleanup has a positive result. | Old acknowledgements cannot release a successor. Unknown cleanup or publication visibility remains recovery-required; elapsed time is not a reclamation proof. |

The composition root owns shutdown ordering: stop new admission, drain each consumer and its cleanup while its leases remain valid, then drain acquisition workers and persist their truthful resumable or terminal disposition. A consumer-specific shutdown must not close the shared owner while another registered consumer can still use it.

## 10. Failure, retries, progress and shutdown

Differentiate malformed request, unsupported source/representation, authorization-required/denied, source-changed, integrity mismatch, not found, network inconclusive/transient, storage full, busy/capacity, cancellation, consumer failure, and visibility/durability uncertainty. Project through existing public error contracts with bounded non-sensitive diagnostics; the list does not mandate a new cross-project universal error enum.

The source reader reports retryability and required refresh, not a second outer retry loop. Acquisition owns the combined retry budget; respect source Retry-After only within authorized policy. Paused or access-blocked jobs release active transfer capacity while retaining resumable custody. Hashing/writes use governed async/blocking capacity and never hold bookkeeping locks through external code or blocking I/O.

The shared HTTP owner enforces a positive `AcquisitionRetryPolicy.elapsed` as
one absolute per-file source-wait deadline, beginning before local file
preparation and spanning headers, body streaming, retries and capped backoff.
No retry resets it; each selected member receives its own budget. An
unrepresentable positive clock budget is rejected before public worker/store
admission. Explicit HTTP elapsed zero retains the existing opt-out, and attempt
limits remain unchanged. HTTP deadline arbitration precedes new source/body
polls while preserving initiating pause/cancel control. Already registered
filesystem effects drain before retry or return even after expiry; timeout
cannot fabricate stopped work or publish a consumer receipt. Local verification,
consumer publication and cleanup are outside this transfer deadline. S3 keeps
its existing positive-budget policy and diagnostics.

Progress separates logical verified bytes from wire bytes, retries and unknown totals; preserve current UI-visible domain progress. A multi-file byte denominator is known only when every selected size is known and the checked sum is positive; a known-size subtotal is not the whole transfer. Bounded coalesced notifications have snapshot recovery and a reliable terminal/control path. Download 100% does not mean install complete. End-to-end cancellation follows the initiating domain's explicit action while retaining cleanup owners.

A download's progress (`list_model_downloads`, `get_model_download_status`, the model-download update stream) carries `notices`: a list of non-fatal events, oldest first, as text for people. A notice never means the download failed (`error` does, with `status: error`); it is kept with the saved download across pause, resume and restart, and is reported beside an `error` when the download later fails. Today one event raises a notice: bytes already on disk for a file (a retained partial, or a truncated local copy seeded by an import) that were not the start of the published file, so they were discarded and the file was fetched whole. `notices` is always present (an empty list when there are none); consumers must ignore notices they do not recognise and must not parse their wording.

Shutdown closes new admission, signals appropriate work, drains tracked async and blocking effects, publishes the true resumable/terminal disposition, then releases custody. Repeated shutdown shares the owned result. An elapsed deadline can produce incomplete shutdown, not fictional cleanup success.

## 11. Package consumption

The package owner supplies a version-checked accepted resolution and trusted immutable artifact set. Acquisition obtains files; package tooling installs them into an owned empty stage from exact local inputs. Preserve original URLs/digests as provenance and validate the installed set afterward. Use only supported public tooling. A report is evidence about a resolution, not by itself a consumable lock format.

The decisive test denies network during the final installation leg and rejects hidden direct-URL retrieval, alternate same-name/version wheels, and missing closure members. Resolver metadata and managed-Python bootstrap traffic remain separately recorded; the claim is exact payload handoff, not interception of every package-tool request. Sources: [pip report](https://pip.pypa.io/en/stable/reference/installation-report/) and [pip install](https://pip.pypa.io/en/stable/cli/pip_install/).

**Torch implementation (consumer `runtime.torch`).** The resolver first selects the official Torch wheel (URL and index SHA-256) without resolving anything else. Acquisition downloads it into a workspace named by the exact wheel set, under `launcher-data/cache/torch-wheels/`, and the pip dry run resolves against that verified local file, so pip never downloads the Torch wheel. The lock records the official URL; the Rust validator requires the report to name exactly the acquired file. Every other locked wheel is then acquired as one set, and the locked install runs `--no-index --require-hashes --no-deps` from `name @ file:… --hash=sha256:…` lines. Both use leases stay held until the attempt's outcome is known: pip has exited, its installed set is validated against the acquired files, and the runtime probe has run. The receipt payload records only that the set was consumed, because the Torch stage is disposable and is never published after a failed attempt. Each wheel set is held in one canonical order, so the same closure listed differently resumes the same demand. A connection silent for 60 seconds counts as lost and is retried from its retained bytes. A source that refuses to continue a partial (a full body or 416 for a range request) restarts that wheel from byte zero, still verified by its SHA-256; this is a consumer opt-in (`AcquisitionHost::restart_refused_continuation`), and other consumers keep the partial and fail as before. Each demand names the install selection it serves; when a new resolution of that selection names a different set, its older unfinished sets can no longer be resumed and are withdrawn (`AcquisitionConsumer::withdraw_unfinished_transfer`) and removed, while other selections' unfinished sets stay. Retention: a failed transfer keeps its partial bytes (next install resumes them under the same demand), and so does shutdown, which pauses rather than cancels; a failed install withdraws its use and keeps its verified wheels for reuse; success and cancellation remove the workspace; once an attempt knows its whole closure, it removes settled workspaces it does not use, while unfinished transfers stay. A use left by a crash is released at the next acquisition of that set: receipted uses are reconciled, unreceipted ones withdrawn through `AcquisitionConsumer::withdraw_unreceipted_use`. A Torch manager without the shared owner, or a wheel with no SHA-256 or no plain wheel file name, keeps pip's download and logs the reason. Not yet established: a network-denied real install (AC11) and subprocess egress accounting (AC12); dependency metadata still comes from the indexes during resolution.

## 12. Compatibility and extension

Internal coordinated DTOs, public Rust/IPC APIs, persisted formats, optional source implementations and consumer install/model records have different evolution obligations. Update actual generated consumers with their producer. New source support within this contract does not change model-adapter registration or runtime installation identity. Unknown schema/protocol versions are explicitly rejected, not decoded into weaker defaults.

Before independently deploying a breaking contract, disposition every supported public client and retained data state. Schema 7 is a breaking retained-store transition: migration is opt-in and offline, schema 4, 5, and pre-receipt 6 remain untouched until that operation is invoked, and old writers must be stopped before publication. The actual deployed root population, retirement of old writers, and operational rollback policy are not established by disposable fixtures; those facts remain required for live-root qualification. Gate status is owned by the acquisition plan, not by a version number in this document. This document remains proposed until the implemented producer/consumer evidence exists.
