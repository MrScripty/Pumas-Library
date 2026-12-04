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
//! what filled it, and the server's library search path is its own directory
//! and that one. After extraction, every CUDA library any file of the build
//! (or of the installed libraries) needs is checked to be there, and the
//! install is refused with the missing names otherwise.
//!
//! On Windows, upstream publishes the CUDA runtime DLLs beside each CUDA build
//! as `cudart-llama-bin-win-cuda-<toolkit>-<arch>.zip`; it is downloaded with
//! the build and its DLLs are placed next to the server, where Windows looks
//! first.

use super::onnx_cuda::{
    resolve_library_wheels, CudaWheelSelection, CudaWheelSources, InstallSet, LibrarySubject,
    RequirementsSource, SELECTION_SCHEMA,
};
use super::python_index::{PackageIndex, Requirement, WheelPlatform};
use pumas_library::llama_cpp_distribution::{cuda_backend_library, CudaToolkit};
use pumas_library::{PumasError, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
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

/// The sonames of NVIDIA's CUDA toolkit libraries, by prefix. A file of the
/// build that needs one of these must find it in the install. The driver's
/// libraries (`libcuda.so.1`, `libnvidia-*`) are the host's and are not here.
const TOOLKIT_LIBRARY_PREFIXES: [&str; 15] = [
    "libcudart.",
    "libcublas.",
    "libcublasLt.",
    "libcufft",
    "libcurand.",
    "libcusparse",
    "libcusolver",
    "libcudnn",
    "libnccl.",
    "libnvrtc",
    "libnvJitLink.",
    "libnvblas.",
    "libcupti.",
    "libnpp",
    "libnvjpeg.",
];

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

fn is_toolkit_library(soname: &str) -> bool {
    TOOLKIT_LIBRARY_PREFIXES
        .iter()
        .any(|prefix| soname.starts_with(prefix))
}

/// Check that every NVIDIA CUDA toolkit library a file of the build in
/// `binary_dir`, or a library in `library_dir`, needs is one of those two
/// directories' files. Refuses with the missing names and who needs them.
pub(super) fn check_linked_libraries(binary_dir: &Path, library_dir: &Path) -> Result<()> {
    let mut present = BTreeSet::new();
    let mut elf_files = Vec::new();
    for directory in [binary_dir, library_dir] {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| PumasError::io_with_path(error, directory))?;
        for entry in entries {
            let entry = entry.map_err(|error| PumasError::io_with_path(error, directory))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry
                .file_type()
                .map_err(|error| PumasError::io_with_path(error, entry.path()))?;
            if kind.is_file() {
                elf_files.push((name.clone(), entry.path()));
            }
            present.insert(name);
        }
    }
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, path) in elf_files {
        let mut file =
            std::fs::File::open(&path).map_err(|error| PumasError::io_with_path(error, &path))?;
        let Some(needed) = elf_needed(&mut file) else {
            continue;
        };
        for soname in needed {
            if is_toolkit_library(&soname) && !present.contains(&soname) {
                missing.entry(soname).or_default().insert(name.clone());
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let described: Vec<String> = missing
        .iter()
        .map(|(soname, needed_by)| {
            format!(
                "{soname} (needed by {})",
                needed_by.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    Err(refused(format!(
        "The llama.cpp CUDA build needs CUDA libraries that its installed NVIDIA wheels do not \
         provide: {}. Pumas does not load the host's CUDA toolkit; install another build or \
         release of llama.cpp",
        described.join("; ")
    )))
}

/// The bound on one ELF section Pumas reads: a dynamic section and its string
/// table are a few KiB, so a larger declared section is malformed.
const MAX_ELF_SECTION_BYTES: u64 = 16 * 1024 * 1024;
/// The bound on the section headers Pumas reads.
const MAX_ELF_SECTIONS: u64 = 4096;

/// The libraries (`DT_NEEDED` entries) a 64-bit little-endian ELF file links,
/// read from its dynamic section. `None` when the file is not such an ELF
/// file or is malformed; an ELF file without a dynamic section needs none.
/// Every size and offset in the file is checked before it is used.
pub(super) fn elf_needed(file: &mut (impl Read + Seek)) -> Option<Vec<String>> {
    const SHT_DYNAMIC: u32 = 6;
    const DT_NULL: u64 = 0;
    const DT_NEEDED: u64 = 1;
    let mut header = [0u8; 64];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"\x7fELF" || header[4] != 2 || header[5] != 1 {
        return None;
    }
    let u16_at = |bytes: &[u8], offset: usize| -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset + 2)?.try_into().ok()?,
        ))
    };
    let u32_at = |bytes: &[u8], offset: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    let u64_at = |bytes: &[u8], offset: usize| -> Option<u64> {
        Some(u64::from_le_bytes(
            bytes.get(offset..offset + 8)?.try_into().ok()?,
        ))
    };
    let section_offset = u64_at(&header, 0x28)?;
    let entry_size = u64::from(u16_at(&header, 0x3a)?);
    let count = u64::from(u16_at(&header, 0x3c)?);
    if entry_size < 64 || count > MAX_ELF_SECTIONS {
        return None;
    }
    let mut table = vec![0u8; usize::try_from(entry_size.checked_mul(count)?).ok()?];
    file.seek(SeekFrom::Start(section_offset)).ok()?;
    file.read_exact(&mut table).ok()?;
    let entry = usize::try_from(entry_size).ok()?;
    // (type, offset, size, link) of section `index`.
    let section = |index: usize| -> Option<(u32, u64, u64, u32)> {
        let base = index.checked_mul(entry)?;
        Some((
            u32_at(&table, base + 4)?,
            u64_at(&table, base + 0x18)?,
            u64_at(&table, base + 0x20)?,
            u32_at(&table, base + 0x28)?,
        ))
    };
    let mut read_section = |offset: u64, size: u64| -> Option<Vec<u8>> {
        if size > MAX_ELF_SECTION_BYTES {
            return None;
        }
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    let mut needed = Vec::new();
    for index in 0..usize::try_from(count).ok()? {
        let (kind, offset, size, link) = section(index)?;
        if kind != SHT_DYNAMIC {
            continue;
        }
        let (_, strings_offset, strings_size, _) = section(usize::try_from(link).ok()?)?;
        let strings = read_section(strings_offset, strings_size)?;
        let dynamic = read_section(offset, size)?;
        for record in dynamic.chunks_exact(16) {
            let tag = u64_at(record, 0)?;
            if tag == DT_NULL {
                break;
            }
            if tag != DT_NEEDED {
                continue;
            }
            let start = usize::try_from(u64_at(record, 8)?).ok()?;
            let tail = strings.get(start..)?;
            let end = tail.iter().position(|byte| *byte == 0)?;
            needed.push(String::from_utf8(tail[..end].to_vec()).ok()?);
        }
    }
    Some(needed)
}

/// Upstream's Windows CUDA runtime DLLs, by name prefix: the CUDA runtime,
/// cuBLAS and cuBLASLt the CUDA backend loads.
const WINDOWS_RUNTIME_PREFIXES: [&str; 3] = ["cudart64_", "cublas64_", "cublaslt64_"];

/// Place the DLLs of upstream's Windows CUDA runtime archive, extracted at
/// `extracted`, beside the server in `binary_dir`, and check that the CUDA
/// runtime, cuBLAS and cuBLASLt are among them. A DLL the build already ships
/// is not replaced.
pub(super) fn place_windows_runtime(extracted: &Path, binary_dir: &Path) -> Result<()> {
    let mut placed = Vec::new();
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
        placed.push(name.to_ascii_lowercase());
    }
    let missing: Vec<&str> = WINDOWS_RUNTIME_PREFIXES
        .iter()
        .copied()
        .filter(|prefix| !placed.iter().any(|name| name.starts_with(prefix)))
        .collect();
    if !missing.is_empty() {
        return Err(refused(format!(
            "The llama.cpp CUDA runtime archive has no {} DLL; the CUDA backend cannot load \
             without it",
            missing
                .iter()
                .map(|prefix| format!("{prefix}*"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    std::fs::remove_dir_all(extracted).map_err(|error| PumasError::io_with_path(error, extracted))
}

#[cfg(test)]
#[path = "llama_cpp_cuda_tests.rs"]
pub(super) mod tests;
