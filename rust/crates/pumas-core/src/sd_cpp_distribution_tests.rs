use super::*;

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

/// Upstream's asset names across its naming changes: release
/// master-1283-9c4cbc6 (current), master-886-15f335d (ROCm 7.14, macOS 26.6)
/// and master-506-c9cd497 (unversioned ROCm, macOS 15, and CPU builds split
/// by instruction set instead of one `cpu` zip).
const RELEASES: [(&str, &[&str]); 3] = [
    (
        "master-1283-9c4cbc6",
        &[
            "cudart-sd-bin-win-cu12-x64.zip",
            "sd-master-9c4cbc6-bin-Darwin-macOS-26.7.3-arm64.zip",
            "sd-master-9c4cbc6-bin-Linux-Ubuntu-24.04-x86_64-rocm-10.1.0.zip",
            "sd-master-9c4cbc6-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip",
            "sd-master-9c4cbc6-bin-Linux-Ubuntu-24.04-x86_64.zip",
            "sd-master-9c4cbc6-bin-win-cpu-x64.zip",
            "sd-master-9c4cbc6-bin-win-cuda12-x64.zip",
            "sd-master-9c4cbc6-bin-win-rocm-10.1.0-x64.zip",
            "sd-master-9c4cbc6-bin-win-vulkan-x64.zip",
        ],
    ),
    (
        "master-886-15f335d",
        &[
            "cudart-sd-bin-win-cu12-x64.zip",
            "sd-master-15f335d-bin-Darwin-macOS-26.6.2-arm64.zip",
            "sd-master-15f335d-bin-Linux-Ubuntu-24.04-x86_64-rocm-7.14.0.zip",
            "sd-master-15f335d-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip",
            "sd-master-15f335d-bin-Linux-Ubuntu-24.04-x86_64.zip",
            "sd-master-15f335d-bin-win-cpu-x64.zip",
            "sd-master-15f335d-bin-win-cuda12-x64.zip",
            "sd-master-15f335d-bin-win-rocm-7.14.0-x64.zip",
            "sd-master-15f335d-bin-win-vulkan-x64.zip",
        ],
    ),
    (
        "master-506-c9cd497",
        &[
            "cudart-sd-bin-win-cu12-x64.zip",
            "sd-master-c9cd497-bin-Darwin-macOS-15.7.3-arm64.zip",
            "sd-master-c9cd497-bin-Linux-Ubuntu-24.04-x86_64-rocm.zip",
            "sd-master-c9cd497-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip",
            "sd-master-c9cd497-bin-Linux-Ubuntu-24.04-x86_64.zip",
            "sd-master-c9cd497-bin-win-avx-x64.zip",
            "sd-master-c9cd497-bin-win-avx2-x64.zip",
            "sd-master-c9cd497-bin-win-avx512-x64.zip",
            "sd-master-c9cd497-bin-win-cuda12-x64.zip",
            "sd-master-c9cd497-bin-win-noavx-x64.zip",
            "sd-master-c9cd497-bin-win-rocm-x64.zip",
            "sd-master-c9cd497-bin-win-vulkan-x64.zip",
        ],
    ),
];

/// The build each release lists for a platform, and the zip it installs.
fn listed(tag: &str, names: &[&str], os: &str, arch: &str) -> Vec<(String, String)> {
    installable_releases(vec![release(tag, names)], os, arch, None)
        .into_iter()
        .map(|entry| (entry.tag_name, entry.assets[0].name.clone()))
        .collect()
}

#[test]
fn windows_x64_selects_each_builds_zip_across_upstream_naming_changes() {
    for (tag, names) in RELEASES {
        let commit = release_commit(tag).unwrap();
        let zip = |platform: &str| format!("sd-master-{commit}-bin-{platform}.zip");
        let rocm = names
            .iter()
            .find(|name| name.contains("-bin-win-rocm"))
            .unwrap()
            .to_string();
        let mut expected = vec![
            (format!("{tag}+cuda12"), zip("win-cuda12-x64")),
            (format!("{tag}+vulkan"), zip("win-vulkan-x64")),
            (format!("{tag}+rocm"), rocm),
        ];
        // The oldest naming splits the CPU build by instruction set; Pumas
        // offers only upstream's single CPU zip, so that release lists none.
        if names.contains(&zip("win-cpu-x64").as_str()) {
            expected.push((format!("{tag}+cpu"), zip("win-cpu-x64")));
        }
        assert_eq!(listed(tag, names, "windows", "x86_64"), expected, "{tag}");
        // The CUDA 12 build downloads its runtime zip beside it.
        let entry = &installable_releases(
            vec![release(tag, names)],
            "windows",
            "x86_64",
            Some(SdBuild::Cuda12),
        )[0];
        assert_eq!(entry.tag_name, format!("{tag}+cuda12"));
        assert_eq!(entry.total_size, Some(14), "{tag}");
    }
}

#[test]
fn apple_silicon_selects_the_metal_zip_and_other_macs_and_arm_windows_say_why() {
    for (tag, names) in RELEASES {
        let darwin = names
            .iter()
            .find(|name| name.contains("-bin-Darwin-"))
            .unwrap()
            .to_string();
        assert_eq!(
            listed(tag, names, "macos", "aarch64"),
            [(format!("{tag}+metal"), darwin)],
            "{tag}"
        );
        assert!(listed(tag, names, "macos", "x86_64").is_empty());
        assert!(listed(tag, names, "windows", "aarch64").is_empty());
    }
    assert!(platform_supported("macos", "x86_64")
        .unwrap_err()
        .contains("Apple silicon (arm64) only; this host is x86_64"));
    assert!(platform_supported("windows", "aarch64")
        .unwrap_err()
        .contains("x64 builds only for windows; this host is aarch64"));
    assert!(platform_supported("freebsd", "x86_64")
        .unwrap_err()
        .contains("no build for freebsd"));
}

#[test]
fn the_recommended_build_follows_the_accelerator_on_windows_and_macos() {
    let nvidia = HostGpu {
        nvidia: true,
        amd: false,
    };
    let amd = HostGpu {
        nvidia: false,
        amd: true,
    };
    let (tag, names) = RELEASES[0];
    let first = |gpu: &HostGpu, os: &str, arch: &str| {
        installable_releases(
            vec![release(tag, names)],
            os,
            arch,
            gpu.recommended_build(os),
        )
        .into_iter()
        .next()
        .map(|entry| (entry.tag_name, entry.name))
        .unwrap()
    };
    let (cuda, label) = first(&nvidia, "windows", "x86_64");
    assert_eq!(cuda, format!("{tag}+cuda12"));
    assert!(label.contains("recommended for this GPU"), "{label}");
    assert_eq!(first(&amd, "windows", "x86_64").0, format!("{tag}+rocm"));
    assert_eq!(
        first(&HostGpu::default(), "windows", "x86_64").0,
        format!("{tag}+vulkan")
    );
    assert_eq!(first(&nvidia, "macos", "aarch64").0, format!("{tag}+metal"));
}

/// A CUDA build on a host without the NVIDIA driver, or with one too old for
/// its CUDA runtime, is refused with the reason and where the driver comes
/// from; a build without a CUDA runtime (Metal, Vulkan, CPU) is not checked.
#[test]
fn a_cuda_build_without_a_fitting_driver_is_refused_with_the_reason() {
    use crate::trellis_cpp_distribution::driver_refusal;
    // The caller passes where the driver comes from; the platform's own link is
    // behind the `nvidia-driver` feature, which inference-disabled builds lack.
    const NVIDIA_DRIVER_DOWNLOAD_URL: &str = "https://driver.example/";
    // The Windows `+cuda12` layout: upstream's runtime zip beside the server.
    let windows = tempfile::tempdir().unwrap();
    for file in ["sd-server.exe", "cudart64_12.dll", "cublas64_12.dll"] {
        std::fs::write(windows.path().join(file), b"MZ").unwrap();
    }
    let required = installed_cuda_major(windows.path());
    assert_eq!(required, Some(12));
    let refuse = |driver| {
        driver_refusal(
            "stable-diffusion.cpp",
            required,
            driver,
            NVIDIA_DRIVER_DOWNLOAD_URL,
        )
    };
    let missing = refuse(None).unwrap();
    assert!(
        missing.contains("no NVIDIA driver is installed") && missing.contains("Vulkan build"),
        "{missing}"
    );
    assert!(missing.contains(NVIDIA_DRIVER_DOWNLOAD_URL), "{missing}");
    let old = refuse(Some(11080)).unwrap();
    assert!(old.contains("supports CUDA 11.8"), "{old}");
    assert_eq!(refuse(Some(12040)), None);
    let metal = tempfile::tempdir().unwrap();
    std::fs::write(metal.path().join("sd-server"), b"server").unwrap();
    assert_eq!(installed_cuda_major(metal.path()), None);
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
    // A label from the registry that is not a commit is refused, not sliced
    // inside a character.
    assert!(!image_matches_release(
        "95bb62é",
        "master-1173-95bb623+cuda"
    ));
    assert!(!image_matches_release("95b", "master-1173-95bb623+cuda"));
    assert_eq!(
        SdBuild::from_tag("master-1173-95bb623+cuda"),
        Some(SdBuild::Cuda)
    );
}

#[test]
fn only_the_server_and_its_libraries_leave_the_image() {
    assert_eq!(
        oci_install_path("sd.cpp/bin/sd-server"),
        Some("sd-server".into())
    );
    assert_eq!(
        oci_install_path("./sd.cpp/bin/libggml-cuda.so"),
        Some("libggml-cuda.so".into())
    );
    assert_eq!(oci_install_path("sd.cpp/bin/nested/x"), None);
    // CUDA comes from NVIDIA's wheels, never from the image's CUDA layer.
    assert_eq!(
        oci_install_path("usr/local/cuda-12.6/targets/x86_64-linux/lib/libcublasLt.so.12.6.4.1"),
        None
    );
    assert_eq!(
        oci_install_path("usr/lib/x86_64-linux-gnu/libcuda.so.1"),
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
fn layer_paths_that_name_no_file_are_not_taken() {
    assert_eq!(oci_install_path("sd.cpp/bin/."), None);
    assert_eq!(oci_install_path("sd.cpp/bin/.."), None);
    assert_eq!(oci_install_path("sd.cpp/bin/"), None);
    assert_eq!(oci_install_path("/sd.cpp/bin/sd-server"), None);
    assert_eq!(oci_install_path("sd.cpp/bin/../../etc/passwd"), None);
}

/// The environment of upstream's CUDA image (nvidia/cuda 12.6.3 runtime base).
fn image_env() -> Vec<String> {
    [
        "PATH=/usr/local/nvidia/bin:/usr/local/cuda/bin:/usr/bin",
        "NV_CUDA_CUDART_VERSION=12.6.77-1",
        "CUDA_VERSION=12.6.3",
        "NV_LIBCUBLAS_VERSION=12.6.4.1-1",
        "NCCL_VERSION=2.23.4-1",
        "NV_LIBNCCL_PACKAGE=libnccl2=2.23.4-1+cuda12.6",
    ]
    .map(String::from)
    .to_vec()
}

#[test]
fn the_cuda_wheels_follow_the_image_configuration() {
    let requirement = cuda_requirement(&image_env()).unwrap();
    assert_eq!(requirement.cuda_major, 12);
    assert_eq!(
        requirement.wheels,
        [
            ("nvidia-cuda-runtime-cu12".into(), "12.6.77".into()),
            ("nvidia-cublas-cu12".into(), "12.6.4.1".into()),
            ("nvidia-nccl-cu12".into(), "2.23.4".into()),
        ]
    );
    // A CUDA 13 base names CUDA 13 wheels; nothing is fixed to 12.
    let thirteen: Vec<String> = image_env()
        .into_iter()
        .map(|entry| entry.replace("CUDA_VERSION=12.6.3", "CUDA_VERSION=13.0.1"))
        .collect();
    assert_eq!(
        cuda_requirement(&thirteen).unwrap().wheels[0].0,
        "nvidia-cuda-runtime-cu13"
    );
    let without_nccl: Vec<String> = image_env()
        .into_iter()
        .filter(|entry| !entry.starts_with("NCCL_VERSION="))
        .collect();
    let refusal = cuda_requirement(&without_nccl).unwrap_err();
    assert!(refusal.contains("NCCL_VERSION"), "{refusal}");
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(library_path(dir.path()), None);
    std::fs::create_dir_all(dir.path().join(CUDA_LIBRARY_DIR)).unwrap();
    assert_eq!(library_path(dir.path()), Some(dir.path().join("cuda/lib")));
}

#[test]
fn the_installed_cuda_runtime_is_found_beside_the_server_or_in_its_library_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(installed_cuda_major(dir.path()), None);
    // Linux `+cuda`: NVIDIA's wheels land in the version's CUDA library dir.
    let lib = dir.path().join(CUDA_LIBRARY_DIR);
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("libcudart.so.12"), b"").unwrap();
    assert_eq!(installed_cuda_major(dir.path()), Some(12));
    // Windows `+cuda12`: the runtime sits beside the server.
    let windows = tempfile::tempdir().unwrap();
    std::fs::write(windows.path().join("cudart64_12.dll"), b"").unwrap();
    assert_eq!(installed_cuda_major(windows.path()), Some(12));
}

#[test]
fn weights_are_placed_by_the_free_memory_of_the_runtimes_gpu() {
    let gpu = "GPU 1 (fixture)";
    // 8 GiB of weights and 3 GiB headroom fit in 16 GiB: resident.
    let fits = memory_placement(8 * GIB, Ok((gpu, 16 * GIB)));
    assert!(fits.args.is_empty(), "{fits:?}");
    assert!(fits.reason.contains(gpu), "{}", fits.reason);
    // They do not fit in 10 GiB: offloaded within what is free, less the
    // reserve left to other processes.
    let tight = memory_placement(8 * GIB, Ok((gpu, 10 * GIB)));
    assert_eq!(tight.args, ["--offload-to-cpu", "--max-vram", "9.0"]);
    assert!(tight.reason.contains(gpu), "{}", tight.reason);
    // Too little for a bounded budget: offloaded without one.
    let full = memory_placement(8 * GIB, Ok((gpu, GIB)));
    assert_eq!(full.args, ["--offload-to-cpu"]);
    // No reading: the runtime places the weights, and the reason says why.
    let unknown = memory_placement(8 * GIB, Err("no GPU memory reading"));
    assert!(unknown.args.is_empty(), "{unknown:?}");
    assert!(
        unknown.reason.contains("no GPU memory reading"),
        "{}",
        unknown.reason
    );
}

use crate::native_elf::fixture::elf;

/// A host whose libraries are ELF fixtures in `dir`.
fn host_in(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
    move |name| Some(dir.join(name)).filter(|path| path.is_file())
}

/// An installed CUDA build: the server, the library it links, the CUDA
/// backend and its CUDA libraries.
fn cuda_version(root: &Path, server_needs: &[(&str, &[&str])]) {
    let cuda = root.join(CUDA_LIBRARY_DIR);
    std::fs::create_dir_all(&cuda).unwrap();
    let put =
        |dir: &Path, name: &str, bytes: Vec<u8>| std::fs::write(dir.join(name), bytes).unwrap();
    put(
        root,
        "sd-server",
        elf(
            &["libstable-diffusion.so", "libstdc++.so.6", "libc.so.6"],
            server_needs,
            &[],
        ),
    );
    put(
        root,
        "libstable-diffusion.so",
        elf(&["libcudart.so.12", "libgomp.so.1"], &[], &[]),
    );
    put(
        root,
        "libggml-cuda.so",
        elf(&["libcublas.so.12", "libcuda.so.1"], &[], &[]),
    );
    put(root, "start-server.sh", b"exec ./sd-server\n".to_vec());
    put(&cuda, "libcudart.so.12", elf(&["libc.so.6"], &[], &[]));
    put(&cuda, "libcublas.so.12", elf(&["libc.so.6"], &[], &[]));
}

fn host(dir: &Path, glibcxx: &[&str]) {
    let put = |name: &str, bytes: Vec<u8>| std::fs::write(dir.join(name), bytes).unwrap();
    put(
        "libc.so.6",
        elf(&[], &[], &["GLIBC_2.2.5", "GLIBC_2.34", "GLIBC_2.39"]),
    );
    put("libstdc++.so.6", elf(&[], &[], glibcxx));
    put("libgomp.so.1", elf(&[], &[], &[]));
}

#[test]
fn a_build_loading_only_its_own_and_host_owned_libraries_is_accepted() {
    let version = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    cuda_version(
        version.path(),
        &[
            ("libstdc++.so.6", &["GLIBCXX_3.4.32", "CXXABI_1.3.15"]),
            ("libc.so.6", &["GLIBC_2.34"]),
        ],
    );
    host(
        system.path(),
        &["GLIBCXX_3.4.32", "GLIBCXX_3.4.33", "CXXABI_1.3.15"],
    );
    // libcuda.so.1 is the host driver's: the launch-time driver check owns it.
    assert_eq!(
        link_refusal(version.path(), SdBuild::Cuda, true, host_in(system.path())).unwrap(),
        None
    );
}

#[test]
fn a_cuda_library_the_version_lacks_is_refused_instead_of_loading_the_hosts() {
    let version = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    cuda_version(version.path(), &[]);
    host(system.path(), &[]);
    // A future backend also links cuFFT, which the wheels did not supply.
    std::fs::write(
        version.path().join("libggml-cuda.so"),
        elf(
            &["libcublas.so.12", "libcufft.so.12", "libcuda.so.1"],
            &[],
            &[],
        ),
    )
    .unwrap();
    std::fs::write(system.path().join("libcufft.so.12"), elf(&[], &[], &[])).unwrap();
    let refusal = link_refusal(version.path(), SdBuild::Cuda, true, host_in(system.path()))
        .unwrap()
        .unwrap();
    assert!(
        refusal.contains("libcufft.so.12 (needed by libggml-cuda.so)"),
        "{refusal}"
    );
}

#[test]
fn an_older_cxx_runtime_is_refused_with_both_versions_and_fitting_advice() {
    let version = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    cuda_version(
        version.path(),
        &[("libstdc++.so.6", &["GLIBCXX_3.4.30", "GLIBCXX_3.4.32"])],
    );
    host(system.path(), &["GLIBCXX_3.4.29", "GLIBCXX_3.4.30"]);
    let refusal = link_refusal(version.path(), SdBuild::Cuda, true, host_in(system.path()))
        .unwrap()
        .unwrap();
    assert!(
        refusal.contains("libstdc++.so.6 GLIBCXX_3.4.32 (this host's newest is GLIBCXX_3.4.30)"),
        "{refusal}"
    );
    // The refused build is the CUDA build itself: no advice to install it.
    assert!(!refusal.contains("+cuda"), "{refusal}");
    // The same libraries in a Vulkan build (which has no CUDA backend).
    std::fs::remove_file(version.path().join("libggml-cuda.so")).unwrap();
    let vulkan = link_refusal(
        version.path(),
        SdBuild::Vulkan,
        true,
        host_in(system.path()),
    )
    .unwrap()
    .unwrap();
    assert!(vulkan.contains("install the +cuda build"), "{vulkan}");
    let no_nvidia = link_refusal(
        version.path(),
        SdBuild::Vulkan,
        false,
        host_in(system.path()),
    )
    .unwrap()
    .unwrap();
    assert!(!no_nvidia.contains("+cuda"), "{no_nvidia}");
}

#[test]
fn a_host_owned_library_the_host_lacks_is_named() {
    let version = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    cuda_version(version.path(), &[]);
    host(system.path(), &[]);
    std::fs::remove_file(system.path().join("libgomp.so.1")).unwrap();
    let refusal = link_refusal(version.path(), SdBuild::Cuda, true, host_in(system.path()))
        .unwrap()
        .unwrap();
    assert!(
        refusal.contains("libgomp.so.1 (needed by libstable-diffusion.so)")
            && refusal.contains("does not have"),
        "{refusal}"
    );
}
