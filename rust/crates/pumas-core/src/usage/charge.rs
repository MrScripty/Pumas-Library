//! What a remote request may cost, and what it did (ADR 0018 section 7).
//!
//! A record's `details` holds this as JSON. Before a request is sent its
//! upper bound is reserved, and the row on the disk already says `unsettled`:
//! if Pumas is killed, the whole reservation stays charged without anything
//! having to be written then.

use super::money::Nanos;
use super::AskedFor;
use crate::remote_providers::pricing::PriceOrigin;
use serde::{Deserialize, Serialize};

/// The currency budgets and spend caps are in.
pub const BUDGET_CURRENCY: &str = "USD";

/// What counts against budgets. A part that is not known is absent, never
/// zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Charge {
    /// Billionths of `currency`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<Nanos>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Input and output tokens together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<u64>,
    pub requests: u64,
}

/// An answer can state any number. No request uses a quadrillion of anything,
/// and thousands of that still add up within SQLite's integers.
pub(super) const MOST_COUNTED: u64 = 1_000_000_000_000_000;

/// Nor does any cost a million.
pub(super) const MOST_COST: u64 = 1_000_000_000_000_000;

/// `stated`, unless no request can have used that many.
fn count(stated: Option<u64>) -> Option<u64> {
    stated.filter(|count| *count < MOST_COUNTED)
}

/// Where a request's cost comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// The provider's answer states it.
    ProviderReported,
    /// The reported usage times the prices the reservation was made with.
    Computed,
    /// The provider charges no money.
    Free,
    /// Nothing says what it cost.
    Unknown,
}

/// The prices a cost was reserved and computed with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceBasis {
    pub origin: PriceOrigin,
    /// When they were read or entered. RFC 3339.
    pub observed_at: String,
}

/// What a request cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestCost {
    /// Billionths of `unit`; absent when it is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Nanos>,
    /// The currency.
    pub unit: String,
    pub source: CostSource,
    /// For a computed cost, the prices' source and time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prices: Option<PriceBasis>,
}

/// How a reservation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SettlementKind {
    /// The provider may still bill it: all of it stays charged.
    Unsettled,
    /// The charge is what the request used.
    Settled,
    /// The provider did not run the request.
    Released,
}

/// What is known when a request that had a reservation is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settlement {
    /// The provider was not reached, or refused to run the request, with this
    /// HTTP status.
    Released { refused_with: Option<u16> },
    /// The answer ended with what was used.
    Used {
        cost: RequestCost,
        tokens: Option<u64>,
        images: Option<u64>,
    },
}

/// A record's `details`. An absent part does not apply to the record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Details {
    /// Taken over from an earlier version's counters.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub carried_over: bool,
    /// The upper bound that was reserved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserved: Option<Charge>,
    /// What counts against budgets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charged: Option<Charge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement: Option<SettlementKind>,
    /// The HTTP status the provider refused with, when the reservation was
    /// given back for that. A proxy on the way can send 503 after the model
    /// began, so the owner can look for these on the provider's bill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused_with: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<RequestCost>,
    /// It cost more than was reserved.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overrun: bool,
    /// Why a shared caller was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_for: Option<AskedFor>,
}

impl Details {
    /// The record of a request whose `reserved` is held.
    pub(super) fn held(reserved: Charge) -> Self {
        let most = |bound: Option<u64>| bound.map(|bound| bound.min(MOST_COUNTED));
        let reserved = Charge {
            tokens: most(reserved.tokens),
            images: most(reserved.images),
            ..reserved
        };
        Self {
            charged: Some(reserved.clone()),
            reserved: Some(reserved),
            settlement: Some(SettlementKind::Unsettled),
            ..Self::default()
        }
    }

    /// The same record once the request is over. Without a settlement all of
    /// the reservation stays charged.
    pub(super) fn ended(reserved: Charge, settlement: Option<Settlement>) -> Self {
        let held = Self::held(reserved);
        match settlement {
            None => held,
            Some(Settlement::Released { refused_with }) => Self {
                refused_with,
                charged: Some(Charge::default()),
                settlement: Some(SettlementKind::Released),
                ..held
            },
            Some(Settlement::Used {
                mut cost,
                tokens,
                images,
            }) => {
                cost.amount = cost.amount.filter(|amount| amount.get() < MOST_COST);
                let bound = held.reserved.clone().unwrap_or_default();
                // Amounts in two currencies cannot be compared. Nothing is
                // nothing in any.
                let comparable = bound.cost.is_none_or(|reserved| reserved == Nanos::ZERO)
                    || bound.currency.as_ref() == Some(&cost.unit);
                let known = cost.amount.filter(|_| comparable);
                Self {
                    overrun: bound.cost.is_some() && known > bound.cost,
                    // What is not known is charged as reserved.
                    charged: Some(Charge {
                        currency: match known {
                            Some(_) => Some(cost.unit.clone()),
                            None => bound.currency,
                        },
                        cost: known.or(bound.cost),
                        tokens: count(tokens).or(bound.tokens),
                        images: count(images).or(bound.images),
                        requests: 1,
                    }),
                    settlement: Some(SettlementKind::Settled),
                    cost: Some(cost),
                    ..held
                }
            }
        }
    }

    pub(super) fn json(&self) -> String {
        // Only text, numbers and flags: it cannot fail.
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}
