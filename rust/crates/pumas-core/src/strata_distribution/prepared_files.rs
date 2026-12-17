//! Strata's prepared folders of a library model, as the prepared-files
//! methods list and remove them. Each folder is one model prepared for one
//! GPU (`StrataHome::model_data_dir`), named by the digest of the model's
//! package and that GPU, with the record of what it serves
//! (`pumas-source.json`). Removing one only costs the next load a new
//! preparation.

use std::path::{Path, PathBuf};

use super::serving::{
    prepare_lock, prepare_lock_in_use, ModelSourceRecord, StrataHome, MODEL_SOURCE_FILE,
};

/// The length of a prepared folder's name: the first 32 hexadecimal digits
/// of its identity's SHA-256 (`StrataHome::model_data_dir`).
const FOLDER_ID_LEN: usize = 32;

/// One prepared folder of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFolder {
    /// The folder's name, which identifies it among Strata's.
    pub id: String,
    pub path: PathBuf,
    /// The GPU it was prepared for, as nvidia-smi numbers it; `None` when
    /// setup chose the card.
    pub device: Option<String>,
    pub size_bytes: u64,
    /// Setup finished: the record holds what it prepared.
    pub finished: bool,
    /// Strata's build (setup's `--model`) and the context it planned for.
    pub build: Option<String>,
    pub context_size: Option<u32>,
    /// A serve holds the folder's lock now: it is being prepared, or a
    /// launch is reading it.
    pub preparing: bool,
}

/// Why a prepared folder was not taken for removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedFolderRefusal {
    NotFound(String),
    Preparing(String),
}

impl std::fmt::Display for PreparedFolderRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(reason) | Self::Preparing(reason) => f.write_str(reason),
        }
    }
}

/// A prepared folder held for removal: its lock is taken, so no serve
/// prepares or launches from it until the hold is removed or dropped.
#[derive(Debug)]
pub struct PreparedFolderHold {
    folder: PreparedFolder,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl PreparedFolderHold {
    pub fn folder(&self) -> &PreparedFolder {
        &self.folder
    }

    /// Remove the folder, under its lock. Blocking. Returns the bytes freed.
    pub fn remove(self) -> std::io::Result<u64> {
        // Measured under the lock: nothing has written to it since.
        let size = folder_size(&self.folder.path);
        match std::fs::remove_dir_all(&self.folder.path) {
            Ok(()) => Ok(size),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }
}

/// The record of the folder at `path`, when it is a prepared folder of
/// `package`: its record names the package, and its name is the one that
/// package and device give (a copied or renamed folder is not one).
fn folder_record(home: &StrataHome, package: &Path, path: &Path) -> Option<ModelSourceRecord> {
    let record: ModelSourceRecord =
        serde_json::from_slice(&std::fs::read(path.join(MODEL_SOURCE_FILE)).ok()?).ok()?;
    (record.package == package
        && home.model_data_dir(&record.package, record.device.as_deref()) == path)
        .then_some(record)
}

/// A value of `--name value` in setup's recorded arguments.
fn argument<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|at| args.get(at + 1))
        .map(String::as_str)
}

fn describe(path: PathBuf, record: ModelSourceRecord) -> PreparedFolder {
    let id = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args = record
        .prepared
        .as_ref()
        .map(|prepared| prepared.args.as_slice())
        .unwrap_or_default();
    PreparedFolder {
        id,
        size_bytes: folder_size(&path),
        preparing: prepare_lock_in_use(&path),
        device: record.device,
        finished: record.prepared.is_some(),
        build: argument(args, "--model").map(str::to_owned),
        context_size: argument(args, "--context").and_then(|value| value.parse().ok()),
        path,
    }
}

/// Every prepared folder of the model whose package is `package`, by id.
/// Blocking: it reads each folder's record and measures the model's.
pub fn list_prepared_folders(
    home: &StrataHome,
    package: &Path,
) -> std::io::Result<Vec<PreparedFolder>> {
    let entries = match std::fs::read_dir(home.root().join("models")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut folders = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if let Some(record) = folder_record(home, package, &path) {
            folders.push(describe(path, record));
        }
    }
    folders.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(folders)
}

/// Take the prepared folder `id` of the model whose package is `package`
/// for removal: refused when the model has no such folder, or when a serve
/// is preparing or launching from it now. Blocking: it reads the folder's
/// record. The caller checks what is running from it under the hold.
pub fn hold_prepared_folder(
    home: &StrataHome,
    package: &Path,
    id: &str,
) -> Result<PreparedFolderHold, PreparedFolderRefusal> {
    // A folder's name is its identity digest: anything else names no folder
    // and never reaches the filesystem as a path.
    let well_formed = id.len() == FOLDER_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    let not_found = || {
        PreparedFolderRefusal::NotFound(format!(
            "this model has no Strata prepared files with id {id}"
        ))
    };
    if !well_formed {
        return Err(not_found());
    }
    let path = home.root().join("models").join(id);
    if folder_record(home, package, &path).is_none() {
        return Err(not_found());
    }
    let guard = prepare_lock(&path).try_lock_owned().map_err(|_| {
        PreparedFolderRefusal::Preparing(
            "Strata is preparing or loading these files now; remove them once that has \
             finished"
                .to_owned(),
        )
    })?;
    // Checked again under the lock: a serve may have rewritten the record
    // since it was read.
    let record = folder_record(home, package, &path).ok_or_else(not_found)?;
    let mut folder = describe(path, record);
    folder.preparing = false;
    Ok(PreparedFolderHold {
        folder,
        _guard: guard,
    })
}

/// The lock a serve takes on the prepared folder at `path`, for tests that
/// stand in for a serve holding it.
#[cfg(test)]
pub(crate) fn prepare_lock_for_test(path: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    prepare_lock(path)
}

/// The bytes the files under `path` take, without following links: a link
/// to a model file costs the link, not the file.
fn folder_size(path: &Path) -> u64 {
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::super::serving::{record_model_source, PreparedRecord};
    use super::*;

    fn prepared(home: &StrataHome, package: &Path, device: Option<&str>, bytes: usize) -> PathBuf {
        let dir = home.model_data_dir(package, device);
        record_model_source(
            &dir,
            package,
            None,
            device,
            Some("source"),
            Some(PreparedRecord {
                plan: "plan".into(),
                shard1: package.join("model.gguf"),
                files: Vec::new(),
                args: ["--model", "qwen-q4", "--context", "8192"]
                    .map(str::to_owned)
                    .to_vec(),
            }),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("build/weights.bin"), vec![0u8; bytes]).unwrap();
        dir
    }

    #[test]
    fn lists_only_the_models_own_folders_with_their_plan_and_size() {
        let root = tempfile::tempdir().unwrap();
        let home = StrataHome::new(root.path().join("strata"));
        let package = root.path().join("library/llm/qwen");
        let other = root.path().join("library/llm/other");
        let on_gpu1 = prepared(&home, &package, Some("1"), 1000);
        prepared(&home, &package, None, 10);
        prepared(&home, &other, None, 10);
        // A copy of a folder under another name is not one of its folders.
        let copy = home.root().join("models").join("0".repeat(32));
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::copy(
            on_gpu1.join(MODEL_SOURCE_FILE),
            copy.join(MODEL_SOURCE_FILE),
        )
        .unwrap();

        let folders = list_prepared_folders(&home, &package).unwrap();
        assert_eq!(folders.len(), 2);
        let gpu1 = folders.iter().find(|f| f.path == on_gpu1).unwrap();
        assert_eq!(gpu1.device.as_deref(), Some("1"));
        assert!(gpu1.finished);
        assert!(!gpu1.preparing);
        assert_eq!(gpu1.build.as_deref(), Some("qwen-q4"));
        assert_eq!(gpu1.context_size, Some(8192));
        let record_len = std::fs::metadata(on_gpu1.join(MODEL_SOURCE_FILE))
            .unwrap()
            .len();
        assert_eq!(gpu1.size_bytes, 1000 + record_len);
    }

    #[test]
    fn listing_a_home_without_folders_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let home = StrataHome::new(root.path().join("strata"));
        assert!(list_prepared_folders(&home, &root.path().join("m"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn removes_a_held_folder_and_reports_the_bytes_freed() {
        let root = tempfile::tempdir().unwrap();
        let home = StrataHome::new(root.path().join("strata"));
        let package = root.path().join("library/llm/qwen");
        let dir = prepared(&home, &package, None, 4096);
        let id = dir.file_name().unwrap().to_str().unwrap().to_owned();
        let hold = hold_prepared_folder(&home, &package, &id).unwrap();
        let expected = hold.folder().size_bytes;
        assert!(expected >= 4096);
        assert_eq!(hold.remove().unwrap(), expected);
        assert!(!dir.exists());
    }

    #[test]
    fn refuses_a_folder_a_serve_holds() {
        let root = tempfile::tempdir().unwrap();
        let home = StrataHome::new(root.path().join("strata"));
        let package = root.path().join("library/llm/qwen");
        let dir = prepared(&home, &package, None, 10);
        let id = dir.file_name().unwrap().to_str().unwrap().to_owned();
        let lock = prepare_lock(&dir);
        let serving = lock.clone().try_lock_owned().unwrap();
        assert!(list_prepared_folders(&home, &package).unwrap()[0].preparing);
        assert!(matches!(
            hold_prepared_folder(&home, &package, &id),
            Err(PreparedFolderRefusal::Preparing(_))
        ));
        assert!(dir.exists());
        drop(serving);
        drop(lock);
        assert!(!list_prepared_folders(&home, &package).unwrap()[0].preparing);
        // While held for removal, no serve can take it.
        let hold = hold_prepared_folder(&home, &package, &id).unwrap();
        assert!(prepare_lock(&dir).try_lock().is_err());
        drop(hold);
        assert!(prepare_lock(&dir).try_lock().is_ok());
    }

    #[test]
    fn refuses_ids_that_name_no_folder_of_the_model() {
        let root = tempfile::tempdir().unwrap();
        let home = StrataHome::new(root.path().join("strata"));
        let package = root.path().join("library/llm/qwen");
        let other = root.path().join("library/llm/other");
        let others = prepared(&home, &other, None, 10);
        let others_id = others.file_name().unwrap().to_str().unwrap().to_owned();
        for id in [
            others_id.as_str(),
            "../../../../etc",
            "",
            "ABCDEF0123456789ABCDEF0123456789",
            &"a".repeat(32),
        ] {
            assert!(
                matches!(
                    hold_prepared_folder(&home, &package, id),
                    Err(PreparedFolderRefusal::NotFound(_))
                ),
                "{id}"
            );
        }
        assert!(others.exists());
    }
}
