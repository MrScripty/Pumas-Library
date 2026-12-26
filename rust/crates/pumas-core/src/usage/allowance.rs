//! What the owner's budgets leave a caller, for something that has to be
//! known before there is a request (ADR 0018 section 6): whether a cloud
//! model can be offered to a connector's network.

use super::budget::{fits_budget, Budget, Sum, Totals, UpperBound};
use crate::access::Principal;
use chrono::{DateTime, Local};

/// The budgets that cover one caller's use of one provider, and what is used
/// of each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowance {
    pub(super) budgets: Vec<(Budget, Totals)>,
    pub(super) at: DateTime<Local>,
}

/// Why a request that can use so much has no room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shortfall {
    /// A budget is smaller than the request, or cannot count it. Waiting does
    /// not help.
    Never(String),
    /// Too much of a budget is spent. It has room again when it resets.
    Spent(String),
}

impl Shortfall {
    /// For the owner.
    pub fn reason(&self) -> &str {
        match self {
            Self::Never(reason) | Self::Spent(reason) => reason,
        }
    }
}

impl Allowance {
    /// Whether a request that can use `bound` has room beside what is spent.
    /// What running requests hold does not count: most of it is given back.
    pub fn room_for(&self, bound: &UpperBound) -> Result<(), Shortfall> {
        for (budget, totals) in &self.budgets {
            let fits = |settled: Sum| {
                let totals = Totals {
                    settled,
                    held: Sum::default(),
                };
                fits_budget(budget, &totals, bound, self.at, true).map_err(|no| no.reason)
            };
            fits(Sum::default()).map_err(|reason| {
                Shortfall::Never(match budget.is_over(bound) {
                    Some((most, limit)) => format!(
                        "one request can use up to {most}, which is more than the whole budget \
                         of {limit}"
                    ),
                    None => reason,
                })
            })?;
            fits(totals.settled.clone()).map_err(Shortfall::Spent)?;
        }
        Ok(())
    }

    /// Whether more is spent and held than a budget allows, as after the owner
    /// lowered it.
    pub fn is_overdrawn(&self) -> bool {
        self.budgets
            .iter()
            .any(|(budget, totals)| budget.is_overdrawn(totals))
    }
}

/// Whether `budget` is a limit in money that the owner set for `principal`
/// itself, and covers `provider`.
pub(super) fn is_own_in_money(budget: &Budget, principal: &Principal, provider: &str) -> bool {
    budget.principal.as_deref() == Some(principal.to_string().as_str())
        && budget
            .provider
            .as_deref()
            .is_none_or(|covered| covered == provider)
        && matches!(budget.limit, super::BudgetLimit::Usd { .. })
}
