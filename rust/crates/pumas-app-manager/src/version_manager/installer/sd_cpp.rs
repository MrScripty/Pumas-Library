//! stable-diffusion.cpp builds (ADR 0011): the verified download set of one
//! build and its extraction into a version directory.
//!
//! A build is a set of upstream files, not one archive: the Windows CUDA zip
//! needs upstream's separate CUDA runtime zip beside it, and the Linux CUDA
//! build is upstream's container image, whose layers are content-addressed
//! blobs. Every file is verified against its publisher's SHA-256 (the GitHub
//! release asset digest, or the image's blob digest) before it is used.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};

use pumas_library::acquisition::{
    AcquisitionHttpSource, ArtifactFile, ArtifactManifest, ArtifactRevisionEvidence,
    ArtifactSourceIdentity, FileVerificationRequirement, GitHubReleaseAssetSelection,
    RevisionStrength, Sha256Evidence,
};
use pumas_library::sd_cpp_distribution as distribution;
use pumas_library::sha256::Sha256Digest;
use pumas_library::{PumasError, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{ExtractionBudget, VersionInstaller};

/// How a build's verified files become a version directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SdCppSet {
    /// Upstream release zips, extracted in order into one directory.
    Archives,
    /// The layers of upstream's container image, applied in order.
    ImageLayers,
}

/// The verified download set of one build.
pub(super) struct SdCppDownload {
    pub manifest: ArtifactManifest,
    pub sources: Vec<AcquisitionHttpSource>,
    pub set: SdCppSet,
    pub build: distribution::SdBuild,
    /// The NVIDIA CUDA library wheels of the Linux CUDA build, downloaded after
    /// its image layer.
    pub cuda: Option<super::onnx_cuda::CudaWheelSelection>,
}

fn refused(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// The build a tag names, on a platform upstream publishes for.
pub(super) fn build_of(tag: &str) -> Result<distribution::SdBuild> {
    if let Some(reason) = distribution::host_unavailable_reason() {
        return Err(refused(reason));
    }
    distribution::SdBuild::from_tag(tag).ok_or_else(|| {
        refused(format!(
            "stable-diffusion.cpp tag {tag} does not name a build (+cuda, +cuda12, +vulkan, \
             +rocm, +metal, +cpu)"
        ))
    })
}

/// The release zips a GitHub build needs, in extraction order.
pub(super) fn archive_names(
    tag: &str,
    build: distribution::SdBuild,
    assets: &[pumas_library::network::GitHubAsset],
) -> Result<Vec<String>> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let main = distribution::select_asset(assets, build, os, arch).ok_or_else(|| {
        refused(format!(
            "stable-diffusion.cpp release {tag} publishes no {} archive for {os}-{arch}",
            build.label()
        ))
    })?;
    let mut names = vec![main.name.clone()];
    if build == distribution::SdBuild::Cuda12 {
        names.push(distribution::WINDOWS_CUDA_RUNTIME_ASSET.to_owned());
    }
    Ok(names)
}

/// One download set from the verified selections of a build's release zips.
pub(super) fn archive_download(
    build: distribution::SdBuild,
    selections: Vec<GitHubReleaseAssetSelection>,
) -> Result<SdCppDownload> {
    let invalid = |error: pumas_library::acquisition::ManifestValidationError| {
        refused(format!(
            "The stable-diffusion.cpp download set is not a valid selection: {error}"
        ))
    };
    let first = selections
        .first()
        .ok_or_else(|| refused("No stable-diffusion.cpp archive was selected"))?;
    let mut files = Vec::new();
    let mut sources = Vec::new();
    let mut set = Sha256::new();
    for selection in &selections {
        let file = selection
            .manifest()
            .files()
            .first()
            .ok_or_else(|| refused("A verified release selection has no file"))?;
        set.update(selection.manifest().source().revision().value().as_bytes());
        set.update(b"\0");
        set.update(file.logical_path().as_bytes());
        set.update(b"\0");
        set.update(
            file.expected_sha256()
                .map(|digest| digest.value())
                .unwrap_or_default()
                .as_bytes(),
        );
        set.update(b"\n");
        files.push(file.clone());
        sources.push(AcquisitionHttpSource {
            url: selection.download_url().to_owned(),
            authorization: None,
        });
    }
    let manifest = if selections.len() == 1 {
        first.manifest().clone()
    } else {
        let source = ArtifactSourceIdentity::new(
            "github-release",
            first.manifest().source().source_id(),
            ArtifactRevisionEvidence::new(
                "pumas.sd_cpp.release_set.sha256",
                Sha256Digest::from_bytes(set.finalize().into()).to_string(),
                RevisionStrength::Weak,
            )
            .map_err(invalid)?,
        )
        .map_err(invalid)?;
        ArtifactManifest::new(source, files).map_err(invalid)?
    };
    Ok(SdCppDownload {
        manifest,
        sources,
        set: SdCppSet::Archives,
        build,
        cuda: None,
    })
}

/// The bound on the registry documents that declare no size: the token answer
/// and the tag's index. A manifest and the image configuration are read at
/// the size their descriptor declares.
const MAX_UNDECLARED_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "mediaType", default)]
    media_type: Option<String>,
    digest: String,
    size: u64,
    #[serde(default)]
    platform: Option<Platform>,
}

#[derive(Deserialize)]
struct Platform {
    architecture: String,
    os: String,
}

#[derive(Deserialize)]
struct Document {
    #[serde(default)]
    manifests: Vec<Descriptor>,
    #[serde(default)]
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
}

#[derive(Deserialize)]
struct ImageConfig {
    config: ImageConfigBody,
    #[serde(default)]
    history: Vec<HistoryEntry>,
}

/// One build step of the image; steps that made no layer are marked empty.
#[derive(Deserialize)]
struct HistoryEntry {
    #[serde(default)]
    created_by: Option<String>,
    #[serde(default)]
    empty_layer: bool,
}

/// The layer the image's build step that copied `sd.cpp/bin` produced: the
/// server and its own libraries. The image's other layers (its base system and
/// NVIDIA's CUDA packages) are not downloaded.
fn bin_layer_index(history: &[HistoryEntry], layer_count: usize) -> Result<usize> {
    let steps: Vec<&HistoryEntry> = history.iter().filter(|step| !step.empty_layer).collect();
    if steps.len() != layer_count {
        return Err(refused(format!(
            "The image's build history names {} layers and its manifest {layer_count}; Pumas \
             cannot tell which layer holds the server",
            steps.len()
        )));
    }
    let matches: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter(|(_, step)| {
            step.created_by
                .as_deref()
                .is_some_and(|command| command.contains(distribution::OCI_BIN_STEP))
        })
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [only] => Ok(*only),
        [] => Err(refused(
            "The image's build history has no step that copies the server into /sd.cpp/bin",
        )),
        _ => Err(refused(
            "The image's build history copies the server into /sd.cpp/bin in more than one step",
        )),
    }
}

/// Resolve the newest release of each NVIDIA library wheel the image was
/// built against, in the image's CUDA major version and at least the version
/// its configuration names. NVIDIA publishes these wheels without further
/// NVIDIA dependencies; the library check after extraction proves the set
/// covers everything the build loads.
pub(super) async fn resolve_cuda_wheels(
    sources: &super::onnx_cuda::CudaWheelSources,
    tag: &str,
    requirement: &distribution::CudaRequirement,
) -> Result<super::onnx_cuda::CudaWheelSelection> {
    use super::onnx_cuda::{CudaWheelSelection, RequirementsSource, SelectedWheel};
    use super::python_index::{
        best_wheel, platform_versions, PackageIndex, PyVersion, WheelPlatform,
    };
    let platform = WheelPlatform::cuda_host().ok_or_else(|| {
        refused("NVIDIA's CUDA library wheels exist only for Linux and Windows x64")
    })?;
    let index = PackageIndex::new(
        &sources.wheel_index,
        sources.client()?,
        sources.cache.clone(),
    )?;
    let mut wheels = Vec::new();
    for (project, minimum) in &requirement.wheels {
        let (project, minimum) = (project.as_str(), minimum.as_str());
        let minimum_version = PyVersion::parse(minimum)
            .ok_or_else(|| refused(format!("{minimum} is not a Python package version")))?;
        let files = index
            .files(project)
            .await?
            .ok_or_else(|| refused(format!("{} has no project {project}", index.display())))?;
        let version = platform_versions(&files, platform)
            .into_iter()
            .find(|version| {
                version.major() == minimum_version.major() && *version >= minimum_version
            })
            .ok_or_else(|| {
                refused(format!(
                    "{} has no {project} wheel for {} at {minimum} or a newer {}.x release",
                    index.display(),
                    platform.id(),
                    minimum_version.major()
                ))
            })?;
        let file = best_wheel(&files, &version, platform).ok_or_else(|| {
            refused(format!(
                "{project} {} has no wheel for {}",
                version.as_str(),
                platform.id()
            ))
        })?;
        let sha256 = file.sha256.clone().ok_or_else(|| {
            refused(format!(
                "{} publishes no SHA-256 for {}; Pumas installs only verified files",
                index.display(),
                file.filename
            ))
        })?;
        wheels.push(SelectedWheel {
            project: project.to_string(),
            version: version.as_str().to_owned(),
            filename: file.filename.clone(),
            url: file.url.to_string(),
            sha256,
            size: file.size,
        });
    }
    Ok(CudaWheelSelection {
        schema_version: super::onnx_cuda::SELECTION_SCHEMA,
        tag: tag.to_owned(),
        platform: platform.id().to_owned(),
        cuda_major: requirement.cuda_major,
        requirements: RequirementsSource {
            index: index.display(),
            project: "stable-diffusion.cpp".to_owned(),
            version: tag.to_owned(),
            wheel: distribution::OCI_IMAGE.to_owned(),
            requires: requirement
                .wheels
                .iter()
                .map(|(project, minimum)| {
                    let next_major = minimum
                        .split('.')
                        .next()
                        .and_then(|major| major.parse::<u64>().ok())
                        .map_or(0, |major| major + 1);
                    format!("{project}>={minimum},<{next_major}")
                })
                .collect(),
            runtime: None,
        },
        wheels,
    })
}

#[derive(Deserialize)]
struct ImageConfigBody {
    #[serde(rename = "Labels", default)]
    labels: Option<HashMap<String, String>>,
    #[serde(rename = "Env", default)]
    env: Vec<String>,
}

const INDEX_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";
const LAYER_TYPES: [&str; 2] = [
    "application/vnd.oci.image.layer.v1.tar+gzip",
    "application/vnd.docker.image.rootfs.diff.tar.gzip",
];

/// The hexadecimal SHA-256 a `sha256:` digest names.
fn digest_hex(digest: &str) -> Result<&str> {
    digest
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| refused(format!("The image names an unsupported digest {digest}")))
}

/// A registry document's identity when a descriptor names it.
struct Expected<'a> {
    digest: &'a str,
    size: u64,
}

async fn registry_get(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    accept: &str,
    expected: Option<Expected<'_>>,
) -> Result<Vec<u8>> {
    let limit = match &expected {
        Some(expected) => usize::try_from(expected.size).map_err(|_| {
            refused(format!(
                "The image document {url} declares an impossible size"
            ))
        })?,
        None => MAX_UNDECLARED_DOCUMENT_BYTES,
    };
    let mut request = client.get(url).header(reqwest::header::ACCEPT, accept);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| refused(format!("Could not read {url}: {error}")))?;
    if !response.status().is_success() {
        return Err(refused(format!(
            "The image registry answered {} for {url}",
            response.status()
        )));
    }
    let mut body = Vec::new();
    let mut stream = response;
    while let Some(chunk) = stream
        .chunk()
        .await
        .map_err(|error| refused(format!("Could not read {url}: {error}")))?
    {
        if body.len() + chunk.len() > limit {
            return Err(refused(format!(
                "The image registry document {url} is larger than {limit} bytes{}",
                if expected.is_some() {
                    ", the size its descriptor declares"
                } else {
                    ""
                }
            )));
        }
        body.extend_from_slice(&chunk);
    }
    if let Some(expected) = expected {
        if body.len() as u64 != expected.size {
            return Err(refused(format!(
                "The image document {url} is {} bytes, not the {} its descriptor declares",
                body.len(),
                expected.size
            )));
        }
        let actual = Sha256Digest::of(&body).to_string();
        if actual != digest_hex(expected.digest)? {
            return Err(refused(format!(
                "The image document {url} does not match its digest {}",
                expected.digest
            )));
        }
    }
    Ok(body)
}

/// The download set of the Linux CUDA build: every layer of upstream's image
/// for linux/amd64, after checking the image was built from `tag`'s commit.
pub(super) async fn image_download(
    client: &reqwest::Client,
    tag: &str,
    wheel_sources: &super::onnx_cuda::CudaWheelSources,
) -> Result<SdCppDownload> {
    let registry = distribution::OCI_REGISTRY;
    let repository = distribution::OCI_REPOSITORY;
    let token_url = format!("https://{registry}/token?scope=repository:{repository}:pull");
    let token: TokenResponse = serde_json::from_slice(
        &registry_get(client, &token_url, None, "application/json", None).await?,
    )
    .map_err(|error| refused(format!("The image registry token is malformed: {error}")))?;
    let token = token.token;
    let base = format!("https://{registry}/v2/{repository}");
    let top: Document = serde_json::from_slice(
        &registry_get(
            client,
            &format!("{base}/manifests/{}", distribution::OCI_TAG),
            Some(&token),
            INDEX_TYPES,
            None,
        )
        .await?,
    )
    .map_err(|error| refused(format!("The image index is malformed: {error}")))?;
    let manifest_entry = if top.config.is_some() {
        return Err(refused(
            "The stable-diffusion.cpp image tag names a single manifest without a platform; \
             Pumas reads the linux/amd64 entry of its index",
        ));
    } else {
        top.manifests
            .iter()
            .find(|entry| {
                entry
                    .platform
                    .as_ref()
                    .is_some_and(|p| p.os == "linux" && p.architecture == "amd64")
            })
            .ok_or_else(|| {
                refused("The stable-diffusion.cpp CUDA image has no linux/amd64 manifest")
            })?
    };
    let manifest_digest = manifest_entry.digest.clone();
    let manifest: Document = serde_json::from_slice(
        &registry_get(
            client,
            &format!("{base}/manifests/{manifest_digest}"),
            Some(&token),
            INDEX_TYPES,
            Some(Expected {
                digest: &manifest_digest,
                size: manifest_entry.size,
            }),
        )
        .await?,
    )
    .map_err(|error| refused(format!("The image manifest is malformed: {error}")))?;
    let config = manifest
        .config
        .as_ref()
        .ok_or_else(|| refused("The image manifest names no configuration"))?;
    let image_config: ImageConfig = serde_json::from_slice(
        &registry_get(
            client,
            &format!("{base}/blobs/{}", config.digest),
            Some(&token),
            "application/json",
            Some(Expected {
                digest: &config.digest,
                size: config.size,
            }),
        )
        .await?,
    )
    .map_err(|error| refused(format!("The image configuration is malformed: {error}")))?;
    let requirement = distribution::cuda_requirement(&image_config.config.env).map_err(refused)?;
    let revision = image_config
        .config
        .labels
        .unwrap_or_default()
        .remove(distribution::OCI_REVISION_LABEL)
        .ok_or_else(|| {
            refused(format!(
                "The stable-diffusion.cpp CUDA image carries no {} label, so its commit is unknown",
                distribution::OCI_REVISION_LABEL
            ))
        })?;
    if !distribution::image_matches_release(&revision, tag) {
        return Err(refused(format!(
            "Upstream's CUDA image {} is now built from commit {}, not from {tag}'s; it publishes \
             the newest commit only. Refresh the stable-diffusion.cpp versions and install the \
             newest release's +cuda build",
            distribution::OCI_IMAGE,
            revision.chars().take(12).collect::<String>()
        )));
    }
    let invalid = |error: pumas_library::acquisition::ManifestValidationError| {
        refused(format!(
            "The stable-diffusion.cpp image download set is not a valid selection: {error}"
        ))
    };
    let bin = bin_layer_index(&image_config.history, manifest.layers.len())?;
    let cuda = resolve_cuda_wheels(wheel_sources, tag, &requirement).await?;
    let mut files = Vec::new();
    let mut sources = Vec::new();
    let mut set = Sha256::new();
    set.update(manifest_digest.as_bytes());
    for (index, layer) in manifest
        .layers
        .iter()
        .enumerate()
        .filter(|(index, _)| *index == bin)
    {
        if !layer
            .media_type
            .as_deref()
            .is_some_and(|kind| LAYER_TYPES.contains(&kind))
        {
            return Err(refused(format!(
                "Image layer {} has media type {:?}; Pumas extracts gzip tar layers only",
                layer.digest, layer.media_type
            )));
        }
        let hex = digest_hex(&layer.digest)?;
        files.push(
            ArtifactFile::new(
                format!("layers/{index:02}-{hex}.tar.gz"),
                format!("oci:{registry}/{repository}@{}", layer.digest),
                Some(layer.size),
                Some(Sha256Evidence::new("oci.blob.digest", hex).map_err(invalid)?),
                FileVerificationRequirement::Sha256,
            )
            .map_err(invalid)?,
        );
        sources.push(AcquisitionHttpSource {
            url: format!("{base}/blobs/{}", layer.digest),
            authorization: Some(format!("Bearer {token}")),
        });
    }
    for wheel in &cuda.wheels {
        set.update(b"\n");
        set.update(wheel.filename.as_bytes());
        set.update(b"\0");
        set.update(wheel.sha256.as_bytes());
        files.push(
            ArtifactFile::new(
                wheel.filename.clone(),
                format!("python-index:{}:{}", wheel.project, wheel.filename),
                wheel.size,
                Some(
                    Sha256Evidence::new("python.package_index.sha256", wheel.sha256.clone())
                        .map_err(invalid)?,
                ),
                FileVerificationRequirement::Sha256,
            )
            .map_err(invalid)?,
        );
        sources.push(AcquisitionHttpSource {
            url: wheel.url.clone(),
            authorization: None,
        });
    }
    let source = ArtifactSourceIdentity::new(
        "oci",
        format!("{registry}/{repository}"),
        ArtifactRevisionEvidence::new(
            "pumas.sd_cpp.cuda_set.sha256",
            Sha256Digest::from_bytes(set.finalize().into()).to_string(),
            RevisionStrength::Weak,
        )
        .map_err(invalid)?,
    )
    .map_err(invalid)?;
    Ok(SdCppDownload {
        manifest: ArtifactManifest::new(source, files).map_err(invalid)?,
        sources,
        set: SdCppSet::ImageLayers,
        build: distribution::SdBuild::Cuda,
        cuda: Some(cuda),
    })
}

/// The bound on what the image layers may extract: the sum of their
/// compressed sizes times the native archive expansion ratio.
fn layer_budget(files: &[File]) -> Result<ExtractionBudget> {
    let mut compressed = 0u64;
    for file in files {
        compressed = compressed.saturating_add(
            file.metadata()
                .map_err(|error| PumasError::Other(format!("layer size unreadable: {error}")))?
                .len(),
        );
    }
    Ok(ExtractionBudget::for_archive_bytes(compressed))
}

/// The file name a symlink in the image points to, when it points beside
/// itself (`libcublas.so.12 -> libcublas.so.12.6.4.1`).
fn sibling_target(target: &Path) -> Option<PathBuf> {
    let mut components = target.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => Some(PathBuf::from(name)),
        _ => None,
    }
}

/// Apply the image layers in order, keeping only the files
/// [`distribution::oci_install_path`] takes. A later layer's whiteout removes
/// a file an earlier layer added.
fn extract_image_layers(files: Vec<File>, stage: &Path) -> Result<()> {
    let mut budget = layer_budget(&files)?;
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    for file in files {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(BufReader::new(file)));
        let entries = archive
            .entries()
            .map_err(|error| refused(format!("Image layer is not a tar archive: {error}")))?;
        for entry in entries {
            let mut entry =
                entry.map_err(|error| refused(format!("Image layer entry unreadable: {error}")))?;
            let path = entry
                .path()
                .map_err(|error| refused(format!("Image layer entry path unreadable: {error}")))?
                .to_string_lossy()
                .into_owned();
            let name = path.rsplit('/').next().unwrap_or_default();
            if let Some(removed) = name.strip_prefix(".wh.") {
                let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
                let whited = if parent.is_empty() {
                    removed.to_owned()
                } else {
                    format!("{parent}/{removed}")
                };
                if let Some(target) = distribution::oci_install_path(&whited) {
                    let target = stage.join(target);
                    if target.symlink_metadata().is_ok() {
                        std::fs::remove_file(&target)
                            .map_err(|error| PumasError::io_with_path(error, &target))?;
                    }
                    links.retain(|(link, _)| link != &target);
                }
                continue;
            }
            let Some(relative) = distribution::oci_install_path(&path) else {
                continue;
            };
            let destination = stage.join(&relative);
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                continue;
            }
            budget.admit(entry.size())?;
            // A later entry for the same name replaces the earlier one, as an
            // image's layers apply; that includes a link not yet created.
            links.retain(|(link, _)| link != &destination);
            if destination.symlink_metadata().is_ok() {
                std::fs::remove_file(&destination)
                    .map_err(|error| PumasError::io_with_path(error, &destination))?;
            }
            if kind.is_symlink() {
                let target = entry
                    .link_name()
                    .map_err(|error| refused(format!("Image link unreadable: {error}")))?
                    .ok_or_else(|| refused(format!("Image link {path} has no target")))?;
                let target = sibling_target(&target).ok_or_else(|| {
                    refused(format!(
                        "Image link {path} points outside its directory; Pumas keeps only links \
                         between the runtime's own libraries"
                    ))
                })?;
                links.push((destination, target));
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let declared = entry.size();
            let mut output = File::create(&destination)
                .map_err(|error| PumasError::io_with_path(error, &destination))?;
            let written = std::io::copy(
                &mut (&mut entry).take(declared.saturating_add(1)),
                &mut output,
            )
            .map_err(|error| PumasError::io_with_path(error, &destination))?;
            if written != declared {
                return Err(refused(format!(
                    "Image file {path} does not match its declared size of {declared} bytes"
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = entry.header().mode().unwrap_or(0o644) & 0o755;
                std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(mode))
                    .map_err(|error| PumasError::io_with_path(error, &destination))?;
            }
        }
    }
    for (link, target) in links {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link)
            .map_err(|error| PumasError::io_with_path(error, &link))?;
        #[cfg(not(unix))]
        {
            let _ = (link, target);
            return Err(refused(
                "The stable-diffusion.cpp image build exists for Linux only",
            ));
        }
    }
    Ok(())
}

/// Extract a build's verified files into the empty `stage` and check that the
/// result is a server this host can run.
pub(super) fn extract(
    download_set: SdCppSet,
    build: distribution::SdBuild,
    cuda: Option<&super::onnx_cuda::CudaWheelSelection>,
    mut files: Vec<File>,
    stage: &Path,
) -> Result<()> {
    match download_set {
        SdCppSet::Archives => {
            for file in files {
                VersionInstaller::extract_zip_from(file, stage)?;
            }
            VersionInstaller::validate_native_output(stage)?;
            VersionInstaller::hoist_single_archive_root(stage)?;
            hoist_server_directory(stage)?;
        }
        SdCppSet::ImageLayers => {
            let selection =
                cuda.ok_or_else(|| refused("The CUDA build's library wheels were not selected"))?;
            let wheels = files.split_off(1);
            extract_image_layers(files, stage)?;
            let platform = super::python_index::WheelPlatform::cuda_host()
                .ok_or_else(|| refused("NVIDIA's CUDA library wheels exist only for x64"))?;
            super::onnx_cuda::extract_libraries(wheels, selection, stage, platform)?;
        }
    }
    VersionInstaller::validate_native_output(stage)?;
    let entry = stage.join(distribution::entry_relative_path());
    let metadata = std::fs::symlink_metadata(&entry).map_err(|_| {
        refused(format!(
            "The stable-diffusion.cpp {} build has no {}; it is not a server build",
            build.label(),
            distribution::entry_relative_path()
        ))
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(refused(
            "The stable-diffusion.cpp server in the build is empty or not a file",
        ));
    }
    VersionInstaller::make_binary_executable(&entry)?;
    if cfg!(target_os = "linux") {
        let host_nvidia = distribution::HostGpu::probe().nvidia;
        if let Some(reason) = distribution::link_refusal(
            stage,
            build,
            host_nvidia,
            pumas_library::native_elf::host_library,
        )
        .map_err(|error| refused(format!("The extracted build cannot be read: {error}")))?
        {
            return Err(refused(reason));
        }
    }
    Ok(())
}

/// Some upstream archives keep the server under `build/bin/` beside start
/// scripts. Move the directory that holds the server to the version root,
/// where the launcher and the binaries' `$ORIGIN` run path expect it.
fn hoist_server_directory(stage: &Path) -> Result<()> {
    let entry = distribution::entry_relative_path();
    if stage.join(entry).exists() {
        return Ok(());
    }
    let nested = stage.join("build").join("bin");
    if !nested.join(entry).is_file() {
        return Ok(());
    }
    for child in
        std::fs::read_dir(&nested).map_err(|error| PumasError::io_with_path(error, &nested))?
    {
        let child = child.map_err(|error| PumasError::io_with_path(error, &nested))?;
        let destination = stage.join(child.file_name());
        if destination.symlink_metadata().is_ok() {
            return Err(refused(format!(
                "The archive holds {} both at its root and beside its server",
                child.file_name().to_string_lossy()
            )));
        }
        std::fs::rename(child.path(), &destination)
            .map_err(|error| PumasError::io_with_path(error, &destination))?;
    }
    let build = stage.join("build");
    std::fs::remove_dir(&nested).map_err(|error| PumasError::io_with_path(error, &nested))?;
    std::fs::remove_dir(&build).map_err(|error| PumasError::io_with_path(error, &build))
}

#[cfg(test)]
#[path = "sd_cpp_tests.rs"]
mod tests;
