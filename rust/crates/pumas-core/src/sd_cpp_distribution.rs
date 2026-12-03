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
//! - **Host C library.** Upstream builds the Linux zips on a recent Ubuntu, so
//!   they need the GNU C library versions it had. The installer reads the
//!   versions the extracted binaries require ([`required_glibc`]) and refuses a
//!   host whose C library is older, with both versions in the reason.
//! - **Host driver.** The GPU driver belongs to the operating system. A CUDA
//!   build carries its CUDA runtime; it runs on a driver that supports that CUDA
//!   major version (the check trellis.cpp uses, [`crate::trellis_cpp_distribution::driver_refusal`]).
//! - **Components.** `sd-server` loads a model from component files, one per
//!   recipe slot (`diffusion_model`, `llm`, `vae`, ...). [`slot_flag`] maps a
//!   slot to the command-line option that loads it; which file fills which
//!   slot is the model's declaration (`model_library::components`), not a rule
//!   here.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::models::{GitHubAsset, GitHubRelease};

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
pub const OCI_REPOSITORY: &str = "leejet/stable-diffusion.cpp";
pub const OCI_TAG: &str = "master-cuda";
pub const OCI_IMAGE: &str = "ghcr.io/leejet/stable-diffusion.cpp:master-cuda";
/// The image label that names the commit the image was built from.
pub const OCI_REVISION_LABEL: &str = "org.opencontainers.image.revision";

/// What the image's build step that copies the server says (`COPY
/// /sd.cpp/build/bin /sd.cpp/bin`); its layer is the only one Pumas downloads.
pub const OCI_BIN_STEP: &str = "/sd.cpp/build/bin /sd.cpp/bin";

/// The NVIDIA CUDA library wheels the Linux CUDA build installs, with the
/// versions the image was built against (CUDA 12.6.3, NCCL 2.23.4) as the
/// minimum. The newest CUDA 12 release of each is installed: CUDA's
/// minor-version compatibility lets a newer 12.x runtime serve the build.
/// `libggml-cuda.so` links cudart, cuBLAS, cuBLASLt and NCCL.
pub const CUDA_WHEELS: [(&str, &str); 3] = [
    ("nvidia-cuda-runtime-cu12", "12.6.77"),
    ("nvidia-cublas-cu12", "12.6.4.1"),
    ("nvidia-nccl-cu12", "2.23.4"),
];

/// The libraries the CUDA build must find in its own library directory.
pub const CUDA_LIBRARIES: [&str; 4] = [
    "libcudart.so.12",
    "libcublas.so.12",
    "libcublasLt.so.12",
    "libnccl.so.2",
];

/// Where an installed version keeps its CUDA libraries (the layout ONNX
/// Runtime's CUDA builds use). The server is launched with only this directory
/// on its library path, so the host's CUDA libraries are never loaded.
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
        revision.len() >= commit.len() && revision[..commit.len()].eq_ignore_ascii_case(commit)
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
    (!rest.is_empty() && !rest.contains('/') && rest != "..").then(|| rest.into())
}

/// The library path an installed version's server runs with: its own CUDA
/// libraries when it has them, so the host's CUDA libraries never load.
pub fn library_path(version_dir: &Path) -> Option<PathBuf> {
    let dir = version_dir.join(CUDA_LIBRARY_DIR);
    dir.is_dir().then_some(dir)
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

/// The command-line option that loads a recipe slot's file. These are
/// `sd-server`'s component options; the recipe slot ids are upstream's names
/// for the same components (its server documents the correspondence).
pub fn slot_flag(slot: &str) -> Option<&'static str> {
    Some(match slot {
        "model" => "--model",
        "diffusion_model" => "--diffusion-model",
        "high_noise_diffusion_model" => "--high-noise-diffusion-model",
        "uncond_diffusion_model" => "--uncond-diffusion-model",
        "clip_l" => "--clip_l",
        "clip_g" => "--clip_g",
        "t5xxl" => "--t5xxl",
        "llm" => "--llm",
        "llm_vision" => "--llm_vision",
        "audio_encoder" => "--audio-encoder",
        "embeddings_connectors" => "--embeddings-connectors",
        "clip_vision" => "--clip_vision",
        "vae" => "--vae",
        "audio_vae" => "--audio-vae",
        "tae" | "taesd" => "--tae",
        "tokenizer" => "--tokenizer",
        "control_net" => "--control-net",
        _ => return None,
    })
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

/// Choose the weight placement for weights of `weights_bytes` on a GPU with
/// `free_vram_bytes` free. When every component and the activation headroom
/// fit, the weights stay resident. Otherwise the weights live in host memory
/// and each component is copied to the GPU while it runs and released after
/// (`--offload-to-cpu`), so the text encoder is never resident beside the
/// diffusion model, and the runtime's GPU budget is bounded by what is free
/// (`--max-vram`), leaving the memory other processes hold alone.
pub fn memory_placement(weights_bytes: u64, free_vram_bytes: Option<u64>) -> MemoryPlacement {
    let headroom = (weights_bytes / 8).max(MIN_ACTIVATION_HEADROOM_GIB * GIB);
    let needed = weights_bytes.saturating_add(headroom);
    match free_vram_bytes {
        Some(free) if needed <= free => MemoryPlacement {
            args: Vec::new(),
            reason: format!(
                "the weights ({:.1} GiB) and activation headroom fit in the {:.1} GiB of free GPU \
                 memory; they stay resident",
                weights_bytes as f64 / GIB as f64,
                free as f64 / GIB as f64
            ),
        },
        Some(free) => {
            let budget = free.saturating_sub(OTHER_PROCESSES_RESERVE_GIB * GIB);
            let mut args = vec!["--offload-to-cpu".to_string()];
            if budget >= GIB {
                args.extend([
                    "--max-vram".to_string(),
                    format!("{:.1}", budget as f64 / GIB as f64),
                ]);
            }
            MemoryPlacement {
                args,
                reason: format!(
                    "the weights ({:.1} GiB) and activation headroom exceed the {:.1} GiB of free \
                     GPU memory; components are kept in host memory and loaded one at a time",
                    weights_bytes as f64 / GIB as f64,
                    free as f64 / GIB as f64
                ),
            }
        }
        None => MemoryPlacement {
            args: vec!["--offload-to-cpu".to_string()],
            reason: "free GPU memory is unknown; components are kept in host memory and loaded \
                     one at a time"
                .to_string(),
        },
    }
}

/// A GNU C library version, `major.minor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GlibcVersion(pub u32, pub u32);

impl std::fmt::Display for GlibcVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.0, self.1)
    }
}

fn parse_glibc(name: &str) -> Option<GlibcVersion> {
    let rest = name.strip_prefix("GLIBC_")?;
    let mut parts = rest.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    Some(GlibcVersion(major, minor))
}

/// The bound on one ELF section Pumas reads; a runtime's version tables are a
/// few KiB, so a larger declared section is malformed.
const MAX_ELF_SECTION_BYTES: u64 = 16 * 1024 * 1024;
/// The bound on the section headers Pumas reads.
const MAX_ELF_SECTIONS: u64 = 4096;

/// The `GLIBC_*` version names an ELF64 little-endian file requires or defines,
/// read from its symbol-version sections (`SHT_GNU_verneed` and
/// `SHT_GNU_verdef`). `None` when the file is not such an ELF file. Every size
/// and offset in the file is checked before it is used.
pub fn elf_glibc_versions(file: &mut (impl Read + Seek)) -> Option<Vec<GlibcVersion>> {
    const SHT_GNU_VERDEF: u32 = 0x6fff_fffd;
    const SHT_GNU_VERNEED: u32 = 0x6fff_fffe;
    let mut header = [0u8; 64];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"\x7fELF" || header[4] != 2 || header[5] != 1 {
        return None;
    }
    let u16_at = |b: &[u8], o: usize| -> Option<u16> {
        Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
    };
    let u32_at = |b: &[u8], o: usize| -> Option<u32> {
        Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
    };
    let u64_at = |b: &[u8], o: usize| -> Option<u64> {
        Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
    };
    let shoff = u64_at(&header, 0x28)?;
    let shentsize = u64::from(u16_at(&header, 0x3a)?);
    let shnum = u64::from(u16_at(&header, 0x3c)?);
    if shentsize < 64 || shnum > MAX_ELF_SECTIONS {
        return None;
    }
    let table_len = usize::try_from(shentsize.checked_mul(shnum)?).ok()?;
    let mut table = vec![0u8; table_len];
    file.seek(SeekFrom::Start(shoff)).ok()?;
    file.read_exact(&mut table).ok()?;
    let entry = usize::try_from(shentsize).ok()?;
    let section = |index: usize| -> Option<(u32, u64, u64, u32, u32)> {
        let base = index.checked_mul(entry)?;
        Some((
            u32_at(&table, base + 4)?,
            u64_at(&table, base + 0x18)?,
            u64_at(&table, base + 0x20)?,
            u32_at(&table, base + 0x28)?,
            u32_at(&table, base + 0x2c)?,
        ))
    };
    let mut read_section = |offset: u64, size: u64| -> Option<Vec<u8>> {
        if size > MAX_ELF_SECTION_BYTES {
            return None;
        }
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    let name_at = |strings: &[u8], offset: u32| -> Option<String> {
        let start = usize::try_from(offset).ok()?;
        let tail = strings.get(start..)?;
        let end = tail.iter().position(|b| *b == 0)?;
        String::from_utf8(tail[..end].to_vec()).ok()
    };
    let mut versions = Vec::new();
    let count = usize::try_from(shnum).ok()?;
    for index in 0..count {
        let (kind, offset, size, link, info) = section(index)?;
        if kind != SHT_GNU_VERNEED && kind != SHT_GNU_VERDEF {
            continue;
        }
        let (_, str_offset, str_size, _, _) = section(usize::try_from(link).ok()?)?;
        let strings = read_section(str_offset, str_size)?;
        let data = read_section(offset, size)?;
        let mut cursor = 0usize;
        for _ in 0..info {
            if kind == SHT_GNU_VERNEED {
                let aux_count = u16_at(&data, cursor + 2)?;
                let mut aux =
                    cursor.checked_add(usize::try_from(u32_at(&data, cursor + 8)?).ok()?)?;
                for _ in 0..aux_count {
                    if let Some(version) = name_at(&strings, u32_at(&data, aux + 8)?)
                        .as_deref()
                        .and_then(parse_glibc)
                    {
                        versions.push(version);
                    }
                    let next = u32_at(&data, aux + 12)?;
                    if next == 0 {
                        break;
                    }
                    aux = aux.checked_add(usize::try_from(next).ok()?)?;
                }
                let next = u32_at(&data, cursor + 12)?;
                if next == 0 {
                    break;
                }
                cursor = cursor.checked_add(usize::try_from(next).ok()?)?;
            } else {
                let aux_offset = usize::try_from(u32_at(&data, cursor + 12)?).ok()?;
                let aux = cursor.checked_add(aux_offset)?;
                if let Some(version) = name_at(&strings, u32_at(&data, aux)?)
                    .as_deref()
                    .and_then(parse_glibc)
                {
                    versions.push(version);
                }
                let next = u32_at(&data, cursor + 16)?;
                if next == 0 {
                    break;
                }
                cursor = cursor.checked_add(usize::try_from(next).ok()?)?;
            }
        }
    }
    Some(versions)
}

/// The newest GNU C library version any ELF file directly in `dir` requires.
pub fn required_glibc(dir: &Path) -> std::io::Result<Option<GlibcVersion>> {
    let mut newest = None;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let mut file = std::fs::File::open(entry.path())?;
        if let Some(versions) = elf_glibc_versions(&mut file) {
            newest = newest.max(versions.into_iter().max());
        }
    }
    Ok(newest)
}

/// The GNU C library version this process runs on: the newest version its
/// loaded `libc.so.6` defines. `None` off Linux or on another C library.
pub fn host_glibc() -> Option<GlibcVersion> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let libc = maps
        .lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| {
            Path::new(path)
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("libc.so"))
        })?;
    let mut file = std::fs::File::open(libc).ok()?;
    elf_glibc_versions(&mut file)?.into_iter().max()
}

/// Why the host's C library cannot run binaries that require `required`, if
/// it cannot.
pub fn glibc_refusal(
    required: Option<GlibcVersion>,
    host: Option<GlibcVersion>,
    build: &str,
) -> Option<String> {
    let required = required?;
    match host {
        Some(host) if host >= required => None,
        Some(host) => Some(format!(
            "this stable-diffusion.cpp {build} build needs GNU C library {required} or newer, \
             and this host has {host}. Upstream builds its Linux archives on a recent Ubuntu; \
             install the CUDA build (upstream's container image, built on an older base) or run \
             on a newer distribution"
        )),
        None => Some(format!(
            "this stable-diffusion.cpp {build} build needs GNU C library {required}, and the \
             host's C library version could not be read"
        )),
    }
}

#[cfg(test)]
#[path = "sd_cpp_distribution_tests.rs"]
mod tests;
