//! Which parts a multi-part model's runtime needs, what is connected, and
//! which library files could fill each part (ADR 0011, ADR 0012).
//!
//! The parts are the runtime's own: its recipe catalog where it has one, else
//! its component slots ([`super::components::RUNTIME_SLOTS`]). What a file is
//! comes from its header ([`super::part_files`]). The two are compared here,
//! and every answer carries its reason. A file Pumas cannot place is offered
//! as unconfirmed, never hidden, and nothing is decided by a model's name in
//! a table: names are compared with the label the runtime gives its part.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::components::{ComponentSlot, ModelComponents, RecipeRule, RuntimeSlots, SlotSpec};
use super::part_files::{PartFileFacts, PartKind};
use crate::models::RuntimeProviderId;

// ------------------------------------------------------------ the answer

/// The parts of one library model, for every runtime that loads it from
/// several files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelParts {
    pub model_id: String,
    /// One entry per runtime that takes parts for this model; empty when
    /// none does, with `reason` saying why.
    pub runtimes: Vec<RuntimeParts>,
    /// The library files the candidates refer to, by index; empty when the
    /// question left them out.
    pub files: Vec<PartFile>,
    /// Why no runtime takes parts for this model.
    pub reason: Option<String>,
}

/// Where a model stands with one runtime's parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PartsState {
    /// Every needed part is connected and its file is there.
    Ready,
    /// The runtime can serve the model as it is; a part may still be added.
    Optional,
    /// Nothing is connected, or a needed part is not.
    Incomplete,
    /// A connected file is gone, or the runtime takes no such part.
    Invalid,
    /// What the runtime needs could not be read.
    Unknown,
}

/// One runtime's parts for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RuntimeParts {
    /// The `runtime` value of a declaration (`sd-cpp`, `strata`).
    pub runtime: String,
    /// The provider that serves the model with these parts.
    pub provider: RuntimeProviderId,
    pub label: String,
    pub state: PartsState,
    pub reason: String,
    /// Whether the runtime follows a recipe, which decides the parts.
    pub has_recipes: bool,
    /// The recipes the model may follow, the confirmed ones first.
    pub recipes: Vec<RecipeOption>,
    /// The recipe `parts` belongs to: the one asked for, else the connected
    /// one, else the only confirmed one.
    pub recipe: Option<String>,
    pub parts: Vec<ModelPart>,
    /// The saved declaration, when it is for this runtime.
    pub connected: Option<ModelComponents>,
    /// Another runtime whose saved parts connecting these replaces: a model
    /// keeps one declaration.
    pub replaces: Option<String>,
}

/// A recipe of the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RecipeOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Whether the model's own files name this recipe's model as their source.
    pub confirmed: bool,
    pub reason: String,
}

/// Whether the runtime needs a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PartNeed {
    Required,
    /// One part of `alternatives` or this one is needed.
    OneOf,
    Optional,
    /// Connected, but the runtime takes no such part for this model.
    NotUsed,
}

/// One part of the model: a slot of the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelPart {
    /// The runtime's slot id, as a declaration names it.
    pub slot: String,
    /// The runtime's own name for the part.
    pub label: String,
    pub need: PartNeed,
    /// The other slots that satisfy the same need (`one_of`).
    pub alternatives: Vec<String>,
    /// What the runtime uses the part for, or how it is found when nothing
    /// is connected.
    pub note: Option<String>,
    pub connected: Option<ConnectedPart>,
    /// The library files that could fill it, best first; empty when the
    /// question left them out.
    pub candidates: Vec<PartCandidate>,
    /// The only confirmed file, as an index into `files`, when the part has
    /// no working connection. A person still confirms it.
    pub proposed: Option<u32>,
    /// What kind of file is missing, when no library file is known to fit.
    pub missing: Option<String>,
}

/// The file a saved declaration names for a part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ConnectedPart {
    /// The library model that holds the file; absent for the model's own.
    pub model_id: Option<String>,
    pub file: String,
    /// Whether the file is there and the recipe has this part.
    pub valid: bool,
    /// How well the file fits, when it could be read. A connected file that
    /// does not seem to fit is still used: the runtime decides.
    pub fit: Option<PartFit>,
    pub reason: String,
}

/// How well a file fits a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PartFit {
    /// The file says it is what the runtime asks for.
    Confirmed,
    /// The right kind of file, with evidence that it belongs, not proof.
    Likely,
    /// The right kind of file; nothing says whether it is the right one.
    Unconfirmed,
    /// Pumas cannot tell what the file holds.
    Unrecognized,
    /// The file says it is something else.
    Mismatch,
    /// The file cannot be used now, such as one on a library volume that is
    /// not connected.
    Unavailable,
}

/// A library file offered for a part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PartCandidate {
    /// Index into the answer's `files`.
    pub file: u32,
    pub fit: PartFit,
    pub reason: String,
}

/// A library file that could be a part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PartFile {
    /// The library model that holds the file; absent for the model's own, as
    /// a declaration records it.
    pub model_id: Option<String>,
    /// That model's name.
    pub model_name: String,
    /// The file, relative to its package.
    pub file: String,
    pub bytes: u64,
}

// ---------------------------------------------------- what is compared

/// A runtime's recipes, as the installed runtime declares them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecipeCatalog {
    pub recipes: Vec<PartsRecipe>,
    /// Why the recipes could not be read, when they could not.
    pub unavailable: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartsRecipe {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    /// The model the recipe is for, as the address the runtime gives.
    pub model_url: Option<String>,
    pub slots: Vec<PartsRecipeSlot>,
    /// Groups of slots, one of which must be filled.
    pub required_any: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartsRecipeSlot {
    pub id: String,
    pub label: Option<String>,
    pub required: bool,
}

/// A model file of the library with what its header says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LibraryFile {
    /// The library model that holds it.
    pub model_id: String,
    pub model_name: String,
    /// The Hugging Face repositories that model records as its source or base.
    pub repositories: Vec<String>,
    pub file: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// Position and size of its split set.
    pub shard: Option<(u32, u32)>,
    pub facts: PartFileFacts,
    /// Why it cannot be used now.
    pub unavailable: Option<String>,
}

/// A saved slot and whether its file resolves.
#[derive(Debug, Clone)]
pub(crate) struct SavedSlot {
    pub slot: ComponentSlot,
    pub problem: Option<String>,
}

/// Position and size of the split set a file name states
/// (`name-00001-of-00003.gguf`).
pub(crate) fn split_position(file: &str) -> Option<(u32, u32)> {
    let name = file.rsplit('/').next()?;
    let (stem, _) = name.rsplit_once('.')?;
    let (head, total) = stem.rsplit_once("-of-")?;
    let (_, index) = head.rsplit_once('-')?;
    if total.len() != 5 || index.len() != 5 {
        return None;
    }
    let (index, total) = (index.parse().ok()?, total.parse().ok()?);
    (total > 1 && index >= 1 && index <= total).then_some((index, total))
}

/// Everything one runtime's answer is computed from.
pub(crate) struct PartsQuestion<'a> {
    pub model_id: &'a str,
    pub vocabulary: &'a RuntimeSlots,
    /// The runtime's recipes; `None` for a runtime without recipes.
    pub catalog: Option<&'a RecipeCatalog>,
    /// The recipe the person chose.
    pub recipe: Option<&'a str>,
    pub files: &'a [LibraryFile],
    /// The saved declaration for this runtime, with each slot resolved.
    pub saved: Option<(&'a ModelComponents, Vec<SavedSlot>)>,
    /// The runtime of a saved declaration that is not this one's.
    pub replaces: Option<String>,
    /// Whether `files` is the whole library, so that what could fill a part
    /// is known; otherwise only where the model stands is answered.
    pub candidates: bool,
}

/// What a question about a model's parts covers.
#[derive(Debug, Clone, Copy)]
pub struct PartsScope<'a> {
    /// Only this runtime (`sd-cpp`, `strata`).
    pub runtime: Option<&'a str>,
    /// This recipe instead of the saved or confirmed one.
    pub recipe: Option<&'a str>,
    /// Whether to look through the library for files that could fill the
    /// parts. Without it only the model's own and connected files are read.
    pub candidates: bool,
}

impl Default for PartsScope<'_> {
    fn default() -> Self {
        Self {
            runtime: None,
            recipe: None,
            candidates: true,
        }
    }
}

/// Kinds whose files no other slot could load, so they are not offered there.
fn never_elsewhere(kind: Option<PartKind>) -> bool {
    matches!(kind, Some(PartKind::Lora | PartKind::Tokenizer))
}

fn main_kind(kind: Option<PartKind>) -> bool {
    matches!(kind, Some(PartKind::Diffusion | PartKind::Checkpoint))
}

/// What every part of one answer is compared with.
struct Asked<'a> {
    slots: Vec<AskedSlot>,
    recipe: Option<&'a PartsRecipe>,
    /// The model's files name the recipe's model, or the runtime has none.
    recipe_confirmed: bool,
    /// The embedding width of the language model the other parts go with.
    text_width: Option<u64>,
}

impl PartsQuestion<'_> {
    pub(crate) fn answer(&self) -> RuntimeParts {
        let (recipes, recipe) = self.recipes();
        let mut asked = Asked {
            slots: self.slots(recipe),
            recipe,
            recipe_confirmed: match recipe {
                Some(recipe) => recipes
                    .iter()
                    .any(|option| option.confirmed && option.id == recipe.id),
                None => self.catalog.is_none(),
            },
            text_width: None,
        };
        asked.text_width = self.text_width(&asked);
        let mut parts: Vec<ModelPart> = asked
            .slots
            .iter()
            .map(|slot| self.part(slot, &asked))
            .collect();
        parts.extend(self.unused_parts(&asked));
        let recipe_id = self.recipe_id(&recipes);
        let (state, reason) = self.state(&parts, &recipes, recipe_id.as_deref(), recipe);
        RuntimeParts {
            runtime: self.vocabulary.runtime.to_string(),
            provider: self.vocabulary.provider,
            label: self.vocabulary.label.to_string(),
            state,
            reason,
            has_recipes: self.catalog.is_some(),
            recipes,
            recipe: recipe_id,
            parts,
            connected: self.saved.as_ref().map(|(saved, _)| (*saved).clone()),
            replaces: self.replaces.clone(),
        }
    }

    fn own(&self) -> impl Iterator<Item = &LibraryFile> {
        self.files
            .iter()
            .filter(|file| file.model_id == self.model_id)
    }

    /// The recipe the answer is for, by id, whether or not the installed
    /// runtime has it.
    fn recipe_id(&self, options: &[RecipeOption]) -> Option<String> {
        self.catalog?;
        self.recipe
            .or_else(|| {
                self.saved
                    .as_ref()
                    .and_then(|(saved, _)| saved.recipe.as_deref())
            })
            .map(str::to_owned)
            .or_else(|| {
                let mut confirmed = options.iter().filter(|option| option.confirmed);
                match (confirmed.next(), confirmed.next()) {
                    (Some(only), None) => Some(only.id.clone()),
                    _ => None,
                }
            })
    }

    fn recipes(&self) -> (Vec<RecipeOption>, Option<&PartsRecipe>) {
        let Some(catalog) = self.catalog else {
            return (Vec::new(), None);
        };
        let mut sources: Vec<&str> = Vec::new();
        for file in self.own() {
            sources.extend(file.repositories.iter().map(String::as_str));
            if main_kind(file.facts.kind) {
                sources.extend(file.facts.repositories.iter().map(String::as_str));
            }
        }
        let mut options: Vec<RecipeOption> = catalog
            .recipes
            .iter()
            .map(|recipe| {
                let model = recipe
                    .model_url
                    .as_deref()
                    .and_then(super::source_identification::repo_id_from_reference);
                let named = model.filter(|model| {
                    sources
                        .iter()
                        .any(|source| source.eq_ignore_ascii_case(model))
                });
                RecipeOption {
                    id: recipe.id.clone(),
                    name: recipe.name.clone().unwrap_or_else(|| recipe.id.clone()),
                    description: recipe.description.clone().filter(|text| !text.is_empty()),
                    confirmed: named.is_some(),
                    reason: match named {
                        Some(model) => {
                            format!("This model names {model} as its source, as the recipe does.")
                        }
                        None => "Nothing in this model's files names this recipe.".to_string(),
                    },
                }
            })
            .collect();
        options.sort_by_key(|option| !option.confirmed);
        let selected = self.recipe_id(&options);
        let recipe = selected.and_then(|id| catalog.recipes.iter().find(|r| r.id == id));
        (options, recipe)
    }

    /// The slots to answer for: the recipe's, or the runtime's own when it
    /// has no recipes.
    fn slots(&self, recipe: Option<&PartsRecipe>) -> Vec<AskedSlot> {
        let group = |id: &str| -> Vec<String> {
            recipe
                .into_iter()
                .flat_map(|recipe| &recipe.required_any)
                .filter(|group| group.iter().any(|slot| slot == id))
                .flatten()
                .filter(|slot| slot.as_str() != id)
                .cloned()
                .collect()
        };
        match (self.catalog, recipe) {
            (Some(_), Some(recipe)) => {
                recipe
                    .slots
                    .iter()
                    .map(|slot| {
                        let alternatives = group(&slot.id);
                        AskedSlot {
                            spec: self.vocabulary.slot(&slot.id),
                            id: slot.id.clone(),
                            label: slot
                                .label
                                .clone()
                                .filter(|label| !label.is_empty())
                                .unwrap_or_else(|| slot.id.clone()),
                            need: if slot.required
                                || recipe.required_any.iter().any(
                                    |group| matches!(group.as_slice(), [only] if *only == slot.id),
                                ) {
                                PartNeed::Required
                            } else if alternatives.is_empty() {
                                PartNeed::Optional
                            } else {
                                PartNeed::OneOf
                            },
                            alternatives,
                            note: None,
                        }
                    })
                    .collect()
            }
            (Some(_), None) => Vec::new(),
            (None, _) => self
                .vocabulary
                .slots
                .iter()
                .map(|spec| self.runtime_slot(spec))
                .collect(),
        }
    }

    /// A slot of a runtime without recipes. A later file of a split set is
    /// needed only when the set has one and the model's folder does not.
    fn runtime_slot(&self, spec: &'static SlotSpec) -> AskedSlot {
        let mut note = None;
        let mut need = if spec.required {
            PartNeed::Required
        } else {
            PartNeed::Optional
        };
        if spec.shard > 1 {
            let set = self
                .own()
                .find_map(|file| file.shard.filter(|(index, _)| *index == 1));
            let own_later = self
                .own()
                .any(|file| file.shard.is_some_and(|(index, _)| index == spec.shard));
            match set {
                Some((_, total)) if total >= spec.shard && !own_later => {
                    need = PartNeed::Required;
                    note = Some(format!(
                        "The model is split into {total} files and its folder does not have \
                         file {}.",
                        spec.shard
                    ));
                }
                Some(_) => {
                    note = Some("The file in the model's own folder is used by itself.".into());
                }
                None => note = Some("Only a model split into several files has one.".into()),
            }
        } else if !spec.required {
            note = Some(format!("Used only when you connect {}.", spec.what));
        }
        AskedSlot {
            spec: Some(spec),
            id: spec.id.to_string(),
            label: sentence(bare(spec.what)),
            need,
            alternatives: Vec::new(),
            note,
        }
    }

    /// The saved file of a slot, as the library knows it.
    fn saved_file(&self, slot: &str) -> Option<&LibraryFile> {
        let (_, saved) = self.saved.as_ref()?;
        let saved = saved.iter().find(|saved| saved.slot.slot == slot)?;
        let owner = saved.slot.model_id.as_deref().unwrap_or(self.model_id);
        self.files
            .iter()
            .find(|file| file.model_id == owner && file.file == saved.slot.file)
    }

    /// The embedding width of the language model the other parts go with: the
    /// connected one, else the only confirmed one, when there is one.
    fn text_width(&self, asked: &Asked) -> Option<u64> {
        let slot = asked.slots.iter().find(|slot| {
            slot.spec.is_some_and(|spec| {
                spec.shard == 1 && spec.accepts.contains(&PartKind::LanguageModel)
            })
        })?;
        if let Some(file) = self.saved_file(&slot.id) {
            return file.facts.width;
        }
        let mut confirmed = self
            .files
            .iter()
            .filter(|file| self.fit(slot, asked, file).0 == PartFit::Confirmed);
        match (confirmed.next(), confirmed.next()) {
            (Some(only), None) => only.facts.width,
            _ => None,
        }
    }

    fn part(&self, slot: &AskedSlot, asked: &Asked) -> ModelPart {
        let mut candidates: Vec<PartCandidate> = Vec::new();
        if let Some(spec) = slot.spec.filter(|_| self.candidates) {
            for (index, file) in self.files.iter().enumerate() {
                if !self.vocabulary.loads_file(&file.file) {
                    continue;
                }
                let position = file.shard.map_or(1, |(position, _)| position);
                if position != spec.shard {
                    continue;
                }
                let accepted = file
                    .facts
                    .kind
                    .is_some_and(|kind| spec.accepts.contains(&kind));
                if !accepted
                    && (never_elsewhere(file.facts.kind)
                        || spec.accepts.contains(&PartKind::Tokenizer))
                {
                    continue;
                }
                let (fit, reason) = self.fit(slot, asked, file);
                candidates.push(PartCandidate {
                    file: u32::try_from(index).unwrap_or(u32::MAX),
                    fit,
                    reason,
                });
            }
        }
        candidates.sort_by_key(|candidate| {
            let file = &self.files[candidate.file as usize];
            (
                candidate.fit,
                file.model_id != self.model_id,
                file.file.to_lowercase(),
            )
        });
        let connected = self.connected(slot, asked);
        let mut confirmed = candidates
            .iter()
            .filter(|candidate| candidate.fit == PartFit::Confirmed);
        // A runtime finds the later files of a split set in the model's folder
        // itself, and some of its builds refuse to be handed one: it is
        // suggested only when the folder lacks it.
        let suggests =
            slot.need == PartNeed::Required || slot.spec.is_none_or(|spec| spec.shard == 1);
        let proposed = match (confirmed.next(), confirmed.next()) {
            (Some(only), None)
                if suggests && !connected.as_ref().is_some_and(|part| part.valid) =>
            {
                Some(only.file)
            }
            _ => None,
        };
        let offered = candidates
            .iter()
            .any(|candidate| candidate.fit <= PartFit::Unconfirmed);
        let missing = match slot.spec {
            None => Some(format!(
                "This version of Pumas cannot pass a {} file to {}.",
                slot.id, self.vocabulary.label
            )),
            Some(_)
                if !self.candidates
                    || offered
                    || connected.as_ref().is_some_and(|part| part.valid) =>
            {
                None
            }
            Some(spec) => Some(format!(
                "No file in the library is known to be {}{}. Add one to the library, then \
                 connect it here.",
                spec.what,
                if slot.label.eq_ignore_ascii_case(spec.id) || self.catalog.is_none() {
                    String::new()
                } else {
                    format!(" ({})", slot.label)
                }
            )),
        };
        ModelPart {
            slot: slot.id.clone(),
            label: slot.label.clone(),
            need: slot.need,
            alternatives: slot.alternatives.clone(),
            note: slot.note.clone(),
            connected,
            candidates,
            proposed,
            missing,
        }
    }

    fn connected(&self, slot: &AskedSlot, asked: &Asked) -> Option<ConnectedPart> {
        let (_, saved) = self.saved.as_ref()?;
        let saved = saved.iter().find(|saved| saved.slot.slot == slot.id)?;
        let (valid, fit, reason) = match &saved.problem {
            Some(problem) => (false, None, problem.clone()),
            None => match self.saved_file(&slot.id) {
                Some(file) => {
                    let (fit, reason) = self.fit(slot, asked, file);
                    (true, Some(fit), reason)
                }
                None => (true, None, "The file is in the library.".to_string()),
            },
        };
        Some(ConnectedPart {
            model_id: saved.slot.model_id.clone(),
            file: saved.slot.file.clone(),
            valid,
            fit,
            reason,
        })
    }

    /// Connected slots the chosen recipe does not have.
    fn unused_parts(&self, asked: &Asked) -> Vec<ModelPart> {
        let Some((_, saved)) = &self.saved else {
            return Vec::new();
        };
        // Without a recipe to compare with, every saved slot is shown as it is.
        saved
            .iter()
            .filter(|saved| !asked.slots.iter().any(|slot| slot.id == saved.slot.slot))
            .map(|saved| {
                let label = self
                    .vocabulary
                    .slot(&saved.slot.slot)
                    .map_or_else(|| saved.slot.slot.clone(), |spec| sentence(bare(spec.what)));
                let (need, valid, reason) = match (&saved.problem, asked.recipe) {
                    // Without a recipe nothing says that the part is not used.
                    (Some(problem), None) => (PartNeed::Optional, false, problem.clone()),
                    (Some(problem), Some(_)) => (PartNeed::NotUsed, false, problem.clone()),
                    (None, Some(recipe)) => (
                        PartNeed::NotUsed,
                        false,
                        format!("Recipe {} takes no {} part.", recipe.id, saved.slot.slot),
                    ),
                    (None, None) => (
                        PartNeed::Optional,
                        true,
                        "The file is in the library.".to_string(),
                    ),
                };
                ModelPart {
                    slot: saved.slot.slot.clone(),
                    label,
                    need,
                    alternatives: Vec::new(),
                    note: None,
                    connected: Some(ConnectedPart {
                        model_id: saved.slot.model_id.clone(),
                        file: saved.slot.file.clone(),
                        valid,
                        fit: None,
                        reason,
                    }),
                    candidates: Vec::new(),
                    proposed: None,
                    missing: None,
                }
            })
            .collect()
    }

    /// How well `file` fills `asked`, and why.
    fn fit(&self, slot: &AskedSlot, asked: &Asked, file: &LibraryFile) -> (PartFit, String) {
        let Some(spec) = slot.spec else {
            return (
                PartFit::Unrecognized,
                "Pumas does not know this part.".into(),
            );
        };
        if let Some(reason) = &file.unavailable {
            return (PartFit::Unavailable, reason.clone());
        }
        if spec.shard > 1 {
            return self.split_fit(file);
        }
        if let Some(reason) = &file.facts.unreadable {
            return (
                PartFit::Unrecognized,
                format!("Pumas cannot tell what this file holds: {reason}."),
            );
        }
        let Some(kind) = file.facts.kind else {
            return (
                PartFit::Unrecognized,
                "Pumas does not recognize what this file holds.".into(),
            );
        };
        if !spec.accepts.contains(&kind) {
            return (
                PartFit::Mismatch,
                format!("This is a file of another kind ({}).", kind.label()),
            );
        }
        let (fit, reason) = self.accepted_fit(slot, asked, file, kind);
        if let Some((_, total)) = file.shard {
            if !self.vocabulary.loads_split_files {
                return (
                    fit.max(PartFit::Unconfirmed),
                    format!(
                        "{reason} It is one of {total} files, and {} is given one file per part.",
                        self.vocabulary.label
                    ),
                );
            }
        }
        (fit, reason)
    }

    /// The fit of a later file of a split set, whose header need not say what
    /// the set holds: it belongs to the set its name states.
    fn split_fit(&self, file: &LibraryFile) -> (PartFit, String) {
        let set = |name: &str| {
            let name = name.rsplit('/').next().unwrap_or(name);
            let (head, total) = name.rsplit_once("-of-")?;
            let (base, _) = head.rsplit_once('-')?;
            Some((base.to_owned(), total.to_owned()))
        };
        let first = self
            .saved
            .as_ref()
            .and_then(|(saved, _)| saved.slots.iter().find(|slot| slot.slot == "shard1"))
            .map(|slot| slot.file.as_str())
            .or_else(|| {
                self.own()
                    .find(|own| own.shard.is_some_and(|(position, _)| position == 1))
                    .map(|own| own.file.as_str())
            });
        if first
            .and_then(set)
            .is_some_and(|first| set(&file.file) == Some(first))
        {
            return (
                PartFit::Confirmed,
                "It is named as the next file of this model's set.".into(),
            );
        }
        (
            PartFit::Unconfirmed,
            "It is named as a file of another set.".into(),
        )
    }

    /// The fit of a file of the right kind.
    fn accepted_fit(
        &self,
        slot: &AskedSlot,
        asked: &Asked,
        file: &LibraryFile,
        kind: PartKind,
    ) -> (PartFit, String) {
        let own = file.model_id == self.model_id;
        // Several parts of one kind (a high-noise and a low-noise model) need
        // a person to tell them apart.
        let position = |spec: Option<&SlotSpec>| spec.map_or(1, |spec| spec.shard);
        let single = asked
            .slots
            .iter()
            .filter(|other| other.spec.is_some_and(|spec| spec.accepts.contains(&kind)))
            .filter(|other| position(other.spec) == position(slot.spec))
            .count()
            == 1;
        let recipe_confirmed = asked.recipe_confirmed;
        let main =
            main_kind(Some(kind)) || (self.catalog.is_none() && slot.need == PartNeed::Required);
        if main {
            return match (own, single && recipe_confirmed) {
                (true, true) => (PartFit::Confirmed, "This model's own weights.".into()),
                (true, false) if single => (
                    PartFit::Likely,
                    "This model's own weights. Nothing confirms that they follow the chosen \
                     recipe."
                        .into(),
                ),
                (true, false) => (
                    PartFit::Likely,
                    "This model's own weights. The recipe takes more than one such file, so \
                     check which is which."
                        .into(),
                ),
                (false, _) => (
                    PartFit::Unconfirmed,
                    "The weights of another library model.".into(),
                ),
            };
        }
        let only_own = own
            && self
                .own()
                .filter(|other| {
                    other.facts.kind == Some(kind)
                        && other.shard.map_or(1, |(position, _)| position)
                            == slot.spec.map_or(1, |spec| spec.shard)
                })
                .count()
                == 1;
        let compared = match kind {
            // What the channels say stands, also for the model's own VAE.
            PartKind::Vae => match self.latent_fit(file) {
                Some(compared) => return compared,
                None => (PartFit::Unconfirmed, unknown_match(kind)),
            },
            PartKind::VisionProjector => projector_fit(asked.text_width, file),
            _ if self.catalog.is_some() => label_fit(&slot.label, slot.id.as_str(), file),
            _ => (PartFit::Unconfirmed, unknown_match(kind)),
        };
        if compared.0 == PartFit::Mismatch || compared.0 == PartFit::Confirmed {
            return compared;
        }
        // Neither a VAE nor its preview is picked over the other for a person.
        let decoder = matches!(kind, PartKind::Vae | PartKind::TinyVae);
        if only_own && single && recipe_confirmed && !decoder {
            return (
                PartFit::Confirmed,
                format!("This model's own {}.", kind.label()),
            );
        }
        if only_own {
            return (
                PartFit::Likely,
                format!("This model's own {}.", kind.label()),
            );
        }
        compared
    }

    /// Whether a VAE's latents have the channels the model's weights take:
    /// as they are, or packed two by two into four times as many. `None` when
    /// a header does not say.
    fn latent_fit(&self, file: &LibraryFile) -> Option<(PartFit, String)> {
        let main = self.own().find(|own| {
            own.facts.kind == Some(PartKind::Diffusion) && !own.facts.inputs.is_empty()
        });
        match (file.facts.width, main) {
            (Some(channels), Some(main)) => {
                let fits = [1, 4]
                    .iter()
                    .filter_map(|packed| channels.checked_mul(*packed))
                    .any(|taken| main.facts.inputs.contains(&taken));
                Some(if fits {
                    (
                        PartFit::Likely,
                        format!(
                            "Its {channels}-channel images match what this model takes. Its \
                             header does not say which model it was made for."
                        ),
                    )
                } else {
                    (
                        PartFit::Unconfirmed,
                        format!(
                            "Its {channels}-channel images do not obviously match what this \
                             model takes."
                        ),
                    )
                })
            }
            _ => None,
        }
    }

    fn state(
        &self,
        parts: &[ModelPart],
        recipes: &[RecipeOption],
        recipe_id: Option<&str>,
        recipe: Option<&PartsRecipe>,
    ) -> (PartsState, String) {
        let label = self.vocabulary.label;
        let connected = |slot: &str| {
            parts.iter().any(|part| {
                part.slot == slot && part.connected.as_ref().is_some_and(|part| part.valid)
            })
        };
        let broken: Vec<&ModelPart> = parts
            .iter()
            .filter(|part| part.connected.as_ref().is_some_and(|part| !part.valid))
            .collect();
        if let Some(first) = broken.first() {
            let reason = first
                .connected
                .as_ref()
                .map(|part| part.reason.clone())
                .unwrap_or_default();
            return (
                PartsState::Invalid,
                format!("{} needs another file: {reason}", first.label),
            );
        }
        if self.vocabulary.recipe == RecipeRule::Required {
            let unavailable = self
                .catalog
                .and_then(|catalog| catalog.unavailable.as_deref());
            if let Some(reason) = unavailable {
                let checked = if self.saved.is_some() {
                    "The connected files are in the library, but whether they are all it needs \
                     could not be checked. "
                } else {
                    ""
                };
                return (
                    PartsState::Unknown,
                    format!("{checked}What {label} needs could not be read: {reason}"),
                );
            }
            let Some(recipe) = recipe_id else {
                let confirmed = recipes.iter().filter(|option| option.confirmed).count();
                return (
                    PartsState::Incomplete,
                    if confirmed > 1 {
                        format!(
                            "{confirmed} of {label}'s recipes are for this model. Choose the \
                             one to use."
                        )
                    } else {
                        format!(
                            "Choose the {label} recipe this model follows. Nothing in its \
                             files names one."
                        )
                    },
                );
            };
            if !recipes.iter().any(|option| option.id == recipe) {
                return (
                    PartsState::Invalid,
                    format!("The installed {label} has no recipe {recipe}. Choose another."),
                );
            }
        }
        let mut open: Vec<String> = parts
            .iter()
            .filter(|part| part.need == PartNeed::Required && !connected(&part.slot))
            .map(|part| part.label.clone())
            .collect();
        // Each group is checked by itself, as serving checks it.
        for group in recipe.into_iter().flat_map(|recipe| &recipe.required_any) {
            if group.len() > 1 && !group.iter().any(|slot| connected(slot)) {
                let labels: Vec<&str> = group
                    .iter()
                    .map(|slot| {
                        parts
                            .iter()
                            .find(|part| part.slot == *slot)
                            .map_or(slot.as_str(), |part| part.label.as_str())
                    })
                    .collect();
                open.push(labels.join(" or "));
            }
        }
        if !self.vocabulary.needs_declaration && self.saved.is_none() {
            // The runtime finds the model's own files, so only a part that is
            // not among them is open.
            open = parts
                .iter()
                .filter(|part| part.need == PartNeed::Required)
                .filter(|part| {
                    self.vocabulary
                        .slot(&part.slot)
                        .is_some_and(|s| !s.required)
                })
                .map(|part| part.label.clone())
                .collect();
            if open.is_empty() {
                return (
                    PartsState::Optional,
                    format!(
                        "{label} finds this model's own files. Connect a part to add one it \
                         keeps elsewhere."
                    ),
                );
            }
        }
        if open.is_empty() {
            // A header can be read wrongly, so a doubtful file is pointed out
            // and the runtime decides.
            let doubtful = parts.iter().find_map(|part| {
                let connected = part.connected.as_ref()?;
                (connected.fit == Some(PartFit::Mismatch)).then_some((part, connected))
            });
            return (
                PartsState::Ready,
                match doubtful {
                    Some((part, connected)) => format!(
                        "Every part is connected, but {} may be the wrong file. {}",
                        part.label, connected.reason
                    ),
                    None => format!("{label} has every part it needs."),
                },
            );
        }
        let how = if self.saved.is_none() {
            format!("{label} loads this model from several files.")
        } else {
            format!("{label} needs another file.")
        };
        (
            PartsState::Incomplete,
            format!("{how} To connect: {}.", open.join(", ")),
        )
    }
}

/// A slot as this answer asks for it.
struct AskedSlot {
    id: String,
    label: String,
    need: PartNeed,
    alternatives: Vec<String>,
    note: Option<String>,
    /// Pumas's vocabulary for the slot; absent for one a newer runtime added.
    spec: Option<&'static SlotSpec>,
}

fn unknown_match(kind: PartKind) -> String {
    format!(
        "This is a {}. Nothing says whether it is the right one.",
        kind.label()
    )
}

fn bare(what: &str) -> &str {
    what.split_once(' ').map_or(what, |(_, rest)| rest)
}

/// `text` with its first letter in upper case.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// A vision projector feeds a language model of its own output width.
fn projector_fit(text_width: Option<u64>, file: &LibraryFile) -> (PartFit, String) {
    match (text_width, file.facts.width) {
        (Some(text), Some(projector)) if text == projector => (
            PartFit::Likely,
            format!("Its width ({projector}) matches the language model's."),
        ),
        (Some(text), Some(projector)) => (
            PartFit::Mismatch,
            format!("Its width ({projector}) differs from the language model's ({text})."),
        ),
        _ => (
            PartFit::Unconfirmed,
            unknown_match(PartKind::VisionProjector),
        ),
    }
}

/// Words of a runtime's label that name the part, not the model.
const PART_WORDS: &[&str] = &["text", "encoder", "tokenizer", "json", "vae"];

/// A name as words and numbers: `Qwen3VL-4B` is `qwen 3 vl 4 b`. A decimal
/// stays one number.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut last = None;
    let letters: Vec<char> = name.to_lowercase().chars().collect();
    for (index, letter) in letters.iter().enumerate() {
        let decimal_point = *letter == '.'
            && last == Some(true)
            && letters.get(index + 1).is_some_and(char::is_ascii_digit);
        let numeric = letter.is_ascii_digit() || decimal_point;
        if !letter.is_alphanumeric() && !decimal_point {
            last = None;
            continue;
        }
        match words.last_mut() {
            Some(word) if last == Some(numeric) => word.push(*letter),
            _ => words.push(letter.to_string()),
        }
        last = Some(numeric);
    }
    words
}

/// The parameter counts a name states (`4B`, `0.6B`), in billions.
fn sizes(words: &[String]) -> Vec<f64> {
    words
        .windows(2)
        .filter(|pair| pair[1] == "b")
        .filter_map(|pair| pair[0].parse().ok())
        .collect()
}

fn within(needle: &[String], hay: &[String]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|window| window == needle)
}

/// Compare the names a file, and then its package, declare with the
/// runtime's label for the part.
fn label_fit(label: &str, slot: &str, file: &LibraryFile) -> (PartFit, String) {
    let asked: Vec<String> = words(label)
        .into_iter()
        .filter(|word| !PART_WORDS.contains(&word.as_str()))
        .collect();
    let declared = file.facts.names.first();
    if let (Some(name), Some(size)) = (declared, &file.facts.size_label) {
        let label_sizes = sizes(&asked);
        // The first count of a label such as `30B-A3B` is the model's.
        if let Some(size_number) = sizes(&words(size)).first() {
            let same = |other: &f64| (other - size_number).abs() <= size_number * 0.1;
            if !label_sizes.is_empty() && !label_sizes.iter().any(same) {
                return (
                    PartFit::Mismatch,
                    format!("It says it is {name}; this part is {label}."),
                );
            }
        }
        if !label_sizes.is_empty() && words(name) == asked {
            return (
                PartFit::Confirmed,
                format!("It says it is {name}, as this part asks for."),
            );
        }
    }
    let mentions = |name: &String| {
        let name = words(name);
        within(&asked, &name) || (!sizes(&name).is_empty() && within(&name, &asked))
    };
    if let Some(name) = file.facts.names.iter().find(|name| mentions(name)) {
        return (
            PartFit::Likely,
            format!("It says it is {name}; this part is {label}."),
        );
    }
    let stem = file.file.rsplit('/').next().unwrap_or(&file.file);
    let packaged = file
        .repositories
        .iter()
        .chain([&file.model_name])
        .map(String::as_str)
        .chain([stem])
        .find(|name| within(&asked, &words(name)) || within(&words(slot), &words(name)));
    if let Some(name) = packaged {
        return (
            PartFit::Likely,
            format!("Its name ({name}) matches this part. The file itself does not say."),
        );
    }
    match declared {
        Some(name) => (
            PartFit::Unconfirmed,
            format!("It says it is {name}; this part is {label}."),
        ),
        None => (
            PartFit::Unconfirmed,
            unknown_match(file.facts.kind.unwrap_or(PartKind::LanguageModel)),
        ),
    }
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
