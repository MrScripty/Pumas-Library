//! Prices as their source states them (ADR 0018 section 5).
//!
//! Amounts are exact decimal strings; no price passes through a float. A
//! price Pumas cannot read is left out, with its reason, and never guessed.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::plugins::remote_provider::{ConditionRule, PriceUnit, RemoteModality};

/// The scale token prices are shown in.
pub const PER_MILLION: u64 = 1_000_000;

/// A non-negative decimal amount, kept exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Amount {
    digits: u128,
    /// Digits after the decimal point.
    scale: u32,
}

impl Amount {
    pub const ZERO: Self = Self {
        digits: 0,
        scale: 0,
    };

    /// Reads `1`, `0.125`, `1,000.50` or `1.5e-7`. `None` for anything else,
    /// a negative amount included.
    pub fn parse(text: &str) -> Option<Self> {
        let (number, exponent) = match text.split_once(['e', 'E']) {
            Some((number, exponent)) => (number, exponent.parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let whole = if whole.contains(',') {
            ungrouped(whole)?
        } else {
            whole.to_string()
        };
        if whole.is_empty() || (number.contains('.') && fraction.is_empty()) {
            return None;
        }
        let digits = format!("{whole}{fraction}");
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let amount = Self {
            digits: digits.parse().ok()?,
            scale: u32::try_from(fraction.len()).ok()?,
        };
        match exponent {
            0 => Some(amount),
            1.. => amount.shifted(exponent.unsigned_abs()),
            _ => Some(Self {
                scale: amount.scale.checked_add(exponent.unsigned_abs())?,
                ..amount
            }),
        }
        .map(Self::trimmed)
    }

    /// The amount times ten to the `places`.
    pub fn shifted(self, places: u32) -> Option<Self> {
        if places <= self.scale {
            return Some(
                Self {
                    scale: self.scale - places,
                    ..self
                }
                .trimmed(),
            );
        }
        let digits = self
            .digits
            .checked_mul(10u128.checked_pow(places - self.scale)?)?;
        Some(Self { digits, scale: 0 })
    }

    fn trimmed(mut self) -> Self {
        while self.scale > 0 && self.digits.is_multiple_of(10) {
            self.digits /= 10;
            self.scale -= 1;
        }
        self
    }
}

impl std::fmt::Display for Amount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scale = self.scale as usize;
        let digits = format!("{:0>width$}", self.digits, width = scale + 1);
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        if fraction.is_empty() {
            f.write_str(whole)
        } else {
            write!(f, "{whole}.{fraction}")
        }
    }
}

/// `1,234,567` as `1234567`; `None` when the commas do not group thousands.
pub(super) fn ungrouped(text: &str) -> Option<String> {
    let mut groups = text.split(',');
    let first = groups.next()?;
    let digits = |group: &str| group.bytes().all(|byte| byte.is_ascii_digit());
    if first.is_empty() || first.len() > 3 || !digits(first) {
        return None;
    }
    let mut joined = first.to_string();
    for group in groups {
        if group.len() != 3 || !digits(group) {
            return None;
        }
        joined.push_str(group);
    }
    Some(joined)
}

/// What a price depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PriceCondition {
    /// The condition in words, from the source.
    pub description: String,
    /// The provider's service tier or mode, such as a batch tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modalities: Vec<RemoteModality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_seconds: Option<u64>,
    /// Applies to prompts of at most this many tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_up_to: Option<u64>,
    /// Applies to prompts of more than this many tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_over: Option<u64>,
    /// First day the price applies (`YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    /// Last day the price applies (`YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_through: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_window: Option<UtcWindow>,
}

/// A daily window in UTC, from `start` up to but not including `end`. It
/// wraps past midnight when `end` is not after `start`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UtcWindow {
    /// `HH:MM`.
    pub start: String,
    /// `HH:MM`.
    pub end: String,
    /// The provider's own day names or numbers; empty means every day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<String>,
}

impl PriceCondition {
    fn described(mut self, text: String) -> Self {
        if self.description.is_empty() {
            self.description = text;
        } else if !text.is_empty() && !self.description.contains(&text) {
            self.description = format!("{}, {text}", self.description);
        }
        self
    }

    /// Both conditions together, or why they cannot hold together.
    pub fn and(self, other: Self) -> Result<Self, String> {
        fn one<T: PartialEq + std::fmt::Debug>(
            a: Option<T>,
            b: Option<T>,
        ) -> Result<Option<T>, String> {
            match (a, b) {
                (Some(a), Some(b)) if a != b => Err(format!(
                    "the source gives two different conditions for one price: {a:?} and {b:?}"
                )),
                (a, b) => Ok(a.or(b)),
            }
        }
        let text = other.description.clone();
        let modalities = one(
            (!self.modalities.is_empty()).then(|| self.modalities.clone()),
            (!other.modalities.is_empty()).then(|| other.modalities.clone()),
        )?
        .unwrap_or_default();
        Ok(Self {
            description: self.description,
            tier: one(self.tier, other.tier)?,
            modalities,
            cache_ttl_seconds: one(self.cache_ttl_seconds, other.cache_ttl_seconds)?,
            prompt_tokens_up_to: one(self.prompt_tokens_up_to, other.prompt_tokens_up_to)?,
            prompt_tokens_over: one(self.prompt_tokens_over, other.prompt_tokens_over)?,
            valid_from: one(self.valid_from, other.valid_from)?,
            valid_through: one(self.valid_through, other.valid_through)?,
            utc_window: one(self.utc_window, other.utc_window)?,
        }
        .described(text))
    }

    /// A manifest rule as a condition, with the prompt lengths and the
    /// explaining sentence read from the page.
    pub(super) fn from_rule(
        rule: &ConditionRule,
        thresholds: &BTreeMap<String, Result<u64, String>>,
        sentence: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let tokens = |id: &Option<String>| -> Result<Option<u64>, String> {
            id.as_ref()
                .map(|id| {
                    thresholds
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| Err(format!("the prompt length {id:?} is not declared")))
                })
                .transpose()
        };
        let mut description = rule.description.clone();
        if let Some(sentence) = rule.stated_in.as_deref().and_then(sentence) {
            description = format!("{description}: {sentence}");
        }
        Ok(Self {
            description,
            tier: rule.tier.clone(),
            modalities: rule.modalities.clone(),
            cache_ttl_seconds: rule.cache_ttl_seconds,
            prompt_tokens_up_to: tokens(&rule.prompt_up_to)?,
            prompt_tokens_over: tokens(&rule.prompt_over)?,
            ..Self::default()
        })
    }

    /// The same condition without its wording, to compare two prices.
    fn key(&self) -> Self {
        Self {
            description: if self.is_typed() {
                String::new()
            } else {
                self.description.clone()
            },
            ..self.clone()
        }
    }

    fn is_typed(&self) -> bool {
        *self
            != Self {
                description: self.description.clone(),
                ..Self::default()
            }
    }

    fn applies_on(&self, today: NaiveDate) -> bool {
        let day = |text: &Option<String>| {
            text.as_deref()
                .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
        };
        day(&self.valid_from).is_none_or(|from| today >= from)
            && day(&self.valid_through).is_none_or(|through| today <= through)
    }
}

/// One price: `amount` of the currency for `per` of the unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct Price {
    pub unit: PriceUnit,
    pub per: u64,
    /// A decimal string, exact.
    pub amount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<PriceCondition>,
}

impl Price {
    /// `amount` for `per` units. A token price for one token is restated per
    /// million, exactly.
    pub fn new(
        unit: PriceUnit,
        per: u64,
        amount: Amount,
        condition: Option<PriceCondition>,
    ) -> Option<Self> {
        let (per, amount) = if unit.is_token() && per == 1 {
            (PER_MILLION, amount.shifted(6)?)
        } else {
            (per, amount)
        };
        Some(Self {
            unit,
            per,
            amount: amount.to_string(),
            condition,
        })
    }

    fn key(&self) -> (PriceUnit, Option<PriceCondition>) {
        (self.unit, self.condition.as_ref().map(PriceCondition::key))
    }
}

/// Where a price came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PriceOrigin {
    /// The provider's model list.
    Catalog,
    /// The provider's published price list.
    PriceList,
    /// The provider charges no money for any model.
    Free,
    /// The owner entered it.
    Owner,
}

/// One model's prices from one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelPricing {
    pub source: PriceOrigin,
    /// The page or model list the prices were read from; for `free`, the
    /// page where the provider says it charges nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    pub currency: String,
    /// When the source was read, or when the owner entered the price.
    /// RFC 3339.
    pub observed_at: String,
    /// Empty only for `free`, where every unit costs zero.
    pub prices: Vec<Price>,
    /// Prices the source states that Pumas could not read, with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<String>,
    /// Why these are the last prices read and not the current ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
}

/// The input and output price to show in one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct HeadlinePrice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Price>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Price>,
    /// Other prices apply under conditions listed in `prices`.
    pub varies: bool,
}

impl ModelPricing {
    /// The standard text price today. The shortest prompts' price is taken
    /// where the price depends on the prompt's length, and a price outside
    /// any time window before one inside it.
    pub fn headline(&self, now: DateTime<Utc>) -> HeadlinePrice {
        let today = now.date_naive();
        let pick = |unit: PriceUnit| {
            self.prices
                .iter()
                .filter(|price| price.unit == unit)
                .filter(|price| {
                    price.condition.as_ref().is_none_or(|condition| {
                        condition.tier.is_none()
                            && condition.applies_on(today)
                            && (condition.modalities.is_empty()
                                || condition.modalities.contains(&RemoteModality::Text))
                    })
                })
                .min_by_key(|price| {
                    price.condition.as_ref().map_or((0, false, false), |c| {
                        (
                            c.prompt_tokens_over.unwrap_or(0),
                            c.utc_window.is_some(),
                            // Conditions known only by their wording (such
                            // as an off-peak row) come after plain prices.
                            !c.is_typed(),
                        )
                    })
                })
                .cloned()
        };
        let (input, output) = (pick(PriceUnit::InputToken), pick(PriceUnit::OutputToken));
        let varies = self.prices.iter().any(|price| {
            matches!(price.unit, PriceUnit::InputToken | PriceUnit::OutputToken)
                && Some(price) != input.as_ref()
                && Some(price) != output.as_ref()
        });
        HeadlinePrice {
            input,
            output,
            varies,
        }
    }
}

/// `prices` without repeats. Two amounts for one unit and condition cancel
/// each other, with a note, since the source does not say which holds.
pub(super) fn consistent(prices: Vec<Price>, unread: &mut Vec<String>) -> Vec<Price> {
    let mut kept: Vec<Price> = Vec::new();
    let mut disputed = Vec::new();
    for price in prices {
        let key = price.key();
        if disputed.contains(&key) {
            continue;
        }
        match kept.iter().position(|known| known.key() == key) {
            None => kept.push(price),
            Some(at) if (kept[at].per, &kept[at].amount) == (price.per, &price.amount) => {}
            Some(at) => {
                unread.push(format!(
                    "the source gives both {} and {} for one unit ({}), so neither is used",
                    kept[at].amount,
                    price.amount,
                    unit_name(price.unit)
                ));
                kept.remove(at);
                disputed.push(key);
            }
        }
    }
    kept
}

pub(super) fn unit_name(unit: PriceUnit) -> &'static str {
    match unit {
        PriceUnit::InputToken => "input tokens",
        PriceUnit::CachedInputToken => "cached input tokens",
        PriceUnit::CacheWriteToken => "cache write tokens",
        PriceUnit::CacheStorageTokenHour => "cached tokens per hour",
        PriceUnit::OutputToken => "output tokens",
        PriceUnit::ReasoningToken => "reasoning tokens",
        PriceUnit::InputImage => "input images",
        PriceUnit::OutputImage => "output images",
        PriceUnit::WebSearch => "web searches",
        PriceUnit::Request => "requests",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(text: &str) -> String {
        Amount::parse(text).unwrap().to_string()
    }

    #[test]
    fn amounts_are_exact_decimals() {
        for (text, expected) in [
            ("4.00", "4"),
            ("0.125", "0.125"),
            ("1,000.50", "1000.5"),
            ("0.00", "0"),
            ("1.5e-7", "0.00000015"),
            ("2e3", "2000"),
            ("0.0000000416666666666667", "0.0000000416666666666667"),
        ] {
            assert_eq!(amount(text), expected, "{text}");
        }
        for text in [
            "", "-1", "1.", ".5", "1.2.3", "1,00", "abc", "$1", "1e", "NaN",
        ] {
            assert_eq!(Amount::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_price_per_token_is_restated_per_million_without_rounding() {
        let price = |text: &str| {
            Price::new(PriceUnit::InputToken, 1, Amount::parse(text).unwrap(), None).unwrap()
        };
        assert_eq!(price("0.0000015").amount, "1.5");
        assert_eq!(price("0.0000015").per, PER_MILLION);
        assert_eq!(
            price("0.0000000416666666666667").amount,
            "0.0416666666666667"
        );
        assert_eq!(price("2").amount, "2000000");
        // A price for something other than a token keeps its scale.
        let search = Price::new(
            PriceUnit::WebSearch,
            1,
            Amount::parse("0.014").unwrap(),
            None,
        )
        .unwrap();
        assert_eq!((search.per, search.amount.as_str()), (1, "0.014"));
    }

    fn token_price(unit: PriceUnit, amount: &str, condition: Option<PriceCondition>) -> Price {
        Price {
            unit,
            per: PER_MILLION,
            amount: amount.into(),
            condition,
        }
    }

    #[test]
    fn two_amounts_for_one_unit_and_condition_cancel_each_other() {
        let mut unread = Vec::new();
        let kept = consistent(
            vec![
                token_price(PriceUnit::InputToken, "1", None),
                token_price(PriceUnit::InputToken, "2", None),
                token_price(PriceUnit::InputToken, "1", None),
                token_price(PriceUnit::OutputToken, "3", None),
                token_price(PriceUnit::OutputToken, "3", None),
            ],
            &mut unread,
        );
        assert_eq!(kept, [token_price(PriceUnit::OutputToken, "3", None)]);
        assert_eq!(unread.len(), 1);
        assert!(unread[0].contains("both 1 and 2"), "{unread:?}");
    }

    #[test]
    fn the_headline_is_todays_standard_price_for_short_prompts() {
        let when = |edit: fn(&mut PriceCondition)| {
            let mut condition = PriceCondition {
                description: "x".into(),
                ..Default::default()
            };
            edit(&mut condition);
            Some(condition)
        };
        let pricing = ModelPricing {
            source: PriceOrigin::PriceList,
            source_url: None,
            currency: "USD".into(),
            observed_at: "2026-12-25T00:00:00Z".into(),
            prices: vec![
                token_price(
                    PriceUnit::InputToken,
                    "1",
                    when(|c| c.tier = Some("Batch".into())),
                ),
                token_price(
                    PriceUnit::InputToken,
                    "9",
                    when(|c| c.prompt_tokens_over = Some(100)),
                ),
                token_price(
                    PriceUnit::InputToken,
                    "5",
                    when(|c| {
                        c.prompt_tokens_up_to = Some(100);
                        c.valid_through = Some("2026-12-31".into())
                    }),
                ),
                token_price(
                    PriceUnit::InputToken,
                    "6",
                    when(|c| c.valid_from = Some("2027-01-01".into())),
                ),
                token_price(PriceUnit::OutputToken, "2", when(|_| {})),
                token_price(PriceUnit::OutputToken, "4", None),
            ],
            unread: Vec::new(),
            stale_reason: None,
        };
        let at = |text: &str| {
            let now = DateTime::parse_from_rfc3339(text).unwrap().to_utc();
            let headline = pricing.headline(now);
            (
                headline.input.unwrap().amount,
                headline.output.unwrap().amount,
                headline.varies,
            )
        };
        assert_eq!(
            at("2026-12-31T23:00:00Z"),
            ("5".to_string(), "4".to_string(), true)
        );
        assert_eq!(at("2027-01-01T00:00:00Z").0, "6");
    }
}
