//! The CUDA libraries of llama.cpp CUDA builds: what a build requires, how
//! its linked libraries are checked, where upstream's Windows CUDA runtime
//! DLLs go, and how an installed build is repaired.

use super::*;

use super::super::native_links::tests::{elf_needing, pe_importing};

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

    // A damaged library is refused by name, not skipped.
    let damaged = elf_needing(&["libcudart.so.12"]);
    std::fs::write(libraries.join("libcufft.so.11"), &damaged[..90]).unwrap();
    let refused = check_linked_libraries(&build, &libraries)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("libcufft.so.11 is a damaged or unreadable ELF file"),
        "{refused}"
    );
    std::fs::remove_file(libraries.join("libcufft.so.11")).unwrap();

    // A library outside any fixed list (cuFile) is still a toolkit library.
    std::fs::write(
        build.join("libggml-cuda.so"),
        elf_needing(&["libcudart.so.12", "libcufile.so.0"]),
    )
    .unwrap();
    let refused = check_linked_libraries(&build, &libraries)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("libcufile.so.0 (needed by libggml-cuda.so)"),
        "{refused}"
    );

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
    std::fs::write(
        build.join("ggml-cuda.dll"),
        pe_importing(&["cudart64_12.dll", "cublas64_12.dll", "nvcuda.dll"], &[]),
    )
    .unwrap();
    std::fs::write(build.join("cudart64_12.dll.txt"), b"not a dll").unwrap();
    std::fs::write(unpacked.join("cudart64_12.dll"), pe_importing(&[], &[])).unwrap();
    std::fs::write(
        unpacked.join("cublas64_12.dll"),
        pe_importing(&["cublasLt64_12.dll"], &[]),
    )
    .unwrap();
    std::fs::write(unpacked.join("cublasLt64_12.dll"), pe_importing(&[], &[])).unwrap();
    place_windows_runtime(&unpacked, &build).unwrap();
    for name in ["cudart64_12.dll", "cublas64_12.dll", "cublasLt64_12.dll"] {
        assert!(build.join(name).is_file(), "{name}");
    }
    assert!(!unpacked.exists());

    // An archive without the cuBLASLt its cuBLAS imports is refused by name.
    let other = root.path().join("other");
    let partial = root.path().join(".partial");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(&partial).unwrap();
    std::fs::write(
        other.join("ggml-cuda.dll"),
        pe_importing(&["cudart64_13.dll", "cublas64_13.dll"], &[]),
    )
    .unwrap();
    std::fs::write(partial.join("cudart64_13.dll"), pe_importing(&[], &[])).unwrap();
    std::fs::write(
        partial.join("cublas64_13.dll"),
        pe_importing(&["cublasLt64_13.dll"], &[]),
    )
    .unwrap();
    let refused = place_windows_runtime(&partial, &other)
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("cublasLt64_13.dll (needed by cublas64_13.dll)"),
        "{refused}"
    );
}

#[test]
fn the_cuda_major_is_read_from_the_runtime_the_backend_links() {
    let root = tempfile::TempDir::new().unwrap();
    let backend = root.path().join(cuda_backend_library());
    std::fs::write(
        &backend,
        elf_needing(&["libcublas.so.13", "libcudart.so.13"]),
    )
    .unwrap();
    assert_eq!(linked_cuda_major(root.path()).unwrap(), Some(13));
    std::fs::write(&backend, elf_needing(&["libcublas.so.12"])).unwrap();
    assert_eq!(linked_cuda_major(root.path()).unwrap(), None);
    std::fs::write(&backend, &elf_needing(&["libcudart.so.12"])[..50]).unwrap();
    assert!(linked_cuda_major(root.path()).is_err());
}
