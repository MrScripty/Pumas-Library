//! `s3://bucket/prefix` to one model file set, by layout rules over file names.
//!
//! Layout detection reads only the listed names and the package's own
//! declarations (`model_index.json`, weight indexes and extensions); it holds no
//! per-model code. The selected set is then pinned per object (strong ETag,
//! size and, on versioned buckets, VersionId) and read with If-Match. Package
//! completeness and safety remain the shared model importer's decision.
use std::collections::BTreeSet;

use sha2::Digest;

use super::{prefix::S3PrefixObject, *};

/// Weight layout detected from the listed names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum S3ModelLayout {
    /// One GGUF file plus inert text/data auxiliaries.
    Gguf,
    /// Single or sharded safetensors with their config/tokenizer documents.
    Safetensors,
    /// A diffusers package declared by a root `model_index.json`.
    Diffusers,
    /// One ONNX graph plus its external tensor files.
    Onnx,
}

impl S3ModelLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gguf => "gguf",
            Self::Safetensors => "safetensors",
            Self::Diffusers => "diffusers",
            Self::Onnx => "onnx",
        }
    }
}

/// A complete pinned selection for one model under a prefix. Not an atomic
/// bucket snapshot: every read is conditional on the pinned validator, so a
/// concurrent overwrite fails the transfer instead of mixing representations.
pub struct S3PrefixModelSelection {
    selection: S3ManifestSelection,
    layout: S3ModelLayout,
    primary: String,
    listed: usize,
}

impl S3PrefixModelSelection {
    pub fn manifest(&self) -> &ArtifactManifest {
        self.selection.manifest()
    }
    pub fn layout(&self) -> S3ModelLayout {
        self.layout
    }
    /// Logical path of the primary weight file inside the selection.
    pub fn primary(&self) -> &str {
        &self.primary
    }
    /// Objects listed under the prefix, including those not selected.
    pub fn listed_objects(&self) -> usize {
        self.listed
    }
    pub fn into_selection(self) -> S3ManifestSelection {
        self.selection
    }
}

impl std::fmt::Debug for S3PrefixModelSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3PrefixModelSelection")
            .field("layout", &self.layout)
            .field("files", &self.selection.manifest().files().len())
            .field("listed", &self.listed)
            .finish()
    }
}

/// Inert documents a model package may carry next to its weights. The shared
/// importer applies the same extension policy; anything else is not selected.
const AUXILIARY_EXTENSIONS: &[&str] =
    &["json", "txt", "md", "model", "tiktoken", "vocab", "merges"];
/// Precision variants published beside a default safetensors file.
const SAFETENSORS_VARIANTS: &[&str] = &["fp16", "bf16", "fp32", "fp8"];

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn hidden(path: &str) -> bool {
    path.split('/').any(|part| part.starts_with('.'))
}

/// `dir/name.fp16.safetensors` -> (`dir/name.safetensors`, `fp16`) when it is
/// a precision variant.
fn variant_parts(path: &str) -> Option<(String, String)> {
    let stem = path.strip_suffix(".safetensors")?;
    let (base, variant) = stem.rsplit_once('.')?;
    let variant = variant.to_ascii_lowercase();
    SAFETENSORS_VARIANTS
        .contains(&variant.as_str())
        .then(|| (format!("{base}.safetensors"), variant))
}

/// One weight per default name: the chosen primary's precision variant when
/// that component has it, else the default file, else the first variant.
fn choose_weight_variants<'a>(weights: &[&'a str], primary: Option<&str>) -> Vec<&'a str> {
    let preferred = primary.and_then(variant_parts).map(|(_, variant)| variant);
    let mut groups: std::collections::BTreeMap<String, Vec<&'a str>> = Default::default();
    for path in weights {
        let key = variant_parts(path).map_or_else(|| (*path).to_owned(), |(default, _)| default);
        groups.entry(key).or_default().push(path);
    }
    groups
        .into_values()
        .filter_map(|members| {
            let variant = |path: &&str| variant_parts(path).map(|(_, v)| v);
            members
                .iter()
                .find(|path| preferred.is_some() && variant(path) == preferred)
                .or_else(|| members.iter().find(|path| variant(path).is_none()))
                .or_else(|| members.first())
                .copied()
        })
        .collect()
}

/// Pure layout decision over logical paths. Returns the layout, the primary
/// logical path and the selected logical paths in lexicographic order.
pub(super) fn plan_layout(
    paths: &[&str],
    primary: Option<&str>,
) -> Result<(S3ModelLayout, String, Vec<String>), S3ReaderError> {
    let visible: Vec<&str> = paths.iter().copied().filter(|p| !hidden(p)).collect();
    let all: BTreeSet<&str> = visible.iter().copied().collect();
    let of = |ext: &str| -> Vec<&str> {
        visible
            .iter()
            .copied()
            .filter(|path| extension(path) == ext)
            .collect()
    };
    let (gguf, safetensors, onnx) = (of("gguf"), of("safetensors"), of("onnx"));
    let auxiliaries = || {
        visible
            .iter()
            .copied()
            .filter(|path| AUXILIARY_EXTENSIONS.contains(&extension(path).as_str()))
            .map(str::to_owned)
    };
    let layout = match primary {
        Some(primary) => {
            if !all.contains(primary) {
                return Err(S3ReaderError::Configuration(
                    "the selected primary file is not under the prefix",
                ));
            }
            match extension(primary).as_str() {
                "gguf" => S3ModelLayout::Gguf,
                "safetensors" if all.contains("model_index.json") => S3ModelLayout::Diffusers,
                "safetensors" => S3ModelLayout::Safetensors,
                "onnx" => S3ModelLayout::Onnx,
                _ => {
                    return Err(S3ReaderError::Configuration(
                        "the primary file must be GGUF, safetensors or ONNX",
                    ))
                }
            }
        }
        None if !safetensors.is_empty() && all.contains("model_index.json") => {
            S3ModelLayout::Diffusers
        }
        None if !safetensors.is_empty() => S3ModelLayout::Safetensors,
        None if !onnx.is_empty() => S3ModelLayout::Onnx,
        None if !gguf.is_empty() => S3ModelLayout::Gguf,
        None => {
            return Err(S3ReaderError::Configuration(
                "no GGUF, safetensors or ONNX weights were found under the prefix",
            ))
        }
    };
    let ambiguous = || {
        S3ReaderError::Configuration(
            "several candidate weight files were found; choose the primary file",
        )
    };
    let (primary, selected): (String, Vec<String>) = match layout {
        S3ModelLayout::Gguf => {
            let primary = match primary {
                Some(primary) => primary.to_owned(),
                None if gguf.len() == 1 => gguf[0].to_owned(),
                None => return Err(ambiguous()),
            };
            let mut selected: Vec<String> = auxiliaries().collect();
            selected.push(primary.clone());
            (primary, selected)
        }
        S3ModelLayout::Safetensors | S3ModelLayout::Diffusers => {
            // One file per component: a chosen variant replaces its default.
            let weights = choose_weight_variants(&safetensors, primary);
            let primary = match primary {
                Some(primary) => primary.to_owned(),
                None if all.contains("model.safetensors") => "model.safetensors".to_owned(),
                None => {
                    let root: Vec<&str> = weights
                        .iter()
                        .copied()
                        .filter(|p| !p.contains('/'))
                        .collect();
                    root.first()
                        .or(weights.first())
                        .map(|p| (*p).to_owned())
                        .ok_or_else(ambiguous)?
                }
            };
            // The package is the primary's directory tree (its nested modules,
            // such as sentence-transformers `1_Pooling/`, included); sibling
            // directories hold other models. Diffusers components are nested
            // by declaration from the package root.
            let directory = primary.rsplit_once('/').map(|(dir, _)| format!("{dir}/"));
            let in_package = |path: &str| {
                layout == S3ModelLayout::Diffusers
                    || directory.as_deref().is_none_or(|dir| path.starts_with(dir))
            };
            let mut selected: Vec<String> = auxiliaries().filter(|p| in_package(p)).collect();
            selected.extend(
                weights
                    .iter()
                    .filter(|p| in_package(p))
                    .map(|p| (*p).to_owned()),
            );
            (primary, selected)
        }
        S3ModelLayout::Onnx => {
            let primary = match primary {
                Some(primary) => primary.to_owned(),
                None if onnx.len() == 1 => onnx[0].to_owned(),
                None if all.contains("model.onnx") => "model.onnx".to_owned(),
                None => return Err(ambiguous()),
            };
            // External tensor files sit beside the graph and share its stem
            // (`model.onnx_data`, `model.onnx.data`, `model.data`).
            let (directory, name) = primary.rsplit_once('/').unwrap_or(("", &primary));
            let stem = name.strip_suffix(".onnx").unwrap_or(name);
            let mut selected: Vec<String> = visible
                .iter()
                .copied()
                .filter(|path| {
                    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
                    dir == directory
                        && *path != primary
                        && file.starts_with(stem)
                        && extension(path) != "onnx"
                        && !AUXILIARY_EXTENSIONS.contains(&extension(path).as_str())
                })
                .map(str::to_owned)
                .collect();
            selected.push(primary.clone());
            (primary, selected)
        }
    };
    let mut selected = selected;
    selected.sort();
    selected.dedup();
    Ok((layout, primary, selected))
}

/// Logical path of a listed key under `prefix`. A prefix that does not end in
/// `/` names a directory (or, when it equals the key, one exact object).
fn logical_path(prefix: &str, key: &str) -> Option<String> {
    if prefix.is_empty() || prefix.ends_with('/') {
        return key.strip_prefix(prefix).map(str::to_owned);
    }
    if key == prefix {
        return key.rsplit('/').next().map(str::to_owned);
    }
    key.strip_prefix(prefix)?
        .strip_prefix('/')
        .map(str::to_owned)
}

/// Default capacity for one model-prefix listing: 100 keys per page keeps a
/// page inside the reviewed 4096-node XML guard; 200 pages bound one listing
/// to 20,000 objects. A larger prefix fails as `Incomplete`, asking the
/// caller to narrow the prefix, instead of returning a shortened selection.
pub(super) const MODEL_PREFIX_LIMITS: S3PrefixLimits = S3PrefixLimits {
    page_size: 100,
    max_pages: 200,
    max_objects: 20_000,
    max_page_bytes: 1024 * 1024,
    max_total_bytes: 64 * 1024 * 1024,
};

impl S3Reader {
    /// List an explicitly authorized prefix, detect the model layout from the
    /// listed names (or use `primary`), pin every selected object with a
    /// conditional HEAD and return the complete selection. Versioned and
    /// unversioned buckets are both supported. A full-object SHA-256 checksum
    /// stored with an object becomes declared integrity evidence; otherwise the
    /// file is verified by SHA-256 computed at custody.
    pub async fn select_prefix_model(
        &self,
        prefix: &str,
        primary: Option<&str>,
    ) -> Result<S3PrefixModelSelection, S3PrefixError> {
        Self::check_prefix_request(prefix, &MODEL_PREFIX_LIMITS)?;
        let (objects, _, _) = self.list_checked(prefix, MODEL_PREFIX_LIMITS, true).await?;
        let listed = objects.len();
        let mapped: Vec<(String, &S3PrefixObject)> = objects
            .iter()
            .filter(|object| !object.key().ends_with('/'))
            .filter_map(|object| logical_path(prefix, object.key()).map(|path| (path, object)))
            .filter(|(path, _)| !path.is_empty())
            .collect();
        let paths: Vec<&str> = mapped.iter().map(|(path, _)| path.as_str()).collect();
        let (layout, primary, selected) = plan_layout(&paths, primary)?;
        let mut files = Vec::with_capacity(selected.len());
        let mut pins = Vec::with_capacity(selected.len());
        let mut chosen = Vec::with_capacity(selected.len());
        for logical in &selected {
            let (_, object) = mapped
                .iter()
                .find(|(path, _)| path == logical)
                .ok_or_else(sdk::protocol_failure)?;
            let pinned = self.pin_listed_object(object, logical).await?;
            pins.push((
                object.key().to_owned(),
                pinned.version.clone(),
                pinned.etag.clone(),
                pinned.size,
            ));
            files.push(pinned.manifest.files()[0].clone());
            chosen.push(pinned);
        }
        // The revision value is a digest of every (key, version, ETag, size)
        // pin, which keeps identity bounded for large packages.
        let pins = serde_json::to_vec(&pins).map_err(|_| sdk::protocol_failure())?;
        let source = ArtifactSourceIdentity::new(
            "s3",
            format!(
                "prefix:{}:{}",
                self.explicit_scope_identity(),
                hex::encode(prefix)
            ),
            ArtifactRevisionEvidence::new(
                "s3.prefix_objects.sha256",
                hex::encode(sha2::Sha256::digest(&pins)),
                RevisionStrength::Weak,
            )
            .map_err(S3ReaderError::from)?,
        )
        .map_err(S3ReaderError::from)?;
        let manifest = ArtifactManifest::new(source, files).map_err(S3ReaderError::from)?;
        Ok(S3PrefixModelSelection {
            selection: S3ManifestSelection {
                manifest,
                objects: chosen,
            },
            layout,
            primary,
            listed,
        })
    }

    async fn pin_listed_object(
        &self,
        object: &S3PrefixObject,
        logical_path: &str,
    ) -> Result<S3ObjectSelection, S3ReaderError> {
        let key = self.validated_key(object.key())?;
        let head = sdk::scoped(
            self.store
                .head_object()
                .bucket(&self.bucket)
                .key(key.as_ref())
                .if_match(object.etag())
                .checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled)
                .send(),
        )
        .await
        .map_err(protocol_error)?;
        if head.e_tag() != Some(object.etag())
            || head.content_length() != Some(object.size() as i64)
        {
            return Err(S3ReaderError::Changed);
        }
        let version = head
            .version_id()
            .filter(|version| *version != "null")
            .map(str::to_owned);
        if version
            .as_deref()
            .is_some_and(|version| version.chars().any(char::is_control))
        {
            return Err(S3ReaderError::Changed);
        }
        // Only a whole-object SHA-256 is content evidence; a composite
        // (multipart) checksum describes parts, not the file.
        let stored_sha256 = head
            .checksum_sha256()
            .filter(|_| {
                !matches!(
                    head.checksum_type(),
                    Some(aws_sdk_s3::types::ChecksumType::Composite)
                )
            })
            .filter(|value| !value.contains('-'))
            .and_then(|value| aws_smithy_types::base64::decode(value).ok())
            .filter(|digest| digest.len() == 32)
            .map(|digest| Sha256Evidence::new("s3.checksum.sha256", hex::encode(digest)))
            .transpose()?;
        let verification = if stored_sha256.is_some() {
            FileVerificationRequirement::Sha256
        } else {
            FileVerificationRequirement::CompleteRepresentation
        };
        let revision = serde_json::to_string(&(&version, object.etag(), object.size()))
            .map_err(|_| sdk::protocol_failure())?;
        let source = ArtifactSourceIdentity::new(
            "s3",
            self.object_scope_identity(object.key()),
            ArtifactRevisionEvidence::new(
                "s3.conditional_etag_size",
                revision,
                RevisionStrength::Weak,
            )?,
        )?;
        let manifest = ArtifactManifest::new(
            source,
            vec![ArtifactFile::new(
                logical_path,
                object.key(),
                Some(object.size()),
                stored_sha256,
                verification,
            )?],
        )?;
        Ok(S3ObjectSelection {
            store: Arc::clone(&self.store),
            key,
            bucket: self.bucket.clone(),
            version,
            etag: object.etag().to_owned(),
            size: object.size(),
            timeout: self.timeout,
            parallelism: self.parallelism,
            send_version: false,
            manifest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(paths: &[&str], primary: Option<&str>) -> (S3ModelLayout, String, Vec<String>) {
        plan_layout(paths, primary).unwrap()
    }

    #[test]
    fn single_gguf_with_auxiliaries_ignores_unrelated_files() {
        let (layout, primary, selected) = plan(
            &[
                "model-Q4_K_M.gguf",
                "README.md",
                "LICENSE",
                ".gitattributes",
                "params.json",
                "img.png",
            ],
            None,
        );
        assert_eq!(layout, S3ModelLayout::Gguf);
        assert_eq!(primary, "model-Q4_K_M.gguf");
        assert_eq!(selected, ["README.md", "model-Q4_K_M.gguf", "params.json"]);
    }

    #[test]
    fn several_ggufs_require_an_explicit_primary_and_select_only_it() {
        let paths = ["a-Q4.gguf", "a-Q8.gguf", "README.md"];
        assert!(matches!(
            plan_layout(&paths, None),
            Err(S3ReaderError::Configuration(_))
        ));
        let (_, primary, selected) = plan(&paths, Some("a-Q8.gguf"));
        assert_eq!(primary, "a-Q8.gguf");
        assert_eq!(selected, ["README.md", "a-Q8.gguf"]);
    }

    #[test]
    fn sharded_safetensors_select_every_shard_and_documents_but_not_pickles() {
        let (layout, primary, selected) = plan(
            &[
                "config.json",
                "model-00001-of-00002.safetensors",
                "model-00002-of-00002.safetensors",
                "model.safetensors.index.json",
                "pytorch_model.bin",
                "tokenizer.json",
            ],
            None,
        );
        assert_eq!(layout, S3ModelLayout::Safetensors);
        assert_eq!(primary, "model-00001-of-00002.safetensors");
        assert_eq!(
            selected,
            [
                "config.json",
                "model-00001-of-00002.safetensors",
                "model-00002-of-00002.safetensors",
                "model.safetensors.index.json",
                "tokenizer.json"
            ]
        );
    }

    #[test]
    fn transformers_package_keeps_nested_modules_but_not_sibling_models() {
        let (layout, primary, selected) = plan(
            &[
                "1_Pooling/config.json",
                "config.json",
                "model.safetensors",
                "modules.json",
                "onnx/model.onnx",
                "tokenizer.json",
                "train_script.py",
            ],
            None,
        );
        assert_eq!(layout, S3ModelLayout::Safetensors);
        assert_eq!(primary, "model.safetensors");
        assert_eq!(
            selected,
            [
                "1_Pooling/config.json",
                "config.json",
                "model.safetensors",
                "modules.json",
                "tokenizer.json"
            ]
        );
        let (_, _, selected) = plan(
            &[
                "a/config.json",
                "a/model.safetensors",
                "b/config.json",
                "b/model.safetensors",
            ],
            Some("a/model.safetensors"),
        );
        assert_eq!(selected, ["a/config.json", "a/model.safetensors"]);
    }

    #[test]
    fn diffusers_is_declared_by_model_index_and_drops_shadowed_variants() {
        let (layout, _, selected) = plan(
            &[
                "model_index.json",
                "unet/config.json",
                "unet/diffusion_pytorch_model.safetensors",
                "unet/diffusion_pytorch_model.fp16.safetensors",
                "vae/diffusion_pytorch_model.fp16.safetensors",
            ],
            None,
        );
        assert_eq!(layout, S3ModelLayout::Diffusers);
        assert_eq!(
            selected,
            [
                "model_index.json",
                "unet/config.json",
                "unet/diffusion_pytorch_model.safetensors",
                "vae/diffusion_pytorch_model.fp16.safetensors"
            ]
        );
    }

    #[test]
    fn a_chosen_variant_replaces_its_default_across_components() {
        let paths = [
            "model_index.json",
            "unet/diffusion_pytorch_model.fp16.safetensors",
            "unet/diffusion_pytorch_model.safetensors",
            "vae/diffusion_pytorch_model.fp16.safetensors",
            "vae/diffusion_pytorch_model.safetensors",
        ];
        let (_, primary, selected) = plan(
            &paths,
            Some("unet/diffusion_pytorch_model.fp16.safetensors"),
        );
        assert_eq!(primary, "unet/diffusion_pytorch_model.fp16.safetensors");
        assert_eq!(
            selected,
            [
                "model_index.json",
                "unet/diffusion_pytorch_model.fp16.safetensors",
                "vae/diffusion_pytorch_model.fp16.safetensors"
            ]
        );
        let (_, _, selected) = plan(
            &["model.fp16.safetensors", "model.safetensors"],
            Some("model.fp16.safetensors"),
        );
        assert_eq!(selected, ["model.fp16.safetensors"]);
    }

    #[test]
    fn onnx_selects_graph_with_its_external_data_only() {
        let (layout, primary, selected) = plan(
            &[
                "onnx/model.onnx",
                "onnx/model.onnx_data",
                "onnx/other.bin",
                "config.json",
            ],
            None,
        );
        assert_eq!(layout, S3ModelLayout::Onnx);
        assert_eq!(primary, "onnx/model.onnx");
        assert_eq!(selected, ["onnx/model.onnx", "onnx/model.onnx_data"]);
    }

    #[test]
    fn missing_weights_and_foreign_primary_are_refused_with_reasons() {
        assert!(plan_layout(&["README.md"], None).is_err());
        assert!(plan_layout(&["a.gguf"], Some("b.gguf")).is_err());
        assert!(plan_layout(&["a.gguf", "notes.txt"], Some("notes.txt")).is_err());
    }

    #[test]
    fn prefix_mapping_treats_unterminated_prefixes_as_directories() {
        assert_eq!(
            logical_path("m/llama", "m/llama/a.gguf").as_deref(),
            Some("a.gguf")
        );
        assert_eq!(logical_path("m/llama", "m/llama-2/a.gguf"), None);
        assert_eq!(
            logical_path("m/llama/", "m/llama/x/a.json").as_deref(),
            Some("x/a.json")
        );
        assert_eq!(
            logical_path("m/a.gguf", "m/a.gguf").as_deref(),
            Some("a.gguf")
        );
        assert_eq!(logical_path("", "a.gguf").as_deref(), Some("a.gguf"));
    }
}
