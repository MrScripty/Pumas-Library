//! ONNX Runtime releases from Microsoft's Python wheels, and the order in
//! which Pumas asks its release sources.
//!
//! Microsoft publishes every ONNX Runtime release as Python wheels: the CPU
//! build as `onnxruntime` on PyPI, and the CUDA builds as `onnxruntime-gpu`,
//! one CUDA major version on PyPI and the other on its `onnxruntime-cuda-12`
//! or `onnxruntime-cuda-13` feed. Each wheel carries the release's native
//! library and execution provider libraries under `onnxruntime/capi/`, the
//! files the GitHub release archives carry under `lib/`. Pumas reads a wheel
//! as a zip file and keeps only those libraries and the license files; it
//! needs no Python and runs no code from the wheel.
//!
//! Releases are listed from the package indexes first, and from the
//! `microsoft/onnxruntime` GitHub releases only when the indexes cannot list
//! any: that repository returned 404 from 2026-11-17, and a listing cached
//! from it would name archives that can no longer be downloaded. Each listed
//! build carries the source it came from (a `.whl` asset or a release
//! archive), and an install downloads from that source. When no source can
//! list releases, the error names each source and why it failed.
//!
//! Nothing is pinned: every final release that exports the C API Pumas
//! requests and has a wheel for the host is listed. Every wheel needs the
//! SHA-256 its index publishes; an install refuses one without it.

use super::onnx_cuda::{
    copy_entry, hash_file, is_link, valid_sha256, CudaWheelSources, SelectedWheel, ORT_GPU_PROJECT,
};
use super::python_index::{
    best_wheel, platform_versions, IndexFile, PackageIndex, PyVersion, WheelPlatform,
};
use super::{path_exists_sync, ExtractionBudget};
use pumas_library::acquisition::{
    ArtifactFile, ArtifactManifest, ArtifactRevisionEvidence, ArtifactSourceIdentity,
    FileVerificationRequirement, RevisionStrength, Sha256Evidence,
};
use pumas_library::config::AppId;
use pumas_library::network::{GitHubAsset, GitHubClient, GitHubRelease, ReleaseListing};
use pumas_library::onnx_runtime_distribution::{self as distribution, OnnxRuntimeVariant};
use pumas_library::{PumasError, Result};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

/// The Python project of ONNX Runtime's CPU build.
pub(super) const ORT_CPU_PROJECT: &str = "onnxruntime";
/// The record, relative to a version installed from a wheel, of the wheel and
/// the libraries taken from it.
pub(super) const SOURCE_RECORD: &str = "onnxruntime-source.json";
const RECORD_SCHEMA: u32 = 1;

/// How long a listing waits for the package indexes.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListingDeadlines {
    /// For the CPU build index. An index that has not answered by then is
    /// passed over for the GitHub releases.
    pub(super) runtime_index: Duration,
    /// For the CUDA build indexes, from the start of the listing. They are
    /// read while the CPU index is, so a slow feed delays no CPU build.
    pub(super) cuda_indexes: Duration,
}

impl ListingDeadlines {
    pub(super) const LISTING: Self = Self {
        runtime_index: Duration::from_secs(20),
        cuda_indexes: Duration::from_secs(10),
    };
}
/// License and notice files kept from the wheel's `onnxruntime/` package.
const WHEEL_NOTICES: [&str; 3] = ["LICENSE", "ThirdPartyNotices.txt", "Privacy.md"];

fn refused(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// An error with the cause a network failure carries.
fn describe(error: &PumasError) -> String {
    match error {
        PumasError::Network {
            message,
            cause: Some(cause),
        } => format!("{message}: {cause}"),
        other => other.to_string(),
    }
}

/// Whether a listed build comes from a package index (its asset is a wheel)
/// rather than a GitHub release archive.
pub(crate) fn is_wheel_release(release: &GitHubRelease) -> bool {
    matches!(release.assets.as_slice(), [asset] if asset.name.ends_with(".whl"))
}

/// List ONNX Runtime builds from the first release source that lists any:
/// the Python package indexes, then the GitHub releases. Fails with every
/// source's reason when none does. A GitHub listing whose refresh failed is
/// the cached one, with the reason.
pub(crate) async fn list_releases(
    sources: &CudaWheelSources,
    github: &Arc<GitHubClient>,
    force_refresh: bool,
) -> Result<ReleaseListing> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let mut failures = Vec::new();
    match WheelPlatform::host() {
        None => failures.push(format!(
            "Python package indexes: Microsoft publishes no ONNX Runtime wheels for {os}-{arch}"
        )),
        Some(platform) => {
            match list_index_releases(sources, platform, ListingDeadlines::LISTING).await {
                Ok(releases) => return Ok(ReleaseListing::current(releases)),
                Err(error) => failures.push(format!(
                    "Python package indexes ({}): {}",
                    sources.runtime_index,
                    describe(&error)
                )),
            }
        }
    }
    warn!(
        "Listing ONNX Runtime from its GitHub releases instead: {}",
        failures.join("; ")
    );
    let repository = AppId::OnnxRuntime.github_repo();
    match github
        .release_listing_for_app(AppId::OnnxRuntime, force_refresh)
        .await
    {
        Ok(listing) if !listing.releases.is_empty() => return Ok(listing),
        Ok(_) => failures.push(format!(
            "GitHub releases ({repository}): no release has a compatible build for {os}-{arch}"
        )),
        Err(error) => failures.push(format!(
            "GitHub releases ({repository}): {}",
            describe(&error)
        )),
    }
    Err(PumasError::Network {
        message: format!(
            "No ONNX Runtime release source could list releases. {}",
            failures.join(". ")
        ),
        cause: None,
    })
}

/// The ONNX Runtime builds the package indexes publish for `platform`, newest
/// release first, shaped like the GitHub listing: one entry per build,
/// tagged `v<version>+<variant>`, with its wheel as the only asset.
///
/// A CUDA build is listed when PyPI or the feed of its CUDA major version
/// has an `onnxruntime-gpu` wheel of the release for the host; which CUDA
/// major a wheel was built for is in its metadata, so the listing's install
/// state lookup (see `onnx_cuda_availability`) says whether it installs.
pub(super) async fn list_index_releases(
    sources: &CudaWheelSources,
    platform: WheelPlatform,
    deadlines: ListingDeadlines,
) -> Result<Vec<GitHubRelease>> {
    use futures::StreamExt;
    let started = tokio::time::Instant::now();
    let client = sources.client()?;
    let runtime_index = PackageIndex::new(
        &sources.runtime_index,
        client.clone(),
        sources.cache.clone(),
    )?;
    // The CUDA build indexes are optional to a listing: they are read at the
    // same time as the CPU index, and one that has not answered by the
    // deadline adds no builds to this listing.
    let cuda_reads = futures::stream::FuturesUnordered::new();
    if platform.has_cuda_builds() {
        let variants = [OnnxRuntimeVariant::Cuda12, OnnxRuntimeVariant::Cuda13];
        for variant in variants {
            let Some(major) = variant.cuda_major() else {
                continue;
            };
            for template in &sources.requirement_indexes {
                let index = PackageIndex::new(
                    &template.replace("{major}", &major.to_string()),
                    client.clone(),
                    sources.cache.clone(),
                )?;
                cuda_reads.push(read_gpu_index(cuda_reads.len(), variant, index));
            }
        }
    }
    let cuda_index_count = cuda_reads.len();
    let cuda = cuda_reads
        .take_until(tokio::time::sleep_until(started + deadlines.cuda_indexes))
        .collect::<Vec<_>>();
    let cpu = tokio::time::timeout(
        deadlines.runtime_index,
        runtime_index.files(ORT_CPU_PROJECT),
    );
    let (cpu, mut cuda) = tokio::join!(cpu, cuda);
    let files = cpu
        .map_err(|_| PumasError::Network {
            message: format!(
                "{} did not answer within {} seconds",
                runtime_index.display(),
                deadlines.runtime_index.as_secs()
            ),
            cause: None,
        })??
        .ok_or_else(|| {
            refused(format!(
                "{} has no project {ORT_CPU_PROJECT}",
                runtime_index.display()
            ))
        })?;
    let mut builds = BTreeMap::new();
    add_builds(
        &mut builds,
        &runtime_index,
        &files,
        OnnxRuntimeVariant::Cpu,
        platform,
    );
    if builds.is_empty() {
        return Err(refused(format!(
            "{} lists no final {ORT_CPU_PROJECT} 1.{} or newer wheel for {}",
            runtime_index.display(),
            distribution::C_API_VERSION,
            platform.id()
        )));
    }
    if cuda.len() < cuda_index_count {
        warn!(
            "{} of {cuda_index_count} CUDA build indexes did not answer within {} seconds; \
             their builds are missing from this listing",
            cuda_index_count - cuda.len(),
            deadlines.cuda_indexes.as_secs()
        );
    }
    // PyPI before the feed: an earlier index lists a build first.
    cuda.sort_by_key(|(order, ..)| *order);
    for (_, variant, index, files) in cuda {
        match files {
            Ok(Some(files)) => add_builds(&mut builds, &index, &files, variant, platform),
            Ok(None) => {}
            // The CPU builds still list; the CUDA builds this index would add
            // are missing until it answers.
            Err(error) => warn!(
                "Could not list {ORT_GPU_PROJECT} on {}: {}",
                index.display(),
                describe(&error)
            ),
        }
    }
    Ok(builds.into_values().collect())
}

type GpuIndexRead = (
    usize,
    OnnxRuntimeVariant,
    PackageIndex,
    Result<Option<Vec<IndexFile>>>,
);

async fn read_gpu_index(
    order: usize,
    variant: OnnxRuntimeVariant,
    index: PackageIndex,
) -> GpuIndexRead {
    let files = index.files(ORT_GPU_PROJECT).await;
    (order, variant, index, files)
}

type BuildKey = (Reverse<semver::Version>, usize);

/// Add the builds of `variant` that `files` has host wheels for, unless an
/// earlier index already listed them.
fn add_builds(
    builds: &mut BTreeMap<BuildKey, GitHubRelease>,
    index: &PackageIndex,
    files: &[IndexFile],
    variant: OnnxRuntimeVariant,
    platform: WheelPlatform,
) {
    let position = OnnxRuntimeVariant::ALL
        .iter()
        .position(|candidate| *candidate == variant)
        .unwrap_or(usize::MAX);
    for version in platform_versions(files, platform) {
        let Some(release) = version
            .to_semver()
            .filter(distribution::is_compatible_version)
        else {
            continue;
        };
        let key = (Reverse(release.clone()), position);
        if builds.contains_key(&key) {
            continue;
        }
        if let Some(file) = best_wheel(files, &version, platform) {
            builds.insert(key, listed_build(index, &release, variant, file));
        }
    }
}

fn listed_build(
    index: &PackageIndex,
    release: &semver::Version,
    variant: OnnxRuntimeVariant,
    file: &IndexFile,
) -> GitHubRelease {
    let publisher_tag = format!("v{release}");
    GitHubRelease {
        tag_name: format!("{publisher_tag}+{}", variant.id()),
        name: format!("{publisher_tag} ({})", variant.label()),
        published_at: file.upload_time.clone().unwrap_or_default(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: vec![GitHubAsset {
            name: file.filename.clone(),
            size: file.size.unwrap_or_default(),
            download_url: file.url.to_string(),
            content_type: Some("application/zip".into()),
        }],
        html_url: index.display(),
        total_size: file.size,
        archive_size: file.size,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: None,
        asset_release_tag: None,
    }
}

/// The CPU build's wheel of `release` for `platform`, as the index lists it
/// now, with the SHA-256 it publishes.
pub(super) async fn resolve_cpu_wheel(
    sources: &CudaWheelSources,
    release: &semver::Version,
    platform: WheelPlatform,
) -> Result<SelectedWheel> {
    let index = PackageIndex::new(
        &sources.runtime_index,
        sources.client()?,
        sources.cache.clone(),
    )?;
    let version = PyVersion::parse(&release.to_string()).ok_or_else(|| {
        refused(format!(
            "ONNX Runtime {release} is not a Python package version"
        ))
    })?;
    let files = index.files(ORT_CPU_PROJECT).await?.ok_or_else(|| {
        refused(format!(
            "{} has no project {ORT_CPU_PROJECT}",
            index.display()
        ))
    })?;
    let file = best_wheel(&files, &version, platform).ok_or_else(|| {
        refused(format!(
            "{} has no {ORT_CPU_PROJECT} {release} wheel for {}",
            index.display(),
            platform.id()
        ))
    })?;
    selected_wheel(&index, ORT_CPU_PROJECT, release, file)
}

/// The CUDA build's `onnxruntime-gpu` wheel: the one whose metadata named the
/// CUDA libraries the selection resolved.
pub(super) fn cuda_runtime_wheel(
    selection: &super::onnx_cuda::CudaWheelSelection,
) -> Result<SelectedWheel> {
    selection.requirements.runtime.clone().ok_or_else(|| {
        refused(format!(
            "{} publishes no SHA-256 for {}, so Pumas cannot verify or resume it",
            selection.requirements.index, selection.requirements.wheel
        ))
    })
}

fn selected_wheel(
    index: &PackageIndex,
    project: &str,
    release: &semver::Version,
    file: &IndexFile,
) -> Result<SelectedWheel> {
    let sha256 = file
        .sha256
        .clone()
        .filter(|digest| valid_sha256(digest))
        .ok_or_else(|| {
            refused(format!(
                "{} publishes no SHA-256 for {}, so Pumas cannot verify or resume it",
                index.display(),
                file.filename
            ))
        })?;
    Ok(SelectedWheel {
        project: project.to_owned(),
        version: release.to_string(),
        filename: file.filename.clone(),
        url: file.url.to_string(),
        sha256,
        size: file.size,
    })
}

/// The acquisition manifest of one runtime wheel, verified against the
/// SHA-256 its index published.
pub(super) fn wheel_manifest(wheel: &SelectedWheel) -> Result<ArtifactManifest> {
    let invalid = |error: pumas_library::acquisition::ManifestValidationError| {
        refused(format!(
            "The ONNX Runtime wheel {} is not a valid selection: {error}",
            wheel.filename
        ))
    };
    let source = ArtifactSourceIdentity::new(
        "python-index",
        wheel.project.clone(),
        ArtifactRevisionEvidence::new(
            "python.package_index.sha256",
            wheel.sha256.clone(),
            RevisionStrength::Weak,
        )
        .map_err(invalid)?,
    )
    .map_err(invalid)?;
    let file = ArtifactFile::new(
        wheel.filename.clone(),
        format!("python-index:{}:{}", wheel.project, wheel.filename),
        wheel.size,
        Some(
            Sha256Evidence::new("python.package_index.sha256", wheel.sha256.clone())
                .map_err(invalid)?,
        ),
        FileVerificationRequirement::Sha256,
    )
    .map_err(invalid)?;
    ArtifactManifest::new(source, vec![file]).map_err(invalid)
}

/// Whether `name`, a file in a wheel's `onnxruntime/capi/`, is one of ONNX
/// Runtime's native libraries: the runtime or an execution provider library,
/// not the Python extension module.
fn is_runtime_library(platform: WheelPlatform, name: &str) -> bool {
    platform.is_shared_library(name)
        && (name.starts_with("libonnxruntime") || name.starts_with("onnxruntime"))
        && !name.starts_with("onnxruntime_pybind11_state")
}

/// Whether `name` is the runtime library itself, under any of the names the
/// wheels use: `libonnxruntime.so.1.32.0`, `libonnxruntime.1.32.0.dylib`,
/// `onnxruntime.dll`.
fn is_main_library(platform: WheelPlatform, name: &str) -> bool {
    let versioned = |rest: &str| {
        rest.is_empty()
            || rest.strip_prefix('.').is_some_and(|numbers| {
                numbers
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    match platform {
        WheelPlatform::LinuxX64 | WheelPlatform::LinuxAarch64 => name
            .strip_prefix("libonnxruntime.so")
            .is_some_and(versioned),
        WheelPlatform::MacosArm64 => name
            .strip_prefix("libonnxruntime")
            .and_then(|rest| rest.strip_suffix(".dylib"))
            .is_some_and(versioned),
        WheelPlatform::WindowsX64 | WheelPlatform::WindowsArm64 => {
            name.eq_ignore_ascii_case("onnxruntime.dll")
        }
    }
}

#[derive(serde::Serialize)]
struct InstalledLibrary {
    name: String,
    wheel_entry: String,
    sha256: String,
}

/// `onnxruntime-source.json`: which wheel an installed version came from.
#[derive(serde::Serialize)]
struct SourceRecord<'a> {
    schema_version: u32,
    source: &'static str,
    project: &'a str,
    version: &'a str,
    platform: &'a str,
    wheel: &'a str,
    wheel_sha256: &'a str,
    libraries: Vec<InstalledLibrary>,
}

/// Extract ONNX Runtime from a verified wheel into `stage`, laid out like the
/// release archives: the native libraries in `lib/`, the runtime library
/// under the name the ONNX host loads, and the license and notices at the
/// top, with [`SOURCE_RECORD`] naming the wheel and each library's digest.
pub(super) fn extract_runtime_wheel(
    file: File,
    wheel: &SelectedWheel,
    stage: &Path,
    platform: WheelPlatform,
) -> Result<()> {
    let entry = distribution::library_relative_path();
    let entry_name = Path::new(entry)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            PumasError::Other(format!("ONNX Runtime library path {entry} has no name"))
        })?;
    let library_dir = stage.join("lib");
    std::fs::create_dir_all(&library_dir)
        .map_err(|error| PumasError::io_with_path(error, &library_dir))?;
    let mut budget = ExtractionBudget::for_archive(&file, stage)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| refused(format!("{} is not a valid wheel: {error}", wheel.filename)))?;
    let mut libraries = Vec::new();
    let mut main = None;
    for index in 0..archive.len() {
        let mut item = archive.by_index(index).map_err(|error| {
            refused(format!(
                "Could not read entry {index} of {}: {error}",
                wheel.filename
            ))
        })?;
        if item.is_dir() {
            continue;
        }
        let path = item.enclosed_name().ok_or_else(|| {
            refused(format!(
                "{} has entry {index} outside the wheel",
                wheel.filename
            ))
        })?;
        let components: Vec<String> = path
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect();
        let (destination, installed) = match components.as_slice() {
            [package, capi, name]
                if package == "onnxruntime"
                    && capi == "capi"
                    && is_runtime_library(platform, name) =>
            {
                let installed = if is_main_library(platform, name) {
                    if let Some(first) = main.replace(name.clone()) {
                        return Err(refused(format!(
                            "{} ships two ONNX Runtime libraries, {first} and {name}",
                            wheel.filename
                        )));
                    }
                    entry_name.to_owned()
                } else {
                    name.clone()
                };
                (library_dir.join(&installed), Some(installed))
            }
            [package, name]
                if package == "onnxruntime" && WHEEL_NOTICES.contains(&name.as_str()) =>
            {
                (stage.join(name), None)
            }
            _ => continue,
        };
        if is_link(&item) {
            return Err(refused(format!(
                "{} ships {} as a link; Pumas installs only regular files",
                wheel.filename,
                components.join("/")
            )));
        }
        if path_exists_sync(&destination)? {
            return Err(refused(format!(
                "{} ships {} twice",
                wheel.filename,
                components.join("/")
            )));
        }
        budget.admit(item.size())?;
        copy_entry(&mut item, &destination, index)?;
        if let Some(installed) = installed {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o755))
                    .map_err(|error| PumasError::io_with_path(error, &destination))?;
            }
            libraries.push(InstalledLibrary {
                name: installed,
                wheel_entry: components.join("/"),
                sha256: hash_file(&destination)?,
            });
        }
    }
    if main.is_none() {
        return Err(refused(format!(
            "{} has no ONNX Runtime library under onnxruntime/capi for {}; it is not an ONNX \
             Runtime wheel Pumas can install",
            wheel.filename,
            platform.id()
        )));
    }
    libraries.sort_by(|left, right| left.name.cmp(&right.name));
    let record = SourceRecord {
        schema_version: RECORD_SCHEMA,
        source: "python-index",
        project: &wheel.project,
        version: &wheel.version,
        platform: platform.id(),
        wheel: &wheel.filename,
        wheel_sha256: &wheel.sha256,
        libraries,
    };
    let record_path = stage.join(SOURCE_RECORD);
    std::fs::write(&record_path, serde_json::to_vec_pretty(&record)?)
        .map_err(|error| PumasError::io_with_path(error, &record_path))
}
