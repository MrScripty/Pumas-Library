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
| `HuggingFaceClient::get_model_info_cached(repo_id)` | Advisory. Anonymous: a fresh observation returns without HTTP, also after reopening the client, and a stale one is revalidated. With a token: always one live request, recorded as a token-seen observation. |
| `HuggingFaceClient::get_model_info(repo_id)` | Always revalidates upstream (metadata **Refetch**), using stored validators when present. |
| `PumasApi::lookup_hf_metadata_for_file` | Hydrates only the selected match through `get_model_info_cached`. Other candidates get no detail request. |
| `PumasApi::search_hf_models[_with_hydration]` with a `cache:` query | Browses (`cache:`) or searches (`cache:acme multilingual`) retained details and the search cache's repository rows with no HTTP. Native `search_cached_model_details` also takes an offset and a format filter. |
| `HuggingFaceClient::model_detail_cache_usage()` | `(record_count, logical_bytes)` without HTTP. Limits: `MODEL_DETAIL_CACHE_RECORD_LIMIT`, `MODEL_DETAIL_CACHE_BYTE_LIMIT`. |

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
- Freshness is at most 24 hours. `Cache-Control` can shorten it; `no-cache`
  forces revalidation; `no-store` or a wildcard `Vary` prevent storage; `Age`
  reduces freshness. `Expires` is not used. For anonymous records `private`
  and `Authorization` in `Vary` also prevent storage. A token-seen record is
  kept only in this user's private cache, so those two do not.
- Stale records revalidate with `If-None-Match`, else `If-Modified-Since`. A
  304 refreshes only the matching stored representation at the same URL;
  redirected responses are never stored.
- HTTP 401/403/404 delete the record. Other failures keep it but never return
  it as a fresh success; a failed stale refresh in file lookup is an error.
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

## Budget

- At most 256 records and 64 MiB of final-file bytes, shared by anonymous and
  token-seen records, so a token-seen record can evict an anonymous one. An
  older build cannot read token-seen records and never evicts them. A write evicts the
  oldest observations (by validation time, then filename) to fit; this is not
  access-order LRU, and reads never touch timestamps.
- Records in an active cooldown and records that cannot be classified are
  never evicted. If they leave no room, the new record is not stored and the
  live result is still returned.
- A scan covers at most 4096 directory entries; an incomplete scan refuses new
  persistence rather than evicting from a partial view.
- Coordination is per process and per lexical directory path; separate
  processes and path aliases are not coordinated.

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
  - `source_url`, `observed_at`, `freshness` (`fresh`/`stale`), `fresh_until`,
    `revision_observed` (`null` for search rows), and
    `discovery_only: true`.
  Download options are empty and compatibility hints are cleared. A search
  row's freshness uses the search cache's 24-hour recheck threshold. Search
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
