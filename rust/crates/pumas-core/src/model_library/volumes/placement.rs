//! The placed-payload convention.
//!
//! A symlink inside a model directory is a *placed payload* exactly when its
//! target is absolute, contains no `.` or `..` component, and runs through
//! `<volume root>/.pumas-volume/payloads/<payload id>/<relative path>`. The
//! test is lexical so it holds while the volume is unmounted: a model whose
//! volume is away is still recognisably placed there, never "missing".
//! Every other symlink keeps being skipped by library walkers.

use super::{PAYLOADS_DIR, VOLUME_STATE_DIR};
use std::collections::BTreeSet;
use std::fs::FileType;
use std::path::{Component, Path, PathBuf};

/// Where a placed payload link points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacedTarget {
    pub volume_root: PathBuf,
    pub payload_id: String,
    pub relative: PathBuf,
}

impl PlacedTarget {
    pub(crate) fn payload_dir(&self) -> PathBuf {
        payload_dir(&self.volume_root, &self.payload_id)
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.payload_dir().join(&self.relative)
    }
}

pub(crate) fn payloads_root(volume_root: &Path) -> PathBuf {
    volume_root.join(VOLUME_STATE_DIR).join(PAYLOADS_DIR)
}

pub(crate) fn payload_dir(volume_root: &Path, payload_id: &str) -> PathBuf {
    payloads_root(volume_root).join(payload_id)
}

/// Parse a link target under the convention; `None` for anything else.
pub(crate) fn parse_placed_target(target: &Path) -> Option<PlacedTarget> {
    if !target.is_absolute() {
        return None;
    }
    let components: Vec<Component<'_>> = target.components().collect();
    if components
        .iter()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return None;
    }
    // The last occurrence wins, so a volume root that itself contains the
    // marker names (unusual, but legal) still parses.
    let position = (0..components.len().saturating_sub(3))
        .rev()
        .find(|&index| {
            components[index].as_os_str() == VOLUME_STATE_DIR
                && components[index + 1].as_os_str() == PAYLOADS_DIR
        })?;
    let payload_id = match components[position + 2] {
        Component::Normal(name) => name.to_str()?.to_string(),
        _ => return None,
    };
    if !valid_payload_id(&payload_id) {
        return None;
    }
    let relative: PathBuf = components[position + 3..].iter().collect();
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let volume_root: PathBuf = components[..position].iter().collect();
    Some(PlacedTarget {
        volume_root,
        payload_id,
        relative,
    })
}

/// Payload IDs are UUIDs written by Pumas; anything else is not a placement.
pub(crate) fn valid_payload_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok()
}

/// Whether two paths name the same directory or file, as a registered volume
/// root and a link's target record them. On Windows a registered root is
/// canonical (verbatim `\\?\C:\...`), while a link's target reads back
/// without that prefix whenever it fits in `MAX_PATH`, so both are compared
/// with it removed. Elsewhere this is plain equality.
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || crate::platform::child_process_path(left) == crate::platform::child_process_path(right)
}

/// The placed target of `path` when it is a placed payload link.
pub(crate) fn placed_payload(path: &Path) -> Option<PlacedTarget> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_symlink() {
        return None;
    }
    parse_placed_target(&std::fs::read_link(path).ok()?)
}

/// The rule payload walkers share: a regular file, or a placed payload link.
/// `file_type` is the entry's own (not followed) type.
pub(crate) fn is_payload_file(path: &Path, file_type: FileType) -> bool {
    file_type.is_file() || (file_type.is_symlink() && placed_payload(path).is_some())
}

/// [`Path::exists`] that also counts a placed payload whose volume is away:
/// such a file is on another volume, not missing.
pub(crate) fn exists_or_placed(path: &Path) -> bool {
    path.exists() || placed_payload(path).is_some()
}

/// Whether any file under `model_dir` is a placed payload.
pub(crate) fn has_placed_payload(model_dir: &Path) -> bool {
    walk_visible(model_dir)
        .any(|entry| entry.file_type().is_symlink() && placed_payload(entry.path()).is_some())
}

fn walk_visible(model_dir: &Path) -> impl Iterator<Item = walkdir::DirEntry> {
    walkdir::WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| entry.ok())
}

/// One movable payload file of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PayloadEntry {
    Regular {
        relative: PathBuf,
        size: u64,
        links: u64,
    },
    Placed {
        relative: PathBuf,
        target: PlacedTarget,
    },
}

impl PayloadEntry {
    pub(crate) fn relative(&self) -> &Path {
        match self {
            Self::Regular { relative, .. } | Self::Placed { relative, .. } => relative,
        }
    }
}

/// The movable payload of a model directory.
#[derive(Debug, Default)]
pub(crate) struct PayloadScan {
    pub entries: Vec<PayloadEntry>,
    /// Unfinished download parts (`.part`) were found.
    pub partial: bool,
}

impl PayloadScan {
    pub(crate) fn placed(&self) -> impl Iterator<Item = (&Path, &PlacedTarget)> {
        self.entries.iter().filter_map(|entry| match entry {
            PayloadEntry::Placed { relative, target } => Some((relative.as_path(), target)),
            PayloadEntry::Regular { .. } => None,
        })
    }

    pub(crate) fn regular_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches!(entry, PayloadEntry::Regular { .. }))
            .count()
    }
}

/// Which files of a model move: the weight files (by the library's weight
/// extensions). Descriptors (configs, tokenizers, cards) stay on the primary
/// volume so the model can still be listed and classified while its volume is
/// away. An ONNX model resolves external data next to its resolved file, so
/// every visible file in a directory holding an ONNX weight moves with it,
/// except native libraries (`.so`, `.dll`, `.dylib`, `.pyd`): they are loaded
/// as code, and a volume may be mounted `noexec`, so they stay on the primary
/// volume. Already placed links are always payload.
pub(crate) fn scan_model_payload(model_dir: &Path) -> std::io::Result<PayloadScan> {
    let mut scan = PayloadScan::default();
    let mut files: Vec<(PathBuf, std::fs::Metadata)> = Vec::new();
    let mut onnx_dirs = BTreeSet::new();
    for entry in walkdir::WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry
            .path()
            .strip_prefix(model_dir)
            .map_err(std::io::Error::other)?
            .to_path_buf();
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            if let Some(target) = placed_payload(entry.path()) {
                scan.entries.push(PayloadEntry::Placed { relative, target });
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".part") {
            scan.partial = true;
            continue;
        }
        if is_record_file(&name) || super::filesystem::is_native_library(&name) {
            continue;
        }
        let extension = weight_extension(&relative);
        if extension.as_deref() == Some("onnx") {
            onnx_dirs.insert(relative.parent().map(Path::to_path_buf).unwrap_or_default());
        }
        files.push((relative, entry.metadata().map_err(std::io::Error::other)?));
    }
    for (relative, metadata) in files {
        let in_onnx_dir =
            onnx_dirs.contains(&relative.parent().map(Path::to_path_buf).unwrap_or_default());
        if weight_extension(&relative).is_some() || in_onnx_dir {
            let links = super::filesystem::hard_link_count(&model_dir.join(&relative), &metadata)
                .map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!("cannot count the links of {}: {error}", relative.display()),
                )
            })?;
            scan.entries.push(PayloadEntry::Regular {
                relative,
                size: metadata.len(),
                links,
            });
        }
    }
    scan.entries
        .sort_by(|left, right| left.relative().cmp(right.relative()));
    Ok(scan)
}

fn weight_extension(relative: &Path) -> Option<String> {
    let extension = relative.extension()?.to_str()?.to_ascii_lowercase();
    crate::model_library::MODEL_FILE_EXTENSIONS
        .contains(&extension.as_str())
        .then_some(extension)
}

/// Pumas's own records in a model directory never move.
fn is_record_file(name: &str) -> bool {
    name == "metadata.json"
        || name == "metadata.json.bak"
        || (name.starts_with("metadata.json.") && name.ends_with(".tmp"))
        || name == "overrides.json"
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f";

    /// An absolute volume root in this platform's own form: a drive letter
    /// on Windows, where `/media/...` has no drive and is not absolute.
    fn second_drive() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"D:\second-drive")
        } else {
            PathBuf::from("/media/second-drive")
        }
    }

    fn payloads(root: &Path) -> PathBuf {
        root.join(VOLUME_STATE_DIR).join(PAYLOADS_DIR)
    }

    #[test]
    fn placed_targets_parse_only_under_the_convention() {
        let root = second_drive();
        let relative = Path::new("sub").join("model.gguf");
        let target = payloads(&root).join(ID).join(&relative);
        let placed = parse_placed_target(&target).unwrap();
        assert_eq!(placed.volume_root, root);
        assert_eq!(placed.payload_id, ID);
        assert_eq!(placed.relative, relative);
        assert_eq!(placed.path(), target);

        let root_payloads = payloads(&root);
        for rejected in [
            // Relative: no volume root at all.
            payloads(Path::new("relative")).join(ID).join("m.gguf"),
            // Rooted but driveless, and drive-relative: not absolute on
            // Windows, and plain relative names elsewhere.
            payloads(Path::new(r"\second-drive"))
                .join(ID)
                .join("m.gguf"),
            payloads(Path::new(r"D:second-drive"))
                .join(ID)
                .join("m.gguf"),
            root_payloads.join(ID).join("..").join("m.gguf"),
            root_payloads.join("not-a-uuid").join("m.gguf"),
            // The payload directory itself, with no file under it.
            root_payloads.join(ID),
            root.join(VOLUME_STATE_DIR)
                .join("staging")
                .join(ID)
                .join("m.gguf"),
            root.join("etc").join("passwd"),
        ] {
            assert!(
                parse_placed_target(&rejected).is_none(),
                "{}",
                rejected.display()
            );
        }
    }

    /// Windows reads a link's target back verbatim (`\\?\D:\...`) once it
    /// passes `MAX_PATH`, and a volume on a share is a UNC path; both still
    /// parse, and the root keeps the form the link recorded.
    #[cfg(windows)]
    #[test]
    fn placed_targets_parse_in_verbatim_and_unc_forms() {
        for root in [
            r"\\?\D:\second-drive",
            r"\\server\share\second-drive",
            r"\\?\UNC\server\share\second-drive",
        ] {
            let root = PathBuf::from(root);
            let target = payloads(&root).join(ID).join("sub").join("model.gguf");
            let placed = parse_placed_target(&target).unwrap();
            assert_eq!(placed.volume_root, root);
            assert_eq!(placed.relative, Path::new("sub").join("model.gguf"));
            assert_eq!(placed.path(), target);
        }
    }

    #[test]
    fn volume_roots_match_links_read_back_in_either_form() {
        let root = std::env::temp_dir().join("drive");
        assert!(same_path(&root, &root));
        assert!(!same_path(&root, &root.join("other")));
        #[cfg(windows)]
        {
            assert!(same_path(
                Path::new(r"\\?\D:\models\drive"),
                Path::new(r"D:\models\drive")
            ));
            assert!(same_path(
                Path::new(r"\\?\UNC\server\share\drive"),
                Path::new(r"\\server\share\drive")
            ));
            assert!(!same_path(
                Path::new(r"\\?\D:\models\drive"),
                Path::new(r"E:\models\drive")
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn walkers_count_placed_links_even_when_they_dangle() {
        let temp = tempfile::tempdir().unwrap();
        let model = temp.path().join("model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("config.json"), b"{}").unwrap();
        std::fs::write(model.join("metadata.json"), b"{}").unwrap();
        std::fs::write(model.join("a.safetensors"), b"weights").unwrap();
        let away = temp.path().join(format!(
            "gone/{VOLUME_STATE_DIR}/{PAYLOADS_DIR}/{ID}/b.safetensors"
        ));
        std::os::unix::fs::symlink(&away, model.join("b.safetensors")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", model.join("c.safetensors")).unwrap();

        let scan = scan_model_payload(&model).unwrap();
        let relatives: Vec<_> = scan
            .entries
            .iter()
            .map(|e| e.relative().to_path_buf())
            .collect();
        assert_eq!(
            relatives,
            vec![
                PathBuf::from("a.safetensors"),
                PathBuf::from("b.safetensors")
            ]
        );
        assert!(has_placed_payload(&model));
        assert!(exists_or_placed(&model.join("b.safetensors")));
        assert!(!model.join("b.safetensors").exists());
        let link_type = std::fs::symlink_metadata(model.join("c.safetensors"))
            .unwrap()
            .file_type();
        assert!(!is_payload_file(&model.join("c.safetensors"), link_type));
    }

    #[test]
    fn onnx_directories_move_whole_except_native_libraries() {
        let temp = tempfile::tempdir().unwrap();
        let model = temp.path().join("model");
        std::fs::create_dir_all(model.join("onnx")).unwrap();
        std::fs::write(model.join("onnx/model.onnx"), b"graph").unwrap();
        std::fs::write(model.join("onnx/model.onnx_data"), b"data").unwrap();
        std::fs::write(model.join("tokenizer.json"), b"{}").unwrap();
        // Custom-op libraries are code: they stay on the primary volume.
        std::fs::write(model.join("onnx/libcustom_ops.so"), b"elf").unwrap();
        std::fs::write(model.join("onnx/custom_ops.dll"), b"pe").unwrap();
        let scan = scan_model_payload(&model).unwrap();
        let relatives: Vec<_> = scan
            .entries
            .iter()
            .map(|e| e.relative().to_path_buf())
            .collect();
        assert_eq!(
            relatives,
            vec![
                PathBuf::from("onnx/model.onnx"),
                PathBuf::from("onnx/model.onnx_data")
            ]
        );
    }
}
