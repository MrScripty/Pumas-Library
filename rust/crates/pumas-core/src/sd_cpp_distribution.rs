//! stable-diffusion.cpp: the native runtime that serves multi-component image
//! and video models (ADR 0011). This module owns the facts the installer, the
//! launcher and the serving adapter share about it.
//!
//! - **Builds.** Each `leejet/stable-diffusion.cpp` release publishes one zip
//!   per build, named by upstream's CI as
//!   `sd-<branch>-<commit>-bin-<platform>.zip`: Linux CPU, Vulkan and ROCm,
//!   Windows CPU, CUDA 12 (its CUDA runtime is the separate
//!   `cudart-sd-bin-win-cu12-x64.zip`), Vulkan and ROCm, and macOS arm64 with
//!   Metal. Linux has no CUDA zip: upstream publishes its Linux CUDA build only
//!   as the container image [`OCI_IMAGE`], whose `org.opencontainers.image.revision`
//!   label names the commit it was built from. That image is listed as the
//!   `+cuda` build of the release built from the same commit. None is pinned.
//! - **Host libraries.** Upstream builds the Linux zips on a recent Ubuntu, so
//!   they need the C and C++ runtime versions it had. After extraction the
//!   installer follows every library the build loads ([`link_refusal`]): each
//!   must be in the version itself or be a host-owned system library
//!   ([`HOST_RUNTIME_LIBRARIES`], the GPU driver's own library), and the host's
//!   copy must define every symbol version the build needs (`GLIBC_*`,
//!   `GLIBCXX_*`, `CXXABI_*`). Otherwise the install is refused with the names
//!   and versions, instead of the loader failing at launch.
//! - **Host driver.** The GPU driver belongs to the operating system. A CUDA
//!   build carries its CUDA runtime; it runs on a driver that supports that CUDA
//!   major version (the check trellis.cpp uses, [`crate::trellis_cpp_distribution::driver_refusal`]).
//! - **Components.** `sd-server` loads a model from component files, one per
//!   recipe slot (`diffusion_model`, `llm`, `vae`, ...). The slot vocabulary
//!   and each slot's command-line option are [`COMPONENT_SLOTS`], registered
//!   in `model_library::components::RUNTIME_SLOTS`; which file fills which
//!   slot is the model's declaration, not a rule here.

mod recipe_server;
pub use recipe_server::RecipeServer;

use std::path::{Path, PathBuf};

use crate::model_library::components::{ModelComponents, PartKind, SlotSpec};
use crate::models::{GitHubAsset, GitHubRelease};

/// The `runtime` value of a stable-diffusion.cpp component declaration.
pub const COMPONENTS_RUNTIME: &str = "sd-cpp";

const fn slot(
    id: &'static str,
    option: &'static str,
    accepts: &'static [PartKind],
    what: &'static str,
) -> SlotSpec {
    SlotSpec {
        id,
        required: false,
        option: Some(option),
        accepts,
        what,
        shard: 1,
    }
}

/// stable-diffusion.cpp's recipe slots (its server's slot table) with the
/// `sd-server` option that loads each; upstream's server documents the
/// correspondence. Which slots are required depends on the recipe, which the
/// running server checks when the model is served.
pub const COMPONENT_SLOTS: &[SlotSpec] = &[
    slot(
        "model",
        "--model",
        &[PartKind::Checkpoint],
        "an all-in-one checkpoint",
    ),
    slot(
        "diffusion_model",
        "--diffusion-model",
        &[PartKind::Diffusion],
        "a diffusion model",
    ),
    slot(
        "high_noise_diffusion_model",
        "--high-noise-diffusion-model",
        &[PartKind::Diffusion],
        "a high-noise diffusion model",
    ),
    slot(
        "uncond_diffusion_model",
        "--uncond-diffusion-model",
        &[PartKind::Diffusion],
        "an unconditional diffusion model",
    ),
    slot(
        "clip_l",
        "--clip_l",
        &[PartKind::ClipText],
        "a CLIP-L text encoder",
    ),
    slot(
        "clip_g",
        "--clip_g",
        &[PartKind::ClipText],
        "a CLIP-G text encoder",
    ),
    slot(
        "t5xxl",
        "--t5xxl",
        &[PartKind::T5Encoder],
        "a T5 text encoder",
    ),
    slot(
        "llm",
        "--llm",
        &[PartKind::LanguageModel],
        "a language model used as text encoder",
    ),
    slot(
        "llm_vision",
        "--llm_vision",
        &[PartKind::VisionProjector, PartKind::ClipVision],
        "the text encoder's vision part",
    ),
    slot(
        "audio_encoder",
        "--audio-encoder",
        &[PartKind::Speech],
        "an audio encoder",
    ),
    slot(
        "embeddings_connectors",
        "--embeddings-connectors",
        &[PartKind::Connector],
        "a text connector",
    ),
    slot(
        "clip_vision",
        "--clip_vision",
        &[PartKind::ClipVision],
        "a CLIP image encoder",
    ),
    slot("vae", "--vae", &[PartKind::Vae], "a VAE"),
    slot(
        "audio_vae",
        "--audio-vae",
        &[PartKind::AudioVae, PartKind::Vae],
        "an audio VAE",
    ),
    slot("tae", "--tae", &[PartKind::TinyVae], "a preview VAE (TAE)"),
    slot(
        "taesd",
        "--tae",
        &[PartKind::TinyVae],
        "a preview VAE (TAE)",
    ),
    slot(
        "tokenizer",
        "--tokenizer",
        &[PartKind::Tokenizer],
        "a tokenizer",
    ),
    slot(
        "control_net",
        "--control-net",
        &[PartKind::ControlNet],
        "a ControlNet",
    ),
];

/// stable-diffusion.cpp loads no model without a main model slot.
pub fn components_rule(components: &ModelComponents) -> Result<(), String> {
    if components
        .slots
        .iter()
        .any(|slot| matches!(slot.slot.as_str(), "diffusion_model" | "model"))
    {
        Ok(())
    } else {
        Err(
            "a declaration fills the diffusion_model or model slot: stable-diffusion.cpp \
             loads no model without one"
                .to_string(),
        )
    }
}

/// One upstream build of a stable-diffusion.cpp release. Its id is the suffix
/// of an installed tag (`master-1173-95bb623+vulkan`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SdBuild {
    /// Linux CUDA build, published as the container image [`OCI_IMAGE`].
    Cuda,
    /// Windows CUDA 12 build plus its separate CUDA runtime archive.
    Cuda12,
    /// Vulkan build for any GPU with a Vulkan driver.
    Vulkan,
    /// ROCm build for AMD GPUs.
    Rocm,
    /// CPU-only build.
    Cpu,
    /// macOS arm64 build (Metal).
    Metal,
}

impl SdBuild {
    /// Every build, in listing order.
    pub const ALL: [Self; 6] = [
        Self::Cuda,
        Self::Cuda12,
        Self::Vulkan,
        Self::Rocm,
        Self::Metal,
        Self::Cpu,
    ];

    /// The tag-suffix name of this build.
    pub fn id(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Cuda12 => "cuda12",
            Self::Vulkan => "vulkan",
            Self::Rocm => "rocm",
            Self::Cpu => "cpu",
            Self::Metal => "metal",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cuda => "CUDA, from the upstream container image",
            Self::Cuda12 => "CUDA 12",
            Self::Vulkan => "Vulkan",
            Self::Rocm => "ROCm",
            Self::Cpu => "CPU only",
            Self::Metal => "Metal",
        }
    }

    /// The build named by an installed tag's suffix.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let (_, suffix) = tag.rsplit_once('+')?;
        Self::ALL.into_iter().find(|build| build.id() == suffix)
    }
}

/// The platforms upstream publishes for, or why this one has none.
fn platform_supported(os: &str, arch: &str) -> Result<(), String> {
    match (os, arch) {
        ("linux", "x86_64") | ("windows", "x86_64") | ("macos", "aarch64") => Ok(()),
        ("linux" | "windows", other) => Err(format!(
            "stable-diffusion.cpp publishes x64 builds only for {os}; this host is {other}"
        )),
        ("macos", other) => Err(format!(
            "stable-diffusion.cpp publishes macOS builds for Apple silicon (arm64) only; this \
             host is {other}"
        )),
        (other, _) => Err(format!(
            "stable-diffusion.cpp publishes no build for {other}"
        )),
    }
}

/// Why stable-diffusion.cpp cannot serve on this host's platform, if it cannot.
pub fn host_unavailable_reason() -> Option<String> {
    platform_supported(std::env::consts::OS, std::env::consts::ARCH).err()
}

/// The CUDA runtime archive the Windows CUDA 12 build needs beside it.
pub const WINDOWS_CUDA_RUNTIME_ASSET: &str = "cudart-sd-bin-win-cu12-x64.zip";

/// The build and platform an upstream zip is for, from its name, when it is a
/// server build Pumas can install.
pub fn classify_asset(name: &str) -> Option<(SdBuild, &'static str, &'static str)> {
    let rest = name.strip_prefix("sd-")?.strip_suffix(".zip")?;
    let (_, platform) = rest.split_once("-bin-")?;
    if let Some(windows) = platform.strip_prefix("win-") {
        let build = windows.strip_suffix("-x64")?;
        let build = match build {
            "cpu" => SdBuild::Cpu,
            "cuda12" => SdBuild::Cuda12,
            "vulkan" => SdBuild::Vulkan,
            rocm if rocm.starts_with("rocm-") || rocm == "rocm" => SdBuild::Rocm,
            _ => return None,
        };
        return Some((build, "windows", "x86_64"));
    }
    if let Some(linux) = platform.strip_prefix("Linux-") {
        let (_, after_arch) = linux.split_once("-x86_64")?;
        let build = match after_arch {
            "" => SdBuild::Cpu,
            "-vulkan" => SdBuild::Vulkan,
            rocm if rocm.starts_with("-rocm") => SdBuild::Rocm,
            _ => return None,
        };
        return Some((build, "linux", "x86_64"));
    }
    if let Some(macos) = platform.strip_prefix("Darwin-") {
        return macos
            .ends_with("-arm64")
            .then_some((SdBuild::Metal, "macos", "aarch64"));
    }
    None
}

/// The archive of `build` in a release's assets, for a platform.
pub fn select_asset<'a>(
    assets: &'a [GitHubAsset],
    build: SdBuild,
    os: &str,
    arch: &str,
) -> Option<&'a GitHubAsset> {
    let wanted = Some((build, os_word(os)?, arch_word(arch)?));
    assets
        .iter()
        .find(|asset| classify_asset(&asset.name) == wanted)
}

fn os_word(os: &str) -> Option<&'static str> {
    match os {
        "linux" => Some("linux"),
        "windows" => Some("windows"),
        "macos" => Some("macos"),
        _ => None,
    }
}

fn arch_word(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("x86_64"),
        "aarch64" => Some("aarch64"),
        _ => None,
    }
}

/// The upstream container image that carries the Linux CUDA build.
pub const OCI_REGISTRY: &str = "ghcr.io";
/// The hosts the registry's documents and blobs are served from: the
/// registry, and the blob host it redirects layer and config reads to.
pub const OCI_HOSTS: [&str; 2] = [OCI_REGISTRY, "pkg-containers.githubusercontent.com"];
pub const OCI_REPOSITORY: &str = "leejet/stable-diffusion.cpp";
pub const OCI_TAG: &str = "master-cuda";
pub const OCI_IMAGE: &str = "ghcr.io/leejet/stable-diffusion.cpp:master-cuda";
/// The image label that names the commit the image was built from.
pub const OCI_REVISION_LABEL: &str = "org.opencontainers.image.revision";

/// What the image's build step that copies the server says (`COPY
/// /sd.cpp/build/bin /sd.cpp/bin`); its layer is the only one Pumas downloads.
pub const OCI_BIN_STEP: &str = "/sd.cpp/build/bin /sd.cpp/bin";

/// The image environment variables that name the version of each CUDA
/// library the image was built against, with the NVIDIA wheel family that
/// ships that library. NVIDIA's CUDA base images set them.
pub const CUDA_WHEEL_FAMILIES: [(&str, &str); 3] = [
    ("NV_CUDA_CUDART_VERSION", "nvidia-cuda-runtime"),
    ("NV_LIBCUBLAS_VERSION", "nvidia-cublas"),
    ("NCCL_VERSION", "nvidia-nccl"),
];

/// The CUDA libraries the image build needs, from its configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CudaRequirement {
    /// The CUDA major version the image was built with (`CUDA_VERSION`).
    pub cuda_major: u32,
    /// Each wheel project and the version the image was built against, the
    /// minimum Pumas installs. The newest release of the same major version
    /// is installed: CUDA's minor-version compatibility lets a newer runtime
    /// serve the build.
    pub wheels: Vec<(String, String)>,
}

/// A package version without its distribution revision (`12.6.77-1` ->
/// `12.6.77`, `2.23.4-1+cuda12.6` -> `2.23.4`).
fn upstream_version(value: &str) -> &str {
    value.split(['-', '+']).next().unwrap_or(value)
}

/// Read the CUDA libraries the image was built against from its environment
/// (`KEY=value` entries). Refused, naming the variable, when one is absent.
pub fn cuda_requirement(env: &[String]) -> Result<CudaRequirement, String> {
    let value = |key: &str| {
        env.iter()
            .find_map(|entry| entry.strip_prefix(key)?.strip_prefix('='))
            .map(upstream_version)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "the stable-diffusion.cpp CUDA image does not declare {key}, so the CUDA \
                     libraries it was built against are unknown"
                )
            })
    };
    let cuda = value("CUDA_VERSION")?;
    let cuda_major = cuda
        .split('.')
        .next()
        .and_then(|major| major.parse().ok())
        .ok_or_else(|| format!("the image's CUDA_VERSION {cuda} is not a version"))?;
    let wheels = CUDA_WHEEL_FAMILIES
        .iter()
        .map(|(key, family)| Ok((format!("{family}-cu{cuda_major}"), value(key)?.to_owned())))
        .collect::<Result<_, String>>()?;
    Ok(CudaRequirement { cuda_major, wheels })
}

/// Where an installed version keeps its CUDA libraries (the layout ONNX
/// Runtime's CUDA builds use). The server is launched with this directory first
/// on its library path, ahead of the host's; the installer's library check
/// ([`link_refusal`]) refuses a build that would take any library but the
/// host-owned set from the host.
pub const CUDA_LIBRARY_DIR: &str = "cuda/lib";

/// The commit abbreviation an upstream release tag carries
/// (`master-1173-95bb623` -> `95bb623`).
pub fn release_commit(tag: &str) -> Option<&str> {
    let publisher = tag.rsplit_once('+').map_or(tag, |(publisher, _)| publisher);
    let (_, commit) = publisher.rsplit_once('-')?;
    (commit.len() >= 7 && commit.chars().all(|c| c.is_ascii_hexdigit())).then_some(commit)
}

/// Whether an image built from `revision` is the build of `tag`'s release.
pub fn image_matches_release(revision: &str, tag: &str) -> bool {
    release_commit(tag).is_some_and(|commit| {
        // The label comes from the registry: compared without slicing inside
        // a character.
        revision
            .get(..commit.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(commit))
    })
}

/// Where a file of the image's server layer lands in an installed version,
/// if Pumas takes it: the server, its libraries and licenses (`sd.cpp/bin/`),
/// at the version root, where the binaries' `$ORIGIN` run path finds them. The
/// CUDA libraries come from NVIDIA's wheels ([`CUDA_WHEELS`]); the driver
/// (`libcuda`), the C library and OpenMP stay the host's.
pub fn oci_install_path(path_in_layer: &str) -> Option<PathBuf> {
    let path = path_in_layer.trim_start_matches("./");
    let rest = path.strip_prefix("sd.cpp/bin/")?;
    (!rest.is_empty() && !rest.contains('/') && rest != ".." && rest != ".").then(|| rest.into())
}

/// The library path an installed version's server runs with: its own CUDA
/// libraries when it has them, ahead of the host's library path.
pub fn library_path(version_dir: &Path) -> Option<PathBuf> {
    let dir = version_dir.join(CUDA_LIBRARY_DIR);
    dir.is_dir().then_some(dir)
}

/// The CUDA major version of the runtime an installed version carries, if it
/// carries one: beside the server (Windows `+cuda12`) or in its
/// [`CUDA_LIBRARY_DIR`] (Linux `+cuda`, from NVIDIA's wheels).
pub fn installed_cuda_major(version_dir: &Path) -> Option<u32> {
    let installed = crate::trellis_cpp_distribution::installed_cuda_major;
    installed(version_dir).max(installed(&version_dir.join(CUDA_LIBRARY_DIR)))
}

/// The GPU facts that decide which build fits this host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostGpu {
    /// An NVIDIA driver reports at least one device.
    pub nvidia: bool,
    /// An AMD GPU compute device is present.
    pub amd: bool,
}

impl HostGpu {
    /// Ask the host once per process.
    pub fn probe() -> &'static HostGpu {
        static HOST: std::sync::OnceLock<HostGpu> = std::sync::OnceLock::new();
        HOST.get_or_init(|| {
            let trellis = crate::trellis_cpp_distribution::HostGpu::probe();
            HostGpu {
                nvidia: trellis
                    .nvidia_compute_capabilities
                    .as_ref()
                    .is_some_and(|devices| !devices.is_empty()),
                amd: trellis.amd,
            }
        })
    }

    /// The build that fits this host on a platform: CUDA on NVIDIA, ROCm on
    /// AMD, Metal on macOS, and Vulkan otherwise.
    pub fn recommended_build(&self, os: &str) -> Option<SdBuild> {
        match os {
            "macos" => Some(SdBuild::Metal),
            "linux" if self.nvidia => Some(SdBuild::Cuda),
            "windows" if self.nvidia => Some(SdBuild::Cuda12),
            "linux" | "windows" if self.amd => Some(SdBuild::Rocm),
            "linux" | "windows" => Some(SdBuild::Vulkan),
            _ => None,
        }
    }
}

/// The asset Pumas lists for the Linux CUDA build: the image reference, with
/// no size until its manifest is read at install.
fn oci_listing_asset() -> GitHubAsset {
    GitHubAsset {
        name: OCI_IMAGE.to_owned(),
        size: 0,
        download_url: format!("https://{OCI_REGISTRY}/v2/{OCI_REPOSITORY}/manifests/{OCI_TAG}"),
        content_type: Some("application/vnd.oci.image.index.v1+json".to_owned()),
    }
}

/// The installable entries of stable-diffusion.cpp releases for a platform:
/// one per release and build it publishes (`<tag>+<build>`). On Linux the
/// newest release also lists the `+cuda` build from the container image,
/// which upstream rebuilds for its newest commit only; the installer checks
/// that the image still carries that commit. The `recommended` build is
/// listed first.
pub fn installable_releases(
    releases: Vec<GitHubRelease>,
    os: &str,
    arch: &str,
    recommended: Option<SdBuild>,
) -> Vec<GitHubRelease> {
    if platform_supported(os, arch).is_err() {
        return Vec::new();
    }
    let order = |build: SdBuild| {
        (
            Some(build) != recommended,
            SdBuild::ALL.iter().position(|b| *b == build),
        )
    };
    let newest = releases
        .iter()
        .filter(|release| !release.is_prerelease())
        .map(|release| release.tag_name.clone())
        .next();
    releases
        .into_iter()
        .flat_map(|release| {
            let mut builds: Vec<(SdBuild, GitHubAsset)> = SdBuild::ALL
                .into_iter()
                .filter_map(|build| {
                    if build == SdBuild::Cuda {
                        return (os == "linux"
                            && newest.as_deref() == Some(release.tag_name.as_str())
                            && release_commit(&release.tag_name).is_some())
                        .then(|| (build, oci_listing_asset()));
                    }
                    let asset = select_asset(&release.assets, build, os, arch)?;
                    if build == SdBuild::Cuda12
                        && !release
                            .assets
                            .iter()
                            .any(|a| a.name == WINDOWS_CUDA_RUNTIME_ASSET)
                    {
                        return None;
                    }
                    Some((build, asset.clone()))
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
                    let size = (asset.size > 0).then_some(asset.size).map(|size| {
                        if build == SdBuild::Cuda12 {
                            size + release
                                .assets
                                .iter()
                                .find(|a| a.name == WINDOWS_CUDA_RUNTIME_ASSET)
                                .map_or(0, |a| a.size)
                        } else {
                            size
                        }
                    });
                    entry.archive_size = size;
                    entry.total_size = size;
                    entry.assets = vec![asset];
                    entry
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The server executable inside an installed version.
pub fn entry_relative_path() -> &'static str {
    if cfg!(windows) {
        "sd-server.exe"
    } else {
        "sd-server"
    }
}

/// The file in a profile's runtime directory that holds the key its
/// `sd-server` requires (`--api-key-file`).
pub const API_KEY_FILE: &str = "sd-server.key";

/// Write a fresh random key for one launch, readable only by this user.
pub fn write_api_key(path: &Path) -> std::io::Result<String> {
    use rand::RngExt;
    let key = hex::encode(rand::rng().random::<[u8; 32]>());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    std::io::Write::write_all(&mut file, format!("{key}\n").as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}

/// Read the key a profile's server was launched with.
pub fn read_api_key(runtime_dir: &Path) -> std::io::Result<String> {
    let key = std::fs::read_to_string(runtime_dir.join(API_KEY_FILE))?;
    let key = key.trim().to_owned();
    if key.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the stable-diffusion.cpp key file is empty",
        ));
    }
    Ok(key)
}

const GIB: u64 = 1024 * 1024 * 1024;

/// The GPU memory kept free beyond the weights for activations, the VAE decode
/// and the backend's own buffers: an eighth of the weights, at least
/// [`MIN_ACTIVATION_HEADROOM_GIB`] GiB. Video VAE decodes are the largest
/// transient allocation.
pub const MIN_ACTIVATION_HEADROOM_GIB: u64 = 3;
/// GPU memory left for other processes and the driver when Pumas bounds the
/// runtime's budget.
pub const OTHER_PROCESSES_RESERVE_GIB: u64 = 1;

/// How a model's weights are placed, chosen at launch from their size and the
/// GPU memory free at that moment, with the reason recorded in the launch log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPlacement {
    pub args: Vec<String>,
    pub reason: String,
}

/// Choose the weight placement for weights of `weights_bytes` on `gpu`: the
/// device the runtime computes on (its label and free bytes), or why its free
/// memory is unknown. When every component and the activation headroom fit,
/// the weights stay resident. Otherwise the weights live in host memory and
/// each component is copied to the GPU while it runs and released after
/// (`--offload-to-cpu`), so the text encoder is never resident beside the
/// diffusion model, and the runtime's GPU budget is bounded by what is free
/// (`--max-vram`), leaving the memory other processes hold alone. Without a
/// reading (another vendor's GPU, unified memory, a CPU build) Pumas adds
/// nothing and the runtime places the weights itself.
pub fn memory_placement(weights_bytes: u64, gpu: Result<(&str, u64), &str>) -> MemoryPlacement {
    let headroom = (weights_bytes / 8).max(MIN_ACTIVATION_HEADROOM_GIB * GIB);
    let needed = weights_bytes.saturating_add(headroom);
    let gib = |bytes: u64| bytes as f64 / GIB as f64;
    match gpu {
        Ok((label, free)) if needed <= free => MemoryPlacement {
            args: Vec::new(),
            reason: format!(
                "the weights ({:.1} GiB) and activation headroom fit in the {:.1} GiB free on \
                 {label}; they stay resident",
                gib(weights_bytes),
                gib(free)
            ),
        },
        Ok((label, free)) => {
            let mut args = vec!["--offload-to-cpu".to_string()];
            args.extend(vram_budget_args(free));
            MemoryPlacement {
                args,
                reason: format!(
                    "the weights ({:.1} GiB) and activation headroom exceed the {:.1} GiB free \
                     on {label}; components are kept in host memory and loaded one at a time",
                    gib(weights_bytes),
                    gib(free)
                ),
            }
        }
        Err(reason) => MemoryPlacement {
            args: Vec::new(),
            reason: format!(
                "the free memory of the runtime's GPU is unknown ({reason}); \
                 stable-diffusion.cpp places the weights itself"
            ),
        },
    }
}

/// The `--max-vram` budget for weights offloaded to host memory: what is
/// free on the GPU less [`OTHER_PROCESSES_RESERVE_GIB`], so the runtime leaves
/// the memory other processes hold alone. Nothing below 1 GiB, where the
/// runtime's own live-free-memory reading is the better bound.
pub fn vram_budget_args(free_bytes: u64) -> Vec<String> {
    let budget = free_bytes.saturating_sub(OTHER_PROCESSES_RESERVE_GIB * GIB);
    if budget >= GIB {
        vec![
            "--max-vram".to_string(),
            format!("{:.1}", budget as f64 / GIB as f64),
        ]
    } else {
        Vec::new()
    }
}

/// The arguments a CPU preset adds: every component computes on the CPU with
/// its parameters in host memory, so the GPU is not used.
pub fn cpu_only_args() -> Vec<String> {
    ["--backend", "cpu", "--params-backend", "cpu"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// The host libraries a Linux build may load from the host: the C runtime,
/// the loader, the C++ runtime and OpenMP. Everything else a build loads
/// ships in the version, except its GPU driver's library
/// ([`host_driver_libraries`]).
pub const HOST_RUNTIME_LIBRARIES: [&str; 10] = [
    "libc.so.6",
    "libm.so.6",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "ld-linux-x86-64.so.2",
    "ld-linux-aarch64.so.1",
    "libgomp.so.1",
    "libstdc++.so.6",
    "libgcc_s.so.1",
];

/// The GPU driver libraries a build loads from the host; the driver belongs
/// to the operating system.
pub fn host_driver_libraries(build: SdBuild) -> &'static [&'static str] {
    match build {
        SdBuild::Cuda | SdBuild::Cuda12 => &["libcuda.so.1"],
        SdBuild::Vulkan => &["libvulkan.so.1"],
        _ => &[],
    }
}

/// Whether Pumas supplies the build's GPU runtime libraries itself, so that
/// nothing beyond the host-owned set may come from the host. Upstream's ROCm
/// archives expect the host's ROCm installation; its libraries are allowed
/// when the host has them.
fn confined(build: SdBuild) -> bool {
    !matches!(build, SdBuild::Rocm)
}

/// What to do about a build this host's libraries cannot load.
fn library_advice(build: SdBuild, host_nvidia: bool) -> &'static str {
    if build != SdBuild::Cuda && host_nvidia {
        "install the +cuda build (upstream's container image, built on an older base) or run \
         on a newer distribution"
    } else {
        "update the host's C and C++ runtime libraries or run on a newer distribution"
    }
}

/// Why this host cannot load the build extracted at `version_dir`, if it
/// cannot. Every library the build's files load (following `DT_NEEDED`
/// through the version and its [`CUDA_LIBRARY_DIR`]) must be in the version,
/// be a host-owned library the host has, or be its GPU driver's library; and
/// the host's copies must define every symbol version the build needs.
/// `host_library` finds a host library by name as the loader would.
pub fn link_refusal(
    version_dir: &Path,
    build: SdBuild,
    host_nvidia: bool,
    host_library: impl Fn(&str) -> Option<PathBuf>,
) -> std::io::Result<Option<String>> {
    let mut dirs = vec![version_dir.to_path_buf()];
    if let Some(cuda) = library_path(version_dir) {
        dirs.push(cuda);
    }
    let closure = crate::native_elf::load_closure(&dirs)?;
    let label = build.label();
    // At most three names: a C++ runtime is needed by nearly every file.
    let users = |names: &std::collections::BTreeSet<String>| {
        let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
        match names.len().saturating_sub(shown.len()) {
            0 => shown.join(", "),
            more => format!("{} and {more} more", shown.join(", ")),
        }
    };
    let drivers = host_driver_libraries(build);
    let mut foreign = Vec::new();
    let mut absent = Vec::new();
    for (library, needed_by) in &closure.external {
        let host_owned = HOST_RUNTIME_LIBRARIES.contains(&library.as_str());
        if drivers.contains(&library.as_str()) {
            // The driver check at launch names a missing or old driver.
            continue;
        }
        if !host_owned && confined(build) {
            foreign.push(format!("{library} (needed by {})", users(needed_by)));
        } else if host_library(library).is_none() {
            absent.push(format!("{library} (needed by {})", users(needed_by)));
        }
    }
    if !foreign.is_empty() {
        return Ok(Some(format!(
            "this stable-diffusion.cpp build ({label}) would load {} from the host; Pumas runs a \
             build only with its own libraries and the host's C/C++ runtime and GPU driver, so \
             this release's layout is not supported yet",
            foreign.join("; ")
        )));
    }
    if !absent.is_empty() {
        return Ok(Some(format!(
            "this stable-diffusion.cpp build ({label}) needs {}, which this host does not have; \
             install the distribution's package for it",
            absent.join("; ")
        )));
    }
    let missing =
        crate::native_elf::missing_host_versions(&closure.objects, &closure.bundled, |library| {
            crate::native_elf::version_defs(&host_library(library)?)
        });
    if missing.is_empty() {
        return Ok(None);
    }
    let detail: Vec<String> = missing
        .iter()
        .map(|missing| match &missing.host_newest {
            Some(newest) => format!(
                "{} {} (this host's newest is {newest})",
                missing.library, missing.needed
            ),
            None => format!(
                "{} {} (this host's copy defines no {} version)",
                missing.library, missing.needed, missing.needed.family
            ),
        })
        .collect();
    Ok(Some(format!(
        "this stable-diffusion.cpp build ({label}) needs {}; {}",
        detail.join(", "),
        library_advice(build, host_nvidia)
    )))
}

#[cfg(test)]
#[path = "sd_cpp_distribution_tests.rs"]
mod tests;
