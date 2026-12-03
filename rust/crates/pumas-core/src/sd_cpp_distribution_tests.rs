use super::*;
use std::io::Cursor;

fn asset(name: &str, size: u64) -> GitHubAsset {
    GitHubAsset {
        name: name.into(),
        size,
        download_url: format!("https://example.invalid/{name}"),
        content_type: None,
    }
}

fn release(tag: &str, names: &[&str]) -> GitHubRelease {
    serde_json::from_value(serde_json::json!({
        "tag_name": tag, "name": tag, "published_at": "2026-12-02T00:00:00Z",
        "html_url": "https://example.invalid",
        "assets": names.iter().map(|n| serde_json::to_value(asset(n, 7)).unwrap()).collect::<Vec<_>>(),
    }))
    .unwrap()
}

/// The asset names of upstream release master-1173-95bb623.
const UPSTREAM: [&str; 9] = [
    "cudart-sd-bin-win-cu12-x64.zip",
    "sd-master-95bb623-bin-Darwin-macOS-26.7.2-arm64.zip",
    "sd-master-95bb623-bin-Linux-Ubuntu-24.04-x86_64-rocm-10.1.0.zip",
    "sd-master-95bb623-bin-Linux-Ubuntu-26.04-x86_64-vulkan.zip",
    "sd-master-95bb623-bin-Linux-Ubuntu-26.04-x86_64.zip",
    "sd-master-95bb623-bin-win-cpu-x64.zip",
    "sd-master-95bb623-bin-win-cuda12-x64.zip",
    "sd-master-95bb623-bin-win-rocm-10.1.0-x64.zip",
    "sd-master-95bb623-bin-win-vulkan-x64.zip",
];

#[test]
fn upstream_asset_names_classify_by_build_and_platform() {
    let classified: Vec<_> = UPSTREAM.iter().map(|n| classify_asset(n)).collect();
    assert_eq!(
        classified,
        [
            None,
            Some((SdBuild::Metal, "macos", "aarch64")),
            Some((SdBuild::Rocm, "linux", "x86_64")),
            Some((SdBuild::Vulkan, "linux", "x86_64")),
            Some((SdBuild::Cpu, "linux", "x86_64")),
            Some((SdBuild::Cpu, "windows", "x86_64")),
            Some((SdBuild::Cuda12, "windows", "x86_64")),
            Some((SdBuild::Rocm, "windows", "x86_64")),
            Some((SdBuild::Vulkan, "windows", "x86_64")),
        ]
    );
    assert_eq!(
        classify_asset("sd-master-95bb623-bin-win-avx512-x64.zip"),
        None
    );
    assert_eq!(classify_asset("source.tar.gz"), None);
}

#[test]
fn linux_lists_the_image_cuda_build_for_the_newest_release_only() {
    let listed = installable_releases(
        vec![
            release("master-1173-95bb623", &UPSTREAM),
            release("master-1172-d3400ce", &UPSTREAM),
        ],
        "linux",
        "x86_64",
        Some(SdBuild::Cuda),
    );
    let tags: Vec<_> = listed.iter().map(|r| r.tag_name.as_str()).collect();
    assert_eq!(
        tags,
        [
            "master-1173-95bb623+cuda",
            "master-1173-95bb623+vulkan",
            "master-1173-95bb623+rocm",
            "master-1173-95bb623+cpu",
            "master-1172-d3400ce+vulkan",
            "master-1172-d3400ce+rocm",
            "master-1172-d3400ce+cpu",
        ]
    );
    assert!(listed[0].name.contains("recommended"));
    assert_eq!(listed[0].assets[0].name, OCI_IMAGE);
    assert_eq!(listed[0].total_size, None);
}

#[test]
fn windows_cuda_needs_its_runtime_archive_and_counts_its_size() {
    let listed = installable_releases(
        vec![release("master-1173-95bb623", &UPSTREAM)],
        "windows",
        "x86_64",
        Some(SdBuild::Cuda12),
    );
    assert_eq!(listed[0].tag_name, "master-1173-95bb623+cuda12");
    assert_eq!(listed[0].total_size, Some(14));
    let without_runtime: Vec<&str> = UPSTREAM[1..].to_vec();
    let listed = installable_releases(
        vec![release("master-1173-95bb623", &without_runtime)],
        "windows",
        "x86_64",
        Some(SdBuild::Cuda12),
    );
    assert!(listed.iter().all(|r| !r.tag_name.ends_with("+cuda12")));
}

#[test]
fn macos_lists_metal_and_unsupported_platforms_say_why() {
    let listed = installable_releases(
        vec![release("master-1173-95bb623", &UPSTREAM)],
        "macos",
        "aarch64",
        Some(SdBuild::Metal),
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].tag_name, "master-1173-95bb623+metal");
    assert!(installable_releases(
        vec![release("master-1173-95bb623", &UPSTREAM)],
        "macos",
        "x86_64",
        None
    )
    .is_empty());
    assert!(platform_supported("macos", "x86_64")
        .unwrap_err()
        .contains("Apple silicon"));
    assert!(platform_supported("linux", "aarch64")
        .unwrap_err()
        .contains("x64 builds only"));
}

#[test]
fn the_image_is_the_build_of_the_release_with_its_commit() {
    assert_eq!(release_commit("master-1173-95bb623+cuda"), Some("95bb623"));
    assert_eq!(release_commit("v1.0"), None);
    let revision = "95bb623c301d6d7ececcc70c474bec8958afe36f";
    assert!(image_matches_release(revision, "master-1173-95bb623+cuda"));
    assert!(!image_matches_release(revision, "master-1172-d3400ce+cuda"));
    assert_eq!(
        SdBuild::from_tag("master-1173-95bb623+cuda"),
        Some(SdBuild::Cuda)
    );
}

#[test]
fn only_the_server_and_its_runtime_libraries_leave_the_image() {
    assert_eq!(
        oci_install_path("sd.cpp/bin/sd-server"),
        Some("sd-server".into())
    );
    assert_eq!(
        oci_install_path("./sd.cpp/bin/libggml-cuda.so"),
        Some("libggml-cuda.so".into())
    );
    assert_eq!(oci_install_path("sd.cpp/bin/nested/x"), None);
    assert_eq!(
        oci_install_path("usr/local/cuda-12.6/targets/x86_64-linux/lib/libcublasLt.so.12.6.4.1"),
        Some("libcublasLt.so.12.6.4.1".into())
    );
    assert_eq!(
        oci_install_path("usr/lib/x86_64-linux-gnu/libgomp.so.1.0.0"),
        Some("libgomp.so.1.0.0".into())
    );
    // The CUDA backend does not load without NCCL.
    assert_eq!(
        oci_install_path("usr/lib/x86_64-linux-gnu/libnccl.so.2.23.4"),
        Some("libnccl.so.2.23.4".into())
    );
    // The driver library and anything else in the image stay out.
    assert_eq!(
        oci_install_path("usr/lib/x86_64-linux-gnu/libcuda.so.1"),
        None
    );
    assert_eq!(
        oci_install_path("usr/local/cuda-12.6/targets/x86_64-linux/lib/libcufft.so.11"),
        None
    );
    assert_eq!(oci_install_path("sd-server"), None);
}

#[test]
fn the_recommended_build_follows_the_host_gpu() {
    let nvidia = HostGpu {
        nvidia: true,
        amd: false,
    };
    let amd = HostGpu {
        nvidia: false,
        amd: true,
    };
    let none = HostGpu::default();
    assert_eq!(nvidia.recommended_build("linux"), Some(SdBuild::Cuda));
    assert_eq!(nvidia.recommended_build("windows"), Some(SdBuild::Cuda12));
    assert_eq!(amd.recommended_build("linux"), Some(SdBuild::Rocm));
    assert_eq!(none.recommended_build("linux"), Some(SdBuild::Vulkan));
    assert_eq!(none.recommended_build("macos"), Some(SdBuild::Metal));
}

#[test]
fn every_recipe_slot_upstream_documents_has_its_option() {
    for slot in [
        "model",
        "diffusion_model",
        "high_noise_diffusion_model",
        "uncond_diffusion_model",
        "clip_l",
        "clip_g",
        "t5xxl",
        "llm",
        "llm_vision",
        "audio_encoder",
        "embeddings_connectors",
        "clip_vision",
        "vae",
        "audio_vae",
        "tae",
        "taesd",
        "tokenizer",
        "control_net",
    ] {
        assert!(slot_flag(slot).is_some(), "{slot}");
    }
    assert_eq!(slot_flag("audio_vae"), Some("--audio-vae"));
    assert_eq!(slot_flag("ip_adapter"), None);
}

/// A minimal ELF64 file holding one `SHT_GNU_verneed` section that needs the
/// given version names from `libc.so.6`, and its string table.
fn elf_needing(versions: &[&str]) -> Vec<u8> {
    let mut strings = b"\0libc.so.6\0".to_vec();
    let mut name_offsets = Vec::new();
    for version in versions {
        name_offsets.push(strings.len() as u32);
        strings.extend_from_slice(version.as_bytes());
        strings.push(0);
    }
    let mut verneed = Vec::new();
    verneed.extend_from_slice(&1u16.to_le_bytes()); // vn_version
    verneed.extend_from_slice(&(versions.len() as u16).to_le_bytes()); // vn_cnt
    verneed.extend_from_slice(&1u32.to_le_bytes()); // vn_file
    verneed.extend_from_slice(&16u32.to_le_bytes()); // vn_aux
    verneed.extend_from_slice(&0u32.to_le_bytes()); // vn_next
    for (index, offset) in name_offsets.iter().enumerate() {
        verneed.extend_from_slice(&0u32.to_le_bytes()); // vna_hash
        verneed.extend_from_slice(&0u16.to_le_bytes()); // vna_flags
        verneed.extend_from_slice(&0u16.to_le_bytes()); // vna_other
        verneed.extend_from_slice(&offset.to_le_bytes()); // vna_name
        let next: u32 = if index + 1 < name_offsets.len() {
            16
        } else {
            0
        };
        verneed.extend_from_slice(&next.to_le_bytes());
    }
    let strings_at = 64u64;
    let verneed_at = strings_at + strings.len() as u64;
    let headers_at = verneed_at + verneed.len() as u64;
    let mut file = vec![0u8; 64];
    file[..4].copy_from_slice(b"\x7fELF");
    file[4] = 2;
    file[5] = 1;
    file[0x28..0x30].copy_from_slice(&headers_at.to_le_bytes());
    file[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
    file[0x3c..0x3e].copy_from_slice(&3u16.to_le_bytes());
    file.extend_from_slice(&strings);
    file.extend_from_slice(&verneed);
    let section = |kind: u32, offset: u64, size: u64, link: u32, info: u32| {
        let mut header = vec![0u8; 64];
        header[4..8].copy_from_slice(&kind.to_le_bytes());
        header[0x18..0x20].copy_from_slice(&offset.to_le_bytes());
        header[0x20..0x28].copy_from_slice(&size.to_le_bytes());
        header[0x28..0x2c].copy_from_slice(&link.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&info.to_le_bytes());
        header
    };
    file.extend(section(0, 0, 0, 0, 0));
    file.extend(section(3, strings_at, strings.len() as u64, 0, 0));
    file.extend(section(0x6fff_fffe, verneed_at, verneed.len() as u64, 1, 1));
    file
}

#[test]
fn the_glibc_requirement_is_read_from_the_version_needs() {
    let elf = elf_needing(&["GLIBC_2.34", "GLIBC_2.43", "GLIBC_2.2.5"]);
    let mut versions = elf_glibc_versions(&mut Cursor::new(elf)).unwrap();
    versions.sort();
    assert_eq!(
        versions,
        [GlibcVersion(2, 2), GlibcVersion(2, 34), GlibcVersion(2, 43)]
    );
    assert_eq!(
        elf_glibc_versions(&mut Cursor::new(b"#!/bin/sh\n".to_vec())),
        None
    );
    // A section larger than the bound is refused rather than allocated.
    let mut huge = elf_needing(&["GLIBC_2.34"]);
    let headers_at = u64::from_le_bytes(huge[0x28..0x30].try_into().unwrap()) as usize;
    let size_at = headers_at + 2 * 64 + 0x20;
    huge[size_at..size_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(elf_glibc_versions(&mut Cursor::new(huge)), None);
}

#[test]
fn a_directory_requires_its_newest_version_and_an_old_host_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sd-server"), elf_needing(&["GLIBC_2.38"])).unwrap();
    std::fs::write(dir.path().join("libggml.so"), elf_needing(&["GLIBC_2.43"])).unwrap();
    std::fs::write(dir.path().join("start-server.sh"), b"#!/bin/sh\n").unwrap();
    let required = required_glibc(dir.path()).unwrap();
    assert_eq!(required, Some(GlibcVersion(2, 43)));
    let refusal = glibc_refusal(required, Some(GlibcVersion(2, 39)), "Vulkan").unwrap();
    assert!(
        refusal.contains("2.43") && refusal.contains("2.39"),
        "{refusal}"
    );
    assert_eq!(
        glibc_refusal(required, Some(GlibcVersion(2, 43)), "Vulkan"),
        None
    );
    assert_eq!(glibc_refusal(None, None, "Metal"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn this_host_reports_its_glibc() {
    // The test process runs on the GNU C library on every supported Linux CI host.
    let host = host_glibc().expect("glibc host");
    assert!(host >= GlibcVersion(2, 17), "{host}");
}
