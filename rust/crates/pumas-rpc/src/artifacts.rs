//! Generated artifacts (ADR 0010): videos and meshes that generation
//! adapters produce, kept under `<launcher-data>/generated-artifacts/<id>/`.
//!
//! A runtime writes its output into a staging directory that Pumas names
//! (`.staging/<id>/`). Pumas checks the file (one regular file, a name and
//! container signature that match its declared media type, nonzero size),
//! records its digest and facts in `manifest.json`, and publishes the whole
//! directory by one rename. A published artifact is complete; staging
//! directories are never visible as artifacts and are removed at startup.
//! Artifacts are kept until a caller deletes them.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

use pumas_library::runtime_profiles::{
    generated_artifacts_dir, GENERATED_ARTIFACTS_STAGING_DIR_NAME as STAGING_DIR_NAME,
};
const MANIFEST: &str = "manifest.json";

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

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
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
        let id = uuid::Uuid::new_v4().simple().to_string();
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
    /// Check a staged output and publish it.
    pub async fn publish(
        &self,
        id: &str,
        file: &str,
        media_type: &str,
        facts: serde_json::Value,
    ) -> Result<ArtifactRecord, PublishError> {
        let store = self.clone();
        let (id, file, media_type) = (id.to_owned(), file.to_owned(), media_type.to_owned());
        tokio::task::spawn_blocking(move || store.publish_blocking(&id, &file, &media_type, facts))
            .await
            .map_err(|_| PublishError::Io("artifact publication was interrupted".into()))?
    }
    fn publish_blocking(
        &self,
        id: &str,
        file: &str,
        media_type: &str,
        facts: serde_json::Value,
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
        let mut reader = std::fs::File::open(&path).map_err(io)?;
        let mut hasher = Sha256::new();
        let mut head = Vec::with_capacity(16);
        let mut buffer = vec![0u8; 1 << 20];
        let mut bytes = 0u64;
        loop {
            let read = reader.read(&mut buffer).map_err(io)?;
            if read == 0 {
                break;
            }
            if head.len() < 16 {
                head.extend_from_slice(&buffer[..read.min(16 - head.len())]);
            }
            hasher.update(&buffer[..read]);
            bytes += read as u64;
        }
        if bytes != metadata.len() {
            return Err(invalid(format!("{name} changed while it was read")));
        }
        if !signature(&head) {
            return Err(invalid(format!(
                "{name} does not start with the {media_type} signature"
            )));
        }
        let record = ArtifactRecord {
            id: id.to_owned(),
            media_type: media_type.to_owned(),
            bytes,
            sha256: hex::encode(hasher.finalize()),
            file: name.to_owned(),
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or_default(),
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
    /// Delete a published artifact. `false` when there is none.
    pub async fn delete(&self, id: &str) -> std::io::Result<bool> {
        if !valid_id(id) {
            return Ok(false);
        }
        match tokio::fs::remove_dir_all(self.root.join(id)).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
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
        assert_eq!(record.sha256, hex::encode(Sha256::digest(WEBM)));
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
}
