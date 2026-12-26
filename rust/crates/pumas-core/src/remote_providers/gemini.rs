//! The `price_list` part of the Gemini family adapter (ADR 0018 section 5).
//!
//! Google's page has one section per model, with one table per service tier
//! and one feature per row. A cell can state several prices, by modality,
//! prompt length or date, which a column mapping cannot express. Each line
//! of a cell must be understood whole; otherwise it is recorded as unread.

use chrono::NaiveDate;

use super::document::{flat, parse, plain, Block, Table};
use super::price_list::{label, PriceListReading, PricedRow};
use super::pricing::{clipped, note, Amount, Price, PriceCondition, Slot, Unread, PER_MILLION};
use crate::plugins::remote_provider::{DocumentFormat, PriceUnit, RemoteModality};

/// The label of the table that holds the standard price.
const STANDARD: &str = "Standard";
const FEATURE: &str = "Feature";
/// One table counts for every model its section names. Guards memory against
/// a page that names very many.
const MAX_PRICES: usize = 200_000;
const TOKEN_PRICES: &str = "Paid Tier, per 1M tokens in USD";

pub(super) fn read_price_list(text: &str, format: DocumentFormat) -> PriceListReading {
    let mut reading = PriceListReading::default();
    let mut ids: Vec<String> = Vec::new();
    let mut tier: Option<String> = None;
    let mut token_tables = 0;
    let mut held = 0;
    for block in parse(text, format) {
        match block {
            Block::Heading { .. } => {
                ids.clear();
                tier = None;
            }
            Block::Paragraph(text) => {
                let named = model_ids(&text);
                if !named.is_empty() {
                    ids = named;
                } else if let Some(label) = label(&text) {
                    tier = Some(label);
                }
            }
            Block::Table(table) => {
                let Some(prices) = table.header.last() else {
                    continue;
                };
                if ids.is_empty() || table.header[0] != FEATURE {
                    continue;
                }
                let condition =
                    tier.as_ref()
                        .filter(|tier| *tier != STANDARD)
                        .map(|tier| PriceCondition {
                            description: tier.clone(),
                            tier: Some(tier.clone()),
                            ..PriceCondition::default()
                        });
                let read = if prices.trim_end_matches('*') == TOKEN_PRICES {
                    token_tables += 1;
                    read_table(&table, &condition)
                } else {
                    unread_table(&table, prices, &condition)
                };
                held += ids.len() * (1 + read.prices.len() + read.unread.notes.len());
                if held > MAX_PRICES {
                    return PriceListReading {
                        problems: vec!["the page has more prices than Pumas can hold".to_string()],
                        ..PriceListReading::default()
                    };
                }
                for id in &ids {
                    let row = reading.rows.entry(id.clone()).or_default();
                    row.prices.extend(read.prices.iter().cloned());
                    for text in &read.unread.notes {
                        note(&mut row.unread.notes, text);
                    }
                    row.unread.unknown = row.unread.unknown.take().or(read.unread.unknown.clone());
                    row.unread.media = row.unread.media.take().or(read.unread.media.clone());
                    for (slot, reason) in &read.unread.slots {
                        row.unread
                            .slots
                            .entry(slot.clone())
                            .or_insert_with(|| reason.clone());
                    }
                }
            }
            Block::Anchor(_) => {}
        }
    }
    if token_tables == 0 {
        reading.problems.push(format!(
            "the page has no table with the columns {FEATURE:?} and {TOKEN_PRICES:?}"
        ));
    }
    reading.settled()
}

/// The ids in a line such as `*[`model-id`](/docs/models/model-id)*`.
fn model_ids(paragraph: &str) -> Vec<String> {
    let text = paragraph.trim();
    if !text.starts_with("*[`") {
        return Vec::new();
    }
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace))
        .collect()
}

/// What a row's price is for, where its name says so.
fn slot(feature: &str, tier: &Option<PriceCondition>) -> Option<Slot> {
    let tier = tier.as_ref().and_then(|condition| condition.tier.clone());
    feature_unit(feature).map(|(unit, _)| (unit, tier))
}

fn add_unread(unread: &mut Unread, text: &str, feature: &str, tier: &Option<PriceCondition>) {
    match slot(feature, tier) {
        Some(slot) => unread.add(text, [slot]),
        // Only a request that uses Google's own search or maps meets it, and
        // such a request has no bound anyway.
        None if feature.to_lowercase().starts_with("grounding with ") => unread.add(text, []),
        None if ["image", "audio", "video"]
            .iter()
            .any(|kind| feature.to_lowercase().contains(kind)) =>
        {
            unread.add_media(text)
        }
        None => unread.add_unknown(text),
    }
}

fn unread_table(table: &Table, prices: &str, tier: &Option<PriceCondition>) -> PricedRow {
    let mut row = PricedRow::default();
    let prices = clipped(prices);
    for cells in &table.rows {
        if let (Some(feature), Some(cell)) = (cells.first(), cells.last()) {
            if cell.contains('$') {
                let feature = clipped(&plain(feature));
                let text = format!("{feature}: {} ({prices})", plain(cell));
                add_unread(&mut row.unread, &text, &feature, tier);
            }
        }
    }
    row
}

fn read_table(table: &Table, tier: &Option<PriceCondition>) -> PricedRow {
    let mut row = PricedRow::default();
    for cells in &table.rows {
        let (Some(feature), Some(cell)) = (cells.first(), cells.last()) else {
            continue;
        };
        if !cell.contains('$') {
            continue;
        }
        let feature = clipped(plain(feature).trim_end_matches('*'));
        let known = feature_unit(&feature)
            .filter(|_| cells.len() == table.header.len())
            .and_then(|(unit, modality)| Some((unit, stated_modalities(&feature, modality)?)));
        let Some((unit, modalities)) = known else {
            let text = format!("{feature}: {}", plain(cell));
            add_unread(&mut row.unread, &text, &feature, tier);
            continue;
        };
        for line in price_lines(cell) {
            let read = read_line(&line, unit, &modalities).and_then(|(unit, amount, condition)| {
                let condition = match (tier.clone(), condition) {
                    (Some(tier), Some(condition)) => Some(tier.and(condition).ok()?),
                    (tier, condition) => tier.or(condition),
                };
                let per = if unit.is_token() { PER_MILLION } else { 1 };
                Price::new(unit, per, amount, condition)
            });
            match read {
                Some(price) => row.prices.push(price),
                None => {
                    let text = format!("{feature}: {line}");
                    add_unread(&mut row.unread, &text, &feature, tier);
                }
            }
        }
    }
    row
}

/// The modalities a row is for: by its name, or by what stands in parentheses
/// after it. `None` for a remark that is not known, which may be a condition.
fn stated_modalities(feature: &str, named: Option<RemoteModality>) -> Option<Vec<RemoteModality>> {
    let remark = feature
        .split_once(" (")
        .map(|(_, remark)| remark.trim_end_matches(')'));
    match (named, remark) {
        (named, None | Some("including thinking tokens")) => Some(named.into_iter().collect()),
        (None, Some(remark)) => modalities_in(remark),
        (Some(_), Some(_)) => None,
    }
}

/// The unit a row's prices are for, and the modality its name states.
fn feature_unit(feature: &str) -> Option<(PriceUnit, Option<RemoteModality>)> {
    let name = feature
        .split_once(" (")
        .map_or(feature, |(name, _)| name)
        .to_lowercase();
    Some(match name.as_str() {
        "input price" => (PriceUnit::InputToken, None),
        "text input price" => (PriceUnit::InputToken, Some(RemoteModality::Text)),
        "image input price" => (PriceUnit::InputToken, Some(RemoteModality::Image)),
        "audio input price" => (PriceUnit::InputToken, Some(RemoteModality::Audio)),
        "video input price" => (PriceUnit::InputToken, Some(RemoteModality::Video)),
        "output price" => (PriceUnit::OutputToken, None),
        "context caching price" => (PriceUnit::CachedInputToken, None),
        _ => return None,
    })
}

/// The lines of a cell that state a price of their own. A list that restates
/// one ("Equivalent to $0.03 per 1K image, $0.05 per 2K image") is left out.
fn price_lines(cell: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut restating = false;
    for line in cell.lines() {
        let line = flat(line.trim().trim_end_matches('\\'));
        let per_image = |text: &str| {
            dollars(text.strip_prefix("and ").unwrap_or(text))
                .is_some_and(|(_, after)| after.starts_with(" per ") && after.contains(" image"))
        };
        restating =
            line.to_lowercase().starts_with("equivalent to") || (restating && per_image(&line));
        if line.contains('$') && !restating {
            lines.push(line.trim_end_matches([',', '.']).to_string());
        }
    }
    lines
}

type LinePrice = (PriceUnit, Amount, Option<PriceCondition>);

/// One line such as `$2.00 (text / image), prompts <= 200k tokens`. `None`
/// unless every part of it is understood.
fn read_line(line: &str, unit: PriceUnit, modalities: &[RemoteModality]) -> Option<LinePrice> {
    let (amount, mut rest) = dollars(line)?;
    let mut unit = unit;
    let mut condition = PriceCondition::default();
    let mut words: Vec<String> = Vec::new();
    // The same price per minute: `or $0.005/min`, `or ~$0.002/min`.
    if let Some(other) = rest.strip_prefix(" or ") {
        let (_, after) = dollars(other.trim_start_matches('~'))?;
        rest = after.strip_prefix("/min")?;
    }
    loop {
        rest = rest.trim_start_matches([' ', ',', '*']);
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix("/ 1,000,000 tokens per hour (storage price)") {
            if unit != PriceUnit::CachedInputToken {
                return None;
            }
            unit = PriceUnit::CacheStorageTokenHour;
            rest = after;
        } else if let Some(after) = rest.strip_prefix("per image") {
            unit = match unit {
                PriceUnit::InputToken => PriceUnit::InputImage,
                PriceUnit::OutputToken => PriceUnit::OutputImage,
                _ => return None,
            };
            rest = after;
        } else if let Some(after) = rest.strip_prefix('(') {
            let (inner, after) = after.split_once(')')?;
            rest = after;
            // `($0.00016 per second)` restates the price.
            if dollars(inner).is_some_and(|(_, after)| after.starts_with(" per ")) {
                continue;
            }
            // What a line says holds before what its row's name says of all
            // lines, unless the name is of one modality.
            let stated = modalities_in(inner)?;
            if !condition.modalities.is_empty() || (modalities.len() == 1 && stated != modalities) {
                return None;
            }
            condition.modalities = stated;
            words.push(inner.to_string());
        } else if let Some(after) = rest.strip_prefix("prompts ") {
            let (over, after) = if let Some(after) = after.strip_prefix("<= ") {
                (false, after)
            } else {
                (true, after.strip_prefix("> ")?)
            };
            let (tokens, after) = thousands(after)?;
            if over {
                condition.prompt_tokens_over = Some(tokens);
            } else {
                condition.prompt_tokens_up_to = Some(tokens);
            }
            words.push(rest[..rest.len() - after.len()].to_string());
            rest = after.strip_prefix(" tokens").unwrap_or(after);
        } else if let Some(after) = rest.strip_prefix("through ") {
            let (day, after) = date(after)?;
            condition.valid_through = Some(day);
            words.push(rest[..rest.len() - after.len()].to_string());
            rest = after;
        } else {
            let after = rest.strip_prefix("starting ")?;
            let (day, after) = date(after)?;
            condition.valid_from = Some(day);
            words.push(rest[..rest.len() - after.len()].to_string());
            rest = after;
        }
    }
    if condition.modalities.is_empty() {
        condition.modalities = modalities.to_vec();
        if words.is_empty() {
            words.extend(modalities.iter().map(|m| format!("{m:?}").to_lowercase()));
        }
    }
    condition.description = words.join(", ");
    let condition = (condition != PriceCondition::default()).then_some(condition);
    Some((unit, amount, condition))
}

/// `$1.25 rest` as the amount and what follows it.
fn dollars(text: &str) -> Option<(Amount, &str)> {
    let text = text.strip_prefix('$')?;
    let mut end = text
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.' && ch != ',')
        .unwrap_or(text.len());
    // A comma or full stop that ends the amount belongs to the sentence.
    while text[..end].ends_with(['.', ',']) {
        end -= 1;
    }
    Some((Amount::parse(&text[..end])?, &text[end..]))
}

/// `text / image / video` or `text and thinking`; `None` for a word that is
/// no modality.
fn modalities_in(text: &str) -> Option<Vec<RemoteModality>> {
    let mut found = Vec::new();
    for word in text.split(['/', ',']) {
        let modality = match word.trim() {
            "text" | "text and thinking" => RemoteModality::Text,
            "image" | "images" | "reference image" => RemoteModality::Image,
            "audio" => RemoteModality::Audio,
            "video" | "video at 1 FPS" => RemoteModality::Video,
            // Named beside others only; Pumas has no modality for it.
            "PDF" => continue,
            _ => return None,
        };
        if !found.contains(&modality) {
            found.push(modality);
        }
    }
    (!found.is_empty()).then_some(found)
}

/// `200k` as 200000.
fn thousands(text: &str) -> Option<(u64, &str)> {
    let end = text.find(|ch: char| !ch.is_ascii_digit())?;
    let after = text[end..].strip_prefix('k')?;
    let tokens = text[..end].parse::<u64>().ok()?.checked_mul(1000)?;
    Some((tokens, after))
}

/// `December 31, 2026` as `2026-12-31`.
fn date(text: &str) -> Option<(String, &str)> {
    let (month_and_day, after) = text.split_once(", ")?;
    let end = after
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(after.len());
    let day =
        NaiveDate::parse_from_str(&format!("{month_and_day}, {}", &after[..end]), "%B %d, %Y")
            .ok()?;
    Some((day.format("%Y-%m-%d").to_string(), &after[end..]))
}

#[cfg(test)]
#[path = "gemini_tests.rs"]
mod tests;
