//! What a request can cost at most, and what it did cost (ADR 0018 sections
//! 5 and 7).
//!
//! The bound is made from what the request asks for and the prices its model
//! has now. Where something has no bound or no price, there is no bound, with
//! the reason, and never an estimate. The cost of a finished request is
//! computed from the usage its provider reported and the same prices.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use super::pricing::{unit_name, Amount, ModelPricing, Price, PriceOrigin, UnreadPrice};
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
    /// Why what the request asks for cannot be counted, if so. Whoever makes
    /// the shape has to say it of all that has no count here: a provider's own
    /// tools, such as a web search, and input or output of unknown kinds.
    pub uncounted: Option<String>,
    /// Why the figures of an answer can leave out part of what it cost, if so:
    /// work with a price of its own, which only a cost the provider states
    /// holds.
    pub unmetered: Option<String>,
}

impl RequestShape {
    /// Whether images can come that were not asked for by number.
    fn may_hold_images(&self) -> bool {
        self.images == 0
            && self.output_tokens != Ok(0)
            && self.output.contains(&RemoteModality::Image)
    }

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
    /// Of those written, the ones kept longer than the shortest time. `None`:
    /// the answer does not say.
    pub long_cache_write_tokens: Option<u64>,
    /// Every output token, reasoning included.
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    /// Of the output tokens, those of images. `None`: the answer does not say.
    pub image_tokens: Option<u64>,
    pub images: u64,
    pub tier: ServedTier,
    /// Why the usage does not say what it cost, if so.
    pub uncounted: Option<String>,
}

/// The service tier an answer says it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ServedTier {
    /// It does not say: the one that was asked for.
    #[default]
    Unstated,
    Standard,
    Named(String),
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
    /// The answer's figures can leave out part of the cost.
    unmetered: bool,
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
        // Images are images, also when the shape only counts them.
        let (mut media, mut output) = (shape.media.clone(), shape.output.clone());
        if shape.input_images > 0 {
            media.insert(RemoteModality::Image);
        }
        if shape.images > 0 {
            output.insert(RemoteModality::Image);
        }
        if output.is_empty() {
            output.insert(RemoteModality::Text);
        }
        pricing.map(|pricing| Self {
            pricing: pricing.clone(),
            media,
            output,
            input_images: shape.input_images,
            tier: shape.tier.clone(),
            cache_writes: shape.cache_writes,
            unmetered: shape.unmetered.is_some(),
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
                same_tier(condition.tier.as_deref(), tier)
                    && media
                    && length
                    && condition.applies_on(today)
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
        prices.extend(self.prices(PriceUnit::CachedInputToken, tier, prompt));
        if self.cache_writes != CacheWrites::None {
            let long = self.cache_writes == CacheWrites::Asked;
            prices.extend(self.write_prices(tier, prompt, long));
        }
        prices
    }

    /// The prices of writing to a cache. Unless `long`, only those of the
    /// shortest time the model has a price for, at each length of the prompt.
    fn write_prices(&self, tier: Option<&str>, prompt: Prompt, long: bool) -> Vec<&Price> {
        let unit = PriceUnit::CacheWriteToken;
        match prompt {
            _ if long => self.prices(unit, tier, prompt),
            Prompt::Exactly(_) => shortest_lived(self.prices(unit, tier, prompt)),
            Prompt::UpTo(most) => self
                .lengths(unit, most)
                .flat_map(|length| shortest_lived(self.prices(unit, tier, Prompt::Exactly(length))))
                .collect(),
        }
    }

    /// Prompts of up to `most` tokens that between them reach every price of
    /// `unit`: between two of these lengths the same prices apply.
    fn lengths(&self, unit: PriceUnit, most: u64) -> impl Iterator<Item = u64> + '_ {
        (self.pricing.prices.iter())
            .filter(move |price| price.unit == unit)
            .filter_map(|price| price.condition.as_ref())
            .flat_map(|condition| [condition.prompt_tokens_up_to, condition.prompt_tokens_over])
            .flatten()
            .filter(move |end| *end < most)
            .flat_map(|end| [end, end + 1])
            .chain([most])
    }

    /// The charges that Pumas knows of and cannot read, and that a request of
    /// this kind can meet.
    fn unread_prices(&self) -> impl Iterator<Item = &UnreadPrice> {
        let has_media = self.media.iter().chain(&self.output).any(|kind| {
            matches!(
                kind,
                RemoteModality::Image | RemoteModality::Audio | RemoteModality::Video
            )
        });
        (self.pricing.unread_prices.iter()).filter(move |price| has_media || !price.only_media)
    }

    /// Why nothing is known of a price that can be for anything.
    fn unreadable(&self) -> Option<String> {
        self.unread_prices()
            .find(|price| price.unit.is_none())
            .map(|price| format!("not all of its prices can be read: {}", price.reason))
    }

    /// Why nothing is known of the price of `unit` in this tier.
    fn unread(&self, unit: PriceUnit, tier: Option<&str>) -> Option<String> {
        self.unread_prices()
            .find(|price| price.unit == Some(unit) && same_tier(price.tier.as_deref(), tier))
            .map(|price| {
                let name = unit_name(unit);
                format!("a price for {name} could not be read: {}", price.reason)
            })
    }

    /// Whether the model charges for `unit` by itself, in any tier and for a
    /// prompt of any length.
    fn has_own_price(&self, unit: PriceUnit) -> bool {
        self.pricing.prices.iter().any(|price| {
            let kinds = kinds(price);
            price.unit == unit
                && (kinds.is_empty()
                    || kinds.contains(&RemoteModality::Text)
                    || kinds
                        .iter()
                        .any(|kind| self.media.contains(kind) || self.output.contains(kind)))
        })
    }

    /// Why the prices of `unit` do not bound a prompt of up to `most` tokens.
    /// A price that ends at some length says nothing of longer prompts, and an
    /// earlier or unread one nothing of today.
    fn unsure(&self, unit: PriceUnit, tier: Option<&str>, most: u64) -> Option<String> {
        if let Some(reason) = self.unread(unit, tier) {
            return Some(reason);
        }
        let reached = self.prices(unit, tier, Prompt::UpTo(most));
        if let Some(reason) = earlier(&reached) {
            return Some(reason);
        }
        if reached.is_empty() {
            return None;
        }
        // A price for some times of day, or under a condition that is known
        // only in words, is not relied on.
        let relied_on = |price: &&Price| {
            (price.condition.as_ref())
                .is_none_or(|condition| condition.is_typed() && condition.utc_window.is_none())
        };
        self.lengths(unit, most)
            .find(|length| {
                let prices = self.prices(unit, tier, Prompt::Exactly(*length));
                !prices.iter().any(relied_on)
            })
            .map(|length| {
                format!(
                    "its price source gives no price for {} with a prompt of {length} tokens",
                    unit_name(unit)
                )
            })
    }

    fn output_prices(&self, tier: Option<&str>, prompt: Prompt) -> Vec<&Price> {
        let mut prices = self.prices(PriceUnit::OutputToken, tier, prompt);
        prices.extend(self.prices(PriceUnit::ReasoningToken, tier, prompt));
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
        if let Some(reason) = self.unreadable() {
            return Err(reason);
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
            for each in charged {
                if let Some(reason) = self.unsure(each, tier, input) {
                    return Err(reason);
                }
                let is_priced = !self.prices(each, tier, prompt).is_empty();
                // What the model has a price for elsewhere is not free here.
                if !is_priced && (each == unit && needed || self.has_own_price(each)) {
                    return Err(self.unpriced(each, tier));
                }
            }
            if let Some((cost, _)) = Self::highest(prices, count)? {
                total = total.checked_add(cost).ok_or(TOO_LARGE)?;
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
        // Images without a price of their own are charged as output tokens.
        add(
            PriceUnit::OutputImage,
            output == 0,
            shape.images,
            made_as_images,
        )?;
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
        // Nobody knows what it costs today, or what else it was charged for.
        if self.pricing.stale_reason.is_some() || self.unmetered {
            return Ok(RequestCost {
                amount: None,
                unit: self.currency().to_owned(),
                source: CostSource::Unknown,
                prices: None,
            });
        }
        if let Some(reason) = &used.uncounted {
            return Err(reason.clone());
        }
        if let Some(reason) = self.unreadable() {
            return Err(reason);
        }
        let (tier, prompt) = (
            match &used.tier {
                ServedTier::Unstated => self.tier.as_deref(),
                ServedTier::Standard => None,
                ServedTier::Named(tier) => Some(tier.as_str()),
            },
            Prompt::Exactly(used.input_tokens),
        );
        let mut total = Parts::ZERO;
        let mut add = |quote: &Self, units: &[PriceUnit], needed: bool, count: u64, long: bool| {
            if count == 0 {
                return Ok(());
            }
            for unit in units {
                if let Some(reason) = quote.unread(*unit, tier) {
                    return Err(reason);
                }
                let prices = match unit {
                    PriceUnit::CacheWriteToken => quote.write_prices(tier, prompt, long),
                    unit => quote.prices(*unit, tier, prompt),
                };
                if let Some(reason) = earlier(&prices) {
                    return Err(reason);
                }
                // What else it would be charged as is a guess, except that
                // cached input costs no more than other input.
                let is_cached = *unit == PriceUnit::CachedInputToken;
                if prices.is_empty() && !is_cached && quote.has_own_price(*unit) {
                    return Err(quote.unpriced(*unit, tier));
                }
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
                return Err(quote.unpriced(units[0], tier));
            }
            Ok(())
        };
        use PriceUnit as Unit;
        let input = used.input_tokens;
        let cached = used.cached_input_tokens.min(input);
        let written = used.cache_write_tokens.min(input - cached);
        let long = match used.long_cache_write_tokens {
            Some(long) => long.min(written),
            // They cost what the longest time costs, when the request chose one.
            None if self.cache_writes == CacheWrites::Asked => written,
            None => 0,
        };
        let reasoning = used.reasoning_tokens.min(used.output_tokens);
        // Where the answer says what its output was, each kind has its price.
        let making = |kind| Self {
            output: [kind].into(),
            ..self.clone()
        };
        let (text, of_images) = match used.image_tokens {
            Some(tokens) => (
                making(RemoteModality::Text),
                tokens.min(used.output_tokens - reasoning),
            ),
            None => (self.clone(), 0),
        };
        let has_image_price = self.has_own_price(Unit::OutputImage);
        let needed = used.images == 0 || !has_image_price;
        if used.images > 0 && needed && used.output_tokens == 0 {
            return Err("the answer does not say how many tokens its images took".to_owned());
        }
        add(
            self,
            &[Unit::InputToken],
            needed,
            input - cached - written,
            false,
        )?;
        add(
            self,
            &[Unit::CachedInputToken, Unit::InputToken],
            needed,
            cached,
            false,
        )?;
        add(
            self,
            &[Unit::CacheWriteToken, Unit::InputToken],
            needed,
            written - long,
            false,
        )?;
        add(
            self,
            &[Unit::CacheWriteToken, Unit::InputToken],
            needed,
            long,
            true,
        )?;
        add(
            &text,
            &[Unit::OutputToken],
            needed,
            used.output_tokens - reasoning - of_images,
            false,
        )?;
        add(
            &making(RemoteModality::Image),
            &[Unit::OutputToken],
            needed,
            of_images,
            false,
        )?;
        add(
            &text,
            &[Unit::ReasoningToken, Unit::OutputToken],
            needed,
            reasoning,
            false,
        )?;
        if has_image_price {
            add(self, &[Unit::OutputImage], true, used.images, false)?;
        }
        add(self, &[Unit::InputImage], false, self.input_images, false)?;
        add(self, &[Unit::Request], false, 1, false)?;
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

/// Whether what a source lists for tier `has` is for the tier `wants`.
fn same_tier(has: Option<&str>, wants: Option<&str>) -> bool {
    match (has, wants) {
        (None, None) => true,
        (Some(has), Some(wants)) => names_tier(has, wants),
        _ => false,
    }
}

/// The kinds of data a price is for. Empty: any.
fn kinds(price: &Price) -> &[RemoteModality] {
    price
        .condition
        .as_ref()
        .map_or(&[], |condition| &condition.modalities)
}

/// Those of `prices` whose cache lives the shortest.
fn shortest_lived(mut prices: Vec<&Price>) -> Vec<&Price> {
    let least = prices.iter().map(|price| lives(price)).min();
    prices.retain(|price| Some(lives(price)) == least);
    prices
}

/// Why one of `prices` is not today's.
fn earlier(prices: &[&Price]) -> Option<String> {
    prices.iter().find_map(|price| {
        let old = price.old.as_ref()?;
        let name = unit_name(price.unit);
        Some(format!(
            "its price for {name} is an earlier one: {}",
            old.reason
        ))
    })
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
            _ if shape.may_hold_images() => {
                Err("the model can put any number of images in its answer".to_owned())
            }
            _ => Ok(shape.images),
        },
    }
}

#[cfg(test)]
#[path = "cost_tests.rs"]
mod tests;
