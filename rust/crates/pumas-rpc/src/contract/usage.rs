//! The usage ledger's JSON-RPC methods (ADR 0018 section 7), for the
//! desktop: the report, how long records are kept, and clearing them.

use pumas_library::usage::{BudgetStatus, UsageReport, UsageSettings};
use serde::{Deserialize, Serialize};

/// `get_usage_report`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UsageReportOutcome {
    pub(crate) success: bool,
    pub(crate) report: Option<UsageReport>,
    /// How long records are kept.
    pub(crate) settings: Option<UsageSettings>,
    /// Why there is no report: the query is not valid, or the ledger cannot
    /// be used and requests are not being recorded.
    pub(crate) reason: Option<String>,
    /// Why requests are missing from the report, when some could not be
    /// recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) incomplete: Option<String>,
}

/// `set_usage_settings`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetUsageSettingsParams {
    /// Delete records older than this many days, now and from now on; null
    /// keeps them until they are cleared.
    pub(crate) retention_days: Option<u32>,
}

/// `set_usage_settings`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UsageSettingsOutcome {
    pub(crate) success: bool,
    pub(crate) settings: Option<UsageSettings>,
    pub(crate) reason: Option<String>,
}

/// `clear_usage_records`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ClearUsageOutcome {
    pub(crate) success: bool,
    /// How many requests the deleted records stood for.
    pub(crate) cleared: u64,
    pub(crate) reason: Option<String>,
}

/// `remove_budget`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveBudgetParams {
    pub(crate) id: String,
}

/// `get_budgets`, `set_budget` and `remove_budget`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct BudgetsOutcome {
    pub(crate) success: bool,
    /// Every budget with what is left of it. Absent when they cannot be read
    /// or the change was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) budgets: Option<Vec<BudgetStatus>>,
    pub(crate) reason: Option<String>,
}
