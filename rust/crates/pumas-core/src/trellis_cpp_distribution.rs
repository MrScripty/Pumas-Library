//! trellis.cpp: the native runtime that serves image-to-3D generation
//! (ADR 0010). This module owns the facts the installer, the launcher and the
//! serving adapter share about it.
//!
//! - **Builds.** Each `pwilkin/trellis.cpp` release publishes one archive per
//!   build, named `trellis-<build>-<os>-x64.<tar.gz|zip>` by upstream's release
//!   workflow: `cuda` (CUDA 13, compute capability 7.5 and newer), `cuda12`
//!   (the legacy CUDA 12 build for Pascal and Volta), `vulkan` and `rocm`, for
//!   Linux (`.tar.gz`) and Windows (`.zip`). There is no macOS build. The
//!   listing offers every build of every release as `<tag>+<build>`; none is
//!   pinned, and the build that fits this host's GPU is listed first.
//! - **Layout.** Both archives are flat: the server (`trellis-server`,
//!   `trellis-server.exe`) sits beside the ggml backend libraries and, for a
//!   CUDA build, the CUDA runtime and cuBLAS it bundles. Linux links them with
//!   an `$ORIGIN` run path; Windows loads DLLs from the executable's
//!   directory first.
//! - **Host driver.** The NVIDIA driver belongs to the operating system. A CUDA
//!   build bundles its CUDA runtime (`libcudart.so.<major>`,
//!   `cudart64_<major>.dll`); it runs on a driver that supports that CUDA
//!   major version or newer (NVIDIA's CUDA minor-version compatibility, CUDA
//!   Compatibility guide). The major version is read from the installed
//!   files, not from a table here. The Windows ROCm and Vulkan archives
//!   bundle no GPU runtime (no HIP or Vulkan loader DLL): those come with the
//!   host's GPU driver.
//! - **Model files.** `trellis-server --models DIR` loads its weights by fixed
//!   file names in one directory ([`MODEL_FILES`]); that set is the runtime's
//!   declaration, not a per-model rule.

use std::path::{Path, PathBuf};

use crate::models::{GitHubAsset, GitHubRelease};

/// One upstream build of a trellis.cpp release. Its id is the suffix of an
/// installed tag (`v0.8.1+cuda`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrellisBuild {
    /// CUDA 13 build for NVIDIA GPUs of compute capability 7.5 and newer.
    Cuda,
    /// Legacy CUDA 12 build for NVIDIA Pascal and Volta GPUs.
    Cuda12,
    /// Vulkan build for any GPU with a Vulkan driver.
    Vulkan,
    /// ROCm build for AMD GPUs.
    Rocm,
}

/// The oldest compute capability a CUDA 13 build can target: CUDA 13.0 removed
/// code generation for Maxwell, Pascal and Volta (CUDA 13.0 release notes),
/// which is why upstream publishes the separate `cuda12` build.
pub const CUDA13_MIN_COMPUTE_CAPABILITY: (i32, i32) = (7, 5);

impl TrellisBuild {
    /// Every build, in upstream's listing order.
    pub const ALL: [Self; 4] = [Self::Cuda, Self::Cuda12, Self::Vulkan, Self::Rocm];

    /// The asset and tag-suffix name of this build.
    pub fn id(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Cuda12 => "cuda12",
            Self::Vulkan => "vulkan",
            Self::Rocm => "rocm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cuda => "CUDA 13",
            Self::Cuda12 => "CUDA 12, Pascal/Volta",
            Self::Vulkan => "Vulkan",
            Self::Rocm => "ROCm",
        }
    }

    /// The build named by an installed tag's suffix.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let (_, suffix) = tag.rsplit_once('+')?;
        Self::ALL.into_iter().find(|build| build.id() == suffix)
    }
}

/// The platform word upstream uses in asset names, or why there is none.
pub fn asset_platform(os: &str, arch: &str) -> Result<(&'static str, &'static str), String> {
    let platform = match os {
        "linux" => ("linux", "tar.gz"),
        "windows" => ("windows", "zip"),
        "macos" => {
            return Err(
                "trellis.cpp publishes no macOS build; image-to-3D generation through \
                 trellis.cpp is unavailable on macOS"
                    .to_string(),
            )
        }
        other => return Err(format!("trellis.cpp publishes no build for {other}")),
    };
    if arch != "x86_64" {
        return Err(format!(
            "trellis.cpp publishes x64 builds only; this host is {arch}"
        ));
    }
    Ok(platform)
}

/// Why trellis.cpp cannot serve on this host's operating system, if it cannot.
pub fn host_unavailable_reason() -> Option<String> {
    asset_platform(std::env::consts::OS, std::env::consts::ARCH).err()
}

/// The archive name of `build` for a platform.
pub fn asset_name(build: TrellisBuild, os: &str, arch: &str) -> Option<String> {
    let (platform, extension) = asset_platform(os, arch).ok()?;
    Some(format!("trellis-{}-{platform}-x64.{extension}", build.id()))
}

/// The archive of `build` in a release's assets, for a platform.
pub fn select_asset<'a>(
    assets: &'a [GitHubAsset],
    build: TrellisBuild,
    os: &str,
    arch: &str,
) -> Option<&'a GitHubAsset> {
    let name = asset_name(build, os, arch)?;
    assets.iter().find(|asset| asset.name == name)
}

/// The installable entries of trellis.cpp releases for a platform: one per
/// release and build it publishes an archive for (`<tag>+<build>`). The
/// `recommended` build, when this host has one, is listed first and says so.
pub fn installable_releases(
    releases: Vec<GitHubRelease>,
    os: &str,
    arch: &str,
    recommended: Option<TrellisBuild>,
) -> Vec<GitHubRelease> {
    let order = |build: TrellisBuild| {
        (
            Some(build) != recommended,
            TrellisBuild::ALL.iter().position(|b| *b == build),
        )
    };
    releases
        .into_iter()
        .flat_map(|release| {
            let mut builds: Vec<_> = TrellisBuild::ALL
                .into_iter()
                .filter_map(|build| {
                    select_asset(&release.assets, build, os, arch).map(|a| (build, a.clone()))
                })
                .collect();
            builds.sort_by_key(|(build, _)| order(*build));
            builds
                .into_iter()
                .map(|(build, asset)| {
                    let mut entry = release.clone();
                    entry.tag_name = format!("{}+{}", release.tag_name, build.id());
                    entry.name = if Some(build) == recommended {
                        format!(
                            "{} ({}, recommended for this GPU)",
                            release.tag_name,
                            build.label()
                        )
                    } else {
                        format!("{} ({})", release.tag_name, build.label())
                    };
                    entry.archive_size = Some(asset.size);
                    entry.total_size = Some(asset.size);
                    entry.assets = vec![asset];
                    entry
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The GPU facts that decide which build fits this host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostGpu {
    /// Compute capabilities of the NVIDIA devices the driver reports; `None`
    /// without a working NVIDIA driver.
    pub nvidia_compute_capabilities: Option<Vec<(i32, i32)>>,
    /// An AMD GPU compute device (`/dev/kfd`) is present.
    pub amd: bool,
}

impl HostGpu {
    /// Ask the host once per process; the answer does not change while it runs.
    pub fn probe() -> &'static HostGpu {
        static HOST: std::sync::OnceLock<HostGpu> = std::sync::OnceLock::new();
        HOST.get_or_init(|| HostGpu {
            nvidia_compute_capabilities: nvidia_compute_capabilities(),
            amd: cfg!(target_os = "linux") && Path::new("/dev/kfd").exists(),
        })
    }

    /// The build that fits this host: CUDA 13 when every NVIDIA device can run
    /// it, the legacy CUDA 12 build for older NVIDIA devices, ROCm on AMD, and
    /// Vulkan otherwise. `None` without any GPU facts.
    pub fn recommended_build(&self) -> Option<TrellisBuild> {
        match self.nvidia_compute_capabilities.as_deref() {
            Some(devices) if !devices.is_empty() => Some(
                if devices
                    .iter()
                    .all(|capability| *capability >= CUDA13_MIN_COMPUTE_CAPABILITY)
                {
                    TrellisBuild::Cuda
                } else {
                    TrellisBuild::Cuda12
                },
            ),
            _ if self.amd => Some(TrellisBuild::Rocm),
            _ => Some(TrellisBuild::Vulkan),
        }
    }
}

#[cfg(feature = "onnx-runtime")]
fn nvidia_compute_capabilities() -> Option<Vec<(i32, i32)>> {
    crate::platform::nvidia_driver::probe_compute_capabilities()
}

#[cfg(not(feature = "onnx-runtime"))]
fn nvidia_compute_capabilities() -> Option<Vec<(i32, i32)>> {
    None
}

/// The geometry resolutions `trellis-server` accepts in a request's
/// `resolution` field (its `set_res`): 512 is the light path, 1024 the cascade,
/// 1536 the high-resolution cascade.
pub const RESOLUTIONS: [u32; 3] = [512, 1024, 1536];

/// The server executable inside an installed version.
pub fn entry_relative_path() -> &'static str {
    if cfg!(windows) {
        "trellis-server.exe"
    } else {
        "trellis-server"
    }
}

/// The CUDA major version of the CUDA runtime an installed build bundles,
/// read from its file name (`libcudart.so.13`, `cudart64_13.dll`); `None` for a
/// build without one (Vulkan, ROCm).
pub fn installed_cuda_major(version_dir: &Path) -> Option<u32> {
    let entries = std::fs::read_dir(version_dir).ok()?;
    entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| cuda_runtime_major(&name))
        .max()
}

fn cuda_runtime_major(file_name: &str) -> Option<u32> {
    let digits = |text: &str| -> Option<u32> {
        let end = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        text[..end].parse().ok()
    };
    if let Some(rest) = file_name.strip_prefix("libcudart.so.") {
        return digits(rest);
    }
    let rest = file_name.strip_prefix("cudart64_")?;
    file_name.ends_with(".dll").then(|| digits(rest)).flatten()
}

/// Why the host's NVIDIA driver cannot run an installed CUDA build of
/// `runtime`, if it cannot. `driver_cuda` is the newest CUDA version the
/// driver supports, as CUDA encodes it (`major * 1000 + minor * 10`), or
/// `None` when no NVIDIA driver is installed. A build without a bundled CUDA
/// runtime needs nothing. Shared by every native runtime that bundles one.
pub fn driver_refusal(
    runtime: &str,
    required_major: Option<u32>,
    driver_cuda: Option<i32>,
    download_url: &str,
) -> Option<String> {
    let required = required_major?;
    match driver_cuda {
        None => Some(format!(
            "this {runtime} build needs an NVIDIA driver that supports CUDA {required}, and \
             no NVIDIA driver is installed. The driver is part of the operating system and \
             Pumas does not install it: install it from {download_url}, or install the Vulkan \
             build instead"
        )),
        Some(version) if version / 1000 < i32::try_from(required).unwrap_or(i32::MAX) => {
            Some(format!(
                "the NVIDIA driver supports CUDA {}.{}, but this {runtime} build bundles the \
                 CUDA {required} runtime, which needs a driver that supports CUDA {required}.0 \
                 or newer. The driver is part of the operating system and Pumas does not \
                 install it: update it from {download_url}",
                version / 1000,
                (version % 1000) / 10
            ))
        }
        Some(_) => None,
    }
}

/// The weights `trellis-server --models DIR` loads, by role and the fixed file
/// name trellis.cpp gives each in that directory. All are needed for the
/// TRELLIS.2 family at every resolution: the 512 flows drive the low-resolution
/// pass and the 1024 flows the cascade, and BiRefNet removes backgrounds.
pub const MODEL_FILES: [(&str, &str); 10] = [
    ("image conditioning (DINOv3)", "dinov3.gguf"),
    ("background removal (BiRefNet)", "birefnet.gguf"),
    ("sparse-structure flow", "ss_flow.gguf"),
    ("sparse-structure decoder", "ss_dec.gguf"),
    ("shape flow, 512", "shape_flow_512.gguf"),
    ("shape flow, 1024", "shape_flow_1024.gguf"),
    ("shape decoder", "shape_dec.gguf"),
    ("texture flow, 512", "tex_flow_512.gguf"),
    ("texture flow, 1024", "tex_flow_1024.gguf"),
    ("texture decoder", "tex_dec.gguf"),
];

/// How deep below a model's directory the weights directory may sit (a
/// quantization subdirectory such as `q8/` is one level).
const MODELS_DIR_SEARCH_DEPTH: usize = 2;

/// The roles whose files are missing from `dir`.
pub fn missing_model_files(dir: &Path) -> Vec<&'static str> {
    MODEL_FILES
        .iter()
        .filter(|(_, name)| !dir.join(name).is_file())
        .map(|(role, _)| *role)
        .collect()
}

/// The directory under a model's directory that holds every file of
/// [`MODEL_FILES`], for `--models`. The model's directory is resolved by the
/// caller from its library id at launch, so a moved model is found again.
pub fn find_models_dir(model_dir: &Path) -> Result<PathBuf, String> {
    let mut candidates = vec![model_dir.to_path_buf()];
    let mut frontier = vec![model_dir.to_path_buf()];
    for _ in 0..MODELS_DIR_SEARCH_DEPTH {
        let mut next = Vec::new();
        for dir in &frontier {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path())
                .collect();
            children.sort();
            next.extend(children);
        }
        candidates.extend(next.iter().cloned());
        frontier = next;
    }
    let complete: Vec<_> = candidates
        .iter()
        .filter(|dir| missing_model_files(dir).is_empty())
        .collect();
    match complete.as_slice() {
        [only] => Ok((*only).clone()),
        [] => {
            let best = candidates
                .iter()
                .min_by_key(|dir| missing_model_files(dir).len())
                .map(|dir| missing_model_files(dir))
                .unwrap_or_default();
            Err(format!(
                "the model has no directory with every file trellis.cpp loads; missing: {}",
                best.join(", ")
            ))
        }
        several => Err(format!(
            "the model has {} directories with a complete trellis.cpp weight set (for example \
             several quantizations); serve a model that holds one",
            several.len()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.into(),
            size: 7,
            download_url: format!("https://example.invalid/{name}"),
            content_type: None,
        }
    }

    fn release(tag: &str, names: &[&str]) -> GitHubRelease {
        serde_json::from_value(serde_json::json!({
            "tag_name": tag, "name": tag, "published_at": "2026-09-25T00:00:00Z",
            "html_url": "https://example.invalid",
            "assets": names.iter().map(|n| serde_json::to_value(asset(n)).unwrap()).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    /// The assets of upstream's v0.8.1 release, as GitHub lists them
    /// (2026-12-02), including the desktop app's packages, which are not
    /// server archives.
    const UPSTREAM: [&str; 13] = [
        "trellis-cuda-linux-x64.tar.gz",
        "trellis-cuda-windows-x64.zip",
        "trellis-cuda12-linux-x64.tar.gz",
        "trellis-cuda12-windows-x64.zip",
        "trellis-rocm-linux-x64.tar.gz",
        "trellis-rocm-windows-x64.zip",
        "trellis-studio-linux-amd64.deb",
        "trellis-studio-linux-x86_64-portable.tar.gz",
        "trellis-studio-linux-x86_64.AppImage",
        "trellis-studio-windows-x64-portable.zip",
        "trellis-studio-windows-x64-setup.exe",
        "trellis-vulkan-linux-x64.tar.gz",
        "trellis-vulkan-windows-x64.zip",
    ];

    #[test]
    fn listing_offers_each_platform_build_with_the_fitting_one_first() {
        let listed = installable_releases(
            vec![release("v0.8.1", &UPSTREAM)],
            "linux",
            "x86_64",
            Some(TrellisBuild::Cuda),
        );
        let tags: Vec<_> = listed.iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(
            tags,
            [
                "v0.8.1+cuda",
                "v0.8.1+cuda12",
                "v0.8.1+vulkan",
                "v0.8.1+rocm"
            ]
        );
        assert!(listed[0].name.contains("recommended"));
        assert_eq!(listed[0].assets[0].name, "trellis-cuda-linux-x64.tar.gz");
        let windows = installable_releases(
            vec![release("v0.8.1", &UPSTREAM)],
            "windows",
            "x86_64",
            Some(TrellisBuild::Vulkan),
        );
        assert_eq!(windows[0].tag_name, "v0.8.1+vulkan");
        assert_eq!(windows[0].assets[0].name, "trellis-vulkan-windows-x64.zip");
    }

    #[test]
    fn windows_lists_every_server_zip_and_never_the_desktop_app() {
        let listed = installable_releases(
            vec![release("v0.8.1", &UPSTREAM)],
            "windows",
            "x86_64",
            Some(TrellisBuild::Cuda),
        );
        let entries: Vec<_> = listed
            .iter()
            .map(|entry| (entry.tag_name.as_str(), entry.assets[0].name.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("v0.8.1+cuda", "trellis-cuda-windows-x64.zip"),
                ("v0.8.1+cuda12", "trellis-cuda12-windows-x64.zip"),
                ("v0.8.1+vulkan", "trellis-vulkan-windows-x64.zip"),
                ("v0.8.1+rocm", "trellis-rocm-windows-x64.zip"),
            ]
        );
        assert!(listed[0].name.contains("CUDA 13, recommended"));
        // Each entry carries only its own archive.
        assert!(listed.iter().all(|entry| entry.assets.len() == 1));
    }

    #[test]
    fn macos_and_other_architectures_have_no_build_and_say_why() {
        assert!(
            installable_releases(vec![release("v0.8.1", &UPSTREAM)], "macos", "aarch64", None)
                .is_empty()
        );
        assert!(asset_platform("macos", "aarch64")
            .unwrap_err()
            .contains("no macOS build"));
        assert!(asset_platform("linux", "aarch64")
            .unwrap_err()
            .contains("x64 builds only"));
        assert_eq!(
            TrellisBuild::from_tag("v0.8.1+cuda12"),
            Some(TrellisBuild::Cuda12)
        );
        assert_eq!(TrellisBuild::from_tag("v0.8.1"), None);
    }

    #[test]
    fn the_recommended_build_follows_the_host_gpu() {
        let host = |nvidia: Option<Vec<(i32, i32)>>, amd| HostGpu {
            nvidia_compute_capabilities: nvidia,
            amd,
        };
        assert_eq!(
            host(Some(vec![(12, 0)]), false).recommended_build(),
            Some(TrellisBuild::Cuda)
        );
        assert_eq!(
            host(Some(vec![(7, 5)]), false).recommended_build(),
            Some(TrellisBuild::Cuda)
        );
        // A Volta or Pascal device needs the legacy CUDA 12 build.
        assert_eq!(
            host(Some(vec![(8, 6), (7, 0)]), false).recommended_build(),
            Some(TrellisBuild::Cuda12)
        );
        assert_eq!(
            host(None, true).recommended_build(),
            Some(TrellisBuild::Rocm)
        );
        assert_eq!(
            host(None, false).recommended_build(),
            Some(TrellisBuild::Vulkan)
        );
        assert_eq!(
            host(Some(vec![]), false).recommended_build(),
            Some(TrellisBuild::Vulkan)
        );
    }

    #[test]
    fn the_cuda_major_comes_from_the_bundled_runtime_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(installed_cuda_major(dir.path()), None);
        for name in [
            "libcudart.so.13.1.80",
            "libcudart.so.13",
            "libcudart.so",
            "libggml.so",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert_eq!(installed_cuda_major(dir.path()), Some(13));
        assert_eq!(cuda_runtime_major("cudart64_12.dll"), Some(12));
        assert_eq!(cuda_runtime_major("cudart64_12.lib"), None);
    }

    #[test]
    fn an_old_or_missing_driver_is_refused_with_the_official_download() {
        let url = "https://www.nvidia.com/en-us/drivers/";
        let missing = driver_refusal("trellis.cpp", Some(13), None, url).unwrap();
        assert!(missing.contains("no NVIDIA driver") && missing.contains(url));
        let old = driver_refusal("trellis.cpp", Some(13), Some(12080), url).unwrap();
        assert!(old.contains("supports CUDA 12.8") && old.contains("CUDA 13.0 or newer"));
        // Minor-version compatibility: a CUDA 13.1 runtime runs on a 13.0 driver.
        assert_eq!(
            driver_refusal("trellis.cpp", Some(13), Some(13000), url),
            None
        );
        assert_eq!(driver_refusal("trellis.cpp", None, None, url), None);
    }

    #[test]
    fn the_weights_directory_is_found_below_the_model_and_must_be_complete() {
        let model = tempfile::tempdir().unwrap();
        let q8 = model.path().join("q8");
        std::fs::create_dir(&q8).unwrap();
        for (_, name) in &MODEL_FILES[..9] {
            std::fs::write(q8.join(name), b"x").unwrap();
        }
        let missing = find_models_dir(model.path()).unwrap_err();
        assert!(missing.contains("tex_dec") || missing.contains("texture decoder"));
        std::fs::write(q8.join(MODEL_FILES[9].1), b"x").unwrap();
        assert_eq!(find_models_dir(model.path()).unwrap(), q8);
        let q4 = model.path().join("q4");
        std::fs::create_dir(&q4).unwrap();
        for (_, name) in &MODEL_FILES {
            std::fs::write(q4.join(name), b"x").unwrap();
        }
        assert!(find_models_dir(model.path())
            .unwrap_err()
            .contains("2 directories"));
    }
}
