//! Torch install selections retained until installation or expiry, and the
//! local install choices and identity checks around them.

use super::torch_inspection::{
    TorchInstalledProbeReport, TorchInstalledRuntime, TorchPythonChoice, TorchRuntimeOptions,
};
use super::*;
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub(super) const BUILDS: &[&str] = &[
    "cpu",
    "cu75",
    "cu80",
    "cu90",
    "cu91",
    "cu92",
    "cu100",
    "cu101",
    "cu102",
    "cu110",
    "cu111",
    "cu113",
    "cu115",
    "cu116",
    "cu117",
    "cu118",
    "cu121",
    "cu124",
    "cu126",
    "cu128",
    "cu129",
    "cu130",
    "cu132",
    "cu134",
    "rocm3.7",
    "rocm3.8",
    "rocm3.10",
    "rocm4.0.1",
    "rocm4.1",
    "rocm4.2",
    "rocm4.3.1",
    "rocm4.5.2",
    "rocm5.0",
    "rocm5.1.1",
    "rocm5.2",
    "rocm5.3",
    "rocm5.4.2",
    "rocm5.5",
    "rocm5.6",
    "rocm5.7",
    "rocm6.0",
    "rocm6.1",
    "rocm6.2",
    "rocm6.2.4",
    "rocm6.3",
    "rocm6.4",
    "rocm7.0",
    "rocm7.1",
    "rocm7.2",
    "rocm7.14",
];
/// Former per-install adapters, still accepted from callers. Every install
/// now carries the general modalities (text, image and audio), so `none`,
/// `flux2` and `cohere-asr` select the same install; `nunchaku` selects the
/// Nunchaku extra.
const ADAPTERS: &[&str] = &["none", "flux2", "nunchaku", "cohere-asr"];
/// General modalities every Torch install resolves together.
pub(crate) const GENERAL_MODALITIES: &[&str] = &["text", "image", "audio"];
/// Optional extras, each qualified to one exact selection.
pub(crate) const EXTRAS: &[&str] = &["nunchaku"];

/// The extras a former adapter value selects.
pub(crate) fn extras_for_adapter(adapter: &str) -> Vec<String> {
    if adapter == "nunchaku" {
        vec!["nunchaku".to_owned()]
    } else {
        Vec::new()
    }
}

/// An extra whose own binary wheel was built for one selection.
struct AdapterRequirement {
    adapter: &'static str,
    tag: &'static str,
    build: &'static str,
    python: &'static str,
    /// Why another selection is refused.
    refusal: &'static str,
}

/// Nunchaku 1.2.0 publishes one wheel, for Torch 2.9 on CPython 3.12 Linux
/// x86_64; the resolver installs it on the 2.9.1 cu130 build. A test checks
/// this against `torch-server/resolve_runtime.py`, which owns the wheel.
const ADAPTER_REQUIREMENTS: &[AdapterRequirement] = &[AdapterRequirement {
    adapter: "nunchaku",
    tag: "v2.9.1",
    build: "cu130",
    python: "python3.12",
    refusal: "The Nunchaku adapter's wheel installs only on Torch v2.9.1 with the cu130 build and Python 3.12.",
}];

fn adapter_requirement(adapter: &str) -> Option<&'static AdapterRequirement> {
    ADAPTER_REQUIREMENTS
        .iter()
        .find(|requirement| requirement.adapter == adapter)
}
pub(super) const PREVIEW_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_RETAINED_TORCH_SELECTIONS: usize = 32;

pub(super) fn valid_torch_channel(build: &str) -> bool {
    if build == "cpu" {
        return true;
    }
    if let Some(cuda) = build.strip_prefix("cu") {
        return !cuda.is_empty() && cuda.bytes().all(|byte| byte.is_ascii_digit());
    }
    if let Some(rocm) = build.strip_prefix("rocm") {
        let parts: Vec<_> = rocm.split('.').collect();
        return parts.len() >= 2
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    }
    false
}

fn supported_torch_build(build: &str) -> bool {
    match std::env::consts::OS {
        "linux" => cfg!(target_arch = "x86_64") && valid_torch_channel(build),
        "windows" => {
            cfg!(all(target_arch = "x86_64", target_env = "msvc"))
                && (build == "cpu" || build.starts_with("cu") && valid_torch_channel(build))
        }
        "macos" => cfg!(target_arch = "aarch64") && build == "cpu",
        _ => false,
    }
}

fn is_python_selection(python: &str) -> bool {
    let Some(version) = python.strip_prefix("python3.") else {
        return false;
    };
    !version.is_empty()
        && version.bytes().all(|byte| byte.is_ascii_digit())
        && version.parse::<u32>().is_ok_and(|minor| minor >= 10)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorchArtifact {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

#[cfg(test)]
mod host_driver_tests {
    use super::*;
    use pumas_library::platform::nvidia_driver::{NvidiaDriverStatus, NVIDIA_DRIVER_DOWNLOAD_URL};

    #[test]
    fn a_cuda_build_without_a_driver_names_the_driver_and_its_download() {
        let issue = torch_host_driver_issue("cu130", NvidiaDriverStatus::Missing).unwrap();
        assert_eq!(issue.state, TorchHostDriverState::Missing);
        assert_eq!(issue.required_cuda, "13");
        assert_eq!(issue.driver_cuda, None);
        assert_eq!(issue.download_url, NVIDIA_DRIVER_DOWNLOAD_URL);
        let message = issue.message();
        assert!(
            message.contains("no NVIDIA driver is installed"),
            "{message}"
        );
        assert!(message.contains("Pumas does not install it"), "{message}");
        assert!(message.contains(NVIDIA_DRIVER_DOWNLOAD_URL), "{message}");
        assert!(message.contains("CPU build"), "{message}");
    }

    #[test]
    fn a_driver_for_an_older_cuda_major_is_too_old() {
        let issue = torch_host_driver_issue("cu130", NvidiaDriverStatus::Supports(12_080)).unwrap();
        assert_eq!(issue.state, TorchHostDriverState::TooOld);
        assert_eq!(issue.driver_cuda.as_deref(), Some("12.8"));
        assert!(issue.message().contains("supports only CUDA 12.8"));
        let unreported = torch_host_driver_issue("cu129", NvidiaDriverStatus::Unreported).unwrap();
        assert_eq!(unreported.state, TorchHostDriverState::Unreported);
        assert!(unreported.message().contains("did not report"));
    }

    #[test]
    fn a_driver_runs_every_minor_release_of_its_cuda_major_from_cuda_11() {
        // Minor-version compatibility: a CUDA 12.0 driver runs cu129 wheels.
        assert_eq!(
            torch_host_driver_issue("cu129", NvidiaDriverStatus::Supports(12_000)),
            None
        );
        assert_eq!(
            torch_host_driver_issue("cu118", NvidiaDriverStatus::Supports(13_000)),
            None
        );
        // Before CUDA 11 the minor version must be supported as well.
        let old = torch_host_driver_issue("cu102", NvidiaDriverStatus::Supports(10_010)).unwrap();
        assert_eq!(old.required_cuda, "10.2");
        assert_eq!(
            torch_host_driver_issue("cu102", NvidiaDriverStatus::Supports(10_020)),
            None
        );
    }

    #[test]
    fn cpu_and_rocm_builds_do_not_ask_for_the_nvidia_driver() {
        for build in ["cpu", "rocm7.2", "auto"] {
            assert_eq!(
                torch_host_driver_issue(build, NvidiaDriverStatus::Missing),
                None,
                "{build}"
            );
        }
    }

    #[tokio::test]
    async fn an_explicit_cuda_build_is_refused_before_anything_is_provisioned() {
        if !cfg!(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(
                target_os = "windows",
                target_arch = "x86_64",
                target_env = "msvc"
            )
        )) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let mut manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        manager.nvidia_driver_override = Some(NvidiaDriverStatus::Missing);
        let outcome = manager
            .preview_torch_runtime("v2.14.0", "cu130", "auto", "none")
            .await
            .unwrap();
        let TorchPreviewOutcome::HostDriverRequired { issue } = outcome else {
            panic!("a CUDA build without a driver was not refused: {outcome:?}");
        };
        assert_eq!(issue.state, TorchHostDriverState::Missing);
        assert!(manager.torch_install_selections.lock().await.is_empty());
        assert!(!root.path().join("launcher-data/managed-python").exists());
        // The CPU build needs no driver.
        assert!(matches!(
            manager
                .preview_torch_runtime("v2.14.0", "cpu", "auto", "none")
                .await
                .unwrap(),
            TorchPreviewOutcome::Ready { .. }
        ));
    }

    #[test]
    fn automatic_selection_tries_the_cuda_channels_the_driver_runs_then_cpu() {
        let builds = automatic_torch_builds(true, NvidiaDriverStatus::Supports(13_000));
        assert_eq!(
            builds.candidates,
            ["cu134", "cu132", "cu130", "cu129", "cpu"]
        );
        assert_eq!(builds.cpu_only_reason, None);
        assert_eq!(builds.driver_cuda.as_deref(), Some("13.0"));

        let builds = automatic_torch_builds(true, NvidiaDriverStatus::Supports(12_080));
        assert_eq!(
            builds.candidates,
            ["cu129", "cu128", "cu126", "cu124", "cpu"]
        );

        // Before CUDA 11 the minor must be covered too.
        let builds = automatic_torch_builds(true, NvidiaDriverStatus::Supports(10_010));
        assert_eq!(builds.candidates, ["cu101", "cu100", "cu92", "cu91", "cpu"]);
    }

    #[test]
    fn automatic_selection_without_a_usable_driver_uses_cpu_and_says_why() {
        for (driver, state, says) in [
            (
                NvidiaDriverStatus::Missing,
                TorchHostDriverState::Missing,
                "no NVIDIA driver is installed",
            ),
            (
                NvidiaDriverStatus::Unreported,
                TorchHostDriverState::Unreported,
                "did not report",
            ),
            (
                NvidiaDriverStatus::Supports(7_000),
                TorchHostDriverState::TooOld,
                "supports only CUDA 7.0",
            ),
        ] {
            let builds = automatic_torch_builds(true, driver);
            assert_eq!(builds.candidates, ["cpu"]);
            assert_eq!(builds.driver_state, Some(state));
            assert_eq!(builds.download_url, Some(NVIDIA_DRIVER_DOWNLOAD_URL));
            let reason = builds.cpu_only_reason.unwrap();
            assert!(reason.contains(says), "{reason}");
            assert!(reason.contains(NVIDIA_DRIVER_DOWNLOAD_URL), "{reason}");
            assert!(reason.contains("Pumas does not install it"), "{reason}");
        }
        // macOS has no CUDA build: CPU with Metal, and no driver to install.
        let builds = automatic_torch_builds(false, NvidiaDriverStatus::Missing);
        assert_eq!(builds.candidates, ["cpu"]);
        assert_eq!(builds.driver_state, None);
        assert_eq!(builds.download_url, None);
        assert!(builds.cpu_only_reason.unwrap().contains("MPS"));
    }

    #[tokio::test]
    async fn an_automatic_preview_carries_the_builds_its_install_tries() {
        let root = tempfile::tempdir().unwrap();
        let mut manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        manager.nvidia_driver_override = Some(NvidiaDriverStatus::Missing);
        let TorchPreviewOutcome::Ready { preview } = manager
            .preview_torch_runtime("v2.14.0", "auto", "auto", "none")
            .await
            .unwrap()
        else {
            panic!("automatic selection refused");
        };
        let automatic = preview.automatic.clone().unwrap();
        assert_eq!(automatic.candidates, ["cpu"]);
        if cuda_target() {
            assert_eq!(automatic.driver_state, Some(TorchHostDriverState::Missing));
        }
        let selection = manager
            .consume_torch_install_selection(&preview.preview_id, "v2.14.0")
            .await
            .unwrap();
        assert_eq!(selection.automatic_builds, automatic.candidates);

        manager.nvidia_driver_override = Some(NvidiaDriverStatus::Supports(13_000));
        let selection = manager.automatic_torch_selection("v2.14.0").await.unwrap();
        let expected: &[&str] = if cuda_target() {
            &["cu134", "cu132", "cu130", "cu129", "cpu"]
        } else {
            &["cpu"]
        };
        assert_eq!(selection.automatic_builds, expected);
        // An explicit build carries no automatic plan.
        let TorchPreviewOutcome::Ready { preview } = manager
            .preview_torch_runtime("v2.14.0", "cpu", "auto", "none")
            .await
            .unwrap()
        else {
            panic!("CPU selection refused");
        };
        assert!(preview.automatic.is_none());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test]
    async fn macos_refuses_a_cuda_build_with_the_reason() {
        let root = tempfile::tempdir().unwrap();
        let manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        let outcome = manager
            .preview_torch_runtime("v2.14.0", "cu130", "auto", "none")
            .await
            .unwrap();
        let TorchPreviewOutcome::Rejected { reason, message } = outcome else {
            panic!("macOS admitted a CUDA build");
        };
        assert_eq!(reason, TorchPreviewRejectionReason::Unsupported);
        assert_eq!(message, TORCH_MACOS_CUDA_REFUSAL);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn builds_cover_the_upstream_cuda_and_rocm_range() {
        assert!(BUILDS.contains(&"cu75"));
        assert!(BUILDS.contains(&"cu134"));
        assert!(BUILDS.contains(&"rocm3.7"));
        assert!(BUILDS.contains(&"rocm7.14"));
        assert!(!BUILDS.contains(&"xpu"));
        assert!(
            BUILDS.iter().position(|build| *build == "rocm7.2")
                < BUILDS.iter().position(|build| *build == "rocm7.14")
        );
    }

    #[tokio::test]
    async fn nunchaku_is_refused_before_provisioning_outside_its_wheel_selection() {
        let root = tempfile::tempdir().unwrap();
        let manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        for (tag, build, python) in [
            ("v2.14.0", "cu130", "python3.12"),
            ("v2.9.1", "auto", "python3.12"),
            ("v2.9.1", "cpu", "python3.12"),
            ("v2.9.1", "cu130", "auto"),
            ("v2.9.1", "cu130", "python3.13"),
        ] {
            let outcome = manager
                .preview_torch_runtime(tag, build, python, "nunchaku")
                .await
                .unwrap();
            let TorchPreviewOutcome::Rejected { reason, message } = outcome else {
                panic!("{tag} {build} {python} was not refused");
            };
            assert_eq!(reason, TorchPreviewRejectionReason::Unsupported);
            assert!(message.contains("v2.9.1"), "{message}");
        }
        assert!(manager.torch_install_selections.lock().await.is_empty());
        assert!(!root.path().join("launcher-data/managed-python").exists());
        let ready = manager
            .preview_torch_runtime("v2.9.1", "cu130", "python3.12", "nunchaku")
            .await
            .unwrap();
        assert!(matches!(ready, TorchPreviewOutcome::Ready { .. }));
        let options = manager.torch_runtime_options().await.unwrap();
        assert_eq!(options.adapter_requirements.len(), 1);
        assert_eq!(options.adapter_requirements[0].tag, "v2.9.1");
    }

    #[cfg(target_arch = "x86_64")]
    #[tokio::test]
    async fn a_preview_carries_evidence_only_when_it_installs_a_records_versions() {
        let root = tempfile::tempdir().unwrap();
        let manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        // Packages resolved when installed may match no record: no evidence.
        let TorchPreviewOutcome::Ready { preview } = manager
            .preview_torch_runtime("v2.9.1", "cu130", "python3.12", "nunchaku")
            .await
            .unwrap()
        else {
            panic!("the Nunchaku selection was refused");
        };
        assert!(preview.evidence.is_none());

        // Opting into the record's versions pins them, so the record is the
        // selection's evidence and its constraints are that record's.
        let TorchPreviewOutcome::Ready { preview } = manager
            .preview_torch_runtime_with_verified_versions(
                "v2.9.1",
                "cu130",
                "python3.12",
                "nunchaku",
                true,
            )
            .await
            .unwrap()
        else {
            panic!("the verified Nunchaku selection was refused");
        };
        let evidence = preview.evidence.expect("a pinned selection has its record");
        assert_eq!(evidence.tag, "v2.9.1");
        assert_eq!(evidence.extras, vec!["nunchaku".to_owned()]);
        assert_eq!(evidence.adapters, vec!["nunchaku".to_owned()]);
        let selection = manager
            .consume_torch_install_selection(&preview.preview_id, "v2.9.1")
            .await
            .unwrap();
        assert_eq!(
            selection.verified_constraints,
            Some(super::super::torch_verified::pip_constraints(&evidence))
        );

        // A selection with no record is refused with the reason, not sent
        // without evidence.
        let TorchPreviewOutcome::Rejected { reason, message } = manager
            .preview_torch_runtime_with_verified_versions(
                "v2.9.1",
                "cpu",
                "python3.12",
                "none",
                true,
            )
            .await
            .unwrap()
        else {
            panic!("a selection with no record was accepted");
        };
        assert_eq!(reason, TorchPreviewRejectionReason::Unsupported);
        assert!(message.contains("No verified combination"), "{message}");
    }

    #[test]
    fn nunchaku_requirement_matches_the_resolver_that_owns_its_wheel() {
        let resolver = include_str!("../../../../../torch-server/resolve_runtime.py");
        let requirement = adapter_requirement("nunchaku").unwrap();
        let version = requirement.tag.trim_start_matches('v');
        let minor = requirement.python.trim_start_matches("python");
        assert!(resolver.contains(&format!("version == \"{version}\"")));
        assert!(resolver.contains(&format!("build == \"{}\"", requirement.build)));
        assert!(resolver.contains(&format!(
            "sys.version_info[:2] == ({})",
            minor.replace('.', ", ")
        )));
        let torch_minor = version.rsplit_once('.').unwrap().0;
        let abi = minor.replace('.', "");
        assert!(resolver.contains(&format!(
            "%2Btorch{torch_minor}-cp{abi}-cp{abi}-linux_x86_64.whl"
        )));
    }

    #[tokio::test]
    async fn the_former_bundled_preset_is_not_an_adapter() {
        let root = tempfile::tempdir().unwrap();
        let manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        for python in ["python3.12", "auto"] {
            assert!(manager
                .preview_torch_runtime("v2.9.1", "cu130", python, "bundled")
                .await
                .is_err());
        }
        assert!(manager.torch_install_selections.lock().await.is_empty());
    }

    #[tokio::test]
    async fn former_adapters_select_the_same_general_install_once() {
        let root = tempfile::tempdir().unwrap();
        let manager = VersionManager::new(root.path(), AppId::Torch)
            .await
            .unwrap();
        // Every install carries the general modalities, so the former adapter
        // names select the same install with no extra. An old Torch is not
        // refused here: its probe reports what it cannot serve.
        for (tag, build, adapter) in [
            ("v2.3.1", "cpu", "cohere-asr"),
            ("v2.10.0", "cpu", "none"),
            ("v2.14.0", "cu134", "flux2"),
            ("v2.14.0", "cu134", "cohere-asr"),
        ] {
            let TorchPreviewOutcome::Ready { preview } = manager
                .preview_torch_runtime(tag, build, "python3.12", adapter)
                .await
                .unwrap()
            else {
                panic!("selection refused")
            };
            assert!(preview.evidence.is_none());
            assert!(preview.artifacts.is_empty());
            assert_eq!(preview.adapter, adapter);
            assert!(preview.extras.is_empty());
            let selected = manager
                .consume_torch_install_selection(&preview.preview_id, tag)
                .await
                .unwrap();
            assert_eq!(selected.tag, tag);
            assert_eq!(selected.build, build);
            assert!(selected.extras.is_empty());
            assert!(manager
                .consume_torch_install_selection(&preview.preview_id, tag)
                .await
                .is_err());
        }
        assert_eq!(extras_for_adapter("nunchaku"), vec!["nunchaku".to_owned()]);
        assert!(!root.path().join("launcher-data/managed-python").exists());
    }

    #[test]
    fn preview_accepts_canonical_future_channels_without_xpu_or_paths() {
        for build in ["cpu", "cu136", "cu999", "rocm8.0", "rocm8.0.1"] {
            assert!(valid_torch_channel(build), "{build}");
        }
        for build in ["cu", "rocm8", "rocm8..1", "cu13/6", "xpu", "cu13+foo"] {
            assert!(!valid_torch_channel(build), "{build}");
        }
        assert!(!BUILDS.contains(&"cu136"));
    }

    #[test]
    fn probe_context_comparison_identifies_each_changed_identity() {
        let saved = serde_json::json!({
            "hardware_fingerprint":"gpu-a",
            "installed_distributions":{"torch":"2.10.0"},
            "all_installed_distributions":{"torch":"2.10.0"},
            "distributions_sha256":"dist-a",
            "interpreter_sha256":"python-a",
            "driver_version":["590.0"],
        });
        let mut reasons = Vec::new();
        append_runtime_context_changes(&saved, &saved, &mut reasons);
        assert!(reasons.is_empty());
        let current = serde_json::json!({
            "hardware_fingerprint":"gpu-b",
            "installed_distributions":{"torch":"2.10.1"},
            "all_installed_distributions":{"torch":"2.10.1"},
            "distributions_sha256":"dist-b",
            "interpreter_sha256":"python-b",
            "driver_version":["591.0"],
        });
        append_runtime_context_changes(&saved, &current, &mut reasons);
        assert_eq!(reasons.len(), 5);
    }

    #[test]
    fn historical_file_checksums_do_not_make_probe_context_stale() {
        let saved = serde_json::json!({"interpreter_sha256":"old", "runtime_files_sha256":{"serve.py":"old"}});
        let current = serde_json::json!({"interpreter_sha256":"new", "runtime_files_sha256":{"serve.py":"new"}});
        let mut reasons = Vec::new();
        append_runtime_context_changes(&saved, &current, &mut reasons);
        assert!(reasons.is_empty());
    }

    #[tokio::test]
    async fn preview_resolver_deadline_kills_process_group() {
        let workspace = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let cleanup = super::installer::TorchCleanupTasks::default();
        let outcome =
            run_preview_resolver(command, &workspace, Duration::from_millis(25), &cleanup)
                .await
                .unwrap();
        assert!(matches!(&outcome, PreviewResolverRun::TimedOut));
    }

    #[tokio::test]
    async fn preview_resolver_cleans_child_after_leader_exits() {
        let workspace = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$; sleep 30 &"]);
        let cleanup = super::installer::TorchCleanupTasks::default();
        let outcome = run_preview_resolver(command, &workspace, Duration::from_secs(2), &cleanup)
            .await
            .unwrap();
        let PreviewResolverRun::Exited(status) = outcome else {
            panic!("Resolver completed before the deadline");
        };
        assert!(status.success());
        let pid: i32 = std::fs::read_to_string(workspace.path().join("resolver.stdout"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!pumas_library::platform::linux_group::group_has_live_members(pid).unwrap());
    }

    #[tokio::test]
    async fn cancelled_resolver_waiter_keeps_workspace_until_owned_drain() {
        let launcher_root = tempfile::tempdir().unwrap();
        let workspace =
            super::torch_workspace::create_launcher_workspace(launcher_root.path()).unwrap();
        let path = workspace.path().to_path_buf();
        let ready = path.join("ready");
        let cleanup = std::sync::Arc::new(super::installer::TorchCleanupTasks::default());
        let run_workspace = workspace.clone();
        let run_cleanup = cleanup.clone();
        let task = tokio::spawn(async move {
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg("printf '%s\\n' \"$TMPDIR\" \"$TMP\" \"$TEMP\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; sleep 30")
                .arg("sh")
                .arg(&ready);
            run_preview_resolver(
                command,
                &run_workspace,
                Duration::from_secs(30),
                &run_cleanup,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !path.join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let environment = std::fs::read_to_string(path.join("ready")).unwrap();
        let expected_tmp = path.join("tmp");
        let canonical_launcher_root = std::fs::canonicalize(launcher_root.path()).unwrap();
        assert!(path.starts_with(canonical_launcher_root.join("launcher-data/tmp/torch-preview")));
        assert_eq!(
            environment.lines().collect::<Vec<_>>(),
            vec![expected_tmp.to_str().unwrap(); 3]
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(workspace);
        assert!(
            path.exists(),
            "workspace lease released before descendant drain"
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("registered cleanup supervisor did not drain cancelled resolver");
        cleanup.drain().await.unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn healthy_long_resolver_does_not_block_another_preview_or_preflight() {
        let cleanup = std::sync::Arc::new(super::installer::TorchCleanupTasks::default());
        let long_workspace = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let ready = long_workspace.path().join("ready");
        let long_cleanup = cleanup.clone();
        let long_path = long_workspace.clone();
        let long_task = tokio::spawn(async move {
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg("touch \"$1\"; sleep 30")
                .arg("sh")
                .arg(&ready);
            run_preview_resolver(command, &long_path, Duration::from_secs(30), &long_cleanup).await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !long_workspace.path().join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let short_workspace = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let mut short = Command::new("sh");
        short.args(["-c", "exit 0"]);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            run_preview_resolver(short, &short_workspace, Duration::from_secs(2), &cleanup),
        )
        .await
        .expect("healthy resolver blocked another preview")
        .unwrap();
        assert!(matches!(result, PreviewResolverRun::Exited(status) if status.success()));
        tokio::time::timeout(Duration::from_secs(1), cleanup.drain_residual_child_slots())
            .await
            .expect("healthy resolver blocked preflight")
            .unwrap();
        long_task.abort();
        assert!(long_task.await.unwrap_err().is_cancelled());
        cleanup.drain().await.unwrap();
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorchPreview {
    pub preview_id: String,
    pub tag: String,
    pub build: String,
    pub python: String,
    /// The adapter value the caller sent, echoed for older callers.
    pub adapter: String,
    /// Optional extras this install adds to the general modalities.
    pub extras: Vec<String>,
    pub artifacts: Vec<TorchArtifact>,
    /// The verified record this selection installs the versions of, present
    /// only when the caller opted into a record's versions. Without that,
    /// packages are resolved when installed and may match no record.
    /// Boxed: a record is large and only `verified_versions` previews carry one.
    pub evidence: Option<Box<super::torch_verified::TorchVerifiedRuntime>>,
    pub expires_in_seconds: u64,
    /// For `build=auto`: the builds the install will try and, when only the
    /// CPU build, why.
    pub automatic: Option<TorchAutomaticBuilds>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TorchPreviewRejectionReason {
    Unsupported,
    ValidationFailed,
    NetworkInconclusive,
    Inconclusive,
}

/// Why the host NVIDIA driver cannot run a CUDA selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TorchHostDriverState {
    /// No NVIDIA driver library could be loaded.
    Missing,
    /// The driver loaded but did not report which CUDA version it supports.
    Unreported,
    /// The driver supports an older CUDA version than the selection needs.
    TooOld,
}

/// A CUDA selection the host driver cannot run. The driver belongs to the
/// operating system: Pumas names it and links the official download, and
/// never installs, updates or tracks it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorchHostDriverIssue {
    pub vendor: &'static str,
    pub state: TorchHostDriverState,
    /// The selected Torch build, such as `cu130`.
    pub build: String,
    /// The CUDA version the build needs from the driver: the major version
    /// from CUDA 11 on (minor-version compatibility), `major.minor` before.
    pub required_cuda: String,
    /// The newest CUDA version the driver reported, as `major.minor`.
    pub driver_cuda: Option<String>,
    pub download_url: &'static str,
}

impl TorchHostDriverIssue {
    /// The reason shown to the user, naming the driver and its download.
    pub fn message(&self) -> String {
        let needs = format!(
            "The Torch {} build needs an NVIDIA driver that supports CUDA {}",
            self.build, self.required_cuda
        );
        let state = match (self.state, self.driver_cuda.as_deref()) {
            (TorchHostDriverState::TooOld, Some(supported)) => {
                format!("the installed driver supports only CUDA {supported}")
            }
            (TorchHostDriverState::Unreported, _) => {
                "the installed driver did not report which CUDA version it supports".to_owned()
            }
            _ => "no NVIDIA driver is installed".to_owned(),
        };
        format!(
            "{needs}, but {state}. The driver is part of the operating system and Pumas does \
             not install it: install or update it from {}, or choose the CPU build.",
            self.download_url
        )
    }
}

/// The CUDA version an official `cu…` channel needs from the driver, as
/// `(major, minor)`, and whether the minor version must match too. From CUDA
/// 11 on, a driver for a major version runs every minor release of it.
fn cuda_channel_requirement(build: &str) -> Option<((u32, u32), bool)> {
    let channel = build.strip_prefix("cu")?.parse::<u32>().ok()?;
    let required = (channel / 10, channel % 10);
    Some((required, required.0 < 11))
}

/// At most this many CUDA channels are tried, newest first, before the CPU build.
const AUTOMATIC_CUDA_ATTEMPTS: usize = 4;

/// The builds `build=auto` tries, in order, and why it tries only the CPU
/// build when it does.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorchAutomaticBuilds {
    /// Up to four CUDA channels the host driver runs, newest first, then
    /// `cpu`; only `cpu` when no CUDA channel can run here.
    pub candidates: Vec<String>,
    /// Why no CUDA channel is tried, when only the CPU build is.
    pub cpu_only_reason: Option<String>,
    /// The NVIDIA driver state behind `cpu_only_reason`, when the driver is
    /// the reason.
    pub driver_state: Option<TorchHostDriverState>,
    /// The newest CUDA version the driver reported, as `major.minor`.
    pub driver_cuda: Option<String>,
    /// NVIDIA's driver download page, when the driver is the reason.
    pub download_url: Option<&'static str>,
}

/// The builds `build=auto` tries on this target with this host driver.
///
/// Linux x86_64 and Windows x86_64 try the CUDA channels the driver's own
/// CUDA report covers (the same rule an explicit CUDA build is checked
/// against), newest first, then the CPU build. macOS arm64 has no CUDA build
/// and uses the CPU build with Metal (MPS).
pub(crate) fn automatic_torch_builds(
    cuda_target: bool,
    driver: pumas_library::platform::nvidia_driver::NvidiaDriverStatus,
) -> TorchAutomaticBuilds {
    use pumas_library::platform::nvidia_driver::NVIDIA_DRIVER_DOWNLOAD_URL;
    let cpu_only = |reason: String, state: Option<TorchHostDriverState>| TorchAutomaticBuilds {
        candidates: vec!["cpu".to_owned()],
        cpu_only_reason: Some(reason),
        driver_state: state,
        driver_cuda: driver
            .supported_cuda()
            .map(|(major, minor)| format!("{major}.{minor}")),
        download_url: state.map(|_| NVIDIA_DRIVER_DOWNLOAD_URL),
    };
    if !cuda_target {
        return cpu_only(
            "Automatic selection uses the CPU build: CUDA builds of Torch are not published \
             for macOS, and on Apple silicon Torch uses Metal (MPS), which macOS provides."
                .to_owned(),
            None,
        );
    }
    let mut candidates: Vec<String> = BUILDS
        .iter()
        .rev()
        .filter(|build| build.starts_with("cu") && torch_host_driver_issue(build, driver).is_none())
        .take(AUTOMATIC_CUDA_ATTEMPTS)
        .map(|build| (*build).to_owned())
        .collect();
    if candidates.is_empty() {
        let state = match driver {
            pumas_library::platform::nvidia_driver::NvidiaDriverStatus::Missing => {
                TorchHostDriverState::Missing
            }
            pumas_library::platform::nvidia_driver::NvidiaDriverStatus::Unreported => {
                TorchHostDriverState::Unreported
            }
            pumas_library::platform::nvidia_driver::NvidiaDriverStatus::Supports(_) => {
                TorchHostDriverState::TooOld
            }
        };
        let why = match (state, driver.supported_cuda()) {
            (TorchHostDriverState::TooOld, Some((major, minor))) => format!(
                "the installed NVIDIA driver supports only CUDA {major}.{minor}, older than any \
                 CUDA build of Torch"
            ),
            (TorchHostDriverState::Unreported, _) => {
                "the installed NVIDIA driver did not report which CUDA version it supports"
                    .to_owned()
            }
            _ => "no NVIDIA driver is installed".to_owned(),
        };
        return cpu_only(
            format!(
                "Automatic selection uses the CPU build: {why}. To use an NVIDIA GPU, install \
                 or update the driver from {NVIDIA_DRIVER_DOWNLOAD_URL}; it is part of the \
                 operating system and Pumas does not install it."
            ),
            Some(state),
        );
    }
    candidates.push("cpu".to_owned());
    TorchAutomaticBuilds {
        candidates,
        cpu_only_reason: None,
        driver_state: None,
        driver_cuda: driver
            .supported_cuda()
            .map(|(major, minor)| format!("{major}.{minor}")),
        download_url: None,
    }
}

/// Whether this target publishes CUDA builds of Torch.
pub(crate) const fn cuda_target() -> bool {
    cfg!(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_env = "msvc"
        )
    ))
}

/// What keeps the host driver from running `build`, or `None` when it can
/// (or when `build` is not a CUDA build).
pub(super) fn torch_host_driver_issue(
    build: &str,
    driver: pumas_library::platform::nvidia_driver::NvidiaDriverStatus,
) -> Option<TorchHostDriverIssue> {
    use pumas_library::platform::nvidia_driver::{NvidiaDriverStatus, NVIDIA_DRIVER_DOWNLOAD_URL};
    let ((major, minor), exact_minor) = cuda_channel_requirement(build)?;
    let supported = driver.supported_cuda();
    let state = match driver {
        NvidiaDriverStatus::Missing => TorchHostDriverState::Missing,
        NvidiaDriverStatus::Unreported => TorchHostDriverState::Unreported,
        NvidiaDriverStatus::Supports(_) => {
            let (driver_major, driver_minor) = supported?;
            let sufficient = if exact_minor {
                (driver_major, driver_minor) >= (major, minor)
            } else {
                driver_major >= major
            };
            if sufficient {
                return None;
            }
            TorchHostDriverState::TooOld
        }
    };
    Some(TorchHostDriverIssue {
        vendor: "nvidia",
        state,
        build: build.to_owned(),
        required_cuda: if exact_minor {
            format!("{major}.{minor}")
        } else {
            major.to_string()
        },
        driver_cuda: supported.map(|(major, minor)| format!("{major}.{minor}")),
        download_url: NVIDIA_DRIVER_DOWNLOAD_URL,
    })
}

/// Refusal for a CUDA build on macOS, where none is published.
pub const TORCH_MACOS_CUDA_REFUSAL: &str = "CUDA builds of Torch are not published for macOS. On Apple silicon, Torch runs on the CPU build and uses Metal (MPS), which macOS provides; choose the CPU build.";

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TorchPreviewOutcome {
    Ready {
        preview: TorchPreview,
    },
    /// The selection needs a host driver that is missing or too old. Nothing
    /// was installed or provisioned.
    HostDriverRequired {
        issue: TorchHostDriverIssue,
    },
    Rejected {
        reason: TorchPreviewRejectionReason,
        message: &'static str,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct TorchInstallSelection {
    pub tag: String,
    pub build: String,
    pub python: String,
    /// Optional extras added to the general modalities every install carries.
    pub extras: Vec<String>,
    /// pip constraints (`name==version` lines) from a verified combination's
    /// record, present only when the user opted into its versions.
    pub verified_constraints: Option<String>,
    /// For `build=auto`, the builds to try in order, decided from the host
    /// driver when the selection was made; empty for an explicit build.
    pub automatic_builds: Vec<String>,
    pub created: Instant,
}

pub(crate) type TorchInstallSelections = Arc<Mutex<HashMap<String, TorchInstallSelection>>>;

fn failed(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

fn preview_token() -> Result<String> {
    let mut bytes = [0u8; 24];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| failed(format!("Preview ID randomness unavailable: {error}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn append_runtime_context_changes(
    saved: &serde_json::Value,
    current: &serde_json::Value,
    reasons: &mut Vec<String>,
) {
    for (field, reason) in [
        ("hardware_fingerprint", "Hardware changed since the probe"),
        (
            "installed_distributions",
            "Installed distributions changed since the probe",
        ),
        (
            "all_installed_distributions",
            "Python environment changed since the probe",
        ),
        (
            "distributions_sha256",
            "Python distribution fingerprint changed since the probe",
        ),
        ("driver_version", "Driver context changed since the probe"),
    ] {
        if saved[field] != current[field] {
            reasons.push(reason.into());
        }
    }
}

fn is_known_legacy_torch_tag(tag: &str) -> bool {
    let version = tag
        .strip_prefix("torch-runtime-")
        .unwrap_or(tag)
        .trim_start_matches('v');
    matches!(version, "0.1.1" | "0.1.2" | "0.1.3" | "0.1.4")
}

fn safe_torch_tag(tag: &str) -> bool {
    tag != "."
        && tag != ".."
        && !tag.is_empty()
        && tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
}

#[derive(Debug)]
pub(super) enum PreviewResolverRun {
    Exited(std::process::ExitStatus),
    TimedOut,
}

pub(super) async fn run_preview_resolver(
    mut command: Command,
    workspace: &std::sync::Arc<tempfile::TempDir>,
    deadline: Duration,
    cleanup: &super::installer::TorchCleanupTasks,
) -> Result<PreviewResolverRun> {
    super::torch_workspace::configure_resolver_command(&mut command, workspace.path())?;
    let stdout = std::fs::File::create(workspace.path().join("resolver.stdout"))
        .map_err(PumasError::from)?;
    let stderr = std::fs::File::create(workspace.path().join("resolver.stderr"))
        .map_err(PumasError::from)?;
    command.stdout(stdout).stderr(stderr);
    let custody = cleanup.new_child_slot()?;
    let mut child = pumas_library::platform::managed_child::ManagedChild::spawn(
        command.as_std_mut(),
        custody.clone(),
    )
    .map_err(|e| failed(format!("Torch resolver could not start: {e}")))?;
    child.attach_cleanup_lease(workspace.clone());
    let until = tokio::time::Instant::now() + deadline;
    let (status, timed_out) = loop {
        let observed = child.observe_exit().map_err(PumasError::from)?;
        let timed_out = tokio::time::Instant::now() >= until;
        if observed.is_some() || timed_out {
            break (observed, timed_out);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    drop(child);
    cleanup.drain_child_slot(&custody).await.map_err(|_| {
        failed("Torch resolver cleanup incomplete; owned process cleanup remains pending")
    })?;
    if timed_out {
        return Ok(PreviewResolverRun::TimedOut);
    }
    status
        .map(PreviewResolverRun::Exited)
        .ok_or_else(|| failed("Torch preview resolver exited without status"))
}

/// How long an import of Torch may go without loading another module before the
/// check gives up. The import as a whole has no limit: a busy computer or a
/// slow drive makes it long, and it goes on for as long as modules load. Below
/// the desktop's 60-second request deadline, so the reason still arrives.
const TORCH_IMPORT_STALL: Duration = Duration::from_secs(45);

/// Why an installed Torch runtime did not pass its identity check. Only
/// [`Self::Damaged`] says anything about the installed files.
#[derive(Debug, thiserror::Error)]
pub enum TorchIdentityFailure {
    #[error("Torch took too long to start, so Pumas could not check it: its import made no progress for {} seconds. The computer or its drive is probably busy. The installed runtime was not changed; try again", .stalled.as_secs())]
    TookTooLong { stalled: Duration },
    #[error("Torch runtime identity check failed: its Torch no longer imports as the version that was installed. Remove this version and install it again to repair it")]
    Damaged {
        #[source]
        cause: Box<PumasError>,
    },
}

impl TorchIdentityFailure {
    fn damaged(cause: PumasError) -> Self {
        Self::Damaged {
            cause: Box::new(cause),
        }
    }
}

impl From<TorchIdentityFailure> for PumasError {
    fn from(failure: TorchIdentityFailure) -> Self {
        match failure {
            TorchIdentityFailure::TookTooLong { .. } => PumasError::Other(failure.to_string()),
            TorchIdentityFailure::Damaged { cause } => *cause,
        }
    }
}

impl VersionManager {
    /// Check that an installed Torch tag is safe to address and its interpreter
    /// still matches the recorded wheel identity before selection or launch.
    pub async fn verify_torch_identity(
        &self,
        tag: &str,
    ) -> std::result::Result<(), TorchIdentityFailure> {
        self.verify_torch_manifest(tag)
            .await
            .map_err(TorchIdentityFailure::damaged)?;
        self.check_torch_identity(tag, TORCH_IMPORT_STALL).await
    }

    pub(crate) async fn verify_torch_manifest(&self, tag: &str) -> Result<()> {
        if self.app_id != AppId::Torch || !safe_torch_tag(tag) {
            return Err(PumasError::Config {
                message: "Invalid Torch version tag".into(),
            });
        }
        if !self.state.read().await.is_installed(tag) {
            return Err(PumasError::VersionNotFound {
                tag: tag.to_string(),
            });
        }
        self.expected_torch_version(tag).await.map(|_| ())
    }

    async fn expected_torch_version(&self, tag: &str) -> Result<String> {
        let runtime = self.versions_dir().join(tag);
        let legacy_version = tag
            .strip_prefix("torch-runtime-")
            .unwrap_or(tag)
            .trim_start_matches('v');
        let legacy_recipe = if matches!(legacy_version, "0.1.5" | "0.1.6") {
            fs::read(runtime.join("runtime.json"))
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|recipe| {
                    recipe["recipe_id"] == format!("torch-runtime-{legacy_version}")
                })
        } else {
            false
        };
        if (is_known_legacy_torch_tag(tag) || legacy_recipe)
            && fs::try_exists(runtime.join("serve.py"))
                .await
                .map_err(PumasError::from)?
            && fs::try_exists(pumas_library::platform::paths::venv_python(&runtime))
                .await
                .map_err(PumasError::from)?
        {
            return Ok("legacy".into());
        }
        if !fs::try_exists(runtime.join("runtime.json"))
            .await
            .map_err(PumasError::from)?
        {
            #[cfg(test)]
            if self.torch_stage_override.is_some() {
                return Ok("test-fixture".into());
            }
            return Err(failed("Installed Torch identity manifest is missing"));
        }
        match fs::read(runtime.join("resolution.json")).await {
            Ok(bytes) => {
                let manifest: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| failed(format!("Installed Torch resolution is invalid: {e}")))?;
                Ok(manifest["torch"]
                    .as_str()
                    .ok_or_else(|| failed("Installed Torch identity is missing"))?
                    .to_string())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && tag == "v2.9.1" => {
                let recipe: serde_json::Value = serde_json::from_slice(
                    &fs::read(runtime.join("runtime.json"))
                        .await
                        .map_err(PumasError::from)?,
                )
                .map_err(|e| failed(format!("Installed Torch recipe is invalid: {e}")))?;
                if recipe["recipe_id"] != "torch-upstream-2.9.1-r1" {
                    return Err(failed("Installed Torch has no trusted identity manifest"));
                }
                Ok("2.9.1+cu130".to_string())
            }
            Err(error) => Err(failed(format!(
                "Installed Torch resolution is unavailable: {error}"
            ))),
        }
    }

    pub(crate) async fn check_torch_identity(
        &self,
        tag: &str,
        stall: Duration,
    ) -> std::result::Result<(), TorchIdentityFailure> {
        let damaged = TorchIdentityFailure::damaged;
        let runtime = self.versions_dir().join(tag);
        let expected = self.expected_torch_version(tag).await.map_err(damaged)?;
        let mut command = Command::new(pumas_library::platform::paths::venv_python(&runtime));
        // `importtime` reports each module on stderr as it finishes loading.
        command
            .kill_on_drop(true)
            .args([
                "-I",
                "-B",
                "-X",
                "importtime",
                "-c",
                "import torch; print(torch.__version__)",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let cannot_start =
            |e: std::io::Error| damaged(failed(format!("Installed Torch cannot start: {e}")));
        let mut child = command.spawn().map_err(cannot_start)?;
        let mut loaded = BufReader::new(child.stderr.take().expect("stderr is piped")).split(b'\n');
        let stalled = |_| TorchIdentityFailure::TookTooLong { stalled: stall };
        while tokio::time::timeout(stall, loaded.next_segment())
            .await
            .map_err(stalled)?
            .map_err(cannot_start)?
            .is_some()
        {}
        let output = tokio::time::timeout(stall, child.wait_with_output())
            .await
            .map_err(stalled)?
            .map_err(cannot_start)?;
        let observed = String::from_utf8_lossy(&output.stdout);
        if !output.status.success()
            || (expected == "legacy" && observed.trim().is_empty())
            || (expected != "legacy" && observed.trim() != expected)
        {
            return Err(damaged(failed(
                "Installed Torch identity does not match its resolved wheel",
            )));
        }
        Ok(())
    }

    /// Device modes the installed Torch builds can run: what a Torch preset
    /// may choose. `None` when no Torch is installed, so the provider's own
    /// list stands. A CPU-only build, the automatic choice on a host without
    /// an NVIDIA driver, offers the CPU; a Mac whose probe ran Metal also
    /// offers the GPU.
    pub async fn torch_device_modes(
        &self,
    ) -> Result<Option<Vec<pumas_library::models::RuntimeDeviceMode>>> {
        if self.app_id != AppId::Torch {
            return Err(failed("Torch manager required"));
        }
        let tags = self.get_installed_versions().await?;
        if tags.is_empty() {
            return Ok(None);
        }
        let read_json = |path: PathBuf| async move {
            fs::read(path)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .unwrap_or(serde_json::Value::Null)
        };
        let mut offered = Vec::new();
        for tag in tags {
            let version_dir = self.versions_dir().join(&tag);
            let recipe = read_json(version_dir.join("runtime.json")).await;
            // The former fixed v2.9.1 preset installed CUDA 13.0 and recorded
            // no build.
            let build = if recipe["recipe_id"] == "torch-upstream-2.9.1-r1" {
                Some("cu130")
            } else {
                recipe["build"].as_str()
            };
            let probe = read_json(version_dir.join("probe-results.json")).await;
            for mode in super::torch_inspection::runtime_device_modes(build, &probe) {
                if !offered.contains(&mode) {
                    offered.push(mode);
                }
            }
        }
        // One order whichever build is listed first.
        offered.sort_by_key(|mode| match mode {
            pumas_library::models::RuntimeDeviceMode::Gpu => 0,
            pumas_library::models::RuntimeDeviceMode::Hybrid => 1,
            pumas_library::models::RuntimeDeviceMode::Cpu => 2,
            _ => 3,
        });
        Ok(Some(offered))
    }

    pub async fn torch_runtime_options(&self) -> Result<TorchRuntimeOptions> {
        /// Artifacts the installer recorded in `resolution.json`; empty when
        /// that record is absent or unreadable.
        async fn installed_artifacts(version_dir: &Path) -> Vec<TorchArtifact> {
            fs::read(version_dir.join("resolution.json"))
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|resolution| serde_json::from_value(resolution["artifacts"].clone()).ok())
                .unwrap_or_default()
        }
        if self.app_id != AppId::Torch {
            return Err(failed("Torch manager required"));
        }
        self.ensure_runtime_host_supported()?;
        /// The saved install-time probe, or `Null` when it is absent.
        async fn probe_results(version_dir: &Path) -> serde_json::Value {
            fs::read(version_dir.join("probe-results.json"))
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(serde_json::Value::Null)
        }
        let linux_x64 = cfg!(all(target_os = "linux", target_arch = "x86_64"));
        let extras: Vec<String> = if linux_x64 {
            EXTRAS.iter().copied().map(str::to_owned).collect()
        } else {
            Vec::new()
        };
        // Older callers still choose an adapter: `none` is the general
        // install, and an extra's name selects that extra.
        let adapters: Vec<String> = std::iter::once("none".to_owned())
            .chain(extras.iter().cloned())
            .collect();
        let mut installed = Vec::new();
        for tag in self.get_installed_versions().await? {
            let recipe_path = self.versions_dir().join(&tag).join("runtime.json");
            let recipe = fs::read(&recipe_path)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .unwrap_or(serde_json::Value::Null);
            let recorded = |key: &str| recipe[key].as_str().map(str::to_owned);
            // Installed by the former fixed v2.9.1 preset. The recipe records
            // no adapter; it carried both image adapters, so the Nunchaku record
            // (a superset of the Flux 2 one) is the one its packages can match.
            // The recipe ID alone matches no record: only recorded artifacts can.
            installed.push(if recipe["recipe_id"] == "torch-upstream-2.9.1-r1" {
                let mut artifacts = installed_artifacts(&self.versions_dir().join(&tag)).await;
                if artifacts.is_empty() {
                    artifacts =
                        serde_json::from_value(recipe["artifacts"].clone()).unwrap_or_default();
                }
                let evidence = super::torch_verified::matching_record(
                    &tag,
                    "cu130",
                    "python3.12",
                    &["nunchaku".to_owned()],
                    &artifacts,
                );
                let extras = vec!["nunchaku".to_owned()];
                let capabilities = super::torch_inspection::runtime_capabilities(
                    &probe_results(&self.versions_dir().join(&tag)).await,
                    &extras,
                );
                TorchInstalledRuntime {
                    tag,
                    build: Some("cu130".into()),
                    python: Some("python3.12".into()),
                    adapter: Some("bundled".into()),
                    extras: Some(extras),
                    capabilities,
                    evidence,
                }
            } else {
                let (build, python, adapter) =
                    (recorded("build"), recorded("python"), recorded("adapter"));
                // Installs since general modalities record their extras;
                // earlier ones record the adapter that selected them.
                let extras: Option<Vec<String>> = if recipe["extras"].is_array() {
                    serde_json::from_value(recipe["extras"].clone()).ok()
                } else {
                    adapter.as_deref().map(extras_for_adapter)
                };
                let evidence = match (&build, &python, &extras) {
                    (Some(build), Some(python), Some(extras)) => {
                        let artifacts = installed_artifacts(&self.versions_dir().join(&tag)).await;
                        super::torch_verified::matching_record(
                            &tag, build, python, extras, &artifacts,
                        )
                    }
                    _ => None,
                };
                let adapter = adapter.or_else(|| {
                    extras
                        .as_ref()
                        .map(|extras| extras.first().cloned().unwrap_or_else(|| "none".to_owned()))
                });
                let capabilities = super::torch_inspection::runtime_capabilities(
                    &probe_results(&self.versions_dir().join(&tag)).await,
                    extras.as_deref().unwrap_or_default(),
                );
                TorchInstalledRuntime {
                    tag,
                    build,
                    python,
                    adapter,
                    extras,
                    capabilities,
                    evidence,
                }
            });
        }
        Ok(TorchRuntimeOptions {
            builds: BUILDS
                .iter()
                .copied()
                .filter(|build| supported_torch_build(build))
                .map(str::to_owned)
                .collect(),
            default_build: "auto".into(),
            pythons: vec![TorchPythonChoice {
                id: "auto".into(),
                label: "Select automatically".into(),
            }],
            modalities: GENERAL_MODALITIES
                .iter()
                .copied()
                .map(str::to_owned)
                .collect(),
            extras,
            default_adapter: "none".into(),
            verified: super::torch_verified::verified_torch_runtimes(),
            adapter_requirements: ADAPTER_REQUIREMENTS
                .iter()
                .filter(|requirement| {
                    adapters
                        .iter()
                        .any(|offered| offered == requirement.adapter)
                })
                .map(
                    |requirement| super::torch_inspection::TorchAdapterRequirement {
                        adapter: requirement.adapter.into(),
                        tag: requirement.tag.into(),
                        build: requirement.build.into(),
                        python: requirement.python.into(),
                    },
                )
                .collect(),
            installed,
            adapters,
        })
    }

    pub async fn preview_torch_runtime(
        &self,
        tag: &str,
        build: &str,
        python: &str,
        adapter: &str,
    ) -> Result<TorchPreviewOutcome> {
        self.preview_torch_runtime_with_verified_versions(tag, build, python, adapter, false)
            .await
    }

    /// Preview a Torch selection, optionally constraining its packages to the
    /// versions a verified combination recorded.
    ///
    /// By default an install resolves current package versions: verified
    /// combinations are evidence, not pins. With `verified_versions`, the
    /// selection must match a verified combination exactly (no `auto` build or
    /// Python), and its resolution is constrained to that record's versions,
    /// so a successful install is again a version match for the record.
    pub async fn preview_torch_runtime_with_verified_versions(
        &self,
        tag: &str,
        build: &str,
        python: &str,
        adapter: &str,
        verified_versions: bool,
    ) -> Result<TorchPreviewOutcome> {
        if let Some(message) = self.runtime_host_refusal() {
            return Ok(TorchPreviewOutcome::Rejected {
                reason: TorchPreviewRejectionReason::Unsupported,
                message,
            });
        }
        if cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && self.app_id == AppId::Torch
            && build.starts_with("cu")
            && valid_torch_channel(build)
        {
            return Ok(TorchPreviewOutcome::Rejected {
                reason: TorchPreviewRejectionReason::Unsupported,
                message: TORCH_MACOS_CUDA_REFUSAL,
            });
        }
        if self.app_id != AppId::Torch
            || !(build == "auto" || supported_torch_build(build))
            || !(python == "auto" || is_python_selection(python))
            || !ADAPTERS.contains(&adapter)
            || !safe_torch_tag(tag)
            || super::torch_alternatives::stable_release_version(tag).is_none()
            || !cfg!(any(
                all(target_os = "linux", target_arch = "x86_64"),
                all(
                    target_os = "windows",
                    target_arch = "x86_64",
                    target_env = "msvc"
                ),
                all(target_os = "macos", target_arch = "aarch64")
            ))
        {
            return Err(failed("Invalid Torch installation selection"));
        }
        // An explicit CUDA build the host driver cannot run is refused with
        // the driver named, before any Python or package is fetched.
        if build.starts_with("cu") {
            let driver = self.nvidia_driver().await?;
            if let Some(issue) = torch_host_driver_issue(build, driver) {
                return Ok(TorchPreviewOutcome::HostDriverRequired { issue });
            }
        }
        let extras = extras_for_adapter(adapter);
        // Refuse before any Python is provisioned, not after every attempt.
        for extra in &extras {
            if let Some(requirement) = adapter_requirement(extra) {
                if !cfg!(all(target_os = "linux", target_arch = "x86_64"))
                    || tag != requirement.tag
                    || build != requirement.build
                    || python != requirement.python
                {
                    return Ok(TorchPreviewOutcome::Rejected {
                        reason: TorchPreviewRejectionReason::Unsupported,
                        message: requirement.refusal,
                    });
                }
            }
        }
        let evidence = if verified_versions {
            match super::torch_verified::verified_record(tag, build, python, &extras) {
                Some(record) => Some(Box::new(record)),
                None => {
                    return Ok(TorchPreviewOutcome::Rejected {
                        reason: TorchPreviewRejectionReason::Unsupported,
                        message: "No verified combination matches this release, build, Python and extras, so its recorded versions cannot be applied",
                    })
                }
            }
        } else {
            None
        };
        let automatic = if build == "auto" {
            Some(automatic_torch_builds(
                cuda_target(),
                self.nvidia_driver().await?,
            ))
        } else {
            None
        };
        let id = preview_token()?;
        let selection = TorchInstallSelection {
            automatic_builds: automatic
                .as_ref()
                .map(|automatic| automatic.candidates.clone())
                .unwrap_or_default(),
            verified_constraints: evidence
                .as_deref()
                .map(super::torch_verified::pip_constraints),
            tag: tag.to_owned(),
            build: build.to_owned(),
            python: python.to_owned(),
            extras: extras.clone(),
            created: Instant::now(),
        };
        {
            let mut selections = self.torch_install_selections.lock().await;
            selections.retain(|_, retained| retained.created.elapsed() < PREVIEW_TTL);
            while selections.len() >= MAX_RETAINED_TORCH_SELECTIONS {
                if let Some(oldest) = selections
                    .iter()
                    .min_by_key(|(_, retained)| retained.created)
                    .map(|(id, _)| id.clone())
                {
                    selections.remove(&oldest);
                } else {
                    break;
                }
            }
            selections.insert(id.clone(), selection);
        }

        Ok(TorchPreviewOutcome::Ready {
            preview: TorchPreview {
                preview_id: id,
                tag: tag.to_owned(),
                build: build.to_owned(),
                python: python.to_owned(),
                adapter: adapter.to_owned(),
                extras,
                artifacts: Vec::new(),
                evidence,
                expires_in_seconds: PREVIEW_TTL.as_secs(),
                automatic,
            },
        })
    }

    /// An automatic selection for an install requested without a preview: the
    /// builds come from the host driver now, as a preview would decide them.
    pub(crate) async fn automatic_torch_selection(
        &self,
        tag: &str,
    ) -> Result<TorchInstallSelection> {
        Ok(TorchInstallSelection {
            tag: tag.to_owned(),
            build: "auto".to_owned(),
            python: "auto".to_owned(),
            extras: Vec::new(),
            verified_constraints: None,
            automatic_builds: automatic_torch_builds(cuda_target(), self.nvidia_driver().await?)
                .candidates,
            created: Instant::now(),
        })
    }

    /// What the host NVIDIA driver reports, read off the async runtime.
    async fn nvidia_driver(
        &self,
    ) -> Result<pumas_library::platform::nvidia_driver::NvidiaDriverStatus> {
        #[cfg(test)]
        if let Some(status) = self.nvidia_driver_override {
            return Ok(status);
        }
        tokio::task::spawn_blocking(pumas_library::platform::nvidia_driver::probe)
            .await
            .map_err(|_| failed("The NVIDIA driver check did not complete"))
    }

    pub(crate) async fn consume_torch_install_selection(
        &self,
        preview_id: &str,
        tag: &str,
    ) -> Result<TorchInstallSelection> {
        let Some(selection) = self
            .torch_install_selections
            .lock()
            .await
            .remove(preview_id)
        else {
            return Err(failed(
                "Torch installation selection expired or was already used",
            ));
        };
        if selection.created.elapsed() >= PREVIEW_TTL || selection.tag != tag {
            return Err(failed(
                "Torch installation selection does not match the requested tag or has expired",
            ));
        }
        Ok(selection)
    }

    pub async fn torch_installed_probe_report(
        &self,
        tag: &str,
    ) -> Result<TorchInstalledProbeReport> {
        if self.app_id != AppId::Torch
            || !safe_torch_tag(tag)
            || !self.state.read().await.is_installed(tag)
        {
            return Err(failed("Torch runtime is not installed"));
        }
        let runtime = self.versions_dir().join(tag);
        let report_path = runtime.join("probe-results.json");
        let bytes = fs::read(&report_path)
            .await
            .map_err(|e| failed(format!("Installed Torch probe report is unavailable: {e}")))?;
        let report: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| failed(format!("Invalid installed Torch probe report: {e}")))?;
        let mut stale_reasons = Vec::new();
        // Retain historical checksums in the report without automatically
        // comparing installed files. Staleness reflects actual package and
        // hardware context, not post-download content integrity.
        let distribution_names: Vec<&str> = report["context"]["installed_distributions"]
            .as_object()
            .map(|values| values.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let distribution_names =
            serde_json::to_string(&distribution_names).map_err(|e| failed(e.to_string()))?;
        let mut hardware_command =
            Command::new(pumas_library::platform::paths::venv_python(&runtime));
        hardware_command.kill_on_drop(true).args(["-I", "-B"]).arg("-c").arg(r#"import hashlib,importlib.metadata,json,subprocess,sys
import torch
devices=[]
if torch.cuda.is_available():
    for index in range(torch.cuda.device_count()):
        devices.append({"name":torch.cuda.get_device_name(index),"capability":list(torch.cuda.get_device_capability(index))})
identity={"cuda":torch.version.cuda,"hip":torch.version.hip,"device_count":len(devices),"devices":devices}
mps_available=bool(getattr(getattr(torch.backends,"mps",None),"is_available",lambda:False)())
identity["mps_available"]=mps_available
versions={}
for name in json.loads(sys.argv[1]):
    try: versions[name]=importlib.metadata.version(name)
    except importlib.metadata.PackageNotFoundError: versions[name]=None
all_versions={}
for distribution in importlib.metadata.distributions():
    name=distribution.metadata.get("Name")
    if name: all_versions[name.lower().replace("_","-")]=distribution.version
all_versions=dict(sorted(all_versions.items()))
distributions_sha256=hashlib.sha256(json.dumps(all_versions,sort_keys=True,separators=(",",":")).encode()).hexdigest()
try:
    driver=subprocess.run(["nvidia-smi","--query-gpu=driver_version","--format=csv,noheader"],capture_output=True,text=True,timeout=5)
    driver_version=(sorted(set(line.strip() for line in driver.stdout.splitlines() if line.strip())) or None) if driver.returncode == 0 else None
except (OSError,subprocess.TimeoutExpired): driver_version=None
print(json.dumps({"hardware_fingerprint":hashlib.sha256(json.dumps(identity,sort_keys=True,separators=(",",":")).encode()).hexdigest(),"installed_distributions":versions,"all_installed_distributions":all_versions,"distributions_sha256":distributions_sha256,"driver_version":driver_version}))"#).arg(distribution_names);
        let hardware_check =
            tokio::time::timeout(Duration::from_secs(15), hardware_command.output()).await;
        match hardware_check {
            Ok(Ok(output)) if output.status.success() => {
                if let Ok(current) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                    append_runtime_context_changes(
                        &report["context"],
                        &current,
                        &mut stale_reasons,
                    );
                } else {
                    stale_reasons.push("Current runtime context could not be decoded".into());
                }
            }
            _ => stale_reasons.push("Current runtime context could not be checked".into()),
        }
        let mut report: TorchInstalledProbeReport = serde_json::from_value(report)
            .map_err(|e| failed(format!("Invalid installed Torch probe report: {e}")))?;
        report.stale_reasons = stale_reasons;
        Ok(report)
    }
}
