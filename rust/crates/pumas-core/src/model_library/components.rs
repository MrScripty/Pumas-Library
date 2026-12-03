//! Component declarations of multi-component models (ADR 0011).
//!
//! A model whose runtime loads several files (a diffusion transformer, a text
//! encoder, a VAE, an audio VAE) declares which file fills each of its
//! runtime's component slots. A slot's file lives in the model's own package or
//! in another library model's package, so a shared component (a VAE several
//! models use) is stored once. The slot names are the runtime's own vocabulary
//! (stable-diffusion.cpp's recipe slots); Pumas holds no per-model rule about
//! which files a model needs.
//!
//! The record is validated when it is set and resolved again at every launch:
//! the library may have moved or removed a package since. Every file must stay
//! inside its package after symlinks are resolved.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The runtime whose component slots a declaration uses.
pub const SD_CPP_RUNTIME: &str = "sd-cpp";

/// Bounds on a declaration, so a malformed record cannot grow without limit.
const MAX_SLOTS: usize = 32;
const MAX_TEXT_BYTES: usize = 1024;

/// Which file fills each component slot of a model's runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelComponents {
    /// The runtime whose slot vocabulary the declaration uses (`sd-cpp`).
    pub runtime: String,
    /// The runtime's recipe the model follows (a stable-diffusion.cpp recipe
    /// id such as `flux3-klein` or `ltx25-dev`).
    pub recipe: String,
    /// One entry per filled slot.
    pub slots: Vec<ComponentSlot>,
}

/// One filled component slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ComponentSlot {
    /// The runtime's slot id (`diffusion_model`, `llm`, `vae`, `audio_vae`).
    pub slot: String,
    /// The library model whose package holds the file; absent for the
    /// declaring model's own package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// The file, relative to that package.
    pub file: String,
}

/// A slot whose file was found inside its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedComponent {
    pub slot: String,
    pub path: PathBuf,
    pub bytes: u64,
}

fn check_text(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.len() > MAX_TEXT_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(format!(
            "{field} must be 1-{MAX_TEXT_BYTES} bytes without control characters"
        ));
    }
    Ok(())
}

/// A relative path of ordinary components (no root, `.`, `..` or prefix).
fn relative_path(field: &str, value: &str) -> Result<PathBuf, String> {
    check_text(field, value)?;
    let path = Path::new(value);
    if value.contains('\\')
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!(
            "{field} {value:?} must be a relative path inside the package, without `..`"
        ));
    }
    Ok(path.to_path_buf())
}

fn recipe_id(value: &str) -> Result<(), String> {
    let valid = !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "recipe {value:?} must be 1-128 ASCII letters, digits, dots, underscores or hyphens"
        ))
    }
}

impl ModelComponents {
    /// Check the record's shape: a known runtime, a well-formed recipe id, and
    /// distinct slots the runtime can load, each naming a relative file.
    pub fn validate(&self) -> Result<(), String> {
        if self.runtime != SD_CPP_RUNTIME {
            return Err(format!(
                "runtime {:?} has no component slots; the supported runtime is {SD_CPP_RUNTIME}",
                self.runtime
            ));
        }
        recipe_id(&self.recipe)?;
        if self.slots.is_empty() || self.slots.len() > MAX_SLOTS {
            return Err(format!("a declaration fills 1-{MAX_SLOTS} slots"));
        }
        let mut seen = HashSet::new();
        for slot in &self.slots {
            if crate::sd_cpp_distribution::slot_flag(&slot.slot).is_none() {
                return Err(format!(
                    "slot {:?} is not a stable-diffusion.cpp component slot",
                    slot.slot
                ));
            }
            if !seen.insert(slot.slot.as_str()) {
                return Err(format!("slot {:?} is filled more than once", slot.slot));
            }
            if let Some(model_id) = &slot.model_id {
                relative_path("model_id", model_id)?;
            }
            relative_path("file", &slot.file)?;
        }
        if !seen.contains("diffusion_model") && !seen.contains("model") {
            return Err(
                "a declaration fills the diffusion_model or model slot: stable-diffusion.cpp \
                 loads no model without one"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Find every slot's file under the library root. `own_model_id` is the
    /// declaring model. A file must be a regular file inside its package after
    /// symlinks are resolved.
    pub fn resolve(
        &self,
        library_root: &Path,
        own_model_id: &str,
    ) -> Result<Vec<ResolvedComponent>, String> {
        self.validate()?;
        let root = library_root
            .canonicalize()
            .map_err(|error| format!("the library root cannot be read: {error}"))?;
        self.slots
            .iter()
            .map(|slot| {
                let owner = slot.model_id.as_deref().unwrap_or(own_model_id);
                let package_relative = relative_path("model_id", owner)?;
                let package = root.join(&package_relative).canonicalize().map_err(|_| {
                    format!(
                        "slot {}: library model {owner} is not in the library",
                        slot.slot
                    )
                })?;
                if !package.starts_with(&root) || package == root {
                    return Err(format!(
                        "slot {}: library model {owner} resolves outside the library",
                        slot.slot
                    ));
                }
                let file = package
                    .join(relative_path("file", &slot.file)?)
                    .canonicalize()
                    .map_err(|_| {
                        format!(
                            "slot {}: {} is missing from library model {owner}",
                            slot.slot, slot.file
                        )
                    })?;
                if !file.starts_with(&package) {
                    return Err(format!(
                        "slot {}: {} resolves outside library model {owner}",
                        slot.slot, slot.file
                    ));
                }
                let metadata = std::fs::metadata(&file)
                    .map_err(|error| format!("slot {}: {}: {error}", slot.slot, slot.file))?;
                if !metadata.is_file() {
                    return Err(format!(
                        "slot {}: {} in library model {owner} is not a file",
                        slot.slot, slot.file
                    ));
                }
                Ok(ResolvedComponent {
                    slot: slot.slot.clone(),
                    path: file,
                    bytes: metadata.len(),
                })
            })
            .collect()
    }

    /// The library models other than the declaring one that this record
    /// references.
    pub fn referenced_models(&self) -> Vec<&str> {
        let mut models: Vec<&str> = self
            .slots
            .iter()
            .filter_map(|slot| slot.model_id.as_deref())
            .collect();
        models.sort_unstable();
        models.dedup();
        models
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(slot: &str, model_id: Option<&str>, file: &str) -> ComponentSlot {
        ComponentSlot {
            slot: slot.into(),
            model_id: model_id.map(Into::into),
            file: file.into(),
        }
    }

    fn klein() -> ModelComponents {
        ModelComponents {
            runtime: SD_CPP_RUNTIME.into(),
            recipe: "flux3-klein".into(),
            slots: vec![
                slot("diffusion_model", None, "flux-3-image-klein-Q8_0.gguf"),
                slot(
                    "llm",
                    Some("vlm/qwen3vl/qwen3-vl-4b"),
                    "Qwen3VL-4B-Instruct-Q8_0.gguf",
                ),
                slot(
                    "vae",
                    Some("diffusion/flux2/vae"),
                    "split_files/vae/flux2-vae.safetensors",
                ),
            ],
        }
    }

    fn library() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (dir, file) in [
            ("diffusion/flux3/klein", "flux-3-image-klein-Q8_0.gguf"),
            ("vlm/qwen3vl/qwen3-vl-4b", "Qwen3VL-4B-Instruct-Q8_0.gguf"),
            (
                "diffusion/flux2/vae",
                "split_files/vae/flux2-vae.safetensors",
            ),
        ] {
            let path = root.path().join(dir).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"weights").unwrap();
        }
        root
    }

    #[test]
    fn a_declaration_resolves_its_own_and_referenced_files() {
        let root = library();
        let resolved = klein()
            .resolve(root.path(), "diffusion/flux3/klein")
            .unwrap();
        let slots: Vec<_> = resolved.iter().map(|c| c.slot.as_str()).collect();
        assert_eq!(slots, ["diffusion_model", "llm", "vae"]);
        assert!(resolved[2]
            .path
            .ends_with("diffusion/flux2/vae/split_files/vae/flux2-vae.safetensors"));
        assert_eq!(resolved[0].bytes, 7);
        assert_eq!(
            klein().referenced_models(),
            ["diffusion/flux2/vae", "vlm/qwen3vl/qwen3-vl-4b"]
        );
    }

    #[test]
    fn malformed_records_are_refused_with_the_reason() {
        let mut record = klein();
        record.runtime = "torch".into();
        assert!(record.validate().unwrap_err().contains("supported runtime"));
        let mut record = klein();
        record.recipe = "flux 3".into();
        assert!(record.validate().unwrap_err().contains("recipe"));
        let mut record = klein();
        record.slots.push(slot("vae", None, "other.safetensors"));
        assert!(record.validate().unwrap_err().contains("more than once"));
        let mut record = klein();
        record.slots[1].slot = "ip_adapter".into();
        assert!(record
            .validate()
            .unwrap_err()
            .contains("not a stable-diffusion.cpp"));
        let mut record = klein();
        record.slots.remove(0);
        assert!(record.validate().unwrap_err().contains("diffusion_model"));
        for bad in ["../x.gguf", "/etc/passwd", "a/../../b", "dir\\file", ""] {
            let mut record = klein();
            record.slots[0].file = bad.into();
            assert!(record.validate().is_err(), "{bad}");
        }
        let mut record = klein();
        record.slots[1].model_id = Some("../outside".into());
        assert!(record.validate().is_err());
        let record: Result<ModelComponents, _> = serde_json::from_value(serde_json::json!({
            "runtime": "sd-cpp", "recipe": "x", "slots": [], "extra": 1
        }));
        assert!(record.is_err());
    }

    #[test]
    fn missing_packages_and_files_are_named() {
        let root = library();
        let mut record = klein();
        record.slots[1].model_id = Some("vlm/qwen3vl/absent".into());
        let error = record
            .resolve(root.path(), "diffusion/flux3/klein")
            .unwrap_err();
        assert!(
            error.contains("llm") && error.contains("not in the library"),
            "{error}"
        );
        let mut record = klein();
        record.slots[2].file = "split_files/vae/missing.safetensors".into();
        let error = record
            .resolve(root.path(), "diffusion/flux3/klein")
            .unwrap_err();
        assert!(
            error.contains("missing from library model diffusion/flux2/vae"),
            "{error}"
        );
        let mut record = klein();
        record.slots[2].file = "split_files/vae".into();
        let error = record
            .resolve(root.path(), "diffusion/flux3/klein")
            .unwrap_err();
        assert!(error.contains("not a file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_package_is_refused() {
        let root = library();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.gguf"), b"x").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.gguf"),
            root.path().join("diffusion/flux3/klein/escape.gguf"),
        )
        .unwrap();
        // A sibling package is outside the declaring package too.
        std::os::unix::fs::symlink(
            root.path()
                .join("vlm/qwen3vl/qwen3-vl-4b/Qwen3VL-4B-Instruct-Q8_0.gguf"),
            root.path().join("diffusion/flux3/klein/sibling.gguf"),
        )
        .unwrap();
        for file in ["escape.gguf", "sibling.gguf"] {
            let mut record = klein();
            record.slots[0].file = file.into();
            let error = record
                .resolve(root.path(), "diffusion/flux3/klein")
                .unwrap_err();
            assert!(error.contains("outside library model"), "{file}: {error}");
        }
    }
}
