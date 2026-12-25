use super::*;
use crate::model_library::components::runtime_slots;

const MODEL: &str = "diffusion/flux/image-klein";
const ENCODER: &str = "vlm/qwen/encoder";
const VAE: &str = "diffusion/flux2/vae";

fn file(model_id: &str, file: &str, facts: PartFileFacts) -> LibraryFile {
    LibraryFile {
        model_id: model_id.into(),
        model_name: model_id.rsplit('/').next().unwrap().into(),
        file: file.into(),
        shard: split_position(file),
        bytes: 1,
        facts,
        ..Default::default()
    }
}

fn of(kind: PartKind, width: Option<u64>) -> PartFileFacts {
    PartFileFacts {
        kind: Some(kind),
        width,
        ..Default::default()
    }
}

fn named(kind: PartKind, name: &str, size: &str, width: u64) -> PartFileFacts {
    PartFileFacts {
        names: vec![format!("{name} {size}")],
        size_label: Some(size.into()),
        ..of(kind, Some(width))
    }
}

fn weights() -> LibraryFile {
    let mut weights = file(
        MODEL,
        "klein-Q8_0.gguf",
        PartFileFacts {
            inputs: [128, 20480].into(),
            ..of(PartKind::Diffusion, None)
        },
    );
    weights.repositories = vec!["maker/Image-Klein".into()];
    weights
}

fn library() -> Vec<LibraryFile> {
    vec![
        weights(),
        file(
            ENCODER,
            "encoder-4b.gguf",
            named(PartKind::LanguageModel, "Qwen3-VL", "4B", 2560),
        ),
        file(
            "llm/qwen/other",
            "other-8b.gguf",
            named(PartKind::LanguageModel, "Qwen3-VL", "8B", 4096),
        ),
        file(VAE, "vae.safetensors", of(PartKind::Vae, Some(32))),
        file(
            "diffusion/old/vae",
            "old.safetensors",
            of(PartKind::Vae, Some(16)),
        ),
        file("diffusion/odd/one", "odd.safetensors", Default::default()),
    ]
}

fn slot(id: &str, label: &str, required: bool) -> PartsRecipeSlot {
    PartsRecipeSlot {
        id: id.into(),
        label: Some(label.into()),
        required,
    }
}

fn catalog() -> RecipeCatalog {
    let recipe = |id: &str, model: &str| PartsRecipe {
        id: id.into(),
        name: Some(id.to_uppercase()),
        model_url: Some(format!("https://huggingface.co/{model}")),
        slots: vec![
            slot("diffusion_model", "Diffusion model", true),
            slot("llm", "Qwen 3 VL 4B Text Encoder", true),
            slot("vae", "VAE", false),
            slot("tae", "TAE", false),
        ],
        required_any: vec![vec!["vae".into(), "tae".into()]],
        ..Default::default()
    };
    RecipeCatalog {
        recipes: vec![
            recipe("another", "maker/another"),
            recipe("klein", "Maker/image-klein"),
        ],
        unavailable: None,
    }
}

fn ask(
    files: &[LibraryFile],
    catalog: &RecipeCatalog,
    recipe: Option<&str>,
    saved: Option<(&ModelComponents, Vec<SavedSlot>)>,
) -> RuntimeParts {
    PartsQuestion {
        model_id: MODEL,
        vocabulary: runtime_slots("sd-cpp").unwrap(),
        catalog: Some(catalog),
        recipe,
        files,
        saved,
        replaces: None,
        candidates: true,
    }
    .answer()
}

fn part<'a>(parts: &'a RuntimeParts, slot: &str) -> &'a ModelPart {
    parts.parts.iter().find(|part| part.slot == slot).unwrap()
}

fn fit_of(part: &ModelPart, file: u32) -> PartFit {
    part.candidates
        .iter()
        .find(|candidate| candidate.file == file)
        .unwrap()
        .fit
}

fn declared(slots: &[(&str, Option<&str>, &str)], recipe: &str) -> ModelComponents {
    ModelComponents {
        runtime: "sd-cpp".into(),
        recipe: Some(recipe.into()),
        slots: slots
            .iter()
            .map(|(slot, model_id, file)| ComponentSlot {
                slot: slot.to_string(),
                model_id: model_id.map(Into::into),
                file: file.to_string(),
            })
            .collect(),
    }
}

fn resolved(components: &ModelComponents, broken: Option<(&str, &str)>) -> Vec<SavedSlot> {
    components
        .slots
        .iter()
        .map(|slot| SavedSlot {
            slot: slot.clone(),
            problem: broken
                .filter(|(name, _)| *name == slot.slot)
                .map(|(_, reason)| reason.into()),
        })
        .collect()
}

#[test]
fn the_recipe_and_its_parts_follow_what_the_files_say() {
    let answer = ask(&library(), &catalog(), None, None);
    assert_eq!(answer.recipe.as_deref(), Some("klein"));
    assert_eq!(answer.recipes[0].id, "klein");
    assert!(answer.recipes[0].confirmed && !answer.recipes[1].confirmed);
    assert_eq!(answer.state, PartsState::Incomplete);
    assert!(answer.reason.contains("VAE or TAE"), "{}", answer.reason);

    let diffusion = part(&answer, "diffusion_model");
    assert_eq!(diffusion.need, PartNeed::Required);
    assert_eq!(diffusion.proposed, Some(0));

    let encoder = part(&answer, "llm");
    assert_eq!(encoder.proposed, Some(1));
    assert_eq!(fit_of(encoder, 2), PartFit::Mismatch);
    assert_eq!(fit_of(encoder, 3), PartFit::Mismatch);
    // A file nothing is known about is offered, not hidden.
    assert_eq!(fit_of(encoder, 5), PartFit::Unrecognized);

    // Matching shapes are evidence, not proof, so a VAE is never proposed.
    let vae = part(&answer, "vae");
    assert_eq!(vae.need, PartNeed::OneOf);
    assert_eq!(vae.alternatives, ["tae"]);
    assert_eq!(vae.candidates[0].file, 3);
    assert_eq!(vae.candidates[0].fit, PartFit::Likely);
    assert_eq!(fit_of(vae, 4), PartFit::Unconfirmed);
    assert_eq!(vae.proposed, None);

    let preview = part(&answer, "tae");
    let missing = preview.missing.as_deref().unwrap();
    assert!(missing.contains("preview VAE"), "{missing}");
    assert!(answer
        .parts
        .iter()
        .flat_map(|part| &part.candidates)
        .all(|candidate| !candidate.reason.is_empty()));
}

#[test]
fn two_confirmed_files_leave_the_choice_to_the_person() {
    let mut files = library();
    files.push(file(
        "vlm/qwen/again",
        "encoder-4b-Q4.gguf",
        named(PartKind::LanguageModel, "qwen3vl", "4B", 2560),
    ));
    let answer = ask(&files, &catalog(), None, None);
    let encoder = part(&answer, "llm");
    assert_eq!(fit_of(encoder, 6), PartFit::Confirmed);
    assert_eq!(encoder.proposed, None);
}

#[test]
fn a_model_no_recipe_names_asks_for_the_recipe() {
    let mut files = library();
    files[0].repositories.clear();
    let answer = ask(&files, &catalog(), None, None);
    assert_eq!(answer.recipe, None);
    assert_eq!(answer.state, PartsState::Incomplete);
    assert!(answer.reason.contains("Choose"), "{}", answer.reason);

    // Its own weights are then likely, not confirmed, for a chosen recipe.
    let answer = ask(&files, &catalog(), Some("another"), None);
    let diffusion = part(&answer, "diffusion_model");
    assert_eq!(diffusion.candidates[0].fit, PartFit::Likely);
    assert_eq!(diffusion.proposed, None);
}

#[test]
fn a_saved_declaration_is_ready_until_a_file_goes_missing() {
    let saved = declared(
        &[
            ("diffusion_model", None, "klein-Q8_0.gguf"),
            ("llm", Some(ENCODER), "encoder-4b.gguf"),
            ("vae", Some(VAE), "vae.safetensors"),
        ],
        "klein",
    );
    let answer = ask(
        &library(),
        &catalog(),
        None,
        Some((&saved, resolved(&saved, None))),
    );
    assert_eq!(answer.state, PartsState::Ready, "{}", answer.reason);
    assert!(part(&answer, "vae").connected.as_ref().unwrap().valid);

    let gone = resolved(&saved, Some(("vae", "vae.safetensors is missing.")));
    let answer = ask(&library(), &catalog(), None, Some((&saved, gone)));
    assert_eq!(answer.state, PartsState::Invalid);
    assert!(answer.reason.contains("is missing"), "{}", answer.reason);
    let vae = part(&answer, "vae").connected.as_ref().unwrap();
    assert!(!vae.valid);
}

#[test]
fn a_saved_slot_the_recipe_does_not_take_is_reported() {
    let saved = declared(
        &[
            ("diffusion_model", None, "klein-Q8_0.gguf"),
            ("clip_l", Some(ENCODER), "encoder-4b.gguf"),
        ],
        "klein",
    );
    let answer = ask(
        &library(),
        &catalog(),
        None,
        Some((&saved, resolved(&saved, None))),
    );
    assert_eq!(answer.state, PartsState::Invalid);
    let unused = part(&answer, "clip_l");
    assert_eq!(unused.need, PartNeed::NotUsed);
}

#[test]
fn an_unread_catalog_keeps_what_is_connected_and_says_why() {
    let saved = declared(&[("diffusion_model", None, "klein-Q8_0.gguf")], "klein");
    let unread = RecipeCatalog {
        unavailable: Some("no version is installed.".into()),
        ..Default::default()
    };
    let answer = ask(
        &library(),
        &unread,
        None,
        Some((&saved, resolved(&saved, None))),
    );
    assert_eq!(answer.state, PartsState::Unknown);
    assert!(answer.reason.contains("no version is installed"));
    assert!(part(&answer, "diffusion_model").connected.is_some());

    // A connection whose file is away is not called unused: nothing says so.
    let away = resolved(&saved, Some(("diffusion_model", "Its volume is away.")));
    let answer = ask(&library(), &unread, None, Some((&saved, away)));
    let model = part(&answer, "diffusion_model");
    assert_eq!(model.need, PartNeed::Optional);
    assert!(!model.connected.as_ref().unwrap().valid);
}

#[test]
fn every_group_of_a_recipe_needs_one_of_its_parts() {
    let mut catalog = catalog();
    catalog.recipes[1].slots.push(slot("clip_l", "CLIP", false));
    catalog.recipes[1]
        .slots
        .push(slot("clip_g", "CLIP G", false));
    catalog.recipes[1].required_any = vec![
        vec!["vae".into(), "tae".into()],
        vec!["vae".into(), "clip_l".into()],
        vec!["clip_g".into()],
    ];
    let saved = declared(
        &[
            ("diffusion_model", None, "klein-Q8_0.gguf"),
            ("llm", Some(ENCODER), "encoder-4b.gguf"),
            ("tae", Some(VAE), "vae.safetensors"),
        ],
        "klein",
    );
    let answer = ask(
        &library(),
        &catalog,
        None,
        Some((&saved, resolved(&saved, None))),
    );
    assert_eq!(answer.state, PartsState::Incomplete);
    assert!(
        answer.reason.ends_with("To connect: CLIP G, VAE or CLIP."),
        "{}",
        answer.reason
    );
    assert_eq!(part(&answer, "clip_g").need, PartNeed::Required);
}

#[test]
fn a_connected_file_of_another_kind_is_pointed_out_and_left_to_the_runtime() {
    let saved = declared(
        &[
            ("diffusion_model", None, "klein-Q8_0.gguf"),
            ("llm", Some(ENCODER), "encoder-4b.gguf"),
            ("vae", Some(ENCODER), "encoder-4b.gguf"),
        ],
        "klein",
    );
    let answer = ask(
        &library(),
        &catalog(),
        None,
        Some((&saved, resolved(&saved, None))),
    );
    assert_eq!(answer.state, PartsState::Ready);
    assert!(
        answer.reason.contains("VAE may be the wrong file"),
        "{}",
        answer.reason
    );
    let vae = part(&answer, "vae").connected.as_ref().unwrap();
    assert_eq!(vae.fit, Some(PartFit::Mismatch));

    // A size no real file has is compared, not computed with blindly.
    let mut files = library();
    for file in &mut files {
        if file.facts.kind == Some(PartKind::Vae) {
            file.facts.width = Some(u64::MAX / 2);
        }
    }
    ask(&files, &catalog(), None, None);
}

#[test]
fn a_vae_in_the_models_own_folder_is_still_judged_by_its_channels() {
    let fit = |width: Option<u64>| {
        let files = [
            weights(),
            file(MODEL, "vae.safetensors", of(PartKind::Vae, width)),
            file(MODEL, "tae.safetensors", of(PartKind::TinyVae, None)),
        ];
        let answer = ask(&files, &catalog(), None, None);
        let vae = part(&answer, "vae");
        assert_eq!(vae.proposed, None);
        // Nor is the preview picked in its place.
        assert_eq!(part(&answer, "tae").proposed, None);
        assert_eq!(fit_of(part(&answer, "tae"), 2), PartFit::Likely);
        fit_of(vae, 1)
    };
    assert_eq!(fit(Some(32)), PartFit::Likely);
    assert_eq!(fit(Some(16)), PartFit::Unconfirmed);
    // Nothing to compare: being kept with the model still says something.
    assert_eq!(fit(None), PartFit::Likely);
}

#[test]
fn one_file_of_a_split_set_is_not_proposed_to_a_runtime_that_loads_one_file() {
    let mut files = library();
    files[1].file = "encoder-00001-of-00002.gguf".into();
    files[1].shard = Some((1, 2));
    let answer = ask(&files, &catalog(), None, None);
    let encoder = part(&answer, "llm");
    assert_eq!(fit_of(encoder, 1), PartFit::Unconfirmed);
    assert!(encoder.candidates[0].reason.contains("one of 2 files"));
}

fn ask_strata(files: &[LibraryFile]) -> RuntimeParts {
    PartsQuestion {
        model_id: MODEL,
        vocabulary: runtime_slots("strata").unwrap(),
        catalog: None,
        recipe: None,
        files,
        saved: None,
        replaces: None,
        candidates: true,
    }
    .answer()
}

#[test]
fn a_runtime_that_finds_its_files_asks_only_for_the_file_the_folder_lacks() {
    let language = || of(PartKind::LanguageModel, Some(2048));
    let mut files = vec![
        file(MODEL, "flash-00001-of-00002.gguf", language()),
        file(MODEL, "flash-00002-of-00002.gguf", Default::default()),
        file(
            "vlm/x/a",
            "mmproj-a.gguf",
            of(PartKind::VisionProjector, Some(2048)),
        ),
        file(
            "vlm/x/b",
            "mmproj-b.gguf",
            of(PartKind::VisionProjector, Some(4096)),
        ),
    ];
    let answer = ask_strata(&files);
    assert_eq!(answer.state, PartsState::Optional, "{}", answer.reason);
    assert_eq!(part(&answer, "shard1").proposed, Some(0));
    // Strata finds this file itself, and some builds refuse to be handed it.
    let second = part(&answer, "shard2");
    assert_eq!(fit_of(second, 1), PartFit::Confirmed);
    assert_eq!(second.proposed, None);
    let projector = part(&answer, "mmproj");
    assert_eq!(fit_of(projector, 2), PartFit::Likely);
    assert_eq!(fit_of(projector, 3), PartFit::Mismatch);

    // Strata uses the folder's own projector only when it is connected.
    files[2].model_id = MODEL.into();
    let answer = ask_strata(&files);
    assert_eq!(part(&answer, "mmproj").proposed, Some(2));

    // The second file is with another library model.
    files[1].model_id = "llm/x/rest".into();
    let answer = ask_strata(&files);
    assert_eq!(answer.state, PartsState::Incomplete, "{}", answer.reason);
    let second = part(&answer, "shard2");
    assert_eq!(second.need, PartNeed::Required);
    assert_eq!(second.proposed, Some(1));
}

#[test]
fn names_are_compared_as_words_and_numbers() {
    assert_eq!(words("Qwen3VL-4B"), ["qwen", "3", "vl", "4", "b"]);
    assert_eq!(words("Qwen 2.5 VL 7B"), ["qwen", "2.5", "vl", "7", "b"]);
    assert_eq!(sizes(&words("Qwen 3 0.6B Base")), [0.6]);

    let fit = |label: &str, name: &str, size: &str| {
        label_fit(
            label,
            "llm",
            &file(
                ENCODER,
                "model.gguf",
                named(PartKind::LanguageModel, name, size, 1),
            ),
        )
        .0
    };
    assert_eq!(
        fit("Gemma 3 12B Text Encoder", "gemma-3", "12B"),
        PartFit::Confirmed
    );
    // One of two models the label allows, or one it names with more.
    assert_eq!(
        fit("A 32B or Qwen 3 VL 4B Text Encoder", "qwen3vl", "4B"),
        PartFit::Likely
    );
    assert_eq!(
        fit("Qwen 3 4B Text Encoder", "Qwen3-Embedding", "4B"),
        PartFit::Unconfirmed
    );
    assert_eq!(
        fit("Qwen 3 4B Text Encoder", "Qwen3", "8B"),
        PartFit::Mismatch
    );
}
