//! The usage ledger (ADR 0018 section 7): one record for each request that
//! names a model, on every route.
//!
//! A record holds counts, identifiers and codes. It never holds prompt, file
//! or answer content: nothing here takes any, and a refusal is recorded by
//! its code, not its message, which can quote a request.
//!
//! [`UsageLedger`] writes to `launcher-data/usage/ledger.db` on a thread of
//! its own, so recording never waits for the disk. What is recorded before a
//! [`UsageLedger::report`] is asked for is in it.

mod allowance;
mod budget;
mod charge;
mod fold;
mod ledger;
mod money;
mod record;
mod report;

#[cfg(test)]
mod allowance_tests;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod fold_tests;
#[cfg(test)]
mod tests;

pub use allowance::{Allowance, Shortfall};
pub use budget::{
    Budget, BudgetInput, BudgetLimit, BudgetPeriod, BudgetStatus, SpendCaps, SpendRefusal,
    SpendRefusalKind, UpperBound, APP_MAX_COST_HEADER, GROUP_MAX_COST_HEADER, MAX_COST_HEADER,
};
pub use charge::{Charge, CostSource, PriceBasis, RequestCost, Settlement, BUDGET_CURRENCY};
pub use ledger::{OpenRecord, UsageLedger, LEDGER_FILE};
pub use money::{amount_text, Nanos, Parts};
pub use record::{
    AskedFor, CarriedOver, ConnectorScope, Label, Outcome, RequestStart, UsageAmounts, UsageUnit,
    APP_HEADER, GROUP_HEADER, REFUSED_BY_CONNECTOR,
};
pub use report::{
    ConnectorCount, ConnectorTotals, CostTotal, GroupBy, OverrunTotal, ReservedTotal, UsageFilter,
    UsageReport, UsageReportQuery, UsageReportRow, UsageSettings, UsageTotals,
};

/// Why the ledger could not answer or change. The reason is safe to show the
/// owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError {
    /// The request itself is not valid, rather than the ledger unavailable.
    invalid: bool,
    reason: String,
}

impl UsageError {
    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self {
            invalid: true,
            reason: reason.into(),
        }
    }

    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            invalid: false,
            reason: reason.into(),
        }
    }

    pub fn is_invalid(&self) -> bool {
        self.invalid
    }
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for UsageError {}

impl From<rusqlite::Error> for UsageError {
    fn from(error: rusqlite::Error) -> Self {
        Self::unavailable(format!("the usage ledger failed: {error}"))
    }
}
