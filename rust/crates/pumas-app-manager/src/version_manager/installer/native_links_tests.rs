//! Reading what native files link, and the CUDA toolkit closure check, on
//! fixture ELF and PE files written here and on the test binary itself.

use super::*;

/// A minimal 64-bit little-endian ELF shared object whose dynamic section
/// needs `needed`, laid out as header, `.dynstr`, `.dynamic`, then the
/// section headers (null, `.dynstr`, `.dynamic`).
pub(in crate::version_manager::installer) fn elf_needing(needed: &[&str]) -> Vec<u8> {
    const SHT_STRTAB: u32 = 3;
    const SHT_DYNAMIC: u32 = 6;
    let mut strings = vec![0u8];
    let mut dynamic = Vec::new();
    for name in needed {
        dynamic.extend_from_slice(&1u64.to_le_bytes());
        dynamic.extend_from_slice(&(strings.len() as u64).to_le_bytes());
        strings.extend_from_slice(name.as_bytes());
        strings.push(0);
    }
    // DT_SONAME and DT_NULL: other tags are skipped, and the list ends at DT_NULL.
    dynamic.extend_from_slice(&14u64.to_le_bytes());
    dynamic.extend_from_slice(&0u64.to_le_bytes());
    dynamic.extend_from_slice(&[0u8; 16]);
    let strings_offset = 64u64;
    let dynamic_offset = strings_offset + strings.len() as u64;
    let sections_offset = dynamic_offset + dynamic.len() as u64;
    let mut file = vec![0u8; 64];
    file[..4].copy_from_slice(b"\x7fELF");
    file[4] = 2; // 64-bit
    file[5] = 1; // little-endian
    file[6] = 1; // version
    file[0x10..0x12].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    file[0x12..0x14].copy_from_slice(&62u16.to_le_bytes()); // x86-64
    file[0x28..0x30].copy_from_slice(&sections_offset.to_le_bytes());
    file[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
    file[0x3c..0x3e].copy_from_slice(&3u16.to_le_bytes());
    let (strings_len, dynamic_len) = (strings.len() as u64, dynamic.len() as u64);
    file.extend(strings);
    file.extend(dynamic);
    let section = |kind: u32, offset: u64, size: u64, link: u32| {
        let mut header = vec![0u8; 64];
        header[4..8].copy_from_slice(&kind.to_le_bytes());
        header[0x18..0x20].copy_from_slice(&offset.to_le_bytes());
        header[0x20..0x28].copy_from_slice(&size.to_le_bytes());
        header[0x28..0x2c].copy_from_slice(&link.to_le_bytes());
        header
    };
    file.extend(section(0, 0, 0, 0));
    file.extend(section(SHT_STRTAB, strings_offset, strings_len, 0));
    file.extend(section(SHT_DYNAMIC, dynamic_offset, dynamic_len, 1));
    file
}

/// A minimal PE32+ image with one section that imports `imports` and
/// delay-loads `delayed`.
pub(in crate::version_manager::installer) fn pe_importing(
    imports: &[&str],
    delayed: &[&str],
) -> Vec<u8> {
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

#[test]
fn the_toolkit_namespace_leaves_the_driver_to_the_host() {
    for toolkit in [
        "libcudart.so.12",
        "libcublasLt.so.12",
        "libnccl.so.2",
        "libnvrtc.so.12",
        "libcufile.so.0",
        "libnvToolsExt.so.1",
        "libnvshmem_host.so.3",
        "libcudss.so.0",
    ] {
        assert!(is_toolkit_library(toolkit, NativeFormat::Elf), "{toolkit}");
    }
    for host in [
        "libcuda.so.1",
        "libcudadebugger.so.1",
        "libnvidia-ml.so.1",
        "libc.so.6",
        "libstdc++.so.6",
        "libgomp.so.1",
    ] {
        assert!(!is_toolkit_library(host, NativeFormat::Elf), "{host}");
    }
    for toolkit in [
        "cudart64_12.dll",
        "cublasLt64_12.dll",
        "nvrtc64_120_0.dll",
        "nvJitLink_120_0.dll",
        "CUFFT64_11.DLL",
    ] {
        assert!(is_toolkit_library(toolkit, NativeFormat::Pe), "{toolkit}");
    }
    for host in ["nvcuda.dll", "NVML.dll", "KERNEL32.dll", "vcruntime140.dll"] {
        assert!(!is_toolkit_library(host, NativeFormat::Pe), "{host}");
    }
}

#[test]
fn a_windows_build_must_carry_every_cuda_dll_it_imports() {
    let root = tempfile::TempDir::new().unwrap();
    let build = root.path();
    std::fs::write(
        build.join("ggml-cuda.dll"),
        pe_importing(
            &[
                "cudart64_12.dll",
                "cublas64_12.dll",
                "nvcuda.dll",
                "KERNEL32.dll",
            ],
            &[],
        ),
    )
    .unwrap();
    std::fs::write(
        build.join("llama-server.exe"),
        pe_importing(&["ggml.dll"], &[]),
    )
    .unwrap();
    std::fs::write(build.join("CUDART64_12.DLL"), pe_importing(&[], &[])).unwrap();
    std::fs::write(
        build.join("cublas64_12.dll"),
        pe_importing(&["cublasLt64_12.dll"], &[]),
    )
    .unwrap();
    std::fs::write(build.join("LICENSE"), b"not a binary").unwrap();

    let refused = check_toolkit_closure(&[build], NativeFormat::Pe, "the archive")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("cublasLt64_12.dll (needed by cublas64_12.dll)"),
        "{refused}"
    );
    assert!(!refused.contains("nvcuda"), "{refused}");

    std::fs::write(build.join("cublasLt64_12.dll"), pe_importing(&[], &[])).unwrap();
    check_toolkit_closure(&[build], NativeFormat::Pe, "the archive").unwrap();

    // A damaged DLL is refused by name.
    std::fs::write(build.join("ggml-base.dll"), b"MZ damaged").unwrap();
    let refused = check_toolkit_closure(&[build], NativeFormat::Pe, "the archive")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("ggml-base.dll is a damaged or unreadable PE file"),
        "{refused}"
    );
}
