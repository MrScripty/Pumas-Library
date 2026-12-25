use super::model_library_updates::model_library_update_cursor;
use super::{
    content_change, ModelIndex, ModelPackageFactsCacheRecord, ModelPackageFactsCacheRowState,
    ModelPackageFactsCacheScope,
};
use crate::models::{ModelFactFamily, ModelLibraryChangeKind, ModelLibraryRefreshScope};
use crate::models::{
    ModelPackageFactsSummarySnapshot, ModelPackageFactsSummarySnapshotItem,
    ModelPackageFactsSummaryStatus, ResolvedModelPackageFacts, ResolvedModelPackageFactsSummary,
    PACKAGE_FACTS_CONTRACT_VERSION,
};
use crate::{PumasError, Result};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension};
use serde::de::DeserializeOwned;

impl ModelPackageFactsCacheScope {
    fn from_db(column_index: usize, value: &str) -> rusqlite::Result<Self> {
        match value {
            "summary" => Ok(Self::Summary),
            "detail" => Ok(Self::Detail),
            other => Err(rusqlite::Error::FromSqlConversionFailure(
                column_index,
                Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid model package facts cache scope: {other}"),
                )),
            )),
        }
    }
}

impl ModelIndex {
    pub(super) fn ensure_package_facts_cache_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS model_package_facts_cache (
              model_id TEXT NOT NULL,
              selected_artifact_id TEXT NOT NULL DEFAULT '',
              cache_scope TEXT NOT NULL CHECK (cache_scope IN ('summary', 'detail')),
              package_facts_contract_version INTEGER NOT NULL,
              producer_revision TEXT,
              source_fingerprint TEXT NOT NULL,
              facts_json TEXT NOT NULL CHECK (json_valid(facts_json)),
              cached_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
              PRIMARY KEY (model_id, selected_artifact_id, cache_scope),
              FOREIGN KEY (model_id) REFERENCES models(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_model_package_facts_cache_model
              ON model_package_facts_cache(model_id, cache_scope, selected_artifact_id);
            ",
        )?;

        Ok(())
    }

    pub fn upsert_model_package_facts_cache(
        &self,
        record: &ModelPackageFactsCacheRecord,
    ) -> Result<bool> {
        let mut conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;
        let tx = conn.transaction()?;

        let unchanged = Self::package_facts_row(
            &tx,
            &record.model_id,
            &record.selected_artifact_id,
            record.cache_scope,
        )?
        .is_some_and(|stored| content_change::same_facts(&stored, record));
        if unchanged {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO model_package_facts_cache (
                model_id,
                selected_artifact_id,
                cache_scope,
                package_facts_contract_version,
                producer_revision,
                source_fingerprint,
                facts_json,
                cached_at,
                updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(model_id, selected_artifact_id, cache_scope) DO UPDATE SET
                package_facts_contract_version = excluded.package_facts_contract_version,
                producer_revision = excluded.producer_revision,
                source_fingerprint = excluded.source_fingerprint,
                facts_json = excluded.facts_json,
                updated_at = excluded.updated_at",
            params![
                record.model_id,
                record.selected_artifact_id,
                record.cache_scope.as_str(),
                record.package_facts_contract_version,
                record.producer_revision,
                record.source_fingerprint,
                record.facts_json,
                record.cached_at,
                record.updated_at,
            ],
        )?;
        let refresh_scope = match record.cache_scope {
            ModelPackageFactsCacheScope::Summary => ModelLibraryRefreshScope::Summary,
            ModelPackageFactsCacheScope::Detail => ModelLibraryRefreshScope::SummaryAndDetail,
        };
        let event_id = Self::append_model_library_update_event_with_conn(
            &tx,
            &record.model_id,
            ModelLibraryChangeKind::PackageFactsModified,
            ModelFactFamily::PackageFacts,
            refresh_scope,
            Some(record.selected_artifact_id.clone()).filter(|id| !id.is_empty()),
            record.producer_revision.clone(),
        )?;
        tx.commit()?;
        self.publish_model_library_update_event_with_conn(&conn, event_id)?;
        Ok(true)
    }

    pub fn get_model_package_facts_cache(
        &self,
        model_id: &str,
        selected_artifact_id: Option<&str>,
        cache_scope: ModelPackageFactsCacheScope,
    ) -> Result<Option<ModelPackageFactsCacheRecord>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;
        Self::package_facts_row(
            &conn,
            model_id,
            selected_artifact_id.unwrap_or_default(),
            cache_scope,
        )
    }

    fn package_facts_row(
        conn: &rusqlite::Connection,
        model_id: &str,
        selected_artifact_id: &str,
        cache_scope: ModelPackageFactsCacheScope,
    ) -> Result<Option<ModelPackageFactsCacheRecord>> {
        let result = conn
            .query_row(
                "SELECT
                    model_id,
                    selected_artifact_id,
                    cache_scope,
                    package_facts_contract_version,
                    producer_revision,
                    source_fingerprint,
                    facts_json,
                    cached_at,
                    updated_at
                 FROM model_package_facts_cache
                 WHERE model_id = ?1
                   AND selected_artifact_id = ?2
                   AND cache_scope = ?3",
                params![model_id, selected_artifact_id, cache_scope.as_str()],
                |row| {
                    let cache_scope_value: String = row.get(2)?;
                    let cache_scope = ModelPackageFactsCacheScope::from_db(2, &cache_scope_value)?;
                    Ok(ModelPackageFactsCacheRecord {
                        model_id: row.get(0)?,
                        selected_artifact_id: row.get(1)?,
                        cache_scope,
                        package_facts_contract_version: row.get(3)?,
                        producer_revision: row.get(4)?,
                        source_fingerprint: row.get(5)?,
                        facts_json: row.get(6)?,
                        cached_at: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                },
            )
            .optional()?;

        Ok(result)
    }

    pub fn list_model_package_facts_cache(
        &self,
        model_id: &str,
        cache_scope: ModelPackageFactsCacheScope,
    ) -> Result<Vec<ModelPackageFactsCacheRecord>> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let mut stmt = conn.prepare(
            "SELECT
                model_id,
                selected_artifact_id,
                cache_scope,
                package_facts_contract_version,
                producer_revision,
                source_fingerprint,
                facts_json,
                cached_at,
                updated_at
             FROM model_package_facts_cache
             WHERE model_id = ?1
               AND cache_scope = ?2
             ORDER BY selected_artifact_id ASC",
        )?;
        let records = stmt
            .query_map(params![model_id, cache_scope.as_str()], |row| {
                let cache_scope_value: String = row.get(2)?;
                let cache_scope = ModelPackageFactsCacheScope::from_db(2, &cache_scope_value)?;
                Ok(ModelPackageFactsCacheRecord {
                    model_id: row.get(0)?,
                    selected_artifact_id: row.get(1)?,
                    cache_scope,
                    package_facts_contract_version: row.get(3)?,
                    producer_revision: row.get(4)?,
                    source_fingerprint: row.get(5)?,
                    facts_json: row.get(6)?,
                    cached_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(records)
    }

    /// Remove every cached package-facts row for a model.
    ///
    /// A removal that deletes rows records one package-facts update event in
    /// the same transaction, so feed consumers refresh the invalidated facts.
    pub fn delete_model_package_facts_cache(&self, model_id: &str) -> Result<usize> {
        self.delete_model_package_facts_cache_rows(
            model_id,
            "DELETE FROM model_package_facts_cache WHERE model_id = ?1",
        )
    }

    pub fn delete_model_package_facts_cache_without_selected_artifact(
        &self,
        model_id: &str,
    ) -> Result<usize> {
        self.delete_model_package_facts_cache_rows(
            model_id,
            "DELETE FROM model_package_facts_cache
             WHERE model_id = ?1 AND selected_artifact_id = ''",
        )
    }

    fn delete_model_package_facts_cache_rows(&self, model_id: &str, sql: &str) -> Result<usize> {
        let mut conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;
        let tx = conn.transaction()?;

        let deleted = tx.execute(sql, params![model_id])?;
        let event_id = if deleted > 0 {
            Some(Self::append_model_library_update_event_with_conn(
                &tx,
                model_id,
                ModelLibraryChangeKind::PackageFactsModified,
                ModelFactFamily::PackageFacts,
                ModelLibraryRefreshScope::SummaryAndDetail,
                None,
                None,
            )?)
        } else {
            None
        };
        tx.commit()?;
        if let Some(event_id) = event_id {
            self.publish_model_library_update_event_with_conn(&conn, event_id)?;
        }

        Ok(deleted)
    }

    pub fn count_model_package_facts_cache_rows(&self, model_id: &str) -> Result<usize> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM model_package_facts_cache WHERE model_id = ?1",
            params![model_id],
            |row| row.get(0),
        )?;

        Ok(count as usize)
    }

    pub fn count_model_package_facts_cache_rows_without_selected_artifact(
        &self,
        model_id: &str,
    ) -> Result<usize> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;

        let count: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM model_package_facts_cache
             WHERE model_id = ?1 AND selected_artifact_id = ''",
            params![model_id],
            |row| row.get(0),
        )?;

        Ok(count as usize)
    }

    pub fn list_model_package_facts_summary_snapshot(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<ModelPackageFactsSummarySnapshot> {
        self.list_summary_snapshot_with_publication(limit, offset)
            .map(|(snapshot, _)| snapshot)
    }

    pub(crate) fn list_summary_snapshot_with_publication(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(ModelPackageFactsSummarySnapshot, Vec<serde_json::Value>)> {
        let conn = self.conn.lock().map_err(|_| PumasError::Database {
            message: "Failed to acquire connection lock".to_string(),
            source: None,
        })?;
        let limit = if limit == 0 { 500 } else { limit.min(1000) };

        let mut stmt = conn.prepare(
            "SELECT
                models.id,
                model_package_facts_cache.selected_artifact_id,
                model_package_facts_cache.package_facts_contract_version,
                model_package_facts_cache.facts_json,
                models.metadata_json
             FROM models
             LEFT JOIN model_package_facts_cache
               ON model_package_facts_cache.model_id = models.id
              AND model_package_facts_cache.selected_artifact_id = ''
              AND model_package_facts_cache.cache_scope = 'summary'
             ORDER BY models.id ASC
             LIMIT ?1 OFFSET ?2",
        )?;
        let items = stmt
            .query_map(params![limit as i64, offset as i64], |row| {
                let model_id: String = row.get(0)?;
                let selected_artifact_id: Option<String> = row.get(1)?;
                let package_facts_contract_version: Option<i64> = row.get(2)?;
                let facts_json: Option<String> = row.get(3)?;
                let (mut status, mut summary) = classify_package_facts_summary_cache_row(
                    None,
                    selected_artifact_id.as_deref(),
                    package_facts_contract_version,
                    facts_json.as_deref(),
                );
                let metadata_json: String = row.get(4)?;
                if !crate::models::copied_import_ready_value(
                    &serde_json::from_str(&metadata_json).unwrap_or_default(),
                ) {
                    status = ModelPackageFactsSummaryStatus::Invalid;
                    summary = None;
                }
                Ok((
                    ModelPackageFactsSummarySnapshotItem {
                        model_id,
                        status,
                        summary,
                    },
                    serde_json::from_str(&metadata_json).unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (items, publication): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        let cursor = model_library_update_cursor(
            Self::current_model_library_update_event_id_with_conn(&conn)?,
        );

        Ok((
            ModelPackageFactsSummarySnapshot { cursor, items },
            publication,
        ))
    }
}

pub(super) fn classify_package_facts_summary_cache_row(
    expected_selected_artifact_id: Option<&str>,
    row_selected_artifact_id: Option<&str>,
    row_package_facts_contract_version: Option<i64>,
    facts_json: Option<&str>,
) -> (
    ModelPackageFactsSummaryStatus,
    Option<ResolvedModelPackageFactsSummary>,
) {
    let (state, summary) = classify_package_facts_cache_json::<ResolvedModelPackageFactsSummary>(
        expected_selected_artifact_id,
        row_selected_artifact_id,
        row_package_facts_contract_version,
        None,
        None,
        facts_json,
    );
    match (state, summary) {
        (ModelPackageFactsCacheRowState::Fresh, Some(summary))
            if expected_selected_artifact_id.is_some()
                && normalized_selected_artifact_id(
                    summary.model_ref.selected_artifact_id.as_deref(),
                ) != normalized_selected_artifact_id(expected_selected_artifact_id) =>
        {
            (ModelPackageFactsSummaryStatus::WrongSelectedArtifact, None)
        }
        (ModelPackageFactsCacheRowState::Fresh, summary) => {
            (ModelPackageFactsSummaryStatus::Cached, summary)
        }
        (ModelPackageFactsCacheRowState::Missing, _) => {
            (ModelPackageFactsSummaryStatus::Missing, None)
        }
        (ModelPackageFactsCacheRowState::StaleContract, _) => {
            (ModelPackageFactsSummaryStatus::StaleContract, None)
        }
        (ModelPackageFactsCacheRowState::StaleFingerprint, _) => {
            (ModelPackageFactsSummaryStatus::StaleFingerprint, None)
        }
        (ModelPackageFactsCacheRowState::InvalidJson, _) => {
            (ModelPackageFactsSummaryStatus::Invalid, None)
        }
        (ModelPackageFactsCacheRowState::WrongSelectedArtifact, _) => {
            (ModelPackageFactsSummaryStatus::WrongSelectedArtifact, None)
        }
    }
}

pub(crate) fn classify_package_facts_cache_record<T>(
    expected_selected_artifact_id: Option<&str>,
    expected_source_fingerprint: Option<&str>,
    record: Option<&ModelPackageFactsCacheRecord>,
) -> (ModelPackageFactsCacheRowState, Option<T>)
where
    T: DeserializeOwned + PackageFactsPayloadContract,
{
    let Some(record) = record else {
        return (ModelPackageFactsCacheRowState::Missing, None);
    };

    classify_package_facts_cache_json(
        expected_selected_artifact_id,
        Some(record.selected_artifact_id.as_str()),
        Some(record.package_facts_contract_version),
        expected_source_fingerprint,
        Some(record.source_fingerprint.as_str()),
        Some(record.facts_json.as_str()),
    )
}

fn classify_package_facts_cache_json<T>(
    expected_selected_artifact_id: Option<&str>,
    row_selected_artifact_id: Option<&str>,
    row_package_facts_contract_version: Option<i64>,
    expected_source_fingerprint: Option<&str>,
    row_source_fingerprint: Option<&str>,
    facts_json: Option<&str>,
) -> (ModelPackageFactsCacheRowState, Option<T>)
where
    T: DeserializeOwned + PackageFactsPayloadContract,
{
    let Some(facts_json) = facts_json else {
        return (ModelPackageFactsCacheRowState::Missing, None);
    };
    let expected_selected_artifact_id =
        normalized_selected_artifact_id(expected_selected_artifact_id);
    let row_selected_artifact_id = normalized_selected_artifact_id(row_selected_artifact_id);
    if row_selected_artifact_id != expected_selected_artifact_id {
        return (ModelPackageFactsCacheRowState::WrongSelectedArtifact, None);
    }
    if row_package_facts_contract_version != Some(i64::from(PACKAGE_FACTS_CONTRACT_VERSION)) {
        return (ModelPackageFactsCacheRowState::StaleContract, None);
    }
    if let Some(expected_source_fingerprint) = expected_source_fingerprint {
        if row_source_fingerprint != Some(expected_source_fingerprint) {
            return (ModelPackageFactsCacheRowState::StaleFingerprint, None);
        }
    }

    match serde_json::from_str::<T>(facts_json) {
        Ok(parsed) if parsed.package_facts_contract_version() != PACKAGE_FACTS_CONTRACT_VERSION => {
            (ModelPackageFactsCacheRowState::StaleContract, None)
        }
        Ok(parsed) => (ModelPackageFactsCacheRowState::Fresh, Some(parsed)),
        Err(_) => (ModelPackageFactsCacheRowState::InvalidJson, None),
    }
}

pub(crate) trait PackageFactsPayloadContract {
    fn package_facts_contract_version(&self) -> u32;
}

impl PackageFactsPayloadContract for ResolvedModelPackageFacts {
    fn package_facts_contract_version(&self) -> u32 {
        self.package_facts_contract_version
    }
}

impl PackageFactsPayloadContract for ResolvedModelPackageFactsSummary {
    fn package_facts_contract_version(&self) -> u32 {
        self.package_facts_contract_version
    }
}

fn normalized_selected_artifact_id(value: Option<&str>) -> Option<&str> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}
