//! Files that unfinished S3 imports left on the disk, and discarding them.
use super::{validate_s3_id, PublicError};
use serde::{Deserialize, Serialize};

#[cfg(feature = "export-contract")]
const UUID: &str = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";
#[cfg(feature = "export-contract")]
const DECIMAL: &str = "^(0|[1-9][0-9]{0,19})$";

/// Names one import. A path is never accepted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct S3DiscardParams {
    #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
    pub operation_id: String,
}
impl S3DiscardParams {
    pub(crate) fn validate(&self) -> Result<(), PublicError> {
        validate_s3_id(&self.operation_id)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum S3LeftoversOutcome {
    Listed {
        leftovers: Vec<S3LeftoverWire>,
        /// More leftovers, smaller than those listed, that did not fit.
        omitted: u32,
    },
    Failed {
        error: PublicError,
    },
    /// This build has no S3 support.
    #[cfg_attr(feature = "s3", allow(dead_code))]
    Unavailable,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct S3LeftoverWire {
    #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
    pub operation_id: Option<String>,
    pub state: S3LeftoverStateWire,
    /// The working folder on this computer.
    pub path: String,
    pub file_count: u32,
    #[cfg_attr(feature = "export-contract", schemars(regex(pattern = DECIMAL)))]
    pub bytes: String,
    pub largest_file: Option<String>,
    pub model_id: Option<String>,
    pub refusal: Option<S3DiscardRefusalWire>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum S3LeftoverStateWire {
    Incomplete,
    NotPublished,
    Published,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct S3DiscardRefusalWire {
    pub reason: S3DiscardRefusalReasonWire,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum S3DiscardRefusalReasonWire {
    Running,
    Publishing,
    Discarding,
    NoRecord,
    RecordMismatch,
    Unreadable,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum S3DiscardOutcomeWire {
    Discarded {
        #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
        operation_id: String,
        #[cfg_attr(feature = "export-contract", schemars(regex(pattern = DECIMAL)))]
        freed_bytes: String,
    },
    /// Nothing was removed.
    Refused {
        #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
        operation_id: String,
        refusal: S3DiscardRefusalWire,
    },
    /// The import left nothing behind.
    NotFound {
        #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
        operation_id: String,
    },
    /// The removal failed and can be repeated; some files may be gone.
    Failed {
        #[cfg_attr(feature = "export-contract", schemars(regex(pattern = UUID)))]
        operation_id: String,
        error: PublicError,
    },
    Unavailable,
}
