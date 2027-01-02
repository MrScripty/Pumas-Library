//! The usage ledger's JSON-RPC methods (ADR 0018 section 7).

use super::shared::parse_params;
use crate::contract::{
    BudgetsOutcome, ClearUsageOutcome, RemoveBudgetParams, SetUsageSettingsParams,
    UsageReportOutcome, UsageSettingsOutcome,
};
use crate::server::AppState;
use pumas_library::usage::{
    BudgetInput, BudgetStatus, UsageError, UsageReportQuery, UsageSettings,
};
use serde_json::Value;

pub(crate) async fn get_usage_report(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let query: UsageReportQuery = parse_params("get_usage_report", params)?;
    let ledger = state.api.usage_ledger()?;
    let outcome = match ledger.report(query).await {
        Ok(report) => UsageReportOutcome {
            success: true,
            report: Some(report),
            settings: ledger.settings().await.ok(),
            reason: None,
            incomplete: ledger.unsaved(),
        },
        Err(error) => UsageReportOutcome {
            success: false,
            report: None,
            settings: None,
            reason: Some(error.to_string()),
            incomplete: None,
        },
    };
    Ok(serde_json::to_value(outcome)?)
}

pub(crate) async fn set_usage_settings(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetUsageSettingsParams { retention_days } = parse_params("set_usage_settings", params)?;
    let settings = UsageSettings { retention_days };
    let outcome = match state.api.usage_ledger()?.set_settings(settings).await {
        Ok(()) => UsageSettingsOutcome {
            success: true,
            settings: Some(settings),
            reason: None,
        },
        Err(error) => UsageSettingsOutcome {
            success: false,
            settings: None,
            reason: Some(error.to_string()),
        },
    };
    Ok(serde_json::to_value(outcome)?)
}

pub(crate) async fn clear_usage_records(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let outcome = match state.api.usage_ledger()?.clear().await {
        Ok(cleared) => ClearUsageOutcome {
            success: true,
            cleared,
            reason: None,
        },
        Err(error) => ClearUsageOutcome {
            success: false,
            cleared: 0,
            reason: Some(error.to_string()),
        },
    };
    Ok(serde_json::to_value(outcome)?)
}

fn budgets(outcome: Result<Vec<BudgetStatus>, UsageError>) -> pumas_library::Result<Value> {
    let outcome = match outcome {
        Ok(budgets) => BudgetsOutcome {
            success: true,
            budgets: Some(budgets),
            reason: None,
        },
        Err(error) => BudgetsOutcome {
            success: false,
            budgets: None,
            reason: Some(error.to_string()),
        },
    };
    Ok(serde_json::to_value(outcome)?)
}

pub(crate) async fn get_budgets(state: &AppState, _params: &Value) -> pumas_library::Result<Value> {
    budgets(state.api.usage_ledger()?.budgets().await)
}

pub(crate) async fn set_budget(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let input: BudgetInput = parse_params("set_budget", params)?;
    budgets(state.api.usage_ledger()?.set_budget(input).await)
}

pub(crate) async fn remove_budget(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let RemoveBudgetParams { id } = parse_params("remove_budget", params)?;
    budgets(state.api.usage_ledger()?.remove_budget(&id).await)
}
