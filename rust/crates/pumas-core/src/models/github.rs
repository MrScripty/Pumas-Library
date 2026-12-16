//! GitHub release metadata types.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// GitHub release asset information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub size: u64,
    #[serde(rename = "browser_download_url")]
    pub download_url: String,
    #[serde(default)]
    pub content_type: Option<String>,
}

/// Whether a listed build can be installed on this host, as far as the
/// listing knows. Only builds whose installability depends on more than their
/// archive (ONNX Runtime CUDA builds, which also need NVIDIA's libraries)
/// carry one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum InstallAvailability {
    /// The lookup is still running; list the versions again for its result.
    Checking,
    /// The build installs.
    Available,
    /// The build cannot install; `unavailable_reason` says why.
    Unavailable,
    /// The lookup could not reach the package indexes. Installing still
    /// checks, and decides.
    Unknown,
}

/// GitHub release information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub name: String,
    pub published_at: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub tarball_url: Option<String>,
    #[serde(default)]
    pub zipball_url: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
    pub html_url: String,
    // Size information (computed/cached)
    #[serde(default)]
    pub total_size: Option<u64>,
    #[serde(default)]
    pub archive_size: Option<u64>,
    #[serde(default)]
    pub dependencies_size: Option<u64>,
    /// Why this listed build cannot be installed on this host, when the
    /// listing knows it before an install is attempted. Computed per listing;
    /// never part of the publisher's release data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    /// Whether this build installs, for builds where the listing checks it.
    /// Computed per listing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_availability: Option<InstallAvailability>,
    /// The commit the release's tag was made from, or the branch it was
    /// created on, as GitHub reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    /// The publisher release whose assets this entry carries, when it is not
    /// the entry's own release: a llama.cpp versioned release (`v1.1.1`)
    /// publishes no binaries and installs those of the build release made
    /// from the same commit (`b12977`). Computed per listing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_release_tag: Option<String>,
}

impl GitHubRelease {
    /// The publisher release that holds this entry's assets: its
    /// [`Self::asset_release_tag`], or the tag without the build suffix a
    /// listing appends (`b12977+cuda-12` is `b12977`).
    pub fn asset_release(&self) -> &str {
        self.asset_release_tag.as_deref().unwrap_or_else(|| {
            self.tag_name
                .rsplit_once('+')
                .map_or(self.tag_name.as_str(), |(publisher, _)| publisher)
        })
    }

    /// Whether this is a pre-release: the publisher flagged it, or its tag is
    /// a semantic version with a pre-release part (`v0.21.3-rc0`). Some
    /// projects publish release candidates without the flag.
    pub fn is_prerelease(&self) -> bool {
        self.prerelease
            || semver::Version::parse(self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name))
                .is_ok_and(|version| !version.pre.is_empty())
    }
}

/// Whether the version manager offers a listed release for installation.
/// The backend decides it over the whole listing
/// ([`version_release_listing`]); a GUI shows the offered releases, and the
/// pre-releases when its user asks for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ReleaseOffer {
    /// Offered for installation.
    Offered,
    /// A pre-release ([`GitHubRelease::is_prerelease`]): offered only when
    /// pre-releases are asked for.
    Prerelease,
    /// Not offered: a newer patch of the same `major.minor`, for the same
    /// build (`+cuda-12`), is offered instead.
    Superseded,
}

/// Version release info as returned to frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct VersionReleaseInfo {
    pub tag_name: String,
    pub name: String,
    pub published_at: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub body: Option<String>,
    pub html_url: String,
    #[serde(default)]
    pub assets: Vec<VersionReleaseAsset>,
    #[serde(default)]
    pub total_size: Option<u64>,
    #[serde(default)]
    pub archive_size: Option<u64>,
    #[serde(default)]
    pub dependencies_size: Option<u64>,
    #[serde(default)]
    pub installing: Option<bool>,
    /// Why this build cannot be installed on this host, or `null` when it can
    /// (or the backend cannot tell yet). An unavailable build is listed so the
    /// user sees the reason and the builds that install instead.
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    /// Whether this build installs, for builds the backend checks before an
    /// install (ONNX Runtime CUDA builds); `null` for every other build.
    #[serde(default)]
    pub install_availability: Option<InstallAvailability>,
    /// Whether the version manager offers this release.
    pub offer: ReleaseOffer,
    /// Whether this is the newest stable release that installs here, which
    /// the version manager's new-version indicator compares the installed
    /// versions with. One release of a listing at most.
    #[serde(default)]
    pub latest_stable: bool,
    /// Set on the latest stable release when it is newer than every
    /// installed version, for the version manager's new-version indicator:
    /// no installed version is the same version or a newer one, comparing
    /// versions without their build part (`v1.1.1+cpu` installed means
    /// `v1.1.1+cuda-12` is not new). A latest release whose tag is not a
    /// semantic version is new unless it is installed.
    #[serde(default)]
    pub newer_than_installed: bool,
}

/// Release asset for frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct VersionReleaseAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
}

impl From<GitHubRelease> for VersionReleaseInfo {
    fn from(release: GitHubRelease) -> Self {
        let prerelease = release.is_prerelease();
        Self {
            tag_name: release.tag_name,
            name: release.name,
            published_at: release.published_at,
            prerelease,
            body: release.body,
            html_url: release.html_url,
            assets: release
                .assets
                .into_iter()
                .map(|a| VersionReleaseAsset {
                    name: a.name,
                    size: a.size,
                    download_url: a.download_url,
                })
                .collect(),
            total_size: release.total_size,
            archive_size: release.archive_size,
            dependencies_size: release.dependencies_size,
            installing: None,
            unavailable_reason: release.unavailable_reason,
            install_availability: release.install_availability,
            // Whether a newer patch supersedes it depends on the listing;
            // see `version_release_listing`.
            offer: if prerelease {
                ReleaseOffer::Prerelease
            } else {
                ReleaseOffer::Offered
            },
            latest_stable: false,
            newer_than_installed: false,
        }
    }
}

/// A listing's releases as the version manager shows them, in their order,
/// each with whether it is offered ([`ReleaseOffer`]):
///
/// - Pre-releases are offered only when asked for.
/// - For semantic version tags, only the newest patch of each `major.minor`
///   is offered (`v1.1.3` supersedes `v1.1.2`; `v1.2.0` is still offered),
///   separately for each build a `+…` part names (`v1.1.1+cuda-12`,
///   `v1.1.1+cpu`): the build part never orders versions. Tags that are not
///   semantic versions are offered as published.
/// - A release that cannot install here (its `install_availability` is
///   `unavailable`) never supersedes an older one that can; both are
///   offered, the newer with the reason it cannot install.
///
/// The latest stable release ([`VersionReleaseInfo::latest_stable`]) is the
/// stable release that installs here with the highest semantic version,
/// ignoring the build part; when no tag is a semantic version, the first
/// stable release that installs here. It is compared with the `installed`
/// version tags ([`VersionReleaseInfo::newer_than_installed`]).
pub fn version_release_listing(
    releases: Vec<GitHubRelease>,
    installed: &[String],
) -> Vec<VersionReleaseInfo> {
    let mut listing: Vec<VersionReleaseInfo> =
        releases.into_iter().map(VersionReleaseInfo::from).collect();
    // The newest release of each line, and the newest that installs here.
    let mut newest: HashMap<(u64, u64, String), (u64, usize)> = HashMap::new();
    let mut newest_installable: HashMap<(u64, u64, String), (u64, usize)> = HashMap::new();
    let mut lines = Vec::new();
    for (index, info) in listing.iter().enumerate() {
        if info.offer != ReleaseOffer::Offered {
            continue;
        }
        let Some(version) = stable_version(&info.tag_name) else {
            continue;
        };
        let line = (version.major, version.minor, version.build.to_string());
        let keep = |map: &mut HashMap<_, (u64, usize)>| {
            let current = map.entry(line.clone()).or_insert((version.patch, index));
            if version.patch > current.0 {
                *current = (version.patch, index);
            }
        };
        keep(&mut newest);
        if installs_here(info) {
            keep(&mut newest_installable);
        }
        lines.push((index, line));
    }
    for (index, line) in lines {
        let is_newest =
            |map: &HashMap<_, (u64, usize)>| map.get(&line).map(|(_, i)| *i) == Some(index);
        if !is_newest(&newest) && !is_newest(&newest_installable) {
            listing[index].offer = ReleaseOffer::Superseded;
        }
    }
    let stable_here: Vec<usize> = (0..listing.len())
        .filter(|&index| {
            listing[index].offer != ReleaseOffer::Prerelease && installs_here(&listing[index])
        })
        .collect();
    let mut latest: Option<((u64, u64, u64), usize)> = None;
    for &index in &stable_here {
        if let Some(version) = stable_version(&listing[index].tag_name) {
            let order = (version.major, version.minor, version.patch);
            if latest.is_none_or(|(best, _)| order > best) {
                latest = Some((order, index));
            }
        }
    }
    if let Some(index) = latest
        .map(|(_, index)| index)
        .or(stable_here.first().copied())
    {
        let release = &mut listing[index];
        release.latest_stable = true;
        release.newer_than_installed = is_newer_than_installed(&release.tag_name, installed);
    }
    listing
}

/// Whether the release `tag` is newer than every installed version tag.
fn is_newer_than_installed(tag: &str, installed: &[String]) -> bool {
    if installed.iter().any(|installed| installed == tag) {
        return false;
    }
    let Some(latest) = stable_version(tag) else {
        return true;
    };
    let order = |version: &semver::Version| (version.major, version.minor, version.patch);
    !installed
        .iter()
        .filter_map(|installed| stable_version(installed))
        .any(|version| order(&version) >= order(&latest))
}

fn installs_here(info: &VersionReleaseInfo) -> bool {
    info.install_availability != Some(InstallAvailability::Unavailable)
}

/// The semantic version of a stable release tag (`v1.1.1`, `1.1.1+cuda-12`),
/// or `None` for a tag that is not one.
fn stable_version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.trim().strip_prefix('v').unwrap_or(tag.trim()))
        .ok()
        .filter(|version| version.pre.is_empty())
}

/// Cached GitHub releases.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubReleasesCache {
    pub last_fetched: String,
    pub ttl: u64,
    pub releases: Vec<GitHubRelease>,
}

/// GitHub cache status for frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStatus {
    pub has_cache: bool,
    pub is_valid: bool,
    pub is_fetching: bool,
    #[serde(default)]
    pub age_seconds: Option<u64>,
    #[serde(default)]
    pub last_fetched: Option<String>,
    #[serde(default)]
    pub releases_count: Option<u32>,
    /// Why the latest refresh from GitHub failed; null while another refresh
    /// runs and once one succeeds.
    #[serde(default)]
    pub refresh_error: Option<String>,
}

/// Release size breakdown information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSizeBreakdown {
    #[serde(default)]
    pub archive_size: Option<u64>,
    #[serde(default)]
    pub dependencies_size: Option<u64>,
    #[serde(default)]
    pub total_size: Option<u64>,
    #[serde(default)]
    pub dependency_details: Option<Vec<DependencySizeInfo>>,
}

/// Size information for a single dependency.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencySizeInfo {
    pub name: String,
    pub version: String,
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_github_release_to_version_info() {
        let release = GitHubRelease {
            tag_name: "v1.0.0".into(),
            name: "Release 1.0.0".into(),
            published_at: "2024-01-01T00:00:00Z".into(),
            body: Some("Release notes".into()),
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: "source.zip".into(),
                size: 1024,
                download_url: "https://example.com/source.zip".into(),
                content_type: None,
            }],
            html_url: "https://github.com/test/repo/releases/v1.0.0".into(),
            total_size: Some(2048),
            archive_size: Some(1024),
            dependencies_size: Some(1024),
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        };

        let info: VersionReleaseInfo = release.clone().into();
        assert_eq!(info.tag_name, "v1.0.0");
        assert_eq!(info.assets.len(), 1);
        assert_eq!(info.total_size, Some(2048));
        assert!(!info.prerelease);

        let candidate = GitHubRelease {
            tag_name: "v0.21.3-rc0".into(),
            ..release.clone()
        };
        assert!(candidate.is_prerelease());
        assert!(VersionReleaseInfo::from(candidate).prerelease);
        for (tag, flagged, expected) in [
            ("0.21.3-rc.1", false, true),
            ("v1.0.0+build.5", false, false),
            ("b12129", false, false),
            ("b12129", true, true),
            ("v2.9.1", true, true),
        ] {
            let release = GitHubRelease {
                tag_name: tag.into(),
                prerelease: flagged,
                ..release.clone()
            };
            assert_eq!(release.is_prerelease(), expected, "{tag}");
        }
    }

    fn listed(tag: &str, prerelease: bool) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            name: tag.into(),
            published_at: String::new(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease,
            assets: Vec::new(),
            html_url: String::new(),
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        }
    }

    fn offers(releases: Vec<GitHubRelease>) -> Vec<(String, ReleaseOffer)> {
        version_release_listing(releases, &[])
            .into_iter()
            .map(|info| (info.tag_name, info.offer))
            .collect()
    }

    fn offered(releases: Vec<GitHubRelease>) -> Vec<String> {
        offers(releases)
            .into_iter()
            .filter(|(_, offer)| *offer == ReleaseOffer::Offered)
            .map(|(tag, _)| tag)
            .collect()
    }

    #[test]
    fn only_the_newest_patch_of_each_major_minor_is_offered() {
        let available = [
            "v3.0.0", "v2.0.1", "v2.0.0", "v1.2.1", "v1.2.0", "v1.1.3", "v1.1.2", "v1.0.0",
        ];
        let listing = offers(available.iter().map(|tag| listed(tag, false)).collect());
        // Every release stays listed, in order; the older patches are not
        // offered.
        assert_eq!(
            listing
                .iter()
                .map(|(tag, _)| tag.as_str())
                .collect::<Vec<_>>(),
            available
        );
        assert_eq!(
            offered(available.iter().map(|tag| listed(tag, false)).collect()),
            ["v3.0.0", "v2.0.1", "v1.2.1", "v1.1.3", "v1.0.0"]
        );
        assert_eq!(listing[2].1, ReleaseOffer::Superseded);
    }

    #[test]
    fn pre_releases_are_offered_only_when_asked_for_and_supersede_nothing() {
        let listing = offers(vec![
            listed("b12129", true),
            listed("v0.22.0", false),
            listed("v0.21.3-rc0", false),
            listed("v0.21.2", false),
            listed("v0.21.1", false),
        ]);
        assert_eq!(
            listing,
            [
                ("b12129".into(), ReleaseOffer::Prerelease),
                ("v0.22.0".into(), ReleaseOffer::Offered),
                ("v0.21.3-rc0".into(), ReleaseOffer::Prerelease),
                ("v0.21.2".into(), ReleaseOffer::Offered),
                ("v0.21.1".into(), ReleaseOffer::Superseded),
            ]
        );
    }

    #[test]
    fn each_build_offers_its_newest_patch_and_the_build_never_orders_versions() {
        let available = [
            "v1.1.1+cuda-12",
            "v1.1.1+cpu",
            "v1.1.0+cuda-12",
            "v1.1.0+cpu",
            "v1.0.0+cpu",
        ];
        assert_eq!(
            offered(available.iter().map(|tag| listed(tag, false)).collect()),
            ["v1.1.1+cuda-12", "v1.1.1+cpu", "v1.0.0+cpu"]
        );
    }

    #[test]
    fn a_newer_patch_that_cannot_install_here_does_not_supersede_one_that_can() {
        let unavailable = GitHubRelease {
            install_availability: Some(InstallAvailability::Unavailable),
            unavailable_reason: Some("no build for this platform".into()),
            ..listed("v1.1.2+cuda-12", false)
        };
        assert_eq!(
            offered(vec![
                unavailable,
                listed("v1.1.1+cuda-12", false),
                listed("v1.1.0+cuda-12", false),
            ]),
            ["v1.1.2+cuda-12", "v1.1.1+cuda-12"]
        );
    }

    fn latest(releases: Vec<GitHubRelease>) -> Vec<String> {
        version_release_listing(releases, &[])
            .into_iter()
            .filter(|info| info.latest_stable)
            .map(|info| info.tag_name)
            .collect()
    }

    #[test]
    fn the_latest_stable_release_is_the_highest_version_that_installs_here() {
        assert_eq!(
            latest(vec![
                listed("b12129", true),
                listed("v0.20.8", false),
                listed("v0.22.1-rc1", false),
                listed("v0.22.0", false),
                listed("v0.21.2", false),
            ]),
            ["v0.22.0"]
        );
        // The build part never orders versions: the first listed wins.
        assert_eq!(
            latest(vec![
                listed("v1.1.0+cpu", false),
                listed("v1.1.1+cuda-12", false),
                listed("v1.1.1+cpu", false),
            ]),
            ["v1.1.1+cuda-12"]
        );
        let unavailable = GitHubRelease {
            install_availability: Some(InstallAvailability::Unavailable),
            ..listed("v1.1.2", false)
        };
        assert_eq!(
            latest(vec![unavailable.clone(), listed("v1.1.1", false)]),
            ["v1.1.1"]
        );
        assert!(latest(vec![unavailable]).is_empty());
        // Without semantic versions, the first stable release listed.
        assert_eq!(
            latest(vec![listed("b2", true), listed("b1", false)]),
            ["b1"]
        );
        assert!(latest(vec![listed("b2", true)]).is_empty());
    }

    fn newer(releases: &[GitHubRelease], installed: &[&str]) -> bool {
        let installed: Vec<String> = installed.iter().map(|tag| tag.to_string()).collect();
        version_release_listing(releases.to_vec(), &installed)
            .iter()
            .any(|info| info.newer_than_installed)
    }

    #[test]
    fn the_latest_stable_release_is_new_unless_its_version_or_a_newer_is_installed() {
        let available = [
            listed("v1.1.1+cuda-12", false),
            listed("v1.1.1+cpu", false),
            listed("v1.1.0+cpu", false),
        ];
        // Versions compare without the build part.
        assert!(!newer(&available, &["v1.1.1+cpu"]));
        assert!(newer(&available, &["v1.1.0+cpu"]));
        assert!(newer(&available, &[]));
        assert!(!newer(&available, &["v1.2.0"]));
        // A release that cannot install here is never the latest.
        let unavailable = GitHubRelease {
            install_availability: Some(InstallAvailability::Unavailable),
            ..listed("v1.2.0", false)
        };
        assert!(!newer(&[unavailable, listed("v1.1.0", false)], &["v1.1.0"]));
        // Without a semantic version, new unless installed.
        assert!(newer(&[listed("b1", false)], &["b0"]));
        assert!(!newer(&[listed("b1", false)], &["b1"]));
        assert!(!newer(&[listed("b2", true)], &[]));
    }

    #[test]
    fn stable_tags_that_are_not_semantic_versions_are_offered_as_published() {
        assert_eq!(
            offered(vec![
                listed("b100", false),
                listed("b99", false),
                // A build tag shaped like a version with a pre-release part,
                // as llama.cpp's v1.0.0-b12359-b1b770d is: never a stable
                // version, so it neither is offered by default nor
                // supersedes v1.0.0.
                listed("v1.0.0-b12359-b1b770d", false),
                listed("v1.0.0", false),
            ]),
            ["b100", "b99", "v1.0.0"]
        );
    }
}
