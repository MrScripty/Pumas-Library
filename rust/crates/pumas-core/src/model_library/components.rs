//! Component declarations of multi-component models (ADR 0011, ADR 0012).
//!
//! A model whose runtime loads several files (the weights, a separate table,
//! a vision projector, or a diffusion model's text encoder and VAE) declares which
//! file fills each of its runtime's component slots. A slot's file lives in the
//! model's own package or in another library model's package, so a shared
//! component is stored once. The slot names are the runtime's own vocabulary,
//! which its plugin registers in [`RUNTIME_SLOTS`]; Pumas holds no per-model
//! rule about which files a model needs.
//!
//! The record is validated when it is set and resolved again at every launch:
//! the library may have moved or removed a package since. Every file must stay
//! inside its package after symlinks are resolved.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use super::part_files::PartKind;
use crate::models::RuntimeProviderId;

/// Which file fills each component slot of a model's runtime. Stored in the
/// model's metadata, so a record with fields a later version adds still
/// loads (this version drops them when it rewrites the record); a request
/// that sets one is read strictly ([`ModelComponents::from_request`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelComponents {
    /// The runtime whose slot vocabulary the declaration uses (`sd-cpp`,
    /// `strata`).
    pub runtime: String,
    /// The runtime's recipe the model follows, for runtimes that have recipes
    /// (a diffusion runtime's model family). Whether it is required, allowed
    /// or refused is the runtime's rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
    /// One entry per filled slot.
    pub slots: Vec<ComponentSlot>,
}

/// One filled component slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ComponentSlot {
    /// The runtime's slot id (`diffusion_model`, `vae`, `shard1`, `mmproj`).
    pub slot: String,
    /// The library model whose package holds the file; absent for the
    /// declaring model's own package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// The file, relative to that package.
    pub file: String,
}

impl ComponentSlot {
    /// Find this slot's file, as [`ModelComponents::resolve`] does for every
    /// slot. `root` is the canonical library root.
    pub(crate) fn resolve(
        &self,
        root: &Path,
        own_model_id: &str,
        payload_roots: &[PathBuf],
    ) -> Result<ResolvedComponent, String> {
        let Self { slot, file, .. } = self;
        let owner = self.model_id.as_deref().unwrap_or(own_model_id);
        let package_relative = relative_path("model_id", owner)?;
        let package = root
            .join(&package_relative)
            .canonicalize()
            .map_err(|_| format!("slot {slot}: library model {owner} is not in the library"))?;
        if !package.starts_with(root) || package == root {
            return Err(format!(
                "slot {slot}: library model {owner} resolves outside the library"
            ));
        }
        let path = package_file(&package, &relative_path("file", file)?, payload_roots)
            .map_err(|reason| format!("slot {slot}: {file} {reason} library model {owner}"))?;
        let metadata =
            std::fs::metadata(&path).map_err(|error| format!("slot {slot}: {file}: {error}"))?;
        if !metadata.is_file() {
            return Err(format!(
                "slot {slot}: {file} in library model {owner} is not a file"
            ));
        }
        Ok(ResolvedComponent {
            slot: slot.clone(),
            path,
            bytes: metadata.len(),
        })
    }
}

/// A slot whose file was found inside its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedComponent {
    pub slot: String,
    pub path: PathBuf,
    pub bytes: u64,
}

fn check_text(field: &str, value: &str) -> Result<(), String> {
    // No length bound of Pumas's own on a path or a model id: the request's
    // size is bounded where it is read, and the file system refuses a path
    // too long for it, with the reason, when the declaration is resolved.
    // (A recipe id is an identifier of the runtime's vocabulary, checked on
    // its own.)
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(format!(
            "{field} must not be empty or contain control characters"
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

/// One slot of a runtime's vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotSpec {
    pub id: &'static str,
    /// Every declaration for the runtime fills it.
    pub required: bool,
    /// The runtime's command-line option that loads the slot's file, for
    /// runtimes launched with one option per component. Slots that share an
    /// option are alternative names for one component: a declaration fills at
    /// most one of them.
    pub option: Option<&'static str>,
    /// The kinds of file the slot loads, compared with what a file's own
    /// header says it is.
    pub accepts: &'static [PartKind],
    /// What fills the slot, as people read it, with its article ("a VAE").
    pub what: &'static str,
    /// Which file of a split set the slot takes: the first, unless the
    /// runtime has a slot for a later one.
    pub shard: u32,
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
    /// The provider that serves models with this runtime.
    pub provider: RuntimeProviderId,
    /// Whether the runtime serves only declared models. One that finds a
    /// model's files itself uses a declaration for files kept elsewhere.
    pub needs_declaration: bool,
    /// Whether a slot takes a file that is one of a split set.
    pub loads_split_files: bool,
    /// The file extensions the runtime loads, in lower case.
    pub extensions: &'static [&'static str],
    pub recipe: RecipeRule,
    pub slots: &'static [SlotSpec],
    /// The runtime's own further rules, checked after the shared ones.
    pub extra: Option<ExtraRule>,
}

impl RuntimeSlots {
    pub fn slot(&self, id: &str) -> Option<&'static SlotSpec> {
        self.slots.iter().find(|slot| slot.id == id)
    }

    /// Whether `kind` is what this runtime loads as the model itself: what a
    /// slot every declaration fills takes, or an image or video model.
    pub(crate) fn loads_as_model(&self, kind: PartKind) -> bool {
        let mut required = self.slots.iter().filter(|slot| slot.required).peekable();
        if required.peek().is_some() {
            required.any(|slot| slot.accepts.contains(&kind))
        } else {
            matches!(kind, PartKind::Diffusion | PartKind::Checkpoint)
        }
    }

    /// Whether the runtime loads a file with this name's extension.
    pub(crate) fn loads_file(&self, file: &str) -> bool {
        file.rsplit_once('.').is_some_and(|(_, extension)| {
            self.extensions
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
    }
}

/// The runtimes that load multi-component models, with their vocabularies.
pub const RUNTIME_SLOTS: &[RuntimeSlots] = &[
    RuntimeSlots {
        runtime: crate::sd_cpp_distribution::COMPONENTS_RUNTIME,
        label: "stable-diffusion.cpp",
        provider: RuntimeProviderId::SdCpp,
        needs_declaration: true,
        loads_split_files: false,
        extensions: &["gguf", "safetensors", "sft", "ckpt", "pt", "pth", "json"],
        recipe: RecipeRule::Required,
        slots: crate::sd_cpp_distribution::COMPONENT_SLOTS,
        extra: Some(crate::sd_cpp_distribution::components_rule),
    },
    RuntimeSlots {
        runtime: crate::strata_distribution::COMPONENTS_RUNTIME,
        label: "Strata",
        provider: RuntimeProviderId::Strata,
        needs_declaration: false,
        loads_split_files: true,
        extensions: &["gguf"],
        recipe: RecipeRule::Absent,
        slots: crate::strata_distribution::COMPONENT_SLOTS,
        extra: None,
    },
];

/// The vocabulary of `runtime`, when a plugin registered one.
pub fn runtime_slots(runtime: &str) -> Option<&'static RuntimeSlots> {
    RUNTIME_SLOTS.iter().find(|entry| entry.runtime == runtime)
}

/// The strict form of a declaration in a request: an unknown field is a
/// mistake the caller hears about, not one silently dropped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestedComponents {
    runtime: String,
    #[serde(default)]
    recipe: Option<String>,
    slots: Vec<RequestedSlot>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestedSlot {
    slot: String,
    #[serde(default)]
    model_id: Option<String>,
    file: String,
}

impl ModelComponents {
    /// Read a declaration from a request, refusing fields it does not have.
    pub fn from_request(value: serde_json::Value) -> Result<Self, String> {
        let requested: RequestedComponents =
            serde_json::from_value(value).map_err(|error| format!("components: {error}"))?;
        Ok(Self {
            runtime: requested.runtime,
            recipe: requested.recipe,
            slots: requested
                .slots
                .into_iter()
                .map(|slot| ComponentSlot {
                    slot: slot.slot,
                    model_id: slot.model_id,
                    file: slot.file,
                })
                .collect(),
        })
    }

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
        self.validate_against(vocabulary)
    }

    /// Check the record against one runtime's vocabulary.
    fn validate_against(&self, vocabulary: &RuntimeSlots) -> Result<(), String> {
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
    /// symlinks are resolved, or a payload the library placed on one of its
    /// volumes that is online, whose payload folders are `payload_roots`
    /// (`ModelLibrary::online_volume_payload_roots`).
    pub fn resolve(
        &self,
        library_root: &Path,
        own_model_id: &str,
        payload_roots: &[PathBuf],
    ) -> Result<Vec<ResolvedComponent>, String> {
        self.validate()?;
        let root = library_root
            .canonicalize()
            .map_err(|error| format!("the library root cannot be read: {error}"))?;
        self.slots
            .iter()
            .map(|slot| slot.resolve(&root, own_model_id, payload_roots))
            .collect()
    }

    /// The launch arguments that load the resolved files: each slot's option
    /// and path, in declaration order. Refused for a slot its runtime loads
    /// without an option, or a path that is not Unicode.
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
            // As the child process takes it (no Windows verbatim prefix); a
            // path that is not Unicode cannot be passed on unchanged.
            let path = crate::platform::child_process_path(&component.path)
                .into_os_string()
                .into_string()
                .map_err(|path| {
                    format!(
                        "the {} file of slot {} is not a Unicode path: {}",
                        vocabulary.label,
                        component.slot,
                        std::path::Path::new(&path).display()
                    )
                })?;
            args.push(option.to_string());
            args.push(path);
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

/// The file at `relative` in the canonical `package`, resolved. A file the
/// library placed on another volume is a link out of the package by design
/// (the placed-payload convention of `volumes::placement`), and resolves to
/// its payload when that payload is on a library volume that is online
/// (`payload_roots`) and stays in its own payload folder; any other path
/// that leaves the package is refused. The error completes
/// "<file> ... library model <id>".
fn package_file(
    package: &Path,
    relative: &Path,
    payload_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let link = package.join(relative);
    let folder = link
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or_else(|| "is missing from".to_string())?;
    if !folder.starts_with(package) {
        return Err("resolves outside".into());
    }
    if let Some(placed) = super::volumes::placement::placed_payload(&link) {
        let away = || {
            format!(
                "is on library volume {}, which is not available, in",
                placed.volume_root.display()
            )
        };
        let on_volume = payload_roots.iter().any(|root| {
            super::volumes::placement::same_path(
                root,
                &super::volumes::placement::payloads_root(&placed.volume_root),
            )
        });
        if !on_volume {
            return Err(away());
        }
        let payload = placed.payload_dir().canonicalize().map_err(|_| away())?;
        let file = placed.path().canonicalize().map_err(|_| away())?;
        if !file.starts_with(&payload) {
            return Err("resolves outside its library volume payload, from".into());
        }
        return Ok(file);
    }
    let file = link
        .canonicalize()
        .map_err(|_| "is missing from".to_string())?;
    if !file.starts_with(package) {
        return Err("resolves outside".into());
    }
    Ok(file)
}

/// The component declaration recorded in a model's index metadata, when it
/// has a readable one.
pub fn declared_in(metadata: &serde_json::Value) -> Option<ModelComponents> {
    metadata
        .get("components")
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value(value.clone()).ok())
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

    const BASE: &str = "llm/qwen/flash";
    /// A vision projector another library model's package holds.
    const PROJECTOR: &str = "llm/qwen/vision-projector";

    fn declared() -> ModelComponents {
        ModelComponents {
            runtime: "strata".into(),
            recipe: None,
            slots: vec![
                slot("shard1", None, "Q4/model-00001-of-00002.gguf"),
                slot("mmproj", Some(PROJECTOR), "mmproj-F16.gguf"),
            ],
        }
    }

    fn library() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (dir, file) in [
            (BASE, "Q4/model-00001-of-00002.gguf"),
            (PROJECTOR, "mmproj-F16.gguf"),
        ] {
            let path = root.path().join(dir).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"weights").unwrap();
        }
        root
    }

    /// A vocabulary with two names for one component, as runtimes that load
    /// one option under several slot names have.
    const SHARED: &[SlotSpec] = &[
        SlotSpec {
            id: "main",
            required: true,
            option: Some("--model"),
            accepts: &[],
            what: "a file",
            shard: 1,
        },
        SlotSpec {
            id: "tae",
            required: false,
            option: Some("--tae"),
            accepts: &[],
            what: "a file",
            shard: 1,
        },
        SlotSpec {
            id: "taesd",
            required: false,
            option: Some("--tae"),
            accepts: &[],
            what: "a file",
            shard: 1,
        },
    ];

    #[test]
    fn a_declaration_resolves_its_own_and_referenced_files() {
        let root = library();
        let resolved = declared().resolve(root.path(), BASE, &[]).unwrap();
        let slots: Vec<_> = resolved.iter().map(|c| c.slot.as_str()).collect();
        assert_eq!(slots, ["shard1", "mmproj"]);
        assert!(resolved[1]
            .path
            .ends_with("llm/qwen/vision-projector/mmproj-F16.gguf"));
        assert_eq!(resolved[0].bytes, 7);
        assert_eq!(declared().referenced_models(), [PROJECTOR]);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_placed_on_another_library_volume_resolves_to_its_payload() {
        let root = library();
        let volume = tempfile::tempdir().unwrap();
        let payload = volume
            .path()
            .join(".pumas-volume/payloads/5f0e2b8c-3d5a-4c1e-9f7b-2a6d8e4c1b3a/Q4");
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join("model-00001-of-00002.gguf"), b"placed").unwrap();
        let link = root.path().join(BASE).join("Q4/model-00001-of-00002.gguf");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(payload.join("model-00001-of-00002.gguf"), &link).unwrap();
        let online = [crate::model_library::volumes::placement::payloads_root(
            volume.path(),
        )];
        let resolved = declared().resolve(root.path(), BASE, &online).unwrap();
        assert_eq!(resolved[0].bytes, 6);
        assert!(resolved[0]
            .path
            .starts_with(volume.path().canonicalize().unwrap()));

        // The same link into a folder that is no library volume is refused.
        let refusal = declared().resolve(root.path(), BASE, &[]).unwrap_err();
        assert!(refusal.contains("is on library volume"), "{refusal}");

        // A payload whose file leads out of its own payload folder is refused.
        let outside = volume.path().join("outside.gguf");
        std::fs::write(&outside, b"x").unwrap();
        std::fs::remove_file(payload.join("model-00001-of-00002.gguf")).unwrap();
        std::os::unix::fs::symlink(&outside, payload.join("model-00001-of-00002.gguf")).unwrap();
        let refusal = declared().resolve(root.path(), BASE, &online).unwrap_err();
        assert!(
            refusal.contains("outside its library volume payload"),
            "{refusal}"
        );

        // The volume is away: the reason names it.
        std::fs::remove_dir_all(volume.path().join(".pumas-volume")).unwrap();
        let refusal = declared().resolve(root.path(), BASE, &online).unwrap_err();
        assert!(refusal.contains("is on library volume"), "{refusal}");

        // Any other link out of the package is refused.
        let elsewhere = volume.path().join("elsewhere.gguf");
        std::fs::write(&elsewhere, b"x").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let refusal = declared().resolve(root.path(), BASE, &[]).unwrap_err();
        assert!(
            refusal.contains("resolves outside library model"),
            "{refusal}"
        );
    }

    #[test]
    fn every_registered_slot_option_is_a_long_option() {
        for vocabulary in RUNTIME_SLOTS {
            for slot in vocabulary.slots {
                assert!(
                    slot.option.is_none_or(|option| option.starts_with("--")),
                    "{} {}",
                    vocabulary.runtime,
                    slot.id
                );
            }
        }
    }

    #[test]
    fn alternative_names_of_one_component_are_filled_once() {
        let vocabulary = RuntimeSlots {
            runtime: "test",
            label: "Test",
            provider: RuntimeProviderId::SdCpp,
            needs_declaration: true,
            loads_split_files: false,
            extensions: &["gguf"],
            recipe: RecipeRule::Absent,
            slots: SHARED,
            extra: None,
        };
        let mut both = ModelComponents {
            runtime: "test".into(),
            recipe: None,
            slots: vec![slot("main", None, "m.gguf"), slot("tae", None, "t.gguf")],
        };
        assert!(both.validate_against(&vocabulary).is_ok());
        both.slots.push(slot("taesd", None, "taesd.safetensors"));
        let refusal = both.validate_against(&vocabulary).unwrap_err();
        assert!(
            refusal.contains("tae and taesd") && refusal.contains("--tae"),
            "{refusal}"
        );
    }

    #[test]
    fn a_slot_its_runtime_loads_without_an_option_has_no_launch_argument() {
        // Strata takes its files by role (`--gguf-file shard1=PATH`), not one
        // option per slot.
        let resolved = vec![ResolvedComponent {
            slot: "shard1".into(),
            path: "/m/a.gguf".into(),
            bytes: 1,
        }];
        let refusal = declared().launch_args(&resolved).unwrap_err();
        assert!(refusal.contains("no Strata launch option"), "{refusal}");
    }

    #[test]
    fn malformed_records_are_refused_with_the_reason() {
        let mut record = declared();
        record.runtime = "torch".into();
        assert!(record
            .validate()
            .unwrap_err()
            .contains("runtimes with slots are sd-cpp, strata"));
        let mut record = declared();
        record.recipe = Some("flux3-klein".into());
        assert!(record.validate().unwrap_err().contains("name no recipe"));
        let mut record = declared();
        record.slots.push(slot("shard1", None, "other.gguf"));
        assert!(record.validate().unwrap_err().contains("more than once"));
        let mut record = declared();
        record.slots[1].slot = "loop_adapter".into();
        assert!(record
            .validate()
            .unwrap_err()
            .contains("not a Strata component slot"));
        let mut record = declared();
        record.slots.remove(0);
        assert!(record.validate().unwrap_err().contains("shard1 slot"));
        let mut record = declared();
        record.slots.clear();
        assert!(record.validate().unwrap_err().contains("at least one slot"));
        for bad in ["../x.gguf", "/etc/passwd", "a/../../b", "dir\\file", ""] {
            let mut record = declared();
            record.slots[0].file = bad.into();
            assert!(record.validate().is_err(), "{bad}");
        }
        let mut record = declared();
        record.slots[1].model_id = Some("../outside".into());
        assert!(record.validate().is_err());
        let refusal = ModelComponents::from_request(serde_json::json!({
            "runtime": "strata", "slots": [], "extra": 1
        }))
        .unwrap_err();
        assert!(refusal.contains("extra"), "{refusal}");
        assert!(ModelComponents::from_request(serde_json::json!({
            "runtime": "strata", "slots": [{"slot": "shard1", "file": "m.gguf", "x": 1}]
        }))
        .is_err());
        assert_eq!(
            ModelComponents::from_request(serde_json::to_value(declared()).unwrap()),
            Ok(declared())
        );
        // A stored record keeps loading when a later version adds a field.
        let stored: ModelComponents = serde_json::from_value(serde_json::json!({
            "runtime": "strata", "later": true,
            "slots": [{"slot": "shard1", "file": "m.gguf", "later": 1}]
        }))
        .unwrap();
        assert_eq!(stored.slots[0].file, "m.gguf");
    }

    #[test]
    fn missing_packages_and_files_are_named() {
        let root = library();
        let mut record = declared();
        record.slots[1].model_id = Some("llm/qwen/absent".into());
        let error = record.resolve(root.path(), BASE, &[]).unwrap_err();
        assert!(
            error.contains("mmproj") && error.contains("not in the library"),
            "{error}"
        );
        let mut record = declared();
        record.slots[1].file = "missing.gguf".into();
        let error = record.resolve(root.path(), BASE, &[]).unwrap_err();
        assert!(
            error.contains("missing from library model llm/qwen/vision-projector"),
            "{error}"
        );
        let mut record = declared();
        record.slots[0].file = "Q4".into();
        let error = record.resolve(root.path(), BASE, &[]).unwrap_err();
        assert!(error.contains("not a file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_package_is_refused() {
        let root = library();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.gguf"), b"x").unwrap();
        let base = root.path().join(BASE);
        std::os::unix::fs::symlink(outside.path().join("secret.gguf"), base.join("escape.gguf"))
            .unwrap();
        // A sibling package is outside the declaring package too.
        std::os::unix::fs::symlink(
            root.path().join(PROJECTOR).join("mmproj-F16.gguf"),
            base.join("sibling.gguf"),
        )
        .unwrap();
        for file in ["escape.gguf", "sibling.gguf"] {
            let mut record = declared();
            record.slots[0].file = file.into();
            let error = record.resolve(root.path(), BASE, &[]).unwrap_err();
            assert!(error.contains("outside library model"), "{file}: {error}");
        }
    }

    /// A stable-diffusion.cpp declaration: the diffusion model in its own
    /// package, the text encoder and VAE in packages other models share.
    fn klein() -> ModelComponents {
        ModelComponents {
            runtime: crate::sd_cpp_distribution::COMPONENTS_RUNTIME.into(),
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

    #[test]
    fn an_sd_cpp_declaration_resolves_and_launches_by_slot_option() {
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
            std::fs::write(path, b"weights").unwrap();
        }
        let resolved = klein()
            .resolve(root.path(), "diffusion/flux3/klein", &[])
            .unwrap();
        let slots: Vec<_> = resolved.iter().map(|c| c.slot.as_str()).collect();
        assert_eq!(slots, ["diffusion_model", "llm", "vae"]);
        assert_eq!(
            klein().referenced_models(),
            ["diffusion/flux2/vae", "vlm/qwen3vl/qwen3-vl-4b"]
        );
        let args = klein().launch_args(&resolved).unwrap();
        assert_eq!(args[0], "--diffusion-model");
        assert_eq!(args[2], "--llm");
        assert_eq!(args[4], "--vae");
        // By path components: Windows paths use `\` separators.
        assert!(
            std::path::Path::new(&args[5]).ends_with(std::path::Path::new(
                "split_files/vae/flux2-vae.safetensors"
            )),
            "{}",
            args[5]
        );

        // tae and taesd are two names for one sd-server option.
        let mut both = klein();
        both.slots.push(slot("tae", None, "tae.safetensors"));
        assert!(both.validate().is_ok());
        both.slots.push(slot("taesd", None, "taesd.safetensors"));
        assert!(both.validate().unwrap_err().contains("tae and taesd"));
    }

    #[cfg(unix)]
    #[test]
    fn a_component_path_that_is_not_unicode_is_refused_by_slot() {
        use std::os::unix::ffi::OsStrExt;
        let resolved = [ResolvedComponent {
            slot: "diffusion_model".into(),
            path: std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"/library/\xffklein.gguf")),
            bytes: 1,
        }];
        let refusal = klein().launch_args(&resolved).unwrap_err();
        assert!(refusal.contains("slot diffusion_model"), "{refusal}");
        assert!(refusal.contains("not a Unicode path"), "{refusal}");
    }

    #[test]
    fn malformed_sd_cpp_records_are_refused_with_the_reason() {
        let mut record = klein();
        record.recipe = None;
        assert!(record.validate().unwrap_err().contains("names the recipe"));
        let mut record = klein();
        record.recipe = Some("flux 3".into());
        assert!(record.validate().unwrap_err().contains("recipe"));
        let mut record = klein();
        record.slots[1].slot = "ip_adapter".into();
        assert!(record
            .validate()
            .unwrap_err()
            .contains("not a stable-diffusion.cpp"));
        let mut record = klein();
        record.slots.remove(0);
        assert!(record.validate().unwrap_err().contains("diffusion_model"));
    }

    #[test]
    fn a_recorded_declaration_is_read_from_the_metadata() {
        let metadata = serde_json::json!({ "components": declared() });
        assert_eq!(declared_in(&metadata), Some(declared()));
        assert_eq!(
            declared_in(&serde_json::json!({ "components": null })),
            None
        );
    }
}
