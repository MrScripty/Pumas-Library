//! Records of models whose home is another volume (ADR 0019 §2).
//!
//! The database of a model's home decides its records. The rows here are the
//! main drive's copy of them, so that a model stays listed while its drive is
//! away. Every change goes through one place, [`ModelIndex::commit_records`]:
//! it commits the change in the home's database first and here second. A
//! change that the home cannot take now is refused, and nothing is changed.
//!
//! `model_homes` names those models. It follows the volume, where a model is
//! at home exactly when its folder is under `library/`; it is what this
//! database knows about that while the drive is away.

use super::*;
use crate::model_library::volumes::drive_lock::DriveLock;
use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use std::collections::{BTreeMap, BTreeSet};

/// The schema with the tables below. An index is raised to it before the
/// first model gets a home on another volume; earlier releases then refuse it
/// before they write anything.
pub(crate) const HOMES_SCHEMA_VERSION: i64 = 2;

/// Finds the homes of models on other volumes. Installed by the library.
pub(crate) trait HomeVolumes: Send + Sync {
    /// The `library/` folder of the volume, when its records can be changed
    /// now; the error says why not.
    fn writable_library(&self, volume_id: &str) -> Result<PathBuf>;

    /// Fail while the records of `model_id` must stay as they are there.
    fn may_change(&self, _model_id: &str) -> Result<()> {
        Ok(())
    }

    /// Fail when the volume this index is on, open alone, is not there any
    /// more.
    fn require_in_place(&self) -> Result<()> {
        Ok(())
    }

    /// Told how far a change is; tests stop there.
    fn reached(&self, _step: &str) -> Result<()> {
        Ok(())
    }
}

/// A model at home on another volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelHome {
    pub model_id: String,
    pub volume_id: String,
    /// The record of its files (`.pumas-payload.json`), when it has one.
    pub payload_id: Option<String>,
}

struct RecordTable {
    name: &'static str,
    columns: &'static str,
    order: &'static str,
}

/// Every table that holds records of a model, parents before children.
const RECORD_TABLES: [RecordTable; 7] = [
    RecordTable {
        name: "model_metadata_baselines",
        columns: "model_id, schema_version, baseline_json, created_at, created_by",
        order: "model_id",
    },
    RecordTable {
        name: "model_metadata_overlays",
        columns: "overlay_id, model_id, overlay_json, status, reason, created_at, created_by",
        order: "overlay_id",
    },
    RecordTable {
        name: "model_metadata_history",
        columns: "model_id, overlay_id, actor, action, field_path, old_value_json, \
                  new_value_json, reason, created_at",
        order: "event_id",
    },
    RecordTable {
        name: "model_dependency_bindings",
        columns: "binding_id, model_id, profile_id, profile_version, binding_kind, backend_key, \
                  platform_selector, status, priority, attached_by, attached_at",
        order: "binding_id",
    },
    RecordTable {
        name: "dependency_binding_history",
        columns: "binding_id, model_id, actor, action, old_value_json, new_value_json, reason, \
                  created_at",
        order: "event_id",
    },
    RecordTable {
        name: "model_link_exclusions",
        columns: "model_id, app_id, excluded_at",
        order: "app_id",
    },
    // An edit whose metadata and row are not derived yet.
    RecordTable {
        name: "model_metadata_projection_pending",
        columns: "model_id, token, requested_at",
        order: "model_id",
    },
];

/// The tables that only say how a model came to be as it is.
const PAST: [&str; 3] = [
    "model_metadata_baselines",
    "model_metadata_history",
    "dependency_binding_history",
];

const PROFILE_COLUMNS: &str =
    "profile_id, profile_version, profile_hash, environment_kind, spec_json, created_at";

/// Metadata fields that hold a path of the model's own folder.
const PATH_FIELDS: [&str; 2] = ["source_path", "entry_path"];

/// Everything one database holds about one model. Paths inside the model's
/// folder are relative to the library, so the same records read the same
/// from every drive.
#[derive(Debug, Clone, Default)]
pub(crate) struct ModelRecords {
    row: Option<ModelRecord>,
    tables: Vec<Vec<Vec<SqlValue>>>,
    profiles: Vec<Vec<SqlValue>>,
}

impl ModelRecords {
    fn read(conn: &Connection, id: &str) -> Result<Self> {
        let row = ModelIndex::projection_row(conn, id)?.map(portable);
        let rows = |sql: String| -> Result<Vec<Vec<SqlValue>>> {
            let mut statement = conn.prepare(&sql)?;
            let width = statement.column_count();
            let rows = statement
                .query_map(params![id], |row| {
                    (0..width).map(|column| row.get(column)).collect()
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        };
        let tables: Vec<_> = RECORD_TABLES
            .iter()
            .map(|table| {
                rows(format!(
                    "SELECT {} FROM {} WHERE model_id = ?1 ORDER BY {}",
                    table.columns, table.name, table.order
                ))
            })
            .collect::<Result<_>>()?;
        let profiles = rows(format!(
            "SELECT DISTINCT {PROFILE_COLUMNS} FROM dependency_profiles
             JOIN (SELECT profile_id AS id, profile_version AS version
                   FROM model_dependency_bindings WHERE model_id = ?1)
               ON profile_id = id AND profile_version = version
             ORDER BY profile_id, profile_version"
        ))?;
        Ok(Self {
            row,
            tables,
            profiles,
        })
    }

    /// Whether a model of this name is recorded at all.
    pub(crate) fn present(&self) -> bool {
        self.row.is_some()
    }

    pub(crate) fn row(&self) -> Option<&ModelRecord> {
        self.row.as_ref()
    }

    fn same_row(&self, other: &Self) -> bool {
        match (&self.row, &other.row) {
            (Some(left), Some(right)) => same_model(left, right),
            (None, None) => true,
            _ => false,
        }
    }

    /// The same content. A time alone is not content.
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.same_row(other) && self.same_tables(other)
    }

    /// Everything here, as a person can read it.
    fn as_json(&self) -> Result<serde_json::Value> {
        let row = serde_json::to_value(&self.row)?;
        let mut all = serde_json::json!({ "model": row });
        for (table, rows) in RECORD_TABLES.iter().zip(&self.tables) {
            let rows = rows
                .iter()
                .map(|row| {
                    table
                        .columns
                        .split(',')
                        .map(|name| name.trim().to_string())
                        .zip(row.iter().map(readable))
                        .collect::<serde_json::Map<_, _>>()
                })
                .collect::<Vec<_>>();
            all[table.name] = serde_json::to_value(rows)?;
        }
        Ok(all)
    }

    /// The same for the same content ([`Self::same`]), and only then.
    fn fingerprint(&self) -> Result<String> {
        use sha2::Digest;
        let mut all = self.as_json()?;
        if let Some(model) = all["model"].as_object_mut() {
            model.remove("updated_at");
            if let Some(metadata) = model
                .get_mut("metadata")
                .and_then(|all| all.as_object_mut())
            {
                metadata.remove(content_change::METADATA_TIME);
            }
        }
        Ok(hex::encode(sha2::Sha256::digest(serde_json::to_vec(&all)?)))
    }

    /// Whether nothing of `other`, a home, is missing here. What describes the
    /// model's past may be longer here: the library adds to it at its start,
    /// before it has read the volume. Every choice must be the same.
    pub(crate) fn holds(&self, other: &Self) -> bool {
        let empty = Vec::new();
        self.same_row(other)
            && RECORD_TABLES.iter().enumerate().all(|(index, table)| {
                let own = self.tables.get(index).unwrap_or(&empty);
                let there = other.tables.get(index).unwrap_or(&empty);
                own == there
                    || (PAST.contains(&table.name) && there.iter().all(|row| own.contains(row)))
            })
    }

    fn same_tables(&self, other: &Self) -> bool {
        let empty = Vec::new();
        (0..RECORD_TABLES.len()).all(|table| {
            self.tables.get(table).unwrap_or(&empty) == other.tables.get(table).unwrap_or(&empty)
        })
    }

    /// Make `conn` hold exactly these records of `id`. Returns whether that
    /// changed anything. `library` makes the paths absolute.
    fn write(&self, conn: &Connection, id: &str, library: Option<&Path>) -> Result<bool> {
        let held = Self::read(conn, id)?;
        if held.same(self) {
            return Ok(false);
        }
        if !held.same_tables(self) {
            // Children first. The rows come back below, in the order they
            // were written.
            for table in RECORD_TABLES.iter().rev() {
                conn.execute(
                    &format!("DELETE FROM {} WHERE model_id = ?1", table.name),
                    params![id],
                )?;
            }
        }
        let Some(row) = &self.row else {
            conn.execute("DELETE FROM models WHERE id = ?1", params![id])?;
            return Ok(true);
        };
        if !held.same_row(self) {
            let row = match library {
                None => row.clone(),
                Some(library) => {
                    let mut row = located(row.clone(), library);
                    if let Some(own) = ModelIndex::projection_row(conn, id)? {
                        keep_own_paths(&own, &mut row);
                    }
                    row
                }
            };
            ModelIndex::write_model_row(conn, &row)?;
        }
        if !held.same_tables(self) {
            for profile in &self.profiles {
                keep_profile(conn, profile)?;
            }
            for (table, rows) in RECORD_TABLES.iter().zip(&self.tables) {
                insert_rows(conn, table.name, table.columns, rows)?;
            }
        }
        Ok(true)
    }
}

fn readable(value: &SqlValue) -> serde_json::Value {
    match value {
        SqlValue::Null => serde_json::Value::Null,
        SqlValue::Integer(number) => (*number).into(),
        SqlValue::Real(number) => (*number).into(),
        SqlValue::Text(text) => text.as_str().into(),
        SqlValue::Blob(bytes) => hex::encode(bytes).into(),
    }
}

/// Paths of `own`, a row of this computer, that lead out of the model's folder
/// are not in the records of its home ([`portable`]), and stay here.
fn keep_own_paths(own: &ModelRecord, row: &mut ModelRecord) {
    for field in PATH_FIELDS {
        let outside = own
            .metadata
            .get(field)
            .and_then(|value| value.as_str())
            .filter(|path| inside_folder(&own.id, path).is_none());
        if let (Some(path), Some(fields)) = (outside, row.metadata.as_object_mut()) {
            fields.entry(field).or_insert_with(|| path.into());
        }
    }
}

/// Profiles never change. Another content under the same name and version
/// stays as this database has it.
fn keep_profile(conn: &Connection, profile: &[SqlValue]) -> Result<()> {
    let inserted = conn.execute(
        &format!(
            "INSERT OR IGNORE INTO dependency_profiles ({PROFILE_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
        ),
        rusqlite::params_from_iter(profile),
    )?;
    if inserted == 0 {
        let same: bool = conn.query_row(
            "SELECT environment_kind IS ?3 AND profile_hash IS ?4 FROM dependency_profiles
             WHERE profile_id = ?1 AND profile_version = ?2",
            params![profile[0], profile[1], profile[3], profile[2]],
            |row| row.get(0),
        )?;
        if !same {
            tracing::warn!(
                profile = ?profile[0],
                version = ?profile[1],
                "Two volumes hold different dependency profiles of the same name and version; \
                 each keeps its own"
            );
        }
    }
    Ok(())
}

fn insert_rows(
    conn: &Connection,
    table: &str,
    columns: &str,
    rows: &[Vec<SqlValue>],
) -> Result<()> {
    let width = columns.split(',').count();
    let marks = vec!["?"; width].join(", ");
    let mut statement =
        conn.prepare(&format!("INSERT INTO {table} ({columns}) VALUES ({marks})"))?;
    for row in rows {
        statement.execute(rusqlite::params_from_iter(row))?;
    }
    Ok(())
}

/// `record` with the paths of its own folder relative to the library. Another
/// path means nothing on another computer and says something about this one,
/// so it is left out.
pub(crate) fn portable(mut record: ModelRecord) -> ModelRecord {
    portable_metadata(&record.id, &mut record.metadata);
    record.path = record.id.clone();
    record
}

/// [`portable`] for the metadata of the model `id` alone.
pub(crate) fn portable_metadata(id: &str, metadata: &mut serde_json::Value) {
    each_path(metadata, |path| {
        inside_folder(id, path).map(|inside| {
            let mut path = id.to_string();
            for step in inside {
                path.push('/');
                path.push_str(step);
            }
            path
        })
    });
}

/// Give every path field of `metadata` what `change` makes of it, and leave
/// out the ones it gives nothing for.
fn each_path(metadata: &mut serde_json::Value, change: impl Fn(&str) -> Option<String>) {
    let Some(fields) = metadata.as_object_mut() else {
        return;
    };
    for field in PATH_FIELDS {
        let changed = match fields.get(field) {
            Some(serde_json::Value::String(path)) => change(path),
            _ => continue,
        };
        match changed {
            Some(path) => {
                fields.insert(field.into(), path.into());
            }
            None => {
                fields.remove(field);
            }
        }
    }
}

/// The steps below the folder of the model `id` that `path` leads to. The path
/// may be relative to a library, or absolute and of any computer: what comes
/// after the folder of the model counts. `None` when it leads elsewhere.
fn inside_folder<'a>(id: &str, path: &'a str) -> Option<Vec<&'a str>> {
    let windows = path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
    let absolute = windows || path.starts_with('/');
    let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
    let mut steps: Vec<&str> = path.split(separators).collect();
    if steps.last() == Some(&"") {
        steps.pop();
    }
    let folder: Vec<&str> = id.split('/').collect();
    let start = if steps.starts_with(&folder) {
        0
    } else if absolute {
        steps
            .windows(folder.len())
            .rposition(|window| window == folder)?
    } else {
        return None;
    };
    let inside = steps.split_off(start + folder.len());
    let plain = |step: &&str| {
        let name = Path::new(step);
        !step.is_empty()
            && name.components().count() == 1
            && matches!(
                name.components().next(),
                Some(std::path::Component::Normal(_))
            )
    };
    inside.iter().all(plain).then_some(inside)
}

/// What is wrong with the database at `path`, a finished copy.
pub(crate) fn volume_index_problem(path: &Path) -> Result<Option<String>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let answer: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    Ok((answer != "ok").then_some(answer))
}

/// The opposite of [`portable`], for the library at `library`. Whatever a
/// path says, it leads into the folder of the model there or is left out.
pub(crate) fn located(mut record: ModelRecord, library: &Path) -> ModelRecord {
    record.path = model_folder(&record.id, library).display().to_string();
    located_metadata(&record.id, &mut record.metadata, library);
    record
}

/// [`located`] for the metadata of the model `id` alone.
pub(crate) fn located_metadata(id: &str, metadata: &mut serde_json::Value, library: &Path) {
    each_path(metadata, |path| located_path(id, path, library));
}

fn located_json(id: &str, json: &str, library: &Path) -> Result<String> {
    let mut metadata = serde_json::from_str(json)?;
    located_metadata(id, &mut metadata, library);
    Ok(serde_json::to_string(&metadata)?)
}

/// `path` of the model `id` in the library at `library`.
pub(crate) fn located_path(id: &str, path: &str, library: &Path) -> Option<String> {
    let mut located = model_folder(id, library);
    located.extend(inside_folder(id, path)?);
    Some(located.display().to_string())
}

fn model_folder(id: &str, library: &Path) -> PathBuf {
    let mut folder = library.to_path_buf();
    folder.extend(id.split('/'));
    folder
}

/// Whether `db_path` is the database of an additional volume's `library/`.
pub(crate) fn is_volume_index(db_path: &Path) -> bool {
    use crate::model_library::volumes::{VOLUME_LIBRARY_DIR, VOLUME_STATE_DIR};
    let named = |path: Option<&Path>, name: &str| {
        path.and_then(Path::file_name)
            .is_some_and(|found| found == name)
    };
    let library = db_path.parent();
    named(library, VOLUME_LIBRARY_DIR) && named(library.and_then(Path::parent), VOLUME_STATE_DIR)
}

/// The database of a volume's `library/`, opened for one piece of work, so
/// that an idle Pumas never keeps a drive from being unmounted.
pub(crate) struct VolumeIndex {
    conn: Connection,
    /// Keeps out a Pumas that wants to open the volume alone. Closed after
    /// the database.
    _lock: Option<DriveLock>,
}

/// How long a write waits while another Pumas opens or marks the drive.
const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

impl VolumeIndex {
    pub(crate) fn exists(library: &Path) -> bool {
        library
            .join(crate::model_library::volumes::INDEX_FILENAME)
            .is_file()
    }

    /// Make the database when `library`, an existing folder, has none. It gets
    /// its name when it is complete: a full or unplugged drive leaves no half
    /// of one, which nobody could tell from a damaged one. `before_naming`
    /// comes just before that.
    pub(crate) fn create(library: &Path, before_naming: impl FnOnce() -> Result<()>) -> Result<()> {
        if !library.is_dir() {
            return Err(PumasError::Other(format!(
                "{} is not there; its drive may have been disconnected",
                library.display()
            )));
        }
        if Self::exists(library) {
            return Ok(());
        }
        let making = library.join("models.db.new");
        let clear = || -> Result<()> {
            for name in ["models.db.new", "models.db.new-journal"] {
                let path = library.join(name);
                match std::fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(PumasError::io_with_path(error, &path))
                    }
                    _ => {}
                }
            }
            Ok(())
        };
        clear()?;
        let made = Self::make(&making)
            .and_then(|()| before_naming())
            .and_then(|()| {
                if Self::exists(library) {
                    return Err(PumasError::Other(
                        "another program made the volume's database just now".into(),
                    ));
                }
                std::fs::rename(
                    &making,
                    library.join(crate::model_library::volumes::INDEX_FILENAME),
                )
                .map_err(|error| PumasError::io_with_path(error, &making))
            });
        if made.is_err() {
            // The space may be what is missing. What stays is removed the
            // next time.
            let _ = clear();
        }
        made
    }

    fn make(path: &Path) -> Result<()> {
        ModelIndex::new(path)?.lock_conn()?.execute(
            "INSERT INTO volume_changes (change_id)
             SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM volume_changes)",
            params![new_change()],
        )?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.sync_all())
            .map_err(|error| PumasError::io_with_path(error, path))
    }

    /// Open to change records. The file must exist: a path whose drive is
    /// gone never gets a new database.
    pub(crate) fn open(library: &Path) -> Result<Self> {
        let lock = DriveLock::shared(library.parent().unwrap_or(library), LOCK_PATIENCE).map_err(
            |error| {
                PumasError::Other(format!(
                    "the drive of {} cannot be written now: {error}",
                    library.display()
                ))
            },
        )?;
        let mut index = Self::open_with(library, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        index._lock = Some(lock);
        Ok(index)
    }

    /// Undo a change that was being written when its drive or program went
    /// away. Reading alone cannot do that, and fails until it is done. What
    /// the file holds is not looked at.
    pub(crate) fn undo_unfinished_change(library: &Path) -> Result<()> {
        use crate::model_library::volumes::{look::refuse_shared_journal, INDEX_FILENAME};
        let journal = library.join(format!("{INDEX_FILENAME}-journal"));
        if !std::fs::symlink_metadata(&journal).is_ok_and(|found| found.len() > 0) {
            return Ok(());
        }
        refuse_shared_journal(&journal).map_err(|refusal| PumasError::Other(refusal.reason))?;
        let conn = Connection::open_with_flags(
            library.join(INDEX_FILENAME),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(LOCK_PATIENCE)?;
        // Begins to read, which is when SQLite does it.
        let _: i64 = conn.pragma_query_value(None, "schema_version", |row| row.get(0))?;
        Ok(())
    }

    /// Open to read. A drive that takes no writes can be read too.
    pub(crate) fn open_to_read(library: &Path) -> Result<Self> {
        if let Err(error) = Self::undo_unfinished_change(library) {
            // Reading says what is wrong, if anything is.
            tracing::debug!(%error, "An unfinished change of a volume's database was not undone");
        }
        Self::open_with(library, OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    fn open_with(library: &Path, access: OpenFlags) -> Result<Self> {
        let path = library.join(crate::model_library::volumes::INDEX_FILENAME);
        let conn = Connection::open_with_flags(&path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        ModelIndex::configure_volume_connection(&conn)?;
        ModelIndex::inspect_index_schema_identity(&conn)?;
        Ok(Self { conn, _lock: None })
    }

    /// The models it lists.
    pub(crate) fn model_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare("SELECT id FROM models ORDER BY id")?;
        let ids = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub(crate) fn records(&self, id: &str) -> Result<ModelRecords> {
        ModelRecords::read(&self.conn, id)
    }

    /// The last change made to it.
    pub(crate) fn last_change(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT change_id FROM volume_changes ORDER BY position DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Whether this database continues from the change `id`.
    pub(crate) fn knows_change(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM volume_changes WHERE change_id = ?1)",
            params![id],
            |row| row.get(0),
        )?)
    }

    /// Commit `changes`, durably and as one unit, on top of the change
    /// `continues`. Refused when this database holds another last change: its
    /// own version would be lost. Returns the ID of the last change then.
    fn commit(&mut self, changes: &[(String, ModelRecords)], continues: &str) -> Result<String> {
        let last = self.last_change()?;
        if last.as_deref() != Some(continues) {
            return Err(PumasError::Other(
                if self.knows_change(continues)? {
                    "it holds changes this library has not read yet"
                } else {
                    "its records do not continue from the ones this library knows"
                }
                .into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut changed = false;
        // A model under a new ID takes over rows that the old ID still holds.
        let (gone, kept): (Vec<_>, Vec<_>) =
            changes.iter().partition(|(_, records)| !records.present());
        for (id, records) in gone.into_iter().chain(kept) {
            changed |= records.write(&tx, id, None)?;
        }
        if !changed {
            return Ok(continues.to_string());
        }
        let change = new_change();
        tx.execute(
            "INSERT INTO volume_changes (change_id) VALUES (?1)",
            params![change],
        )?;
        tx.commit()?;
        Ok(change)
    }
}

fn new_change() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl ModelIndex {
    pub(super) fn configure_volume_connection(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "
            PRAGMA foreign_keys=ON;
            PRAGMA busy_timeout=30000;
            PRAGMA synchronous=EXTRA;
            PRAGMA temp_store=MEMORY;
            -- An unfinished change keeps nobody from reading.
            PRAGMA cache_spill=OFF;
            ",
        )?;
        conn.set_limit(
            rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
            found_index::MAX_VALUE_BYTES,
        )?;
        Ok(())
    }

    pub(super) fn ensure_homes_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS model_homes (
               model_id TEXT PRIMARY KEY,
               volume_id TEXT NOT NULL,
               payload_id TEXT
             );
             CREATE TABLE IF NOT EXISTS volume_sync (
               volume_id TEXT PRIMARY KEY,
               last_change TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS volume_changes (
               position INTEGER PRIMARY KEY AUTOINCREMENT,
               change_id TEXT NOT NULL UNIQUE
             );",
        )?;
        Ok(())
    }

    /// Note, on this connection, every change to a record of a model at home
    /// elsewhere, whatever statement makes it. In a volume's own database, that
    /// is every model.
    pub(super) fn watch_home_records(conn: &Connection, on_volume: bool) -> Result<()> {
        let mut sql = String::from(
            "CREATE TEMP TABLE IF NOT EXISTS home_changes (model_id TEXT, volume_id TEXT);",
        );
        let mut watch = |table: &str, column: &str| {
            for (event, sides) in [
                ("INSERT", &["NEW"][..]),
                ("UPDATE", &["OLD", "NEW"][..]),
                ("DELETE", &["OLD"][..]),
            ] {
                let body: String = sides
                    .iter()
                    .map(|side| {
                        if on_volume {
                            return format!(
                                "INSERT INTO home_changes VALUES ({side}.{column}, '');"
                            );
                        }
                        format!(
                            "INSERT INTO home_changes
                             SELECT model_id, volume_id FROM main.model_homes
                             WHERE model_id = {side}.{column};"
                        )
                    })
                    .collect();
                sql.push_str(&format!(
                    "CREATE TEMP TRIGGER IF NOT EXISTS home_{table}_{event}
                     AFTER {event} ON main.{table} BEGIN {body} END;"
                ));
            }
        };
        watch("models", "id");
        for table in &RECORD_TABLES {
            watch(table.name, "model_id");
        }
        conn.execute_batch(&sql)?;
        Ok(())
    }

    /// Whether this index can name homes on other volumes.
    pub(crate) fn has_homes_schema(&self) -> Result<bool> {
        Self::homes_schema_on(&*self.lock_conn()?)
    }

    pub(super) fn homes_schema_on(conn: &Connection) -> Result<bool> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        Ok(version >= HOMES_SCHEMA_VERSION)
    }

    /// Raise this index so that it can. From then on releases before 0.10.0
    /// refuse it before they write to it.
    pub(crate) fn raise_to_homes_schema(&self) -> Result<()> {
        let mut conn = self.lock_conn()?;
        if Self::homes_schema_on(&conn)? {
            return Ok(());
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::ensure_homes_schema(&tx)?;
        tx.pragma_update(None, "user_version", HOMES_SCHEMA_VERSION)?;
        tx.commit()?;
        Self::watch_home_records(&conn, false)
    }

    /// Write a complete copy of this index without its empty pages to the new
    /// file `path`.
    pub(crate) fn back_up_to(&self, path: &Path) -> Result<()> {
        let target = path
            .to_str()
            .ok_or_else(|| PumasError::Other(format!("{} is not valid Unicode", path.display())))?;
        self.lock_conn()?
            .execute("VACUUM INTO ?1", params![target])?;
        Ok(())
    }

    /// Let this index reach the volumes its models are at home on.
    pub(crate) fn install_home_volumes(&self, volumes: Arc<dyn HomeVolumes>) {
        let _ = self.home_volumes.set(volumes);
    }

    pub(crate) fn home_of(&self, id: &str) -> Result<Option<ModelHome>> {
        let conn = self.lock_conn()?;
        if !Self::homes_schema_on(&conn)? {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT model_id, volume_id, payload_id FROM model_homes WHERE model_id = ?1",
                params![id],
                home_row,
            )
            .optional()?)
    }

    pub(crate) fn homes(&self) -> Result<Vec<ModelHome>> {
        let conn = self.lock_conn()?;
        if !Self::homes_schema_on(&conn)? {
            return Ok(Vec::new());
        }
        let mut statement = conn
            .prepare("SELECT model_id, volume_id, payload_id FROM model_homes ORDER BY model_id")?;
        let homes = statement
            .query_map([], home_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(homes)
    }

    /// The last change of `volume_id` this index knows.
    pub(crate) fn last_seen_change(&self, volume_id: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        if !Self::homes_schema_on(&conn)? {
            return Ok(None);
        }
        Self::last_seen_on(&conn, volume_id)
    }

    fn last_seen_on(conn: &Connection, volume_id: &str) -> Result<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT last_change FROM volume_sync WHERE volume_id = ?1",
                params![volume_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn see_change(conn: &Connection, volume_id: &str, change: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO volume_sync (volume_id, last_change) VALUES (?1, ?2)
             ON CONFLICT (volume_id) DO UPDATE SET last_change = excluded.last_change
             WHERE last_change IS NOT excluded.last_change",
            params![volume_id, change],
        )?;
        Ok(())
    }

    /// This index's own copy of the records of `id`.
    pub(crate) fn records(&self, id: &str) -> Result<ModelRecords> {
        ModelRecords::read(&*self.lock_conn()?, id)
    }

    /// Commit `tx`. Records of models at home on another volume are committed
    /// there first. When that fails, nothing changes here either.
    pub(super) fn commit_records(&self, tx: Transaction<'_>) -> Result<()> {
        if !Self::homes_schema_on(&tx)? {
            tx.commit()?;
            return Ok(());
        }
        if self.on_volume {
            return self.commit_on_volume(tx);
        }
        let mut by_volume: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let mut statement = tx.prepare(
                // A model may have got its home, or another ID, in this change.
                "SELECT model_id, volume_id FROM home_changes",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                by_volume
                    .entry(row.get(1)?)
                    .or_default()
                    .insert(row.get(0)?);
            }
        }
        tx.execute("DELETE FROM home_changes", [])?;
        for (volume_id, ids) in by_volume {
            let mut changes = Vec::new();
            for id in ids {
                changes.push((id.clone(), ModelRecords::read(&tx, &id)?));
            }
            let volumes = self.home_volumes.get().ok_or_else(|| {
                home_refusal(
                    &volume_id,
                    "this copy of the library cannot reach its volumes",
                )
            })?;
            let library = volumes.writable_library(&volume_id)?;
            for (id, records) in &changes {
                if records.present() {
                    volumes.may_change(id)?;
                }
            }
            let seen = Self::last_seen_on(&tx, &volume_id)?
                .ok_or_else(|| home_refusal(&volume_id, "its records have not been read yet"))?;
            let change = VolumeIndex::open(&library)
                .and_then(|mut home| home.commit(&changes, &seen))
                .map_err(|error| home_refusal(&volume_id, &error.to_string()))?;
            volumes.reached("edit: home committed")?;
            Self::see_change(&tx, &volume_id, &change)?;
            for (id, records) in &changes {
                if !records.present() {
                    tx.execute("DELETE FROM model_homes WHERE model_id = ?1", params![id])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Commit `tx` in the volume's own database, which is open alone. A change
    /// of a record gets an ID as one of the main library does, which is how
    /// that library learns of it. A time alone is not a change.
    fn commit_on_volume(&self, tx: Transaction<'_>) -> Result<()> {
        if let Some(volumes) = self.home_volumes.get() {
            volumes.require_in_place()?;
        }
        let touched: BTreeSet<String> = tx
            .prepare("SELECT model_id FROM home_changes")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut changed = false;
        if !touched.is_empty() {
            // Reads what the database held before `tx`.
            let before = VolumeIndex::open_to_read(&self.library_folder())?;
            for id in &touched {
                if let Some(row) = Self::projection_row(&tx, id)? {
                    let kept = portable(row.clone());
                    if kept.path != row.path || kept.metadata != row.metadata {
                        Self::write_model_row(&tx, &kept)?;
                    }
                }
                changed = changed || !before.records(id)?.same(&ModelRecords::read(&tx, id)?);
            }
            tx.execute("DELETE FROM home_changes", [])?;
        }
        if changed {
            tx.execute(
                "INSERT INTO volume_changes (change_id) VALUES (?1)",
                params![new_change()],
            )?;
        }
        let reached = |step: &str| match self.home_volumes.get() {
            Some(volumes) => volumes.reached(step),
            None => Ok(()),
        };
        reached("alone: before the commit")?;
        tx.commit()?;
        reached("alone: committed")
    }

    /// What this computer keeps for itself is not on a volume (ADR 0019 §2).
    /// Whatever an opened volume holds of it came from somewhere else.
    pub(crate) fn forget_what_is_not_a_volumes(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        for table in [
            "intent_declarations",
            // Of a deletion by a Pumas that has ended: this one has the
            // volume alone.
            "intent_deletion_claims",
            "model_package_facts_cache",
            "model_homes",
            "volume_sync",
        ] {
            conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
        Ok(())
    }

    /// A model gets another ID in `tx`; it stays at home where it is.
    pub(super) fn rename_home(tx: &Connection, old_id: &str, new_id: &str) -> Result<()> {
        if !Self::homes_schema_on(tx)? {
            return Ok(());
        }
        // Rows under the new ID were written before it had a home.
        tx.execute(
            "INSERT INTO home_changes
             SELECT ?2, volume_id FROM model_homes WHERE model_id = ?1
             UNION ALL SELECT ?1, volume_id FROM model_homes WHERE model_id = ?1",
            params![old_id, new_id],
        )?;
        tx.execute(
            "UPDATE model_homes SET model_id = ?2 WHERE model_id = ?1",
            params![old_id, new_id],
        )?;
        Ok(())
    }

    /// Copy the records of `id` to the volume whose folder is `library`, and
    /// read them back. The home stays where it is. Returns the fingerprint of
    /// what was copied, for [`Self::enter_home`].
    pub(crate) fn copy_records_to(
        &self,
        id: &str,
        volume_id: &str,
        library: &Path,
    ) -> Result<String> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let records = ModelRecords::read(&tx, id)?;
        if !records.present() {
            return Err(PumasError::ModelNotFound {
                model_id: id.to_string(),
            });
        }
        let mut home = VolumeIndex::open(library)?;
        let last = home.last_change()?.ok_or_else(no_changes)?;
        // The volume may hold a change this library has not read yet, such as
        // half of an interrupted one. It stays unread, so that reading the
        // volume still takes it.
        let read = match Self::last_seen_on(&tx, volume_id)? {
            Some(seen) if !home.knows_change(&seen)? => {
                return Err(home_refusal(
                    volume_id,
                    "it holds other records than the ones this library knows",
                ))
            }
            Some(seen) => seen == last,
            None => true,
        };
        let change = home.commit(&[(id.to_string(), records.clone())], &last)?;
        drop(home);
        if !VolumeIndex::open_to_read(library)?
            .records(id)?
            .same(&records)
        {
            return Err(PumasError::Other(
                "the records on the volume read back differently from what was written".into(),
            ));
        }
        if read {
            Self::see_change(&tx, volume_id, &change)?;
        }
        tx.commit()?;
        records.fingerprint()
    }

    /// Save the records of `id` as this index has them in a database of their
    /// own in the existing folder `library`, and read them back.
    pub(crate) fn save_records_to(&self, id: &str, library: &Path) -> Result<()> {
        VolumeIndex::create(library, || Ok(()))?;
        let records = self.records(id)?;
        let mut saved = VolumeIndex::open(library)?;
        let last = saved.last_change()?.ok_or_else(no_changes)?;
        saved.commit(&[(id.to_string(), records.clone())], &last)?;
        drop(saved);
        if !VolumeIndex::open_to_read(library)?
            .records(id)?
            .same(&records)
        {
            return Err(PumasError::Other(format!(
                "the saved records of {id} read back differently from what was written"
            )));
        }
        Ok(())
    }

    /// The folder of the model has become its home. Up to now the records
    /// here decided, so what changed since they were copied goes along. But
    /// the drive may have been elsewhere since, and what was changed about the
    /// model there stays: its records are not the `copied` ones then, whatever
    /// this library has seen of the volume. When both sides changed, `keep`
    /// gets the ones of this library first. `before_commit` is as in
    /// [`Self::take_home_records`].
    pub(crate) fn enter_home(
        &self,
        home: &ModelHome,
        library: &Path,
        copied: Option<&str>,
        keep: impl FnOnce(&serde_json::Value) -> Result<()>,
        before_commit: impl FnOnce(&ModelRecord, Option<String>) -> Result<()>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = &home.model_id;
        let mine = ModelRecords::read(&tx, id)?;
        let mut there = VolumeIndex::open(library)?;
        let last = there.last_change()?.ok_or_else(no_changes)?;
        let seen = Self::last_seen_on(&tx, &home.volume_id)?;
        let records = there.records(id)?;
        if !records.present() && !mine.present() {
            return Err(PumasError::ModelNotFound {
                model_id: id.clone(),
            });
        }
        let changed = |records: &ModelRecords| -> Result<bool> {
            Ok(copied != Some(records.fingerprint()?.as_str()))
        };
        if !records.present() || (mine.present() && !changed(&records)?) {
            let change = there.commit(&[(id.clone(), mine)], &last)?;
            // Others' changes stay unread.
            if seen.as_deref() == Some(&last) {
                Self::see_change(&tx, &home.volume_id, &change)?;
            }
        } else {
            if mine.present() && !mine.same(&records) && changed(&mine)? {
                keep(&mine.as_json()?)?;
            }
            if records.write(&tx, id, Some(&self.library_folder()))? {
                if let Some(row) = Self::projection_row(&tx, id)? {
                    let stored = self.stored_details_on(&tx, id)?;
                    before_commit(&row, stored)?;
                }
            }
        }
        Self::name_home(&tx, home)?;
        tx.execute("DELETE FROM home_changes", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Enter `home` again as it was before [`Self::leave_home`].
    pub(crate) fn return_home(&self, home: &ModelHome) -> Result<()> {
        Self::name_home(&*self.lock_conn()?, home)
    }

    fn name_home(conn: &Connection, home: &ModelHome) -> Result<()> {
        conn.execute(
            "INSERT INTO model_homes (model_id, volume_id, payload_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (model_id) DO UPDATE SET
               volume_id = excluded.volume_id, payload_id = excluded.payload_id
             WHERE volume_id IS NOT excluded.volume_id
                OR payload_id IS NOT excluded.payload_id",
            params![home.model_id, home.volume_id, home.payload_id],
        )?;
        Ok(())
    }

    /// Take the records of `homes`, all on `volume_id`, from there in place of
    /// the copies here, and remember that they are at home there. Records the
    /// volume does not hold are left alone. `before_commit` gets each row that
    /// is new or changed, with all the details stored for it; it must not use
    /// this index. Returns the models whose
    /// copy changed.
    pub(crate) fn take_home_records(
        &self,
        volume_id: &str,
        library: &Path,
        homes: &[ModelHome],
        mut before_commit: impl FnMut(&ModelRecord, Option<String>) -> Result<()>,
    ) -> Result<Vec<String>> {
        let own_library = self.library_folder();
        let mut conn = self.lock_conn()?;
        // Held while the volume is read: an edit would change both.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let there = VolumeIndex::open_to_read(library)?;
        let last = there.last_change()?.ok_or_else(no_changes)?;
        let mut changed = Vec::new();
        let mut events = Vec::new();
        for home in homes {
            let id = &home.model_id;
            let records = there.records(id)?;
            if !records.present() {
                continue;
            }
            let existed = Self::projection_row(&tx, id)?.is_some();
            if records.write(&tx, id, Some(&own_library))? {
                if let Some(row) = Self::projection_row(&tx, id)? {
                    let stored = self.stored_details_on(&tx, id)?;
                    before_commit(&row, stored)?;
                }
                changed.push(id.clone());
                events.push(Self::append_model_library_update_event_with_conn(
                    &tx,
                    id,
                    if existed {
                        ModelLibraryChangeKind::MetadataModified
                    } else {
                        ModelLibraryChangeKind::ModelAdded
                    },
                    ModelFactFamily::ModelRecord,
                    ModelLibraryRefreshScope::SummaryAndDetail,
                    None,
                    None,
                )?);
            }
            Self::name_home(&tx, home)?;
        }
        Self::see_change(&tx, volume_id, &last)?;
        // These came from the home, so they need not go there.
        tx.execute("DELETE FROM home_changes", [])?;
        tx.commit()?;
        for event in events {
            self.publish_model_library_update_event_with_conn(&conn, event)?;
        }
        Ok(changed)
    }

    /// A person chose the records here over the ones of `homes` on a volume
    /// that went another way: they replace them there.
    pub(crate) fn give_home_records(
        &self,
        volume_id: &str,
        library: &Path,
        homes: &[ModelHome],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut there = VolumeIndex::open(library)?;
        let last = there.last_change()?.ok_or_else(no_changes)?;
        let mut changes = Vec::new();
        for home in homes {
            let mine = ModelRecords::read(&tx, &home.model_id)?;
            if mine.present() {
                changes.push((home.model_id.clone(), mine));
            }
        }
        let change = there.commit(&changes, &last)?;
        Self::see_change(&tx, volume_id, &change)?;
        tx.commit()?;
        Ok(())
    }

    /// Files on the volume changed, which its records do not show. With a new
    /// change of its own, a copy of the volume from before does not pass for
    /// this one.
    pub(crate) fn note_volume_change(&self, volume_id: &str, library: &Path) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let there = VolumeIndex::open(library)?;
        let last = there.last_change()?.ok_or_else(no_changes)?;
        let known = Self::last_seen_on(&tx, volume_id)?.as_deref() == Some(&last);
        let change = new_change();
        there.conn.execute(
            "INSERT INTO volume_changes (change_id) VALUES (?1)",
            params![change],
        )?;
        if known {
            Self::see_change(&tx, volume_id, &change)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove the records of `id` from the volume, whose folder of it is gone.
    pub(crate) fn remove_home_records(
        &self,
        id: &str,
        volume_id: &str,
        library: &Path,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut there = VolumeIndex::open(library)?;
        let last = there.last_change()?.ok_or_else(no_changes)?;
        let known = Self::last_seen_on(&tx, volume_id)?.as_deref() == Some(&last);
        let change = there.commit(&[(id.to_string(), ModelRecords::default())], &last)?;
        if known {
            Self::see_change(&tx, volume_id, &change)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The main drive is the home of `id` again: the records here decide.
    pub(crate) fn leave_home(&self, id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        if Self::homes_schema_on(&conn)? {
            conn.execute("DELETE FROM model_homes WHERE model_id = ?1", params![id])?;
        }
        Ok(())
    }

    /// Forget what is known of a volume that is no longer used.
    pub(crate) fn forget_volume_changes(&self, volume_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        if Self::homes_schema_on(&conn)? {
            conn.execute(
                "DELETE FROM volume_sync WHERE volume_id = ?1",
                params![volume_id],
            )?;
        }
        Ok(())
    }

    /// The folder paths are relative to, in a volume's own database.
    pub(super) fn volume_library(&self) -> Option<PathBuf> {
        self.on_volume.then(|| self.library_folder())
    }

    fn library_folder(&self) -> PathBuf {
        self.db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// All details stored for the model `id`, whose paths may be those of
    /// another computer.
    fn stored_details_on(&self, conn: &Connection, id: &str) -> Result<Option<String>> {
        Self::effective_metadata_json_on(conn, id)?
            .map(|json| located_json(id, &json, &self.library_folder()))
            .transpose()
    }

    /// `json`, details stored for the model `id`, with the paths of this
    /// library, when they are the ones of a volume.
    pub(super) fn locate_json(
        &self,
        conn: &Connection,
        id: &str,
        json: Option<String>,
    ) -> Result<Option<String>> {
        let Some(json) = json else { return Ok(None) };
        let homed = || -> Result<bool> {
            Ok(Self::homes_schema_on(conn)?
                && conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM model_homes WHERE model_id = ?1)",
                    params![id],
                    |row| row.get(0),
                )?)
        };
        if self.on_volume || homed()? {
            return located_json(id, &json, &self.library_folder()).map(Some);
        }
        Ok(Some(json))
    }

    /// A volume's own database holds paths relative to its folder.
    pub(super) fn locate(&self, record: ModelRecord) -> ModelRecord {
        if self.on_volume {
            located(record, &self.library_folder())
        } else {
            record
        }
    }
}

fn home_row(row: &Row) -> rusqlite::Result<ModelHome> {
    Ok(ModelHome {
        model_id: row.get(0)?,
        volume_id: row.get(1)?,
        payload_id: row.get(2)?,
    })
}

fn no_changes() -> PumasError {
    PumasError::Other("the volume's database does not say what its last change was".into())
}

fn home_refusal(volume_id: &str, why: &str) -> PumasError {
    PumasError::Validation {
        field: "library_volumes".into(),
        message: format!(
            "This model cannot be changed now: its volume {volume_id} cannot record the change: \
             {why}"
        ),
    }
}

#[cfg(all(test, unix))]
impl ModelIndex {
    /// Change `record` in a volume's own database, as another library does.
    pub(crate) fn change_as_another_library(&self, record: &ModelRecord) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        Self::write_model_row(&tx, &portable(record.clone()))?;
        tx.execute(
            "INSERT INTO volume_changes (change_id) VALUES (?1)",
            params![new_change()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "homes_tests.rs"]
mod tests;
