//! Facts about upstream Ollama release archives that the release listing, the
//! installer and the launcher share.
//!
//! - **Archives.** Each `ollama/ollama` release publishes one standard server
//!   archive per platform (`ollama-linux-amd64.tar.zst`,
//!   `ollama-windows-amd64.zip`, `ollama-windows-arm64.zip`,
//!   `ollama-darwin.tgz`). The standard archive carries the CPU runner and the
//!   GPU runners upstream builds by default: CUDA and Vulkan on Linux and
//!   Windows x64, Metal on macOS.
//! - **Add-ons.** Upstream also publishes optional archives that are
//!   extracted over the standard one ([Windows] and [Linux] install guides):
//!   `-rocm` (AMD GPUs), `-mlx` (the MLX engine for safetensors models, on
//!   NVIDIA CUDA) and `-jetpack6` (Jetson). Pumas installs the standard
//!   archive only and never selects an add-on, an installer
//!   (`OllamaSetup.exe`, `install.ps1`) or an app bundle.
//! - **Launch binary.** Pumas launches `ollama serve` from the version
//!   directory's root (`ollama`, or `ollama.exe` on Windows); upstream finds
//!   its runners in `lib/ollama` beside it.
//!
//! [Windows]: https://github.com/ollama/ollama/blob/main/docs/windows.mdx
//! [Linux]: https://github.com/ollama/ollama/blob/main/docs/linux.mdx

use std::path::{Path, PathBuf};

use crate::models::GitHubAsset;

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
            // Current release when Windows was qualified: the amd64 and
            // arm64 Windows zips beside the ROCm and MLX add-ons.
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

    /// Upstream's exact v0.40.25 Windows zips, by arch.
    #[test]
    fn windows_builds_use_upstreams_exact_zip_names() {
        let release = recorded("v0.40.25");
        assert_eq!(
            selected(&release, "windows", "x86_64"),
            Some("ollama-windows-amd64.zip")
        );
        assert_eq!(
            selected(&release, "windows", "aarch64"),
            Some("ollama-windows-arm64.zip")
        );
    }

    /// The add-ons (`-rocm`, `-mlx`, `-jetpack6`), the installers and the app
    /// bundles are never the selected archive.
    #[test]
    fn add_ons_and_installers_are_never_selected() {
        let release = recorded("v0.40.25");
        for (os, arch) in [
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("macos", "aarch64"),
        ] {
            let name = selected(&release, os, arch).unwrap();
            assert!(
                ["rocm", "mlx", "jetpack"]
                    .iter()
                    .all(|addon| !name.contains(addon))
                    && !name.ends_with(".exe")
                    && !name.ends_with(".ps1"),
                "{os}-{arch}: {name}"
            );
        }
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
