//! Generated artifacts (ADR 0010): videos and meshes that generation
//! adapters produce, kept under `<launcher-data>/generated-artifacts/<id>/`.
//!
//! A runtime writes its output into a staging directory that Pumas names
//! (`.staging/<id>/`). Pumas checks the file (one regular file, a name and
//! container signature that match its declared media type, nonzero size),
//! records its digest and facts in `manifest.json`, and publishes the whole
//! directory by one rename. A published artifact is complete; staging
//! directories are never visible as artifacts and are removed at startup.
//!
//! Artifacts are kept until a caller deletes them or [`retention`] evicts
//! them: after each publish and once at startup, artifacts older than the age
//! limit go first, then the oldest until the total fits the size limit. A
//! removal first renames the artifact directory into `.removing/`, so an
//! artifact is either whole or gone.
pub mod retention;

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use retention::{ArtifactLease, Eviction, RetentionPass, RetentionPolicy, RetentionSettings};
use retention::{EvictionReason, StoreShared};

use pumas_library::runtime_profiles::{
    generated_artifacts_dir, new_generated_artifact_id,
    GENERATED_ARTIFACTS_STAGING_DIR_NAME as STAGING_DIR_NAME,
};
const MANIFEST: &str = "manifest.json";
/// Where removed artifact directories wait for deletion; emptied at startup.
const REMOVING_DIR_NAME: &str = ".removing";

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// A published artifact as recorded in its manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    pub id: String,
    pub media_type: String,
    pub bytes: u64,
    /// Lowercase hexadecimal SHA-256 of the bytes.
    pub sha256: String,
    /// The file name inside the artifact directory.
    pub file: String,
    /// Seconds since the Unix epoch when Pumas published it.
    pub created_unix: u64,
    /// What produced it (capability, model, generation facts).
    pub facts: serde_json::Value,
}

/// Why a staged output was not published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishError {
    /// The staged output is missing, extra, or does not match its media type.
    Invalid(String),
    /// The store could not read or write.
    Io(String),
}

/// Whether a file's first bytes carry a media type's signature.
type Signature = fn(&[u8]) -> bool;

/// The media types an artifact may have, with their file name and signature.
fn expected(media_type: &str) -> Option<(&'static str, Signature)> {
    Some(match media_type {
        "video/mp4" => ("video.mp4", |head| {
            head.get(4..8) == Some(b"ftyp".as_slice())
        }),
        "video/webm" => ("video.webm", |head| {
            head.get(..4) == Some([0x1a, 0x45, 0xdf, 0xa3].as_slice())
        }),
        // glTF 2.0 binary: magic "glTF", little-endian version 2.
        "model/gltf-binary" => ("mesh.glb", |head| {
            head.get(..4) == Some(b"glTF".as_slice()) && head.get(4..8) == Some(&[2, 0, 0, 0])
        }),
        _ => return None,
    })
}

/// An artifact ID: 32 lowercase hexadecimal characters.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A handle on the store at one root. Handles on the same root share their
/// leases and removal lock.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
    settings: RetentionSettings,
    shared: Arc<StoreShared>,
}

impl ArtifactStore {
    /// A store whose retention limits come from the environment settings.
    pub fn new(root: PathBuf) -> Self {
        Self::with_settings(root, RetentionSettings::from_env())
    }
    pub fn with_settings(root: PathBuf, settings: RetentionSettings) -> Self {
        let shared = StoreShared::for_root(&root);
        Self {
            root,
            settings,
            shared,
        }
    }
    pub fn for_launcher_data(launcher_data: &Path) -> Self {
        Self::new(generated_artifacts_dir(launcher_data))
    }
    /// Where runtimes may write: the parent of every staging directory.
    pub fn staging_root(&self) -> PathBuf {
        self.root.join(STAGING_DIR_NAME)
    }
    /// Reserve a new, empty staging directory for one output.
    pub async fn stage(&self) -> std::io::Result<(String, PathBuf)> {
        let id = new_generated_artifact_id();
        let directory = self.staging_root().join(&id);
        tokio::fs::create_dir_all(&directory).await?;
        Ok((id, directory))
    }
    /// Remove a staging directory that will not be published.
    pub async fn discard(&self, id: &str) {
        if valid_id(id) {
            let _ = tokio::fs::remove_dir_all(self.staging_root().join(id)).await;
        }
    }
    /// Remove every unpublished staging directory. Called at startup, when no
    /// runtime this process launched can still be writing.
    pub async fn remove_unpublished(&self) {
        let _ = tokio::fs::remove_dir_all(self.staging_root()).await;
    }
    /// Startup: remove unpublished outputs and interrupted removals, report
    /// the retention limits, and run one eviction pass.
    pub async fn prepare_at_startup(&self) {
        self.remove_unpublished().await;
        let _ = tokio::fs::remove_dir_all(self.root.join(REMOVING_DIR_NAME)).await;
        RetentionPolicy::for_store(&self.settings, &self.root)
            .await
            .log();
        if let Err(error) = self.evict().await {
            tracing::warn!(%error, "generated-artifact eviction at startup failed");
        }
    }
    /// Check a staged output and publish it, then run an eviction pass that
    /// keeps the new artifact. An eviction failure is logged; it does not
    /// undo the publication.
    pub async fn publish(
        &self,
        id: &str,
        file: &str,
        media_type: &str,
        facts: serde_json::Value,
    ) -> Result<ArtifactRecord, PublishError> {
        self.publish_at(id, file, media_type, facts, now_unix())
            .await
    }
    /// [`Self::publish`] at a given time (seconds since the Unix epoch).
    pub(crate) async fn publish_at(
        &self,
        id: &str,
        file: &str,
        media_type: &str,
        facts: serde_json::Value,
        now: u64,
    ) -> Result<ArtifactRecord, PublishError> {
        let store = self.clone();
        let (id, file, media_type) = (id.to_owned(), file.to_owned(), media_type.to_owned());
        let record = tokio::task::spawn_blocking(move || {
            store.publish_blocking(&id, &file, &media_type, facts, now)
        })
        .await
        .map_err(|_| PublishError::Io("artifact publication was interrupted".into()))??;
        // The new artifact must reach its caller: the pass it triggers keeps it.
        let _published = self.shared.lease(&record.id);
        if let Err(error) = self.evict_at(now).await {
            tracing::warn!(%error, "generated-artifact eviction after publish failed");
        }
        Ok(record)
    }
    fn publish_blocking(
        &self,
        id: &str,
        file: &str,
        media_type: &str,
        facts: serde_json::Value,
        now: u64,
    ) -> Result<ArtifactRecord, PublishError> {
        let invalid = |message: String| PublishError::Invalid(message);
        let io = |error: std::io::Error| PublishError::Io(error.to_string());
        if !valid_id(id) {
            return Err(invalid(format!("artifact id {id:?} is not valid")));
        }
        let (name, signature) = expected(media_type)
            .ok_or_else(|| invalid(format!("media type {media_type:?} is not an artifact type")))?;
        if file != name {
            return Err(invalid(format!(
                "a {media_type} artifact must be named {name}, not {file:?}"
            )));
        }
        let staging = self.staging_root().join(id);
        let mut entries = std::fs::read_dir(&staging)
            .map_err(io)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        entries.sort();
        if entries != [std::ffi::OsString::from(name)] {
            return Err(invalid(format!(
                "the staged output must be exactly {name}; found {entries:?}"
            )));
        }
        let path = staging.join(name);
        // A symlink or other non-file could point outside the store.
        let metadata = std::fs::symlink_metadata(&path).map_err(io)?;
        if !metadata.file_type().is_file() || metadata.len() == 0 {
            return Err(invalid(format!("{name} is not a nonempty regular file")));
        }
        let mut head = [0u8; 16];
        let read = std::fs::File::open(&path)
            .and_then(|mut file| file.read(&mut head))
            .map_err(io)?;
        let head = &head[..read];
        // The runtime has finished writing; nothing else writes in staging.
        let digest = pumas_library::model_library::compute_dual_hash(&path)
            .map_err(|error| PublishError::Io(error.to_string()))?;
        let bytes = std::fs::symlink_metadata(&path).map_err(io)?.len();
        if bytes != metadata.len() {
            return Err(invalid(format!("{name} changed while it was read")));
        }
        if !signature(head) {
            return Err(invalid(format!(
                "{name} does not start with the {media_type} signature"
            )));
        }
        let record = ArtifactRecord {
            id: id.to_owned(),
            media_type: media_type.to_owned(),
            bytes,
            sha256: digest.sha256,
            file: name.to_owned(),
            created_unix: now,
            facts,
        };
        let manifest =
            serde_json::to_vec_pretty(&record).map_err(|e| PublishError::Io(e.to_string()))?;
        std::fs::write(staging.join(MANIFEST), manifest).map_err(io)?;
        std::fs::create_dir_all(&self.root).map_err(io)?;
        // One rename makes the complete artifact visible.
        std::fs::rename(&staging, self.root.join(id)).map_err(io)?;
        Ok(record)
    }
    /// The published artifact and the path of its bytes.
    pub async fn open(&self, id: &str) -> std::io::Result<Option<(ArtifactRecord, PathBuf)>> {
        if !valid_id(id) {
            return Ok(None);
        }
        let directory = self.root.join(id);
        let manifest = match tokio::fs::read(directory.join(MANIFEST)).await {
            Ok(manifest) => manifest,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let record: ArtifactRecord = serde_json::from_slice(&manifest)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        if record.id != id
            || expected(&record.media_type).map(|(name, _)| name) != Some(record.file.as_str())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "artifact manifest does not match its directory",
            ));
        }
        let path = directory.join(&record.file);
        Ok(Some((record, path)))
    }
    /// The published artifact, its path, and a lease that keeps eviction
    /// from removing it until dropped. `None` when there is none or it is
    /// being evicted.
    pub async fn open_for_reading(
        &self,
        id: &str,
    ) -> std::io::Result<Option<(ArtifactRecord, PathBuf, ArtifactLease)>> {
        if !valid_id(id) {
            return Ok(None);
        }
        let Some(lease) = self.shared.lease(id) else {
            return Ok(None);
        };
        Ok(self
            .open(id)
            .await?
            .map(|(record, path)| (record, path, lease)))
    }
    /// Every published artifact, newest first. An unreadable manifest is
    /// skipped and reported in the log, not deleted.
    pub async fn list(&self) -> std::io::Result<Vec<ArtifactRecord>> {
        let mut entries = match tokio::fs::read_dir(&self.root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| valid_id(id)) else {
                continue;
            };
            match self.open(id).await {
                Ok(Some((record, _))) => records.push(record),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, id, "generated artifact manifest is unreadable")
                }
            }
        }
        records.sort_by(|a, b| b.created_unix.cmp(&a.created_unix).then(a.id.cmp(&b.id)));
        Ok(records)
    }
    /// Delete a published artifact. `false` when there is none, including
    /// one an eviction already removed.
    pub async fn delete(&self, id: &str) -> std::io::Result<bool> {
        if !valid_id(id) {
            return Ok(false);
        }
        let _exclusive = self.shared.removal.lock().await;
        self.remove_published(id).await
    }
    /// Rename the artifact out of view, then delete it. The caller holds the
    /// removal lock. A leftover in `.removing/` is deleted at startup.
    async fn remove_published(&self, id: &str) -> std::io::Result<bool> {
        let directory = self.root.join(id);
        if !tokio::fs::try_exists(&directory).await? {
            return Ok(false);
        }
        let removing = self.root.join(REMOVING_DIR_NAME);
        tokio::fs::create_dir_all(&removing).await?;
        match tokio::fs::rename(&directory, removing.join(id)).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
        if let Err(error) = tokio::fs::remove_dir_all(removing.join(id)).await {
            tracing::warn!(%error, id, "removed generated artifact was not deleted; retried at startup");
        }
        Ok(true)
    }
    /// The limits in force and the most recent evictions, newest first.
    pub async fn retention(&self) -> std::io::Result<(RetentionPolicy, Vec<Eviction>)> {
        let policy = RetentionPolicy::for_store(&self.settings, &self.root).await;
        Ok((policy, retention::read_record(&self.root).await?))
    }
    /// Run one eviction pass now.
    pub async fn evict(&self) -> std::io::Result<RetentionPass> {
        self.evict_at(now_unix()).await
    }
    /// Evict artifacts older than the age limit, then the oldest until the
    /// total is within the size limit. A limit that is not in force does not
    /// run. Leased artifacts are kept (and still counted) until a later pass.
    /// An artifact whose manifest is unreadable is not listed, so it is
    /// neither counted nor removed.
    pub(crate) async fn evict_at(&self, now: u64) -> std::io::Result<RetentionPass> {
        let _exclusive = self.shared.removal.lock().await;
        let policy = RetentionPolicy::for_store(&self.settings, &self.root).await;
        let mut remaining = self.list().await?;
        remaining.reverse(); // oldest first
        let mut pass = RetentionPass::default();
        if let Some(max_age) = policy.max_age_seconds() {
            let mut kept = Vec::with_capacity(remaining.len());
            for record in remaining {
                if now.saturating_sub(record.created_unix) > max_age
                    && self
                        .evict_one(&record, EvictionReason::Age, now, &mut pass)
                        .await
                {
                    continue;
                }
                kept.push(record);
            }
            remaining = kept;
        }
        if let Some(max_bytes) = policy.max_bytes() {
            let mut total: u64 = remaining.iter().map(|record| record.bytes).sum();
            for record in &remaining {
                if total <= max_bytes {
                    break;
                }
                if self
                    .evict_one(record, EvictionReason::Size, now, &mut pass)
                    .await
                {
                    total = total.saturating_sub(record.bytes);
                }
            }
        }
        if let Err(error) = retention::append_record(&self.root, &pass.evicted).await {
            tracing::warn!(%error, "generated-artifact eviction record was not written");
        }
        Ok(pass)
    }
    #[cfg(test)]
    pub(crate) fn is_leased(&self, id: &str) -> bool {
        self.shared.is_leased(id)
    }
    /// `true` when the artifact is gone.
    async fn evict_one(
        &self,
        record: &ArtifactRecord,
        reason: EvictionReason,
        now: u64,
        pass: &mut RetentionPass,
    ) -> bool {
        if !self.shared.claim_for_removal(&record.id) {
            tracing::info!(
                id = record.id,
                ?reason,
                "generated artifact over its limit is being read; kept until a later pass"
            );
            pass.kept_while_leased.push(record.id.clone());
            return false;
        }
        let removed = self.remove_published(&record.id).await;
        self.shared.release_removal(&record.id);
        match removed {
            Ok(true) => {
                let age_seconds = now.saturating_sub(record.created_unix);
                tracing::info!(
                    id = record.id,
                    bytes = record.bytes,
                    age_seconds,
                    ?reason,
                    "generated artifact evicted"
                );
                pass.evicted.push(Eviction {
                    id: record.id.clone(),
                    media_type: record.media_type.clone(),
                    bytes: record.bytes,
                    created_unix: record.created_unix,
                    evicted_unix: now,
                    reason,
                });
                true
            }
            // Removed outside this store since it was listed.
            Ok(false) => true,
            Err(error) => {
                tracing::warn!(%error, id = record.id, "generated artifact could not be evicted");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEBM: &[u8] = &[0x1a, 0x45, 0xdf, 0xa3, 0xa3, 0x42, 0x86, 0x81, 0x01];

    async fn staged(store: &ArtifactStore, files: &[(&str, &[u8])]) -> String {
        let (id, directory) = store.stage().await.unwrap();
        for (name, bytes) in files {
            std::fs::write(directory.join(name), bytes).unwrap();
        }
        id
    }

    #[tokio::test]
    async fn a_checked_output_is_published_listed_read_and_deleted() {
        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::for_launcher_data(root.path());
        let id = staged(&store, &[("video.webm", WEBM)]).await;
        let record = store
            .publish(
                &id,
                "video.webm",
                "video/webm",
                serde_json::json!({"frames": 9}),
            )
            .await
            .unwrap();
        assert_eq!(record.bytes, WEBM.len() as u64);
        assert_eq!(
            record.sha256,
            "b0f1051fd395d034b038c70a5dd36e4dfc3fd5c413bd9cb30f2b2239190f8ab8"
        );
        assert!(!store.staging_root().join(&id).exists());
        assert_eq!(store.list().await.unwrap(), vec![record.clone()]);
        let (opened, path) = store.open(&id).await.unwrap().unwrap();
        assert_eq!(opened, record);
        assert_eq!(std::fs::read(path).unwrap(), WEBM);
        assert!(store.delete(&id).await.unwrap());
        assert!(!store.delete(&id).await.unwrap());
        assert!(store.open(&id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn mismatched_extra_empty_or_linked_outputs_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::for_launcher_data(root.path());
        let refuse = |result: Result<ArtifactRecord, PublishError>| {
            assert!(
                matches!(result, Err(PublishError::Invalid(_))),
                "{result:?}"
            );
        };
        let id = staged(&store, &[("video.mp4", WEBM)]).await;
        refuse(
            store
                .publish(&id, "video.mp4", "video/mp4", serde_json::json!({}))
                .await,
        );
        let id = staged(&store, &[("video.webm", WEBM), ("extra", b"x")]).await;
        refuse(
            store
                .publish(&id, "video.webm", "video/webm", serde_json::json!({}))
                .await,
        );
        let id = staged(&store, &[("video.webm", b"")]).await;
        refuse(
            store
                .publish(&id, "video.webm", "video/webm", serde_json::json!({}))
                .await,
        );
        let id = staged(&store, &[]).await;
        refuse(
            store
                .publish(&id, "../video.webm", "video/webm", serde_json::json!({}))
                .await,
        );
        refuse(
            store
                .publish(&id, "video.webm", "text/plain", serde_json::json!({}))
                .await,
        );
        #[cfg(unix)]
        {
            let outside = root.path().join("outside.webm");
            std::fs::write(&outside, WEBM).unwrap();
            let (id, directory) = store.stage().await.unwrap();
            std::os::unix::fs::symlink(&outside, directory.join("video.webm")).unwrap();
            refuse(
                store
                    .publish(&id, "video.webm", "video/webm", serde_json::json!({}))
                    .await,
            );
        }
        // Nothing was published.
        assert!(store.list().await.unwrap().is_empty());
        store.remove_unpublished().await;
        assert!(!store.staging_root().exists());
    }

    #[tokio::test]
    async fn ids_are_validated_before_touching_the_filesystem() {
        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::for_launcher_data(root.path());
        for id in [
            "..",
            "../../etc",
            "ABCDEF0123456789ABCDEF0123456789",
            "short",
        ] {
            assert!(store.open(id).await.unwrap().is_none());
            assert!(!store.delete(id).await.unwrap());
        }
        let glb = [b"glTF".as_slice(), &[2, 0, 0, 0], &[0; 4]].concat();
        let id = staged(&store, &[("mesh.glb", &glb)]).await;
        store
            .publish(&id, "mesh.glb", "model/gltf-binary", serde_json::json!({}))
            .await
            .unwrap();
    }

    const DAY: u64 = 24 * 60 * 60;

    /// A store in a fresh directory with explicit limits, so the ambient
    /// environment cannot change the outcome.
    fn limited(root: &Path, max_bytes: u64, max_age_seconds: u64) -> ArtifactStore {
        ArtifactStore::with_settings(
            generated_artifacts_dir(root),
            RetentionSettings {
                max_bytes: Some(max_bytes.to_string()),
                max_age_seconds: Some(max_age_seconds.to_string()),
            },
        )
    }

    async fn published_at(store: &ArtifactStore, now: u64) -> String {
        let id = staged(store, &[("video.webm", WEBM)]).await;
        store
            .publish_at(&id, "video.webm", "video/webm", serde_json::json!({}), now)
            .await
            .unwrap();
        id
    }

    fn ids(records: &[ArtifactRecord]) -> Vec<&str> {
        records.iter().map(|record| record.id.as_str()).collect()
    }

    #[tokio::test]
    async fn artifacts_older_than_the_age_limit_are_evicted_and_recorded() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), u64::MAX, 30 * DAY);
        let old = published_at(&store, 1_000).await;
        let fresh = published_at(&store, 1_000 + 20 * DAY).await;
        let now = 1_000 + 31 * DAY;
        let pass = store.evict_at(now).await.unwrap();
        assert_eq!(ids(&store.list().await.unwrap()), [fresh.as_str()]);
        let expected = Eviction {
            id: old.clone(),
            media_type: "video/webm".into(),
            bytes: WEBM.len() as u64,
            created_unix: 1_000,
            evicted_unix: now,
            reason: EvictionReason::Age,
        };
        assert_eq!(pass.evicted, std::slice::from_ref(&expected));
        let (_, recent) = store.retention().await.unwrap();
        assert_eq!(recent, [expected]);
        // Deleting by id still works, and reports what eviction removed as gone.
        assert!(!store.delete(&old).await.unwrap());
        assert!(store.open(&old).await.unwrap().is_none());
        assert!(store.delete(&fresh).await.unwrap());
    }

    #[tokio::test]
    async fn the_oldest_artifacts_are_evicted_until_the_total_fits() {
        let root = tempfile::tempdir().unwrap();
        let one = WEBM.len() as u64;
        let store = limited(root.path(), 2 * one, 365 * DAY);
        let first = published_at(&store, 10).await;
        let second = published_at(&store, 20).await;
        assert_eq!(store.list().await.unwrap().len(), 2);
        // Publishing a third runs the pass that removes the oldest.
        let third = published_at(&store, 30).await;
        assert_eq!(
            ids(&store.list().await.unwrap()),
            [third.as_str(), second.as_str()]
        );
        let (_, recent) = store.retention().await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].id, first);
        assert_eq!(recent[0].reason, EvictionReason::Size);
    }

    #[tokio::test]
    async fn a_just_published_artifact_is_kept_even_alone_over_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), 1, 365 * DAY);
        let first = published_at(&store, 10).await;
        assert_eq!(ids(&store.list().await.unwrap()), [first.as_str()]);
        let second = published_at(&store, 20).await;
        assert_eq!(ids(&store.list().await.unwrap()), [second.as_str()]);
    }

    #[tokio::test]
    async fn a_leased_artifact_is_kept_until_its_lease_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), u64::MAX, 100);
        let read = published_at(&store, 10).await;
        let (_, _, lease) = store.open_for_reading(&read).await.unwrap().unwrap();
        let newer = published_at(&store, 150).await;
        // Over the age limit, but being read.
        assert_eq!(store.list().await.unwrap().len(), 2);
        let pass = store.evict_at(200).await.unwrap();
        assert_eq!(pass.kept_while_leased, std::slice::from_ref(&read));
        assert!(pass.evicted.is_empty());
        drop(lease);
        let pass = store.evict_at(210).await.unwrap();
        assert_eq!(pass.evicted.len(), 1);
        assert_eq!(pass.evicted[0].id, read);
        assert_eq!(pass.evicted[0].reason, EvictionReason::Age);
        assert_eq!(ids(&store.list().await.unwrap()), [newer.as_str()]);
        assert!(store.open_for_reading(&read).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn staging_and_store_files_are_never_evicted() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), 1, 1);
        let artifact = published_at(&store, 10).await;
        let unpublished = staged(&store, &[("video.webm", WEBM)]).await;
        let pass = store.evict_at(10 + DAY).await.unwrap();
        assert_eq!(pass.evicted.len(), 1);
        assert_eq!(pass.evicted[0].id, artifact);
        assert!(store
            .staging_root()
            .join(&unpublished)
            .join("video.webm")
            .is_file());
        // The eviction record is not an artifact and survives the next pass.
        assert!(store.evict_at(20 + DAY).await.unwrap().evicted.is_empty());
        assert_eq!(store.retention().await.unwrap().1.len(), 1);
        assert!(store.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_eviction_racing_a_delete_removes_the_artifact_once() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), u64::MAX, 1);
        let id = published_at(&store, 10).await;
        let (deleted, pass) = tokio::join!(store.delete(&id), store.evict_at(10 + DAY));
        let deleted = deleted.unwrap();
        let evicted = pass.unwrap().evicted.len();
        assert_eq!(usize::from(deleted) + evicted, 1);
        assert!(store.list().await.unwrap().is_empty());
        assert!(!store.root.join(REMOVING_DIR_NAME).join(&id).exists());
    }

    #[tokio::test]
    async fn the_startup_pass_removes_staging_and_evicts() {
        let root = tempfile::tempdir().unwrap();
        let store = limited(root.path(), u64::MAX, 1);
        let old = published_at(&store, 10).await;
        staged(&store, &[("video.webm", WEBM)]).await;
        store.prepare_at_startup().await;
        assert!(!store.staging_root().exists());
        assert!(store.open(&old).await.unwrap().is_none());
        assert_eq!(store.retention().await.unwrap().1[0].id, old);
    }
}
