//! The local catalog: every repository Pumas has seen, one `repo_details`
//! row each, with a full-text index over its name, kind, formats, quants and
//! tags. Searches, detail lookups and tree fetches all feed it.
//!
//! A catalog answer is a dated observation for discovery. It never decides
//! which revision or bytes a download fetches.

use super::{repo_details_from_row, repo_details_row, CachedRepoDetails, HfSearchCache};
use crate::error::Result;
use crate::model_library::types::HfSeenWith;
use crate::models::{DownloadOption, HuggingFaceModel};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, OptionalExtension, Transaction};
use std::collections::HashMap;

/// `repo_details`. `id` is what the full-text index refers to: a rowid of its
/// own that `VACUUM` keeps.
const REPO_TABLE: &str = "(
    id INTEGER PRIMARY KEY,
    repo_id TEXT NOT NULL UNIQUE,
    last_modified TEXT,
    name TEXT NOT NULL,
    developer TEXT NOT NULL,
    kind TEXT NOT NULL,
    formats TEXT NOT NULL,
    quants TEXT NOT NULL,
    download_options TEXT,
    url TEXT NOT NULL,
    downloads INTEGER,
    total_size_bytes INTEGER,
    cached_at TEXT NOT NULL,
    last_accessed TEXT NOT NULL,
    data_size_bytes INTEGER NOT NULL,
    seen_with TEXT,
    -- What only Hugging Face says: NULL until a response carried it.
    tags TEXT,
    license TEXT,
    model_card TEXT,
    visibility TEXT,
    revision TEXT,
    learned_from TEXT
)";

/// Columns every earlier build's `repo_details` has once `seen_with` is added.
const EARLIER_COLUMNS: &str = "repo_id, last_modified, name, developer, kind, formats, quants, \
     download_options, url, downloads, total_size_bytes, cached_at, last_accessed, \
     data_size_bytes, seen_with";

/// The text one repository is found by. `{p}` is the row's qualifier.
const CATALOG_TEXT: &str = "({p}repo_id || ' ' || {p}kind || ' ' || {p}formats || ' ' \
     || {p}quants || ' ' || COALESCE({p}tags, ''))";

fn catalog_text(qualifier: &str) -> String {
    CATALOG_TEXT.replace("{p}", qualifier)
}

/// Index bytes per byte of catalog text: what a trigram index with positions
/// takes, measured on a 1,711-repository cache.
const INDEX_BYTES_PER_TEXT_BYTE: u32 = 3;

/// A repository row's bytes against the size bound, as for searches: its
/// stored values, `repo_id` again in its index, its share of the full-text
/// index, a row id in each, and each b-tree entry's bookkeeping.
pub(super) fn repo_row_bytes() -> String {
    let text = catalog_text("");
    format!(
        "(2 * length(CAST(repo_id AS BLOB)) \
         + COALESCE(length(CAST(last_modified AS BLOB)), 0) \
         + length(CAST(name AS BLOB)) + length(CAST(developer AS BLOB)) \
         + length(CAST(kind AS BLOB)) + length(CAST(formats AS BLOB)) \
         + length(CAST(quants AS BLOB)) + COALESCE(length(CAST(download_options AS BLOB)), 0) \
         + length(CAST(url AS BLOB)) + length(CAST(cached_at AS BLOB)) \
         + length(CAST(last_accessed AS BLOB)) + COALESCE(length(CAST(seen_with AS BLOB)), 0) \
         + COALESCE(length(CAST(tags AS BLOB)), 0) + COALESCE(length(CAST(license AS BLOB)), 0) \
         + COALESCE(length(CAST(model_card AS BLOB)), 0) \
         + COALESCE(length(CAST(visibility AS BLOB)), 0) \
         + COALESCE(length(CAST(revision AS BLOB)), 0) \
         + COALESCE(length(CAST(learned_from AS BLOB)), 0) \
         + {INDEX_BYTES_PER_TEXT_BYTE} * length(CAST({text} AS BLOB)) \
         + 3 * 8 + 2 * 8 + 31 + 11)"
    )
}

/// What taught Pumas about a repository last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LearnedFrom {
    Search,
    Detail,
    /// Only its file tree: no kind, tags or popularity.
    Tree,
}

impl LearnedFrom {
    fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Detail => "detail",
            Self::Tree => "tree",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "search" => Some(Self::Search),
            "detail" => Some(Self::Detail),
            "tree" => Some(Self::Tree),
            _ => None,
        }
    }
}

/// What a Hugging Face response said that a [`HuggingFaceModel`] does not
/// carry.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepoFacts {
    pub(crate) tags: Vec<String>,
    /// `public-ungated`, `gated`, `private`, `disabled` or `unknown`.
    pub(crate) visibility: String,
    pub(crate) revision: Option<String>,
}

/// One write to a repository's row.
pub(crate) struct RepoWrite<'a> {
    pub(crate) model: &'a HuggingFaceModel,
    /// `None` keeps the row's options and size while the repository has not
    /// changed since they were learned.
    pub(crate) download_options: Option<&'a [DownloadOption]>,
    /// `None` keeps the row's tag.
    pub(crate) seen_with: Option<HfSeenWith>,
    /// `None` when the write learned nothing new from Hugging Face: the row
    /// keeps its tags, license, card, visibility and revision.
    pub(crate) facts: Option<&'a RepoFacts>,
    pub(crate) learned_from: LearnedFrom,
    /// `None` keeps the row's observation time, and so its place in the size
    /// bound's order.
    pub(crate) observed_at: Option<DateTime<Utc>>,
}

/// A repository's row as read back.
#[derive(Debug, Clone)]
pub(crate) struct RepoRow {
    pub(crate) details: CachedRepoDetails,
    pub(crate) tags: Vec<String>,
    license: Option<String>,
    model_card: Option<HashMap<String, serde_json::Value>>,
    pub(crate) visibility: Option<String>,
    pub(crate) revision: Option<String>,
    pub(crate) learned_from: Option<LearnedFrom>,
}

impl RepoRow {
    /// Whether the row holds what a model lookup would return: a response
    /// with the repository's card data taught it. An empty card is such an
    /// answer too: the repository has none.
    pub(crate) fn describes_model(&self) -> bool {
        self.model_card.is_some()
    }

    pub(crate) fn into_model(self) -> HuggingFaceModel {
        HuggingFaceModel {
            license: self.license,
            model_card: self.model_card.filter(|card| !card.is_empty()),
            ..self.details.into()
        }
    }
}

const ROW_COLUMNS: &str = "r.repo_id, r.last_modified, r.name, r.developer, r.kind, r.formats, \
     r.quants, r.download_options, r.url, r.downloads, r.total_size_bytes, r.cached_at, \
     r.seen_with, r.tags, r.license, r.model_card, r.visibility, r.revision, r.learned_from";

fn repo_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepoRow> {
    let json = |index: usize| row.get::<_, Option<String>>(index);
    Ok(RepoRow {
        details: repo_details_from_row(repo_details_row(row)?),
        tags: json(13)?
            .and_then(|tags| serde_json::from_str(&tags).ok())
            .unwrap_or_default(),
        license: row.get(14)?,
        model_card: json(15)?.and_then(|card| serde_json::from_str(&card).ok()),
        visibility: row.get(16)?,
        revision: row.get(17)?,
        learned_from: json(18)?.as_deref().and_then(LearnedFrom::parse),
    })
}

/// Bring `repo_details` and its full-text index to this build's shape.
///
/// Runs in the caller's transaction, so an interrupted upgrade leaves the
/// earlier table as it was. An earlier build that opens the store afterwards
/// still works on it: it names its columns, and the triggers keep the index.
pub(super) fn upgrade(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let has_id = tx
        .prepare("SELECT 1 FROM pragma_table_info('repo_details') WHERE name = 'id'")?
        .exists([])?;
    let exists = tx
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'repo_details'")?
        .exists([])?;
    if !exists {
        tx.execute_batch(&format!("CREATE TABLE repo_details {REPO_TABLE};"))?;
    } else if !has_id {
        tx.execute_batch(&format!(
            "CREATE TABLE repo_details_catalog {REPO_TABLE};
             INSERT INTO repo_details_catalog ({EARLIER_COLUMNS}, learned_from)
                 SELECT {EARLIER_COLUMNS}, 'search' FROM repo_details ORDER BY rowid;
             DROP TABLE repo_details;
             ALTER TABLE repo_details_catalog RENAME TO repo_details;"
        ))?;
    }
    let (new_text, own_text) = (catalog_text("new."), catalog_text(""));
    tx.execute_batch(&format!(
        "DROP INDEX IF EXISTS idx_repo_last_accessed;
         DROP INDEX IF EXISTS idx_repo_last_modified;
         CREATE VIRTUAL TABLE IF NOT EXISTS repo_catalog USING fts5(
             text, content = '', contentless_delete = 1, tokenize = 'trigram');
         CREATE TRIGGER IF NOT EXISTS repo_catalog_insert AFTER INSERT ON repo_details BEGIN
             INSERT OR REPLACE INTO repo_catalog (rowid, text) VALUES (new.id, {new_text});
         END;
         CREATE TRIGGER IF NOT EXISTS repo_catalog_delete AFTER DELETE ON repo_details BEGIN
             DELETE FROM repo_catalog WHERE rowid = old.id;
         END;
         CREATE TRIGGER IF NOT EXISTS repo_catalog_update
             AFTER UPDATE OF repo_id, kind, formats, quants, tags ON repo_details BEGIN
             INSERT OR REPLACE INTO repo_catalog (rowid, text) VALUES (new.id, {new_text});
         END;"
    ))?;
    // An earlier build replaces rows without its delete reaching the index
    // (`INSERT OR REPLACE` runs no delete trigger), and a new index is empty.
    let in_step: bool = tx.query_row(
        "SELECT (SELECT COUNT(*) FROM repo_catalog_docsize) = (SELECT COUNT(*) FROM repo_details)",
        [],
        |row| row.get(0),
    )?;
    if !in_step {
        tx.execute_batch(&format!(
            "INSERT INTO repo_catalog (repo_catalog) VALUES ('delete-all');
             INSERT INTO repo_catalog (rowid, text) SELECT id, {own_text} FROM repo_details;"
        ))?;
    }
    Ok(())
}

fn row_bytes(tx: &Transaction<'_>, repo_id: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        &format!(
            "SELECT COALESCE(SUM({}), 0) FROM repo_details WHERE repo_id = ?1",
            repo_row_bytes()
        ),
        [repo_id],
        |row| row.get(0),
    )
}

fn as_json(value: &impl serde::Serialize) -> Option<String> {
    serde_json::to_string(value).ok()
}

/// Whether an anonymous response already described this state of the
/// repository.
fn described_anonymously(tx: &Transaction<'_>, model: &HuggingFaceModel) -> rusqlite::Result<bool> {
    tx.prepare(
        "SELECT 1 FROM repo_details WHERE repo_id = ?1 AND last_modified IS ?2 \
         AND seen_with = 'anonymous' AND model_card IS NOT NULL",
    )?
    .exists(params![model.repo_id, model.release_date])
}

/// Write a repository's row; returns how many bytes it grew the store by.
///
/// - A row stays `token` while anything the token taught remains on it, and
///   a lookup with the token leaves alone what anonymous lookups can already
///   answer from.
/// - A row a search listed stays the search's when a lookup adds to it:
///   stored searches need it.
pub(super) fn put_repo(tx: &Transaction<'_>, write: &RepoWrite<'_>) -> rusqlite::Result<i64> {
    let RepoWrite { model, facts, .. } = write;
    if write.learned_from == LearnedFrom::Detail
        && write.seen_with == Some(HfSeenWith::Token)
        && described_anonymously(tx, model)?
    {
        return Ok(0);
    }
    let replaced = row_bytes(tx, &model.repo_id)?;
    let now = Utc::now();
    // What a response says about the card, also that there is none.
    let model_card = match (&model.model_card, facts) {
        (Some(card), _) => as_json(card),
        (None, Some(_)) => Some("{}".to_owned()),
        (None, None) => None,
    };
    let list = |values: &[String]| as_json(&values).unwrap_or_else(|| "[]".into());
    tx.execute(
        "INSERT INTO repo_details (repo_id, last_modified, name, developer, kind, formats, \
             quants, download_options, url, downloads, total_size_bytes, cached_at, \
             last_accessed, data_size_bytes, seen_with, tags, license, model_card, visibility, \
             revision, learned_from) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, COALESCE(?8, '[]'), ?9, ?10, ?11, ?12, ?13, 0, ?14, \
             ?15, ?16, ?17, ?18, ?19, ?20) \
         ON CONFLICT(repo_id) DO UPDATE SET \
             download_options = CASE WHEN ?8 IS NULL AND excluded.last_modified IS last_modified \
                 THEN download_options ELSE excluded.download_options END, \
             total_size_bytes = CASE WHEN ?8 IS NULL AND excluded.last_modified IS last_modified \
                 THEN total_size_bytes ELSE excluded.total_size_bytes END, \
             last_modified = excluded.last_modified, name = excluded.name, \
             developer = excluded.developer, kind = excluded.kind, formats = excluded.formats, \
             quants = excluded.quants, url = excluded.url, downloads = excluded.downloads, \
             cached_at = CASE WHEN ?21 THEN excluded.cached_at ELSE cached_at END, \
             last_accessed = excluded.last_accessed, \
             seen_with = CASE WHEN seen_with = 'token' \
                 AND ((NOT ?22 AND tags IS NOT NULL) OR (?8 IS NULL \
                     AND excluded.last_modified IS last_modified \
                     AND COALESCE(download_options, '[]') <> '[]')) \
                 THEN seen_with ELSE COALESCE(excluded.seen_with, seen_with) END, \
             tags = CASE WHEN ?22 THEN excluded.tags ELSE tags END, \
             license = CASE WHEN ?22 THEN excluded.license \
                 ELSE COALESCE(excluded.license, license) END, \
             model_card = CASE WHEN ?22 OR excluded.last_modified IS NOT last_modified \
                 THEN excluded.model_card ELSE COALESCE(excluded.model_card, model_card) END, \
             visibility = CASE WHEN ?22 THEN excluded.visibility ELSE visibility END, \
             revision = CASE WHEN ?22 THEN excluded.revision ELSE revision END, \
             learned_from = CASE WHEN NOT ?21 \
                     OR (learned_from = 'search' AND excluded.learned_from = 'detail') \
                 THEN learned_from ELSE excluded.learned_from END",
        params![
            model.repo_id,
            model.release_date,
            model.name,
            model.developer,
            model.kind,
            list(&model.formats),
            list(&model.quants),
            write
                .download_options
                .map(|options| as_json(&options).unwrap_or_else(|| "[]".into())),
            model.url,
            model.downloads.and_then(|value| i64::try_from(value).ok()),
            model
                .total_size_bytes
                .and_then(|value| i64::try_from(value).ok()),
            write.observed_at.unwrap_or(now).to_rfc3339(),
            now.to_rfc3339(),
            write.seen_with.map(HfSeenWith::as_str),
            facts.map(|facts| list(&facts.tags)),
            model.license,
            model_card,
            facts.map(|facts| facts.visibility.as_str()),
            facts.and_then(|facts| facts.revision.as_deref()),
            write.learned_from.as_str(),
            write.observed_at.is_some(),
            facts.is_some(),
        ],
    )?;
    Ok(row_bytes(tx, &model.repo_id)? - replaced)
}

/// Add a repository known only by its file tree. A row that is already
/// there says more and stays.
pub(super) fn insert_unknown_repo(
    tx: &Transaction<'_>,
    write: &RepoWrite<'_>,
) -> rusqlite::Result<i64> {
    let known = tx
        .prepare("SELECT 1 FROM repo_details WHERE repo_id = ?1")?
        .exists([&write.model.repo_id])?;
    if known {
        Ok(0)
    } else {
        put_repo(tx, write)
    }
}

/// Hugging Face withdrew a repository's details (gone, or no longer visible)
/// or asked that they not be kept, answering a request sent with `access`.
/// A row only a lookup taught goes with them once the other access has no
/// details (`other_key`) either; one a search listed stays, without the card a
/// lookup would answer from. What the other access learned stays as it is.
pub(super) fn forget_lookup(
    tx: &Transaction<'_>,
    repo_id: &str,
    access: HfSeenWith,
    other_key: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM repo_details WHERE repo_id = ?1 AND learned_from = 'detail' \
         AND (COALESCE(seen_with, ?2) = ?2 OR model_card IS NULL) \
         AND NOT EXISTS (SELECT 1 FROM model_details WHERE record_key = ?3)",
        [repo_id, access.as_str(), other_key],
    )?;
    tx.execute(
        "UPDATE repo_details SET model_card = NULL WHERE repo_id = ?1 \
         AND COALESCE(seen_with, ?2) = ?2",
        [repo_id, access.as_str()],
    )?;
    Ok(())
}

/// The words of a search, split as Hugging Face splits repository names:
/// `qwen3-8b` also finds `Qwen3-VL-8B`.
fn search_words(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn row_of(
    conn: &rusqlite::Connection,
    repo_id: &str,
) -> rusqlite::Result<Option<RepoRow>> {
    conn.query_row(
        &format!("SELECT {ROW_COLUMNS} FROM repo_details r WHERE r.repo_id = ?1"),
        [repo_id],
        repo_row,
    )
    .optional()
}

impl HfSearchCache {
    pub(crate) fn repo_row(&self, repo_id: &str) -> Result<Option<RepoRow>> {
        self.read("read a repository", |conn| row_of(conn, repo_id))
    }

    /// Every repository row, ordered by repository ID, for offline browsing.
    pub(crate) fn repo_rows(&self) -> Result<Vec<RepoRow>> {
        self.read("list repositories", |conn| {
            conn.prepare(&format!(
                "SELECT {ROW_COLUMNS} FROM repo_details r ORDER BY r.repo_id"
            ))?
            .query_map([], repo_row)?
            .collect()
        })
    }

    /// Repositories Pumas has seen that match `query`, best first: the query
    /// as typed in the repository's name, then all its words there, then by
    /// downloads. Every word must match its name, kind, formats, quants or
    /// tags. `kind` is a pipeline tag. An empty query browses by downloads.
    pub(crate) fn search_catalog(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<RepoRow>> {
        let phrase = query.trim().to_lowercase();
        let words = search_words(&phrase);
        if words.is_empty() && !phrase.is_empty() {
            return Ok(Vec::new());
        }
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let mut bind = |value: rusqlite::types::Value| {
            values.push(value);
            format!("?{}", values.len())
        };
        let mut filters = vec!["r.visibility IS NOT 'disabled'".to_owned()];
        // The index holds three-character sequences, so shorter words are
        // checked on the text itself.
        let (indexed, short): (Vec<&String>, Vec<&String>) =
            words.iter().partition(|word| word.chars().count() >= 3);
        if !indexed.is_empty() {
            let expression = indexed
                .iter()
                .map(|word| format!("\"{word}\""))
                .collect::<Vec<_>>()
                .join(" AND ");
            let expression = bind(expression.into());
            filters.push(format!(
                "r.id IN (SELECT rowid FROM repo_catalog WHERE repo_catalog MATCH {expression})"
            ));
        }
        for word in short {
            let word = bind(word.clone().into());
            filters.push(format!("instr(lower({}), {word}) > 0", catalog_text("r.")));
        }
        if let Some(kind) = kind {
            let kind = bind(kind.to_owned().into());
            filters.push(format!("r.kind = {kind}"));
        }
        let phrase = bind(phrase.into());
        let mut named = vec!["1".to_owned()];
        for word in &words {
            let word = bind(word.clone().into());
            named.push(format!("instr(lower(r.repo_id), {word}) > 0"));
        }
        let limit = bind(i64::try_from(limit).unwrap_or(i64::MAX).into());
        let offset = bind(i64::try_from(offset).unwrap_or(i64::MAX).into());
        let sql = format!(
            "SELECT {ROW_COLUMNS} FROM repo_details r WHERE {} \
             ORDER BY instr(lower(r.repo_id), {phrase}) > 0 DESC, ({}) DESC, \
                 r.downloads IS NULL, r.downloads DESC, r.repo_id \
             LIMIT {limit} OFFSET {offset}",
            filters.join(" AND "),
            named.join(" AND "),
        );
        self.read("search the local catalog", |conn| {
            conn.prepare(&sql)?
                .query_map(params_from_iter(values), repo_row)?
                .collect()
        })
    }
}

#[cfg(test)]
mod tests;
