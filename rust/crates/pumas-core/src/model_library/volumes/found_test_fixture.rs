//! Drives as a search may find them, made in temporary folders.

use super::journal::{ManifestFile, PayloadManifest, MANIFEST_VERSION, PAYLOAD_RECORD};
use super::mounts::{Mount, MountKind, MountList};
use super::registry::{marker_path, VolumeMarker};
use super::{INDEX_FILENAME, PAYLOADS_DIR, VOLUME_STATE_DIR};
use crate::index::ModelIndex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(crate) const PAYLOAD: &str = "0b9a64f1-6f3b-4a0e-9d43-0d0f7b8a4c11";

pub(crate) fn drive_at(path: &Path) -> Mount {
    Mount {
        point: path.to_path_buf(),
        kind: MountKind::Drive,
        token: path.display().to_string(),
    }
}

/// A temporary folder standing for a drive.
pub(crate) struct Drive {
    _temp: tempfile::TempDir,
    pub top: PathBuf,
}

impl Drive {
    pub(crate) fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        // Resolved, as the system lists mount points (`/var` on macOS is a
        // link).
        let top = temp.path().canonicalize().unwrap();
        Self { _temp: temp, top }
    }

    pub(crate) fn mounts(&self) -> MountList {
        MountList::new(vec![drive_at(&self.top)])
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        snapshot(&self.top)
    }
}

/// Names, kinds, contents and modification times of everything in a folder.
pub(crate) type Snapshot = BTreeMap<PathBuf, (SystemTime, Vec<u8>)>;

pub(crate) fn snapshot(folder: &Path) -> Snapshot {
    walkdir::WalkDir::new(folder)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path().to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let bytes = if metadata.is_file() {
                std::fs::read(&path).unwrap()
            } else if metadata.is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                target.into_os_string().into_encoded_bytes()
            } else {
                Vec::new()
            };
            (path, (metadata.modified().unwrap(), bytes))
        })
        .collect()
}

pub(crate) fn marker(volume_id: &str) -> VolumeMarker {
    VolumeMarker {
        volume_id: volume_id.into(),
        library_root: Some("/home/me/other/models".into()),
        library_identity: None,
        set_id: None,
        library_path: None,
    }
}

pub(crate) fn mark(folder: &Path, marker: &VolumeMarker) {
    std::fs::create_dir_all(folder.join(VOLUME_STATE_DIR)).unwrap();
    std::fs::write(marker_path(folder), serde_json::to_vec(marker).unwrap()).unwrap();
}

/// A library in `root` holding `models`, each with one file of 11 bytes.
pub(crate) fn library(root: &Path, models: &[&str]) {
    std::fs::create_dir_all(root).unwrap();
    let index = root.join(INDEX_FILENAME);
    drop(ModelIndex::new(&index).unwrap());
    let conn = rusqlite::Connection::open(&index).unwrap();
    for model in models {
        list_model(&conn, model);
        let folder = root.join(model);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("tiny.gguf"), b"GGUF tiny..").unwrap();
    }
    conn.close().unwrap();
}

pub(crate) fn list_model(conn: &rusqlite::Connection, model: &str) {
    conn.execute(
        "INSERT INTO models (id, path, cleaned_name, official_name, model_type, tags_json, \
         hashes_json, metadata_json, updated_at) \
         VALUES (?1, '/etc', ?1, 'Tiny', 'llm', '[]', '{}', '{}', '2026-01-01')",
        [model],
    )
    .unwrap();
}

/// A volume as v0.9.0 leaves it: payload folders and their records.
pub(crate) fn placed_volume(folder: &Path, volume_id: &str, model: &str) -> PathBuf {
    mark(folder, &marker(volume_id));
    let payload = folder
        .join(VOLUME_STATE_DIR)
        .join(PAYLOADS_DIR)
        .join(PAYLOAD);
    std::fs::create_dir_all(payload.join("text_encoder")).unwrap();
    std::fs::write(payload.join("tiny.gguf"), b"GGUF tiny..").unwrap();
    std::fs::write(payload.join("text_encoder/a.safetensors"), b"short").unwrap();
    write_record(
        &payload,
        volume_id,
        model,
        &[
            ("tiny.gguf", 11),
            ("text_encoder/a.safetensors", 9),
            ("gone.bin", 3),
        ],
    );
    payload
}

pub(crate) fn write_record(payload: &Path, volume_id: &str, model: &str, files: &[(&str, u64)]) {
    let record = PayloadManifest {
        version: MANIFEST_VERSION,
        payload_id: PAYLOAD.into(),
        volume_id: volume_id.into(),
        model_id: model.into(),
        files: files
            .iter()
            .map(|(relative, size)| ManifestFile {
                relative: relative.into(),
                size: *size,
                sha256: "0".repeat(64),
                source: None,
                copied_from: None,
            })
            .collect(),
        created_at: "2026-01-01T00:00:00Z".into(),
    };
    std::fs::write(
        payload.join(PAYLOAD_RECORD),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}
