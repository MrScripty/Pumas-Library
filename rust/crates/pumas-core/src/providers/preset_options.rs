//! Launch options a runtime plugin declares for its managed presets.
//!
//! A plugin manifest lists them under `placement.presetOptions`; the desktop
//! renders them from `get_runtime_providers`, a preset stores the chosen
//! values in `options`, and the launch appends each value's arguments. Pumas
//! knows no option by name: what an option does is the arguments its
//! manifest gives it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::models::{PresetOptionValue, RuntimeDeviceMode, RuntimeProviderMode};
use crate::plugins::PluginModeId;

/// One launch option of a managed preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct PresetOption {
    /// Stable key in a preset's `options` (`[a-z][a-z0-9_]*`).
    pub id: String,
    pub label: String,
    /// What the option does, for the desktop's help text.
    pub description: String,
    /// Provider modes the option applies to; empty means every mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<RuntimeProviderMode>,
    /// Device modes the option applies to; empty means every device mode. A
    /// GPU placement option does not apply to a CPU preset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_modes: Vec<RuntimeDeviceMode>,
    /// The option chooses where weights live, replacing the runtime adapter's
    /// automatic placement whenever its value carries arguments.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement: bool,
    pub kind: PresetOptionKind,
}

/// How an option is chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PresetOptionKind {
    /// Off unless set; when on, `args` are appended.
    Flag { args: Vec<String> },
    /// One of `choices`, `default` when unset.
    Choice {
        default: String,
        choices: Vec<PresetOptionChoice>,
    },
}

/// One value of a choice option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct PresetOptionChoice {
    pub id: String,
    pub label: String,
    /// Arguments appended for this value. Absent: Pumas adds none and, for a
    /// placement option, the runtime adapter's automatic placement applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Component slots (`llm`, `vae`) this value runs from host memory on
    /// the CPU. The automatic placement leaves them out of the weights it
    /// fits in GPU memory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_slots: Vec<String>,
}

/// The manifest form (camelCase keys), converted into [`PresetOption`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ManifestPresetOption {
    pub id: String,
    pub label: String,
    pub description: String,
    #[serde(default)]
    pub modes: Vec<PluginModeId>,
    #[serde(default)]
    pub device_modes: Vec<RuntimeDeviceMode>,
    #[serde(default)]
    pub placement: bool,
    pub kind: ManifestPresetOptionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ManifestPresetOptionKind {
    Flag {
        args: Vec<String>,
    },
    Choice {
        default: String,
        choices: Vec<ManifestPresetOptionChoice>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ManifestPresetOptionChoice {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub host_slots: Vec<String>,
}

impl ManifestPresetOption {
    /// The option with its modes resolved; a mode this build has no enum
    /// value for is refused with its reason.
    pub(crate) fn resolve(&self) -> Result<PresetOption, String> {
        let modes = self
            .modes
            .iter()
            .map(RuntimeProviderMode::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let kind = match &self.kind {
            ManifestPresetOptionKind::Flag { args } => {
                PresetOptionKind::Flag { args: args.clone() }
            }
            ManifestPresetOptionKind::Choice { default, choices } => PresetOptionKind::Choice {
                default: default.clone(),
                choices: choices
                    .iter()
                    .map(|choice| PresetOptionChoice {
                        id: choice.id.clone(),
                        label: choice.label.clone(),
                        args: choice.args.clone(),
                        host_slots: choice.host_slots.clone(),
                    })
                    .collect(),
            },
        };
        Ok(PresetOption {
            id: self.id.clone(),
            label: self.label.clone(),
            description: self.description.clone(),
            modes,
            device_modes: self.device_modes.clone(),
            placement: self.placement,
            kind,
        })
    }

    /// Why the option is malformed, through `fail`.
    pub(crate) fn violations(&self, fail: &mut impl FnMut(String)) {
        let id = &self.id;
        if !is_option_id(id) {
            fail(format!(
                "preset option {id:?} must be lowercase ASCII letters, digits and '_', \
                 starting with a letter"
            ));
        }
        if self.label.trim().is_empty() || self.description.trim().is_empty() {
            fail(format!(
                "preset option {id:?} needs a label and a description"
            ));
        }
        let bad_args = |args: &[String]| args.iter().any(|arg| arg.trim().is_empty());
        match &self.kind {
            ManifestPresetOptionKind::Flag { args } => {
                if args.is_empty() || bad_args(args) {
                    fail(format!("preset option {id:?} is a flag without arguments"));
                }
            }
            ManifestPresetOptionKind::Choice { default, choices } => {
                let mut seen = Vec::new();
                for choice in choices {
                    if !is_option_id(&choice.id) || seen.contains(&&choice.id) {
                        fail(format!(
                            "preset option {id:?} choice {:?} is malformed or listed twice",
                            choice.id
                        ));
                    }
                    if choice.args.as_deref().is_some_and(bad_args) {
                        fail(format!(
                            "preset option {id:?} choice {:?} has an empty argument",
                            choice.id
                        ));
                    }
                    if bad_args(&choice.host_slots) {
                        fail(format!(
                            "preset option {id:?} choice {:?} has an empty hostSlots entry",
                            choice.id
                        ));
                    }
                    seen.push(&choice.id);
                }
                if !choices.iter().any(|choice| &choice.id == default) {
                    fail(format!(
                        "preset option {id:?} default {default:?} is not one of its choices"
                    ));
                }
            }
        }
    }
}

/// The longest option or choice id a preset stores.
pub(crate) const MAX_PRESET_ID_LEN: usize = 64;

fn is_option_id(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && value.len() <= MAX_PRESET_ID_LEN
}

/// What a preset's option values add to its launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetLaunchArgs {
    pub args: Vec<String>,
    /// No placement option chose a placement, so the runtime adapter's
    /// automatic placement applies.
    pub automatic_placement: bool,
    /// Component slots the chosen values run on the CPU from host memory.
    pub host_slots: Vec<String>,
    /// The value each choice option takes, its default when unset, by
    /// option id.
    pub choices: BTreeMap<String, String>,
}

/// The options that apply to a preset in `mode` on `device_mode`.
pub fn options_for_mode(
    options: &[PresetOption],
    mode: RuntimeProviderMode,
    device_mode: RuntimeDeviceMode,
) -> impl Iterator<Item = &PresetOption> {
    options.iter().filter(move |option| {
        (option.modes.is_empty() || option.modes.contains(&mode))
            && (option.device_modes.is_empty() || option.device_modes.contains(&device_mode))
    })
}

/// Why `values` cannot be stored for a preset in `mode` on `device_mode`,
/// if they cannot.
pub fn refusal(
    options: &[PresetOption],
    mode: RuntimeProviderMode,
    device_mode: RuntimeDeviceMode,
    values: &BTreeMap<String, PresetOptionValue>,
) -> Option<String> {
    for (key, value) in values {
        let Some(option) =
            options_for_mode(options, mode, device_mode).find(|option| &option.id == key)
        else {
            let known: Vec<_> = options_for_mode(options, mode, device_mode)
                .map(|option| option.id.as_str())
                .collect();
            let elsewhere = options.iter().any(|option| &option.id == key);
            return Some(if elsewhere {
                format!(
                    "preset option {key:?} does not apply to a preset on this device mode \
                     ({device_mode:?}); it applies here to {known:?}"
                )
            } else {
                format!(
                    "preset option {key:?} is not one this runtime declares for this mode; \
                     it declares {known:?}"
                )
            });
        };
        match (&option.kind, value) {
            (PresetOptionKind::Flag { .. }, PresetOptionValue::Flag(_)) => {}
            (PresetOptionKind::Choice { choices, .. }, PresetOptionValue::Choice(chosen)) => {
                if !choices.iter().any(|choice| &choice.id == chosen) {
                    let ids: Vec<_> = choices.iter().map(|choice| choice.id.as_str()).collect();
                    return Some(format!(
                        "preset option {key:?} has no value {chosen:?}; choose one of {ids:?}"
                    ));
                }
            }
            (PresetOptionKind::Flag { .. }, PresetOptionValue::Choice(_)) => {
                return Some(format!(
                    "preset option {key:?} is on or off (true or false)"
                ));
            }
            (PresetOptionKind::Choice { choices, .. }, PresetOptionValue::Flag(_)) => {
                let ids: Vec<_> = choices.iter().map(|choice| choice.id.as_str()).collect();
                return Some(format!("preset option {key:?} takes one of {ids:?}"));
            }
        }
    }
    None
}

/// The arguments `values` add to a launch in `mode` on `device_mode`, in
/// declaration order. The launch refuses values [`refusal`] refuses before
/// it gets here; one that no longer matches the declaration adds nothing.
pub fn launch_args(
    options: &[PresetOption],
    mode: RuntimeProviderMode,
    device_mode: RuntimeDeviceMode,
    values: &BTreeMap<String, PresetOptionValue>,
) -> PresetLaunchArgs {
    let mut launch = PresetLaunchArgs {
        args: Vec::new(),
        automatic_placement: true,
        host_slots: Vec::new(),
        choices: BTreeMap::new(),
    };
    for option in options_for_mode(options, mode, device_mode) {
        let chosen = match (&option.kind, values.get(&option.id)) {
            (PresetOptionKind::Flag { args }, Some(PresetOptionValue::Flag(true))) => {
                Some(args.clone())
            }
            (PresetOptionKind::Flag { .. }, _) => None,
            (PresetOptionKind::Choice { default, choices }, value) => {
                let id = match value {
                    Some(PresetOptionValue::Choice(id)) => id,
                    _ => default,
                };
                let choice = choices.iter().find(|choice| &choice.id == id);
                if let Some(choice) = choice {
                    launch.choices.insert(option.id.clone(), choice.id.clone());
                    for slot in &choice.host_slots {
                        if !launch.host_slots.contains(slot) {
                            launch.host_slots.push(slot.clone());
                        }
                    }
                }
                choice.and_then(|choice| choice.args.clone())
            }
        };
        if let Some(args) = chosen {
            if option.placement {
                launch.automatic_placement = false;
            }
            launch.args.extend(args);
        }
    }
    launch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<PresetOption> {
        vec![
            PresetOption {
                id: "weights".into(),
                label: "Weights".into(),
                description: "Where weights live".into(),
                modes: vec![],
                device_modes: vec![RuntimeDeviceMode::Gpu],
                placement: true,
                kind: PresetOptionKind::Choice {
                    default: "auto".into(),
                    choices: vec![
                        PresetOptionChoice {
                            id: "auto".into(),
                            label: "Automatic".into(),
                            args: None,
                            host_slots: vec![],
                        },
                        PresetOptionChoice {
                            id: "resident".into(),
                            label: "GPU".into(),
                            args: Some(vec![]),
                            host_slots: vec![],
                        },
                        PresetOptionChoice {
                            id: "offload".into(),
                            label: "Offload".into(),
                            args: Some(vec!["--offload-to-cpu".into()]),
                            host_slots: vec![],
                        },
                    ],
                },
            },
            PresetOption {
                id: "encoder_cpu".into(),
                label: "Encoder on CPU".into(),
                description: "Keeps the encoder in RAM".into(),
                modes: vec![RuntimeProviderMode::SdServe],
                device_modes: vec![],
                placement: false,
                kind: PresetOptionKind::Flag {
                    args: vec!["--clip-on-cpu".into()],
                },
            },
            PresetOption {
                id: "cpu_components".into(),
                label: "On the CPU".into(),
                description: "Runs components on the CPU".into(),
                modes: vec![],
                device_modes: vec![RuntimeDeviceMode::Gpu],
                placement: false,
                kind: PresetOptionKind::Choice {
                    default: "none".into(),
                    choices: vec![
                        PresetOptionChoice {
                            id: "none".into(),
                            label: "None".into(),
                            args: None,
                            host_slots: vec![],
                        },
                        PresetOptionChoice {
                            id: "encoder".into(),
                            label: "Encoder".into(),
                            args: Some(vec!["--backend".into(), "te=cpu".into()]),
                            host_slots: vec!["llm".into(), "clip_l".into()],
                        },
                    ],
                },
            },
        ]
    }

    const GPU: RuntimeDeviceMode = RuntimeDeviceMode::Gpu;

    fn values(pairs: &[(&str, PresetOptionValue)]) -> BTreeMap<String, PresetOptionValue> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn unset_options_keep_the_automatic_placement_and_add_nothing() {
        let launch = launch_args(
            &options(),
            RuntimeProviderMode::SdServe,
            GPU,
            &BTreeMap::new(),
        );
        assert!(launch.automatic_placement);
        assert!(launch.args.is_empty());
    }

    #[test]
    fn chosen_values_append_their_arguments_in_declaration_order() {
        let chosen = values(&[
            ("encoder_cpu", PresetOptionValue::Flag(true)),
            ("weights", PresetOptionValue::Choice("offload".into())),
        ]);
        let launch = launch_args(&options(), RuntimeProviderMode::SdServe, GPU, &chosen);
        assert!(!launch.automatic_placement);
        assert_eq!(launch.args, ["--offload-to-cpu", "--clip-on-cpu"]);

        // A choice with empty arguments still replaces the automatic placement.
        let resident = values(&[("weights", PresetOptionValue::Choice("resident".into()))]);
        let launch = launch_args(&options(), RuntimeProviderMode::SdServe, GPU, &resident);
        assert!(!launch.automatic_placement);
        assert!(launch.args.is_empty());
    }

    #[test]
    fn options_of_another_mode_do_not_apply() {
        let chosen = values(&[("encoder_cpu", PresetOptionValue::Flag(true))]);
        let launch = launch_args(&options(), RuntimeProviderMode::TrellisServe, GPU, &chosen);
        assert!(launch.args.is_empty());
        let reason = refusal(&options(), RuntimeProviderMode::TrellisServe, GPU, &chosen).unwrap();
        assert!(reason.contains("encoder_cpu"), "{reason}");
    }

    #[test]
    fn refusals_name_the_option_and_what_it_accepts() {
        let mode = RuntimeProviderMode::SdServe;
        let unknown = refusal(
            &options(),
            mode,
            GPU,
            &values(&[("x", PresetOptionValue::Flag(true))]),
        );
        assert!(unknown.unwrap().contains("\"weights\""));
        let bad_choice = refusal(
            &options(),
            mode,
            GPU,
            &values(&[("weights", PresetOptionValue::Choice("cpu".into()))]),
        )
        .unwrap();
        assert!(bad_choice.contains("\"offload\""), "{bad_choice}");
        let wrong_type = refusal(
            &options(),
            mode,
            GPU,
            &values(&[("encoder_cpu", PresetOptionValue::Choice("on".into()))]),
        )
        .unwrap();
        assert!(wrong_type.contains("true or false"), "{wrong_type}");
        assert!(refusal(
            &options(),
            mode,
            GPU,
            &values(&[("weights", PresetOptionValue::Choice("auto".into()))])
        )
        .is_none());
    }

    #[test]
    fn gpu_options_do_not_apply_to_a_cpu_preset() {
        let chosen = values(&[("weights", PresetOptionValue::Choice("offload".into()))]);
        let cpu = RuntimeDeviceMode::Cpu;
        let launch = launch_args(&options(), RuntimeProviderMode::SdServe, cpu, &chosen);
        assert!(launch.automatic_placement);
        assert!(launch.args.is_empty());
        let reason = refusal(&options(), RuntimeProviderMode::SdServe, cpu, &chosen).unwrap();
        assert!(reason.contains("does not apply"), "{reason}");
        assert!(reason.contains("encoder_cpu"), "{reason}");
    }

    #[test]
    fn chosen_values_name_the_slots_they_run_on_the_cpu() {
        let chosen = values(&[(
            "cpu_components",
            PresetOptionValue::Choice("encoder".into()),
        )]);
        let launch = launch_args(&options(), RuntimeProviderMode::SdServe, GPU, &chosen);
        // Not a placement option: the automatic placement still applies,
        // without the slots the preset keeps on the CPU.
        assert!(launch.automatic_placement);
        assert_eq!(launch.host_slots, ["llm", "clip_l"]);
        assert_eq!(launch.args, ["--backend", "te=cpu"]);
    }
}
