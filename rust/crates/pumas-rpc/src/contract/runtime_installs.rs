//! The runtime installations in progress across every version-managed app.
//!
//! The desktop lists these with model downloads, so an install stays visible
//! (and reachable) after the user leaves the version manager or reloads.
//! The shapes do not name a runtime: every version-managed app is listed the
//! same way. Adding an app or a field is additive.

use super::InstallationProgressOutcome;
use serde::Serialize;

/// `list_runtime_installs` reply.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeInstallsOutcome {
    success: bool,
    /// One entry per app with an installation in progress, ordered by app id.
    installs: Vec<RuntimeInstall>,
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
    pub(crate) fn new(mut installs: Vec<RuntimeInstall>) -> Self {
        installs.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        Self {
            success: true,
            installs,
        }
    }
}

impl RuntimeInstall {
    /// The installation of `tag` that `app_id` reports as running, or `None`
    /// once its own progress says it has finished: the app still names the
    /// tag while its installer unwinds, but the attempt is over.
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
        if progress
            .as_ref()
            .is_some_and(|progress| progress.completed_at.is_some())
        {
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
    let installs = RuntimeInstallsOutcome::new(
        installs
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| pumas_library::PumasError::Other("fixture install finished".into()))?,
    );
    serde_json::to_value(serde_json::json!({
        "runtime_installs": installs,
        "runtime_installs_empty": RuntimeInstallsOutcome::new(Vec::new()),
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
            serde_json::json!({"success": true, "installs": []})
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
