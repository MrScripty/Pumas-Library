//! Strata from its official releases (ADR 0012).
//!
//! Strata (`Niko1221/Strata`, MIT) publishes each release with a signed
//! update feed, `strata-feed.json`. For each platform the feed names the
//! headless Control package and the engine packages. Control is Strata's
//! terminal distribution: a private CPython, the CLI, setup, the API server
//! and its tools, with no desktop app. The engine packages are the Strata
//! engine and one engine per Qwen4 model shape (`strata-q4-lite`). Each is
//! built per GPU backend and architecture set, and its manifest is signed.
//! A release only uploads the packages that changed; the feed names the
//! others by their address in the earlier release that published them.
//!
//! An installed version is the release's Control package with every engine
//! package of the release that fits this host, laid out by Strata's own
//! `components install-file`. That command checks each package's signature
//! and every file's hash, and test-starts the engine. Pumas downloads each
//! package through its acquisition pipeline. Each file is checked against the
//! SHA-256 GitHub publishes for the asset and against the feed's SHA-256 and
//! size. Nothing is built on the host.
//!
//! A model is served in three steps, all run by the installed Control:
//! `strata scan` identifies the model's family and build from its files,
//! Control's setup (`setup.py --setup --no-start`, run as Strata's own app
//! runner runs it) prepares Strata's files for it offline, and
//! `strata serve` runs the API server and engine.
//! Strata picks the engine from the model's geometry; Pumas holds no
//! per-model rule.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The repository whose releases are installed.
pub const REPO: &str = "Niko1221/Strata";
/// The release asset that names a release's packages. Linux ARM64 reads its
/// own file, which older Controls never see.
pub const FEED_ASSET: &str = "strata-feed.json";
pub const FEED_ASSET_LINUX_AARCH64: &str = "strata-feed-linux-aarch64.json";
/// The bound on a feed's size. The current feed is about 60 KiB; a feed
/// thousands of times larger is not one.
pub const MAX_FEED_BYTES: u64 = 16 * 1024 * 1024;

/// Paths inside an installed version, as this platform's Control package
/// lays them out: Linux and macOS start Control from `bin/strata` with
/// Python at `python/bin/python3`; Windows from `bin\strata.cmd` with
/// Python at `python\python.exe` (Strata's own launchers,
/// `terminal/bin/strata` and `terminal/bin/strata.cmd`). Run a program
/// through [`crate::cuda_libraries::join_relative`], which joins these part
/// by part: Windows's command interpreter, which runs `strata.cmd`, takes a
/// program path with its own separators only.
pub const LAUNCHER: &str = if cfg!(windows) {
    WINDOWS_LAUNCHER
} else {
    UNIX_LAUNCHER
};
pub const UNIX_LAUNCHER: &str = "bin/strata";
pub const WINDOWS_LAUNCHER: &str = "bin/strata.cmd";
pub const CONTROL_ENTRY: &str = "strata.py";
/// Control's installer, which prepares a model, and the private Python it
/// runs with. Pumas runs it as Strata's own app runner does (see
/// `serving::prepare_model`).
pub const SETUP_ENTRY: &str = "setup.py";
pub const PYTHON: &str = if cfg!(windows) {
    WINDOWS_PYTHON
} else {
    UNIX_PYTHON
};
pub const UNIX_PYTHON: &str = "python/bin/python3";
pub const WINDOWS_PYTHON: &str = "python/python.exe";
pub const COMPONENTS_DIR: &str = "components";
/// What the install chose and why, written by the installer.
pub const RECORD: &str = "STRATA.json";

/// Files an installed version needs before it can serve. A version missing
/// one is reported as incomplete instead of failing at launch.
pub const REQUIRED_FILES: [&str; 5] = [LAUNCHER, CONTROL_ENTRY, SETUP_ENTRY, PYTHON, RECORD];

/// The `runtime` value of a Strata component declaration.
pub const COMPONENTS_RUNTIME: &str = "strata";

/// Strata's component slots: the files its setup takes by role
/// (`--gguf-file ROLE=PATH`) for Qwen4's split GGUF builds. `strata scan`
/// finds the shards by content in the model's package. The vision projector
/// is used only when declared, even in the package, since Strata would
/// otherwise fetch it; a declaration also names files kept elsewhere, such
/// as a second shard or a vision projector another library model holds.
/// Setup builds the draft layer (MTP) itself rather than reading a file, so
/// it has no slot.
pub const COMPONENT_SLOTS: &[crate::model_library::components::SlotSpec] = {
    use crate::model_library::components::{PartKind, SlotSpec};
    const fn role(
        id: &'static str,
        required: bool,
        accepts: &'static [PartKind],
        what: &'static str,
        shard: u32,
    ) -> SlotSpec {
        SlotSpec {
            id,
            required,
            option: None,
            accepts,
            what,
            shard,
        }
    }
    const MODEL: &[PartKind] = &[PartKind::LanguageModel];
    &[
        role("shard1", true, MODEL, "the model's first file", 1),
        role("shard2", false, MODEL, "the model's second file", 2),
        role(
            "mmproj",
            false,
            &[PartKind::VisionProjector],
            "a vision projector",
            1,
        ),
    ]
};

// ---------------------------------------------------------------- the feed

/// A release's update feed, as Control reads it. Members this version does
/// not use are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Feed {
    pub schema_version: u32,
    pub sequence: u64,
    pub control: ControlSet,
    pub engine: PackageSet,
    #[serde(default)]
    pub shape_engines: PackageSet,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ControlSet {
    pub version: String,
    pub packages: Vec<ControlPackage>,
}

/// One platform's Control package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlPackage {
    pub platform: String,
    pub format: String,
    /// The asset's address: absolute, or relative to the feed's release.
    pub url: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub installed_bytes: Option<u64>,
    pub entry: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PackageSet {
    #[serde(default)]
    pub packages: Vec<EnginePackage>,
}

/// One engine package: the Strata engine, or a model shape's engine when
/// `shape` is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnginePackage {
    pub version: String,
    pub platform: String,
    pub backend: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub archs: Vec<String>,
    #[serde(default)]
    pub min_driver: BTreeMap<String, String>,
    #[serde(default)]
    pub min_runtime: Option<String>,
    pub format: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub manifest_sha256: Option<String>,
    #[serde(default)]
    pub installed_bytes: Option<u64>,
    #[serde(default)]
    pub shape: Option<String>,
}

impl EnginePackage {
    /// The engine the package installs: the Strata engine, or a model
    /// shape's (`q4_lite engine`). Packages of one engine are alternatives.
    pub fn component(&self) -> String {
        match &self.shape {
            Some(shape) => format!("{shape} engine"),
            None => "Strata engine".into(),
        }
    }

    fn label(&self) -> String {
        let variant = if self.variant.is_empty() {
            String::new()
        } else {
            format!(" {}", self.variant)
        };
        format!(
            "{} {} ({}{variant})",
            self.component(),
            self.version,
            self.backend
        )
    }
}

impl Feed {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let feed: Feed = serde_json::from_slice(bytes)
            .map_err(|error| format!("the Strata update feed cannot be read: {error}"))?;
        if feed.schema_version != 1 {
            return Err(format!(
                "the Strata update feed has schema version {}; this Pumas reads version 1",
                feed.schema_version
            ));
        }
        Ok(feed)
    }
}

/// An engine package's version as Strata's feed reads it: three or four
/// numbers (`0.1.73`, `0.1.75.1`), padded to four. Strata refuses a feed
/// with any other package version.
fn package_version_key(value: &str) -> Option<[u64; 4]> {
    let parts = value
        .split('.')
        .map(|part| {
            (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        })
        .collect::<Option<Vec<_>>>()?;
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let mut key = [0; 4];
    key[..parts.len()].copy_from_slice(&parts);
    Some(key)
}

/// A requirement's version (`580.65`, `0.1.80`, `580.65-beta`) compared
/// part by part, read as Strata reads a package's driver and Control
/// requirements: split at `.`, `-` and `+`, and a part that is not a
/// number counts as 0.
fn version_key(value: &str) -> Option<Vec<u64>> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    Some(
        value
            .split(['.', '-', '+'])
            .map(|part| {
                if !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()) {
                    part.parse().unwrap_or(u64::MAX)
                } else {
                    0
                }
            })
            .collect(),
    )
}

fn version_at_least(have: &str, need: &str) -> Option<bool> {
    let (mut have, mut need) = (version_key(have)?, version_key(need)?);
    let length = have.len().max(need.len());
    have.resize(length, 0);
    need.resize(length, 0);
    Some(have >= need)
}

// ---------------------------------------------------------------- the host

/// The facts about this host that choose Strata's packages.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostFacts {
    /// Strata's platform name (`linux-x86_64`), when Strata has one for this
    /// operating system and architecture.
    pub platform: Option<&'static str>,
    /// `sm_<major><minor>` of each NVIDIA device; empty without one.
    pub cuda_archs: Vec<String>,
    /// The NVIDIA driver's version (`595.84`), when the driver says.
    pub nvidia_driver: Option<String>,
    /// The LLVM target (`gfx1100`) of each AMD GPU; empty without one, or
    /// where Pumas cannot read them (`platform::amd_gpu`).
    pub amd_gfx: Vec<String>,
}

/// Strata's name for this host's platform.
pub fn host_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        _ => None,
    }
}

impl HostFacts {
    pub fn probe() -> Self {
        let cuda_archs = crate::trellis_cpp_distribution::HostGpu::probe()
            .nvidia_compute_capabilities
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|(major, minor)| format!("sm_{major}{minor}"))
            .collect();
        Self {
            platform: host_platform(),
            cuda_archs,
            nvidia_driver: nvidia_driver_version(),
            amd_gfx: crate::platform::amd_gpu::gfx_targets().to_vec(),
        }
    }

    /// The engine backend this host runs: Metal on Apple silicon, CUDA with
    /// an NVIDIA GPU, else HIP with an AMD GPU (NVIDIA first, as Strata's own
    /// updater orders them).
    fn backend(&self) -> Option<&'static str> {
        if self.platform == Some("macos-arm64") {
            Some("metal")
        } else if !self.cuda_archs.is_empty() {
            Some("cuda")
        } else if !self.amd_gfx.is_empty() {
            Some("hip")
        } else {
            None
        }
    }
}

/// The NVIDIA driver's version, read once per process like the GPUs
/// themselves (`HostGpu::probe`): a driver change needs a restart.
#[cfg(feature = "nvidia-driver")]
fn nvidia_driver_version() -> Option<String> {
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(crate::platform::nvidia_driver::probe_driver_version)
        .clone()
}

#[cfg(not(feature = "nvidia-driver"))]
fn nvidia_driver_version() -> Option<String> {
    None
}

/// The feed asset this host's Control reads.
pub fn feed_asset(platform: &str) -> &'static str {
    if platform == "linux-aarch64" {
        FEED_ASSET_LINUX_AARCH64
    } else {
        FEED_ASSET
    }
}

/// Why Pumas cannot run Strata on this host, before any feed is read. The
/// feed's own refusals (no package for this GPU, an older driver) come when
/// a version is installed.
pub fn host_refusal(host: &HostFacts) -> Option<String> {
    if host.platform.is_none() {
        return Some(format!(
            "Strata publishes packages for Linux (x86-64 and ARM64), Windows x86-64 and macOS on \
             Apple silicon; this host is {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
    }
    match host.backend() {
        None => Some(
            "Strata's engines run on a GPU, and Pumas finds none here it runs them on: the \
             NVIDIA driver reports no device, and no AMD GPU is listed (Pumas reads AMD GPUs \
             on Linux only). Strata's Intel (SYCL) engines are published too; Pumas does not \
             detect Intel GPUs for Strata yet"
                .into(),
        ),
        Some("hip") => Some(format!(
            "Strata's AMD (HIP) engines are not offered for this host's AMD GPU ({}). \
             {HIP_PLANNED}",
            host.amd_gfx.join(", ")
        )),
        Some(_) => None,
    }
}

/// Why Strata's AMD (HIP) engines are not installed yet. Pumas chooses them
/// by the card's target ([`choose`]); none has run under Pumas.
pub const HIP_PLANNED: &str = "Pumas support for Strata's AMD (HIP) engines is planned: \
     ROCm support is deferred, and Pumas's AMD detection has not been checked on an AMD card";

// ---------------------------------------------------------------- choosing

/// Whether a CUDA package has code for one of `cards`: machine code for the
/// card's major version at an equal or older minor version (`sm_86` runs on
/// `sm_89`), or PTX (`compute_89`) for that generation or an older one.
/// Unknown cards are not a refusal, as in Strata's own rule.
fn arch_covers(archs: &[String], cards: &[String]) -> bool {
    let capability = |number: &str| -> Option<(u32, u32)> {
        let digits: u32 = number.parse().ok()?;
        Some((digits / 10, digits % 10))
    };
    let cards: Vec<(u32, u32)> = cards
        .iter()
        .filter_map(|card| capability(card.strip_prefix("sm_")?))
        .collect();
    if cards.is_empty() {
        return true;
    }
    archs.iter().any(|arch| {
        if let Some(code) = arch.strip_prefix("sm_").and_then(capability) {
            cards
                .iter()
                .any(|card| card.0 == code.0 && card.1 >= code.1)
        } else if let Some(ptx) = arch.strip_prefix("compute_").and_then(capability) {
            cards.iter().any(|card| *card >= ptx)
        } else {
            false
        }
    })
}

/// Why `package` cannot run here; empty when it fits.
fn fit_reasons(package: &EnginePackage, host: &HostFacts, control_version: &str) -> Vec<String> {
    let label = package.label();
    let mut reasons = Vec::new();
    if Some(package.platform.as_str()) != host.platform {
        reasons.push(format!("{label} is for {}", package.platform));
        return reasons;
    }
    match host.backend() {
        Some(backend) if backend == package.backend => {}
        Some(backend) => {
            reasons.push(format!(
                "{label} is a {} engine; this host runs {backend}",
                package.backend
            ));
            return reasons;
        }
        None => {
            reasons.push(format!("{label} needs a GPU this host does not report"));
            return reasons;
        }
    }
    if let Some(need) = &package.min_runtime {
        let fits = version_at_least(control_version, need);
        if fits.is_none() {
            // Strata's own fit check passes a version it cannot compare.
            tracing::warn!(
                package = %label,
                need = %need,
                have = %control_version,
                "Strata package's Control requirement cannot be compared; taken as met, as Strata does"
            );
        }
        if fits == Some(false) {
            reasons.push(format!(
                "{label} needs Strata Control {need}; this release's is {control_version}"
            ));
        }
    }
    if package.backend == "hip" && !package.archs.iter().any(|arch| host.amd_gfx.contains(arch)) {
        reasons.push(format!(
            "{label} has code for {}; this host's GPU is {}",
            package.archs.join(", "),
            host.amd_gfx.join(", ")
        ));
    }
    if package.backend == "cuda" {
        let cuda: Vec<String> = package
            .archs
            .iter()
            .filter(|arch| arch.starts_with("sm_") || arch.starts_with("compute_"))
            .cloned()
            .collect();
        if !cuda.is_empty() && !arch_covers(&cuda, &host.cuda_archs) {
            reasons.push(format!(
                "{label} has code for {}; this host's GPU is {}",
                cuda.join(", "),
                host.cuda_archs.join(", ")
            ));
        }
        if let (Some(need), Some(have)) = (package.min_driver.get("nvidia"), &host.nvidia_driver) {
            let fits = version_at_least(have, need);
            if fits.is_none() {
                tracing::warn!(
                    package = %label,
                    need = %need,
                    have = %have,
                    "Strata package's driver requirement cannot be compared; taken as met, as Strata does"
                );
            }
            if fits == Some(false) {
                reasons.push(format!(
                    "{label} needs NVIDIA driver {need} or newer; this host has {have}. The \
                     driver is part of the operating system and Pumas does not install it: \
                     {DRIVER_DOWNLOAD_URL}"
                ));
            }
        }
    }
    reasons
}

const DRIVER_DOWNLOAD_URL: &str = "https://www.nvidia.com/en-us/drivers/";

/// What an install of one release takes from its feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub control_version: String,
    pub control: ControlPackage,
    /// One package per component that fits this host, the Strata engine
    /// first, then the shapes by name.
    pub engines: Vec<EnginePackage>,
    /// Components with no package for this host, each with the reasons.
    pub skipped: Vec<(String, Vec<String>)>,
}

/// Choose a release's packages for this host: its Control package, and for
/// each engine component the newest package that fits. Among equal versions
/// a package with code for every NVIDIA device of the host comes first, then
/// the one that needs the newer driver (CUDA 13 beside CUDA 12), as Strata's
/// own updater chooses when the driver is known. With an unknown driver the
/// build needing the oldest driver comes first instead, and Pumas does not
/// apply the updater's last tie-break (native code for the card's
/// architecture).
pub fn select(feed: &Feed, host: &HostFacts) -> Result<Selection, String> {
    if let Some(reason) = host_refusal(host) {
        return Err(reason);
    }
    choose(feed, host)
}

/// [`select`] without the host refusal: the packages this host would take,
/// including the HIP engines that are not offered yet ([`HIP_PLANNED`]).
pub fn choose(feed: &Feed, host: &HostFacts) -> Result<Selection, String> {
    let platform = host.platform.unwrap_or_default();
    let control = feed
        .control
        .packages
        .iter()
        .find(|package| package.platform == platform)
        .cloned()
        .ok_or_else(|| {
            format!(
                "this Strata release publishes no Control package for {platform} (it has {})",
                feed.control
                    .packages
                    .iter()
                    .map(|package| package.platform.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    if control.entry != CONTROL_ENTRY {
        return Err(format!(
            "this Strata release's Control starts from {}; this Pumas launches {CONTROL_ENTRY}",
            control.entry
        ));
    }
    let mut groups: BTreeMap<String, Vec<&EnginePackage>> = BTreeMap::new();
    for package in feed
        .engine
        .packages
        .iter()
        .filter(|package| package.shape.is_none())
        .chain(
            feed.shape_engines
                .packages
                .iter()
                .filter(|package| package.shape.is_some()),
        )
    {
        groups.entry(package.component()).or_default().push(package);
    }
    let every_card = |package: &EnginePackage| {
        package.backend != "cuda"
            || host
                .cuda_archs
                .iter()
                .all(|card| arch_covers(&package.archs, std::slice::from_ref(card)))
    };
    let mut engines = Vec::new();
    let mut skipped = Vec::new();
    for (component, packages) in groups {
        let mut reasons = Vec::new();
        let fitting: Vec<&EnginePackage> = packages
            .into_iter()
            .filter(|package| {
                let mut why = fit_reasons(package, host, &feed.control.version);
                if package_version_key(&package.version).is_none() {
                    why.push(format!(
                        "{} has version {}, which Pumas cannot compare with other versions",
                        package.label(),
                        package.version
                    ));
                }
                let fits = why.is_empty();
                reasons.extend(why);
                fits
            })
            .collect();
        let driver = |package: &EnginePackage| {
            package
                .min_driver
                .get("nvidia")
                .and_then(|driver| version_key(driver))
        };
        // The newest version, then code for every card. With a known driver,
        // the build made for the newest driver it runs; with an unknown one,
        // the build that needs the oldest driver, the one most likely to run.
        let best = if host.nvidia_driver.is_some() {
            fitting.into_iter().max_by_key(|package| {
                (
                    package_version_key(&package.version),
                    every_card(package),
                    driver(package),
                )
            })
        } else {
            fitting.into_iter().max_by_key(|package| {
                (
                    package_version_key(&package.version),
                    every_card(package),
                    std::cmp::Reverse(driver(package)),
                )
            })
        };
        match best {
            Some(package) => engines.push(package.clone()),
            None => {
                reasons.sort();
                reasons.dedup();
                skipped.push((component, reasons));
            }
        }
    }
    engines.sort_by_key(|package| (package.shape.is_some(), package.component()));
    if engines.is_empty() {
        let reasons = skipped
            .iter()
            .flat_map(|(_, reasons)| reasons.iter().cloned())
            .collect::<Vec<_>>();
        return Err(format!(
            "this Strata release has no engine for this host: {}",
            if reasons.is_empty() {
                "its feed lists none".to_string()
            } else {
                reasons.join("; ")
            }
        ));
    }
    Ok(Selection {
        control_version: feed.control.version.clone(),
        control,
        engines,
        skipped,
    })
}

/// The release and asset name a feed address points at: a relative address
/// is an asset of the feed's own release; an absolute one must be an asset
/// of a release of [`REPO`].
pub fn release_asset(url: &str, feed_release: &str) -> Option<(String, String)> {
    let plain = |name: &str| {
        !name.is_empty() && !name.contains(['/', '\\', '?', '#']) && name != "." && name != ".."
    };
    if plain(url) {
        return Some((feed_release.to_owned(), url.to_owned()));
    }
    let rest = url.strip_prefix(&format!("https://github.com/{REPO}/releases/download/"))?;
    let (tag, name) = rest.split_once('/')?;
    (plain(tag) && plain(name)).then(|| (tag.to_owned(), name.to_owned()))
}

/// What an installed version holds, written beside it as [`RECORD`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub release: String,
    pub feed_sequence: u64,
    pub feed_sha256: String,
    pub control_version: String,
    pub control: ControlPackage,
    pub engines: Vec<EnginePackage>,
    /// Components the release has no package for on this host, with why.
    pub skipped: Vec<(String, Vec<String>)>,
}

mod prepared_files;
mod serving;
pub use prepared_files::*;
pub use serving::*;

#[cfg(test)]
mod tests;
