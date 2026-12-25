//! Money as whole numbers, so that sums are exact in any order.

use crate::remote_providers::pricing::Amount;
use serde::{Deserialize, Serialize};

const PER_UNIT: u64 = 1_000_000_000;

/// Billionths of a currency's unit. One request's cost is rounded up to the
/// next of them, which is less than any price is worth reading for.
///
/// It fits SQLite's integers: at most about nine billion units.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Nanos(u64);

impl Nanos {
    pub const ZERO: Self = Self(0);

    /// `None` when it is more than a record can hold.
    pub fn new(nanos: u128) -> Option<Self> {
        i64::try_from(nanos)
            .ok()
            .and_then(|nanos| u64::try_from(nanos).ok())
            .map(Self)
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        Self::new(u128::from(self.0) + u128::from(other.0))
    }

    /// `amount` of the currency for each `per` of a unit, times `count` of
    /// it, rounded up. `None` when the result is more than a record can hold.
    pub fn of(amount: Amount, count: u64, per: u64) -> Option<Self> {
        Parts::of(amount, count, per)?.rounded_up()
    }

    /// An amount a person or a provider states (`5`, `0.0125`), rounded up.
    pub fn parse(text: &str) -> Option<Self> {
        Self::of(Amount::parse(text)?, 1, 1)
    }
}

/// An amount in billionths of a nano, for adding up the parts of a price:
/// rounding each part to a nano would make the sum more than the whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Parts(u128);

impl Parts {
    pub const ZERO: Self = Self(0);
    /// Decimals after the currency's unit.
    const DECIMALS: u32 = 18;

    /// As [`Nanos::of`].
    pub fn of(amount: Amount, count: u64, per: u64) -> Option<Self> {
        let (digits, scale) = amount.parts();
        if digits == 0 || count == 0 {
            return Some(Self::ZERO);
        }
        let mut whole = digits.checked_mul(count.into())?;
        whole = whole.checked_mul(10u128.pow(Self::DECIMALS.saturating_sub(scale)))?;
        // Dividing step by step, rounded up each time, ends at the same
        // number as dividing by the product at once.
        for _ in Self::DECIMALS..scale {
            whole = whole.div_ceil(10);
        }
        Some(Self(whole.div_ceil(u128::from(per.max(1)))))
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }

    /// `None` when it is more than a record can hold.
    pub fn rounded_up(self) -> Option<Nanos> {
        Nanos::new(self.0.div_ceil(u128::from(PER_UNIT)))
    }
}

/// `nanos` as a decimal amount: at least two decimals, and no more than are
/// needed.
pub fn amount_text(nanos: u128) -> String {
    let whole = nanos / u128::from(PER_UNIT);
    let rest = format!("{:09}", nanos % u128::from(PER_UNIT));
    let rest = rest.trim_end_matches('0');
    format!("{whole}.{rest:0<2}")
}

impl std::fmt::Display for Nanos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&amount_text(self.0.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_times_a_count_is_exact_and_rounded_up_once() {
        let of = |amount: &str, count, per| Nanos::of(Amount::parse(amount).unwrap(), count, per);
        // $3 for a million tokens.
        assert_eq!(of("3", 1_000, 1_000_000), Nanos::new(3_000_000));
        assert_eq!(of("0.15", 1, 1_000_000), Nanos::new(150));
        // A third of a nano, and less than any.
        assert_eq!(of("1", 1, 3_000_000_000), Nanos::new(1));
        assert_eq!(of("1e-50", 1, 1), Nanos::new(1));
        assert_eq!(of("0", u64::MAX, 1), Some(Nanos::ZERO));
        // More than a record holds.
        assert_eq!(of("99999999999", 1, 1), None);
        assert_eq!(of("5", u64::MAX, 1), None);
        assert_eq!(Nanos::parse("-1"), None);
    }

    #[test]
    fn amounts_read_as_money() {
        for (text, shown) in [("5", "5.00"), ("0.0125", "0.0125"), ("1.5", "1.50")] {
            assert_eq!(Nanos::parse(text).unwrap().to_string(), shown);
        }
        assert_eq!(Nanos::new(1).unwrap().to_string(), "0.000000001");
    }
}
