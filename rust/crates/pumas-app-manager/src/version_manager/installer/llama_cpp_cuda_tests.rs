//! The CUDA libraries of llama.cpp CUDA builds: what a build requires, how
//! its linked libraries are read and checked, and where upstream's Windows
//! CUDA runtime DLLs go.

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

fn needed_of(bytes: &[u8]) -> Option<Vec<String>> {
    elf_needed(&mut std::io::Cursor::new(bytes))
}

#[test]
fn a_build_requires_its_cuda_runtime_and_cublas_at_its_toolkit_or_newer() {
    let texts = |major, minor| -> Vec<String> {
        requirements(CudaToolkit { major, minor })
            .unwrap()
            .into_iter()
            .map(|requirement| requirement.text)
            .collect()
    };
    assert_eq!(
        texts(12, 8),
        [
            "nvidia-cuda-runtime-cu12>=12.8,<13",
            "nvidia-cublas-cu12>=12.8,<13"
        ]
    );
    // NVIDIA publishes CUDA 13 libraries without the `-cuNN` suffix.
    assert_eq!(
        texts(13, 5),
        ["nvidia-cuda-runtime>=13.5,<14", "nvidia-cublas>=13.5,<14"]
    );
}

#[test]
fn the_libraries_an_elf_file_links_are_read_from_its_dynamic_section() {
    assert_eq!(
        needed_of(&elf_needing(&["libcudart.so.12", "libc.so.6"])),
        Some(vec!["libcudart.so.12".to_owned(), "libc.so.6".to_owned()])
    );
    assert_eq!(needed_of(&elf_needing(&[])), Some(Vec::new()));
    assert_eq!(needed_of(b"#!/bin/sh\necho not a library\n"), None);
    let truncated = elf_needing(&["libcublas.so.12"]);
    assert_eq!(needed_of(&truncated[..truncated.len() - 70]), None);
}

#[cfg(target_os = "linux")]
#[test]
fn the_libraries_a_real_executable_links_are_read() {
    // This test binary is linked by the system toolchain, not by the fixture
    // writer above, and links the C library.
    let mut file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let needed = elf_needed(&mut file).expect("the test binary is an ELF file");
    assert!(
        needed.iter().any(|name| name.starts_with("libc.so")),
        "{needed:?}"
    );
}

#[test]
fn a_build_is_checked_for_every_cuda_library_it_and_its_libraries_link() {
    let root = tempfile::TempDir::new().unwrap();
    let build = root.path().join("llama-b12969");
    let libraries = root.path().join("cuda").join("lib");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::create_dir_all(&libraries).unwrap();
    std::fs::write(
        build.join("libggml-cuda.so"),
        elf_needing(&[
            "libggml-base.so.0",
            "libcudart.so.12",
            "libcublas.so.12",
            "libcuda.so.1",
            "libstdc++.so.6",
        ]),
    )
    .unwrap();
    std::fs::write(build.join("libggml-base.so.0"), elf_needing(&["libc.so.6"])).unwrap();
    std::fs::write(build.join("llama-server"), b"#!/bin/sh\n").unwrap();
    std::fs::write(
        libraries.join("libcudart.so.12"),
        elf_needing(&["libc.so.6"]),
    )
    .unwrap();
    std::fs::write(
        libraries.join("libcublas.so.12"),
        elf_needing(&["libcublasLt.so.12", "libc.so.6"]),
    )
    .unwrap();

    // cuBLAS links cuBLASLt, which nothing installed: refused with the name
    // and who needs it. The driver and the C++ runtime are the host's.
    let refused = check_linked_libraries(&build, &libraries)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("libcublasLt.so.12 (needed by libcublas.so.12)"),
        "{refused}"
    );
    assert!(!refused.contains("libcuda.so.1"), "{refused}");
    assert!(!refused.contains("libstdc++"), "{refused}");

    std::fs::write(
        libraries.join("libcublasLt.so.12"),
        elf_needing(&["libc.so.6"]),
    )
    .unwrap();
    check_linked_libraries(&build, &libraries).unwrap();

    // A build that also links NCCL names it.
    std::fs::write(
        build.join("libggml-cuda.so"),
        elf_needing(&["libcudart.so.12", "libnccl.so.2"]),
    )
    .unwrap();
    let refused = check_linked_libraries(&build, &libraries)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("libnccl.so.2 (needed by libggml-cuda.so)"),
        "{refused}"
    );
}

#[test]
fn the_backend_directory_is_where_the_cuda_backend_is() {
    let root = tempfile::TempDir::new().unwrap();
    let refused = backend_dir(root.path()).unwrap_err().to_string();
    assert!(refused.contains("not a CUDA build"), "{refused}");
    let build = root.path().join("llama-b12969");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join(cuda_backend_library()), b"backend").unwrap();
    assert_eq!(backend_dir(root.path()).unwrap(), build);
}

#[test]
fn upstream_windows_cuda_runtime_dlls_go_beside_the_server() {
    let root = tempfile::TempDir::new().unwrap();
    let build = root.path().join("build");
    let unpacked = root.path().join(".cuda-runtime");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::create_dir_all(&unpacked).unwrap();
    for name in ["cudart64_12.dll", "cublas64_12.dll", "cublasLt64_12.dll"] {
        std::fs::write(unpacked.join(name), name.as_bytes()).unwrap();
    }
    place_windows_runtime(&unpacked, &build).unwrap();
    for name in ["cudart64_12.dll", "cublas64_12.dll", "cublasLt64_12.dll"] {
        assert!(build.join(name).is_file(), "{name}");
    }
    assert!(!unpacked.exists());

    // An archive without cuBLASLt is refused with the missing name.
    let partial = root.path().join(".partial");
    std::fs::create_dir_all(&partial).unwrap();
    std::fs::write(partial.join("cudart64_13.dll"), b"runtime").unwrap();
    std::fs::write(partial.join("cublas64_13.dll"), b"cublas").unwrap();
    let other = root.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let refused = place_windows_runtime(&partial, &other)
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("cublaslt64_*"), "{refused}");
}
