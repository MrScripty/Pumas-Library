# Hugging Face cache

**Status:** implemented; one store since 0.10.0. Owner:
`rust/crates/pumas-core/src/model_library/hf_cache.rs` (the store) and
`rust/crates/pumas-core/src/model_library/hf/` (what is asked, kept and
answered). Direction and the parts not yet built (shared online cache, bulk
index, other catalogs) live in the [HF cache brief](../brief/hf-cache.md).

Pumas keeps what Hugging Face tells it (searches, repositories, file trees and
model details) in one database, so that a repeated question, or a question
about a model it has seen, needs no request. A cached fact is a dated
observation, never authority: download revision, file selection, package
admission and inference compatibility keep their own live checks.

## When Hugging Face is asked

| What happens | Requests |
| --- | --- |
| A search not asked before | 1 |
| The same search again, one for fewer results, or one for more when the first listed everything | 0 |
| Typing in one search box (`session`) | 1, for the last query, 300 ms after typing stops |
| The same search from several callers at once | 1, shared |
| **Refresh** (`refresh: true`) | 1, always |
| Details of a model any earlier search listed (`get_model_info_cached`) | 0; 1 the first time signed out when the token was the last to see it |
| Details of a model never seen | 1, then 0 |
| Metadata **Refetch** (`get_model_info`) | 1, always |
| The download menu of a repository, first time | 1 (its file tree; Hugging Face's search reports no file sizes) |
| The download menu again | 0, until a search sees the repository change |
| Any search offline, or while Hugging Face limits requests | answered from the store, with a notice |
| Browsing with `cache:` | 0 |

Nothing is fetched in the background to fill the store. Starting a download
or a run keeps its live checks.

## Entry points

| Entry point | Behavior |
| --- | --- |
| `PumasApi::search_hf_models_answer(params, options)` | A person's search. The answer says where it comes from (`huggingface`, `cached_search` or `catalog`), when Hugging Face gave it, and, when Hugging Face did not answer, why (`notice`). Each model says whether it is `cached` and when it was seen (`observed_at`). |
| `PumasApi::search_hf_models[_with_hydration, _with_options]` | The same search for callers that take only models. When Hugging Face does not answer: the known models that match, each marked `cached`, or its failure when there are none. |
| `HuggingFaceClient::search(params)` | For work that acts on the answer: Hugging Face's own, now or stored. Never the catalog's, so offline a new search fails. |
| `HuggingFaceClient::get_model_info_cached(repo_id)` | Advisory. A known record answers without HTTP whatever its age, unless a later search saw the repository change. |
| `HuggingFaceClient::get_model_info(repo_id)` | Always asks (metadata **Refetch**), with stored validators when present. |
| `PumasApi::lookup_hf_metadata_for_file` | Hydrates only the selected match through `get_model_info_cached`. Other candidates get no detail request. |
| Any of the searches with a `cache:` query | Browses (`cache:`) or searches (`cache:acme multilingual`) what is stored. Native `search_cached_model_details` also takes an offset and a format filter. |
| `PumasApi::get_hf_cache_bound` / `set_hf_cache_max_bytes` (RPC `get_hf_cache_settings` / `set_hf_cache_settings`) | The one size bound and what each kind of record holds; setting it evicts at once (see [Size bound](#size-bound)). |

`HfSearchOptions.local` asks for known models as well: `only` answers with
them at once and sends nothing; `include` adds the ones the search does not
list after its own results (as `only` does after a stored answer), so none appears twice. `HfSearchOptions.session`
names a search box; a search replaced by a later one of its session before it
was sent returns `superseded`. One with `only` replaces it too, so a search box
that is cleared or closed can call off a search that still waits.

Over RPC, `search_hf_models` takes both as optional fields and adds
`answered_from`, `observed_at`, `notice` and `superseded` to its answer. A
caller that names no `local` and finds nothing because Hugging Face did not
answer still gets `success: false`, now with the `notice` as well.

The desktop's **Find models** asks twice for each search: `only`, shown at
once, and `include` with its session, which replaces it. A saved result says
when it was last seen, and whether with the token (`seenWith`); a notice stands
above the results.

A search whose request Hugging Face refuses (HTTP 4xx other than 429) stays an
error: it is about the request, not the connection.

## The store

`shared-resources/cache/search.sqlite`, readable by its owner only on Unix. A
`HuggingFaceClient` used on its own keeps the same store in its cache
directory. When the store cannot be opened, Hugging Face is asked every time
and nothing is kept.

| Table | Holds |
| --- | --- |
| `search_cache` | Each search asked: its results in order, when, with which access, and its `ETag` |
| `repo_details` | The catalog: one row for every repository any response named |
| `repo_catalog` | Full-text (trigram) index over the catalog's name, kind, formats, quants and tags, kept in step by triggers |
| `repo_trees` | File trees, one per repository and revision |
| `model_details` | Model-detail responses with their validators |
| `hf_cooldowns` | Until when Hugging Face asked for no requests, per API address and access |
| `cache_config` | The size bound |

A repository row records what taught it (`learned_from`: `search`, `detail` or
`tree`); a lookup adds to a row a search listed without making it its own. A
row that a search or lookup taught carries the repository's card data, or that
it has none, so opening its details needs no request. A write that learned less
keeps what the row knows; once `lastModified` moves, files and card known
before are dropped.

Local matching: every word of the query must appear in the name, kind,
formats, quants or tags. Repositories whose name contains the query as typed
come first, then those with every word in the name, then the rest, each by
downloads.

### Earlier stores

Builds before 0.10.0 kept trees and details as files in the client's cache
directory (`launcher-data/cache/hf`: `hf_<repo>_files.json` and
`hf_<sha256>_metadata_v1.json`) and only searches in `search.sqlite`.

- The database is upgraded in one transaction when it is opened. Interrupted,
  it is as it was.
- The files are imported before first use, 256 at a time: each batch is
  committed before its files are deleted, and a file rewritten meanwhile
  stays. Interrupted anywhere, the next start takes up the rest.
- Every record keeps its observation time, access tag and validators. A
  record the database already has from the same time or later stays.
- Files this build cannot read (corrupt, oversized, another version) and
  anything else in the directory are left alone.
- An earlier build that opens the store again still works on it: it asks for
  trees and details again, and the text index is rebuilt at the next start of
  a current build.

## Model details

- One record per exact model API URL and access. The key is the SHA-256 of
  the URL for an anonymous record and of `token:` plus the URL for one learned
  with the user's token, so the two never replace each other.
- Body at most 4 MiB. Corrupt, oversized, wrong-source, future-version or
  future-dated records are misses and are left untouched.
- Nothing expires by age (owner decision on #376): a record is reused until
  the size bound evicts it, a refetch revalidates it, or a search records a
  later `lastModified` for the repository. The recorded `ttl_seconds` is kept
  for reference and not applied. `no-store` or a wildcard `Vary` prevent
  storage. For anonymous records `private` and `Authorization` in `Vary` also
  prevent it; a token-seen record stays in this user's private store, so those
  two do not.
- A lookup reads the record of its own access first; a signed-in lookup then
  takes an anonymous record, and both then take the row a search taught.
  Anonymous lookups never read a token-seen record or row.
- HTTP 401/403/404 delete the record of the access that got it, and the card
  of a catalog row that access taught. The row itself goes only when no search
  listed the repository and the other access has no details of it, so stored
  searches stay whole. Other failures keep it
  and return the error.

## Conditional requests

- A refresh of a stored anonymous search, tree or detail sends its
  `If-None-Match` (details also `If-Modified-Since`). A 304 renews the stored
  record. It still counts against Hugging Face's quota, so none is sent just
  to view something.
- Validators are not sent with a token, and those of a token-seen record are
  not sent at all: what one token learned never goes anywhere.

## Rate limits and admission

- HTTP 429 records a cooldown for that API address and access: `Retry-After`
  (seconds or HTTP date), else the rate-limit reset, else 5 minutes; capped at
  24 hours. Searches and file trees both record it. During it, searches are
  answered from the store with the time left, and no file sizes are requested
  for their results. What a person asks for by itself still asks: **Refresh**,
  a download menu, a download. An answer without a pause ends the cooldown.
  There are no automatic retries.
- Model details keep their cooldown per repository, as before.
- Concurrent refreshes of one detail record are serialized. At most 64
  distinct records and 32 participants per record are in flight; beyond that,
  `RateLimited` with service `hf-metadata-local-admission` and a 1-second
  retry hint.

## Records seen with a token

- Every record says how it was seen: `seen_with` is `anonymous`, `token`, or
  empty for one written before the tag existed. A repository row is `token`
  while anything on it was learned with the token. A lookup with the token
  leaves a row alone that an anonymous response already described in the same
  state; its own record holds what it learned.
- They stay after sign-out, and when a different token is set, still tagged
  (owner decision on #376). They are shown to this user, and never sent
  anywhere.

## Size bound

- One bound covers every record of the store: searches, repositories with
  their share of the text index, trees and details.
- Default about 2 GB (`HF_CACHE_DEFAULT_MAX_BYTES`, 2,000,000,000 bytes). It
  is saved as `max_size_bytes` in `search.sqlite`'s `cache_config`; a saved
  value equal to the old 4 GiB default (never user-chosen: no setting existed)
  moves to the new default once, and the key `max_size_bytes_scope` records
  that. Without a search cache the default applies and cannot be changed;
  the settings then carry `max_bytes_unsettable_reason`. The config's
  `search_ttl_seconds` and `last_modified_check_threshold` are kept for the
  shape but no longer applied.
- A rolling window: the records observed longest ago are removed, whatever
  their kind, until the rest fit. Using a record does not renew it. A search
  whose repository rows were evicted is a miss, not a partial result.
- Each row counts its stored bytes, the copies its table's indexes keep, its
  part of the text index (three bytes per byte of text, as measured on a
  1,711-repository store) and each b-tree entry's bookkeeping; the database's
  own pages count as a floor that is never evicted. This leaves out page fill
  and free pages. Ordinary writes reuse free pages; after the user lowers the
  bound and rows were evicted, the database is compacted (`VACUUM`) so the
  file shrinks.
- When it runs: at once when the bound is set; after a write only when the
  store may have passed the bound. Each write records how much it grew its
  rows, so a check reads nothing. The store is measured and evicted only when
  that estimate passes the bound or none is known yet (the first write after
  start). A write-triggered eviction goes a sixteenth of the bound below it,
  so writing at the bound measures about once per sixteenth written; with no
  estimate, a store within the bound is left as it is. The estimate belongs to
  one handle on the store. Each process's room is the bound less the total at
  its own last measurement, so N Pumas processes sharing one store can
  together hold up to about N times the bound until their next measurements.
- A detail record in an active rate-limit cooldown keeps its backoff, and one
  this build cannot read is left untouched: both still count against the
  bound, and the oldest other records go instead. If such records alone are
  over the bound, the rest are evicted and the excess they hold is left out of
  the running estimate.
- A record is deleted only if it still has the observation time that was
  measured, so one rewritten during an eviction stays.
- Bound 0 is refused with a reason. When a new bound is saved but eviction
  fails, the settings carry `eviction_error` and the next write tries again;
  if the store cannot even be measured, the error itself says the size was
  saved.
- The desktop shows the bound and what each kind of record uses under Library
  maintenance, **Hugging Face cache**, and sends a new size.

## Offline discovery (`cache:`)

- Detail records from the current HF API source and the catalog's repository
  rows are read. For one repository an anonymous detail record wins over a
  token-seen one, and either wins over its row. The winner is chosen before
  the rules below: a record left out does not fall back to a lesser record of
  the same repository.
- Gated and private records stay listed after sign-out; the owner decided
  retention is acceptable (#376). Each row says how it was seen and what
  access it reported. Records with `disabled: true`, and detail bodies whose
  `private`/`gated`/`disabled` fields cannot be read (wrong types or
  duplicated), are not listed.
- Query at most 256 bytes, kind and format at most 128 bytes each, limit at
  most 100. The native offset is not capped; past the last row it returns
  none. Results sort by repository ID; all query
  tokens must match.
- Each result's `model_card.pumas_discovery` is set by Pumas:
  - `source`: `anonymous-hf-detail-cache`, `authenticated-hf-detail-cache`,
    `hf-search-cache`, or `hf-file-tree-cache` for a repository known only by
    its files;
  - `seen_with`: `anonymous`, `token`, or `null` for a search row written
    before the tag existed;
  - `visibility_observed`: `public-ungated`, `gated`, `private` or `unknown`
    (rows written before 0.10.0, and file lists, do not record it);
  - `source_url`, `observed_at`, `freshness` (always `fresh`: retained
    records are reused until evicted), `fresh_until` (always `null`),
    `revision_observed` (`null` when not recorded), and
    `discovery_only: true`.
  Download options are empty and compatibility hints are cleared. Search
  rows record no endpoint, so their `source_url` uses the current HF API
  source.
- The desktop shows this as **Saved details (offline)** in Find models, with
  source, how it was seen, observation time, freshness, revision and any
  non-public access on each row, and offers no download choices from it.
- Discovery makes no HTTP request and writes nothing.

## Verification

- Requests per path, over a loopback server that records them:
  `rust/crates/pumas-core/src/api/hf/model_detail_cache_tests/request_count_tests.rs`.
- Upgrade, index and import: the tests beside `hf_cache/catalog.rs` and
  `hf/legacy_cache.rs`. `a_copied_cache_migrates_whole_interrupted_and_again`
  (ignored by default) runs them on a copy of a real cache named by
  `PUMAS_HF_CACHE_COPY`.
- The launched backend and the desktop view:
  `scripts/tests/qualify-hf-cached-search-ui.py`.
