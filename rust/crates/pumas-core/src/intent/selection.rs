//! Which artifacts a pinned upstream repository offers, and which one a
//! requirement selects. Pure: what each choice downloads is decided by the
//! download pipeline's own file selection, from the request built here.

use super::types::*;
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::{
    file_quant_token, planned_download_bytes,
    sharding::{group_weight_files, is_weight_file},
    DownloadRequest, LfsFileInfo, RepoFileTree, SelectedArtifactIdentity,
};
use crate::models::{BundleFormat, PackageArtifactKind};
use std::collections::BTreeSet;

/// The files of one selected artifact, as its download names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedFiles<'a> {
    /// One weight file.
    One(&'a str),
    /// The weight files of a sharded model or a model folder. Configuration,
    /// tokenizer and other small files come along.
    Group(&'a [String]),
    /// A diffusers pipeline: its components are the whole repository.
    Pipeline,
}

pub(super) struct SelectedUpstreamArtifact {
    pub(super) request: DownloadRequest,
    pub(super) identity: SelectedArtifactIdentity,
    pub(super) kind: PackageArtifactKind,
}

/// One artifact a repository offers, before it is checked against a requirement.
struct Choice {
    kind: PackageArtifactKind,
    weights: Vec<String>,
    request: DownloadRequest,
    identity: SelectedArtifactIdentity,
}

impl Choice {
    fn new(
        repository_id: &str,
        revision: &DownloadRevision,
        kind: PackageArtifactKind,
        weights: Vec<String>,
    ) -> Self {
        let files = match (kind, weights.as_slice()) {
            (PackageArtifactKind::DiffusersBundle, _) => SelectedFiles::Pipeline,
            (PackageArtifactKind::HfCompatibleDirectory, files) => SelectedFiles::Group(files),
            (_, [file]) => SelectedFiles::One(file),
            (_, files) => SelectedFiles::Group(files),
        };
        let request = download_request(repository_id, kind, files);
        let identity =
            SelectedArtifactIdentity::from_download_request_at_revision(&request, None, revision);
        Self {
            kind,
            weights,
            request,
            identity,
        }
    }
}

pub(super) fn select_artifact(
    repository_id: &str,
    requirement: &ArtifactRequirement,
    tree: &RepoFileTree,
    revision: &DownloadRevision,
) -> Result<SelectedUpstreamArtifact, Box<ObservedModelState>> {
    let format = requirement.format;
    let mut offered = single_file_choices(repository_id, tree, revision);
    let folders = folder_choices(repository_id, tree, revision);
    let offers_folder = !folders.is_empty();
    offered.extend(folders);
    let offered_formats = offered
        .iter()
        .map(|choice| format_name(choice.kind))
        .collect::<BTreeSet<_>>();

    let required_id = non_empty(requirement.selected_artifact_id.as_deref());
    let mut matches = offered;
    matches.retain(|choice| format.is_none_or(|required| required == choice.kind));
    let folder_without_quantization =
        requirement.quantization.is_some() && matches.iter().any(|choice| is_folder(choice.kind));
    if let Some(quantization) = &requirement.quantization {
        // Only a GGUF header proves a quantization after the download, so a
        // folder can never satisfy one.
        matches.retain(|choice| {
            !is_folder(choice.kind)
                && choice.weights.iter().any(|filename| {
                    normalized_token(filename).contains(&normalized_token(quantization))
                })
        });
        // `Q6_K` is also part of `Q6_K_L`: files of exactly the stated quant
        // win, unless the requirement names its artifact.
        let exactly = |choice: &Choice| {
            choice.weights.iter().any(|filename| {
                file_quant_token(filename)
                    .is_some_and(|token| normalized_token(token) == normalized_token(quantization))
            })
        };
        if required_id.is_none() && matches.iter().any(exactly) {
            matches.retain(exactly);
        }
    }
    if let Some(required_id) = required_id {
        matches.retain(|choice| choice.identity.artifact_id == required_id);
    }

    match matches.len() {
        0 => Err(Box::new(no_match(
            requirement,
            tree,
            &offered_formats,
            offers_folder,
            folder_without_quantization,
        ))),
        1 => {
            let choice = matches.remove(0);
            Ok(SelectedUpstreamArtifact {
                request: choice.request,
                identity: choice.identity,
                kind: choice.kind,
            })
        }
        _ => Err(Box::new(ObservedModelState::UpstreamAmbiguous {
            candidates: matches
                .into_iter()
                .map(|choice| UpstreamArtifactCandidate {
                    size_bytes: planned_download_bytes(tree, &choice.request, &choice.weights),
                    repository_id: repository_id.to_string(),
                    revision: revision.as_str().to_string(),
                    selected_artifact_id: choice.identity.artifact_id,
                    filenames: choice.weights,
                    format: choice.kind,
                    quantization_hint: requirement.quantization.clone(),
                })
                .collect(),
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::UpstreamArtifactAmbiguous,
                "artifact",
                "multiple pinned upstream artifacts satisfy the requirement; select one artifact id",
            )],
        })),
    }
}

/// GGUF and ONNX files, and Safetensors files of a repository that is no model
/// folder. The shards of one GGUF are one choice.
fn single_file_choices(
    repository_id: &str,
    tree: &RepoFileTree,
    revision: &DownloadRevision,
) -> Vec<Choice> {
    let of_kind = |kind: PackageArtifactKind| {
        tree.lfs_files
            .iter()
            .filter(|file| artifact_kind_for_filename(&file.filename) == Some(kind))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut choices = group_weight_files(&of_kind(PackageArtifactKind::Gguf))
        .0
        .into_iter()
        .map(|group| (PackageArtifactKind::Gguf, group.filenames))
        .collect::<Vec<_>>();
    let mut alone = vec![PackageArtifactKind::Onnx];
    if !has_directory_manifest(tree) {
        alone.push(PackageArtifactKind::Safetensors);
    }
    for kind in alone {
        choices.extend(
            of_kind(kind)
                .into_iter()
                .map(|file| (kind, vec![file.filename])),
        );
    }
    choices.sort_by(|left, right| left.1.cmp(&right.1));
    choices
        .into_iter()
        .map(|(kind, files)| Choice::new(repository_id, revision, kind, files))
        .collect()
}

/// The repository as a model folder: a diffusers pipeline, or a Transformers
/// style folder whose configuration is at its top.
///
/// A folder with one set of Safetensors weights is one choice. Further sets
/// may be variants or further parts of the same model, which a file listing
/// does not say, so each set beside the configuration is a choice and so are
/// all sets together.
fn folder_choices(
    repository_id: &str,
    tree: &RepoFileTree,
    revision: &DownloadRevision,
) -> Vec<Choice> {
    let weights = weight_files(tree);
    if has_root_file(tree, "model_index.json") {
        let filenames = weights.into_iter().map(|file| file.filename).collect();
        return vec![Choice::new(
            repository_id,
            revision,
            PackageArtifactKind::DiffusersBundle,
            filenames,
        )];
    }
    // An adapter's folder is no model of its own.
    if !has_root_file(tree, "config.json") || has_root_file(tree, "adapter_config.json") {
        return Vec::new();
    }
    let mut loadable = weights
        .iter()
        .filter(|file| {
            artifact_kind_for_filename(&file.filename) == Some(PackageArtifactKind::Safetensors)
        })
        .cloned()
        .collect::<Vec<_>>();
    if loadable.is_empty() {
        // Loaders read PyTorch's own format only where there is no Safetensors copy.
        loadable = weights
            .into_iter()
            .filter(|file| {
                let name = file.filename.rsplit('/').next().unwrap_or_default();
                name.starts_with("pytorch_model") && name.ends_with(".bin")
            })
            .collect();
    }
    let groups = group_weight_files(&loadable).0;
    let sets = groups.len();
    let mut choices = groups
        .into_iter()
        .filter(|group| !group.label.contains('/'))
        .map(|group| group.filenames)
        .collect::<Vec<_>>();
    if sets > choices.len() || sets > 1 {
        let mut all = loadable
            .into_iter()
            .map(|file| file.filename)
            .collect::<Vec<_>>();
        all.sort();
        choices.push(all);
    }
    choices
        .into_iter()
        .map(|files| {
            Choice::new(
                repository_id,
                revision,
                PackageArtifactKind::HfCompatibleDirectory,
                files,
            )
        })
        .collect()
}

/// Every weight file with a published size and hash: LFS files, and weights
/// small enough to be committed as plain Git files.
fn weight_files(tree: &RepoFileTree) -> Vec<LfsFileInfo> {
    tree.lfs_files
        .iter()
        .filter(|file| is_weight_file(&file.filename))
        .cloned()
        .chain(
            tree.regular_files
                .iter()
                .filter(|path| is_weight_file(path))
                .filter_map(|path| tree.regular_file_detail(path))
                .map(|detail| LfsFileInfo {
                    filename: detail.filename.clone(),
                    size: detail.size,
                    sha256: String::new(),
                }),
        )
        .collect()
}

fn paths(tree: &RepoFileTree) -> impl Iterator<Item = &String> {
    tree.regular_files
        .iter()
        .chain(tree.lfs_files.iter().map(|file| &file.filename))
}

fn has_root_file(tree: &RepoFileTree, name: &str) -> bool {
    paths(tree).any(|path| path == name)
}

fn has_directory_manifest(tree: &RepoFileTree) -> bool {
    paths(tree).any(|filename| {
        matches!(
            filename.rsplit('/').next(),
            Some("config.json" | "model_index.json")
        ) || filename.ends_with(".safetensors.index.json")
    })
}

fn no_match(
    requirement: &ArtifactRequirement,
    tree: &RepoFileTree,
    offered_formats: &BTreeSet<String>,
    offers_folder: bool,
    folder_without_quantization: bool,
) -> ObservedModelState {
    let format = requirement.format;
    if folder_without_quantization {
        return ObservedModelState::Unsatisfied {
            candidates: Vec::new(),
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::QuantizationEvidenceMissing,
                "artifact.quantization",
                "a model folder's quantization cannot be verified; leave quantization out to get the repository's choices",
            )],
        };
    }
    let unverified_match = tree.regular_files.iter().any(|filename| {
        artifact_kind_for_filename(filename).is_some_and(|kind| {
            format.is_none_or(|required| required == kind)
                && requirement
                    .quantization
                    .as_deref()
                    .is_none_or(|quantization| {
                        normalized_token(filename).contains(&normalized_token(quantization))
                    })
        })
    });
    if unverified_match && !offers_folder {
        return ObservedModelState::Unsupported {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::IntegrityEvidenceMissing,
                "artifact",
                "the matching upstream artifact has no trusted LFS size and SHA-256 evidence",
            )],
        };
    }
    let offers = offered_formats
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let unsupported_kind = matches!(
        format,
        Some(
            PackageArtifactKind::Adapter
                | PackageArtifactKind::Shard
                | PackageArtifactKind::Unknown
        )
    );
    // Safetensors files that the repository has but that are not offered.
    let inside_folder = format.is_none_or(|kind| kind == PackageArtifactKind::Safetensors)
        && paths(tree)
            .any(|path| artifact_kind_for_filename(path) == Some(PackageArtifactKind::Safetensors));
    if unsupported_kind || inside_folder {
        let message = if inside_folder && offers_folder {
            format!(
                "these Safetensors files belong to a model folder; the repository offers {offers}"
            )
        } else {
            "this upstream package layout cannot be selected: it is neither a single model file nor a model folder with its configuration at the top".to_string()
        };
        return ObservedModelState::Unsupported {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::UnsupportedUpstreamLayout,
                "artifact.format",
                &message,
            )],
        };
    }
    let message = if offers.is_empty() {
        "the pinned upstream repository has no supported artifact satisfying the requirement"
            .to_string()
    } else {
        format!("the pinned upstream repository has no artifact satisfying the requirement; it offers {offers}")
    };
    ObservedModelState::Unsatisfied {
        candidates: Vec::new(),
        diagnostics: vec![diagnostic(
            IntentDiagnosticCode::ArtifactMissing,
            "artifact",
            &message,
        )],
    }
}

/// The download of one artifact of a validated `owner/name` repository.
pub(crate) fn download_request(
    repository_id: &str,
    kind: PackageArtifactKind,
    files: SelectedFiles<'_>,
) -> DownloadRequest {
    let (owner, name) = repository_id
        .split_once('/')
        .expect("validated upstream repository identity");
    let (filename, filenames, bundle_format) = match files {
        SelectedFiles::One(filename) => (Some(filename.to_string()), None, None),
        SelectedFiles::Group(filenames) => (None, Some(filenames.to_vec()), None),
        SelectedFiles::Pipeline => (None, None, Some(BundleFormat::DiffusersDirectory)),
    };
    DownloadRequest {
        repo_id: repository_id.to_string(),
        family: owner.to_string(),
        official_name: name.to_string(),
        model_type: (kind == PackageArtifactKind::Gguf).then(|| "llm".to_string()),
        // The exact filenames own transfer selection. Quantization remains an
        // intent constraint verified from local artifact facts after import.
        quant: None,
        filename,
        filenames,
        pipeline_tag: None,
        bundle_format,
        pipeline_class: None,
        release_date: None,
        download_url: None,
        model_card_json: None,
        license_status: None,
    }
}

pub(crate) fn artifact_kind_for_filename(filename: &str) -> Option<PackageArtifactKind> {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".gguf") {
        Some(PackageArtifactKind::Gguf)
    } else if lower.ends_with(".onnx") {
        Some(PackageArtifactKind::Onnx)
    } else if lower.ends_with(".safetensors") {
        Some(PackageArtifactKind::Safetensors)
    } else {
        None
    }
}

fn is_folder(kind: PackageArtifactKind) -> bool {
    matches!(
        kind,
        PackageArtifactKind::HfCompatibleDirectory | PackageArtifactKind::DiffusersBundle
    )
}

fn format_name(kind: PackageArtifactKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn normalized_token(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_library::RegularFileInfo;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn lfs(filename: &str) -> LfsFileInfo {
        LfsFileInfo {
            filename: filename.to_string(),
            size: 1000,
            sha256: "a".repeat(64),
        }
    }

    fn tree(lfs_files: &[LfsFileInfo], regular: &[&str]) -> RepoFileTree {
        RepoFileTree {
            repo_id: "acme/model".to_string(),
            lfs_files: lfs_files.to_vec(),
            regular_files: regular.iter().map(|path| path.to_string()).collect(),
            regular_file_details: Some(
                regular
                    .iter()
                    .map(|path| RegularFileInfo {
                        filename: path.to_string(),
                        size: 10,
                        git_oid: "b".repeat(40),
                    })
                    .collect(),
            ),
            cached_at: String::new(),
            last_modified: None,
            cache_version: 0,
        }
    }

    fn select(
        requirement: ArtifactRequirement,
        tree: &RepoFileTree,
    ) -> Result<SelectedUpstreamArtifact, ObservedModelState> {
        let revision = DownloadRevision::from_commit(COMMIT).unwrap();
        select_artifact("acme/model", &requirement, tree, &revision).map_err(|observed| *observed)
    }

    fn of_format(format: PackageArtifactKind) -> ArtifactRequirement {
        ArtifactRequirement {
            format: Some(format),
            ..ArtifactRequirement::default()
        }
    }

    fn candidates(observed: ObservedModelState) -> Vec<UpstreamArtifactCandidate> {
        let ObservedModelState::UpstreamAmbiguous { candidates, .. } = observed else {
            panic!("expected choices, got {observed:?}")
        };
        candidates
    }

    #[test]
    fn a_sharded_folder_is_one_artifact_that_downloads_its_shards_together() {
        let shards = [
            lfs("model-00001-of-00002.safetensors"),
            lfs("model-00002-of-00002.safetensors"),
            // The same weights for other frameworks are no second variant.
            lfs("pytorch_model.bin"),
            lfs("tf_model.h5"),
        ];
        let tree = tree(
            &shards,
            &[
                "config.json",
                "tokenizer.json",
                "model.safetensors.index.json",
            ],
        );
        for requirement in [
            ArtifactRequirement::default(),
            of_format(PackageArtifactKind::HfCompatibleDirectory),
        ] {
            let selected = select(requirement, &tree).ok().unwrap();
            assert_eq!(selected.kind, PackageArtifactKind::HfCompatibleDirectory);
            assert_eq!(
                selected.request.filenames.unwrap(),
                [
                    "model-00001-of-00002.safetensors",
                    "model-00002-of-00002.safetensors"
                ]
            );
        }
    }

    #[test]
    fn several_weight_sets_of_a_folder_are_choices_with_sizes() {
        let tree = tree(
            &[
                lfs("model.safetensors"),
                lfs("model.fp16.safetensors"),
                lfs("speech_tokenizer/model.safetensors"),
            ],
            &["config.json", "speech_tokenizer/config.json"],
        );
        let choices = candidates(select(ArtifactRequirement::default(), &tree).err().unwrap());
        assert_eq!(
            choices
                .iter()
                .map(|choice| (choice.filenames.len(), choice.size_bytes))
                .collect::<Vec<_>>(),
            // One set and the configuration at the top; all three sets and both.
            [(1, Some(1010)), (1, Some(1010)), (3, Some(3020))]
        );
        let all = select(
            ArtifactRequirement {
                selected_artifact_id: Some(choices[2].selected_artifact_id.clone()),
                ..ArtifactRequirement::default()
            },
            &tree,
        )
        .ok()
        .unwrap();
        assert_eq!(all.request.filenames.unwrap().len(), 3);
    }

    #[test]
    fn a_folder_and_a_single_file_of_one_repository_are_not_guessed_between() {
        let tree = tree(
            &[lfs("model.safetensors"), lfs("onnx/model.onnx")],
            &["config.json"],
        );
        let formats = candidates(select(ArtifactRequirement::default(), &tree).err().unwrap())
            .iter()
            .map(|choice| choice.format)
            .collect::<Vec<_>>();
        assert_eq!(
            formats,
            [
                PackageArtifactKind::Onnx,
                PackageArtifactKind::HfCompatibleDirectory
            ]
        );
        let onnx = select(of_format(PackageArtifactKind::Onnx), &tree).ok();
        assert_eq!(onnx.unwrap().request.filename.unwrap(), "onnx/model.onnx");
    }

    #[test]
    fn a_diffusers_repository_is_one_pipeline() {
        let tree = tree(
            &[
                lfs("transformer/diffusion_pytorch_model.safetensors"),
                lfs("vae/diffusion_pytorch_model.safetensors"),
            ],
            &["model_index.json", "transformer/config.json"],
        );
        let selected = select(ArtifactRequirement::default(), &tree).ok().unwrap();
        assert_eq!(selected.kind, PackageArtifactKind::DiffusersBundle);
        assert_eq!(
            selected.request.bundle_format,
            Some(BundleFormat::DiffusersDirectory)
        );
        assert!(selected.request.filenames.is_none());
    }

    #[test]
    fn a_sharded_gguf_is_one_choice_and_keeps_its_shards_together() {
        let tree = tree(
            &[
                lfs("big-Q4_K_M-00001-of-00002.gguf"),
                lfs("big-Q4_K_M-00002-of-00002.gguf"),
                lfs("big-Q2_K.gguf"),
            ],
            &[],
        );
        let choices = candidates(
            select(of_format(PackageArtifactKind::Gguf), &tree)
                .err()
                .unwrap(),
        );
        assert_eq!(choices.len(), 2);
        let selected = select(
            ArtifactRequirement {
                quantization: Some("Q4_K_M".to_string()),
                ..ArtifactRequirement::default()
            },
            &tree,
        )
        .ok()
        .unwrap();
        assert_eq!(selected.kind, PackageArtifactKind::Gguf);
        assert_eq!(selected.request.filenames.unwrap().len(), 2);
    }

    #[test]
    fn refusals_say_what_the_repository_offers() {
        let tree = tree(&[lfs("model.safetensors")], &["config.json"]);
        let message = |observed: ObservedModelState| match observed {
            ObservedModelState::Unsatisfied { diagnostics, .. }
            | ObservedModelState::Unsupported { diagnostics } => diagnostics[0].message.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        };
        for format in [PackageArtifactKind::Gguf, PackageArtifactKind::Safetensors] {
            let refused = select(of_format(format), &tree).err().unwrap();
            assert!(message(refused).contains("offers hf_compatible_directory"));
        }
        let quantized = select(
            ArtifactRequirement {
                quantization: Some("fp16".to_string()),
                ..ArtifactRequirement::default()
            },
            &tree,
        );
        assert!(message(quantized.err().unwrap()).contains("leave quantization out"));
    }

    #[test]
    fn upstream_selection_reports_actionable_ambiguity_and_accepts_selected_id() {
        let revision = DownloadRevision::from_commit(COMMIT).unwrap();
        let files = [lfs("alpha-Q4_K_M.gguf"), lfs("beta-Q4_K_M.gguf")];
        let requirement = ArtifactRequirement {
            format: Some(PackageArtifactKind::Gguf),
            quantization: Some("Q4_K_M".to_string()),
            ..ArtifactRequirement::default()
        };
        let ambiguous = select_artifact("acme/model", &requirement, &tree(&files, &[]), &revision)
            .err()
            .unwrap();
        let ObservedModelState::UpstreamAmbiguous { candidates, .. } = *ambiguous else {
            panic!("multiple supported artifacts must remain ambiguous")
        };
        assert_eq!(candidates.len(), 2);
        assert!(candidates
            .iter()
            .all(|candidate| candidate.revision == COMMIT));
        assert_ne!(
            candidates[0].selected_artifact_id,
            candidates[1].selected_artifact_id
        );

        let selected_id = candidates[0].selected_artifact_id.clone();
        let selected = select_artifact(
            "acme/model",
            &ArtifactRequirement {
                selected_artifact_id: Some(selected_id),
                ..requirement
            },
            &tree(&files, &[]),
            &revision,
        )
        .unwrap();
        assert_eq!(
            selected.request.filename.as_deref(),
            Some(candidates[0].filenames[0].as_str())
        );
    }

    #[test]
    fn upstream_selection_filters_quantization_and_refuses_a_folders_loose_files() {
        let revision = DownloadRevision::from_commit(COMMIT).unwrap();
        let files = [lfs("model-Q4_K_M.gguf"), lfs("model-Q8_0.gguf")];
        let selected = select_artifact(
            "acme/model",
            &ArtifactRequirement {
                format: Some(PackageArtifactKind::Gguf),
                quantization: Some("q4-k-m".to_string()),
                selected_artifact_id: None,
            },
            &tree(&files, &[]),
            &revision,
        )
        .unwrap();
        assert_eq!(
            selected.request.filename.as_deref(),
            Some("model-Q4_K_M.gguf")
        );
        let longer = [lfs("model-Q6_K.gguf"), lfs("model-Q6_K_L.gguf")];
        let selected = select_artifact(
            "acme/model",
            &ArtifactRequirement {
                quantization: Some("Q6_K".to_string()),
                ..ArtifactRequirement::default()
            },
            &tree(&longer, &[]),
            &revision,
        )
        .unwrap();
        assert_eq!(
            selected.request.filename.as_deref(),
            Some("model-Q6_K.gguf")
        );
        // An artifact chosen by its id is taken as named.
        let request = download_request(
            "acme/model",
            PackageArtifactKind::Gguf,
            SelectedFiles::One("model-Q6_K_L.gguf"),
        );
        let id = SelectedArtifactIdentity::from_download_request_at_revision(
            &request,
            Some(vec!["model-Q6_K_L.gguf".to_string()]),
            &revision,
        )
        .artifact_id;
        let selected = select_artifact(
            "acme/model",
            &ArtifactRequirement {
                quantization: Some("Q6_K".to_string()),
                selected_artifact_id: Some(id),
                ..ArtifactRequirement::default()
            },
            &tree(&longer, &[]),
            &revision,
        )
        .unwrap();
        assert_eq!(
            selected.request.filename.as_deref(),
            Some("model-Q6_K_L.gguf")
        );

        assert!(matches!(
            select_artifact(
                "acme/model",
                &ArtifactRequirement {
                    format: Some(PackageArtifactKind::HfCompatibleDirectory),
                    ..ArtifactRequirement::default()
                },
                &tree(&files, &[]),
                &revision,
            ),
            Err(observed) if matches!(*observed, ObservedModelState::Unsatisfied { .. })
        ));

        let safetensors = [lfs("model.safetensors")];
        assert!(matches!(
            select_artifact(
                "acme/model",
                &ArtifactRequirement {
                    format: Some(PackageArtifactKind::Safetensors),
                    ..ArtifactRequirement::default()
                },
                &tree(&safetensors, &["config.json"]),
                &revision,
            ),
            Err(observed) if matches!(*observed, ObservedModelState::Unsupported { .. })
        ));
        assert!(select_artifact(
            "acme/model",
            &ArtifactRequirement {
                format: Some(PackageArtifactKind::Safetensors),
                ..ArtifactRequirement::default()
            },
            &tree(&safetensors, &[]),
            &revision,
        )
        .is_ok());
    }
}
