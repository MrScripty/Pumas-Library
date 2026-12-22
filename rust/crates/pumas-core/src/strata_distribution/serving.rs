//! Serving a model with an installed Strata version: the scan, setup's
//! preparation and the server's launch (ADR 0012).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{COMPONENTS_DIR, COMPONENTS_RUNTIME, LAUNCHER, PYTHON, SETUP_ENTRY};
use crate::cuda_libraries::join_relative;

/// Files kept in a profile's runtime directory.
pub const RUN_CONFIG_FILE: &str = "strata-run.json";
pub const READY_FILE: &str = "strata-ready.json";
pub const ENGINE_LOG_FILE: &str = "strata-engine.log";
/// The server's own output, the managed process's log.
pub const SERVER_LOG_FILE: &str = "runtime.log";
pub const PREPARE_LOG_FILE: &str = "strata-prepare.log";
/// The scan's and setup's output, kept beside the prepared files.
pub const SCAN_OUTPUT_FILE: &str = "strata-scan.json";

/// Where a scan writes before its report has given a build setup can
/// prepare: a failed scan leaves the last good one, which reuse reads.
const SCAN_PENDING_FILE: &str = "strata-scan.json.new";
pub const SETUP_OUTPUT_FILE: &str = "strata-setup.jsonl";
/// Pumas's copy of the run configuration setup wrote for a model, which the
/// launch reads: the server may rewrite setup's own.
pub const PREPARED_CONFIG_FILE: &str = "strata-run-config.json";
/// Strata's install folder for a model (`STRATA_INSTALL_DIR`), inside its
/// prepared folder: setup writes the run configuration and its own logs
/// there, never into the version's folder.
pub const INSTALL_DIR: &str = "install";
/// Strata's own state for one model (its settings file, profiles and XDG
/// folders), inside the model's prepared folder. Each model has its own:
/// setup remembers the folders it prepared in its settings and looks for a
/// build's prepared files in every folder it remembers, so a shared state
/// would let one model's preparation take another's files.
pub const MODEL_STATE_DIR: &str = "strata-state";
/// Subfolders of a model's prepared folder that are not part of what setup
/// prepared: Strata's install folder, whose run configuration Pumas copies,
/// Strata's own state, and what the server writes while it runs.
const NOT_PREPARED_DIRS: [&str; 3] = [INSTALL_DIR, MODEL_STATE_DIR, "conversation-spill"];

/// Where Strata keeps its own state for Pumas. Strata runs here as an
/// embedded host, as its desktop app does: its settings, profiles and
/// prepared model files are Pumas's, and nothing another Strata install
/// keeps in the user's own folders is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrataHome {
    root: PathBuf,
}

impl StrataHome {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Strata's own state for the model prepared in `data_dir`: every Strata
    /// process of that model (scan, setup, server) runs with it.
    pub fn for_model(data_dir: &Path) -> Self {
        Self::new(data_dir.join(MODEL_STATE_DIR))
    }

    /// The folder Strata prepares one model's files in for one GPU. Each
    /// has its own: Strata names prepared files after the build, so two
    /// models of the same build would otherwise overwrite each other's, and
    /// setup plans memory for the card the server will use.
    pub fn model_data_dir(&self, package: &Path, device: Option<&str>) -> PathBuf {
        let mut identity = package.as_os_str().as_encoded_bytes().to_vec();
        if let Some(device) = device {
            identity.push(0);
            identity.extend_from_slice(device.as_bytes());
        }
        let digest = crate::sha256::Sha256Digest::of(&identity).to_string();
        self.root.join("models").join(&digest[..32])
    }

    /// The environment of a Strata process that only reads: the scan, the
    /// server and the engine installs. Strata refuses any download or
    /// install step in it.
    pub fn environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let mut environment = self.private_environment(version_dir);
        environment.push(("STRATA_NO_ACQUIRE".into(), "1".into()));
        environment
    }

    /// [`Self::environment`] for a step of the model prepared in `data_dir`
    /// (the scan and the server): with that model's install folder, as
    /// setup has it, rather than one Strata would look for elsewhere.
    pub fn model_environment(&self, version_dir: &Path, data_dir: &Path) -> Vec<(String, String)> {
        let mut environment = self.environment(version_dir);
        environment.push((
            "STRATA_INSTALL_DIR".into(),
            data_dir.join(INSTALL_DIR).to_string_lossy().into_owned(),
        ));
        environment
    }

    /// The environment of Strata's setup, which prepares a model's files.
    /// Setup runs its bundled preparation tools as install steps, which
    /// `STRATA_NO_ACQUIRE` refuses, so it is not set here. Pumas owns every
    /// download instead: setup's network goes through a proxy on a host that
    /// never resolves (RFC 6761 `.invalid`), so any fetch fails at once and
    /// setup carries on as offline. Strata reaches the network only through
    /// Python's urllib, which honors these variables.
    pub fn preparation_environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let mut environment = self.private_environment(version_dir);
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            environment.push((name.into(), OFFLINE_PROXY.into()));
        }
        // An inherited exception list must not let a host past the proxy.
        environment.push(("NO_PROXY".into(), String::new()));
        environment.push(("no_proxy".into(), String::new()));
        environment
    }

    fn private_environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let path = |path: PathBuf| path.to_string_lossy().into_owned();
        let home = |name: &str| path(self.root.join("home").join(name));
        let mut environment = vec![
            ("PYTHONNOUSERSITE".into(), "1".into()),
            ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
            // The installed version runs, not a newer Control it would hand
            // over to.
            ("STRATA_NO_HANDOVER".into(), "1".into()),
            (
                "STRATA_COMPONENTS_DIR".into(),
                path(version_dir.join(COMPONENTS_DIR)),
            ),
            (
                "STRATA_SETTINGS_FILE".into(),
                path(self.root.join("settings.json")),
            ),
            // Strata keeps its profiles here and its saved tuning (presets)
            // beside them, so tuning saved by another Strata install never
            // changes a launch.
            ("STRATA_PROFILE_DIR".into(), home("profiles")),
            ("XDG_CONFIG_HOME".into(), home("config")),
            ("XDG_DATA_HOME".into(), home("data")),
            ("XDG_STATE_HOME".into(), home("state")),
            ("XDG_CACHE_HOME".into(), home("cache")),
        ];
        if cfg!(windows) {
            // Strata keeps its per-user state in %APPDATA%\Strata and
            // %LOCALAPPDATA%\Strata on Windows (`strata_control/paths.py`),
            // and its launcher runs Python in UTF-8 mode (`bin/strata.cmd`).
            environment.extend([
                ("APPDATA".into(), home("appdata")),
                ("LOCALAPPDATA".into(), home("localappdata")),
                ("PYTHONUTF8".into(), "1".into()),
            ]);
        }
        environment
    }
}

/// The proxy of Strata's setup: a host that never resolves, so setup has no
/// network.
pub const OFFLINE_PROXY: &str = "http://strata-offline.invalid:9";

/// The GPU a Strata launch runs on, as nvidia-smi numbers it (PCI bus
/// order): the profile's own device when the profile pins one (a serve
/// request's placement must match its profile's). Setup is told this card ([`gpu_args`]) and
/// plans memory for it; Strata's server runs its engine on the card the run
/// configuration names.
pub fn launch_device(profile: &crate::models::RuntimeDeviceSettings) -> Option<String> {
    use crate::models::RuntimeDeviceMode;
    matches!(
        profile.mode,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice
    )
    .then(|| profile.device_id.clone())
    .flatten()
}

/// The server's view of `device`, numbered in PCI bus order as the driver's
/// tools and Pumas's GPU readings number them. Pumas's memory check of the
/// launch reads it; Strata's server sets its engine's own from the run
/// configuration, which [`planned_gpu`] has checked names the same card.
/// Pumas does not add it to the scan and setup, as Strata's own runner does
/// not: setup counts the cards with nvidia-smi, which does not follow it.
pub fn device_environment(device: Option<&str>) -> Vec<(String, String)> {
    device.map_or_else(Vec::new, |device| {
        vec![
            ("CUDA_VISIBLE_DEVICES".into(), device.to_owned()),
            ("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into()),
        ]
    })
}

/// Setup's options for the cards of `device`: `--gpu N` for one, `--gpus
/// N,M` for several, numbered as nvidia-smi numbers them. Without them setup
/// plans for the card with the most memory. A device Strata cannot name by
/// number (a UUID) is refused with the reason.
pub fn gpu_args(device: Option<&str>) -> Result<Vec<String>, String> {
    let Some(device) = device else {
        return Ok(Vec::new());
    };
    let cards: Option<Vec<u32>> = device
        .split(',')
        .map(|card| card.trim().parse().ok())
        .collect();
    if let Some(cards) = &cards {
        if let Some(twice) = cards
            .iter()
            .enumerate()
            .find_map(|(index, card)| cards[..index].contains(card).then_some(card))
        {
            return Err(format!(
                "device {device:?} names GPU {twice} more than once; Strata splits a model \
                 across different cards"
            ));
        }
    }
    match cards.as_deref() {
        Some([card]) => Ok(vec!["--gpu".into(), card.to_string()]),
        Some(cards) if cards.len() > 1 => Ok(vec![
            "--gpus".into(),
            cards
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ]),
        _ => Err(format!(
            "Strata names GPUs by nvidia-smi's number (0, 1, ...); device {device:?} is not \
             one such number or a comma-separated list of them"
        )),
    }
}

/// Check that setup planned for the cards of `device`: the server runs its
/// engine on the card the run configuration names (`gpu`, a number or a
/// list), so a plan for another card is refused rather than served there.
pub fn planned_gpu(run_config: &serde_json::Value, device: Option<&str>) -> Result<(), String> {
    let Some(device) = device else {
        return Ok(());
    };
    let mut wanted: Vec<u64> = device
        .split(',')
        .filter_map(|card| card.trim().parse().ok())
        .collect();
    let mut planned: Vec<u64> = match run_config.get("gpu") {
        Some(serde_json::Value::Number(card)) => card.as_u64().into_iter().collect(),
        Some(serde_json::Value::Array(cards)) => {
            cards.iter().filter_map(serde_json::Value::as_u64).collect()
        }
        // Strata's server also reads "0,2".
        Some(serde_json::Value::String(cards)) if !cards.trim().is_empty() => cards
            .split(',')
            .filter_map(|card| card.trim().parse().ok())
            .collect(),
        _ => {
            return Err(format!(
                "Strata's run configuration names no GPU, so Pumas cannot check that it runs on \
                 GPU {device}"
            ))
        }
    };
    wanted.sort_unstable();
    planned.sort_unstable();
    if wanted == planned {
        Ok(())
    } else {
        Err(format!(
            "Strata planned for GPU {}, not the requested GPU {device}",
            planned
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ))
    }
}

/// What `strata scan` reports. Members this version does not use are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanReport {
    #[serde(default, rename = "use")]
    pub chosen: Option<ScanUse>,
    #[serde(default)]
    pub builds: Vec<ScanBuild>,
    /// Every model file the scan read, with its place in a split set.
    #[serde(default)]
    pub files: Vec<ScanFile>,
    #[serde(default)]
    pub problems: Vec<serde_json::Value>,
    /// Folders below the scanned one that hold model files, when the scan
    /// could not tell which to use.
    #[serde(default)]
    pub choices: Vec<serde_json::Value>,
    /// The folder whose files the scan read (a subfolder when the scanned
    /// folder held none of its own).
    #[serde(default)]
    pub folder: Option<PathBuf>,
}

/// One model file the scan read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanFile {
    pub path: PathBuf,
    #[serde(default)]
    pub split: Option<ScanSplit>,
}

/// A file's place in a split set, from its own header (`no` counts from 0).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanSplit {
    /// Missing when a header gives the set's size but not the file's place.
    #[serde(default)]
    pub no: Option<u64>,
}

/// One file of a build, with the role the scan gave it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanBuildFile {
    pub role: String,
    pub path: PathBuf,
}

/// The build `strata scan` would install from the scanned folder.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanUse {
    pub family: String,
    pub model: String,
    pub gguf_dir: PathBuf,
    #[serde(default)]
    pub files: BTreeMap<String, PathBuf>,
}

/// Whether setup takes the chosen build's files by role (`--gguf-file`):
/// only Qwen4's split GGUF builds, whose scan roles are `shard1` and
/// `shard2`. Setup finds every other build's files in its folder.
pub fn takes_files_by_role(chosen: &ScanUse) -> bool {
    chosen.files.contains_key("shard1")
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanBuild {
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub can_start: bool,
    /// A build Strata has no pin for (a fine-tune), which setup installs as
    /// a custom build of the named model.
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub files: Vec<ScanBuildFile>,
    #[serde(default)]
    pub missing: Vec<serde_json::Value>,
}

impl ScanReport {
    /// The report with `use` naming a build that the declared slots
    /// complete, when the scanned folder alone has none Strata can start: a
    /// build whose every required missing file has a role the model
    /// declares (a shared second shard kept in another package). The first
    /// such build is taken, as Strata takes the first that can start.
    pub fn completed_by(mut self, declared: &[&str], folder: &Path) -> Self {
        if self.chosen.is_some() {
            return self;
        }
        let completed = self.builds.iter().position(|build| {
            !build.can_start
                && !build.missing.is_empty()
                && build.family.is_some()
                && build.model.is_some()
                && build.missing.iter().all(|missing| {
                    missing.get("optional").and_then(serde_json::Value::as_bool) == Some(true)
                        || missing
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|role| declared.contains(&role))
                })
        });
        if let Some(index) = completed {
            let build = &mut self.builds[index];
            build.can_start = true;
            build.missing.clear();
            self.chosen = Some(ScanUse {
                family: build.family.clone().unwrap_or_default(),
                model: build.model.clone().unwrap_or_default(),
                gguf_dir: self.folder.clone().unwrap_or_else(|| folder.to_path_buf()),
                files: build
                    .files
                    .iter()
                    .map(|file| (file.role.clone(), file.path.clone()))
                    .collect(),
            });
        }
        self
    }

    /// The vision projector the chosen build has in its folder, if any.
    pub fn chosen_reader(&self) -> Option<&Path> {
        build_reader(self.chosen_build()?)
    }

    /// The first model file of `build`: its `shard1`, else the file whose
    /// header puts it first in its split set, else the first listed.
    pub fn build_first_shard(&self, build: &ScanBuild) -> Option<PathBuf> {
        let split_no = |path: &Path| {
            self.files
                .iter()
                .find(|file| file.path == path)
                .and_then(|file| file.split.as_ref())
                .and_then(|split| split.no)
                .unwrap_or(u64::MAX)
        };
        build
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.role == "shard1" || file.role == "model")
            .min_by_key(|(index, file)| (file.role != "shard1", split_no(&file.path), *index))
            .map(|(_, file)| file.path.clone())
    }

    /// The build `use` names, picked as Strata picks it: the first that can
    /// start.
    pub fn chosen_build(&self) -> Option<&ScanBuild> {
        let chosen = self.chosen.as_ref()?;
        self.builds.iter().find(|build| {
            build.can_start
                && build.family.as_deref() == Some(chosen.family.as_str())
                && build.model.as_deref() == Some(chosen.model.as_str())
        })
    }

    /// The chosen build's first model file. `use.files` keeps one file per
    /// role, so a build whose shards all have the role `model` names only one
    /// of them there; the build's own list names them all, and each file's
    /// header says which shard it is.
    pub fn first_shard(&self) -> Option<PathBuf> {
        let chosen = self.chosen.as_ref()?;
        self.chosen_build()
            .and_then(|build| self.build_first_shard(build))
            .or_else(|| {
                chosen
                    .files
                    .get("shard1")
                    .or_else(|| chosen.files.get("model"))
                    .cloned()
            })
    }

    /// Why Strata found nothing it can start in the scanned folder.
    pub fn refusal(&self, folder: &Path) -> String {
        let describe = |value: &serde_json::Value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other
                .get("message")
                .or_else(|| other.get("name"))
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| other.to_string(), str::to_owned),
        };
        let mut reasons: Vec<String> = self.problems.iter().map(describe).collect();
        if !self.choices.is_empty() {
            reasons.push(format!(
                "model files are in several folders ({}); declare the first shard to pick one",
                self.choices
                    .iter()
                    .map(describe)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for build in &self.builds {
            if !build.can_start && build.missing.is_empty() {
                reasons.push(format!(
                    "{} is a set of files Strata recognizes but its setup cannot start as they \
                     are (Strata's app offers it as a custom build)",
                    build.title.as_deref().unwrap_or("a build")
                ));
            } else if !build.missing.is_empty() {
                reasons.push(format!(
                    "{} is missing {}",
                    build.title.as_deref().unwrap_or("a build"),
                    build
                        .missing
                        .iter()
                        .map(describe)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        let detail = if reasons.is_empty() {
            "it recognizes no model it runs there".to_string()
        } else {
            reasons.join("; ")
        };
        format!(
            "Strata cannot serve the files in {}: {detail}",
            folder.display()
        )
    }
}

/// One line of setup's JSONL output.
#[derive(Debug, Clone, Deserialize)]
struct SetupEvent {
    event: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    run_config: Option<PathBuf>,
    #[serde(default)]
    exit_code: Option<i64>,
}

/// What setup's output says: the run configuration it wrote, or why it
/// stopped. The output is read a line at a time, however long setup's
/// progress grew; only its error and done events are kept.
pub fn setup_outcome(output: impl std::io::BufRead) -> Result<PathBuf, String> {
    let mut failure = None;
    let mut done = None;
    for line in output.split(b'\n') {
        let line = line.map_err(|error| format!("setup's output could not be read: {error}"))?;
        let Ok(event) = serde_json::from_slice::<SetupEvent>(&line) else {
            continue;
        };
        match event.event.as_str() {
            // Setup reports some errors it then recovers from (a missing
            // optional file): only an error after its last other event is
            // why it stopped.
            "error" => {
                failure = Some(match (event.message, event.hint) {
                    (Some(message), Some(hint)) => format!("{message}. {hint}"),
                    (Some(message), None) => message,
                    (None, Some(hint)) => hint,
                    (None, None) => "setup reported an error".into(),
                });
            }
            "done" => done = Some((event.exit_code.unwrap_or(0), event.run_config)),
            _ => failure = None,
        }
    }
    match (done, failure) {
        (Some((0, Some(config))), _) => Ok(config),
        (_, Some(failure)) => Err(failure),
        (Some((0, None)), None) => Err("setup finished without naming a run configuration".into()),
        (Some((code, _)), None) => Err(format!("setup stopped with exit code {code}")),
        (None, None) => Err("setup stopped without reporting its result".into()),
    }
}

/// The run configuration Pumas serves from: setup's own, with the library's
/// model id added to its aliases, the engine log, and sleep never blocked.
/// Its `model_name` stays setup's: Strata's server reads it to tell which
/// build it runs (whether it keeps pictures, its drafting), and answers to an
/// alias as to that name. The context is
/// setup's to plan (`--context`), never edited here: setup fits it to the
/// build and the GPU and writes it in the engine's own spelling.
pub fn serving_config(
    mut config: serde_json::Value,
    model_name: &str,
    engine_log: &Path,
) -> Result<serde_json::Value, String> {
    let object = config
        .as_object_mut()
        .ok_or("the run configuration Strata wrote is not a JSON object")?;
    let mut aliases: Vec<serde_json::Value> = match object.remove("aliases") {
        Some(serde_json::Value::Array(aliases)) => aliases,
        Some(serde_json::Value::String(aliases)) => aliases
            .split(',')
            .map(|alias| alias.trim().into())
            .collect(),
        _ => Vec::new(),
    };
    if !aliases.iter().any(|alias| alias == model_name) {
        aliases.push(model_name.into());
    }
    object.insert("aliases".into(), aliases.into());
    object.insert(
        "log".into(),
        engine_log.to_string_lossy().into_owned().into(),
    );
    object.insert("prevent_sleep".into(), false.into());
    Ok(config)
}

/// Roles of the scan's choice that are not passed on by themselves: the
/// vision projector is used only when the model declares it (Strata would
/// otherwise fetch one), and setup builds the draft layer itself (off,
/// [`setup_args`]), so a draft file the scan found is not named.
const DECLARED_ONLY_ROLES: [&str; 2] = ["mmproj", "mtp"];

/// The roles and files of a launch: what the scan chose, without the
/// vision projector unless declared and without a draft file, with the
/// declared slots in place of the scan's choice for their roles.
pub fn model_files(
    scanned: &BTreeMap<String, PathBuf>,
    declared: &[crate::model_library::components::ResolvedComponent],
) -> BTreeMap<String, PathBuf> {
    let mut files: BTreeMap<String, PathBuf> = scanned
        .iter()
        .filter(|(role, _)| !DECLARED_ONLY_ROLES.contains(&role.as_str()))
        .map(|(role, file)| (role.clone(), file.clone()))
        .collect();
    for component in declared {
        files.insert(component.slot.clone(), component.path.clone());
    }
    files
}

/// A build Strata has no pin for, installed as a custom build: the name
/// setup shows for it and the first shard of its file set.
#[derive(Debug, Clone, Copy)]
pub struct CustomBuild<'a> {
    pub label: &'a str,
    pub first_shard: &'a Path,
}

/// Setup's arguments for one model, after `setup.py --setup`: install it
/// offline on `cards` ([`gpu_args`]), start nothing. Setup finds a build's
/// files in `--gguf-dir`; the roles it also takes by name (`--gguf-file`,
/// Strata's component slots) are passed as well, so files the scan found by
/// content under other names are used.
pub fn setup_args(
    chosen: &ScanUse,
    files: &BTreeMap<String, PathBuf>,
    data_dir: &Path,
    context: Option<u32>,
    cards: &[String],
    custom: Option<CustomBuild<'_>>,
) -> Vec<String> {
    let path = |path: &Path| path.to_string_lossy().into_owned();
    let mut args = vec![
        "--family".into(),
        chosen.family.clone(),
        "--model".into(),
        chosen.model.clone(),
        "--gguf-dir".into(),
        path(custom.map_or(chosen.gguf_dir.as_path(), |custom| custom.first_shard)),
    ];
    let by_role = takes_files_by_role(chosen);
    let named = files.iter().filter(|(role, _)| {
        by_role
            && super::COMPONENT_SLOTS
                .iter()
                .any(|slot| slot.id == role.as_str())
    });
    for (role, file) in named {
        args.push("--gguf-file".into());
        args.push(format!("{role}={}", path(file)));
    }
    // A build Strata has no pin for is installed as a custom build of the
    // model, as Strata's own runner installs it.
    if let Some(custom) = custom {
        args.extend(["--custom-label".into(), custom.label.to_owned()]);
    }
    args.extend(cards.iter().cloned());
    if let Some(context) = context {
        // Setup plans memory for it and fits it to the build's maximum.
        args.extend(["--context".into(), context.to_string()]);
    }
    args.extend([
        "--data-dir".into(),
        path(data_dir),
        "--vision".into(),
        if files.contains_key("mmproj") {
            "yes"
        } else {
            "no"
        }
        .into(),
        // The draft layer: setup builds it, from tensors it fetches from
        // Hugging Face for most builds, and with `auto` it tries that fetch
        // even when the model's files are there. Pumas owns model downloads,
        // so it is off.
        "--mtp".into(),
        "off".into(),
        "--yes".into(),
        "--no-start".into(),
        "--output".into(),
        "jsonl".into(),
    ]);
    args
}

/// Why the Strata server of the profile whose runtime directory is
/// `runtime_dir` stopped, from the last line of the engine's log or else the
/// server's.
pub fn stop_reason(runtime_dir: &Path) -> Option<String> {
    [ENGINE_LOG_FILE, SERVER_LOG_FILE]
        .iter()
        .find_map(|name| last_line(&log_tail(&runtime_dir.join(name)).ok()?))
}

/// The end of a log: enough for its last lines, however long it grew.
fn log_tail(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 16 * 1024;
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TAIL_BYTES)))?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail)?;
    Ok(tail)
}

type PrepareLocks =
    std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>;

static PREPARE_LOCKS: std::sync::LazyLock<PrepareLocks> =
    std::sync::LazyLock::new(Default::default);

/// One lock per model data folder: one serve prepares a model's folder at a
/// time; another serve of it is refused while it is held.
pub(super) fn prepare_lock(data_dir: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut locks = PREPARE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
    locks.entry(data_dir.to_path_buf()).or_default().clone()
}

/// Whether anything holds the lock of `data_dir` (or is about to take it):
/// a serve preparing or launching from it, or a removal. Read without
/// taking the lock, so asking never refuses a serve.
pub(super) fn prepare_lock_in_use(data_dir: &Path) -> bool {
    PREPARE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(data_dir)
        .is_some_and(|lock| std::sync::Arc::strong_count(lock) > 1)
}

/// The record a model's prepared folder keeps of the package it serves.
pub const MODEL_SOURCE_FILE: &str = "pumas-source.json";

/// The library's database, in its root: a library root without it is not
/// mounted or not a library, and says nothing about which models are gone.
const LIBRARY_DATABASE: &str = "models.db";

/// Whether the library that holds `package` is there to say it is gone:
/// the current library, or one it was moved from whose database is still at
/// its old place. A package of a library that is not mounted proves nothing.
fn package_library_mounted(package: &Path, library_root: &Path) -> bool {
    package.starts_with(library_root)
        || package
            .ancestors()
            .skip(1)
            .any(|root| root.join(LIBRARY_DATABASE).is_file())
}

/// Whether the prepared folder at `path` belongs to a model that is still
/// there (or whose library is not there to say it is gone). `library_id` is
/// the id of the library at `library_root`, when it has one.
fn model_data_current(
    home: &StrataHome,
    library_root: &Path,
    library_id: Option<&str>,
    path: &Path,
) -> bool {
    let Some(record) = std::fs::read(path.join(MODEL_SOURCE_FILE))
        .ok()
        .and_then(|record| serde_json::from_slice::<ModelSourceRecord>(&record).ok())
    else {
        return false;
    };
    if home.model_data_dir(&record.package, record.device.as_deref()) != path {
        return false;
    }
    if record.package.is_dir() {
        return true;
    }
    // A model this library now holds at another place (this library was
    // moved, and the old place is gone) is served from a folder of its own.
    // Only the same library says so: another library holding a model of
    // the same id may be on a drive that is away.
    let moved = library_id.is_some_and(|id| record.library_id.as_deref() == Some(id))
        && record.model_id.as_deref().is_some_and(|model_id| {
            let now = library_root.join(model_id);
            now != record.package && now.is_dir()
        });
    !moved && !package_library_mounted(&record.package, library_root)
}

/// Remove the prepared folders of models whose package is gone from the
/// library at `library_root` (or from another library that is mounted, or
/// that this same library, by its id, now holds at another place), and
/// folders without a
/// record. Nothing is removed while that library is not there (an
/// unmounted drive), and a folder of a model in another library is kept.
/// A folder a launch is preparing is left alone: only a folder to remove is
/// locked, and checked again under its lock, so no launch can start
/// preparing it meanwhile, and a serve of a model that is there is never
/// refused for it. Each serve prunes, so prepared files (tens of GB)
/// outlive their model until the next Strata serve.
pub fn prune_model_data(home: &StrataHome, library_root: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !library_root.join(LIBRARY_DATABASE).is_file() {
        return Ok(Vec::new());
    }
    let models = home.root.join("models");
    let entries = match std::fs::read_dir(&models) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let library_id = crate::model_library::library_id_at(library_root).map(|id| id.to_string());
    let library_id = library_id.as_deref();
    let mut removed = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if model_data_current(home, library_root, library_id, &path) {
            continue;
        }
        let lock = prepare_lock(&path);
        let Ok(_removing) = lock.try_lock() else {
            continue;
        };
        // A launch may have prepared it since it was read.
        if model_data_current(home, library_root, library_id, &path) {
            continue;
        }
        let removal = if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removal {
            Ok(()) => removed.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // One folder that cannot be removed does not keep the others.
            Err(error) => tracing::warn!(
                %error,
                folder = %path.display(),
                "Could not remove Strata's prepared files of a model that is gone"
            ),
        }
    }
    Ok(removed)
}

/// What a model's prepared folder records: the package it serves, the GPU
/// it is prepared for, the model files its contents were derived from (the
/// source digest), and once setup has finished, what it prepared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelSourceRecord {
    pub package: PathBuf,
    /// The model's id in its library, and that library's id, to tell a
    /// model whose library was moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared: Option<PreparedRecord>,
}

/// One finished preparation: the plan it was made for (version and context,
/// as a digest), the model's first shard, and the files setup prepared (by
/// path in the folder and size), which must all still be there to reuse it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PreparedRecord {
    pub plan: String,
    pub shard1: PathBuf,
    pub files: Vec<(PathBuf, u64)>,
    /// Setup's arguments: a preparation is reused only while the same scan
    /// and declarations would run setup the same way.
    #[serde(default)]
    pub args: Vec<String>,
}

/// A library model, by its id and its library's id (when the library has
/// one).
#[derive(Debug, Clone)]
pub(super) struct LibraryModel {
    pub model_id: String,
    pub library_id: Option<String>,
}

/// Record in a model's prepared folder what it serves and holds.
pub(super) fn record_model_source(
    data_dir: &Path,
    package: &Path,
    model: Option<&LibraryModel>,
    device: Option<&str>,
    source: Option<&str>,
    prepared: Option<PreparedRecord>,
) -> crate::Result<()> {
    std::fs::create_dir_all(data_dir)
        .map_err(|error| crate::PumasError::io_with_path(error, data_dir))?;
    let record = data_dir.join(MODEL_SOURCE_FILE);
    let value = ModelSourceRecord {
        package: package.to_path_buf(),
        model_id: model.map(|model| model.model_id.clone()),
        library_id: model.and_then(|model| model.library_id.clone()),
        device: device.map(str::to_owned),
        source: source.map(str::to_owned),
        prepared,
    };
    crate::metadata::atomic_write_json(&record, &value, false)
}

/// Empty a model's prepared folder. Strata's setup keeps a build's prepared
/// files while they exist, without checking the model files they were made
/// from, so files derived from changed model files are removed before it
/// prepares again.
pub(super) fn clear_model_data(data_dir: &Path, keep: &[&str]) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if keep.iter().any(|kept| entry.file_name() == *kept) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// The files setup prepared in a model's folder, by path in the folder and
/// size: everything in its subfolders except what the server writes while
/// it runs. Pumas's own files and the logs sit at the top of the folder.
pub(super) fn prepared_files(data_dir: &Path) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(data_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_dir() || NOT_PREPARED_DIRS.iter().any(|dir| name == *dir) {
            continue;
        }
        for file in walkdir::WalkDir::new(entry.path()).follow_links(false) {
            let file = file.map_err(std::io::Error::other)?;
            if file.file_type().is_file() {
                let relative = file
                    .path()
                    .strip_prefix(data_dir)
                    .map_err(std::io::Error::other)?
                    .to_path_buf();
                files.push((
                    relative,
                    file.metadata().map_err(std::io::Error::other)?.len(),
                ));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Whether every file a preparation recorded is still in the folder at its
/// recorded size. A build whose setup prepares no files of its own has an
/// empty list, and needs only its run configuration.
pub(super) fn prepared_files_intact(data_dir: &Path, files: &[(PathBuf, u64)]) -> bool {
    files.iter().all(|(file, size)| {
        std::fs::metadata(data_dir.join(file))
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *size)
    })
}

fn read_model_source(data_dir: &Path) -> Option<ModelSourceRecord> {
    serde_json::from_slice(&std::fs::read(data_dir.join(MODEL_SOURCE_FILE)).ok()?).ok()
}

/// A digest of the model files a preparation is derived from: the model
/// files (GGUF and `.strata`) in the scanned folder, as Strata's scan lists
/// them (in the folder itself, or in the folders below it when it holds
/// none, where the scan then looks), and the declared shards, each by path,
/// size and the content of its ends (as Strata identifies a source file).
/// Other files, such as the library's own metadata, do not count, nor does a
/// declared vision projector, which the server reads as it is (setup's
/// arguments name it, so another one runs setup again in place). When the
/// digest changes, what was prepared from the old files is removed and the
/// model is prepared again.
pub(super) fn source_inputs(
    folder: &Path,
    declared: &[crate::model_library::components::ResolvedComponent],
) -> std::io::Result<String> {
    // By its real path, so naming the same files through a declaration (a
    // placed payload, which resolves to its volume) is the same input.
    let folder = &folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    let mut identity = Identity::default();
    identity.field(folder.as_os_str().as_encoded_bytes());
    let model_file = |path: &Path| {
        path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("gguf") || extension.eq_ignore_ascii_case("strata")
        }) && path.is_file()
    };
    // Strata looks below the folder only when it holds none of the files
    // its scan lists (GGUF, `.strata` and safetensors).
    let listed = |path: &Path| {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        [".gguf", ".strata", ".safetensors"]
            .iter()
            .any(|extension| name.ends_with(extension))
    };
    let mut listing = Vec::new();
    let mut lists_any = false;
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        lists_any |= listed(&path);
        if model_file(&path) {
            listing.push(path);
        }
    }
    if !lists_any {
        for entry in walkdir::WalkDir::new(folder).min_depth(2) {
            let path = entry.map_err(std::io::Error::other)?.into_path();
            if model_file(&path) {
                listing.push(path);
            }
        }
    }
    listing.sort();
    for path in &listing {
        identity.file(path)?;
    }
    for component in declared
        .iter()
        .filter(|component| component.slot != "mmproj")
    {
        identity.field(component.slot.as_bytes());
        identity.file(&component.path)?;
    }
    Ok(identity.digest())
}

/// A digest of what setup plans a preparation for, besides the GPU (which
/// has a folder of its own): the version, by its folder and its install
/// record (`record`, which names the feed and the engine packages installed,
/// so a reinstall of the same tag with other engines counts), and the context
/// asked for. When it changes, setup runs again in the folder and keeps what
/// it can.
pub(super) fn plan_inputs(version_dir: &Path, record: &[u8], context: Option<u32>) -> String {
    let mut identity = Identity::default();
    identity.field(version_dir.as_os_str().as_encoded_bytes());
    identity.field(record);
    identity.field(&context.map_or(0, u64::from).to_le_bytes());
    identity.digest()
}

/// Fields written with their lengths, so no two inputs read alike.
#[derive(Default)]
struct Identity(Vec<u8>);

impl Identity {
    fn field(&mut self, bytes: &[u8]) {
        self.0
            .extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        self.0.extend_from_slice(bytes);
    }

    /// A model file by path, size and the content of its first and last
    /// MiB, as Strata identifies a source file: a copy or a touched
    /// modification time is the same file, rewritten content is not.
    fn file(&mut self, path: &Path) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        const END: u64 = 1024 * 1024;
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        let mut ends = Vec::new();
        file.by_ref().take(END).read_to_end(&mut ends)?;
        if length > 2 * END {
            file.seek(SeekFrom::Start(length - END))?;
            file.take(END).read_to_end(&mut ends)?;
        }
        self.field(path.as_os_str().as_encoded_bytes());
        self.field(&length.to_le_bytes());
        self.field(
            crate::sha256::Sha256Digest::of(&ends)
                .to_string()
                .as_bytes(),
        );
        Ok(())
    }

    fn digest(&self) -> String {
        crate::sha256::Sha256Digest::of(&self.0).to_string()
    }
}

/// A path Strata receives as an argument. Strata takes text, so a path that
/// is not UTF-8 is refused rather than passed altered.
pub(super) fn argument_path(path: &Path) -> crate::Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| crate::PumasError::InvalidParams {
            message: format!(
                "Strata cannot read {}: its path is not valid UTF-8",
                path.display()
            ),
        })
}

/// A model's preparation lock, held until every Strata step of the
/// preparation has ended, including one its cancelled launch is still
/// stopping.
pub(super) type PreparationGuard = std::sync::Arc<tokio::sync::OwnedMutexGuard<()>>;

/// Run one Strata command of an installed version to completion as an owned
/// child, with its output in `output` and its diagnostics in `log`. The child
/// ends with Pumas and with the launch that asked for it; `hold` (the
/// preparation's lock and its record in the version's folder) is released
/// only once the child is gone.
pub(super) async fn run_strata(
    version_dir: &Path,
    program: &Path,
    environment: Vec<(String, String)>,
    args: Vec<String>,
    output: &Path,
    log: &Path,
    hold: impl Send + 'static,
) -> crate::Result<std::process::ExitStatus> {
    let launcher = program.to_path_buf();
    for file in [output, log] {
        if let Some(parent) = file.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| crate::PumasError::io_with_path(error, parent))?;
        }
    }
    let stdout = std::fs::File::create(output)
        .map_err(|error| crate::PumasError::io_with_path(error, output))?;
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|error| crate::PumasError::io_with_path(error, log))?;
    let mut command = std::process::Command::new(&launcher);
    crate::platform::child_environment::apply_owned_child_environment(&mut command);
    // Another Python's settings must not reach Control's private Python.
    for name in ["PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV"] {
        command.env_remove(name);
    }
    command
        .args(&args)
        .envs(environment)
        .current_dir(version_dir)
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct CancelOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _cancel_on_drop = CancelOnDrop(cancelled.clone());
    let status = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<std::process::ExitStatus>> {
            use crate::platform::managed_child::{ManagedChild, ManagedChildCustodySlot};
            let _held_until_the_child_is_gone = hold;
            let mut child =
                ManagedChild::spawn_bound_to_thread(&mut command, ManagedChildCustodySlot::new())?;
            loop {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    child.terminate_and_drain(std::time::Duration::from_secs(10))?;
                    return Ok(None);
                }
                if let Some(status) = child.observe_exit()? {
                    child.terminate_and_drain(std::time::Duration::from_secs(10))?;
                    return Ok(Some(status));
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        },
    )
    .await
    .map_err(|error| crate::PumasError::Other(format!("Strata's supervisor failed: {error}")))?
    .map_err(|error| crate::PumasError::io_with_path(error, &launcher))?
    .ok_or_else(|| {
        crate::PumasError::Other("Strata's step was cancelled with its launch".into())
    })?;
    Ok(status)
}

/// Read a Strata step's output file with `read` on a blocking thread.
async fn read_output<T: Send + 'static>(
    output: PathBuf,
    read: impl FnOnce(std::io::BufReader<std::fs::File>) -> T + Send + 'static,
) -> crate::Result<T> {
    tokio::task::spawn_blocking(move || {
        std::fs::File::open(&output)
            .map(|file| read(std::io::BufReader::new(file)))
            .map_err(|error| crate::PumasError::io_with_path(error, &output))
    })
    .await
    .map_err(|error| crate::PumasError::Other(format!("reading Strata's output failed: {error}")))?
}

/// The library's view of a model to serve, read at each launch.
pub struct ModelSource {
    pub library_root: PathBuf,
    pub model_id: String,
    /// The library's primary file of the model, when it has one.
    pub primary_file: Option<PathBuf>,
    pub components: Option<crate::model_library::components::ModelComponents>,
    /// The payload folders of the library's volumes that are online, which
    /// declared files placed on another volume resolve into.
    pub payload_roots: Vec<PathBuf>,
}

/// A model Strata has prepared: its first shard, setup's run configuration
/// (read under the preparation's lock), its prepared folder, and, from a
/// serve's preparation, the model's lock, kept for its launch.
#[derive(Debug)]
pub struct PreparedModel {
    pub shard1: PathBuf,
    pub run_config: serde_json::Value,
    pub data_dir: PathBuf,
    pub reservation: Option<PreparedReservation>,
}

/// Model folders whose lock a serve keeps from its preparation through its
/// launch.
static RESERVED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>> =
    std::sync::LazyLock::new(Default::default);

static NEXT_RESERVATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

tokio::task_local! {
    /// The reservation of the serve whose launch this task runs
    /// ([`PreparedReservation::scope`]).
    static SERVING: u64;
}

/// Whether `data_dir` is reserved by the serve this task's launch belongs
/// to. Another launch of the same folder is not let through.
fn reserved(data_dir: &Path) -> bool {
    let Ok(serving) = SERVING.try_with(|token| *token) else {
        return false;
    };
    RESERVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(data_dir)
        == Some(&serving)
}

/// A serve's hold on its prepared model folder, from its preparation through
/// its launch: no other serve prepares that folder again in between, and the
/// launch under the lease reuses it without waiting for the lock. Keep it
/// until the launch has returned.
#[derive(Debug)]
pub struct PreparedReservation {
    data_dir: PathBuf,
    token: u64,
    _guard: PreparationGuard,
}

impl PreparedReservation {
    fn new(data_dir: PathBuf, guard: PreparationGuard) -> Self {
        let token = NEXT_RESERVATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        RESERVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(data_dir.clone(), token);
        Self {
            data_dir,
            token,
            _guard: guard,
        }
    }

    /// Run this serve's launch: under it, the launch reads the reserved
    /// folder without its lock. Any other launch finds the lock held.
    pub async fn scope<F: std::future::Future>(&self, launch: F) -> F::Output {
        SERVING.scope(self.token, launch).await
    }
}

impl Drop for PreparedReservation {
    // The folder leaves the set before its lock is released (the guard is
    // dropped after this body).
    fn drop(&mut self) {
        RESERVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.data_dir);
    }
}

/// What one preparation is for: the GPU the server will run on, as
/// nvidia-smi numbers it (setup plans memory for that card), and the context
/// asked for (setup plans for it and fits it to the build).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan<'a> {
    pub device: Option<&'a str>,
    pub context: Option<u32>,
}

/// Whether a call may run the scan and setup, or only reuse a finished
/// preparation. A launch under the runtime's lease only reuses: preparing
/// there would hold every lifecycle operation of the runtime for minutes.
/// Preparing runs Strata from the version's folder without the lease, so it
/// holds the version's [`PreparationRecord`], taken under the lease, which
/// keeps the version from being removed until every Strata step has ended.
#[derive(Debug, Clone)]
pub enum Preparation {
    Prepare(std::sync::Arc<PreparationRecord>),
    ReuseOnly,
}

/// A record, in an installed version's folder, that Pumas is preparing a
/// model with that version: a PID file of Pumas's own process, which the
/// version manager reads as a process running from the version and so
/// refuses to remove the version, with the reason, while it is there. Take
/// it under the runtime's lifecycle lease, after checking the version is
/// installed; it is removed when dropped. Strata's setup also keeps finish
/// marks of the model files it checked in the version's folder (`marks/`),
/// which go with the version.
#[derive(Debug)]
pub struct PreparationRecord {
    pid_file: PathBuf,
}

/// The name of a preparation record, before its process and sequence number.
const PREPARATION_RECORD_PREFIX: &str = "pumas-preparation-";

impl PreparationRecord {
    /// Blocking: it reads and writes small files in the version's folder.
    pub fn hold(version_dir: &Path) -> crate::Result<Self> {
        use crate::platform::process_identity as identity;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        // Records an earlier Pumas left when it stopped name a process that
        // is gone: they block nothing, and are removed here.
        if let Ok(entries) = std::fs::read_dir(version_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let ours = entry.file_name().to_str().is_some_and(|name| {
                    name.starts_with(PREPARATION_RECORD_PREFIX) && name.ends_with(".pid")
                });
                let gone = ours
                    && matches!(
                        identity::read_record(&path),
                        Ok(Some(identity::PidRecord::Verified(recorded)))
                            if matches!(identity::verify(&recorded), identity::IdentityCheck::Gone { .. })
                    );
                if gone {
                    let _ = identity::remove_record(&path);
                }
            }
        }
        let pid = std::process::id();
        let pid_file = version_dir.join(format!(
            "{PREPARATION_RECORD_PREFIX}{pid}-{}.pid",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        identity::capture(pid)
            .and_then(|own| identity::write_record(&pid_file, &own))
            .map_err(|error| crate::PumasError::io_with_path(error, &pid_file))?;
        Ok(Self { pid_file })
    }

    pub fn path(&self) -> &Path {
        &self.pid_file
    }
}

impl Drop for PreparationRecord {
    fn drop(&mut self) {
        if let Err(error) = crate::platform::process_identity::remove_record(&self.pid_file) {
            tracing::warn!(
                %error,
                record = %self.pid_file.display(),
                "Could not remove Strata's preparation record"
            );
        }
    }
}

/// Prepare one model with an installed version: find its files with
/// `strata scan`, then have setup prepare them and write its run
/// configuration. Each model is prepared in its own folder per GPU, under
/// its lock, with Strata's own state for it, the scan's and setup's output
/// and their log. A preparation whose model files and plan are unchanged is
/// reused; one whose plan changed is set up again in place; one whose model
/// files changed starts from an empty folder.
///
/// This holds no runtime lease: it can take minutes, and the version it runs
/// from is checked again when the server starts. A finished preparation
/// whose files were damaged or removed is cleared and made again: setup
/// trusts its own finish marks, not the files.
pub async fn prepare_model(
    version_dir: &Path,
    source: ModelSource,
    home: &StrataHome,
    plan: Plan<'_>,
    mode: Preparation,
) -> crate::Result<PreparedModel> {
    let invalid = |message: String| crate::PumasError::InvalidParams { message };
    let ModelSource {
        library_root,
        model_id,
        primary_file,
        components,
        payload_roots,
    } = source;
    let declared = match components {
        // Another runtime's slots say nothing about Strata's files, and
        // Strata needs no declaration: its scan finds them.
        Some(components) if components.runtime != COMPONENTS_RUNTIME => Vec::new(),
        Some(components) => {
            let root = library_root.clone();
            let own = model_id.clone();
            tokio::task::spawn_blocking(move || components.resolve(&root, &own, &payload_roots))
                .await
                .map_err(|error| {
                    crate::PumasError::Other(format!("component check failed: {error}"))
                })?
                .map_err(invalid)?
        }
        None => Vec::new(),
    };
    let device = plan.device;
    let cards = gpu_args(device).map_err(invalid)?;
    let package = library_root.join(&model_id);
    let model = LibraryModel {
        library_id: {
            let root = library_root.clone();
            tokio::task::spawn_blocking(move || crate::model_library::library_id_at(&root))
                .await
                .ok()
                .flatten()
                .map(|id| id.to_string())
        },
        model_id: model_id.clone(),
    };
    let target = scan_target(&declared, primary_file.as_deref(), &package);
    let folder = scan_folder(&target);
    let data_dir = home.model_data_dir(&package, device);
    // Strata takes paths as text: one that is not UTF-8 is refused here, not
    // passed altered.
    for path in [
        &package,
        &folder,
        &target,
        &data_dir,
        &version_dir.to_path_buf(),
    ]
    .into_iter()
    .chain(declared.iter().map(|component| &component.path))
    {
        argument_path(path)?;
    }
    let record = match &mode {
        Preparation::Prepare(record) => Some(record.clone()),
        Preparation::ReuseOnly => None,
    };
    if record.is_some() {
        let (pruning, library) = (home.clone(), library_root.clone());
        match tokio::task::spawn_blocking(move || prune_model_data(&pruning, &library)).await {
            Ok(Ok(removed)) if !removed.is_empty() => {
                tracing::info!(
                    ?removed,
                    "Removed Strata's prepared files of models that are gone"
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Could not prune Strata's prepared files"),
            Err(error) => tracing::warn!(%error, "Strata's prepared-files check failed"),
        }
    }

    let not_prepared = |why: &str| {
        invalid(format!(
            "{model_id} is not prepared for this Strata version and GPU ({why}); serve it to \
             prepare it"
        ))
    };
    // A serve keeps the lock from its preparation through its launch
    // ([`PreparedReservation`]), so its launch under the lease reads the
    // folder under that hold and never waits there. Any other holder may be
    // rewriting the folder.
    let lock = prepare_lock(&data_dir);
    let guard: Option<PreparationGuard> = match &mode {
        // A serve that finds another preparing or loading this model is
        // refused rather than left waiting through that load.
        Preparation::Prepare(_) => Some(std::sync::Arc::new(lock.try_lock_owned().map_err(
            |_| {
                invalid(format!(
                    "another serve of {model_id} on this GPU is preparing or loading it now; \
                     serve it again once that has finished"
                ))
            },
        )?)),
        Preparation::ReuseOnly if reserved(&data_dir) => None,
        Preparation::ReuseOnly => Some(std::sync::Arc::new(
            lock.try_lock_owned()
                .map_err(|_| not_prepared("another serve is preparing it now"))?,
        )),
    };
    let prepared_config = data_dir.join(PREPARED_CONFIG_FILE);
    let (source_digest, plan_digest, found, same_args) = {
        let (scanned, declared, data) = (folder.clone(), declared.clone(), data_dir.clone());
        let (version, context) = (version_dir.to_path_buf(), plan.context);
        let (cards, model, picked) = (cards.clone(), model_id.clone(), target.clone());
        tokio::task::spawn_blocking(move || {
            let source = source_inputs(&scanned, &declared)?;
            let installed = std::fs::read(version.join(super::RECORD))?;
            let plan = plan_inputs(&version, &installed, context);
            let found = read_model_source(&data).map(|record| {
                let intact = record.prepared.as_ref().is_none_or(|prepared| {
                    prepared.shard1.is_file() && prepared_files_intact(&data, &prepared.files)
                });
                (record, intact)
            });
            // The arguments setup would get now, from the scan it ran on
            // these model files.
            let same_args = found
                .as_ref()
                .and_then(|(record, _)| record.prepared.as_ref())
                .is_some_and(|prepared| {
                    std::fs::read(data.join(SCAN_OUTPUT_FILE))
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<ScanReport>(&bytes).ok())
                        .and_then(|report| {
                            setup_plan(
                                report, &declared, &picked, &scanned, &data, context, &cards,
                                &model,
                            )
                            .ok()
                        })
                        .is_some_and(|now| now.args == prepared.args)
                });
            Ok::<_, std::io::Error>((source, plan, found, same_args))
        })
        .await
        .map_err(|error| crate::PumasError::Other(format!("Strata's input check failed: {error}")))?
        .map_err(|error| crate::PumasError::io_with_path(error, &folder))?
    };
    let same_source = found
        .as_ref()
        .is_some_and(|(record, _)| record.source.as_deref() == Some(source_digest.as_str()));
    let intact = found.as_ref().is_none_or(|(_, intact)| *intact);
    let first_preparation = found.is_none();
    let reusable = found
        .and_then(|(record, _)| record.prepared)
        .filter(|prepared| same_source && intact && same_args && prepared.plan == plan_digest);
    let reusable_record = reusable.is_some();
    if let Some(prepared) = reusable {
        if let Ok(run_config) = read_run_config(&prepared_config).await {
            let reservation = guard
                .filter(|_| record.is_some())
                .map(|guard| PreparedReservation::new(data_dir.clone(), guard));
            return Ok(PreparedModel {
                shard1: prepared.shard1,
                run_config,
                data_dir,
                reservation,
            });
        }
    }
    let (Some(record), Some(guard)) = (record, guard) else {
        return Err(not_prepared(if reusable_record && same_source && intact {
            "its run configuration is missing or unreadable"
        } else if !same_source {
            "its model files changed since it was prepared"
        } else if !intact {
            "files of its preparation are missing or damaged"
        } else {
            "its preparation is missing or was for another version, context or declaration"
        }));
    };

    let install_dir = data_dir.join(INSTALL_DIR);
    tokio::fs::create_dir_all(&install_dir)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &install_dir))?;
    let prepare_log = data_dir.join(PREPARE_LOG_FILE);
    // Each preparation's log starts empty, so a refusal quotes this one.
    tokio::fs::File::create(&prepare_log)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &prepare_log))?;
    // A first preparation records its package now, so a failed one keeps
    // its log until its model is gone; a later one keeps its record until
    // the scan has given a build, so a refusal leaves its preparation
    // reusable.
    if first_preparation {
        record_model_source(&data_dir, &package, Some(&model), device, None, None)?;
    }
    let model_home = StrataHome::for_model(&data_dir);
    let hold = (guard.clone(), record);
    let install_dir_text = argument_path(&install_dir)?;
    let scan_output = data_dir.join(SCAN_PENDING_FILE);
    let status = run_strata(
        version_dir,
        &join_relative(version_dir, LAUNCHER),
        model_home.model_environment(version_dir, &data_dir),
        vec![
            "scan".into(),
            argument_path(&target)?,
            "--output".into(),
            "json".into(),
            "--no-pictures".into(),
            "--no-draft".into(),
        ],
        &scan_output,
        &prepare_log,
        hold.clone(),
    )
    .await?;
    let report: ScanReport = read_output(scan_output.clone(), serde_json::from_reader)
        .await?
        .map_err(|error| {
            invalid(format!(
                "strata scan ({status}) did not report its result ({error}).{} Its log is {}",
                log_reason(&prepare_log),
                prepare_log.display()
            ))
        })?;
    // Nothing prepared is removed before the scan has chosen a build Strata
    // can serve: a model whose files are away (a library drive that is not
    // there) is refused with its prepared files kept.
    let SetupPlan { shard1, args } = setup_plan(
        report,
        &declared,
        &target,
        &folder,
        &data_dir,
        plan.context,
        &cards,
        &model_id,
    )
    .map_err(invalid)?;
    // Changed model files, or a damaged preparation, which setup would keep
    // as finished: prepare from an empty folder, keeping this scan and log.
    if !same_source || !intact {
        let clearing = data_dir.clone();
        tokio::task::spawn_blocking(move || {
            clear_model_data(&clearing, &[SCAN_PENDING_FILE, PREPARE_LOG_FILE])
        })
        .await
        .map_err(|error| crate::PumasError::Other(format!("clearing failed: {error}")))?
        .map_err(|error| crate::PumasError::io_with_path(error, &data_dir))?;
        tokio::fs::create_dir_all(&install_dir)
            .await
            .map_err(|error| crate::PumasError::io_with_path(error, &install_dir))?;
    }
    let scan_kept = data_dir.join(SCAN_OUTPUT_FILE);
    tokio::fs::rename(&scan_output, &scan_kept)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &scan_kept))?;
    record_model_source(
        &data_dir,
        &package,
        Some(&model),
        device,
        Some(&source_digest),
        None,
    )?;
    // Setup is Control's installer, run as Strata's own app runner runs it
    // (and as `strata install` hands over to it): with Control's private
    // Python, in the version's folder, in Control mode, with the runner's
    // environment. Its install folder (`STRATA_INSTALL_DIR`) is the model's
    // own, so the preparation's run configuration, logs and prepared files
    // stay in the model's folder; only setup's finish marks of the model
    // files go into the version's (`marks/`). (`strata install` cannot be
    // given that folder: it reads the same variable as where to find
    // setup.py.)
    let mut setup_environment = model_home.preparation_environment(version_dir);
    setup_environment.extend([
        ("STRATA_CONTROL_INSTALL".to_string(), "1".to_string()),
        ("STRATA_INSTALL_DIR".to_string(), install_dir_text),
        // A missing engine stops setup rather than a warning before it
        // prepares tens of GB for a server that cannot load.
        ("STRATA_NEED_ENGINE".to_string(), "1".to_string()),
        ("PYTHONPATH".to_string(), argument_path(version_dir)?),
        ("PYTHONUNBUFFERED".to_string(), "1".to_string()),
        ("PYTHONIOENCODING".to_string(), "utf-8".to_string()),
        ("GGML_NO_BACKTRACE".to_string(), "1".to_string()),
    ]);
    let mut setup = vec![
        argument_path(&version_dir.join(SETUP_ENTRY))?,
        "--setup".into(),
    ];
    setup.extend(args.iter().cloned());
    let setup_output = data_dir.join(SETUP_OUTPUT_FILE);
    let status = run_strata(
        version_dir,
        &join_relative(version_dir, PYTHON),
        setup_environment,
        setup,
        &setup_output,
        &prepare_log,
        hold,
    )
    .await?;
    let written = read_output(setup_output, setup_outcome)
        .await?
        .map_err(|reason| {
            invalid(format!(
                "Strata could not prepare {model_id} ({status}): {reason}.{} Its log is {}",
                log_reason(&prepare_log),
                prepare_log.display()
            ))
        })?;
    // Setup runs in the version's folder; a relative path is from there.
    let run_config = read_run_config(&version_dir.join(written)).await?;
    planned_gpu(&run_config, device).map_err(invalid)?;
    crate::metadata::atomic_write_json(&prepared_config, &run_config, false)?;
    let listed = data_dir.clone();
    let prepared_files = tokio::task::spawn_blocking(move || prepared_files(&listed))
        .await
        .map_err(|error| {
            crate::PumasError::Other(format!("listing Strata's files failed: {error}"))
        })?
        .map_err(|error| crate::PumasError::io_with_path(error, &data_dir))?;
    record_model_source(
        &data_dir,
        &package,
        Some(&model),
        device,
        Some(&source_digest),
        Some(PreparedRecord {
            plan: plan_digest,
            shard1: shard1.clone(),
            files: prepared_files,
            args,
        }),
    )?;
    let reservation = Some(PreparedReservation::new(data_dir.clone(), guard));
    Ok(PreparedModel {
        shard1,
        run_config,
        data_dir,
        reservation,
    })
}

/// How setup is run for one model: the first shard of the build the scan
/// chose, and setup's arguments (after `setup.py --setup`).
pub(super) struct SetupPlan {
    pub shard1: PathBuf,
    pub args: Vec<String>,
}

/// What a preparation runs setup with, from the scan's report and the
/// model's declarations. The same report and declarations give the same
/// arguments, so a reuse compares them with the recorded ones.
#[allow(clippy::too_many_arguments)]
pub(super) fn setup_plan(
    report: ScanReport,
    declared: &[crate::model_library::components::ResolvedComponent],
    target: &Path,
    folder: &Path,
    data_dir: &Path,
    context: Option<u32>,
    cards: &[String],
    model_id: &str,
) -> Result<SetupPlan, String> {
    let slots: Vec<&str> = declared
        .iter()
        .map(|component| component.slot.as_str())
        .collect();
    let report = report.completed_by(&slots, folder);
    // Given one file, the build served is the one that holds it: Strata's
    // `use` is its first build that can start, and the builds it makes of
    // unpinned files list every model file of the folder.
    let picked = is_gguf(target);
    let (chosen, build) = if picked {
        let build = report
            .builds
            .iter()
            .find(|build| {
                build.can_start && build.files.iter().any(|file| same_file(&file.path, target))
            })
            .cloned()
            .ok_or_else(|| {
                if report.chosen.is_none() {
                    report.refusal(folder)
                } else {
                    format!(
                        "Strata's scan found no build it can start that holds {}: {}",
                        target.display(),
                        report.refusal(folder)
                    )
                }
            })?;
        let chosen = match &report.chosen {
            Some(chosen)
                if build.family.as_deref() == Some(chosen.family.as_str())
                    && build.model.as_deref() == Some(chosen.model.as_str())
                    && chosen.files.values().any(|path| same_file(path, target)) =>
            {
                chosen.clone()
            }
            _ => ScanUse {
                family: build.family.clone().unwrap_or_default(),
                model: build.model.clone().unwrap_or_default(),
                gguf_dir: report
                    .folder
                    .clone()
                    .unwrap_or_else(|| folder.to_path_buf()),
                files: build
                    .files
                    .iter()
                    .map(|file| (file.role.clone(), file.path.clone()))
                    .collect(),
            },
        };
        (chosen, Some(build))
    } else {
        let chosen = report
            .chosen
            .clone()
            .ok_or_else(|| report.refusal(folder))?;
        (chosen, report.chosen_build().cloned())
    };
    // A family named by a repository is a split set Strata's setup has no
    // family for.
    if chosen.family.is_empty() || chosen.family.contains('/') {
        return Err(format!(
            "Strata recognizes the files in {} as {} {}, which its setup has no model family \
             for",
            folder.display(),
            chosen.family,
            chosen.model
        ));
    }
    let custom_build = build.as_ref().is_some_and(|build| build.custom);
    // A custom build is the picked file's own set, as setup takes it.
    let first = match &build {
        Some(_) if custom_build && picked => Some(own_first_shard(target)),
        Some(build) => report.build_first_shard(build),
        None => report.first_shard(),
    };
    let reader = build.as_ref().and_then(build_reader);
    check_declared_build(&chosen, first.as_deref(), reader, declared)?;
    let files = model_files(&chosen.files, declared);
    let declared_first = declared
        .iter()
        .find(|component| component.slot == "shard1")
        .map(|component| component.path.clone());
    let shard1 = declared_first.or(first).ok_or_else(|| {
        format!(
            "Strata's scan named no model file of {} {} in {}",
            chosen.family,
            chosen.model,
            folder.display()
        )
    })?;
    if shard1
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("strata"))
    {
        return Err(format!(
            "Strata chose {}, a build in its own `.strata` format, which Pumas does not serve; \
             keep a GGUF build in the model's folder",
            shard1.display()
        ));
    }
    // A custom build is named by its first shard, as Strata's runner names
    // it: setup then takes exactly that file set.
    let custom = custom_build.then_some(CustomBuild {
        label: model_id,
        first_shard: shard1.as_path(),
    });
    let args = setup_args(&chosen, &files, data_dir, context, cards, custom);
    Ok(SetupPlan { shard1, args })
}

/// A declared first shard must be the one the scan chose in its folder
/// (`first`): setup prepares the build the scan names (`--model`), so a
/// declared shard of another build there would be prepared with that build's
/// geometry. Other declared files are refused for builds setup does not
/// take files for by role, since it would not use them, except the build's
/// own vision projector in its folder (`reader`), which turns its pictures
/// on.
pub(super) fn check_declared_build(
    chosen: &ScanUse,
    first: Option<&Path>,
    reader: Option<&Path>,
    declared: &[crate::model_library::components::ResolvedComponent],
) -> Result<(), String> {
    let same = same_file;
    if !takes_files_by_role(chosen) {
        let unused = declared
            .iter()
            .find(|component| match component.slot.as_str() {
                "shard1" => false,
                "mmproj" => !reader.is_some_and(|reader| same(&component.path, reader)),
                _ => true,
            });
        if let Some(component) = unused {
            return Err(format!(
                "Strata's setup finds the files of {} {} in their folder and takes no {} file \
                 by role, so the declared {} would not be used",
                chosen.family,
                chosen.model,
                component.slot,
                component.path.display()
            ));
        }
    }
    let declared = declared
        .iter()
        .find(|component| component.slot == "shard1")
        .map(|component| component.path.as_path());
    match (declared, first) {
        (Some(declared), Some(scanned)) if !same(declared, scanned) => Err(format!(
            "the first shard of {} {} is {}, not the declared {}; declare {} as shard1",
            chosen.family,
            chosen.model,
            scanned.display(),
            declared.display(),
            scanned.display()
        )),
        _ => Ok(()),
    }
}

/// The last line Strata wrote to a preparation's log, for a refusal.
fn log_reason(log: &Path) -> String {
    log_tail(log)
        .ok()
        .and_then(|tail| last_line(&tail))
        .map_or_else(String::new, |line| format!(" Its last log line: {line}."))
}

/// A run configuration setup wrote.
async fn read_run_config(path: &Path) -> crate::Result<serde_json::Value> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, path))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        crate::PumasError::Other(format!(
            "Strata's run configuration {} is not JSON: {error}",
            path.display()
        ))
    })
}

/// Prepare the launch of one model from its finished preparation
/// ([`prepare_model`], which a serve runs first, without the lease) and
/// write the run configuration this server reads. This runs under the
/// runtime's lease, so it only reuses: a model not prepared for this version,
/// GPU and context is refused with the reason, as is one whose lock is held
/// by anything but this serve's own hold. The server runs on
/// [`launch_device`] with the model's own Strata state. Returns the model's
/// first shard.
pub(crate) async fn prepare_launch(
    config: &mut crate::process::BinaryLaunchConfig,
    source: ModelSource,
    home: &StrataHome,
    runtime_dir: &Path,
    profile_device: &crate::models::RuntimeDeviceSettings,
    overrides: Option<&crate::runtime_profiles::RuntimeProfileLaunchOverrides>,
) -> crate::Result<PathBuf> {
    let model_id = source.model_id.clone();
    // The serve request's placement has been checked against the profile's.
    let device = launch_device(profile_device);
    let plan = Plan {
        device: device.as_deref(),
        context: overrides.and_then(|overrides| overrides.context_size),
    };
    let version_dir = config.version_dir.clone();
    let prepared = prepare_model(&version_dir, source, home, plan, Preparation::ReuseOnly).await?;
    let data_dir = prepared.data_dir.clone();
    let served = serving_config(
        prepared.run_config,
        &model_id,
        &runtime_dir.join(ENGINE_LOG_FILE),
    )
    .map_err(|message| crate::PumasError::InvalidParams { message })?;
    tokio::fs::create_dir_all(runtime_dir)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, runtime_dir))?;
    let run_config = runtime_dir.join(RUN_CONFIG_FILE);
    tokio::fs::write(&run_config, serde_json::to_vec_pretty(&served)?)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &run_config))?;
    clear_stale_run_files(runtime_dir).await?;
    config.extra_args.extend([
        "--config".into(),
        argument_path(&run_config)?,
        "--ready-file".into(),
        argument_path(&runtime_dir.join(READY_FILE))?,
    ]);
    config
        .env_vars
        .extend(StrataHome::for_model(&data_dir).model_environment(&version_dir, &data_dir));
    config
        .env_vars
        .extend(device_environment(device.as_deref()));
    Ok(prepared.shard1)
}

/// What `strata scan` is given: the declared first shard, else the
/// library's primary file when it is a GGUF file, else the model's package.
/// Given one file, Strata keeps only the builds that file belongs to, so a
/// folder of several builds serves the one the library names.
pub(super) fn scan_target(
    declared: &[crate::model_library::components::ResolvedComponent],
    primary_file: Option<&Path>,
    package: &Path,
) -> PathBuf {
    declared
        .iter()
        .find(|component| component.slot == "shard1")
        .map(|component| component.path.as_path())
        .or(primary_file.filter(|file| {
            file.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
        }))
        .map_or_else(|| package.to_path_buf(), Path::to_path_buf)
}

/// The folder `strata scan` reads for [`scan_target`]: a file's own
/// folder, else the folder it was given.
pub(super) fn scan_folder(target: &Path) -> PathBuf {
    if is_gguf(target) || target.is_file() {
        target
            .parent()
            .map_or_else(|| target.to_path_buf(), Path::to_path_buf)
    } else {
        target.to_path_buf()
    }
}

fn is_gguf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gguf"))
}

/// Two paths that name one file.
fn same_file(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

/// The vision projector `build` has in its folder, if any.
fn build_reader(build: &ScanBuild) -> Option<&Path> {
    build
        .files
        .iter()
        .find(|file| file.role == "vision" || file.role == "mmproj")
        .map(|file| file.path.as_path())
}

/// The first shard of the split set `file` belongs to (its
/// `-00001-of-N.gguf` sibling when that is there), as Strata's setup takes
/// a picked file of a custom build; else `file` itself.
pub(super) fn own_first_shard(file: &Path) -> PathBuf {
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return file.to_path_buf();
    };
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".gguf") else {
        return file.to_path_buf();
    };
    // `<base>-NNNNN-of-MMMMM`
    let bytes = stem.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    if bytes.len() < 16 {
        return file.to_path_buf();
    }
    let at = bytes.len() - 14;
    // Bytes throughout: the name may hold characters of several bytes, and
    // only ASCII passes these checks, so the slices below fall on character
    // boundaries.
    if bytes[at - 1] != b'-'
        || &bytes[at + 5..at + 9] != b"-of-"
        || !digits(at..at + 5)
        || !digits(at + 9..at + 14)
    {
        return file.to_path_buf();
    }
    let first = format!(
        "{}-00001-of-{}.gguf",
        &name[..at - 1],
        &name[at + 9..at + 14]
    );
    let sibling = file.with_file_name(first);
    if sibling.is_file() {
        sibling
    } else {
        file.to_path_buf()
    }
}

/// Remove what an earlier process of this profile left that would mislead
/// this launch: the server refuses a ready file that already exists, and an
/// old engine log would give a stop reason that is not this launch's.
pub(super) async fn clear_stale_run_files(runtime_dir: &Path) -> crate::Result<()> {
    for stale in [READY_FILE, ENGINE_LOG_FILE] {
        let stale = runtime_dir.join(stale);
        match tokio::fs::remove_file(&stale).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(crate::PumasError::io_with_path(error, &stale)),
        }
    }
    Ok(())
}

pub(super) const REFUSAL_LINE_CHARS: usize = 400;

/// The last non-empty line of a log, bounded for a refusal: what a server or
/// engine said as it stopped.
pub(super) fn last_line(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(REFUSAL_LINE_CHARS).collect())
}
