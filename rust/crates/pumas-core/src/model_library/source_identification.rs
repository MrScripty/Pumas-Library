//! Reverse search from local model files to the repository they came from.
//!
//! Exact evidence decides; names only nominate. A repository is the confirmed
//! source only when every local weight file equals one of its published LFS
//! files by SHA-256 at a resolved commit. Candidates come from, in order, the
//! caller's claim, GGUF embedded metadata, and Hugging Face search by the
//! original file names. Anything weaker than a byte match is returned as a
//! candidate that requires confirmation and is never applied silently.

use crate::error::{PumasError, Result};
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::naming::extract_base_name;
use crate::model_library::types::{HfSearchParams, RegularFileInfo, RepoFileTree};
use crate::model_library::HuggingFaceClient;
use crate::models::{
    LocalSourceFile, SourceCandidate, SourceCandidateOrigin, SourceFileMatch, SourceFileShortfall,
    SourceIdentification, SourceIdentificationStatus, SourceMatchKind,
};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

/// Repositories taken from one search query. Search only nominates; a
/// nominee is checked against its published hashes, one tree read each.
pub(crate) const SEARCH_RESULTS_PER_QUERY: usize = 10;

/// Repositories whose trees one identification reads. Further nominees are
/// reported as unchecked with that reason, never silently dropped.
pub(crate) const CANDIDATES_CHECKED_PER_IDENTIFICATION: usize = 24;

/// Digests kept for files hashed by an earlier plan, keyed by path, size and
/// modification time so a changed file is hashed again.
const LOCAL_DIGEST_CACHE_ENTRIES: usize = 512;

/// GGUF keys that name the repository a file was published from.
const EMBEDDED_SOURCE_KEYS: &[&str] = &[
    "general.repo_url",
    "general.source.repo_url",
    "general.source.url",
    "general.source.huggingface.repository",
    "general.url",
];

/// GGUF keys that name the model and help search for its repository.
const EMBEDDED_NAME_KEYS: &[&str] = &[
    "general.name",
    "general.basename",
    "general.finetune",
    "general.size_label",
    "general.quantized_by",
    "general.organization",
];

/// Highest `general.base_model.{i}` index read.
const EMBEDDED_BASE_MODELS: usize = 8;

/// The repository index the reverse search reads. Hugging Face in production.
#[async_trait]
pub(crate) trait SourceIndex: Send + Sync {
    async fn search_repositories(&self, query: &str, limit: usize) -> Result<Vec<String>>;
    async fn resolve_revision(&self, repo_id: &str) -> Result<DownloadRevision>;
    async fn repository_tree(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<RepoFileTree>;
}

#[async_trait]
impl SourceIndex for HuggingFaceClient {
    async fn search_repositories(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let params = HfSearchParams {
            query: query.to_string(),
            limit: Some(limit),
            hydrate_limit: Some(0),
            ..Default::default()
        };
        Ok(self
            .search(&params)
            .await?
            .into_iter()
            .map(|model| model.repo_id)
            .collect())
    }

    async fn resolve_revision(&self, repo_id: &str) -> Result<DownloadRevision> {
        self.resolve_download_revision(repo_id, None)
            .await
            .map_err(|error| match error {
                // The revision endpoint reports a missing repository as an
                // HTTP status; it is a definitive answer, not an outage.
                PumasError::Network { ref message, .. } if message.contains(" 404 ") => {
                    PumasError::NotFound {
                        resource: format!("Hugging Face repository {repo_id}"),
                    }
                }
                other => other,
            })
    }

    async fn repository_tree(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<RepoFileTree> {
        let tree = self.get_repo_files_at_revision(repo_id, revision).await?;
        if tree.regular_file_details.is_some() {
            return Ok(tree);
        }
        // Files outside LFS are matched by their Git blob ids, which a tree
        // cached by an older version does not carry.
        self.refresh_repo_files_at_revision(repo_id, revision).await
    }
}

/// One local file to identify.
#[derive(Debug, Clone)]
pub(crate) struct LocalInputFile {
    pub path: PathBuf,
    /// Name it was published or copied under. Defaults to the file name.
    pub original_name: Option<String>,
    /// A digest already recorded for these bytes (library records).
    pub known_sha256: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct IdentificationInput {
    pub files: Vec<LocalInputFile>,
    pub claimed_repo_id: Option<String>,
    /// Names to search for before the file names: a package directory's own
    /// name, for example, when its files have generic names
    /// (`unet/diffusion_pytorch_model.safetensors`).
    pub search_hints: Vec<String>,
}

/// List the files under an import path: the file itself, or every regular,
/// non-hidden file below a directory with its relative path as its name.
pub(crate) fn collect_local_files(path: &Path) -> Result<Vec<LocalInputFile>> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PumasError::FileNotFound(path.to_path_buf())
        } else {
            PumasError::io_with_path(error, path)
        }
    })?;
    if metadata.is_file() {
        return Ok(vec![LocalInputFile {
            path: path.to_path_buf(),
            original_name: None,
            known_sha256: None,
        }]);
    }
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || !entry.file_name().to_string_lossy().starts_with('.')
        })
    {
        let entry = entry.map_err(|error| PumasError::Other(error.to_string()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(path)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        files.push(LocalInputFile {
            path: entry.path().to_path_buf(),
            original_name: Some(relative),
            known_sha256: None,
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

fn is_weight_name(name: &str) -> bool {
    crate::model_library::companion_files::is_weight_data(name)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Parse a Hugging Face repository id from a URL or a bare `owner/name`.
pub(crate) fn repo_id_from_reference(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_end_matches('/');
    let rest = [
        "https://huggingface.co/",
        "http://huggingface.co/",
        "https://hf.co/",
        "http://hf.co/",
        "huggingface.co/",
        "hf.co/",
    ]
    .iter()
    .find_map(|prefix| trimmed.strip_prefix(prefix))
    .map(|rest| rest.strip_prefix("models/").unwrap_or(rest));
    let candidate = match rest {
        Some(rest) => rest,
        None if !trimmed.contains("://") => trimmed,
        None => return None,
    };
    let mut segments = candidate.split('/');
    let owner = segments.next()?.trim();
    let name = segments.next()?.trim();
    let valid = |segment: &str| {
        !segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && !segment.starts_with('.')
    };
    if !valid(owner) || !valid(name) || matches!(owner, "datasets" | "spaces") {
        return None;
    }
    // A bare reference must be exactly `owner/name`.
    if rest.is_none() && segments.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// Path, size and modification time of hashed bytes.
type LocalDigestKey = (PathBuf, u64, Option<SystemTime>);

static LOCAL_DIGESTS: LazyLock<Mutex<HashMap<LocalDigestKey, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) async fn local_sha256(path: &Path, size: u64) -> Result<String> {
    let modified = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    let key = (path.to_path_buf(), size, modified);
    if let Some(digest) = LOCAL_DIGESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(digest.clone());
    }
    let owned = path.to_path_buf();
    let digest = tokio::task::spawn_blocking(move || super::compute_sha256(&owned))
        .await
        .map_err(|error| PumasError::Other(format!("Local digest task failed: {error}")))??;
    let mut cache = LOCAL_DIGESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= LOCAL_DIGEST_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, digest.clone());
    Ok(digest)
}

/// Embedded GGUF evidence: repositories named by the file, and names to search.
#[derive(Debug, Default)]
struct EmbeddedEvidence {
    keys: BTreeMap<String, String>,
    source_repos: Vec<String>,
    base_model_repos: Vec<String>,
    search_names: Vec<String>,
}

fn read_embedded_evidence(files: &[LocalSourceFile]) -> EmbeddedEvidence {
    let mut evidence = EmbeddedEvidence::default();
    for file in files
        .iter()
        .filter(|file| file.original_name.to_ascii_lowercase().ends_with(".gguf"))
    {
        let Ok(metadata) = super::extract_gguf_metadata(&file.path) else {
            continue;
        };
        for key in EMBEDDED_SOURCE_KEYS {
            if let Some(value) = metadata.get(*key) {
                evidence.keys.insert((*key).to_string(), value.clone());
                if let Some(repo) = repo_id_from_reference(value) {
                    evidence.source_repos.push(repo);
                }
            }
        }
        for index in 0..EMBEDDED_BASE_MODELS {
            let prefix = format!("general.base_model.{index}");
            let url_key = format!("{prefix}.repo_url");
            if let Some(value) = metadata.get(&url_key) {
                evidence.keys.insert(url_key.clone(), value.clone());
                if let Some(repo) = repo_id_from_reference(value) {
                    evidence.base_model_repos.push(repo);
                }
            }
            let organization = metadata.get(&format!("{prefix}.organization"));
            let name = metadata.get(&format!("{prefix}.name"));
            if let (Some(organization), Some(name)) = (organization, name) {
                evidence
                    .keys
                    .insert(format!("{prefix}.organization"), organization.clone());
                evidence.keys.insert(format!("{prefix}.name"), name.clone());
                if let Some(repo) = repo_id_from_reference(&format!(
                    "{}/{}",
                    organization.trim().replace(' ', "-"),
                    name.trim().replace(' ', "-")
                )) {
                    evidence.base_model_repos.push(repo);
                }
            }
        }
        for key in EMBEDDED_NAME_KEYS {
            if let Some(value) = metadata.get(*key) {
                evidence.keys.insert((*key).to_string(), value.clone());
            }
        }
        for key in ["general.basename", "general.name"] {
            if let Some(value) = metadata.get(key) {
                evidence.search_names.push(value.trim().replace(' ', "-"));
            }
        }
        // One GGUF names its repository for the whole set.
        break;
    }
    evidence
}

/// Ordered, de-duplicated candidate repositories with every origin that named them.
#[derive(Default)]
struct Nominations {
    order: Vec<String>,
    by_key: HashMap<String, (String, Vec<SourceCandidateOrigin>)>,
}

impl Nominations {
    fn add(&mut self, repo_id: &str, origin: SourceCandidateOrigin) {
        let key = repo_id.to_ascii_lowercase();
        let entry = self.by_key.entry(key.clone()).or_insert_with(|| {
            self.order.push(key);
            (repo_id.to_string(), Vec::new())
        });
        if !entry.1.contains(&origin) {
            entry.1.push(origin);
            entry.1.sort();
        }
    }

    /// Strongest origin first, then nomination order.
    fn ranked(&self) -> Vec<(String, Vec<SourceCandidateOrigin>)> {
        let mut ranked = self
            .order
            .iter()
            .enumerate()
            .map(|(position, key)| (position, self.by_key[key].clone()))
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(position, (_, origins))| (origins[0], *position));
        ranked.into_iter().map(|(_, entry)| entry).collect()
    }
}

fn search_queries(
    files: &[LocalSourceFile],
    embedded: &EmbeddedEvidence,
    hints: &[String],
) -> Vec<String> {
    let mut queries = Vec::new();
    let mut push = |query: String| {
        let query = query.trim().to_string();
        if query.chars().filter(|c| c.is_ascii_alphanumeric()).count() >= 3
            && !queries
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&query))
        {
            queries.push(query);
        }
    };
    for hint in hints {
        push(hint.clone());
    }
    for file in files.iter().filter(|file| file.weight) {
        let name = basename(&file.original_name);
        let unsharded = crate::model_library::sharding::extract_shard_info(name)
            .map_or_else(|| name.to_string(), |(base, _, _)| base);
        // The full stem finds quantization-specific repositories
        // (`Qwen3-Reranker-0.6B-Q8_0-GGUF`); the base name finds the rest.
        let stem = unsharded
            .rsplit_once('.')
            .map_or(unsharded.as_str(), |(stem, _)| stem)
            .trim_end_matches(['-', '_'])
            .to_string();
        push(stem);
        push(extract_base_name(&unsharded));
    }
    for name in &embedded.search_names {
        push(name.clone());
    }
    queries
}

struct CandidateCheck {
    candidate: SourceCandidate,
    /// The check failed for a transient reason (network, Hub error).
    unavailable: bool,
}

async fn check_candidate(
    index: &dyn SourceIndex,
    repo_id: &str,
    origins: Vec<SourceCandidateOrigin>,
    files: &mut [LocalSourceFile],
) -> Result<CandidateCheck> {
    let mut candidate = SourceCandidate {
        repo_id: repo_id.to_string(),
        revision: None,
        origins,
        match_kind: SourceMatchKind::Unchecked,
        matched_files: Vec::new(),
        truncated_files: Vec::new(),
        unmatched_files: Vec::new(),
        requires_confirmation: true,
        reasons: Vec::new(),
    };
    let unreadable = |mut candidate: SourceCandidate, error: PumasError| {
        let definitive = matches!(
            error,
            PumasError::NotFound { .. } | PumasError::Validation { .. }
        );
        candidate.match_kind = if definitive {
            SourceMatchKind::NoMatch
        } else {
            SourceMatchKind::Unchecked
        };
        candidate
            .reasons
            .push(format!("Could not read repository {repo_id}: {error}"));
        CandidateCheck {
            candidate,
            unavailable: !definitive,
        }
    };
    let revision = match index.resolve_revision(repo_id).await {
        Ok(revision) => revision,
        Err(error) => return Ok(unreadable(candidate, error)),
    };
    candidate.revision = revision.as_persisted().map(ToOwned::to_owned);
    let tree = match index.repository_tree(repo_id, &revision).await {
        Ok(tree) => tree,
        Err(error) => return Ok(unreadable(candidate, error)),
    };

    let mut name_only = 0_usize;
    for file in files.iter_mut().filter(|file| file.weight) {
        let local_path = file.path.clone();
        let same_size = tree
            .lfs_files
            .iter()
            .filter(|published| published.size == file.size)
            .collect::<Vec<_>>();
        if !same_size.is_empty() {
            let digest = match &file.sha256 {
                Some(digest) => digest.clone(),
                None => {
                    let digest = local_sha256(Path::new(&file.path), file.size).await?;
                    file.sha256 = Some(digest.clone());
                    digest
                }
            };
            // Identical bytes can be published under several paths. Prefer
            // the file's own original path, then its name, and never map two
            // local files to one published file.
            let unclaimed = same_size
                .iter()
                .filter(|published| published.sha256.eq_ignore_ascii_case(&digest))
                .filter(|published| {
                    !candidate
                        .matched_files
                        .iter()
                        .any(|matched| matched.repo_path == published.filename)
                })
                .collect::<Vec<_>>();
            let preferred = unclaimed
                .iter()
                .find(|published| published.filename == file.original_name)
                .or_else(|| {
                    unclaimed.iter().find(|published| {
                        basename(&published.filename)
                            .eq_ignore_ascii_case(basename(&file.original_name))
                    })
                })
                .or_else(|| unclaimed.first());
            if let Some(published) = preferred {
                candidate.matched_files.push(SourceFileMatch {
                    local_path,
                    repo_path: published.filename.clone(),
                    size: file.size,
                    sha256: digest,
                    git_oid: None,
                });
                continue;
            }
        }
        // Small weight files (shard indexes) are published outside LFS: they
        // match by path, size and Git blob id.
        if let Some(published) = published_regular_file(&tree, file, &candidate.matched_files) {
            let (git_oid, sha256) = local_git_digests(Path::new(&file.path)).await?;
            if git_oid.eq_ignore_ascii_case(&published.git_oid) {
                file.sha256 = Some(sha256.clone());
                candidate.matched_files.push(SourceFileMatch {
                    local_path,
                    repo_path: published.filename.clone(),
                    size: file.size,
                    sha256,
                    git_oid: Some(git_oid),
                });
                continue;
            }
        }
        let local_name = basename(&file.original_name);
        let same_name = tree
            .lfs_files
            .iter()
            .find(|published| basename(&published.filename).eq_ignore_ascii_case(local_name));
        match same_name {
            Some(published) if published.size > file.size => {
                candidate.truncated_files.push(SourceFileShortfall {
                    local_path: local_path.clone(),
                    repo_path: published.filename.clone(),
                    local_size: file.size,
                    published_size: published.size,
                });
                candidate.reasons.push(format!(
                    "{local_name} has {} of the {} bytes {repo_id} publishes",
                    file.size, published.size
                ));
            }
            Some(_) => {
                name_only += 1;
                candidate.reasons.push(format!(
                    "{repo_id} publishes a file named {local_name} with different bytes"
                ));
            }
            None => {}
        }
        if !candidate
            .truncated_files
            .iter()
            .any(|shortfall| shortfall.local_path == local_path)
        {
            candidate.unmatched_files.push(local_path);
        }
    }

    let weights = files.iter().filter(|file| file.weight).count();
    let matched = candidate.matched_files.len();
    let truncated = candidate.truncated_files.len();
    candidate.match_kind = if weights > 0 && matched == weights {
        SourceMatchKind::AllFilesMatch
    } else if truncated > 0 && matched + truncated == weights {
        SourceMatchKind::Truncated
    } else if matched > 0 {
        SourceMatchKind::SomeFilesMatch
    } else if name_only > 0 || truncated > 0 {
        SourceMatchKind::NameOnly
    } else {
        SourceMatchKind::NoMatch
    };
    if candidate.match_kind == SourceMatchKind::NoMatch {
        candidate.reasons.push(format!(
            "{repo_id} publishes none of these files at {}",
            revision.as_str()
        ));
    }
    Ok(CandidateCheck {
        candidate,
        unavailable: false,
    })
}

/// The regular (non-LFS) published file a local file would be: same size,
/// the same path or else the same name, not already matched.
fn published_regular_file<'a>(
    tree: &'a RepoFileTree,
    file: &LocalSourceFile,
    matched: &[SourceFileMatch],
) -> Option<&'a RegularFileInfo> {
    let unclaimed = tree
        .regular_file_details
        .iter()
        .flatten()
        .filter(|published| published.size == file.size)
        .filter(|published| !matched.iter().any(|m| m.repo_path == published.filename))
        .collect::<Vec<_>>();
    unclaimed
        .iter()
        .find(|published| published.filename == file.original_name)
        .or_else(|| {
            unclaimed.iter().find(|published| {
                basename(&published.filename).eq_ignore_ascii_case(basename(&file.original_name))
            })
        })
        .copied()
}

/// Git blob id and SHA-256 of a local file, in one blocking task.
pub(crate) async fn local_git_digests(path: &Path) -> Result<(String, String)> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use sha2::Digest as _;
        use std::io::Read as _;
        // One read feeds both digests, so they always describe the same bytes.
        let mut file =
            std::fs::File::open(&owned).map_err(|error| PumasError::io_with_path(error, &owned))?;
        let length = file
            .metadata()
            .map_err(|error| PumasError::io_with_path(error, &owned))?
            .len();
        let mut git = <sha1::Sha1 as sha1::Digest>::new();
        sha1::Digest::update(&mut git, format!("blob {length}\0").as_bytes());
        let mut sha256 = sha2::Sha256::new();
        let mut buffer = vec![0_u8; 1024 * 1024];
        let mut total = 0_u64;
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| PumasError::io_with_path(error, &owned))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            sha1::Digest::update(&mut git, &buffer[..read]);
            sha256.update(&buffer[..read]);
        }
        if total != length {
            return Err(PumasError::Validation {
                field: "import.local_file".into(),
                message: format!("{} changed while it was read", owned.display()),
            });
        }
        Ok((
            hex::encode(sha1::Digest::finalize(git)),
            hex::encode(sha256.finalize()),
        ))
    })
    .await
    .map_err(|error| PumasError::Other(format!("Local digest task failed: {error}")))?
}

/// Run the reverse search for one set of local files.
pub(crate) async fn identify_source(
    index: &dyn SourceIndex,
    input: IdentificationInput,
) -> Result<SourceIdentification> {
    let mut files = Vec::with_capacity(input.files.len());
    for file in &input.files {
        let size = std::fs::metadata(&file.path)
            .map_err(|error| PumasError::io_with_path(error, &file.path))?
            .len();
        let original_name = file.original_name.clone().unwrap_or_else(|| {
            file.path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        files.push(LocalSourceFile {
            path: file.path.to_string_lossy().to_string(),
            weight: is_weight_name(&original_name),
            original_name,
            size,
            sha256: file.known_sha256.as_ref().map(|value| value.to_lowercase()),
        });
    }
    let mut identification = SourceIdentification {
        status: SourceIdentificationStatus::Unidentified,
        source: None,
        candidates: Vec::new(),
        local_files: Vec::new(),
        embedded_metadata: BTreeMap::new(),
        reasons: Vec::new(),
        incomplete: false,
    };
    if !files.iter().any(|file| file.weight) {
        identification
            .reasons
            .push("No weight file to compare against published files".into());
        identification.local_files = files;
        return Ok(identification);
    }

    let embedded = {
        let snapshot = files.clone();
        tokio::task::spawn_blocking(move || read_embedded_evidence(&snapshot))
            .await
            .map_err(|error| PumasError::Other(format!("GGUF metadata task failed: {error}")))?
    };
    identification.embedded_metadata = embedded.keys.clone();

    let mut nominations = Nominations::default();
    let claimed = input
        .claimed_repo_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(claimed) = claimed {
        match repo_id_from_reference(claimed) {
            Some(repo) => nominations.add(&repo, SourceCandidateOrigin::Claimed),
            None => identification.reasons.push(format!(
                "Claimed repository {claimed:?} is not a repository id"
            )),
        }
    }
    for repo in &embedded.source_repos {
        nominations.add(repo, SourceCandidateOrigin::EmbeddedRepoUrl);
    }
    for repo in &embedded.base_model_repos {
        nominations.add(repo, SourceCandidateOrigin::EmbeddedBaseModel);
    }
    // A GGUF converted from a repository is usually published beside it as
    // `<name>-GGUF`; nominate that sibling of every named repository.
    if files
        .iter()
        .any(|file| file.weight && file.original_name.to_ascii_lowercase().ends_with(".gguf"))
    {
        let named = nominations.ranked();
        for (repo, _) in named {
            if !repo.to_ascii_lowercase().ends_with("-gguf") {
                nominations.add(
                    &format!("{repo}-GGUF"),
                    SourceCandidateOrigin::EmbeddedBaseModel,
                );
            }
        }
    }
    let mut search_failures = 0_usize;
    let queries = search_queries(&files, &embedded, &input.search_hints);
    for query in &queries {
        match index
            .search_repositories(query, SEARCH_RESULTS_PER_QUERY)
            .await
        {
            Ok(results) => {
                for repo in results {
                    nominations.add(&repo, SourceCandidateOrigin::Search);
                }
            }
            Err(error) => {
                search_failures += 1;
                identification
                    .reasons
                    .push(format!("Search for {query:?} failed: {error}"));
            }
        }
    }

    let ranked = nominations.ranked();
    let mut unavailable_checks = 0_usize;
    let mut checked = 0_usize;
    for (position, (repo, origins)) in ranked.into_iter().enumerate() {
        if position >= CANDIDATES_CHECKED_PER_IDENTIFICATION {
            identification.candidates.push(SourceCandidate {
                repo_id: repo,
                revision: None,
                origins,
                match_kind: SourceMatchKind::Unchecked,
                matched_files: Vec::new(),
                truncated_files: Vec::new(),
                unmatched_files: Vec::new(),
                requires_confirmation: true,
                reasons: vec![format!(
                    "Not checked: one identification reads at most {CANDIDATES_CHECKED_PER_IDENTIFICATION} repositories"
                )],
            });
            continue;
        }
        let check = check_candidate(index, &repo, origins, &mut files).await?;
        checked += 1;
        if check.unavailable {
            unavailable_checks += 1;
        }
        identification.candidates.push(check.candidate);
    }

    // Strongest match first, then strongest origin, then nomination order.
    identification
        .candidates
        .sort_by_key(|candidate| (candidate.match_kind, candidate.origins[0]));
    let full = identification
        .candidates
        .iter()
        .filter(|candidate| candidate.match_kind == SourceMatchKind::AllFilesMatch)
        .cloned()
        .collect::<Vec<_>>();
    identification.status = if let Some(best) = full.first() {
        let strongest = best.origins[0];
        let tied = full
            .iter()
            .filter(|candidate| candidate.origins[0] == strongest)
            .count();
        if tied == 1 && strongest != SourceCandidateOrigin::Search || full.len() == 1 {
            let mut source = best.clone();
            source.requires_confirmation = false;
            source.reasons.insert(
                0,
                format!(
                    "Every weight file equals a file {} publishes at {} (SHA-256)",
                    source.repo_id,
                    source.revision.as_deref().unwrap_or("its current revision")
                ),
            );
            for other in full.iter().skip(1) {
                identification.reasons.push(format!(
                    "{} publishes the same bytes; {} was chosen by stronger evidence ({:?})",
                    other.repo_id, source.repo_id, strongest
                ));
            }
            if let Some(entry) = identification
                .candidates
                .iter_mut()
                .find(|candidate| candidate.repo_id == source.repo_id)
            {
                *entry = source.clone();
            }
            identification.source = Some(source);
            SourceIdentificationStatus::Confirmed
        } else {
            identification.reasons.push(format!(
                "{} repositories publish these exact bytes and no stronger evidence chooses one: {}",
                full.len(),
                full.iter()
                    .map(|candidate| candidate.repo_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            SourceIdentificationStatus::Ambiguous
        }
    } else if identification.candidates.iter().any(|candidate| {
        matches!(
            candidate.match_kind,
            SourceMatchKind::Truncated
                | SourceMatchKind::SomeFilesMatch
                | SourceMatchKind::NameOnly
        )
    }) {
        identification.reasons.push(
            "No repository publishes every weight file byte for byte; weaker matches need confirmation"
                .into(),
        );
        SourceIdentificationStatus::NeedsConfirmation
    } else if (checked == 0 || unavailable_checks == checked)
        && (search_failures > 0 || unavailable_checks > 0)
    {
        identification
            .reasons
            .push("The reverse search could not reach the repository index".into());
        SourceIdentificationStatus::Unavailable
    } else {
        if unavailable_checks > 0 {
            identification.reasons.push(format!(
                "{unavailable_checks} candidate repositories could not be read"
            ));
        }
        identification
            .reasons
            .push("No candidate repository publishes these files".into());
        SourceIdentificationStatus::Unidentified
    };
    identification.incomplete = search_failures > 0 || unavailable_checks > 0;
    identification.local_files = files;
    Ok(identification)
}

#[cfg(test)]
#[path = "source_identification_tests.rs"]
mod tests;
