//! Who may remove a model's row, and what becomes of a model without files.
//!
//! A `models` row is derived from the files on disk, but a person's records
//! hang on it: review edits and their history, dependency bindings, and link
//! exclusions. SQLite deletes most of them together with the row, so removing
//! a row is never part of re-deriving the index.
//!
//! - A scan, rebuild or cleanup that finds no files keeps the row and marks it
//!   ([`ModelRecord::files_missing`]). The mark goes when the files return.
//! - [`ModelIndex::delete`] removes only a row nobody recorded anything on.
//! - [`ModelIndex::delete_with_records`] is a person's own delete.
//! - A move carries the records to the new ID before the old row goes
//!   (`replace_model_id_preserving_references`).
//!
//! A trigger on every writing connection holds the rule for any other
//! statement. It is a TEMP trigger, so the library file keeps the schema that
//! released versions know.
use super::*;
use serde_json::Value;

/// What Pumas itself writes as the author of a dependency binding.
pub(crate) const AUTOMATIC_BINDING_ACTOR: &str = "model-runtime-autobind";

/// The validation error code of a model whose files are not in the library.
pub(crate) const MODEL_FILES_MISSING: &str = "model_files_missing";

/// The unfinished-download `match_source`; such a row stands for a download,
/// not for a model the library has.
const UNFINISHED_DOWNLOAD: &str = "download_partial";

const PERSON_RECORDS_REFUSAL: &str = "the model has a person's records (review edits, dependency \
                                      bindings or link exclusions); only deleting the model \
                                      removes them";

/// Files arrived for an indexed model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FilesArrived {
    /// The files that were missing, as far as anyone can tell.
    Returned,
    /// A download finished, or the hashes say these are other files.
    New,
}

impl FilesArrived {
    /// What a write of `record` over a stored row says about the files.
    pub(super) fn between(stored: &ModelRecord, record: &ModelRecord) -> Option<Self> {
        // An unfinished download is not the model yet.
        if record.files_missing() || is_unfinished_download(&record.metadata) {
            return None;
        }
        if is_unfinished_download(&stored.metadata) {
            return Some(Self::New);
        }
        if !stored.files_missing() {
            return None;
        }
        Some(match same_files(&stored.hashes, &record.hashes) {
            Some(false) => Self::New,
            _ => Self::Returned,
        })
    }
}

/// Whether two sets of hashes name the same files; `None` when they have no
/// kind of hash in common.
pub(crate) fn same_files(
    one: &HashMap<String, String>,
    other: &HashMap<String, String>,
) -> Option<bool> {
    let mut common = one
        .iter()
        // A download can store an empty hash for one it does not know.
        .filter(|(kind, hash)| !hash.is_empty() && other.get(*kind) != Some(&String::new()))
        .filter_map(|(kind, hash)| other.get(kind).map(|other| other == hash))
        .peekable();
    common.peek()?;
    Some(common.all(|same| same))
}

fn is_unfinished_download(metadata: &Value) -> bool {
    metadata.get("match_source").and_then(Value::as_str) == Some(UNFINISHED_DOWNLOAD)
}

impl ModelRecord {
    /// The model's files are not in the library. The row and its records are
    /// kept until the files return or a person deletes the model.
    pub fn files_missing(&self) -> bool {
        marked_missing(&self.metadata)
    }

    /// Why the model's files are missing, or `None` when they are not.
    pub fn files_missing_reason(&self) -> Option<&str> {
        missing_mark(&self.metadata)?.get("message")?.as_str()
    }
}

/// [`ModelRecord::files_missing`] for the metadata of a row.
pub(super) fn marked_missing(metadata: &Value) -> bool {
    missing_mark(metadata).is_some()
}

fn missing_mark(metadata: &Value) -> Option<&Value> {
    metadata
        .get("validation_errors")?
        .as_array()?
        .iter()
        .find(|error| error.get("code").and_then(Value::as_str) == Some(MODEL_FILES_MISSING))
}

/// SQL that is true when a person's records hang on the model `id` names.
/// `id` is a column or parameter of the enclosing statement, never a value.
fn person_records_sql(id: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM model_metadata_overlays WHERE model_id = {id})
          OR EXISTS (SELECT 1 FROM model_metadata_history
                     WHERE model_id = {id} AND action != 'baseline_created')
          OR EXISTS (SELECT 1 FROM model_dependency_bindings
                     WHERE model_id = {id}
                       AND attached_by IS NOT '{AUTOMATIC_BINDING_ACTOR}')
          OR EXISTS (SELECT 1 FROM dependency_binding_history
                     WHERE model_id = {id} AND actor != '{AUTOMATIC_BINDING_ACTOR}')
          OR EXISTS (SELECT 1 FROM model_link_exclusions WHERE model_id = {id}))"
    )
}

impl ModelIndex {
    /// Refuse, on this connection, to delete a row that holds a person's
    /// records, whatever statement asks for it.
    pub(super) fn guard_person_records(conn: &Connection) -> Result<()> {
        conn.execute_batch(&format!(
            "CREATE TEMP TABLE person_deletes (model_id TEXT PRIMARY KEY);
             CREATE TEMP TRIGGER keep_person_records
             BEFORE DELETE ON main.models
             WHEN NOT EXISTS (SELECT 1 FROM person_deletes WHERE model_id = OLD.id)
                  AND {}
             BEGIN
               SELECT RAISE(ABORT, 'a person''s records hang on this model');
             END;",
            person_records_sql("OLD.id")
        ))?;
        Ok(())
    }

    /// Whether the index names a model that has its files. A missing model does
    /// not keep another one from taking its identity.
    pub(crate) fn holds_model(&self, id: &str) -> Result<bool> {
        Ok(self.get(id)?.is_some_and(|record| !record.files_missing()))
    }

    /// Whether a person recorded anything about this model.
    pub fn holds_person_records(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        Self::holds_person_records_with_conn(&conn, id)
    }

    fn holds_person_records_with_conn(conn: &Connection, id: &str) -> Result<bool> {
        Ok(conn.query_row(
            &format!("SELECT {}", person_records_sql("?1")),
            params![id],
            |row| row.get(0),
        )?)
    }

    /// Remove the row of a model nobody recorded anything about.
    ///
    /// Refused, with the reason, while a person's records hang on the model;
    /// [`Self::delete_with_records`] is that person's own delete. The removal
    /// and its update-feed event commit together, so a cursor-following
    /// consumer can never miss a removal that took effect.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if Self::holds_person_records_with_conn(&tx, id)? {
            return Err(PumasError::Validation {
                field: "model_id".into(),
                message: format!("{id} was not removed from the index: {PERSON_RECORDS_REFUSAL}"),
            });
        }
        let event = Self::delete_row_in_tx(&tx, id)?;
        self.commit_records(tx)?;
        self.publish_events(&conn, event)?;
        Ok(event.is_some())
    }

    /// A person deletes the model: its row goes with every record of it.
    pub fn delete_with_records(&self, id: &str) -> Result<bool> {
        self.delete_leaving_volume(id, None)
    }

    /// As [`Self::delete_with_records`], for a model whose home may be on
    /// `volume_id`, which a person forgets: the records there stay as they are.
    pub(crate) fn delete_with_forgotten_home(&self, id: &str, volume_id: &str) -> Result<bool> {
        self.delete_leaving_volume(id, Some(volume_id))
    }

    fn delete_leaving_volume(&self, id: &str, forgotten: Option<&str>) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(volume_id) = forgotten {
            if Self::homes_schema_on(&tx)? {
                tx.execute(
                    "DELETE FROM model_homes WHERE model_id = ?1 AND volume_id = ?2",
                    params![id, volume_id],
                )?;
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO person_deletes (model_id) VALUES (?1)",
            params![id],
        )?;
        let event = Self::delete_row_in_tx(&tx, id)?;
        tx.execute(
            "DELETE FROM model_link_exclusions WHERE model_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM person_deletes", [])?;
        self.commit_records(tx)?;
        self.publish_events(&conn, event)?;
        Ok(event.is_some())
    }

    /// Settle a model whose files a scan did not find.
    ///
    /// The row stays, marked as missing with `reason`. Only a row that stood
    /// for a download that never finished, and that nobody recorded anything
    /// on, is removed. Nothing changes when the row is no longer `expected`: a
    /// newer writer knows more. A copied import keeps its own diagnosis and is
    /// never settled here. Returns whether anything was written.
    pub(crate) fn settle_model_without_files(
        &self,
        expected: &ModelRecord,
        reason: &str,
    ) -> Result<bool> {
        if publication_projection::has_publication(expected) {
            return Ok(false);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = Self::projection_row(&tx, &expected.id)?.map(|row| self.locate(row));
        if serde_json::to_value(&current)? != serde_json::to_value(Some(expected))? {
            return Ok(false);
        }
        let unfinished = is_unfinished_download(&expected.metadata);
        let event = if unfinished && !Self::holds_person_records_with_conn(&tx, &expected.id)? {
            Self::delete_row_in_tx(&tx, &expected.id)?
        } else if expected.files_missing() || !expected.metadata.is_object() {
            None
        } else {
            // The baseline is the model's own metadata, never the mark.
            Self::ensure_metadata_baseline_in_tx(
                &tx,
                &expected.id,
                "pumas-library",
                &expected.updated_at,
            )?;
            tx.execute(
                "DELETE FROM model_package_facts_cache WHERE model_id = ?1",
                params![expected.id],
            )?;
            let mut marked = expected.clone();
            marked.metadata["validation_state"] = serde_json::json!("invalid");
            marked.metadata["validation_errors"] = serde_json::json!([{
                "code": MODEL_FILES_MISSING, "message": reason, "path": expected.path,
            }]);
            self.upsert_with_conn(&tx, &marked)?.1
        };
        self.commit_records(tx)?;
        self.publish_events(&conn, event)?;
        Ok(event.is_some())
    }

    /// Take the baseline of a model anew when files arrived for it.
    ///
    /// Nobody edited it, or the files are new: its metadata is the baseline.
    /// A person's edits stay as they are, and the history keeps the baseline
    /// they were made on. They are not written into the new metadata here: an
    /// edit also holds the values its other fields had at that time.
    pub(super) fn renew_baseline(
        tx: &Connection,
        record: &ModelRecord,
        arrival: FilesArrived,
    ) -> Result<()> {
        let id = &record.id;
        let (edited, edits_apply): (bool, bool) = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM model_metadata_history
                            WHERE model_id = ?1 AND action != 'baseline_created'),
                    EXISTS (SELECT 1 FROM model_metadata_overlays
                            WHERE model_id = ?1 AND status = 'active')",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if edits_apply && arrival == FilesArrived::Returned {
            return Ok(());
        }
        let stored: Option<String> = tx
            .query_row(
                "SELECT baseline_json FROM model_metadata_baselines WHERE model_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        // Without one, the first edit takes it from the metadata of that time.
        let Some(stored) = stored else {
            return Ok(());
        };
        let old: Value = serde_json::from_str(&stored)?;
        let original = &record.metadata;
        let now = chrono::Utc::now().to_rfc3339();
        if *original != old {
            // A baseline is never rewritten; this one is replaced as a whole.
            tx.execute(
                "DELETE FROM model_metadata_baselines WHERE model_id = ?1",
                params![id],
            )?;
            let original = serde_json::to_string(original)?;
            tx.execute(
                "INSERT INTO model_metadata_baselines
                   (model_id, schema_version, baseline_json, created_at, created_by)
                 VALUES (?1, COALESCE(CAST(json_extract(?2, '$.schema_version') AS INTEGER), 1),
                         ?2, ?3, 'pumas-library')",
                params![id, original, now],
            )?;
            if edited {
                tx.execute(
                    "INSERT INTO model_metadata_history (
                       model_id, actor, action, field_path, old_value_json, new_value_json,
                       reason, created_at
                     ) VALUES (?1, 'pumas-library', 'field_updated', 'baseline', ?2, ?3,
                               'new-files', ?4)",
                    params![id, stored, original, now],
                )?;
            }
        }
        Ok(())
    }

    fn delete_row_in_tx(tx: &Connection, id: &str) -> Result<Option<i64>> {
        if tx.execute("DELETE FROM models WHERE id = ?1", params![id])? == 0 {
            return Ok(None);
        }
        debug!("Deleted model: {}", id);
        Self::append_model_library_update_event_with_conn(
            tx,
            id,
            ModelLibraryChangeKind::ModelRemoved,
            ModelFactFamily::ModelRecord,
            ModelLibraryRefreshScope::SummaryAndDetail,
            None,
            None,
        )
        .map(Some)
    }

    /// Empty the index of everything the files on disk can restore.
    ///
    /// A model with a person's records stays, with them. The removals and
    /// their update-feed events commit as one transaction.
    pub fn clear(&self) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let removable = {
            let mut statement = tx.prepare(&format!(
                "SELECT id FROM models WHERE NOT {}{} ORDER BY id ASC",
                person_records_sql("models.id"),
                // The files of these are elsewhere, and so are their records.
                if Self::homes_schema_on(&tx)? {
                    " AND id NOT IN (SELECT model_id FROM model_homes)"
                } else {
                    ""
                }
            ))?;
            let ids = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids
        };
        let mut events = Vec::with_capacity(removable.len());
        for id in removable {
            events.extend(Self::delete_row_in_tx(&tx, &id)?);
        }
        self.commit_records(tx)?;
        self.publish_events(&conn, events)?;
        debug!("Cleared model index");
        Ok(())
    }

    fn publish_events(
        &self,
        conn: &Connection,
        events: impl IntoIterator<Item = i64>,
    ) -> Result<()> {
        for event in events {
            self.publish_model_library_update_event_with_conn(conn, event)?;
        }
        Ok(())
    }

    pub(super) fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".into(),
            source: None,
        })
    }
}
