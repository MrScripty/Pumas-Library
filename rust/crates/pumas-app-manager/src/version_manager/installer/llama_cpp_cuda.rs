//! The NVIDIA CUDA libraries of a llama.cpp CUDA build.
//!
//! Upstream's CUDA builds link NVIDIA's CUDA runtime and cuBLAS (cuBLAS in
//! turn loads cuBLASLt) and ship none of them in the build archive. Upstream
//! builds them with NCCL off (`GGML_CUDA_NCCL=OFF`), so a build needs no
//! other NVIDIA library; the driver (`libcuda`) is the host's.
//!
//! On Linux, Pumas installs NVIDIA's CUDA runtime and cuBLAS wheels with the
//! build, and every NVIDIA wheel those require, in the same verified download
//! set: the newest release of the build's CUDA major version that is at least
//! the CUDA toolkit the build was compiled with, which upstream's asset name
//! states (`...-cuda-12.8-x64.tar.gz`). Nothing is pinned. Only the shared
//! libraries go into `cuda/lib` of the installed version, with a record of
//! what filled it, and the server's library search path puts its own
//! directory and that one first. After extraction, every CUDA toolkit library
//! (`libcu*`, `libnv*`, `libnccl*`, apart from the driver's) that any file of
//! the build or of the installed libraries links is checked to be there, and
//! the install is refused with the missing names otherwise.
//!
//! On Windows, upstream publishes the CUDA runtime DLLs beside each CUDA build
//! as `cudart-llama-bin-win-cuda-<toolkit>-<arch>.zip`; it is downloaded with
//! the build and its DLLs are placed next to the server, where Windows looks
//! first. The import tables of every DLL and executable there are then checked
//! the same way, so no CUDA toolkit DLL resolves from the host's `PATH`.
//!
//! A CUDA build an earlier Pumas installed without its libraries is repaired
//! in place: the same wheels, verification, extraction, record and check, with
//! the CUDA major version read from the `libcudart.so.N` its backend links.

use super::native_links;
use super::onnx_cuda::{
    resolve_library_wheels, CudaWheelSelection, CudaWheelSources, InstallSet, LibrarySubject,
    RequirementsSource, SELECTION_SCHEMA,
};
use super::python_index::{PackageIndex, Requirement, WheelPlatform};
use pumas_library::llama_cpp_distribution::{cuda_backend_library, CudaToolkit};
use pumas_library::{PumasError, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The download set of a llama.cpp build with its CUDA libraries.
pub(super) const LLAMA_CPP_CUDA_SET: InstallSet = InstallSet {
    provider: "llama-cpp",
    authority: "pumas.llama_cpp.cuda_set.sha256",
    runtime: "llama.cpp",
};

/// The NVIDIA library families the CUDA backend links: the CUDA runtime and
/// cuBLAS (whose wheel also carries cuBLASLt).
const LINKED_FAMILIES: [&str; 2] = ["nvidia-cuda-runtime", "nvidia-cublas"];

fn refused(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// NVIDIA's PyPI project of one library family for CUDA major `major`: CUDA
/// 12 and earlier carry a `-cuNN` suffix (`nvidia-cublas-cu12`); from CUDA 13
/// the project is unsuffixed and its version's major is the CUDA major.
fn wheel_project(family: &str, major: u32) -> String {
    if major <= 12 {
        format!("{family}-cu{major}")
    } else {
        family.to_owned()
    }
}

/// The NVIDIA packages a build compiled with `toolkit` requires: each linked
/// family at the toolkit's release or newer, within its CUDA major.
pub(super) fn requirements(toolkit: CudaToolkit) -> Result<Vec<Requirement>> {
    LINKED_FAMILIES
        .iter()
        .map(|family| {
            let text = format!(
                "{}>={toolkit},<{}",
                wheel_project(family, toolkit.major),
                toolkit.major + 1
            );
            Requirement::parse(&text).map_err(refused)
        })
        .collect()
}

/// Resolve the CUDA library wheels of llama.cpp `tag`, built as `asset_name`
/// with `toolkit`, for `platform`, without the wheel files in `skipped`.
pub(super) async fn resolve(
    sources: &CudaWheelSources,
    tag: &str,
    asset_name: &str,
    toolkit: CudaToolkit,
    platform: WheelPlatform,
    skipped: &BTreeSet<String>,
) -> Result<CudaWheelSelection> {
    let roots = requirements(toolkit)?;
    let client = sources.client()?;
    let index = PackageIndex::new(&sources.wheel_index, client.clone(), sources.cache.clone())?;
    let subject = LibrarySubject {
        name: format!("llama.cpp {tag}"),
        alternative: "install another build or release of llama.cpp",
    };
    let wheels = resolve_library_wheels(
        sources,
        client,
        &roots,
        &format!("llama.cpp {tag} (built with CUDA {toolkit})"),
        &subject,
        toolkit.major,
        platform,
        skipped,
    )
    .await?;
    Ok(CudaWheelSelection {
        schema_version: SELECTION_SCHEMA,
        tag: tag.to_owned(),
        platform: platform.id().to_owned(),
        cuda_major: toolkit.major,
        requirements: RequirementsSource {
            index: index.display(),
            project: "llama.cpp".to_owned(),
            version: tag.to_owned(),
            wheel: asset_name.to_owned(),
            requires: roots
                .iter()
                .map(|requirement| requirement.text.clone())
                .collect(),
            runtime: None,
        },
        wheels,
    })
}

/// The directory of the extracted build that holds its CUDA backend.
pub(super) fn backend_dir(stage: &Path) -> Result<PathBuf> {
    let backend = cuda_backend_library();
    walkdir::WalkDir::new(stage)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .find(|entry| entry.file_type().is_file() && entry.file_name() == backend)
        .and_then(|entry| entry.path().parent().map(Path::to_path_buf))
        .ok_or_else(|| {
            refused(format!(
                "The llama.cpp CUDA archive has no {backend}; it is not a CUDA build"
            ))
        })
}

/// Check that every NVIDIA CUDA toolkit library a file of the build in
/// `binary_dir`, or a library in `library_dir`, links (`DT_NEEDED`) is one of
/// those two directories' files. Refuses with the missing names and who needs
/// them, and refuses a damaged ELF file by name.
pub(super) fn check_linked_libraries(binary_dir: &Path, library_dir: &Path) -> Result<()> {
    native_links::check_toolkit_closure(
        &[binary_dir, library_dir],
        native_links::NativeFormat::Elf,
        "its installed NVIDIA wheels",
    )
}

/// The CUDA major version the CUDA backend in `binary_dir` links: the `N` of
/// the `libcudart.so.N` it needs. `None` when it links no CUDA runtime.
pub(super) fn linked_cuda_major(binary_dir: &Path) -> Result<Option<u32>> {
    let backend = binary_dir.join(cuda_backend_library());
    let mut file =
        std::fs::File::open(&backend).map_err(|error| PumasError::io_with_path(error, &backend))?;
    let native_links::Links::Libraries(needed) = native_links::elf_links(&mut file) else {
        return Err(refused(format!(
            "{} is a damaged or unreadable ELF library",
            backend.display()
        )));
    };
    Ok(needed.iter().find_map(|soname| {
        soname
            .strip_prefix("libcudart.so.")
            .and_then(|major| major.parse().ok())
    }))
}

/// The prefix of the directory a repair stages its libraries in, inside the
/// version it repairs.
const REPAIR_STAGE_PREFIX: &str = ".cuda-repair-";

/// Add the CUDA libraries of `wheels` (verified files, opened in `selection`
/// order) to the installed CUDA build at `version_dir`, whose backend is in
/// `binary_dir`: extract and check them in a staging directory inside the
/// version, then move the finished `cuda` directory into place in one rename.
/// A version that gained its libraries meanwhile is left as it is. Staging
/// left by an interrupted repair is removed first.
pub(super) fn install_repaired_libraries(
    wheels: Vec<std::fs::File>,
    selection: &super::onnx_cuda::CudaWheelSelection,
    version_dir: &Path,
    binary_dir: &Path,
    platform: WheelPlatform,
) -> Result<()> {
    use pumas_library::cuda_libraries::{join_relative, CUDA_LIBRARY_DIR};
    let entries = std::fs::read_dir(version_dir)
        .map_err(|error| PumasError::io_with_path(error, version_dir))?;
    for entry in entries {
        let entry = entry.map_err(|error| PumasError::io_with_path(error, version_dir))?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(REPAIR_STAGE_PREFIX)
        {
            std::fs::remove_dir_all(entry.path())
                .map_err(|error| PumasError::io_with_path(error, entry.path()))?;
        }
    }
    let stage = version_dir.join(format!("{REPAIR_STAGE_PREFIX}{:016x}", rand_suffix()));
    std::fs::create_dir(&stage).map_err(|error| PumasError::io_with_path(error, &stage))?;
    let staged = (|| {
        super::onnx_cuda::extract_libraries(wheels, selection, &stage, platform)?;
        check_linked_libraries(binary_dir, &join_relative(&stage, CUDA_LIBRARY_DIR))?;
        let destination = version_dir.join("cuda");
        if pumas_library::cuda_libraries::installed_cuda_library_dir(version_dir).is_some() {
            return Ok(());
        }
        if destination.exists() {
            // An incomplete directory without its record is not an install.
            std::fs::remove_dir_all(&destination)
                .map_err(|error| PumasError::io_with_path(error, &destination))?;
        }
        std::fs::rename(stage.join("cuda"), &destination)
            .map_err(|error| PumasError::io_with_path(error, &destination))?;
        std::fs::File::open(version_dir)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| PumasError::io_with_path(error, version_dir))
    })();
    let cleanup =
        std::fs::remove_dir_all(&stage).map_err(|error| PumasError::io_with_path(error, &stage));
    staged.and(cleanup)
}

fn rand_suffix() -> u64 {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).unwrap_or_default();
    u64::from_le_bytes(bytes)
        ^ std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}

/// Place the DLLs of upstream's Windows CUDA runtime archive, extracted at
/// `extracted`, beside the server in `binary_dir`. Then check, from the import
/// tables of every DLL and executable there, that each CUDA toolkit DLL the
/// build imports is beside the server, so none resolves from the host's
/// `PATH`. A DLL the build already ships is not replaced.
pub(super) fn place_windows_runtime(extracted: &Path, binary_dir: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(extracted).follow_links(false) {
        let entry = entry.map_err(|error| {
            refused(format!("Could not read the CUDA runtime archive: {error}"))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().is_file() || !name.to_ascii_lowercase().ends_with(".dll") {
            continue;
        }
        let destination = binary_dir.join(&name);
        if destination.exists() {
            return Err(refused(format!(
                "The llama.cpp build already ships {name}, which its CUDA runtime archive also \
                 provides; Pumas does not choose between them"
            )));
        }
        std::fs::rename(entry.path(), &destination)
            .map_err(|error| PumasError::io_with_path(error, &destination))?;
    }
    native_links::check_toolkit_closure(
        &[binary_dir],
        native_links::NativeFormat::Pe,
        "upstream's CUDA runtime archive and the build",
    )?;
    std::fs::remove_dir_all(extracted).map_err(|error| PumasError::io_with_path(error, extracted))
}

#[cfg(test)]
#[path = "llama_cpp_cuda_tests.rs"]
mod tests;
