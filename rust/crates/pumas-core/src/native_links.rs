//! The shared libraries a native file links, read from its own headers.
//!
//! ELF files (Linux) list what they link in their dynamic section
//! (`DT_NEEDED`). PE files (Windows) list it in their import and delay-load
//! import tables. Every size and offset read from a file is bounded and
//! checked before it is used. A file that is not of the format is
//! [`Links::NotNative`]; a file of the format that cannot be read is
//! [`Links::Malformed`].
//!
//! The installers check a runtime's CUDA closure with it, and a launch checks
//! that the host provides what an engine links (the Visual C++ runtime, for
//! instance).

use std::io::{Read, Seek, SeekFrom};

/// What a file's headers say it links.
#[derive(Debug, PartialEq, Eq)]
pub enum Links {
    /// Not a file of the format (a script, a license, a header).
    NotNative,
    /// The libraries it links, in the order it lists them.
    Libraries(Vec<String>),
    /// A file of the format whose headers cannot be read: truncated,
    /// damaged, or a variant Pumas does not read (such as 32-bit ELF).
    Malformed,
}

/// The bound on one ELF section or PE table Pumas reads: these tables are a
/// few KiB, so a larger declared one is malformed.
const MAX_TABLE_BYTES: u64 = 16 * 1024 * 1024;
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

/// The libraries (`DT_NEEDED`) an ELF file links, read by
/// [`crate::native_elf::read`]. Only 64-bit little-endian ELF is read; other
/// ELF, or ELF without section headers (a stripped file), is malformed for
/// this purpose: what it links cannot be told, never "links nothing".
pub fn elf_links(file: &mut (impl Read + Seek)) -> Links {
    if !starts_with(file, b"\x7fELF") {
        return Links::NotNative;
    }
    crate::native_elf::read(file).map_or(Links::Malformed, |facts| Links::Libraries(facts.needed))
}

/// The DLLs a PE file imports, from its import table and its delay-load
/// import table.
pub fn pe_links(file: &mut (impl Read + Seek)) -> Links {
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

/// Fixture native files for tests here and in the installers.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    /// A minimal 64-bit little-endian ELF shared object whose dynamic
    /// section needs `needed` (string table, then `.dynamic`, then the
    /// section headers), from [`crate::native_elf::fixture::elf`].
    pub fn elf_needing(needed: &[&str]) -> Vec<u8> {
        crate::native_elf::fixture::elf(needed, &[], &[])
    }

    /// A minimal PE32+ image with one section that imports `imports` and
    /// delay-loads `delayed`.
    pub fn pe_importing(imports: &[&str], delayed: &[&str]) -> Vec<u8> {
        const SECTION_RVA: u32 = 0x1000;
        const RAW_OFFSET: u32 = 0x200;
        let optional_size = 112 + 16 * 8;
        // Raw section data: import descriptors, delay descriptors, then names.
        let imports_size = (imports.len() + 1) * 20;
        let delayed_size = (delayed.len() + 1) * 32;
        let mut names = Vec::new();
        let mut name_rvas = Vec::new();
        for name in imports.iter().chain(delayed) {
            name_rvas.push(SECTION_RVA + (imports_size + delayed_size + names.len()) as u32);
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        let mut raw = vec![0u8; imports_size + delayed_size];
        for (index, rva) in name_rvas[..imports.len()].iter().enumerate() {
            raw[index * 20 + 12..index * 20 + 16].copy_from_slice(&rva.to_le_bytes());
        }
        for (index, rva) in name_rvas[imports.len()..].iter().enumerate() {
            let at = imports_size + index * 32;
            raw[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
            raw[at + 4..at + 8].copy_from_slice(&rva.to_le_bytes());
        }
        raw.extend(names);
        let mut file = vec![0u8; RAW_OFFSET as usize];
        file[..2].copy_from_slice(b"MZ");
        file[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        file[0x40..0x44].copy_from_slice(b"PE\0\0");
        file[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        file[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        file[0x54..0x56].copy_from_slice(&(optional_size as u16).to_le_bytes());
        let optional = 0x58;
        file[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        file[optional + 108..optional + 112].copy_from_slice(&16u32.to_le_bytes());
        let directory = |index: usize| optional + 112 + index * 8;
        if !imports.is_empty() {
            file[directory(1)..directory(1) + 4].copy_from_slice(&SECTION_RVA.to_le_bytes());
            file[directory(1) + 4..directory(1) + 8]
                .copy_from_slice(&(imports_size as u32).to_le_bytes());
        }
        if !delayed.is_empty() {
            let rva = SECTION_RVA + imports_size as u32;
            file[directory(13)..directory(13) + 4].copy_from_slice(&rva.to_le_bytes());
            file[directory(13) + 4..directory(13) + 8]
                .copy_from_slice(&(delayed_size as u32).to_le_bytes());
        }
        let section = optional + optional_size;
        let size = raw.len() as u32;
        file[section + 8..section + 12].copy_from_slice(&size.to_le_bytes());
        file[section + 12..section + 16].copy_from_slice(&SECTION_RVA.to_le_bytes());
        file[section + 16..section + 20].copy_from_slice(&size.to_le_bytes());
        file[section + 20..section + 24].copy_from_slice(&RAW_OFFSET.to_le_bytes());
        file.extend(raw);
        file
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{elf_needing, pe_importing};
    use super::*;

    fn elf(bytes: &[u8]) -> Links {
        elf_links(&mut std::io::Cursor::new(bytes))
    }

    fn pe(bytes: &[u8]) -> Links {
        pe_links(&mut std::io::Cursor::new(bytes))
    }

    #[test]
    fn the_libraries_an_elf_file_links_are_read_from_its_dynamic_section() {
        assert_eq!(
            elf(&elf_needing(&["libcudart.so.12", "libc.so.6"])),
            Links::Libraries(vec!["libcudart.so.12".to_owned(), "libc.so.6".to_owned()])
        );
        assert_eq!(elf(&elf_needing(&[])), Links::Libraries(Vec::new()));
        assert_eq!(elf(b"#!/bin/sh\necho not a library\n"), Links::NotNative);
        assert_eq!(elf(b""), Links::NotNative);
        // Damaged ELF is not "not ELF".
        let whole = elf_needing(&["libcublas.so.12"]);
        assert_eq!(elf(&whole[..whole.len() - 70]), Links::Malformed);
        assert_eq!(elf(&whole[..40]), Links::Malformed);
        // Section headers stripped: what it links cannot be read.
        let mut stripped = whole.clone();
        stripped[0x3c..0x3e].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(elf(&stripped), Links::Malformed);
        let mut elf32 = whole.clone();
        elf32[4] = 1;
        assert_eq!(elf(&elf32), Links::Malformed);
        // A string offset past the string table.
        let mut bad_offset = whole;
        let dynamic = 64 + "\0libcublas.so.12\0".len();
        bad_offset[dynamic + 8..dynamic + 16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(elf(&bad_offset), Links::Malformed);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_libraries_a_real_executable_links_are_read() {
        // This test binary is linked by the system toolchain, not by the fixture
        // writer above, and links the C library.
        let mut file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let Links::Libraries(needed) = elf_links(&mut file) else {
            panic!("the test binary is a readable ELF file");
        };
        assert!(
            needed.iter().any(|name| name.starts_with("libc.so")),
            "{needed:?}"
        );
    }

    #[test]
    fn the_dlls_a_pe_file_imports_are_read_from_its_import_tables() {
        assert_eq!(
            pe(&pe_importing(
                &["cudart64_12.dll", "KERNEL32.dll"],
                &["nvcuda.dll"]
            )),
            Links::Libraries(vec![
                "cudart64_12.dll".to_owned(),
                "KERNEL32.dll".to_owned(),
                "nvcuda.dll".to_owned()
            ])
        );
        assert_eq!(pe(&pe_importing(&[], &[])), Links::Libraries(Vec::new()));
        assert_eq!(pe(b"plain text"), Links::NotNative);
        let whole = pe_importing(&["cublas64_12.dll"], &[]);
        assert_eq!(pe(&whole[..0x150]), Links::Malformed);
        // The PE header offset points past the end.
        let mut far = whole.clone();
        far[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(pe(&far), Links::Malformed);
        // A name RVA outside every section.
        let mut stray = whole;
        stray[0x200 + 12..0x200 + 16].copy_from_slice(&0x7fff_0000u32.to_le_bytes());
        assert_eq!(pe(&stray), Links::Malformed);
    }
}
