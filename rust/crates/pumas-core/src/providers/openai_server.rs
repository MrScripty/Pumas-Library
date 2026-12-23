//! The shared mechanism of Tier 1 plugins whose runtime is an upstream Python
//! server with an OpenAI-compatible API, such as vLLM and SGLang (ADR 0014,
//! section 4).
//!
//! Each such plugin's manifest declares only what differs between them: the
//! server module and its argument templates, the context-size and
//! memory-fraction arguments, the environment that turns the server's own
//! telemetry off, its readiness paths and its install builds. Everything else
//! is this one mechanism: one managed Python environment per installed build
//! (`pumas-app-manager`'s Python server installer), one launch (`-I -B -m
//! <module>` from that environment), one readiness probe and one gateway
//! adapter. No code here names a plugin.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::models::RuntimeDeviceMode;
use crate::models::ServedOutputParsers;
use crate::providers::output_parsers::{ModelFormat, ParserKind, ParserSelection};
use crate::providers::preset_options::PresetOption;

/// Placeholders an argument template may use.
pub const TEMPLATE_PLACEHOLDERS: &[&str] = &["{model_dir}", "{alias}", "{host}", "{port}"];
/// The placeholder of a control's argument template.
pub const VALUE_PLACEHOLDER: &str = "{value}";

/// The file each installed build records what it is in, at the top of its
/// version directory. Written last, so an install without it is incomplete.
pub const RUNTIME_RECORD_FILE: &str = "pumas-python-server.json";

/// A Tier 1 Python server plugin's declaration, projected from its manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiServerSpec {
    pub launch: OpenAiServerLaunch,
    /// The builds an install can choose, each from one release source.
    pub builds: Vec<PythonServerBuild>,
    /// The platforms the plugin's variants declare, in manifest order.
    #[serde(default)]
    pub platforms: Vec<PlatformSupport>,
}

/// One platform variant of the plugin: whether Pumas installs and runs the
/// server there, and why not when it does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSupport {
    /// `std::env::consts::OS`.
    pub os: String,
    /// `std::env::consts::ARCH`; absent for every architecture on `os`.
    #[serde(default)]
    pub arch: Option<String>,
    pub qualified: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

/// How the managed environment's interpreter runs the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiServerLaunch {
    /// The module the interpreter runs (`python -I -B -m <module>`).
    pub module: String,
    /// Arguments after the module. Templates may use [`TEMPLATE_PLACEHOLDERS`].
    pub args: Vec<String>,
    /// The arguments that set a model's context size, with `{value}`.
    #[serde(default)]
    pub context_size_args: Vec<String>,
    /// The argument that bounds the memory the server takes, computed from
    /// what is free when it launches, and the headroom left to the rest of
    /// the machine. Without one the server sizes its memory itself.
    #[serde(default)]
    pub memory_fraction: Option<MemoryFraction>,
    /// Variables the server always runs with: its own telemetry turned off
    /// and its model hubs offline. Applied over the owned child environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A path that answers HTTP 200 while the server is up.
    pub health_path: String,
    /// The OpenAI model list whose `data[].id` names the served alias once
    /// the model is loaded.
    pub models_path: String,
    /// How the server is told its tool-call parser, and which parser each
    /// model's format needs. Without one it serves no tool calls.
    #[serde(default)]
    pub tool_calls: Option<ParserSelection>,
    /// How the server is told its reasoning parser, and which parser each
    /// model's format needs. Without one it returns thinking in the answer.
    #[serde(default)]
    pub reasoning: Option<ParserSelection>,
}

impl OpenAiServerLaunch {
    /// The declaration of `kind`'s parsers, when the plugin has one.
    pub fn parsers(&self, kind: ParserKind) -> Option<&ParserSelection> {
        match kind {
            ParserKind::ToolCalls => self.tool_calls.as_ref(),
            ParserKind::Reasoning => self.reasoning.as_ref(),
        }
    }

    /// The arguments a launch of a model in `format` adds for its output
    /// parsers, and what the serving reports for each kind. A kind the
    /// preset chose (`preset_choices`, by option id) is passed by the
    /// preset option's own arguments; a kind the plugin does not declare is
    /// reported unavailable with that reason.
    pub fn output_parsers(
        &self,
        server: &str,
        format: &ModelFormat,
        preset_choices: &BTreeMap<String, String>,
    ) -> (Vec<String>, ServedOutputParsers) {
        let mut args = Vec::new();
        let mut parsers = ServedOutputParsers::default();
        for kind in ParserKind::ALL {
            let outcome = match self.parsers(kind) {
                Some(declared) => {
                    let choice = declared.choose(
                        kind,
                        server,
                        format,
                        preset_choices
                            .get(kind.preset_option_id())
                            .map(String::as_str),
                    );
                    args.extend(choice.args);
                    choice.outcome
                }
                None => kind.undeclared(server),
            };
            match kind {
                ParserKind::ToolCalls => parsers.tool_calls = Some(outcome),
                ParserKind::Reasoning => parsers.reasoning = Some(outcome),
            }
        }
        (args, parsers)
    }

    /// The preset options the server's declared parsers project to, one per
    /// kind it declares.
    pub fn parser_preset_options(&self, server: &str) -> Vec<PresetOption> {
        ParserKind::ALL
            .into_iter()
            .filter_map(|kind| {
                self.parsers(kind)
                    .map(|parsers| parsers.preset_option(kind, server))
            })
            .collect()
    }
}

/// The memory-fraction argument of a server and the headroom it leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFraction {
    /// The argument template, with `{value}`: a fraction of the device's
    /// total memory, such as `0.83`.
    pub args: Vec<String>,
    /// Headroom left on a GPU.
    pub gpu: Headroom,
    /// Headroom left in system memory when the server runs on the CPU.
    /// Without one a CPU build gets no memory argument and sizes itself.
    #[serde(default)]
    pub cpu: Option<Headroom>,
}

impl MemoryFraction {
    /// The headroom a build computing on `device` leaves, or `None` when the
    /// server sizes that memory itself.
    pub fn headroom_for(&self, device: BuildDevice) -> Option<Headroom> {
        match device {
            BuildDevice::Cuda => Some(self.gpu),
            BuildDevice::Cpu => self.cpu,
        }
    }
}

/// Memory left to other processes: the larger of a share of the device's
/// total memory and a byte minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Headroom {
    /// The share of total memory, in basis points (800 is 8%).
    pub basis_points: u32,
    /// The least memory left, in bytes.
    #[serde(default)]
    pub bytes: u64,
}

/// The device a build computes on, as the model list reports it, and so the
/// memory its server sizes itself from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildDevice {
    /// NVIDIA GPUs through CUDA: GPU memory.
    Cuda,
    /// The CPU: system memory.
    Cpu,
}

impl BuildDevice {
    /// The model list's `device` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Cpu => "cpu",
        }
    }
}

/// One build of the server an install can choose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonServerBuild {
    /// The build's id, appended to the upstream tag: `v0.35.0+cpu`.
    pub id: String,
    /// The device modes a profile may run this build with.
    pub device_modes: Vec<RuntimeDeviceMode>,
    pub device: BuildDevice,
    /// Shared libraries from the environment's `lib` directory that the
    /// server needs in `LD_PRELOAD` (Intel OpenMP for vLLM's x86_64 CPU
    /// build, as upstream documents).
    #[serde(default)]
    pub preload: Vec<String>,
    /// Architectures the build exists for (`std::env::consts::ARCH`); empty
    /// for every architecture the plugin's variants cover.
    #[serde(default)]
    pub arch: Vec<String>,
    /// Programs the host must have for the build to run, such as the CUDA
    /// compiler. Pumas checks for them and never installs them.
    #[serde(default)]
    pub host_programs: Vec<HostProgram>,
    pub source: PythonServerSource,
}

/// A program a build runs that the host owns, and where the build's
/// libraries look for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostProgram {
    /// The program's file name (`nvcc`).
    pub program: String,
    /// What the build uses it for, completing "it ...".
    pub purpose: String,
    /// What the host installs to have it (`the CUDA toolkit`).
    pub provided_by: String,
    /// Variables naming a directory whose `bin` holds the program
    /// (`CUDA_HOME`), searched after `PATH`, in order.
    #[serde(default)]
    pub home_variables: Vec<String>,
    /// Absolute directories searched last (`/usr/local/cuda/bin`).
    #[serde(default)]
    pub directories: Vec<String>,
}

/// Where a host program is looked for, as the build's libraries look.
struct HostProgramSearch {
    directories: Vec<std::path::PathBuf>,
    /// The places, for a refusal.
    places: String,
    /// How the host can make it found, for a refusal.
    hint: String,
}

impl HostProgram {
    /// Where the program is looked for, as Torch's CUDA discovery (which
    /// the build's kernel libraries follow) looks: the first home variable
    /// that is set decides alone (`$CUDA_HOME/bin`); with none set, `PATH`
    /// and then the declared directories. `var` reads the environment the
    /// server runs with.
    fn search(&self, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> HostProgramSearch {
        let home = self.home_variables.iter().find_map(|name| {
            var(name)
                .filter(|home| !home.is_empty())
                .map(|home| (name, home))
        });
        if let Some((name, home)) = home {
            let bin = std::path::PathBuf::from(home).join("bin");
            return HostProgramSearch {
                places: format!("in ${name}/bin ({})", bin.display()),
                hint: format!(", or point {name} at an install that has it"),
                directories: vec![bin],
            };
        }
        let mut directories: Vec<std::path::PathBuf> = var("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        directories.extend(self.directories.iter().map(std::path::PathBuf::from));
        let mut places = vec!["on PATH".to_string()];
        places.extend(self.directories.iter().map(|dir| format!("in {dir}")));
        HostProgramSearch {
            directories,
            places: places.join(" or "),
            hint: self
                .home_variables
                .first()
                .map(|home| format!(", or set {home} to where it is installed"))
                .unwrap_or_default(),
        }
    }
}

impl PythonServerBuild {
    /// Why the host cannot run this build, naming every program it lacks,
    /// where it looked and what provides it, or `None` when it has them
    /// all. `var` reads the environment the server runs with
    /// ([`crate::platform::child_environment::owned_child_variable`]).
    pub fn host_program_refusal(
        &self,
        name: &str,
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<String> {
        let missing: Vec<String> = self
            .host_programs
            .iter()
            .filter_map(|needed| {
                let search = needed.search(&var);
                crate::platform::host_program::locate_in(
                    search.directories.clone(),
                    &needed.program,
                )
                .is_none()
                .then(|| {
                    format!(
                        "{name}'s {} build needs {}, which {}; it is not {}. Install {} on \
                         this host (Pumas does not install it){}",
                        self.id,
                        needed.program,
                        needed.purpose,
                        search.places,
                        needed.provided_by,
                        search.hint,
                    )
                })
            })
            .collect();
        (!missing.is_empty()).then(|| missing.join(". "))
    }
}

impl PythonServerBuild {
    /// Whether this build exists for `arch` (`std::env::consts::ARCH`).
    pub fn targets_arch(&self, arch: &str) -> bool {
        self.arch.is_empty() || self.arch.iter().any(|declared| declared == arch)
    }

    /// The device mode a profile's `Auto` means for this build: its first.
    pub fn default_device_mode(&self) -> Option<RuntimeDeviceMode> {
        self.device_modes.first().copied()
    }

    /// Why a profile in `mode` cannot run this build, or `None` when it can.
    pub fn device_mode_refusal(&self, mode: RuntimeDeviceMode) -> Option<String> {
        if mode == RuntimeDeviceMode::Auto || self.device_modes.contains(&mode) {
            return None;
        }
        Some(format!(
            "the installed {} build runs with device modes {:?}, not {mode:?}; install the \
             build for that device or choose another preset",
            self.id, self.device_modes
        ))
    }
}

/// Where a build's packages come from. Every artifact is a binary wheel with
/// a SHA-256, from a declared origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonServerSource {
    /// The project the server is published as (`vllm`).
    pub project: String,
    /// Package indexes, the first as pip's index and the rest as extra
    /// indexes, as the upstream install documents.
    pub indexes: Vec<String>,
    /// URL prefixes resolved artifacts may come from. A resolution that
    /// names any other origin is refused with the artifact and its URL.
    pub artifact_origins: Vec<String>,
    /// The project's own wheel, when it is a GitHub release asset rather
    /// than an index file: the repository and the asset's name pattern.
    #[serde(default)]
    pub release_asset: Option<ReleaseAssetPattern>,
    /// Whether dependencies may resolve to pre-releases, as the upstream
    /// install allows (`--pre`). The project itself is always the exact
    /// release chosen.
    #[serde(default)]
    pub allow_prerelease_dependencies: bool,
}

/// A GitHub release asset holding a build's wheel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAssetPattern {
    /// `owner/name`.
    pub repo: String,
    /// The asset's name with `*` wildcards and `{arch}` for the host's
    /// architecture, such as `vllm-*+cpu-*_{arch}.whl`.
    pub name: String,
}

impl ReleaseAssetPattern {
    /// Whether `asset` is this pattern's asset for `arch`.
    pub fn matches(&self, asset: &str, arch: &str) -> bool {
        wildcard_match(&self.name.replace("{arch}", arch), asset)
    }
}

/// `*` matches any run of characters; everything else matches itself.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return pattern == text;
    };
    if parts.len() == 1 {
        return pattern == text;
    }
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

impl OpenAiServerSpec {
    /// Why the server is not installed on `os`/`arch`, or `None` when a
    /// qualified variant covers it. Linux includes WSL2, which is Linux to
    /// Pumas.
    pub fn host_refusal(&self, name: &str, os: &str, arch: &str) -> Option<String> {
        let variant = self.platforms.iter().find(|platform| {
            platform.os == os
                && platform
                    .arch
                    .as_deref()
                    .is_none_or(|declared| declared == arch)
        });
        match variant {
            Some(platform) if platform.qualified => None,
            Some(platform) => Some(
                platform
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("{name} is not offered on {os} {arch}")),
            ),
            None => Some(format!("{name} declares no variant for {os} {arch}")),
        }
    }

    /// The build an installed version tag (`v0.35.0+cpu`) is, when its build
    /// suffix names one.
    pub fn build_of_tag(&self, tag: &str) -> Option<&PythonServerBuild> {
        let (_, build) = tag.rsplit_once('+')?;
        self.builds.iter().find(|candidate| candidate.id == build)
    }

    /// The builds this host's architecture has.
    pub fn builds_for_arch<'a>(
        &'a self,
        arch: &'a str,
    ) -> impl Iterator<Item = &'a PythonServerBuild> + 'a {
        self.builds
            .iter()
            .filter(move |build| build.targets_arch(arch))
    }
}

/// The upstream tag and build of an installed version tag (`v0.35.0+cpu`).
pub fn split_build_tag(tag: &str) -> Option<(&str, &str)> {
    tag.rsplit_once('+')
        .filter(|(upstream, build)| !upstream.is_empty() && !build.is_empty())
}

/// What a launch fills an argument template with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchValues<'a> {
    pub model_dir: &'a str,
    pub alias: &'a str,
    pub host: &'a str,
    pub port: u16,
}

impl OpenAiServerLaunch {
    /// The interpreter arguments of a launch: the module, the rendered
    /// templates, then `extra` (the preset's arguments, already rendered).
    pub fn interpreter_args(&self, values: &LaunchValues<'_>, extra: &[String]) -> Vec<String> {
        let port = values.port.to_string();
        let mut args = vec![
            "-I".to_string(),
            "-B".to_string(),
            "-m".to_string(),
            self.module.clone(),
        ];
        args.extend(self.args.iter().map(|template| {
            template
                .replace("{model_dir}", values.model_dir)
                .replace("{alias}", values.alias)
                .replace("{host}", values.host)
                .replace("{port}", &port)
        }));
        args.extend(extra.iter().cloned());
        args
    }

    /// The context-size arguments for `tokens`, or none when the manifest
    /// declares none or no size is asked for.
    pub fn context_args(&self, tokens: Option<u32>) -> Vec<String> {
        match tokens {
            Some(tokens) if !self.context_size_args.is_empty() => {
                render_value(&self.context_size_args, &tokens.to_string())
            }
            _ => Vec::new(),
        }
    }
}

fn render_value(templates: &[String], value: &str) -> Vec<String> {
    templates
        .iter()
        .map(|template| template.replace(VALUE_PLACEHOLDER, value))
        .collect()
}

/// The memory-fraction arguments of a launch, from the device's memory when
/// it launches. The server may take what is free less the headroom; the
/// fraction is of total memory, rounded down to hundredths, as both servers
/// read it. When that leaves nothing, the launch is refused with the
/// reading.
pub fn memory_fraction_args(
    args: &[String],
    headroom: Headroom,
    device: &str,
    total_bytes: u64,
    free_bytes: u64,
) -> Result<Vec<String>, String> {
    if total_bytes == 0 {
        return Err(format!("{device} reports no total memory"));
    }
    let share = (u128::from(total_bytes) * u128::from(headroom.basis_points) / 10_000) as u64;
    let reserve = share.max(headroom.bytes);
    let usable = free_bytes.min(total_bytes).saturating_sub(reserve);
    let hundredths = (u128::from(usable) * 100 / u128::from(total_bytes)) as u64;
    let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    if hundredths == 0 {
        return Err(format!(
            "{device} has {:.1} GiB free of {:.1} GiB, and {:.1} GiB is left to other \
             processes, so the server would get no memory",
            gib(free_bytes),
            gib(total_bytes),
            gib(reserve)
        ));
    }
    Ok(render_value(
        args,
        &format!("{}.{:02}", hundredths / 100, hundredths % 100),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn fraction() -> MemoryFraction {
        MemoryFraction {
            args: vec!["--gpu-memory-utilization".into(), "{value}".into()],
            gpu: Headroom {
                basis_points: 800,
                bytes: 0,
            },
            cpu: Some(Headroom {
                basis_points: 800,
                bytes: 4 * GIB,
            }),
        }
    }

    fn fraction_args(device: BuildDevice, total: u64, free: u64) -> Result<Vec<String>, String> {
        let fraction = fraction();
        let headroom = fraction.headroom_for(device).unwrap();
        let device = match device {
            BuildDevice::Cuda => "GPU 0",
            BuildDevice::Cpu => "system memory",
        };
        memory_fraction_args(&fraction.args, headroom, device, total, free)
    }

    #[test]
    fn the_fraction_is_what_is_free_less_the_headroom_of_total_memory() {
        // 24 GiB GPU with 22 GiB free: 22 - 1.92 = 20.08 GiB of 24 is 0.83.
        let args = fraction_args(BuildDevice::Cuda, 24 * GIB, 22 * GIB).unwrap();
        assert_eq!(args, ["--gpu-memory-utilization", "0.83"]);
        // Memory other processes hold is never claimed: 10 GiB free gives 0.33.
        let args = fraction_args(BuildDevice::Cuda, 24 * GIB, 10 * GIB).unwrap();
        assert_eq!(args, ["--gpu-memory-utilization", "0.33"]);
    }

    #[test]
    fn system_memory_keeps_the_larger_of_its_share_and_the_byte_minimum() {
        // 16 GiB: 8% is 1.28 GiB, below the 4 GiB minimum; 12 - 4 = 8 of 16.
        let args = fraction_args(BuildDevice::Cpu, 16 * GIB, 12 * GIB).unwrap();
        assert_eq!(args, ["--gpu-memory-utilization", "0.50"]);
        // Without a CPU headroom a CPU build sizes its memory itself.
        let gpu_only = MemoryFraction {
            cpu: None,
            ..fraction()
        };
        assert_eq!(gpu_only.headroom_for(BuildDevice::Cpu), None);
    }

    #[test]
    fn no_usable_memory_is_refused_with_the_reading() {
        let reason = fraction_args(BuildDevice::Cpu, 16 * GIB, 3 * GIB).unwrap_err();
        assert!(reason.contains("3.0 GiB free of 16.0 GiB"), "{reason}");
        assert!(fraction_args(BuildDevice::Cuda, 0, 0).is_err());
    }

    #[test]
    fn a_launch_runs_the_module_with_its_rendered_templates_then_the_presets() {
        let launch = OpenAiServerLaunch {
            module: "server.api".into(),
            args: vec![
                "--model".into(),
                "{model_dir}".into(),
                "--served-model-name".into(),
                "{alias}".into(),
                "--host={host}".into(),
                "--port".into(),
                "{port}".into(),
            ],
            context_size_args: vec!["--max-len".into(), "{value}".into()],
            memory_fraction: None,
            env: BTreeMap::new(),
            health_path: "/health".into(),
            models_path: "/v1/models".into(),
            tool_calls: None,
            reasoning: None,
        };
        let values = LaunchValues {
            model_dir: "/library/llm/a b",
            alias: "llm/org/a-b",
            host: "127.0.0.1",
            port: 30_001,
        };
        let args = launch.interpreter_args(&values, &["--preset".into()]);
        assert_eq!(
            args,
            [
                "-I",
                "-B",
                "-m",
                "server.api",
                "--model",
                "/library/llm/a b",
                "--served-model-name",
                "llm/org/a-b",
                "--host=127.0.0.1",
                "--port",
                "30001",
                "--preset"
            ]
        );
        assert_eq!(launch.context_args(Some(8192)), ["--max-len", "8192"]);
        assert!(launch.context_args(None).is_empty());
    }

    #[test]
    fn a_version_tag_names_its_build_and_patterns_select_the_asset() {
        assert_eq!(split_build_tag("v0.35.0+cpu"), Some(("v0.35.0", "cpu")));
        assert_eq!(split_build_tag("v0.35.0"), None);
        assert_eq!(split_build_tag("+cpu"), None);
        let pattern = ReleaseAssetPattern {
            repo: "o/r".into(),
            name: "vllm-*+cpu-*_{arch}.whl".into(),
        };
        assert!(pattern.matches(
            "vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_x86_64.whl",
            "x86_64"
        ));
        assert!(!pattern.matches(
            "vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_aarch64.whl",
            "x86_64"
        ));
        assert!(!pattern.matches("vllm-0.35.0-cp38-abi3-manylinux_2_35_x86_64.whl", "x86_64"));
        assert!(wildcard_match("abc", "abc"));
        assert!(!wildcard_match("a*c", "ab"));
    }

    #[test]
    fn a_build_refuses_other_device_modes_and_auto_takes_its_first() {
        let build = PythonServerBuild {
            id: "cpu".into(),
            device_modes: vec![RuntimeDeviceMode::Cpu],
            device: BuildDevice::Cpu,
            preload: Vec::new(),
            arch: vec!["x86_64".into()],
            host_programs: Vec::new(),
            source: PythonServerSource {
                project: "p".into(),
                indexes: vec!["https://pypi.org/simple".into()],
                artifact_origins: Vec::new(),
                release_asset: None,
                allow_prerelease_dependencies: false,
            },
        };
        assert_eq!(build.device_mode_refusal(RuntimeDeviceMode::Auto), None);
        assert_eq!(build.device_mode_refusal(RuntimeDeviceMode::Cpu), None);
        let reason = build.device_mode_refusal(RuntimeDeviceMode::Gpu).unwrap();
        assert!(reason.contains("cpu build"), "{reason}");
        assert_eq!(build.default_device_mode(), Some(RuntimeDeviceMode::Cpu));
        assert!(build.targets_arch("x86_64") && !build.targets_arch("aarch64"));
    }

    #[cfg(unix)]
    #[test]
    fn a_build_needing_a_host_program_names_it_where_it_looked_and_what_provides_it() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let mut build = PythonServerBuild {
            id: "cuda".into(),
            device_modes: vec![RuntimeDeviceMode::Gpu],
            device: BuildDevice::Cuda,
            preload: Vec::new(),
            arch: Vec::new(),
            host_programs: vec![HostProgram {
                program: "nvcc".into(),
                purpose: "compiles its kernels".into(),
                provided_by: "the CUDA toolkit".into(),
                home_variables: vec!["CUDA_HOME".into()],
                directories: vec!["/nonexistent/cuda/bin".into()],
            }],
            source: PythonServerSource {
                project: "p".into(),
                indexes: vec!["https://pypi.org/simple".into()],
                artifact_origins: Vec::new(),
                release_asset: None,
                allow_prerelease_dependencies: false,
            },
        };
        let none = |_: &str| None;
        let reason = build.host_program_refusal("SGLang", none).unwrap();
        assert_eq!(
            reason,
            "SGLang's cuda build needs nvcc, which compiles its kernels; it is not on PATH or \
             in /nonexistent/cuda/bin. Install the CUDA toolkit on this host (Pumas does not \
             install it), or set CUDA_HOME to where it is installed"
        );

        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("nvcc"), "").unwrap();
        std::fs::set_permissions(bin.join("nvcc"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let cuda_home = home.path().as_os_str().to_owned();
        let var = |name: &str| (name == "CUDA_HOME").then(|| cuda_home.clone());
        assert_eq!(build.host_program_refusal("SGLang", var), None);
        let on_path = |name: &str| (name == "PATH").then(|| bin.as_os_str().to_owned());
        assert_eq!(build.host_program_refusal("SGLang", on_path), None);

        // A set home decides alone, as the libraries' own discovery does:
        // an nvcc on PATH does not stand in for a home without one.
        let empty_home = tempfile::tempdir().unwrap();
        let elsewhere = empty_home.path().as_os_str().to_owned();
        let split = |name: &str| match name {
            "CUDA_HOME" => Some(elsewhere.clone()),
            "PATH" => Some(bin.as_os_str().to_owned()),
            _ => None,
        };
        let reason = build.host_program_refusal("SGLang", split).unwrap();
        assert!(reason.contains("it is not in $CUDA_HOME/bin ("), "{reason}");
        assert!(
            reason.ends_with("or point CUDA_HOME at an install that has it"),
            "{reason}"
        );

        build.host_programs.clear();
        assert_eq!(build.host_program_refusal("SGLang", none), None);
    }
}
