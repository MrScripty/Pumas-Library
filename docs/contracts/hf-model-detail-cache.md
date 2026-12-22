# Hugging Face model-detail cache

**Status:** implemented in 0.8.0. Owner:
`rust/crates/pumas-core/src/model_library/hf/metadata/model_info_cache.rs` and
its `budget` and `local_discovery` modules. Direction and the parts not yet
built (shared online cache, bulk index, other catalogs) live in the
[HF cache brief](../brief/hf-cache.md).

Pumas keeps Hugging Face model-detail responses on disk so repeated
lookups and offline browsing do not have to call the Hub. Anonymous responses
are reused by later anonymous lookups. Responses fetched with the user's
token are kept in their own records for offline browsing only. A cached detail is a
dated observation, never authority: download revision, file selection,
package admission and inference compatibility keep their own live checks.

## Entry points

| Entry point | Behavior |
| --- | --- |
| `HuggingFaceClient::get_model_info_cached(repo_id)` | Advisory. Anonymous: a retained observation returns without HTTP whatever its age, also after reopening the client, unless a later search saw the repository change. With a token: always one live request, recorded as a token-seen observation. |
| `HuggingFaceClient::get_model_info(repo_id)` | Always revalidates upstream (metadata **Refetch**), using stored validators when present. |
| `PumasApi::lookup_hf_metadata_for_file` | Hydrates only the selected match through `get_model_info_cached`. Other candidates get no detail request. |
| `PumasApi::search_hf_models[_with_hydration]` with a `cache:` query | Browses (`cache:`) or searches (`cache:acme multilingual`) retained details and the search cache's repository rows with no HTTP. Native `search_cached_model_details` also takes an offset and a format filter. |
| `HuggingFaceClient::model_detail_cache_usage()` | `(record_count, logical_bytes)` without HTTP. The deprecated `MODEL_DETAIL_CACHE_RECORD_LIMIT` and `MODEL_DETAIL_CACHE_BYTE_LIMIT` no longer apply. |
| `HuggingFaceClient::cache_bound()` / `set_cache_max_bytes(n)` (`PumasApi::get_hf_cache_bound` / `set_hf_cache_max_bytes`; RPC `get_hf_cache_settings` / `set_hf_cache_settings`) | The one size bound over every HF cache store and what each holds; setting it evicts at once (see Size bound). |
| `PumasApi::search_hf_models_with_options(.., refresh)` (RPC `search_hf_models` `refresh: true`) | An explicit refresh: asks Hugging Face again instead of reusing the cached search. |

Ordinary interactive search passes `hydrate_limit = 0`; opening one result's
download menu requests that repository's details.

## Storage and freshness

- One versioned JSON envelope per exact model API URL and access, named
  `hf_<64 lowercase hex>_metadata_v1.json`. The hash is of the URL for an
  anonymous record and of `token:` plus the URL for a token-seen record, so the
  two never replace each other. It holds the bounded response body,
  ETag/Last-Modified, validation time, freshness and any cooldown deadline.
- `seen_with`: absent on anonymous records (including every record written
  before this field existed, so older builds still read them), `"token"` on a
  record learned with the user's token.
- Body at most 4 MiB; envelope read at most 4 MiB + 64 KiB. Only regular
  files are read. Reads refuse symlinks on Unix; the Windows reader can follow
  a symlink to a regular file.
- Nothing expires by age (owner decision on #376): a stored record is reused
  until the size bound evicts it, an explicit refetch (`get_model_info`)
  revalidates it, or the search cache records a `lastModified` for the
  repository later than the record's validation time. The recorded
  `ttl_seconds` (at most 24 hours; `Cache-Control` and `Age` shorten it,
  `no-cache` makes it 0) is kept for reference but not applied.
  `no-store` or a wildcard `Vary` prevent storage. `Expires` is not used. For anonymous records `private`
  and `Authorization` in `Vary` also prevent storage. A token-seen record is
  kept only in this user's private cache, so those two do not.
- A refetch revalidates with `If-None-Match`, else `If-Modified-Since`. A
  304 refreshes only the matching stored representation at the same URL;
  redirected responses are never stored.
- HTTP 401/403/404 delete the record. Other failures keep it unchanged and
  return the error.
- Corrupt, oversized, wrong-source, future-version or future-dated records are
  misses and are left untouched.

## Rate limits and admission

- HTTP 429 returns `RateLimited` and stores a cooldown for that source and
  repository: `Retry-After` (seconds or HTTP date), else the HF rate-limit
  reset, else 5 minutes; capped at 24 hours. During a cooldown, calls that need
  revalidation return the remaining wait without HTTP; a fresh record is still
  served. There are no automatic retries.
- Concurrent anonymous refreshes of the same record are serialized and recheck
  freshness after admission. At most 64 distinct records and 32 participants
  per record are in flight; beyond that, `RateLimited` with service
  `hf-metadata-local-admission` and a 1-second retry hint.
- Authenticated calls never read or write anonymous records. They do not
  read token-seen records either; each authenticated lookup asks Hugging Face
  and then records the response as a token-seen record. The credential is read
  when the request is built: if the user signed out since the call began, the
  request goes out anonymously and nothing is recorded.
- Anonymous lookups ignore token-seen records. A 401/403/404 on an anonymous
  lookup deletes only the anonymous record; a 401/403/404 on a lookup sent
  with the token deletes only the token-seen record. As for anonymous
  records, a token response that may not be stored (`no-store`, `Vary: *`,
  redirected) deletes the earlier token-seen record.
- The HF cache directory is created owner-only (`0700` on Unix), since
  token-seen records and trees can describe private or gated repositories.

## Size bound

- One bound covers every Hugging Face cache store together: the search cache
  (`search.sqlite`, its search and repository rows), repository tree files
  (`hf_<repo>_files.json`) and these detail records, anonymous and
  token-seen. The stores stay separate; only the bound is shared. It replaces
  the search cache's 4 GiB limit, the unbounded tree files, and the former
  256-record / 64 MiB detail budget.
- Default about 2 GB (`HF_CACHE_DEFAULT_MAX_BYTES`, 2,000,000,000 bytes). It
  is saved as `max_size_bytes` in `search.sqlite`'s `cache_config`; a saved
  value equal to the old 4 GiB default (never user-chosen: no setting existed)
  moves to the new default once, and the key `max_size_bytes_scope` records
  that. Without a search cache the default applies and cannot be changed;
  the settings then carry `max_bytes_unsettable_reason`. The config's
  `search_ttl_seconds` and `last_modified_check_threshold` are kept for the
  shape but no longer applied.
- A rolling window: the records observed longest ago are removed across all
  three stores until the rest fit. Observation time is a search row's
  `searched_at`, a repository row's `cached_at`, and a file's last write. A
  cache hit rewrites repository rows from data already held and keeps their
  `cached_at`, so `observed_at` stays when Hugging Face was last asked. A
  search whose repository rows were evicted is a miss, not a partial result.
- Sizes are file lengths for trees and details. For the search cache each
  row counts its stored bytes, the copies its table's indexes keep, and each
  b-tree entry's bookkeeping (cell pointer, varints, record header); the
  database's header and table and index root pages count as a floor that is
  never evicted. This estimates what SQLite stores, leaving out page fill,
  free pages and the unused tail of overflow pages, and is the same at every
  measurement, so the figures and eviction agree. Ordinary writes reuse free
  pages; after the user lowers the bound and rows were evicted, the database
  is compacted (`VACUUM`) so the file shrinks.
- When it runs: at once when the bound is set; after a write only when the
  stores may have passed the bound. A tree or detail write adds how much it
  grew the files (a rewrite counts only what it added) to a running estimate
  per cache directory in this process. Each search-store write records how
  much it grew that key's rows (the new size less the replaced rows', read
  by primary key in the same transaction), so a check reads nothing. The
  stores are measured (every file and row listed) and evicted only when the
  estimate passes the bound or none is known yet (the first write after
  start). A write-triggered eviction goes a sixteenth of the bound below it,
  so writing at the bound measures about once per sixteenth written, however
  long it runs; with no estimate, a cache within the bound is left as it is.
  The estimate belongs to one search-cache handle; a new handle for the same
  root (an API rebuilt in the same process) starts without one. Writes by
  other processes are not seen here and are enforced by those processes.
  Each process's room is the bound less the total at its own last
  measurement, so N Pumas processes sharing one cache can together store up
  to about N times the bound until their next measurements see each other's
  records.
- A search key's `kind` is nullable, and SQLite keeps NULLs distinct in a
  primary key, so earlier builds stored a new row each time a search with no
  kind was repeated (673 such rows on the owner's install). A write now
  replaces every row for its key, a read takes the newest, and opening the
  cache keeps only the newest row per key (with a `token` tag if any of them
  had one).
- Only regular files with the tree or detail name count and can be removed;
  download records and anything else in the directory are left alone. Only
  detail records actually up for removal are read to check them. A
  detail record in an active rate-limit cooldown keeps its backoff, and a
  detail-named file this build cannot admit (corrupt, foreign, another
  version) is left untouched: both still count against the bound, and the
  oldest other records go instead. If such records alone are over the
  bound, the rest are evicted and the excess they hold is left out of the
  running estimate, so later writes get the usual room instead of each
  measuring again.
- Bound 0 is refused with a reason. When a new bound is saved but eviction
  fails, the settings carry `eviction_error` and the next write tries again;
  if the stores cannot even be measured, the error itself says the size was
  saved.
  Publishing a detail record checks only its own target: an existing target
  must be an admitted record not in an active cooldown.
- Eviction holds the detail directory admission, so a detail record is not
  removed while it is being replaced. Search and tree writes do not hold it;
  instead a row is deleted only if it still has the `searched_at` or
  `cached_at` that was measured, and a file only if it still has the measured
  length, modification time and (on Unix) device and inode, so a record
  rewritten meanwhile stays: every cache write is an atomic rename, so a
  rewrite is a new inode even where the clock is coarse. Off Unix the check
  is length and modification time only, so on a file system with a coarse
  clock (FAT, exFAT) a same-length rewrite within one clock tick can still be
  removed; it is fetched again on next use.
  Coordination is per process and per lexical directory path; separate
  processes and path aliases are not coordinated.
- Offline discovery projects each detail record into its listing entry as it
  reads it, so it holds listing entries, not response bodies.
- The desktop shows the bound and each store's use under Library maintenance,
  **Hugging Face cache**, and sends a new size; Find models has a **Refresh**
  button that searches Hugging Face again.

## Offline discovery (`cache:`)

- Two existing stores are read: detail records from the current HF API
  source, and the repository rows (`repo_details`) of the search cache,
  `shared-resources/cache/search.sqlite`. For one repository an anonymous
  detail record wins over a token-seen one, and either wins over a search row.
  The winner is chosen before the rules below: a record left out does not
  fall back to a lesser record of the same repository.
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
  - `source`: `anonymous-hf-detail-cache`, `authenticated-hf-detail-cache` or
    `hf-search-cache`;
  - `seen_with`: `anonymous`, `token`, or `null` for a search row written
    before the tag existed;
  - `visibility_observed`: `public-ungated`, `gated`, `private` or `unknown`
    (search rows do not record visibility);
  - `source_url`, `observed_at`, `freshness` (always `fresh`: retained
    records are reused until evicted), `fresh_until` (always `null`),
    `revision_observed` (`null` for search rows), and
    `discovery_only: true`.
  Download options are empty and compatibility hints are cleared. Search
  rows record no endpoint, so their `source_url` uses the current HF API
  source.
- The desktop shows this as **Cached details (offline)** in Model Manager
  search, with source, how it was seen, observation time, freshness, revision
  and any non-public access on each row, and offers no download choices from
  it. Ordinary search never falls back to cached results.
- Discovery makes no HTTP request and writes nothing. Listing search rows
  does not touch their `last_accessed` time.

## Seen-with tags in the other HF caches

The same tag marks the other two caches, additively:

- `search.sqlite`: `search_cache.seen_with` and `repo_details.seen_with`, a
  nullable `TEXT` column (`anonymous` or `token`) added to existing databases
  on open. Rows written earlier stay `NULL`. A search's tag is the access of
  its own request, read once with the credential; an untagged rewrite keeps a
  row's tag. A repository row is tagged `token` when anything on it was
  learned with the token (the search, or download details from a token-seen
  tree or row), `anonymous` when all of it was learned anonymously, and
  otherwise keeps its tag (a cached search hit, or details from an untagged
  record).
- Repository tree files (`hf_<repo>_files.json`): a `seen_with` field,
  ignored by readers that load a plain tree.

Tags are recorded for display only. Nothing is deleted when the token is
removed.

## Verification

Owned loopback HTTP tests in the `model_info_cache` modules and the public HF
metadata tests; the desktop path is covered by
`scripts/tests/qualify-hf-cached-search-ui.py` against a launched `pumas-rpc`.
