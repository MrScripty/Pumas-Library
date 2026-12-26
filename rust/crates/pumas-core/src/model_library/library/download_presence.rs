//! Which Hugging Face download choices the library already holds.
//!
//! A choice is held when a complete library model downloaded from the same
//! repository recorded files that include it: every file of a file-group
//! choice, or a weight whose name carries a quant choice's quant as a whole
//! token (the token search groups choices by, so `Q6_K_L` never holds
//! `Q6_K`). Search results and download details carry the answer on each
//! choice, so a client never matches repository ids itself.

use serde_json::Value;

use super::{record_is_download_incomplete, ModelLibrary};
use crate::index::ModelRecord;
use crate::models::{DownloadOption, HuggingFaceModel};
use crate::{PumasError, Result};

impl ModelLibrary {
    /// Marks every download choice of `models` with the library models that
    /// hold it (`library_model_ids`).
    pub async fn mark_held_download_choices(&self, models: &mut [HuggingFaceModel]) -> Result<()> {
        let repo_ids: Vec<String> = models.iter().map(|model| model.repo_id.clone()).collect();
        let records = self.complete_models_from_repos(repo_ids).await?;
        for model in models {
            mark_held_choices(&mut model.download_options, &model.repo_id, &records);
        }
        Ok(())
    }

    /// Marks the download choices of one repository's download details.
    pub async fn mark_held_download_details(
        &self,
        repo_id: &str,
        options: &mut [DownloadOption],
    ) -> Result<()> {
        let records = self
            .complete_models_from_repos(vec![repo_id.to_string()])
            .await?;
        mark_held_choices(options, repo_id, &records);
        Ok(())
    }

    pub(super) async fn complete_models_from_repos(
        &self,
        repo_ids: Vec<String>,
    ) -> Result<Vec<ModelRecord>> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let mut records = library.index.find_by_repo_ids(&repo_ids)?;
                records.retain(|record| {
                    !record_is_download_incomplete(record) && !record.files_missing()
                });
                Ok(records)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!("Failed to join the library presence task: {err}"))
            })?
    }
}

/// Sets `library_model_ids` on each choice from the complete library models
/// of `repo_id` among `records`.
pub(crate) fn mark_held_choices(
    options: &mut [DownloadOption],
    repo_id: &str,
    records: &[ModelRecord],
) {
    let holders: Vec<(&ModelRecord, Vec<&str>)> = records
        .iter()
        .filter(|record| {
            record
                .metadata
                .get("repo_id")
                .and_then(Value::as_str)
                .is_some_and(|recorded| recorded.eq_ignore_ascii_case(repo_id))
        })
        .map(|record| (record, recorded_files(record)))
        .collect();
    for option in options {
        let held = holders
            .iter()
            .filter(|(record, files)| holds(option, record, files))
            .map(|(record, _)| record.id.clone())
            .collect();
        option.library_model_ids = Some(held);
    }
}

/// The repository files a library model recorded downloading: its selected
/// files, else the files it expected.
fn recorded_files(record: &ModelRecord) -> Vec<&str> {
    ["selected_artifact_files", "expected_files"]
        .into_iter()
        .map(|key| {
            record
                .metadata
                .get(key)
                .and_then(Value::as_array)
                .map(|files| files.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .find(|files| !files.is_empty())
        .unwrap_or_default()
}

fn holds(option: &DownloadOption, record: &ModelRecord, files: &[&str]) -> bool {
    match &option.file_group {
        Some(group) => {
            !group.filenames.is_empty()
                && group
                    .filenames
                    .iter()
                    .all(|filename| files.contains(&filename.as_str()))
        }
        None => {
            let quant = option.quant.as_str();
            !quant.is_empty()
                && (files.iter().any(|file| {
                    crate::model_library::hf::file_quant_token(file)
                        .is_some_and(|token| token.eq_ignore_ascii_case(quant))
                }) || record
                    .metadata
                    .get("selected_artifact_quant")
                    .and_then(Value::as_str)
                    .is_some_and(|recorded| recorded.eq_ignore_ascii_case(quant)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::models::FileGroup;

    fn record(id: &str, metadata: Value) -> ModelRecord {
        ModelRecord {
            id: id.into(),
            path: id.into(),
            cleaned_name: id.into(),
            official_name: id.into(),
            model_type: "llm".into(),
            tags: Vec::new(),
            hashes: HashMap::new(),
            metadata,
            updated_at: String::new(),
        }
    }

    fn quant(quant: &str) -> DownloadOption {
        DownloadOption {
            quant: quant.into(),
            size_bytes: None,
            file_group: None,
            companion_size_bytes: None,
            library_model_ids: None,
        }
    }

    fn group(filenames: &[&str]) -> DownloadOption {
        DownloadOption {
            file_group: Some(FileGroup {
                filenames: filenames.iter().map(|name| name.to_string()).collect(),
                shard_count: 1,
                label: filenames[0].into(),
            }),
            ..quant("q8")
        }
    }

    #[test]
    fn a_quant_choice_is_held_by_a_model_that_downloaded_its_weight() {
        let records = [record(
            "llm/lfm3/q4",
            json!({"repo_id": "LiquidAI/LFM3-1.7B-GGUF", "selected_artifact_files": ["LFM3-1.7B-Q4_K_M.gguf"]}),
        )];
        let mut options = [quant("Q4_K_M"), quant("Q8_0")];
        mark_held_choices(&mut options, "liquidai/lfm3-1.7b-gguf", &records);
        assert_eq!(
            options[0].library_model_ids,
            Some(vec!["llm/lfm3/q4".to_string()])
        );
        assert_eq!(options[1].library_model_ids, Some(Vec::new()));
    }

    #[test]
    fn a_quant_is_not_held_by_a_longer_quant_that_starts_with_it() {
        let records = [record(
            "llm/qwen/q6l",
            json!({"repo_id": "bartowski/Qwen-GGUF",
                   "selected_artifact_files": ["Qwen-Q6_K_L.gguf", "Qwen-UD-Q2_K_XL.gguf"]}),
        )];
        let mut options = [
            quant("Q6_K"),
            quant("Q6_K_L"),
            quant("Q2_K"),
            quant("UD-Q2_K_XL"),
        ];
        mark_held_choices(&mut options, "bartowski/qwen-gguf", &records);
        let held: Vec<bool> = options
            .iter()
            .map(|option| {
                !option
                    .library_model_ids
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
            })
            .collect();
        assert_eq!(held, [false, true, false, true]);
    }

    #[test]
    fn a_file_group_is_held_only_when_every_file_was_downloaded() {
        let records = [record(
            "diffusion/trellis2/q8",
            json!({"repo_id": "ilintar/trellis2-gguf",
                   "selected_artifact_files": ["README.md", "q8/birefnet.gguf", "q8/dinov3.gguf"]}),
        )];
        let mut options = [
            group(&["q8/birefnet.gguf", "q8/dinov3.gguf"]),
            group(&["q8/birefnet.gguf", "q8/ss_dec.gguf"]),
            // Same file name in another folder is a different file.
            group(&["q4/birefnet.gguf"]),
        ];
        mark_held_choices(&mut options, "ilintar/trellis2-gguf", &records);
        assert_eq!(options[0].library_model_ids.as_ref().map(Vec::len), Some(1));
        assert_eq!(options[1].library_model_ids, Some(Vec::new()));
        assert_eq!(options[2].library_model_ids, Some(Vec::new()));
    }

    #[test]
    fn a_model_from_another_repository_holds_nothing() {
        let records = [record(
            "llm/other",
            json!({"repo_id": "someone/else-GGUF", "selected_artifact_files": ["x-Q4_K_M.gguf"]}),
        )];
        let mut options = [quant("Q4_K_M")];
        mark_held_choices(&mut options, "LiquidAI/LFM3-1.7B-GGUF", &records);
        assert_eq!(options[0].library_model_ids, Some(Vec::new()));
    }

    #[test]
    fn expected_files_stand_in_when_no_selection_was_recorded() {
        let records = [record(
            "reranker/q2",
            json!({"repo_id": "QuantFactory/Qwen3-Reranker-4B-GGUF", "selected_artifact_files": [],
                   "expected_files": ["Qwen3-Reranker-4B.Q2_K.gguf"]}),
        )];
        let mut options = [quant("Q2_K"), quant("Q3_K_L")];
        mark_held_choices(
            &mut options,
            "QuantFactory/Qwen3-Reranker-4B-GGUF",
            &records,
        );
        assert_eq!(options[0].library_model_ids.as_ref().map(Vec::len), Some(1));
        assert_eq!(options[1].library_model_ids, Some(Vec::new()));
    }
}
