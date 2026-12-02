use super::*;
use crate::model_library::types::LfsFileInfo;
use sha2::{Digest, Sha256};
use std::sync::Mutex as StdMutex;

const COMMIT_A: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Default)]
struct FakeIndex {
    repos: HashMap<String, RepoFileTree>,
    search_results: Vec<String>,
    offline: bool,
    /// Repositories whose reads fail transiently.
    flaky: Vec<String>,
    queries: StdMutex<Vec<String>>,
}

impl FakeIndex {
    fn with_repo(mut self, repo_id: &str, lfs: Vec<(&str, &[u8])>) -> Self {
        self.repos.insert(
            repo_id.to_string(),
            RepoFileTree {
                repo_id: repo_id.to_string(),
                lfs_files: lfs
                    .into_iter()
                    .map(|(filename, bytes)| LfsFileInfo {
                        filename: filename.to_string(),
                        size: bytes.len() as u64,
                        sha256: sha256(bytes),
                    })
                    .collect(),
                regular_files: vec!["README.md".into(), "config.json".into()],
                regular_file_details: None,
                cached_at: String::new(),
                last_modified: None,
                cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
            },
        );
        self
    }

    fn searching(mut self, results: &[&str]) -> Self {
        self.search_results = results.iter().map(ToString::to_string).collect();
        self
    }
}

#[async_trait]
impl SourceIndex for FakeIndex {
    async fn search_repositories(&self, query: &str, _limit: usize) -> Result<Vec<String>> {
        self.queries.lock().unwrap().push(query.to_string());
        if self.offline {
            return Err(PumasError::Network {
                message: "offline".into(),
                cause: None,
            });
        }
        Ok(self.search_results.clone())
    }

    async fn resolve_revision(&self, repo_id: &str) -> Result<DownloadRevision> {
        if self.offline {
            return Err(PumasError::Network {
                message: "offline".into(),
                cause: None,
            });
        }
        if self.flaky.iter().any(|flaky| flaky == repo_id) {
            return Err(PumasError::Network {
                message: "rate limited".into(),
                cause: None,
            });
        }
        if !self.repos.contains_key(repo_id) {
            return Err(PumasError::NotFound {
                resource: repo_id.to_string(),
            });
        }
        Ok(DownloadRevision::from_commit(COMMIT_A).unwrap())
    }

    async fn repository_tree(
        &self,
        repo_id: &str,
        _revision: &DownloadRevision,
    ) -> Result<RepoFileTree> {
        self.repos
            .get(repo_id)
            .cloned()
            .ok_or_else(|| PumasError::NotFound {
                resource: repo_id.to_string(),
            })
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A minimal GGUF v3 file with string metadata and the given payload.
fn gguf(metadata: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as u64).to_le_bytes());
    for (key, value) in metadata {
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
    bytes.extend_from_slice(payload);
    bytes
}

fn local(dir: &Path, name: &str, bytes: &[u8]) -> LocalInputFile {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    LocalInputFile {
        path,
        original_name: None,
        known_sha256: None,
    }
}

async fn identify(index: &FakeIndex, files: Vec<LocalInputFile>) -> SourceIdentification {
    identify_source(
        index,
        IdentificationInput {
            files,
            claimed_repo_id: None,
            search_hints: Vec::new(),
        },
    )
    .await
    .unwrap()
}

/// 0.8.0: `lfm3-audio-2b-q4_0.gguf` was matched to the safetensors original
/// `LiquidAI/LFM3-Audio-2B` as `filename_exact` at confidence 1.0.
#[tokio::test]
async fn gguf_is_confirmed_against_its_gguf_repository_not_the_original() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = gguf(
        &[
            ("general.name", "LFM3 Audio 2B"),
            (
                "general.base_model.0.repo_url",
                "https://huggingface.co/LiquidAI/LFM3-Audio-2B",
            ),
        ],
        b"q4_0 weights",
    );
    let index = FakeIndex::default()
        .with_repo(
            "LiquidAI/LFM3-Audio-2B",
            vec![("model.safetensors", b"bf16")],
        )
        .with_repo(
            "LiquidAI/LFM3-Audio-2B-GGUF",
            vec![
                ("LFM3-Audio-2B-Q4_0.gguf", &bytes),
                ("LFM3-Audio-2B-Q8_0.gguf", b"other"),
            ],
        )
        .searching(&["LiquidAI/LFM3-Audio-2B"]);

    let result = identify(
        &index,
        vec![local(temp.path(), "lfm3-audio-2b-q4_0.gguf", &bytes)],
    )
    .await;

    assert_eq!(result.status, SourceIdentificationStatus::Confirmed);
    let source = result.source.unwrap();
    assert_eq!(source.repo_id, "LiquidAI/LFM3-Audio-2B-GGUF");
    assert_eq!(source.revision.as_deref(), Some(COMMIT_A));
    assert!(!source.requires_confirmation);
    assert_eq!(source.matched_files[0].repo_path, "LFM3-Audio-2B-Q4_0.gguf");
    let original = result
        .candidates
        .iter()
        .find(|candidate| candidate.repo_id == "LiquidAI/LFM3-Audio-2B")
        .unwrap();
    assert_eq!(original.match_kind, SourceMatchKind::NoMatch);
    assert!(original.requires_confirmation);
    assert_eq!(
        result.embedded_metadata["general.base_model.0.repo_url"],
        "https://huggingface.co/LiquidAI/LFM3-Audio-2B"
    );
}

/// 0.8.0: the reranker was fuzzy-matched to an mlx repository with
/// `requires_confirmation: false`. A name match is never a source.
#[tokio::test]
async fn name_only_candidates_are_never_confirmed() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = gguf(&[], b"q8_0 reranker");
    let index = FakeIndex::default()
        .with_repo(
            "arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit",
            vec![("model.safetensors", b"mlx")],
        )
        .searching(&["arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit"]);

    let result = identify(
        &index,
        vec![local(temp.path(), "qwen3-reranker-0.6b-q8_0.gguf", &bytes)],
    )
    .await;

    assert_eq!(result.status, SourceIdentificationStatus::Unidentified);
    assert!(result.source.is_none());
    assert!(result
        .candidates
        .iter()
        .all(|candidate| candidate.requires_confirmation));
}

#[tokio::test]
async fn a_byte_match_from_search_confirms_the_quantized_repository() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = gguf(&[], b"q8_0 reranker");
    let index = FakeIndex::default()
        .with_repo(
            "arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit",
            vec![("model.safetensors", b"mlx")],
        )
        .with_repo(
            "ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF",
            vec![("qwen3-reranker-0.6b-q8_0.gguf", &bytes)],
        )
        .searching(&[
            "arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit",
            "ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF",
        ]);

    let result = identify(
        &index,
        vec![local(temp.path(), "qwen3-reranker-0.6b-q8_0.gguf", &bytes)],
    )
    .await;

    assert_eq!(result.status, SourceIdentificationStatus::Confirmed);
    assert_eq!(
        result.source.unwrap().repo_id,
        "ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF"
    );
}

/// 0.8.0: the lookup searched by the library's renamed file name
/// (`qwen3-reranker-0_6b-q8_0.gguf`), not the recorded original.
#[tokio::test]
async fn search_uses_the_recorded_original_file_name() {
    let temp = tempfile::tempdir().unwrap();
    let mut file = local(temp.path(), "qwen3-reranker-0_6b-q8_0.gguf", b"bytes");
    file.original_name = Some("qwen3-reranker-0.6b-q8_0.gguf".into());
    let index = FakeIndex::default();

    identify(&index, vec![file]).await;

    let queries = index.queries.lock().unwrap().clone();
    assert!(
        queries.contains(&"qwen3-reranker-0.6b-q8_0".to_string()),
        "{queries:?}"
    );
    assert!(queries.contains(&"qwen3-reranker-0.6b".to_string()));
    assert!(queries.iter().all(|query| !query.contains("0_6b")));
}

/// A package directory's name is searched before its generic file names.
#[tokio::test]
async fn search_hints_are_searched_first() {
    let temp = tempfile::tempdir().unwrap();
    let index = FakeIndex::default();
    identify_source(
        &index,
        IdentificationInput {
            files: vec![local(
                temp.path(),
                "diffusion_pytorch_model.safetensors",
                b"x",
            )],
            claimed_repo_id: None,
            search_hints: vec!["tiny-sd-turbo".into()],
        },
    )
    .await
    .unwrap();
    let queries = index.queries.lock().unwrap().clone();
    assert_eq!(
        queries.first().map(String::as_str),
        Some("tiny-sd-turbo"),
        "{queries:?}"
    );
}

#[tokio::test]
async fn truncated_copy_needs_confirmation_and_names_the_shortfall() {
    let temp = tempfile::tempdir().unwrap();
    let published = b"complete weights".to_vec();
    let index = FakeIndex::default()
        .with_repo("acme/model-GGUF", vec![("model-q4_0.gguf", &published)])
        .searching(&["acme/model-GGUF"]);

    let result = identify(
        &index,
        vec![local(temp.path(), "model-q4_0.gguf", &published[..8])],
    )
    .await;

    assert_eq!(result.status, SourceIdentificationStatus::NeedsConfirmation);
    let candidate = &result.candidates[0];
    assert_eq!(candidate.match_kind, SourceMatchKind::Truncated);
    assert!(candidate.requires_confirmation);
    assert_eq!(candidate.truncated_files[0].published_size, 16);
    assert_eq!(candidate.truncated_files[0].local_size, 8);
}

#[tokio::test]
async fn identical_bytes_in_two_searched_repositories_are_ambiguous() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = b"shared weights".to_vec();
    let index = FakeIndex::default()
        .with_repo("first/model-GGUF", vec![("model.gguf", &bytes)])
        .with_repo("mirror/model-GGUF", vec![("model.gguf", &bytes)])
        .searching(&["first/model-GGUF", "mirror/model-GGUF"]);

    let result = identify(&index, vec![local(temp.path(), "model.gguf", &bytes)]).await;
    assert_eq!(result.status, SourceIdentificationStatus::Ambiguous);
    assert!(result.source.is_none());
    assert!(result
        .reasons
        .iter()
        .any(|reason| reason.contains("mirror/model-GGUF")));

    // The caller's claim is stronger evidence and resolves the tie.
    let claimed = identify_source(
        &index,
        IdentificationInput {
            files: vec![local(temp.path(), "model.gguf", &bytes)],
            claimed_repo_id: Some("mirror/model-GGUF".into()),
            search_hints: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(claimed.status, SourceIdentificationStatus::Confirmed);
    assert_eq!(claimed.source.unwrap().repo_id, "mirror/model-GGUF");
}

#[tokio::test]
async fn a_claim_whose_bytes_differ_is_not_confirmed() {
    let temp = tempfile::tempdir().unwrap();
    let index = FakeIndex::default().with_repo("acme/model", vec![("model.gguf", b"other")]);
    let result = identify_source(
        &index,
        IdentificationInput {
            files: vec![local(temp.path(), "model.gguf", b"local")],
            claimed_repo_id: Some("acme/model".into()),
            search_hints: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status, SourceIdentificationStatus::NeedsConfirmation);
    assert!(result.source.is_none());
    assert_eq!(result.candidates[0].match_kind, SourceMatchKind::NameOnly);
}

/// A negative answer reached while a candidate could not be read is marked
/// incomplete, so it is never recorded as final.
#[tokio::test]
async fn a_failed_candidate_check_makes_a_negative_answer_incomplete() {
    let temp = tempfile::tempdir().unwrap();
    let mut index = FakeIndex::default()
        .with_repo("acme/other", vec![("other.gguf", b"other")])
        .searching(&["acme/other", "acme/flaky"]);
    index.flaky = vec!["acme/flaky".into()];
    let result = identify(&index, vec![local(temp.path(), "model.gguf", b"local")]).await;
    assert_eq!(result.status, SourceIdentificationStatus::Unidentified);
    assert!(result.incomplete);

    let complete = FakeIndex::default()
        .with_repo("acme/other", vec![("other.gguf", b"other")])
        .searching(&["acme/other"]);
    let result = identify(&complete, vec![local(temp.path(), "model.gguf", b"local")]).await;
    assert!(!result.incomplete);
}

#[tokio::test]
async fn offline_search_is_unavailable_not_unidentified() {
    let temp = tempfile::tempdir().unwrap();
    let index = FakeIndex {
        offline: true,
        ..Default::default()
    };
    let result = identify(&index, vec![local(temp.path(), "model.gguf", b"x")]).await;
    assert_eq!(result.status, SourceIdentificationStatus::Unavailable);
}

#[tokio::test]
async fn files_are_hashed_only_when_a_published_size_matches() {
    let temp = tempfile::tempdir().unwrap();
    let index = FakeIndex::default()
        .with_repo("acme/model", vec![("model.gguf", b"a different size")])
        .searching(&["acme/model"]);
    let result = identify(&index, vec![local(temp.path(), "model.gguf", b"local")]).await;
    assert!(result.local_files[0].sha256.is_none());
}

#[tokio::test]
async fn identical_local_copies_map_to_their_own_published_paths() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = b"same weights".to_vec();
    let index = FakeIndex::default()
        .with_repo(
            "acme/model",
            vec![("first/model.gguf", &bytes), ("second/model.gguf", &bytes)],
        )
        .searching(&["acme/model"]);
    std::fs::create_dir_all(temp.path().join("first")).unwrap();
    std::fs::create_dir_all(temp.path().join("second")).unwrap();
    let mut second = local(temp.path(), "second/model.gguf", &bytes);
    second.original_name = Some("second/model.gguf".into());
    let mut first = local(temp.path(), "first/model.gguf", &bytes);
    first.original_name = Some("first/model.gguf".into());

    let result = identify(&index, vec![second, first]).await;

    assert_eq!(result.status, SourceIdentificationStatus::Confirmed);
    let mut pairs = result
        .source
        .unwrap()
        .matched_files
        .into_iter()
        .map(|file| {
            let local = Path::new(&file.local_path)
                .parent()
                .and_then(Path::file_name)
                .unwrap()
                .to_string_lossy()
                .to_string();
            (local, file.repo_path)
        })
        .collect::<Vec<_>>();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("first".to_string(), "first/model.gguf".to_string()),
            ("second".to_string(), "second/model.gguf".to_string()),
        ]
    );
}

#[test]
fn repository_references_parse_only_model_repositories() {
    assert_eq!(
        repo_id_from_reference("https://huggingface.co/LiquidAI/LFM3-Audio-2B").as_deref(),
        Some("LiquidAI/LFM3-Audio-2B")
    );
    assert_eq!(
        repo_id_from_reference("https://huggingface.co/acme/model/tree/main").as_deref(),
        Some("acme/model")
    );
    assert_eq!(
        repo_id_from_reference("acme/model").as_deref(),
        Some("acme/model")
    );
    assert_eq!(
        repo_id_from_reference("https://huggingface.co/datasets/acme/data"),
        None
    );
    assert_eq!(
        repo_id_from_reference("https://example.com/acme/model"),
        None
    );
    assert_eq!(repo_id_from_reference("acme/model/extra"), None);
    assert_eq!(repo_id_from_reference("not a repo"), None);
}
