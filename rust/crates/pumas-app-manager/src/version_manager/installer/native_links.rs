//! The shared libraries a native runtime's files link, read from their own
//! headers, and the check that every CUDA toolkit library among them is part
//! of the install.
//!
//! ELF files (Linux) list what they link in their dynamic section
//! (`DT_NEEDED`). PE files (Windows) list it in their import and delay-load
//! import tables. Every size and offset read from a file is bounded and
//! checked before it is used. A file that is not of the format is skipped; a
//! file of the format that cannot be read is refused by name.

use pumas_library::{PumasError, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// What a file's headers say it links.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Links {
    /// Not a file of the format (a script, a license, a header).
    NotNative,
    /// The libraries it links, in the order it lists them.
    Libraries(Vec<String>),
    /// A file of the format whose headers cannot be read: truncated,
    /// damaged, or a variant Pumas does not read (such as 32-bit ELF).
    Malformed,
}

/// The executable formats a runtime's files are checked in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeFormat {
    /// Linux shared objects and executables.
    Elf,
    /// Windows DLLs and executables; their names compare without case.
    Pe,
}

/// The bound on one ELF section or PE table Pumas reads: these tables are a
/// few KiB, so a larger declared one is malformed.
const MAX_TABLE_BYTES: u64 = 16 * 1024 * 1024;
/// The bound on ELF section headers.
const MAX_ELF_SECTIONS: u64 = 4096;
/// The PE format allows at most 96 sections.
const MAX_PE_SECTIONS: usize = 96;
/// The bound on PE import descriptors; one per imported DLL.
const MAX_PE_IMPORTS: usize = 4096;
/// The bound on a PE imported DLL name.
const MAX_PE_NAME_BYTES: u64 = 260;

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Exactly `length` bytes at `offset`, within [`MAX_TABLE_BYTES`].
fn read_exact_at(file: &mut (impl Read + Seek), offset: u64, length: u64) -> Option<Vec<u8>> {
    if length > MAX_TABLE_BYTES {
        return None;
    }
    let mut bytes = vec![0u8; usize::try_from(length).ok()?];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Up to `length` bytes at `offset`; fewer at the end of the file.
fn read_up_to(file: &mut (impl Read + Seek), offset: u64, length: u64) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(length).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Whether the file starts with `magic`. A shorter file does not.
fn starts_with(file: &mut (impl Read + Seek), magic: &[u8]) -> bool {
    read_up_to(file, 0, magic.len() as u64).is_some_and(|head| head == magic)
}

/// The libraries (`DT_NEEDED`) an ELF file links, read from its dynamic
/// section. Only 64-bit little-endian ELF is read; other ELF is malformed for
/// this purpose. An ELF file without a dynamic section links nothing.
pub(super) fn elf_links(file: &mut (impl Read + Seek)) -> Links {
    if !starts_with(file, b"\x7fELF") {
        return Links::NotNative;
    }
    elf_needed(file).map_or(Links::Malformed, Links::Libraries)
}

fn elf_needed(file: &mut (impl Read + Seek)) -> Option<Vec<String>> {
    const SHT_DYNAMIC: u32 = 6;
    const DT_NULL: u64 = 0;
    const DT_NEEDED: u64 = 1;
    let header = read_exact_at(file, 0, 64)?;
    if header[4] != 2 || header[5] != 1 {
        return None;
    }
    let section_offset = u64_at(&header, 0x28)?;
    let entry_size = u64::from(u16_at(&header, 0x3a)?);
    let count = u64::from(u16_at(&header, 0x3c)?);
    // Without section headers (a stripped file) Pumas cannot find the
    // dynamic section, so it cannot tell what the file links: unreadable,
    // never "links nothing".
    if count == 0 || entry_size < 64 || count > MAX_ELF_SECTIONS {
        return None;
    }
    let table = read_exact_at(file, section_offset, entry_size.checked_mul(count)?)?;
    let entry = usize::try_from(entry_size).ok()?;
    // (type, offset, size, link) of section `index`.
    let section = |index: usize| -> Option<(u32, u64, u64, u32)> {
        let base = index.checked_mul(entry)?;
        Some((
            u32_at(&table, base.checked_add(4)?)?,
            u64_at(&table, base.checked_add(0x18)?)?,
            u64_at(&table, base.checked_add(0x20)?)?,
            u32_at(&table, base.checked_add(0x28)?)?,
        ))
    };
    let mut needed = Vec::new();
    for index in 0..usize::try_from(count).ok()? {
        let (kind, offset, size, link) = section(index)?;
        if kind != SHT_DYNAMIC {
            continue;
        }
        let (_, strings_offset, strings_size, _) = section(usize::try_from(link).ok()?)?;
        let strings = read_exact_at(file, strings_offset, strings_size)?;
        let dynamic = read_exact_at(file, offset, size)?;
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

/// The DLLs a PE file imports, from its import table and its delay-load
/// import table.
pub(super) fn pe_links(file: &mut (impl Read + Seek)) -> Links {
    if !starts_with(file, b"MZ") {
        return Links::NotNative;
    }
    pe_imports(file).map_or(Links::Malformed, Links::Libraries)
}

fn pe_imports(file: &mut (impl Read + Seek)) -> Option<Vec<String>> {
    const IMPORT_DIRECTORY: usize = 1;
    const DELAY_IMPORT_DIRECTORY: usize = 13;
    let dos = read_exact_at(file, 0, 64)?;
    let pe = u64::from(u32_at(&dos, 0x3c)?);
    let coff = read_exact_at(file, pe, 24)?;
    if &coff[..4] != b"PE\0\0" {
        return None;
    }
    let sections = usize::from(u16_at(&coff, 6)?);
    let optional_size = u64::from(u16_at(&coff, 20)?);
    if sections > MAX_PE_SECTIONS {
        return None;
    }
    let optional_offset = pe.checked_add(24)?;
    let optional = read_exact_at(file, optional_offset, optional_size)?;
    let (count_at, directories_at) = match u16_at(&optional, 0)? {
        0x10b => (92, 96),
        0x20b => (108, 112),
        _ => return None,
    };
    let directory_count = usize::try_from(u32_at(&optional, count_at)?).ok()?;
    let directory = |index: usize| -> Option<(u32, u32)> {
        if index >= directory_count {
            return Some((0, 0));
        }
        let at = directories_at + index * 8;
        Some((u32_at(&optional, at)?, u32_at(&optional, at + 4)?))
    };
    let table = read_exact_at(
        file,
        optional_offset.checked_add(optional_size)?,
        u64::try_from(sections.checked_mul(40)?).ok()?,
    )?;
    // The file offset of relative virtual address `rva`, inside a section's
    // raw data.
    let to_offset = |rva: u32| -> Option<u64> {
        (0..sections).find_map(|index| {
            let base = index * 40;
            let virtual_size = u32_at(&table, base + 8)?;
            let virtual_address = u32_at(&table, base + 12)?;
            let raw_size = u32_at(&table, base + 16)?;
            let raw_offset = u32_at(&table, base + 20)?;
            let delta = rva.checked_sub(virtual_address)?;
            (delta < virtual_size.max(raw_size) && delta < raw_size)
                .then(|| u64::from(raw_offset) + u64::from(delta))
        })
    };
    let mut names = Vec::new();
    for (index, descriptor_size, name_at) in [
        (IMPORT_DIRECTORY, 20u32, 12usize),
        (DELAY_IMPORT_DIRECTORY, 32, 4),
    ] {
        let (rva, _) = directory(index)?;
        if rva == 0 {
            continue;
        }
        let mut found = 0usize;
        loop {
            if found >= MAX_PE_IMPORTS {
                return None;
            }
            let at = rva.checked_add(u32::try_from(found).ok()?.checked_mul(descriptor_size)?)?;
            let descriptor = read_exact_at(file, to_offset(at)?, u64::from(descriptor_size))?;
            if descriptor.iter().all(|byte| *byte == 0) {
                break;
            }
            let name_rva = u32_at(&descriptor, name_at)?;
            if name_rva == 0 {
                break;
            }
            let bytes = read_up_to(file, to_offset(name_rva)?, MAX_PE_NAME_BYTES)?;
            let end = bytes.iter().position(|byte| *byte == 0)?;
            names.push(String::from_utf8(bytes[..end].to_vec()).ok()?);
            found += 1;
        }
    }
    Some(names)
}

/// The NVIDIA driver's own Linux libraries. The driver is the host's.
const LINUX_DRIVER_LIBRARIES: [&str; 5] = [
    "libcuda.so",
    "libcudadebugger.so",
    "libnvidia-",
    "libnvcuvid.so",
    "libnvoptix.so",
];

/// The NVIDIA driver's own Windows DLLs. The driver is the host's.
const WINDOWS_DRIVER_LIBRARIES: [&str; 6] = [
    "nvcuda.dll",
    "nvml.dll",
    "nvapi64.dll",
    "nvcuvid.dll",
    "nvencodeapi64.dll",
    "nvoptix.dll",
];

/// Whether `name` is in NVIDIA's CUDA toolkit namespace (`libcu*`, `libnv*`,
/// `libnccl*` on Linux; `cu*`/`nv*` DLLs on Windows) and is not one of the
/// driver's own libraries, which the host provides.
pub(super) fn is_toolkit_library(name: &str, format: NativeFormat) -> bool {
    match format {
        NativeFormat::Elf => {
            (name.starts_with("libcu") || name.starts_with("libnv") || name.starts_with("libnccl"))
                && !LINUX_DRIVER_LIBRARIES
                    .iter()
                    .any(|driver| name.starts_with(driver))
        }
        NativeFormat::Pe => {
            let name = name.to_ascii_lowercase();
            (name.starts_with("cu") || name.starts_with("nv"))
                && name.ends_with(".dll")
                && !WINDOWS_DRIVER_LIBRARIES.contains(&name.as_str())
        }
    }
}

/// Check that every CUDA toolkit library a native file in `directories`
/// links is a file in one of them. `provided_by` names what should have
/// provided a missing one, for the refusal. A file of the format that cannot
/// be read is refused by name.
pub(super) fn check_toolkit_closure(
    directories: &[&Path],
    format: NativeFormat,
    provided_by: &str,
) -> Result<()> {
    let key = |name: &str| match format {
        NativeFormat::Elf => name.to_owned(),
        NativeFormat::Pe => name.to_ascii_lowercase(),
    };
    let mut present = BTreeSet::new();
    let mut files = Vec::new();
    for directory in directories {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| PumasError::io_with_path(error, directory))?;
        for entry in entries {
            let entry = entry.map_err(|error| PumasError::io_with_path(error, directory))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry
                .file_type()
                .map_err(|error| PumasError::io_with_path(error, entry.path()))?;
            let candidate = match format {
                NativeFormat::Elf => kind.is_file(),
                NativeFormat::Pe => {
                    let lower = name.to_ascii_lowercase();
                    kind.is_file() && (lower.ends_with(".dll") || lower.ends_with(".exe"))
                }
            };
            if candidate {
                files.push((name.clone(), entry.path()));
            }
            present.insert(key(&name));
        }
    }
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, path) in files {
        let mut file =
            std::fs::File::open(&path).map_err(|error| PumasError::io_with_path(error, &path))?;
        let links = match format {
            NativeFormat::Elf => elf_links(&mut file),
            NativeFormat::Pe => pe_links(&mut file),
        };
        let libraries = match links {
            Links::NotNative => continue,
            Links::Malformed => {
                return Err(PumasError::InstallationFailed {
                    message: format!(
                        "{name} is a damaged or unreadable {} file; Pumas cannot check which \
                         CUDA libraries it needs",
                        match format {
                            NativeFormat::Elf => "ELF",
                            NativeFormat::Pe => "PE",
                        }
                    ),
                })
            }
            Links::Libraries(libraries) => libraries,
        };
        for library in libraries {
            if is_toolkit_library(&library, format) && !present.contains(&key(&library)) {
                missing.entry(library).or_default().insert(name.clone());
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let described: Vec<String> = missing
        .iter()
        .map(|(library, needed_by)| {
            format!(
                "{library} (needed by {})",
                needed_by.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    Err(PumasError::InstallationFailed {
        message: format!(
            "The llama.cpp CUDA build needs CUDA libraries that {provided_by} do not provide: \
             {}. Pumas does not load the host's CUDA toolkit; install another build or release \
             of llama.cpp",
            described.join("; ")
        ),
    })
}

#[cfg(test)]
#[path = "native_links_tests.rs"]
pub(super) mod tests;
