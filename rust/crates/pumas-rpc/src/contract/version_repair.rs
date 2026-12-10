//! The repair of an installed version: what it would download, and starting
//! it. Today only a Linux llama.cpp CUDA build installed without its own CUDA
//! libraries needs one; the shapes do not name the runtime.

use serde::{Deserialize, Serialize};

/// `get_version_repair` and `repair_version` request: the app and the
/// installed version.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionRepairParams {
    pub(crate) app_id: String,
    pub(crate) tag: String,
}

/// `get_version_repair` reply: the repair the version needs, or `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionRepairOutcome {
    success: bool,
    repair: Option<VersionRepairPlan>,
}

/// What a repair downloads and why the version needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionRepairPlan {
    tag: String,
    /// Why the version needs a repair, for the user.
    reason: String,
    /// Bytes the repair downloads, as the package index lists them.
    download_bytes: u64,
    packages: Vec<VersionRepairPackage>,
}

/// One package a repair downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionRepairPackage {
    project: String,
    version: String,
    file: String,
    /// Bytes, when the package index lists them.
    size: Option<u64>,
}

/// `repair_version` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum RepairVersionOutcome {
    Started(RepairVersionStarted),
    Failed(RepairVersionFailed),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RepairVersionStarted {
    success: bool,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RepairVersionFailed {
    success: bool,
    error: String,
}

impl VersionRepairOutcome {
    pub(crate) fn new(repair: Option<VersionRepairPlan>) -> Self {
        Self {
            success: true,
            repair,
        }
    }
}

impl VersionRepairPlan {
    pub(crate) fn new(
        tag: String,
        reason: String,
        download_bytes: u64,
        packages: Vec<VersionRepairPackage>,
    ) -> Self {
        Self {
            tag,
            reason,
            download_bytes,
            packages,
        }
    }
}

impl VersionRepairPackage {
    pub(crate) fn new(project: String, version: String, file: String, size: Option<u64>) -> Self {
        Self {
            project,
            version,
            file,
            size,
        }
    }
}

impl RepairVersionOutcome {
    pub(crate) fn started(tag: &str) -> Self {
        Self::Started(RepairVersionStarted {
            success: true,
            message: format!("Repair of {tag} started"),
        })
    }

    pub(crate) fn failed(error: String) -> Self {
        Self::Failed(RepairVersionFailed {
            success: false,
            error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repair_replies_keep_their_wire_shapes() {
        assert_eq!(
            serde_json::to_value(VersionRepairOutcome::new(None)).unwrap(),
            serde_json::json!({"success": true, "repair": null})
        );
        let plan = VersionRepairPlan::new(
            "b12099+cuda-12".into(),
            "needs its CUDA libraries".into(),
            700,
            vec![VersionRepairPackage::new(
                "nvidia-cuda-runtime-cu12".into(),
                "12.9.79".into(),
                "nvidia_cuda_runtime_cu12-12.9.79.whl".into(),
                Some(700),
            )],
        );
        assert_eq!(
            serde_json::to_value(VersionRepairOutcome::new(Some(plan))).unwrap(),
            serde_json::json!({"success": true, "repair": {
                "tag": "b12099+cuda-12",
                "reason": "needs its CUDA libraries",
                "download_bytes": 700,
                "packages": [{
                    "project": "nvidia-cuda-runtime-cu12",
                    "version": "12.9.79",
                    "file": "nvidia_cuda_runtime_cu12-12.9.79.whl",
                    "size": 700
                }]
            }})
        );
        assert_eq!(
            serde_json::to_value(RepairVersionOutcome::started("b1")).unwrap(),
            serde_json::json!({"success": true, "message": "Repair of b1 started"})
        );
        assert_eq!(
            serde_json::to_value(RepairVersionOutcome::failed("no".into())).unwrap(),
            serde_json::json!({"success": false, "error": "no"})
        );
        let params: VersionRepairParams =
            serde_json::from_value(serde_json::json!({"app_id": "llama-cpp", "tag": "b1"}))
                .unwrap();
        assert_eq!(
            (params.app_id.as_str(), params.tag.as_str()),
            ("llama-cpp", "b1")
        );
        assert!(serde_json::from_value::<VersionRepairParams>(
            serde_json::json!({"app_id": "llama-cpp", "tag": "b1", "extra": 1})
        )
        .is_err());
    }
}
