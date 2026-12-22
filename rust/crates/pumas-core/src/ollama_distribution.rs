//! Facts about upstream Ollama release archives that the release listing, the
//! installer and the launcher share.
//!
//! - **Archives.** Each `ollama/ollama` release publishes one standard server
//!   archive per platform (`ollama-linux-amd64.tar.zst`,
//!   `ollama-windows-amd64.zip`, `ollama-windows-arm64.zip`,
//!   `ollama-darwin.tgz`). The standard archive carries the CPU runner and the
//!   GPU runners upstream builds by default: CUDA and Vulkan on Linux and
//!   Windows x64, Metal on macOS.
//! - **Add-ons.** Upstream publishes optional archives that are extracted into
//!   the same directory as the standard one ([Windows] and [Linux] install
//!   guides): `-rocm` adds the ROCm runner for AMD GPUs. Pumas lists the
//!   standard archive under the release's own tag (`v0.40.25`) and the
//!   standard archive with an add-on as one install set under a build tag
//!   (`v0.40.25+rocm`), as ADR 0015 section 5 maps them. The `-mlx` add-on
//!   (the MLX engine for safetensors models, on NVIDIA CUDA 13 with cuDNN 9)
//!   is not listed: Pumas registers GGUF models with Ollama, which the MLX
//!   engine does not serve. The `-jetpack6` add-on waits for a Linux aarch64
//!   Pumas (ADR 0015 phase 2).
//! - **Launch binary.** Pumas launches `ollama serve` from the version
//!   directory's root (`ollama`, or `ollama.exe` on Windows); upstream finds
//!   its runners in `lib/ollama` beside it.
//!
//! [Windows]: https://github.com/ollama/ollama/blob/main/docs/windows.mdx
//! [Linux]: https://github.com/ollama/ollama/blob/main/docs/linux.mdx

use std::path::{Path, PathBuf};

use crate::models::{GitHubAsset, GitHubRelease};

/// Archive formats the installer extracts, most current first.
const ARCHIVE_EXTENSIONS: [&str; 4] = ["tar.zst", "tgz", "tar.gz", "zip"];

/// Why a release offers no Ollama archive for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveRefusal {
    /// Pumas runs no runtime on this host at all.
    Host(&'static str),
    /// The release publishes no archive matching the rule for this host.
    NoArchive(String),
}

impl ArchiveRefusal {
    pub fn reason(&self) -> &str {
        match self {
            Self::Host(reason) => reason,
            Self::NoArchive(reason) => reason,
        }
    }
}

/// Upstream's archive names for the standard Ollama build on `os`/`arch`
/// (`std::env::consts` spelling), preferred first. Exact names leave out the
/// ROCm, MLX and JetPack builds (`ollama-linux-amd64-rocm.tar.zst`).
///
/// Upstream spells macOS `darwin`. It has published an arch-specific
/// `ollama-darwin-arm64` and, since v0.5.8, one universal
/// `ollama-darwin.tgz`; the arch-specific name is preferred when both exist.
/// The `Ollama-darwin.zip` app bundle and `Ollama.dmg` are not the server
/// archive and never match. macOS means Apple Silicon only (ADR 0014): an
/// Intel Mac is offered no build and is refused with the reason.
pub fn archive_names(os: &str, arch: &str) -> Result<Vec<String>, &'static str> {
    if let Some(reason) = crate::platform::runtime_host_refusal_for(os, arch) {
        return Err(reason);
    }
    let arch = upstream_arch(arch);
    let stems = match os {
        "macos" => vec![format!("ollama-darwin-{arch}"), "ollama-darwin".to_owned()],
        other => vec![format!("ollama-{other}-{arch}")],
    };
    Ok(with_archive_extensions(&stems))
}

/// Upstream's spelling of a `std::env::consts::ARCH` value.
fn upstream_arch(arch: &str) -> &str {
    match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn with_archive_extensions(stems: &[String]) -> Vec<String> {
    stems
        .iter()
        .flat_map(|stem| {
            ARCHIVE_EXTENSIONS
                .iter()
                .map(move |extension| format!("{stem}.{extension}"))
        })
        .collect()
}

/// One installable Ollama build: the standard archive alone, or with one of
/// upstream's add-on archives extracted over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OllamaBuild {
    /// The standard archive, listed under the release's own tag.
    Standard,
    /// The standard archive plus the `-rocm` add-on, for AMD GPUs.
    Rocm,
}

impl OllamaBuild {
    /// Every build, in listing order when no observation ranks them.
    pub const ALL: [Self; 2] = [Self::Standard, Self::Rocm];

    /// The add-on's name in upstream's archive names and in Pumas's build tag
    /// (`v0.40.25+rocm`); `None` for the standard archive.
    pub fn addon(self) -> Option<&'static str> {
        match self {
            Self::Standard => None,
            Self::Rocm => Some("rocm"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Rocm => "ROCm",
        }
    }

    /// The build an installed or listed tag names: no build part is the
    /// standard archive; any other build part is refused with the reason.
    pub fn of_tag(tag: &str) -> Result<Self, String> {
        let Some((_, suffix)) = tag.rsplit_once('+') else {
            return Ok(Self::Standard);
        };
        Self::ALL
            .into_iter()
            .find(|build| build.addon() == Some(suffix))
            .ok_or_else(|| {
                format!(
                    "Ollama {tag} names the build {suffix:?}, which Pumas does not install; the \
                     builds are the standard archive (no build part) and +rocm"
                )
            })
    }
}

/// Upstream's archive names for `addon` on `os`/`arch`, preferred first;
/// empty where upstream publishes no add-ons (macOS).
pub fn addon_archive_names(os: &str, arch: &str, addon: &str) -> Vec<String> {
    if os == "macos" || crate::platform::runtime_host_refusal_for(os, arch).is_some() {
        return Vec::new();
    }
    with_archive_extensions(&[format!("ollama-{os}-{}-{addon}", upstream_arch(arch))])
}

/// The release assets `build` installs on `os`/`arch`: the standard archive
/// first, then its add-on, or the reason the release has none.
pub fn select_build_archives<'a>(
    assets: &'a [GitHubAsset],
    os: &str,
    arch: &str,
    build: OllamaBuild,
) -> Result<Vec<&'a GitHubAsset>, ArchiveRefusal> {
    let standard = select_archive(assets, os, arch)?;
    let Some(addon) = build.addon() else {
        return Ok(vec![standard]);
    };
    let names = addon_archive_names(os, arch, addon);
    let found = names
        .iter()
        .find_map(|name| assets.iter().find(|asset| &asset.name == name))
        .ok_or_else(|| {
            ArchiveRefusal::NoArchive(format!(
                "This Ollama release publishes no {} add-on archive for {os}-{arch}: looked \
                 for {names:?}",
                build.label()
            ))
        })?;
    Ok(vec![standard, found])
}

/// The installable entries of Ollama `releases` for `os`/`arch`: each release
/// under its own tag with its standard archive, and, when it publishes the
/// add-on for this platform, under `<tag>+rocm` with both archives as one
/// set. A release with no standard archive here is listed once, with the
/// reason. Where the host probe recommends ROCm (`rocm_recommended`: an AMD
/// GPU compute device and no NVIDIA GPU) the ROCm set is listed first, so it
/// is the recommended build; elsewhere the standard archive is.
pub fn installable_releases(
    releases: Vec<GitHubRelease>,
    os: &str,
    arch: &str,
    rocm_recommended: bool,
) -> Vec<GitHubRelease> {
    let order = |build: OllamaBuild| match build {
        OllamaBuild::Rocm if rocm_recommended => 0,
        OllamaBuild::Standard => 1,
        OllamaBuild::Rocm => 2,
    };
    let mut builds = OllamaBuild::ALL;
    builds.sort_by_key(|build| order(*build));
    releases
        .into_iter()
        .flat_map(|release| {
            let mut entries: Vec<GitHubRelease> = builds
                .iter()
                .filter_map(|build| {
                    let assets = select_build_archives(&release.assets, os, arch, *build).ok()?;
                    let total: u64 = assets.iter().map(|asset| asset.size).sum();
                    let mut entry = release.clone();
                    if let Some(addon) = build.addon() {
                        entry.tag_name = format!("{}+{addon}", release.tag_name);
                        entry.name = format!("{} ({})", release.tag_name, build.label());
                        entry.asset_release_tag = Some(release.tag_name.clone());
                        entry.assets = assets.into_iter().cloned().collect();
                    }
                    entry.archive_size = Some(total);
                    entry.total_size = Some(total);
                    Some(entry)
                })
                .collect();
            if entries.is_empty() {
                let mut unavailable = release;
                if unavailable.unavailable_reason.is_none() {
                    unavailable.unavailable_reason = select_archive(&unavailable.assets, os, arch)
                        .err()
                        .map(|refusal| refusal.reason().to_owned());
                }
                entries.push(unavailable);
            }
            entries
        })
        .collect()
}

/// The file name of the `ollama serve` executable on this host.
pub const LAUNCH_BINARY_NAME: &str = if cfg!(windows) {
    "ollama.exe"
} else {
    "ollama"
};

/// The `ollama serve` executable of an installed version: at the version
/// directory's root, where the installer places it, or in `bin/` for a
/// version installed before the installer moved it there.
pub fn launch_binary(version_dir: &Path) -> PathBuf {
    let name = LAUNCH_BINARY_NAME;
    let root = version_dir.join(name);
    let nested = version_dir.join("bin").join(name);
    if !root.exists() && nested.exists() {
        nested
    } else {
        root
    }
}

/// The release asset that is the standard Ollama archive for `os`/`arch`,
/// by the preference order of [`archive_names`], or the reason there is none.
pub fn select_archive<'a>(
    assets: &'a [GitHubAsset],
    os: &str,
    arch: &str,
) -> Result<&'a GitHubAsset, ArchiveRefusal> {
    let names = archive_names(os, arch).map_err(ArchiveRefusal::Host)?;
    names
        .iter()
        .find_map(|name| assets.iter().find(|asset| &asset.name == name))
        .ok_or_else(|| {
            ArchiveRefusal::NoArchive(format!(
                "This Ollama release publishes no server archive for {os}-{arch}: \
                 looked for {names:?}, found {:?}",
                assets.iter().map(|asset| &asset.name).collect::<Vec<_>>()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GitHubRelease;

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            size: 1,
            download_url: format!("https://example.invalid/{name}"),
            content_type: None,
        }
    }

    /// Release metadata recorded from `GET repos/ollama/ollama/releases/tags/<tag>`
    /// (asset fields trimmed to the ones Pumas reads).
    fn recorded(tag: &str) -> GitHubRelease {
        let json = match tag {
            // Current naming: universal `ollama-darwin.tgz` plus the app bundles.
            "v0.40.23" => include_str!("../tests/fixtures/ollama_releases/v0.40.23.json"),
            // Current release when Windows was qualified: the standard,
            // ROCm, MLX and arm64 Windows zips.
            "v0.40.25" => include_str!("../tests/fixtures/ollama_releases/v0.40.25.json"),
            // First release with the `.tgz` archive.
            "v0.5.8" => include_str!("../tests/fixtures/ollama_releases/v0.5.8.json"),
            // Previous naming: a bare `ollama-darwin` binary, not an archive.
            "v0.5.7" => include_str!("../tests/fixtures/ollama_releases/v0.5.7.json"),
            other => panic!("no recorded release {other}"),
        };
        serde_json::from_str(json).expect("recorded release parses")
    }

    fn selected<'a>(release: &'a GitHubRelease, os: &str, arch: &str) -> Option<&'a str> {
        select_archive(&release.assets, os, arch)
            .ok()
            .map(|asset| asset.name.as_str())
    }

    #[test]
    fn current_release_selects_the_darwin_archive_on_apple_silicon() {
        for tag in ["v0.40.23", "v0.5.8"] {
            let release = recorded(tag);
            assert_eq!(
                selected(&release, "macos", "aarch64"),
                Some("ollama-darwin.tgz"),
                "{tag}"
            );
        }
    }

    #[test]
    fn current_release_keeps_other_platform_selection() {
        let release = recorded("v0.40.23");
        assert_eq!(
            selected(&release, "linux", "x86_64"),
            Some("ollama-linux-amd64.tar.zst")
        );
        assert_eq!(
            selected(&release, "linux", "aarch64"),
            Some("ollama-linux-arm64.tar.zst")
        );
        assert_eq!(
            selected(&release, "windows", "x86_64"),
            Some("ollama-windows-amd64.zip")
        );
        assert_eq!(
            selected(&release, "windows", "aarch64"),
            Some("ollama-windows-arm64.zip")
        );
    }

    #[test]
    fn previous_bare_binary_naming_is_refused_with_a_reason() {
        let release = recorded("v0.5.7");
        let refusal = select_archive(&release.assets, "macos", "aarch64").unwrap_err();
        let ArchiveRefusal::NoArchive(reason) = &refusal else {
            panic!("expected NoArchive, got {refusal:?}");
        };
        assert!(reason.contains("macos-aarch64"), "{reason}");
        assert!(reason.contains("\"ollama-darwin\""), "{reason}");
        assert!(reason.contains("ollama-darwin.tgz"), "{reason}");
    }

    #[test]
    fn arch_specific_darwin_archive_is_preferred_over_universal() {
        let assets = [
            asset("Ollama-darwin.zip"),
            asset("ollama-darwin.tgz"),
            asset("ollama-darwin-arm64.tar.zst"),
        ];
        assert_eq!(
            select_archive(&assets, "macos", "aarch64").map(|asset| asset.name.as_str()),
            Ok("ollama-darwin-arm64.tar.zst")
        );
    }

    #[test]
    fn app_bundles_are_never_the_server_archive() {
        let assets = [asset("Ollama-darwin.zip"), asset("Ollama.dmg")];
        assert!(matches!(
            select_archive(&assets, "macos", "aarch64"),
            Err(ArchiveRefusal::NoArchive(_))
        ));
    }

    #[test]
    fn intel_mac_is_refused_for_the_host() {
        let release = recorded("v0.40.23");
        assert_eq!(
            select_archive(&release.assets, "macos", "x86_64").unwrap_err(),
            ArchiveRefusal::Host(crate::platform::INTEL_MAC_RUNTIME_REFUSAL)
        );
    }

    #[test]
    fn older_archive_formats_are_still_selected() {
        let assets = [asset("ollama-linux-amd64.tgz")];
        assert_eq!(
            select_archive(&assets, "linux", "x86_64").map(|asset| asset.name.as_str()),
            Ok("ollama-linux-amd64.tgz")
        );
    }

    fn asset_names<'a>(assets: &[&'a GitHubAsset]) -> Vec<&'a str> {
        assets.iter().map(|asset| asset.name.as_str()).collect()
    }

    #[test]
    fn windows_builds_use_upstreams_exact_zip_names() {
        let release = recorded("v0.40.25");
        let build = |arch, build| {
            select_build_archives(&release.assets, "windows", arch, build).map(|a| asset_names(&a))
        };
        assert_eq!(
            build("x86_64", OllamaBuild::Standard),
            Ok(vec!["ollama-windows-amd64.zip"])
        );
        assert_eq!(
            build("x86_64", OllamaBuild::Rocm),
            Ok(vec![
                "ollama-windows-amd64.zip",
                "ollama-windows-amd64-rocm.zip"
            ])
        );
        assert_eq!(
            build("aarch64", OllamaBuild::Standard),
            Ok(vec!["ollama-windows-arm64.zip"])
        );
        // Upstream publishes no arm64 ROCm add-on: refused with what it looked for.
        let Err(ArchiveRefusal::NoArchive(reason)) = build("aarch64", OllamaBuild::Rocm) else {
            panic!("arm64 has no ROCm add-on");
        };
        assert!(reason.contains("ROCm add-on"), "{reason}");
        assert!(reason.contains("ollama-windows-arm64-rocm.zip"), "{reason}");
    }

    #[test]
    fn the_mlx_and_installer_assets_are_never_selected() {
        let release = recorded("v0.40.25");
        for (os, arch) in [("windows", "x86_64"), ("linux", "x86_64")] {
            for build in OllamaBuild::ALL {
                let names =
                    asset_names(&select_build_archives(&release.assets, os, arch, build).unwrap());
                assert!(
                    names
                        .iter()
                        .all(|name| !name.contains("mlx") && !name.ends_with(".exe")),
                    "{os} {build:?}: {names:?}"
                );
            }
        }
    }

    #[test]
    fn windows_listing_offers_the_standard_zip_and_the_rocm_set() {
        let listed = |arch, rocm_recommended| {
            installable_releases(
                vec![recorded("v0.40.25")],
                "windows",
                arch,
                rocm_recommended,
            )
        };
        let tags = |entries: &[GitHubRelease]| {
            entries
                .iter()
                .map(|entry| entry.tag_name.clone())
                .collect::<Vec<_>>()
        };
        // Without an AMD GPU the standard zip (NVIDIA, Vulkan, CPU) comes first.
        let entries = listed("x86_64", false);
        assert_eq!(tags(&entries), ["v0.40.25", "v0.40.25+rocm"]);
        let rocm = &entries[1];
        assert_eq!(rocm.asset_release(), "v0.40.25");
        assert_eq!(rocm.name, "v0.40.25 (ROCm)");
        assert_eq!(
            rocm.assets
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["ollama-windows-amd64.zip", "ollama-windows-amd64-rocm.zip"]
        );
        assert_eq!(rocm.total_size, Some(1_808_745_969 + 343_002_051));
        assert_eq!(entries[0].archive_size, Some(1_808_745_969));
        // An AMD GPU puts the ROCm set first.
        assert_eq!(tags(&listed("x86_64", true)), ["v0.40.25+rocm", "v0.40.25"]);
        // arm64 has the standard zip only.
        assert_eq!(tags(&listed("aarch64", true)), ["v0.40.25"]);
    }

    #[test]
    fn a_release_without_an_archive_here_is_listed_once_with_the_reason() {
        let entries = installable_releases(vec![recorded("v0.5.7")], "macos", "aarch64", false);
        assert_eq!(entries.len(), 1);
        let reason = entries[0].unavailable_reason.as_deref().unwrap();
        assert!(reason.contains("macos-aarch64"), "{reason}");
        // macOS has no add-ons.
        let entries = installable_releases(vec![recorded("v0.40.25")], "macos", "aarch64", true);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tag_name, "v0.40.25");
    }

    #[test]
    fn build_tags_name_the_standard_archive_or_an_add_on() {
        assert_eq!(OllamaBuild::of_tag("v0.40.25"), Ok(OllamaBuild::Standard));
        assert_eq!(OllamaBuild::of_tag("v0.40.25+rocm"), Ok(OllamaBuild::Rocm));
        let refusal = OllamaBuild::of_tag("v0.40.25+mlx").unwrap_err();
        assert!(refusal.contains("\"mlx\""), "{refusal}");
    }

    #[test]
    fn the_launch_binary_is_at_the_version_root() {
        let name = if cfg!(windows) {
            "ollama.exe"
        } else {
            "ollama"
        };
        let root = tempfile::tempdir().unwrap();
        // A fresh install and a missing binary both name the root path.
        assert_eq!(launch_binary(root.path()), root.path().join(name));
        // A version installed before the move keeps its bin/ binary.
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        std::fs::write(root.path().join("bin").join(name), b"x").unwrap();
        assert_eq!(
            launch_binary(root.path()),
            root.path().join("bin").join(name)
        );
        std::fs::write(root.path().join(name), b"x").unwrap();
        assert_eq!(launch_binary(root.path()), root.path().join(name));
    }
}
