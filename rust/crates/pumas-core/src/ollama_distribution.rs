//! Facts about upstream Ollama release archives that the release listing and
//! the installer share.

use crate::models::GitHubAsset;

/// Upstream's archive names for the standard Ollama build on `os`/`arch`
/// (`std::env::consts` spelling): the current `.tar.zst`, the older `.tgz`
/// and `.tar.gz`, and Windows' `.zip`. Exact names leave out the ROCm and
/// JetPack builds (`ollama-linux-amd64-rocm.tgz`).
///
/// macOS means Apple Silicon only (ADR 0014): an Intel Mac is offered no
/// build and is refused with the reason.
pub fn archive_names(os: &str, arch: &str) -> Result<Vec<String>, &'static str> {
    if let Some(reason) = crate::platform::runtime_host_refusal_for(os, arch) {
        return Err(reason);
    }
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    Ok(["tar.zst", "tgz", "tar.gz", "zip"]
        .iter()
        .map(|extension| format!("ollama-{os}-{arch}.{extension}"))
        .collect())
}

/// The first of a release's assets that is a standard Ollama archive for
/// `os`/`arch`.
pub fn select_archive<'a>(
    assets: &'a [GitHubAsset],
    os: &str,
    arch: &str,
) -> Option<&'a GitHubAsset> {
    let names = archive_names(os, arch).ok()?;
    assets.iter().find(|asset| names.contains(&asset.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            size: 1,
            download_url: format!("https://example.invalid/{name}"),
            content_type: None,
        }
    }

    /// The build chosen on each platform. Dropping Intel Mac builds
    /// (ADR 0014) left the others as they were.
    #[test]
    fn selection_per_platform_offers_no_intel_mac_build() {
        let assets = [
            asset("ollama-linux-amd64.tar.zst"),
            asset("ollama-linux-amd64.tgz"),
            asset("ollama-linux-amd64-rocm.tar.zst"),
            asset("ollama-linux-arm64.tar.zst"),
            asset("ollama-linux-arm64-jetpack6.tar.zst"),
            asset("ollama-windows-amd64.zip"),
            asset("ollama-windows-arm64.zip"),
            asset("ollama-darwin.tgz"),
            asset("ollama-macos-arm64.tar.zst"),
            asset("ollama-macos-amd64.tar.zst"),
        ];
        let select = |os, arch| select_archive(&assets, os, arch).map(|asset| asset.name.as_str());
        assert_eq!(
            select("linux", "x86_64"),
            Some("ollama-linux-amd64.tar.zst")
        );
        assert_eq!(
            select("linux", "aarch64"),
            Some("ollama-linux-arm64.tar.zst")
        );
        assert_eq!(
            select("windows", "x86_64"),
            Some("ollama-windows-amd64.zip")
        );
        assert_eq!(
            select("windows", "aarch64"),
            Some("ollama-windows-arm64.zip")
        );
        // The rule spells macOS `macos`; upstream names its macOS archives
        // `ollama-darwin*`, which it has never matched. Unchanged here.
        assert_eq!(
            select("macos", "aarch64"),
            Some("ollama-macos-arm64.tar.zst")
        );
        assert_eq!(select("macos", "x86_64"), None);
        assert_eq!(
            archive_names("macos", "x86_64"),
            Err(crate::platform::INTEL_MAC_RUNTIME_REFUSAL)
        );
    }

    #[test]
    fn older_archive_formats_are_still_selected() {
        let assets = [asset("ollama-linux-amd64.tgz")];
        assert_eq!(
            select_archive(&assets, "linux", "x86_64").map(|asset| asset.name.as_str()),
            Some("ollama-linux-amd64.tgz")
        );
    }
}
