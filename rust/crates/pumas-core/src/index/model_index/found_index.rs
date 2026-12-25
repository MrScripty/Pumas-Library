//! Read the model index of a drive that was found, not added (ADR 0019 §8).
//!
//! The file may come from anyone, so nothing about it is taken on trust, and
//! nothing on its drive changes: SQLite opens it as immutable, which writes
//! no `-wal`, `-shm` or journal beside it. An index another program did not
//! close cleanly needs those files; its caller hands over a private copy.
//!
//! What is read is only which models the library lists. Only the `models`
//! table and its indexes are touched, and they may hold no SQL of their own
//! that a read would run: no generated column, no index this build does not
//! make, and column checks are off. SQLite cannot interrupt a single
//! function call, so such SQL could use up memory or time without end.

use super::*;
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Instant;

/// The longest text or row read. Model metadata is far below it, and is not
/// read here.
const MAX_VALUE_BYTES: i32 = 16 * 1024 * 1024;
const MAX_ID_BYTES: i64 = 4096;
const MAX_NAME_BYTES: i64 = 16 * 1024;
/// The bound `strict_catalog_snapshot` uses.
const MAX_MODELS: i64 = 100_000;
/// All text kept from one index.
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// SQLite instructions between two looks at the clock.
const STEPS_PER_CHECK: i32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FoundIndexProblem {
    NewerVersion,
    UnknownSchema,
    Damaged,
    Unreadable,
    TooLarge,
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundIndexError {
    pub problem: FoundIndexProblem,
    pub reason: String,
}

impl FoundIndexError {
    fn new(problem: FoundIndexProblem, reason: impl Into<String>) -> Self {
        Self {
            problem,
            reason: reason.into(),
        }
    }
}

impl From<rusqlite::Error> for FoundIndexError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode;
        let problem = match error.sqlite_error_code() {
            Some(ErrorCode::OperationInterrupted) => FoundIndexProblem::TimedOut,
            Some(
                ErrorCode::CannotOpen | ErrorCode::SystemIoFailure | ErrorCode::PermissionDenied,
            ) => FoundIndexProblem::Unreadable,
            Some(ErrorCode::TooBig | ErrorCode::OutOfMemory) => FoundIndexProblem::TooLarge,
            _ => FoundIndexProblem::Damaged,
        };
        let reason = match problem {
            FoundIndexProblem::TimedOut => "reading the library database took too long".to_string(),
            _ => format!("the library database cannot be read: {error}"),
        };
        Self::new(problem, reason)
    }
}

/// How the file may be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FoundIndexAccess {
    /// On its drive, as immutable.
    InPlace,
    /// A private copy on this computer, with the journal it was found with.
    PrivateCopy,
}

/// A model as the index lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundIndexModel {
    pub id: String,
    pub official_name: Option<String>,
    pub model_type: Option<String>,
}

/// The models of the index at `path`; a row that cannot be used is an `Err`
/// saying why.
pub(crate) fn read_found_index(
    path: &Path,
    access: FoundIndexAccess,
    deadline: Instant,
) -> std::result::Result<Vec<std::result::Result<FoundIndexModel, String>>, FoundIndexError> {
    let mut conn = open(path, access)?;
    conn.progress_handler(STEPS_PER_CHECK, Some(move || Instant::now() >= deadline))?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_VALUE_BYTES)?;
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    // Before the first statement that reads the file: its schema may not
    // call functions with side effects, and may not be written.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.execute_batch(
        "PRAGMA query_only=ON; PRAGMA cell_size_check=ON; PRAGMA temp_store=MEMORY; \
         PRAGMA ignore_check_constraints=ON;",
    )?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > schema_identity::INDEX_SCHEMA_VERSION {
        return Err(FoundIndexError::new(
            FoundIndexProblem::NewerVersion,
            format!(
                "a newer Pumas wrote this library (database version {version}; this Pumas reads \
                 up to {}). Update Pumas to open it",
                schema_identity::INDEX_SCHEMA_VERSION
            ),
        ));
    }
    if version < 0 {
        return Err(FoundIndexError::new(
            FoundIndexProblem::UnknownSchema,
            format!("database version {version} is not one Pumas writes"),
        ));
    }
    check_schema(&conn)?;
    check_integrity(&conn)?;
    read_models(&conn)
}

fn open(path: &Path, access: FoundIndexAccess) -> std::result::Result<Connection, FoundIndexError> {
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(match access {
        FoundIndexAccess::InPlace => Connection::open_with_flags(
            immutable_uri(path)?,
            flags
                | OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?,
        // Writable, so that SQLite can apply the journal it was left with.
        FoundIndexAccess::PrivateCopy => {
            Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_READ_WRITE)?
        }
    })
}

/// `file:` URI of `path` with `immutable=1`. Every byte outside the
/// unreserved set is percent-encoded, so no name can end the path early or
/// add a parameter.
fn immutable_uri(path: &Path) -> std::result::Result<String, FoundIndexError> {
    use std::fmt::Write;
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = {
        let plain = crate::platform::child_process_path(path);
        let text = plain.to_str().ok_or_else(|| {
            FoundIndexError::new(
                FoundIndexProblem::Unreadable,
                "the path of the library database is not valid Unicode",
            )
        })?;
        format!("/{}", text.replace('\\', "/")).into_bytes()
    };
    let mut uri = String::from("file://");
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-_.~:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

/// `(type, name)` of every object this build creates, with its SQL.
type OwnSchema = HashMap<(String, String), Option<String>>;

/// The schema of a new index, built once in memory by the code that creates
/// real ones, so the two cannot differ.
fn own_schema() -> std::result::Result<&'static OwnSchema, FoundIndexError> {
    static OWN: OnceLock<OwnSchema> = OnceLock::new();
    if let Some(own) = OWN.get() {
        return Ok(own);
    }
    let built = build_own_schema().map_err(|error| {
        FoundIndexError::new(
            FoundIndexProblem::Unreadable,
            format!("Pumas could not prepare its check of the database: {error}"),
        )
    })?;
    Ok(OWN.get_or_init(|| built))
}

fn build_own_schema() -> Result<OwnSchema> {
    let mut conn = Connection::open_in_memory()?;
    ModelIndex::ensure_index_schema(&mut conn, &FTS5Config::default())?;
    ModelIndex::ensure_intent_schema(&mut conn)?;
    let mut statement = conn.prepare("SELECT type, name, sql FROM sqlite_schema")?;
    let objects = statement
        .query_map([], |row| {
            Ok(((row.get(0)?, row.get(1)?), row.get::<_, Option<String>>(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(objects)
}

/// SQL with every run of white space as one space and without
/// `IF NOT EXISTS`, which SQLite does not store.
fn normal(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_virtual(sql: &str) -> bool {
    normal(sql)
        .to_ascii_uppercase()
        .starts_with("CREATE VIRTUAL ")
}

/// Refuse any object this build does not create itself, and any whose code
/// reading `models` could run that differs from this build's.
fn check_schema(conn: &Connection) -> std::result::Result<(), FoundIndexError> {
    let own = own_schema()?;
    let foreign = |kind: &str, name: &str| {
        FoundIndexError::new(
            FoundIndexProblem::UnknownSchema,
            format!(
                "its database holds a {kind} this Pumas does not know (\"{name}\"). A newer Pumas \
                 or another program may have made it"
            ),
        )
    };
    let mut own_indexes = HashSet::new();
    let mut statement = conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let name: String = row.get(1)?;
        let table: String = row.get(2)?;
        let sql: Option<String> = row.get(3)?;
        let Some(expected) = own.get(&(kind.clone(), name.clone())) else {
            return Err(foreign(&kind, &name));
        };
        let same = expected.as_deref().map(normal) == sql.as_deref().map(normal);
        let as_expected = match kind.as_str() {
            // Older releases wrote other column checks, which is why an
            // ordinary table is held to its name and `models` to its columns.
            "table" => {
                let runs_code = |sql: &Option<String>| sql.as_deref().is_none_or(is_virtual);
                same || !(runs_code(expected) || runs_code(&sql))
            }
            // Other releases may index other tables differently.
            "index" => same || table != "models",
            _ => same,
        };
        if !as_expected {
            return Err(foreign(&kind, &name));
        }
        if kind == "index" && same {
            own_indexes.insert(name);
        }
    }
    drop(rows);
    // The table and name written beside an index's SQL need not be true.
    // This is what SQLite made of the SQL.
    let indexes = conn
        .prepare("PRAGMA index_list(models)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(name) = indexes.iter().find(|name| !own_indexes.contains(*name)) {
        return Err(foreign("index", name));
    }
    let columns = conn
        .prepare("PRAGMA table_xinfo(models)")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let expected = schema_identity::MODEL_COLUMNS
        .iter()
        .enumerate()
        .map(|(position, name)| ((*name).to_string(), i64::from(position == 0), 0));
    // Hidden and generated columns (the last field) are never Pumas's.
    if !columns.into_iter().eq(expected) {
        return Err(FoundIndexError::new(
            FoundIndexProblem::UnknownSchema,
            "its database has no models table like the one Pumas creates",
        ));
    }
    Ok(())
}

/// Check the `models` table and its indexes. Nothing else is read, and a
/// check of another table would run the SQL of its generated columns.
fn check_integrity(conn: &Connection) -> std::result::Result<(), FoundIndexError> {
    let finding: String = conn.query_row("PRAGMA quick_check(\"models\")", [], |row| row.get(0))?;
    if finding != "ok" {
        return Err(FoundIndexError::new(
            FoundIndexProblem::Damaged,
            format!("the library database is damaged: {finding}"),
        ));
    }
    Ok(())
}

fn read_models(
    conn: &Connection,
) -> std::result::Result<Vec<std::result::Result<FoundIndexModel, String>>, FoundIndexError> {
    let count: i64 = conn.query_row("SELECT count(*) FROM models", [], |row| row.get(0))?;
    if count > MAX_MODELS {
        return Err(FoundIndexError::new(
            FoundIndexProblem::TooLarge,
            format!("it lists {count} models; Pumas reads up to {MAX_MODELS} from a found drive"),
        ));
    }
    // A value over its limit is never loaded.
    let text = |column: &str, limit: i64| {
        format!(
            "CASE WHEN typeof({column}) = 'text' AND octet_length({column}) <= {limit} \
             THEN {column} END"
        )
    };
    let sql = format!(
        "SELECT {}, {}, {} FROM models ORDER BY id",
        text("id", MAX_ID_BYTES),
        text("official_name", MAX_NAME_BYTES),
        text("model_type", MAX_ID_BYTES)
    );
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query([])?;
    let mut models = Vec::new();
    let mut kept = 0_usize;
    while let Some(row) = rows.next()? {
        // Text that is not UTF-8 is no value either.
        let value = |column| {
            row.get_ref(column)
                .ok()
                .and_then(|value| value.as_str().ok().map(str::to_string))
        };
        let (id, official_name, model_type) = (value(0), value(1), value(2));
        kept += [&id, &official_name, &model_type]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>();
        if kept > MAX_TEXT_BYTES {
            return Err(FoundIndexError::new(
                FoundIndexProblem::TooLarge,
                "the names of its models are longer than Pumas reads from a found drive",
            ));
        }
        models.push(match id {
            Some(id) => Ok(FoundIndexModel {
                id,
                official_name,
                model_type,
            }),
            None => Err("its ID is not text, or is too long".to_string()),
        });
    }
    Ok(models)
}

#[cfg(test)]
mod tests;
