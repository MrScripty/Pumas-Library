//! The CUDA toolkit closure check, on fixture ELF and PE files from
//! [`pumas_library::native_links::fixtures`].

use super::*;

pub(in crate::version_manager::installer) use pumas_library::native_links::fixtures::{
    elf_needing, pe_importing,
};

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
