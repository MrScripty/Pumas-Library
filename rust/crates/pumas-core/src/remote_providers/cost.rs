//! What a request can cost at most, and what it did cost (ADR 0018 sections
//! 5 and 7).
//!
//! The bound is made from what the request asks for and the prices its model
//! has now. Where something has no bound or no price, there is no bound, with
//! the reason, and never an estimate. The cost of a finished request is
//! computed from the usage its provider reported and the same prices.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use super::pricing::{unit_name, Amount, ModelPricing, Price, PriceOrigin};
use crate::plugins::remote_provider::{PriceUnit, RemoteModality};
use crate::usage::{CostSource, Nanos, Parts, PriceBasis, RequestCost, UpperBound};

const TOO_LARGE: &str = "its cost is too large to compute";

/// Whether a request can write to the provider's prompt cache, which some
/// charge more for than for input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheWrites {
    #[default]
    None,
    /// The provider may write by itself, for its shortest time.
    Short,
    /// The request says what to keep and for how long.
    Asked,
}

/// What a request asks for, as far as it bears on its cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestShape {
    /// The most input tokens the provider can count, or why there is no
    /// bound.
    pub input_tokens: Result<u64, String>,
    /// The most output tokens, of all the answers asked for together.
    pub output_tokens: Result<u64, String>,
    /// Images in the input.
    pub input_images: u64,
    /// Images to make.
    pub images: u64,
    /// What the input holds besides text.
    pub media: BTreeSet<RemoteModality>,
    /// Every kind of data the output can hold. Empty: text.
    pub output: BTreeSet<RemoteModality>,
    pub cache_writes: CacheWrites,
    /// The service tier the request selects, when not the standard one.
    pub tier: Option<String>,
    /// Why what the request asks for cannot be counted, if so.
    pub uncounted: Option<String>,
}

impl RequestShape {
    /// Tokens in and out together.
    pub fn tokens(&self) -> Result<u64, String> {
        if let Some(reason) = &self.uncounted {
            return Err(reason.clone());
        }
        let (input, output) = (self.input_tokens.clone()?, self.output_tokens.clone()?);
        input
            .checked_add(output)
            .ok_or_else(|| "the number of tokens is too large".to_owned())
    }
}

/// What an answer reports as used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Used {
    /// Every input token, those of the cache included.
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    /// Of those written, the ones kept longer than the shortest time.
    pub long_cache_write_tokens: u64,
    /// Every output token, reasoning included.
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub images: u64,
    /// The service tier that was used, when not the standard one.
    pub tier: Option<String>,
    /// Why the usage does not say what it cost, if so.
    pub uncounted: Option<String>,
}

/// A model's prices, as they were when a request was made.
#[derive(Debug, Clone)]
pub struct Quote {
    pricing: ModelPricing,
    media: BTreeSet<RemoteModality>,
    output: BTreeSet<RemoteModality>,
    input_images: u64,
    tier: Option<String>,
    cache_writes: CacheWrites,
    /// The longest prompt it can be.
    prompt: Option<u64>,
    at: DateTime<Utc>,
}

/// How long the prompt is, to choose among prices by its length.
#[derive(Clone, Copy)]
enum Prompt {
    /// Any length up to this. Every price such a prompt can reach counts.
    UpTo(u64),
    Exactly(u64),
}

impl Quote {
    /// The prices `shape` is judged by. `None` when the model has none.
    pub fn new(
        pricing: Option<&ModelPricing>,
        shape: &RequestShape,
        at: DateTime<Utc>,
    ) -> Option<Self> {
        pricing.map(|pricing| Self {
            pricing: pricing.clone(),
            media: shape.media.clone(),
            output: if shape.output.is_empty() {
                [RemoteModality::Text].into()
            } else {
                shape.output.clone()
            },
            input_images: shape.input_images,
            tier: shape.tier.clone(),
            cache_writes: shape.cache_writes,
            prompt: shape.input_tokens.clone().ok(),
            at,
        })
    }

    pub fn is_free(&self) -> bool {
        self.pricing.source == PriceOrigin::Free
    }

    pub fn basis(&self) -> PriceBasis {
        PriceBasis {
            origin: self.pricing.source,
            observed_at: self.pricing.observed_at.clone(),
        }
    }

    pub fn currency(&self) -> &str {
        &self.pricing.currency
    }

    /// Prices of `unit` that can apply.
    fn prices(&self, unit: PriceUnit, tier: Option<&str>, prompt: Prompt) -> Vec<&Price> {
        let today = self.at.date_naive();
        let is_output = matches!(unit, PriceUnit::OutputToken | PriceUnit::ReasoningToken);
        let is_made = |price: &Price| kinds(price).iter().any(|kind| self.output.contains(kind));
        // Output that holds no text and has a price of its own does not cost
        // what a general price says.
        let own_price = is_output
            && !self.output.contains(&RemoteModality::Text)
            && (self.pricing.prices.iter()).any(|price| price.unit == unit && is_made(price));
        self.pricing
            .prices
            .iter()
            .filter(|price| price.unit == unit)
            .filter(|price| {
                let Some(condition) = &price.condition else {
                    return tier.is_none() && !own_price;
                };
                let same_tier = match (condition.tier.as_deref(), tier) {
                    (None, None) => true,
                    (Some(has), Some(wants)) => names_tier(has, wants),
                    _ => false,
                };
                let media = if own_price {
                    is_made(price)
                } else {
                    condition.modalities.is_empty()
                        || condition.modalities.contains(&RemoteModality::Text)
                        || is_output && is_made(price)
                        || !is_output && condition.modalities.iter().any(|m| self.media.contains(m))
                };
                let over = condition.prompt_tokens_over;
                let up_to = condition.prompt_tokens_up_to;
                let length = match prompt {
                    Prompt::UpTo(most) => over.is_none_or(|over| most > over),
                    Prompt::Exactly(tokens) => {
                        over.is_none_or(|over| tokens > over)
                            && up_to.is_none_or(|most| tokens <= most)
                    }
                };
                same_tier && media && length && condition.applies_on(today)
            })
            .collect()
    }

    /// The highest cost of `count` of the unit under any price that can
    /// apply: a price for a time of day is not relied on. `None`: no price.
    fn highest<'a>(
        prices: impl IntoIterator<Item = &'a Price>,
        count: u64,
    ) -> Result<Option<(Parts, &'a Price)>, String> {
        let mut highest: Option<(Parts, &Price)> = None;
        for price in prices {
            let cost = Amount::parse(&price.amount)
                .and_then(|amount| Parts::of(amount, count, price.per))
                .ok_or_else(|| {
                    format!(
                        "the cost of {count} {} is too large to compute",
                        unit_name(price.unit)
                    )
                })?;
            if highest.is_none_or(|(most, _)| cost > most) {
                highest = Some((cost, price));
            }
        }
        Ok(highest)
    }

    fn unpriced(&self, unit: PriceUnit, tier: Option<&str>) -> String {
        let tier = tier.map_or_else(String::new, |tier| format!(" in the {tier:?} tier"));
        format!(
            "its price source gives no price for {}{tier}",
            unit_name(unit)
        )
    }

    /// The units an input token can be charged as.
    fn input_prices(&self, tier: Option<&str>, prompt: Prompt) -> Vec<&Price> {
        let mut prices = self.prices(PriceUnit::InputToken, tier, prompt);
        if prices.is_empty() {
            return prices;
        }
        prices.extend(self.prices(PriceUnit::CachedInputToken, tier, prompt));
        if self.cache_writes != CacheWrites::None {
            let long = self.cache_writes == CacheWrites::Asked;
            prices.extend(self.write_prices(tier, prompt, long));
        }
        prices
    }

    /// The prices of writing to a cache. Unless `long`, only those of the
    /// shortest time the model has a price for.
    fn write_prices(&self, tier: Option<&str>, prompt: Prompt, long: bool) -> Vec<&Price> {
        let mut prices = self.prices(PriceUnit::CacheWriteToken, tier, prompt);
        let shortest = prices.iter().map(|price| lives(price)).min();
        prices.retain(|price| long || Some(lives(price)) == shortest);
        prices
    }

    /// Why the prices of `unit` do not bound a prompt of up to `most` tokens.
    /// A price that ends at some length says nothing of longer prompts, and an
    /// earlier or unread one nothing of today.
    fn unsure(&self, unit: PriceUnit, tier: Option<&str>, most: u64) -> Option<String> {
        let name = unit_name(unit);
        if tier.is_none() && self.pricing.unread_units.contains(&unit) {
            let note = self.pricing.unread.first().map_or("", String::as_str);
            return Some(format!("a price for {name} could not be read: {note}"));
        }
        let reached = self.prices(unit, tier, Prompt::UpTo(most));
        let old = reached.iter().find_map(|price| price.old.as_ref());
        if let Some(old) = old {
            return Some(format!(
                "its price for {name} is an earlier one: {}",
                old.reason
            ));
        }
        if reached.is_empty() {
            return None;
        }
        // Between two of these lengths the same prices apply.
        let ends = (self.pricing.prices.iter())
            .filter(|price| price.unit == unit)
            .filter_map(|price| price.condition.as_ref())
            .flat_map(|condition| [condition.prompt_tokens_up_to, condition.prompt_tokens_over])
            .flatten()
            .filter(|end| *end < most)
            .flat_map(|end| [end, end + 1]);
        ends.chain([most])
            .find(|length| {
                self.prices(unit, tier, Prompt::Exactly(*length))
                    .iter()
                    .all(|price| {
                        price
                            .condition
                            .as_ref()
                            .is_some_and(|c| c.utc_window.is_some())
                    })
            })
            .map(|length| {
                format!(
                    "its price source gives no price for {name} with a prompt of {length} tokens"
                )
            })
    }

    fn output_prices(&self, tier: Option<&str>, prompt: Prompt) -> Vec<&Price> {
        let mut prices = self.prices(PriceUnit::OutputToken, tier, prompt);
        if !prices.is_empty() {
            prices.extend(self.prices(PriceUnit::ReasoningToken, tier, prompt));
        }
        prices
    }

    /// The most a request of this shape can cost, or why that is not known.
    fn bound(&self, shape: &RequestShape) -> Result<Nanos, String> {
        if self.is_free() {
            return Ok(Nanos::ZERO);
        }
        if let Some(reason) = &shape.uncounted {
            return Err(reason.clone());
        }
        if !self.pricing.is_current(self.at) {
            return Err(self.pricing.stale_reason.clone().map_or_else(
                || "its price could not be read".to_owned(),
                |reason| format!("its price is an earlier one: {reason}"),
            ));
        }
        if let (false, Some(unread)) = (shape.media.is_empty(), self.pricing.unread.first()) {
            return Err(format!("not all of its prices can be read: {unread}"));
        }
        let input = shape.input_tokens.clone()?;
        let output = shape.output_tokens.clone()?;
        let (tier, prompt) = (self.tier.as_deref(), Prompt::UpTo(input));
        let mut total = Parts::ZERO;
        let mut add = |unit, needed: bool, count, prices: Vec<&Price>| {
            if count == 0 {
                return Ok(());
            }
            // What a token can be charged as. A cached one costs no more than
            // another.
            let charged = match unit {
                PriceUnit::InputToken if shape.cache_writes != CacheWrites::None => {
                    vec![unit, PriceUnit::CacheWriteToken]
                }
                PriceUnit::OutputToken => vec![unit, PriceUnit::ReasoningToken],
                unit => vec![unit],
            };
            for unit in charged {
                if let Some(reason) = self.unsure(unit, tier, input) {
                    return Err(reason);
                }
            }
            match Self::highest(prices, count)? {
                Some((cost, _)) => {
                    total = total.checked_add(cost).ok_or(TOO_LARGE)?;
                }
                None if needed => return Err(self.unpriced(unit, tier)),
                None => {}
            }
            Ok(())
        };
        let made_as_images = self.prices(PriceUnit::OutputImage, tier, prompt);
        // Where images made have a price of their own, input can be free.
        let needs_input = shape.images == 0 || made_as_images.is_empty();
        add(
            PriceUnit::InputToken,
            needs_input,
            input,
            self.input_prices(tier, prompt),
        )?;
        add(
            PriceUnit::OutputToken,
            true,
            output,
            self.output_prices(tier, prompt),
        )?;
        add(PriceUnit::OutputImage, true, shape.images, made_as_images)?;
        add(
            PriceUnit::InputImage,
            false,
            shape.input_images,
            self.prices(PriceUnit::InputImage, tier, prompt),
        )?;
        add(
            PriceUnit::Request,
            false,
            1,
            self.prices(PriceUnit::Request, tier, prompt),
        )?;
        total.rounded_up().ok_or_else(|| TOO_LARGE.to_owned())
    }

    /// The highest price of `unit` that the reservation reckoned with, for
    /// `per` of it, as a decimal amount.
    pub fn price_for(&self, unit: PriceUnit, per: u64) -> Option<String> {
        let (tier, prompt) = (self.tier.as_deref(), Prompt::UpTo(self.prompt?));
        let prices = self.prices(unit, tier, prompt);
        // Per billion, so that no price is rounded.
        let (_, price) = Self::highest(prices, 1_000_000_000).ok()??;
        let amount = Amount::parse(&price.amount)?;
        // Every scale is a power of ten.
        let (mut amount, mut from) = (amount, price.per);
        while from < per {
            amount = amount.shifted(1)?;
            from = from.checked_mul(10)?;
        }
        while from > per {
            amount = amount.divided_by_ten()?;
            from /= 10;
        }
        (from == per).then(|| amount.to_string())
    }

    /// What `used` cost at these prices, or why that is not known.
    pub fn cost(&self, used: &Used) -> Result<RequestCost, String> {
        let cost = |amount, source, prices| RequestCost {
            amount: Some(amount),
            unit: self.currency().to_owned(),
            source,
            prices,
        };
        if self.is_free() {
            return Ok(cost(Nanos::ZERO, CostSource::Free, None));
        }
        if let Some(reason) = &used.uncounted {
            return Err(reason.clone());
        }
        let (tier, prompt) = (
            used.tier.as_deref().or(self.tier.as_deref()),
            Prompt::Exactly(used.input_tokens),
        );
        let mut total = Parts::ZERO;
        let mut add = |units: &[PriceUnit], needed: bool, count: u64, long: bool| {
            if count == 0 {
                return Ok(());
            }
            for unit in units {
                let prices = match unit {
                    PriceUnit::CacheWriteToken => self.write_prices(tier, prompt, long),
                    unit => self.prices(*unit, tier, prompt),
                };
                if differs_by_kind(&prices) {
                    return Err(format!(
                        "its {} cost more for some kinds of data, and the answer does not say how \
                         many were of each",
                        unit_name(*unit)
                    ));
                }
                if let Some((cost, _)) = Self::highest(prices, count)? {
                    total = total.checked_add(cost).ok_or(TOO_LARGE)?;
                    return Ok(());
                }
            }
            if needed {
                return Err(self.unpriced(units[0], tier));
            }
            Ok(())
        };
        use PriceUnit as Unit;
        let input = used.input_tokens;
        let cached = used.cached_input_tokens.min(input);
        let written = used.cache_write_tokens.min(input - cached);
        let long = used.long_cache_write_tokens.min(written);
        let reasoning = used.reasoning_tokens.min(used.output_tokens);
        let has_image_price = !self.prices(Unit::OutputImage, tier, prompt).is_empty();
        let needed = used.images == 0 || !has_image_price;
        add(&[Unit::InputToken], needed, input - cached - written, false)?;
        add(
            &[Unit::CachedInputToken, Unit::InputToken],
            needed,
            cached,
            false,
        )?;
        add(
            &[Unit::CacheWriteToken, Unit::InputToken],
            needed,
            written - long,
            false,
        )?;
        add(
            &[Unit::CacheWriteToken, Unit::InputToken],
            needed,
            long,
            true,
        )?;
        add(
            &[Unit::OutputToken],
            needed,
            used.output_tokens - reasoning,
            false,
        )?;
        add(
            &[Unit::ReasoningToken, Unit::OutputToken],
            needed,
            reasoning,
            false,
        )?;
        if has_image_price {
            add(&[Unit::OutputImage], true, used.images, false)?;
        }
        add(&[Unit::InputImage], false, self.input_images, false)?;
        add(&[Unit::Request], false, 1, false)?;
        let total = total.rounded_up().ok_or(TOO_LARGE)?;
        Ok(cost(total, CostSource::Computed, Some(self.basis())))
    }
}

/// How long the cache that a write price is for lives.
fn lives(price: &Price) -> u64 {
    price
        .condition
        .as_ref()
        .and_then(|condition| condition.cache_ttl_seconds)
        .unwrap_or(0)
}

/// The kinds of data a price is for. Empty: any.
fn kinds(price: &Price) -> &[RemoteModality] {
    price
        .condition
        .as_ref()
        .map_or(&[], |condition| &condition.modalities)
}

/// Whether `prices` hold different ones for text and for other data.
fn differs_by_kind(prices: &[&Price]) -> bool {
    let is_text = |price: &&&Price| {
        let kinds = kinds(price);
        kinds.is_empty() || kinds.contains(&RemoteModality::Text)
    };
    let (text, other): (Vec<&&Price>, _) = prices.iter().partition(is_text);
    !text.is_empty()
        && other
            .iter()
            .any(|price| text.iter().all(|text| text.amount != price.amount))
}

/// Whether a price list's tier (`Fast mode`) is the one a request or answer
/// names (`fast`).
fn names_tier(listed: &str, named: &str) -> bool {
    let first = |text: &str| {
        text.split(|ch: char| !ch.is_alphanumeric())
            .find(|word| !word.is_empty())
            .map(str::to_ascii_lowercase)
    };
    first(listed).is_some() && first(listed) == first(named)
}

/// The upper bound to reserve for a request of this shape. `no_price` is why
/// the model has no price, when it has none.
pub fn upper_bound(
    quote: Option<&Quote>,
    shape: &RequestShape,
    currency: &str,
    no_price: Option<&str>,
) -> UpperBound {
    let cost = match quote {
        Some(quote) => quote.bound(shape),
        None => Err(format!(
            "the model has no price{}. The owner can enter one",
            no_price.map_or_else(String::new, |reason| format!(" ({reason})"))
        )),
    };
    UpperBound {
        cost,
        currency: currency.to_owned(),
        tokens: shape.tokens(),
        images: match &shape.uncounted {
            Some(reason) if shape.images > 0 => Err(reason.clone()),
            _ => Ok(shape.images),
        },
    }
}

#[cfg(test)]
#[path = "cost_tests.rs"]
mod tests;
