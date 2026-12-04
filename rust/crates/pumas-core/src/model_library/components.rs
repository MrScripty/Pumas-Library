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

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The runtime whose component slots a declaration uses.
pub const SD_CPP_RUNTIME: &str = "sd-cpp";

/// The bound on one text field of a declaration (a path or a model id).
const MAX_TEXT_BYTES: usize = 1024;

/// Which file fills each component slot of a model's runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelComponents {
    /// The runtime whose slot vocabulary the declaration uses (`sd-cpp`).
    pub runtime: String,
    /// The runtime's recipe the model follows, for runtimes that have recipes
    /// (a stable-diffusion.cpp recipe id such as `flux3-klein` or
    /// `ltx25-dev`). Whether it is required is the runtime's rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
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

/// What a slot's file is to the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRole {
    /// Model weights the runtime loads as part of the model.
    Weights,
    /// An adapter applied to other weights; its package is not a model the
    /// runtime serves alone.
    Adapter,
}

/// One slot of a runtime's vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotSpec {
    pub id: &'static str,
    /// Every declaration for the runtime fills it.
    pub required: bool,
    pub role: SlotRole,
    /// The runtime's command-line option that loads the slot's file, for
    /// runtimes launched with one option per component. Slots that share an
    /// option are alternative names for one component: a declaration fills at
    /// most one of them.
    pub option: Option<&'static str>,
}

/// Whether a runtime's declarations name a recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipeRule {
    Required,
    Optional,
    Absent,
}

/// A runtime's further rule for a declaration, with the refusal reason.
pub type ExtraRule = fn(&ModelComponents) -> Result<(), String>;

/// One runtime's component vocabulary: the slots it loads and the rules a
/// declaration for it meets beyond the shared shape. Each runtime plugin that
/// loads multi-component models registers one in [`RUNTIME_SLOTS`].
pub struct RuntimeSlots {
    /// The `runtime` value declarations use.
    pub runtime: &'static str,
    /// The runtime's name in refusal reasons.
    pub label: &'static str,
    pub recipe: RecipeRule,
    pub slots: &'static [SlotSpec],
    /// The runtime's own further rules, checked after the shared ones.
    pub extra: Option<ExtraRule>,
}

impl RuntimeSlots {
    pub fn slot(&self, id: &str) -> Option<&SlotSpec> {
        self.slots.iter().find(|slot| slot.id == id)
    }
}

const fn sd_cpp(id: &'static str, option: &'static str) -> SlotSpec {
    SlotSpec {
        id,
        required: false,
        role: SlotRole::Weights,
        option: Some(option),
    }
}

/// stable-diffusion.cpp's recipe slots (its server's slot table) with the
/// `sd-server` option that loads each; upstream's server documents the
/// correspondence. Which slots are required depends on the recipe, which the
/// running server checks when the model is served.
const SD_CPP_SLOTS: &[SlotSpec] = &[
    sd_cpp("model", "--model"),
    sd_cpp("diffusion_model", "--diffusion-model"),
    sd_cpp("high_noise_diffusion_model", "--high-noise-diffusion-model"),
    sd_cpp("uncond_diffusion_model", "--uncond-diffusion-model"),
    sd_cpp("clip_l", "--clip_l"),
    sd_cpp("clip_g", "--clip_g"),
    sd_cpp("t5xxl", "--t5xxl"),
    sd_cpp("llm", "--llm"),
    sd_cpp("llm_vision", "--llm_vision"),
    sd_cpp("audio_encoder", "--audio-encoder"),
    sd_cpp("embeddings_connectors", "--embeddings-connectors"),
    sd_cpp("clip_vision", "--clip_vision"),
    sd_cpp("vae", "--vae"),
    sd_cpp("audio_vae", "--audio-vae"),
    sd_cpp("tae", "--tae"),
    sd_cpp("taesd", "--tae"),
    sd_cpp("tokenizer", "--tokenizer"),
    sd_cpp("control_net", "--control-net"),
];

/// stable-diffusion.cpp loads no model without a main model slot.
fn sd_cpp_extra(components: &ModelComponents) -> Result<(), String> {
    if components
        .slots
        .iter()
        .any(|slot| matches!(slot.slot.as_str(), "diffusion_model" | "model"))
    {
        Ok(())
    } else {
        Err(
            "a declaration fills the diffusion_model or model slot: stable-diffusion.cpp \
             loads no model without one"
                .to_string(),
        )
    }
}

/// The runtimes that load multi-component models, with their vocabularies.
pub const RUNTIME_SLOTS: &[RuntimeSlots] = &[RuntimeSlots {
    runtime: SD_CPP_RUNTIME,
    label: "stable-diffusion.cpp",
    recipe: RecipeRule::Required,
    slots: SD_CPP_SLOTS,
    extra: Some(sd_cpp_extra),
}];

/// The vocabulary of `runtime`, when a plugin registered one.
pub fn runtime_slots(runtime: &str) -> Option<&'static RuntimeSlots> {
    RUNTIME_SLOTS.iter().find(|entry| entry.runtime == runtime)
}

impl ModelComponents {
    /// Check the record: a runtime with a registered vocabulary, its recipe
    /// rule, distinct slots that runtime loads (every required one filled),
    /// each naming a relative file, and the runtime's own further rules.
    pub fn validate(&self) -> Result<(), String> {
        let vocabulary = runtime_slots(&self.runtime).ok_or_else(|| {
            format!(
                "runtime {:?} declares no component slots; the runtimes with slots are {}",
                self.runtime,
                RUNTIME_SLOTS
                    .iter()
                    .map(|entry| entry.runtime)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        match (vocabulary.recipe, self.recipe.as_deref()) {
            (RecipeRule::Required, None) => {
                return Err(format!(
                    "a {} declaration names the recipe the model follows",
                    vocabulary.label
                ))
            }
            (RecipeRule::Absent, Some(_)) => {
                return Err(format!("{} declarations name no recipe", vocabulary.label))
            }
            (_, Some(recipe)) => recipe_id(recipe)?,
            (_, None) => {}
        }
        // Slots are distinct and from the vocabulary, so the vocabulary bounds
        // how many a declaration fills.
        if self.slots.is_empty() {
            return Err("a declaration fills at least one slot".to_string());
        }
        let mut seen = HashSet::new();
        let mut options: HashMap<&str, &str> = HashMap::new();
        for slot in &self.slots {
            let Some(spec) = vocabulary.slot(&slot.slot) else {
                return Err(format!(
                    "slot {:?} is not a {} component slot",
                    slot.slot, vocabulary.label
                ));
            };
            if !seen.insert(slot.slot.as_str()) {
                return Err(format!("slot {:?} is filled more than once", slot.slot));
            }
            if let Some(option) = spec.option {
                if let Some(other) = options.insert(option, spec.id) {
                    return Err(format!(
                        "slots {other} and {} are one {} component (both load {option}); \
                         fill one of them",
                        spec.id, vocabulary.label
                    ));
                }
            }
            if let Some(model_id) = &slot.model_id {
                relative_path("model_id", model_id)?;
            }
            relative_path("file", &slot.file)?;
        }
        if let Some(missing) = vocabulary
            .slots
            .iter()
            .find(|slot| slot.required && !seen.contains(slot.id))
        {
            return Err(format!(
                "a {} declaration fills the {} slot",
                vocabulary.label, missing.id
            ));
        }
        match vocabulary.extra {
            Some(extra) => extra(self),
            None => Ok(()),
        }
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

    /// The launch arguments that load the resolved files: each slot's option
    /// and path, in declaration order. Refused for a slot its runtime loads
    /// without an option.
    pub fn launch_args(&self, resolved: &[ResolvedComponent]) -> Result<Vec<String>, String> {
        let vocabulary = runtime_slots(&self.runtime)
            .ok_or_else(|| format!("runtime {:?} declares no component slots", self.runtime))?;
        let mut args = Vec::with_capacity(resolved.len() * 2);
        for component in resolved {
            let option = vocabulary
                .slot(&component.slot)
                .and_then(|spec| spec.option)
                .ok_or_else(|| {
                    format!(
                        "slot {} has no {} launch option",
                        component.slot, vocabulary.label
                    )
                })?;
            args.push(option.to_string());
            args.push(component.path.to_string_lossy().into_owned());
        }
        Ok(args)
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
            recipe: Some("flux3-klein".into()),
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
    fn every_sd_cpp_slot_has_its_runtime_option() {
        for slot in SD_CPP_SLOTS {
            assert!(
                slot.option.is_some_and(|option| option.starts_with("--")),
                "{}",
                slot.id
            );
        }
    }

    #[test]
    fn alternative_names_of_one_component_are_filled_once() {
        let mut both = klein();
        both.slots.push(slot("tae", None, "tae.safetensors"));
        assert!(both.validate().is_ok());
        both.slots.push(slot("taesd", None, "taesd.safetensors"));
        let refusal = both.validate().unwrap_err();
        assert!(
            refusal.contains("tae and taesd") && refusal.contains("--tae"),
            "{refusal}"
        );
    }

    #[test]
    fn launch_arguments_follow_the_slot_options() {
        let components = klein();
        let resolved = vec![
            ResolvedComponent {
                slot: "diffusion_model".into(),
                path: "/m/a.gguf".into(),
                bytes: 1,
            },
            ResolvedComponent {
                slot: "taesd".into(),
                path: "/m/t.safetensors".into(),
                bytes: 1,
            },
        ];
        assert_eq!(
            components.launch_args(&resolved).unwrap(),
            [
                "--diffusion-model",
                "/m/a.gguf",
                "--tae",
                "/m/t.safetensors"
            ]
        );
    }

    #[test]
    fn malformed_records_are_refused_with_the_reason() {
        let mut record = klein();
        record.runtime = "torch".into();
        assert!(record
            .validate()
            .unwrap_err()
            .contains("runtimes with slots are sd-cpp"));
        let mut record = klein();
        record.recipe = None;
        assert!(record.validate().unwrap_err().contains("names the recipe"));
        let mut record = klein();
        record.recipe = Some("flux 3".into());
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
