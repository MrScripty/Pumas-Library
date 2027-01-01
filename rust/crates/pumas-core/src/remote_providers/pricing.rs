//! Prices as their source states them (ADR 0018 section 5).
//!
//! Amounts are exact decimal strings; no price passes through a float. A
//! price Pumas cannot read is left out, with its reason, and never guessed.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::plugins::remote_provider::{ConditionRule, PriceUnit, RemoteModality};

/// The scale token prices are shown in.
pub const PER_MILLION: u64 = 1_000_000;

/// More decimals than any price needs. Printing an amount writes them all, so
/// a source must not be able to ask for billions.
const MAX_SCALE: u32 = 60;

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
        }
        .trimmed();
        let amount = match exponent {
            _ if amount == Self::ZERO => amount,
            0 => amount,
            1.. => amount.shifted(exponent.unsigned_abs())?,
            _ => Self {
                scale: amount.scale.checked_add(exponent.unsigned_abs())?,
                ..amount
            }
            .trimmed(),
        };
        (amount.scale <= MAX_SCALE).then_some(amount)
    }

    pub fn is_zero(self) -> bool {
        self.digits == 0
    }

    /// The digits, and how many of them follow the decimal point.
    pub(crate) fn parts(self) -> (u128, u32) {
        (self.digits, self.scale)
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

    pub(crate) fn divided_by_ten(self) -> Option<Self> {
        let scale = self.scale + 1;
        (scale <= MAX_SCALE).then(|| Self { scale, ..self }.trimmed())
    }

    fn trimmed(mut self) -> Self {
        if self.digits == 0 {
            return Self::ZERO;
        }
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

/// `1,234,567` or `1234567` as `1234567`; `None` when the commas do not group
/// thousands.
pub(super) fn ungrouped(text: &str) -> Option<String> {
    let mut groups = text.split(',');
    let first = groups.next()?;
    let digits = |group: &str| group.bytes().all(|byte| byte.is_ascii_digit());
    let grouped = first.len() < text.len();
    if first.is_empty() || (grouped && first.len() > 3) || !digits(first) {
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

    /// Whether more is known of it than its words.
    pub(super) fn is_typed(&self) -> bool {
        *self
            != Self {
                description: self.description.clone(),
                ..Self::default()
            }
    }

    pub(super) fn applies_on(&self, today: NaiveDate) -> bool {
        let day = |text: &Option<String>| {
            text.as_deref()
                .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
        };
        day(&self.valid_from).is_none_or(|from| today >= from) && !self.is_over(today)
    }

    fn is_over(&self, today: NaiveDate) -> bool {
        self.valid_through
            .as_deref()
            .and_then(|text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok())
            .is_some_and(|through| today > through)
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
    /// Present when this price could not be read again and is an earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<OldPrice>,
}

/// When an earlier price was read, and why there is no newer one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OldPrice {
    /// RFC 3339.
    pub observed_at: String,
    pub reason: String,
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
            old: None,
        })
    }

    fn key(&self) -> (PriceUnit, Option<PriceCondition>) {
        (self.unit, self.condition.as_ref().map(PriceCondition::key))
    }

    fn slot(&self) -> Slot {
        let tier = self.condition.as_ref().and_then(|c| c.tier.clone());
        (self.unit, tier)
    }

    fn is_zero(&self) -> bool {
        Amount::parse(&self.amount).is_some_and(Amount::is_zero)
    }
}

/// What a price is for, as far as a source shows it without its amount being
/// read: the unit and the service tier.
pub(super) type Slot = (PriceUnit, Option<String>);

/// Notes kept for one model or page. A page that breaks everywhere says so in
/// the first few.
const MAX_NOTES: usize = 40;
const MAX_NOTE_CHARS: usize = 300;

/// `text` short enough to show. Pages are untrusted, and a cell can be long.
pub(super) fn clipped(text: &str) -> String {
    match text.char_indices().nth(MAX_NOTE_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Adds a note once. After [`MAX_NOTES`] only that there are more.
pub(super) fn note(notes: &mut Vec<String>, text: &str) {
    let text = clipped(text);
    if notes.len() > MAX_NOTES || notes.contains(&text) {
        return;
    }
    notes.push(if notes.len() == MAX_NOTES {
        "and more".to_string()
    } else {
        text
    });
}

/// Prices a source states that Pumas could not read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Unread {
    pub notes: Vec<String>,
    /// What those prices are for, where the source shows it, with why.
    pub slots: BTreeMap<Slot, String>,
    /// A charge that Pumas does not know, so it can be for anything.
    pub unknown: Option<String>,
    /// One that only input or output besides text can meet.
    pub media: Option<String>,
}

impl Unread {
    pub fn add(&mut self, text: &str, slots: impl IntoIterator<Item = Slot>) {
        note(&mut self.notes, text);
        for slot in slots {
            self.slots.entry(slot).or_insert_with(|| clipped(text));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    pub fn add_unknown(&mut self, text: &str) {
        note(&mut self.notes, text);
        self.unknown.get_or_insert_with(|| clipped(text));
    }

    pub fn add_media(&mut self, text: &str) {
        note(&mut self.notes, text);
        self.media.get_or_insert_with(|| clipped(text));
    }

    /// What there is no bound without, for a model with the prices `read`.
    /// `missing` is what a part of the source lacks.
    pub fn prices(&self, missing: &BTreeMap<Slot, Missing>, read: &[Price]) -> Vec<UnreadPrice> {
        let unknown = [(&self.unknown, false), (&self.media, true)];
        let unknown = unknown.into_iter().filter_map(|(reason, only_media)| {
            Some(UnreadPrice {
                unit: None,
                tier: None,
                only_media,
                reason: reason.clone()?,
            })
        });
        let own = self
            .slots
            .iter()
            .map(|(slot, reason)| (slot, reason, false));
        let missing = (missing.iter())
            .filter(|(slot, _)| !self.slots.contains_key(slot))
            .filter_map(|(slot, missing)| {
                let only_media = match missing.holds(slot, read) {
                    InMissing::No => return None,
                    InMissing::Media => true,
                    InMissing::All => false,
                };
                Some((slot, &missing.reason, only_media))
            });
        let known = own.chain(missing);
        unknown
            .chain(known.map(|((unit, tier), reason, only_media)| UnreadPrice {
                unit: Some(*unit),
                tier: tier.clone(),
                only_media,
                reason: reason.clone(),
            }))
            .collect()
    }
}

/// A part of the source that has prices for something and could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Missing {
    pub reason: String,
    /// It has rows or columns for modalities.
    pub by_modality: bool,
}

/// What of a model can be in a part of the source that could not be read.
enum InMissing {
    No,
    /// Its prices for more than text.
    Media,
    All,
}

impl Missing {
    /// A row states all prices of a model in one tier, so a model whose row
    /// was read is in no other table, except that prices for more than text
    /// can be in a table of their own.
    fn holds(&self, slot: &Slot, read: &[Price]) -> InMissing {
        let mut own = read
            .iter()
            .filter(|price| price.old.is_none() && price.slot().1 == slot.1);
        if own.next().is_none() {
            InMissing::All
        } else if self.by_modality {
            InMissing::Media
        } else {
            InMissing::No
        }
    }
}

/// `read` with those of the last prices that the source still states and Pumas
/// can no longer read. Each keeps its own age, so a new price always applies
/// at once and an old one is never shown as new. One that the source dropped
/// or changed is not kept.
pub(super) fn with_unreadable(
    mut read: Vec<Price>,
    last: &ModelPricing,
    unread: &Unread,
    missing: &BTreeMap<Slot, Missing>,
    today: NaiveDate,
) -> Vec<Price> {
    let known: BTreeSet<_> = read.iter().map(Price::key).collect();
    let kept: Vec<Price> = last
        .prices
        .iter()
        .filter(|price| !price.is_zero() && !known.contains(&price.key()))
        .filter(|price| !price.condition.as_ref().is_some_and(|c| c.is_over(today)))
        .filter_map(|price| {
            let slot = price.slot();
            let missing = missing
                .get(&slot)
                .filter(|missing| !matches!(missing.holds(&slot, &read), InMissing::No))
                .map(|missing| &missing.reason);
            let reason = unread.slots.get(&slot).or(missing)?;
            let observed_at = price
                .old
                .as_ref()
                .map_or(&last.observed_at, |old| &old.observed_at);
            Some(Price {
                old: Some(OldPrice {
                    observed_at: observed_at.clone(),
                    reason: reason.clone(),
                }),
                ..price.clone()
            })
        })
        .collect();
    read.extend(kept);
    read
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

/// A price that the source states and Pumas could not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UnreadPrice {
    /// Absent when it is not known what the price is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<PriceUnit>,
    /// The provider's service tier it belongs to; absent for the standard one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Only input or output that holds more than text can meet it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_media: bool,
    pub reason: String,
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
    /// What those prices are for, where that matters to what a request costs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread_prices: Vec<UnreadPrice>,
    /// Why all of these are the last prices read and not the current ones.
    /// Single ones say so in `old`.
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
    /// The price to show when tokens cost nothing or have no price, such as
    /// one per request. `input` and `output` are then absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<Price>,
    /// Other prices apply too, listed in `prices`.
    pub varies: bool,
}

impl ModelPricing {
    /// Whether the provider charges nothing, as far as it says: its current
    /// standard prices for what goes in and what comes out are both zero, and
    /// it states no other charge, not even one that Pumas could not read. The
    /// owner's own price says nothing of what the provider charges.
    pub fn charges_nothing(&self, now: DateTime<Utc>) -> bool {
        match self.source {
            PriceOrigin::Free => true,
            PriceOrigin::Owner => false,
            PriceOrigin::Catalog | PriceOrigin::PriceList => {
                // A zero under a condition says nothing of the price outside it.
                let always =
                    |price: Option<Price>| price.is_some_and(|price| price.condition.is_none());
                let headline = self.headline(now);
                self.is_current(now)
                    && self.unread.is_empty()
                    && self.unread_prices.is_empty()
                    && always(headline.input)
                    && always(headline.output)
                    && self.prices.iter().all(Price::is_zero)
            }
        }
    }

    /// Whether the prices a request is judged by were read last time.
    pub fn is_current(&self, now: DateTime<Utc>) -> bool {
        if self.source == PriceOrigin::Free {
            return true;
        }
        let headline = self.headline(now);
        let shown: Vec<&Price> = [&headline.input, &headline.output, &headline.other]
            .into_iter()
            .flatten()
            .collect();
        // One of input and output alone, beside something unread, is not the
        // whole price.
        let half = headline.input.is_some() != headline.output.is_some();
        self.stale_reason.is_none()
            && !shown.is_empty()
            && !(half && !self.unread.is_empty())
            && shown.iter().all(|price| price.old.is_none())
    }

    /// The standard text price today. The shortest prompts' price is taken
    /// where the price depends on the prompt's length, and a price outside
    /// any time window before one inside it.
    pub fn headline(&self, now: DateTime<Utc>) -> HeadlinePrice {
        let today = now.date_naive();
        let pick = |wanted: &dyn Fn(&Price) -> bool| {
            self.prices
                .iter()
                .filter(|price| wanted(price))
                .filter(|price| {
                    price.condition.as_ref().is_none_or(|condition| {
                        condition.tier.is_none()
                            && condition.applies_on(today)
                            && (condition.modalities.is_empty()
                                || condition.modalities.contains(&RemoteModality::Text))
                    })
                })
                .min_by_key(|price| {
                    let old = price.old.is_some();
                    price
                        .condition
                        .as_ref()
                        .map_or((0, false, false, old), |c| {
                            (
                                c.prompt_tokens_over.unwrap_or(0),
                                c.utc_window.is_some(),
                                // Conditions known only by their wording (such
                                // as an off-peak row) come after plain prices.
                                !c.is_typed(),
                                old,
                            )
                        })
                })
                .cloned()
        };
        let mut input = pick(&|price| price.unit == PriceUnit::InputToken);
        let mut output = pick(&|price| price.unit == PriceUnit::OutputToken);
        let mut other = None;
        // "0 in, 0 out" beside a real charge is not what the model costs.
        let tokens_cost_nothing = [&input, &output].into_iter().flatten().all(Price::is_zero);
        if tokens_cost_nothing && self.prices.iter().any(|price| !price.is_zero()) {
            // What a cache costs says nothing of what a request does.
            other = pick(&|price| {
                !price.is_zero()
                    && !matches!(
                        price.unit,
                        PriceUnit::CachedInputToken
                            | PriceUnit::CacheWriteToken
                            | PriceUnit::CacheStorageTokenHour
                    )
            });
            (input, output) = (None, None);
        }
        let shown = [&input, &output, &other];
        let varies = self.prices.iter().any(|price| {
            let headline = matches!(price.unit, PriceUnit::InputToken | PriceUnit::OutputToken);
            (headline || tokens_cost_nothing && !price.is_zero())
                && !shown.iter().any(|shown| shown.as_ref() == Some(price))
        });
        HeadlinePrice {
            input,
            output,
            other,
            varies,
        }
    }
}

/// `prices` without repeats. Two amounts for one unit and condition cancel
/// each other, with a note, since the source does not say which holds. A
/// zero beside anything unread goes too: "0 per token" next to a charge Pumas
/// cannot read does not mean the model is free.
pub(super) fn consistent(prices: Vec<Price>, unread: &mut Unread) -> Vec<Price> {
    let mut at: BTreeMap<(PriceUnit, Option<PriceCondition>), usize> = BTreeMap::new();
    let mut kept: Vec<Option<Price>> = Vec::new();
    for price in prices {
        match at.entry(price.key()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(kept.len());
                kept.push(Some(price));
            }
            std::collections::btree_map::Entry::Occupied(entry) => {
                let known = &mut kept[*entry.get()];
                let Some(first) = known.as_ref() else {
                    continue;
                };
                if (first.per, &first.amount) != (price.per, &price.amount) {
                    unread.add(
                        &format!(
                            "the source gives both {} and {} for one unit ({}), so neither is used",
                            first.amount,
                            price.amount,
                            unit_name(price.unit)
                        ),
                        [price.slot()],
                    );
                    *known = None;
                }
            }
        }
    }
    kept.into_iter()
        .flatten()
        .filter(|price| unread.is_empty() || !price.is_zero())
        .collect()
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
            old: None,
        }
    }

    #[test]
    fn two_amounts_for_one_unit_and_condition_cancel_each_other() {
        let mut unread = Unread::default();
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
        assert_eq!(unread.notes.len(), 1);
        assert!(unread.notes[0].contains("both 1 and 2"), "{unread:?}");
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
            unread_prices: Vec::new(),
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

    #[test]
    fn an_amount_with_absurd_digits_is_no_price() {
        for text in ["1e-70000", "1e-2147483648", "1e70000", "1e-61"] {
            assert_eq!(Amount::parse(text), None, "{text}");
        }
        for text in ["0e-2000000000", "0e2000000000", "0.000e-5"] {
            assert_eq!(amount(text), "0", "{text}");
        }
        assert_eq!(amount("10e-60").len(), 61);
    }

    fn price(unit: PriceUnit, amount: &str, tier: Option<&str>) -> Price {
        let condition = tier.map(|tier| PriceCondition {
            tier: Some(tier.into()),
            ..PriceCondition::default()
        });
        Price::new(unit, PER_MILLION, Amount::parse(amount).unwrap(), condition).unwrap()
    }

    fn pricing(prices: Vec<Price>) -> ModelPricing {
        ModelPricing {
            source: PriceOrigin::Catalog,
            source_url: None,
            currency: "USD".into(),
            observed_at: "2026-01-01T00:00:00Z".into(),
            prices,
            unread: Vec::new(),
            unread_prices: Vec::new(),
            stale_reason: None,
        }
    }

    #[test]
    fn a_number_is_read_with_and_without_commas() {
        for text in ["123,000", "123000"] {
            assert_eq!(ungrouped(text).as_deref(), Some("123000"));
        }
        for text in ["", "1234,567", "12,34", "1,", ",123", "1 000"] {
            assert_eq!(ungrouped(text), None, "{text:?}");
        }
    }

    #[test]
    fn an_unreadable_price_is_kept_with_its_age_beside_the_new_ones() {
        use PriceUnit::{InputToken, OutputToken};
        let day = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let last = pricing(vec![
            price(InputToken, "1", None),
            price(OutputToken, "4", None),
            price(OutputToken, "2", Some("batch")),
        ]);
        let none = BTreeMap::new();
        let shown = |prices: &[Price]| {
            prices
                .iter()
                .map(|price| (price.amount.clone(), price.old.is_some()))
                .collect::<Vec<_>>()
        };
        let new_input = || vec![price(InputToken, "3", None)];
        // Output is no longer stated: gone, whatever else is unread.
        let mut unread = Unread::default();
        unread.add("something else: $5", []);
        let read = with_unreadable(new_input(), &last, &unread, &none, day);
        assert_eq!(shown(&read), [("3".into(), false)]);
        // It is stated and unreadable: the last one stays, marked.
        unread.add("Output: call us", [(OutputToken, None)]);
        let read = with_unreadable(new_input(), &last, &unread, &none, day);
        assert_eq!(shown(&read), [("3".into(), false), ("4".into(), true)]);
        assert!(read[1].old.as_ref().unwrap().reason.contains("call us"));
        assert!(!pricing(read.clone()).is_current(Utc::now()));
        // Its age is that of its own reading, however often this repeats.
        let mut later = pricing(read);
        later.observed_at = "2026-01-05T00:00:00Z".into();
        let read = with_unreadable(new_input(), &later, &unread, &none, day);
        assert_eq!(read[1].old.as_ref().unwrap().observed_at, last.observed_at);
        // A table that is gone keeps only what it priced.
        let batch = BTreeMap::from([(
            (OutputToken, Some("batch".into())),
            Missing {
                reason: "no table".into(),
                by_modality: false,
            },
        )]);
        let both = vec![price(InputToken, "3", None), price(OutputToken, "5", None)];
        let read = with_unreadable(both, &last, &Unread::default(), &batch, day);
        assert_eq!(
            shown(&read),
            [("3".into(), false), ("5".into(), false), ("2".into(), true)]
        );
        assert!(pricing(read).is_current(Utc::now()));
    }

    #[test]
    fn an_off_peak_price_does_not_stand_in_for_an_unreadable_standard_one() {
        let off_peak = PriceCondition {
            description: "off-peak".into(),
            ..PriceCondition::default()
        };
        let last = pricing(vec![price(PriceUnit::InputToken, "4", None)]);
        let mut unread = Unread::default();
        unread.add("Input: ask", [(PriceUnit::InputToken, None)]);
        let read = vec![Price {
            condition: Some(off_peak),
            ..price(PriceUnit::InputToken, "1", None)
        }];
        let day = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let now = pricing(with_unreadable(read, &last, &unread, &BTreeMap::new(), day));
        let input = now.headline(Utc::now()).input.unwrap();
        assert_eq!(input.amount, "4");
        assert!(input.old.is_some());
        assert!(!now.is_current(Utc::now()));
    }

    #[test]
    fn free_tokens_beside_a_charge_are_not_the_headline() {
        let request =
            Price::new(PriceUnit::Request, 1, Amount::parse("0.02").unwrap(), None).unwrap();
        let headline = pricing(vec![
            price(PriceUnit::InputToken, "0", None),
            price(PriceUnit::OutputToken, "0", None),
            request.clone(),
        ])
        .headline(Utc::now());
        assert_eq!((headline.input, headline.output), (None, None));
        assert_eq!(headline.other, Some(request));
        let only_batch = pricing(vec![
            price(PriceUnit::InputToken, "0", None),
            price(PriceUnit::OutputToken, "2", Some("batch")),
        ])
        .headline(Utc::now());
        assert_eq!((only_batch.input, only_batch.other), (None, None));
        assert!(only_batch.varies);
        // With no standard price that can be read, the owner's applies.
        let mut cached = pricing(vec![price(PriceUnit::CachedInputToken, "0.1", None)]);
        assert_eq!(cached.headline(Utc::now()).other, None);
        assert!(!cached.is_current(Utc::now()));
        cached.prices.push(price(PriceUnit::InputToken, "1", None));
        assert!(cached.is_current(Utc::now()));
        cached.unread.push("Output: call us".into());
        assert!(!cached.is_current(Utc::now()));
        let free = pricing(vec![price(PriceUnit::InputToken, "0", None)]).headline(Utc::now());
        assert_eq!(free.input.unwrap().amount, "0");
        assert_eq!(free.other, None);
    }

    #[test]
    fn only_a_model_without_any_charge_costs_nothing() {
        use PriceUnit::{InputToken, OutputToken};
        let now = Utc::now();
        let zero = || vec![price(InputToken, "0", None), price(OutputToken, "0", None)];
        let free = pricing(zero());
        assert!(free.charges_nothing(now));
        let stated = |source| ModelPricing {
            source,
            ..pricing(Vec::new())
        };
        assert!(stated(PriceOrigin::Free).charges_nothing(now));
        assert!(!stated(PriceOrigin::Catalog).charges_nothing(now));
        // A charge beside the tokens, now or under a condition.
        let request = Price::new(PriceUnit::Request, 1, Amount::parse("0.1").unwrap(), None);
        for other in [request.unwrap(), price(OutputToken, "2", Some("priority"))] {
            assert!(!pricing([zero(), vec![other]].concat()).charges_nothing(now));
        }
        // Zeros for what goes in only, for a batch, for the past or off-peak.
        let under = |condition: PriceCondition| {
            let condition = Some(condition);
            (zero().into_iter())
                .map(|price| Price {
                    condition: condition.clone(),
                    ..price
                })
                .collect()
        };
        for prices in [
            vec![price(InputToken, "0", None)],
            vec![
                price(InputToken, "0", Some("batch")),
                price(OutputToken, "0", Some("batch")),
            ],
            under(PriceCondition {
                valid_through: Some("2020-01-01".into()),
                ..PriceCondition::default()
            }),
            under(PriceCondition {
                description: "off-peak".into(),
                ..PriceCondition::default()
            }),
        ] {
            assert!(!pricing(prices).charges_nothing(now));
        }
        // One that could not be read, and zeros kept because the new prices
        // could not be.
        let mut unread = free.clone();
        unread.unread.push("image: ask us".into());
        assert!(!unread.charges_nothing(now));
        let mut missing = free.clone();
        missing.unread_prices.push(UnreadPrice {
            unit: Some(PriceUnit::InputImage),
            tier: None,
            only_media: true,
            reason: "the table is gone".into(),
        });
        assert!(!missing.charges_nothing(now));
        let mut stale = free.clone();
        stale.stale_reason = Some("prompt: 0.5 USD".into());
        assert!(!stale.charges_nothing(now));
        // The owner's word, whatever the provider charges.
        let owners = ModelPricing {
            source: PriceOrigin::Owner,
            ..free
        };
        assert!(!owners.charges_nothing(now));
    }

    #[test]
    fn a_zero_beside_an_unread_charge_is_left_out() {
        let mut unread = Unread::default();
        unread.add("request: 0.5 credits", []);
        let prices = vec![
            price(PriceUnit::InputToken, "0", None),
            price(PriceUnit::OutputToken, "2", None),
        ];
        assert_eq!(consistent(prices, &mut unread).len(), 1);
    }

    #[test]
    fn notes_from_a_page_are_short_and_few() {
        let mut notes = Vec::new();
        for at in 0..10_000 {
            note(&mut notes, &format!("{at}{}", "é".repeat(5000)));
        }
        assert_eq!(notes.len(), MAX_NOTES + 1);
        assert!(notes
            .iter()
            .all(|note| note.chars().count() <= MAX_NOTE_CHARS + 1));
    }
}
