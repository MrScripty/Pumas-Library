//! The runtime installations in progress across every version-managed app,
//! and the last failed attempt of each.
//!
//! The desktop lists these with model downloads, so an install stays visible
//! (and reachable) after the user leaves the version manager or reloads, and
//! a failed one keeps its reason until the user dismisses it
//! (`dismiss_runtime_install_failure`) or starts another attempt.
//! The shapes do not name a runtime: every version-managed app is listed the
//! same way. Adding an app or a field is additive.

use super::InstallationProgressOutcome;
use serde::{Deserialize, Serialize};

/// `list_runtime_installs` reply.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeInstallsOutcome {
    success: bool,
    /// One entry per app with an installation in progress, ordered by app id.
    /// An attempt that has just failed stays here, its progress already
    /// reporting the failure, until the app records it in `failures`.
    installs: Vec<RuntimeInstall>,
    /// One entry per app whose last installation or repair attempt failed,
    /// ordered by app id. A cancelled attempt is not listed. An entry stays
    /// until the app starts another attempt or the failure is dismissed with
    /// `dismiss_runtime_install_failure`; the backend keeps it in memory, so
    /// a restart clears it.
    failures: Vec<RuntimeInstallFailure>,
}

/// One runtime installation (or repair) attempt that failed.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeInstallFailure {
    /// Version-manager app id, as `get_runtime_providers` names it.
    app_id: String,
    /// The version the attempt installed or repaired.
    tag: String,
    /// When the attempt started (RFC 3339), the `started_at` its progress
    /// reported. With `app_id` it names the attempt to dismiss.
    started_at: String,
    /// Why the attempt failed, as its progress `error` reported it.
    error: String,
}

impl RuntimeInstallFailure {
    pub(crate) fn new(app_id: String, tag: String, started_at: String, error: String) -> Self {
        Self {
            app_id,
            tag,
            started_at,
            error,
        }
    }
}

/// `dismiss_runtime_install_failure` request: forget the failed attempt of
/// `app_id` that started at `started_at` (its `list_runtime_installs`
/// failure entry).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DismissRuntimeInstallFailureParams {
    pub(crate) app_id: String,
    pub(crate) started_at: String,
}

/// `dismiss_runtime_install_failure` reply. `dismissed` is false when the
/// app keeps no failure that started at `started_at` (a later attempt
/// replaced it, or it was already dismissed); `reason` then says so.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DismissRuntimeInstallFailureOutcome {
    success: bool,
    dismissed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl DismissRuntimeInstallFailureOutcome {
    pub(crate) fn dismissed() -> Self {
        Self {
            success: true,
            dismissed: true,
            reason: None,
        }
    }

    pub(crate) fn not_kept(display_name: &str, started_at: &str) -> Self {
        Self {
            success: true,
            dismissed: false,
            reason: Some(format!(
                "{display_name} keeps no failed install that started at {started_at}: a later \
                 attempt replaced it, or it was already dismissed."
            )),
        }
    }
}

/// One runtime installation in progress.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeInstall {
    /// Version-manager app id, as `get_runtime_providers` names it.
    app_id: String,
    /// The version being installed.
    tag: String,
    /// The installation's progress, the same snapshot
    /// `get_installation_progress` returns for the app; `null` until the
    /// installer has recorded its first step.
    progress: InstallationProgressOutcome,
}

impl RuntimeInstallsOutcome {
    pub(crate) fn new(
        mut installs: Vec<RuntimeInstall>,
        mut failures: Vec<RuntimeInstallFailure>,
    ) -> Self {
        installs.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        failures.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        Self {
            success: true,
            installs,
            failures,
        }
    }
}

impl RuntimeInstall {
    /// The installation of `tag` that `app_id` reports as running, or `None`
    /// once its own progress says it has succeeded: the app still names the
    /// tag while its installer unwinds, but the attempt is over. An attempt
    /// whose progress says it failed stays listed until the app records the
    /// failure and stops naming the tag, which it does at once, so the
    /// attempt is never in neither list.
    ///
    /// `progress` is attached only while it is this attempt's; a snapshot of
    /// another tag belongs to an earlier attempt. A snapshot the wire cannot
    /// carry is left out (and logged) rather than failing every app's listing.
    pub(crate) fn new(
        app_id: String,
        tag: String,
        progress: Option<pumas_library::models::InstallationProgress>,
    ) -> Option<Self> {
        let progress = progress.filter(|progress| progress.tag.as_deref() == Some(tag.as_str()));
        if progress.as_ref().is_some_and(|progress| {
            progress.completed_at.is_some() && progress.success == Some(true)
        }) {
            return None;
        }
        let progress = match InstallationProgressOutcome::new(progress) {
            Ok(progress) => progress,
            Err(error) => {
                tracing::warn!(app_id = %app_id, tag = %tag, error = %error, "Runtime install progress left out");
                // An absent snapshot always encodes.
                InstallationProgressOutcome::new(None).ok()?
            }
        };
        Some(Self {
            app_id,
            tag,
            progress,
        })
    }
}

/// Producer-made samples for the desktop conformance tests.
#[cfg(any(feature = "export-contract", test))]
pub(crate) fn runtime_install_fixtures() -> pumas_library::Result<serde_json::Value> {
    let mut downloading = super::installation_progress_fixture();
    downloading.tag = Some("v1.1.1+cuda-13".into());
    let installs = [
        RuntimeInstall::new("torch".into(), "2.11.0".into(), None),
        RuntimeInstall::new(
            "llama-cpp".into(),
            "v1.1.1+cuda-13".into(),
            Some(downloading),
        ),
    ];
    let failures = vec![
        RuntimeInstallFailure::new(
            "sd-cpp".into(),
            "master-1257-9496c7b".into(),
            "2026-12-22T10:00:00+00:00".into(),
            "Installation failed: no release asset for this host".into(),
        ),
        RuntimeInstallFailure::new(
            "basalt".into(),
            "v0.4.0".into(),
            "2026-12-22T09:00:00+00:00".into(),
            "Network error: connection refused".into(),
        ),
    ];
    let installs = RuntimeInstallsOutcome::new(
        installs
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| pumas_library::PumasError::Other("fixture install finished".into()))?,
        failures,
    );
    serde_json::to_value(serde_json::json!({
        "runtime_installs": installs,
        "runtime_installs_empty": RuntimeInstallsOutcome::new(Vec::new(), Vec::new()),
        "runtime_install_failure_dismissed": DismissRuntimeInstallFailureOutcome::dismissed(),
        "runtime_install_failure_not_kept": DismissRuntimeInstallFailureOutcome::not_kept(
            "stable-diffusion.cpp",
            "2026-12-22T10:00:00+00:00",
        ),
    }))
    .map_err(|error| pumas_library::PumasError::Other(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_keep_their_wire_shape_in_app_order() {
        let fixtures = runtime_install_fixtures().unwrap();
        assert_eq!(
            fixtures["runtime_installs_empty"],
            serde_json::json!({"success": true, "installs": [], "failures": []})
        );
        let installs = fixtures["runtime_installs"]["installs"].as_array().unwrap();
        let apps: Vec<_> = installs.iter().map(|install| &install["app_id"]).collect();
        assert_eq!(apps, ["llama-cpp", "torch"]);
        assert_eq!(installs[0]["tag"], "v1.1.1+cuda-13");
        assert_eq!(installs[0]["progress"]["tag"], "v1.1.1+cuda-13");
        assert_eq!(installs[0]["progress"]["downloadActive"], true);
        assert_eq!(installs[1]["progress"], serde_json::Value::Null);
    }

    #[test]
    fn failures_keep_their_wire_shape_in_app_order() {
        let fixtures = runtime_install_fixtures().unwrap();
        let failures = fixtures["runtime_installs"]["failures"].as_array().unwrap();
        let apps: Vec<_> = failures.iter().map(|failure| &failure["app_id"]).collect();
        assert_eq!(apps, ["basalt", "sd-cpp"]);
        assert_eq!(
            failures[1],
            serde_json::json!({
                "app_id": "sd-cpp",
                "tag": "master-1257-9496c7b",
                "started_at": "2026-12-22T10:00:00+00:00",
                "error": "Installation failed: no release asset for this host",
            })
        );
    }

    #[test]
    fn a_dismissal_that_clears_nothing_says_why() {
        let fixtures = runtime_install_fixtures().unwrap();
        assert_eq!(
            fixtures["runtime_install_failure_dismissed"],
            serde_json::json!({"success": true, "dismissed": true})
        );
        let refused = &fixtures["runtime_install_failure_not_kept"];
        assert_eq!(refused["dismissed"], false);
        assert!(refused["reason"]
            .as_str()
            .unwrap()
            .starts_with("stable-diffusion.cpp keeps no failed install"));
    }

    #[test]
    fn progress_of_another_attempt_is_not_attached() {
        let mut other = super::super::installation_progress_fixture();
        other.tag = Some("b1".into());
        other.completed_at = Some("done".into());
        let install = RuntimeInstall::new("llama-cpp".into(), "b2".into(), Some(other)).unwrap();
        assert!(serde_json::to_value(&install).unwrap()["progress"].is_null());
    }

    #[test]
    fn an_attempt_its_progress_reports_finished_is_not_listed() {
        let mut finished = super::super::installation_progress_fixture();
        finished.tag = Some("b2".into());
        finished.completed_at = Some("done".into());
        finished.success = Some(true);
        assert!(RuntimeInstall::new("llama-cpp".into(), "b2".into(), Some(finished)).is_none());
    }

    #[test]
    fn an_attempt_its_progress_reports_failed_is_listed_until_it_ends() {
        let mut failed = super::super::installation_progress_fixture();
        failed.tag = Some("b2".into());
        failed.completed_at = Some("done".into());
        failed.success = Some(false);
        failed.error = Some("refused".into());
        let install = RuntimeInstall::new("llama-cpp".into(), "b2".into(), Some(failed)).unwrap();
        assert_eq!(install.tag, "b2");
    }

    #[test]
    fn a_snapshot_the_wire_cannot_carry_lists_the_install_without_progress() {
        let mut oversized = super::super::installation_progress_fixture();
        oversized.tag = Some("b2".into());
        oversized.total_size = Some(u64::MAX);
        let install =
            RuntimeInstall::new("llama-cpp".into(), "b2".into(), Some(oversized)).unwrap();
        let wire = serde_json::to_value(&install).unwrap();
        assert_eq!(wire["tag"], "b2");
        assert!(wire["progress"].is_null());
    }
}
