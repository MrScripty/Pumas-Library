//! Reads a published price list by its manifest's `rows` mapping, and joins
//! its rows to catalog entries (ADR 0018 section 5).
//!
//! Every part of a table that decides a price must be one the manifest
//! declares: the heading or anchor, the label, every column, and any text in
//! parentheses after a model's name. Anything else is not read, with the
//! reason.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use super::document::{flat, parse, plain, Block, Table};
use super::pricing::{
    clipped, consistent, note, ungrouped, Amount, Missing, Price, PriceCondition, Slot, Unread,
};
use crate::plugins::remote_provider::{
    ConditionRule, DocumentFormat, JoinField, PriceCells, PriceColumn, PriceRows, PriceTable,
    RowJoin, RowQualifier,
};

/// The prices one page gives one model, by the name the page uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PricedRow {
    pub prices: Vec<Price>,
    pub unread: Unread,
    /// Why the model is charged for work no request asks for, if it is.
    pub unasked: Option<String>,
}

/// What a page gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PriceListReading {
    /// By the name the page uses for the model.
    pub rows: BTreeMap<String, PricedRow>,
    /// Parts of the page that were not read, with why.
    pub problems: Vec<String>,
    /// What the tables that were not found or not read have prices for, with
    /// why.
    pub missing: BTreeMap<Slot, Missing>,
}

impl PriceListReading {
    /// `table`, or a row of it, could not be read.
    fn lacks(&mut self, table: &PriceTable, reason: &str) {
        let has_modalities = |rule: &ConditionRule| !rule.modalities.is_empty();
        for column in &table.columns {
            let missing = self
                .missing
                .entry(slot(table, column))
                .or_insert_with(|| Missing {
                    reason: reason.to_owned(),
                    by_modality: false,
                });
            missing.by_modality |= table.modality_column.is_some()
                || column.condition.as_ref().is_some_and(has_modalities);
        }
    }

    /// Drops repeats and disputed amounts once every table is read.
    pub(super) fn settled(mut self) -> Self {
        for row in self.rows.values_mut() {
            row.prices = consistent(std::mem::take(&mut row.prices), &mut row.unread);
        }
        self
    }
}

pub(super) fn read_rows(text: &str, format: DocumentFormat, map: &PriceRows) -> PriceListReading {
    let blocks = parse(text, format);
    let paragraphs: Vec<String> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Paragraph(text) => Some(plain(text)),
            _ => None,
        })
        .collect();
    let mut reading = PriceListReading::default();
    if let Some(scale) = &map.scale_text {
        if !paragraphs.iter().any(|text| text.contains(scale.as_str())) {
            note(
                &mut reading.problems,
                &format!(
                    "the page no longer says {scale:?}, so the scale of its prices is unknown"
                ),
            );
            return reading;
        }
    }
    let reader = Reader {
        map,
        thresholds: map
            .thresholds
            .iter()
            .map(|(id, template)| (id.clone(), threshold(&paragraphs, template)))
            .collect(),
        paragraphs: &paragraphs,
        sentences: RefCell::default(),
    };
    let mut found = vec![false; map.tables.len()];
    for (table, place) in tables(&blocks) {
        let candidates: Vec<usize> = (0..map.tables.len())
            .filter(|at| place.matches(&map.tables[*at]))
            .collect();
        if candidates.is_empty() {
            continue;
        }
        match candidates
            .iter()
            .find(|at| columns_match(&map.tables[**at], table))
        {
            Some(at) => {
                found[*at] = true;
                reader.read_table(table, &map.tables[*at], &mut reading);
            }
            None => note(
                &mut reading.problems,
                &format!(
                    "a table under {} has columns this manifest does not declare: {}",
                    place.name(),
                    table.header.join(", ")
                ),
            ),
        }
    }
    for (table, _) in map.tables.iter().zip(&found).filter(|(_, found)| !**found) {
        let reason = format!(
            "no table was found under {} with the column {:?}",
            table
                .heading
                .as_ref()
                .or(table.anchor.as_ref())
                .map_or_else(String::new, |name| match &table.label {
                    Some(label) => format!("{name:?}, {label:?}"),
                    None => format!("{name:?}"),
                }),
            table.columns[0].header
        );
        reading.lacks(table, &reason);
        note(&mut reading.problems, &reason);
    }
    reading.settled()
}

/// What a column of a table has prices for.
fn slot(table: &PriceTable, column: &PriceColumn) -> Slot {
    let tier = [&column.condition, &table.condition]
        .into_iter()
        .flatten()
        .find_map(|rule| rule.tier.clone());
    (column.unit, tier)
}

/// Where a table is on the page.
#[derive(Debug, Default, Clone)]
struct Place {
    heading: Option<Rc<str>>,
    /// Shared, since a place is copied for each of its tables.
    anchors: Rc<HashSet<String>>,
    last_anchor: Option<Rc<str>>,
    label: Option<String>,
    /// The label came after the heading.
    label_after_heading: bool,
    label_after_anchor: bool,
}

impl Place {
    fn matches(&self, table: &PriceTable) -> bool {
        if let Some(heading) = &table.heading {
            if self.heading.as_deref() != Some(heading.as_str()) {
                return false;
            }
        }
        if let Some(anchor) = &table.anchor {
            if !self.anchors.contains(anchor) {
                return false;
            }
        }
        match &table.label {
            Some(label) => self.label.as_ref() == Some(label),
            // An undeclared label may name another tier.
            None => {
                !(table.heading.is_some() && self.label_after_heading)
                    && !(table.anchor.is_some() && self.label_after_anchor)
            }
        }
    }

    fn name(&self) -> String {
        let place = self
            .heading
            .as_deref()
            .into_iter()
            .chain(self.last_anchor.as_deref())
            .chain(self.label.as_deref())
            .map(|name| format!("{name:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        if place.is_empty() {
            "the top of the page".to_string()
        } else {
            place
        }
    }
}

fn tables(blocks: &[Block]) -> Vec<(&Table, Place)> {
    let mut place = Place::default();
    let mut last_was_anchor = false;
    let mut found = Vec::new();
    for block in blocks {
        let mut is_anchor = false;
        match block {
            Block::Heading { text, anchor } => {
                place.heading = Some(Rc::from(clipped(text)));
                place.label_after_heading = false;
                if let Some(anchor) = anchor {
                    let anchor = clipped(anchor);
                    place.last_anchor = Some(Rc::from(anchor.as_str()));
                    place.anchors = Rc::new(HashSet::from([anchor]));
                    place.label_after_anchor = false;
                }
            }
            Block::Anchor(id) => {
                // Anchors side by side name the same place.
                if !last_was_anchor {
                    place.anchors = Rc::default();
                }
                let id = clipped(id);
                place.last_anchor = Some(Rc::from(id.as_str()));
                Rc::make_mut(&mut place.anchors).insert(id);
                place.label = None;
                place.label_after_anchor = false;
                is_anchor = true;
            }
            Block::Paragraph(text) => {
                if let Some(label) = label(text) {
                    place.label = Some(label);
                    place.label_after_heading = true;
                    place.label_after_anchor = true;
                }
            }
            Block::Table(table) => found.push((table, place.clone())),
        }
        last_was_anchor = is_anchor;
    }
    found
}

/// Longer lines are no name. A label is copied for each of its tables.
const MAX_LABEL: usize = 100;

/// A line that stands alone as a name: a few words and no sentence.
pub(super) fn label(paragraph: &str) -> Option<String> {
    let text = plain(paragraph);
    (!text.is_empty()
        && text.len() <= MAX_LABEL
        && text.split(' ').count() <= 5
        && !paragraph.trim().contains('\n')
        && !text.ends_with(['.', ':', ',', ';', '!', '?'])
        && !paragraph
            .trim_start()
            .starts_with(['*', '-', '>', '[', '!']))
    .then_some(text)
}

/// Every column of the table is declared, and every declared one is there.
fn columns_match(map: &PriceTable, table: &Table) -> bool {
    let declared: Vec<&String> = std::iter::once(&map.model_column)
        .chain(map.modality_column.iter().map(|column| &column.header))
        .chain(map.columns.iter().map(|column| &column.header))
        .chain(&map.ignore_columns)
        .collect();
    table.header.len() == declared.len()
        && declared
            .iter()
            .all(|name| table.header.iter().filter(|header| header == name).count() == 1)
}

/// The number a sentence of the page states where `template` has `{tokens}`.
fn threshold(paragraphs: &[String], template: &str) -> Result<u64, String> {
    let mut stated: Vec<u64> = paragraphs
        .iter()
        .filter_map(|text| tokens_in(text, template, true).map(|(tokens, _)| tokens))
        .collect();
    stated.sort_unstable();
    stated.dedup();
    match stated.as_slice() {
        [tokens] => Ok(*tokens),
        [] => Err(format!("the page no longer states {template:?}")),
        _ => Err(format!(
            "the page states {template:?} with different numbers"
        )),
    }
}

/// The number at `{tokens}` and what follows the template. `anywhere` lets
/// the template start inside `text`.
fn tokens_in(text: &str, template: &str, anywhere: bool) -> Option<(u64, String)> {
    let (before, after) = template.split_once("{tokens}")?;
    let start = if anywhere {
        text.find(before)?
    } else {
        text.starts_with(before).then_some(0)?
    } + before.len();
    let rest = &text[start..];
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit() && ch != ',')
        .unwrap_or(rest.len());
    let tokens = ungrouped(rest[..end].trim_end_matches(','))?.parse().ok()?;
    let following = rest[end..].strip_prefix(after)?;
    Some((tokens, following.to_string()))
}

struct Reader<'a> {
    map: &'a PriceRows,
    thresholds: BTreeMap<String, Result<u64, String>>,
    paragraphs: &'a [String],
    /// Sentences already looked for, by how they begin.
    sentences: RefCell<HashMap<String, Option<String>>>,
}

impl Reader<'_> {
    fn condition(
        &self,
        rule: &Option<crate::plugins::remote_provider::ConditionRule>,
    ) -> Result<Option<PriceCondition>, String> {
        rule.as_ref()
            .map(|rule| {
                PriceCondition::from_rule(rule, &self.thresholds, |begins| {
                    self.sentences
                        .borrow_mut()
                        .entry(begins.to_string())
                        .or_insert_with(|| self.sentence(begins))
                        .clone()
                })
            })
            .transpose()
    }

    fn sentence(&self, begins: &str) -> Option<String> {
        self.paragraphs.iter().find_map(|text| {
            let sentence = &text[text.find(begins)?..];
            let end = sentence.find(". ").unwrap_or(sentence.len());
            Some(clipped(sentence[..end].trim_end_matches('.')))
        })
    }

    fn read_table(&self, table: &Table, map: &PriceTable, reading: &mut PriceListReading) {
        let at = |name: &String| table.header.iter().position(|header| header == name);
        let Some(model_at) = at(&map.model_column) else {
            return;
        };
        for cells in &table.rows {
            if cells.len() != table.header.len() {
                // Which cell is whose is unknown, the model's name included.
                let reason = format!(
                    "a row that starts with {:?} has {} cells under {} columns",
                    cells
                        .first()
                        .map(|cell| clipped(&plain(cell)))
                        .unwrap_or_default(),
                    cells.len(),
                    table.header.len()
                );
                note(&mut reading.problems, &reason);
                reading.lacks(map, &clipped(&reason));
                continue;
            }
            let (name, qualifiers) = named(&plain(&cells[model_at]));
            if name.is_empty() {
                continue;
            }
            let row = reading.rows.entry(name).or_default();
            for charge in &map.unasked {
                let cell = at(&charge.column).map(|at| plain(&cells[at]));
                let has_word = cell.is_some_and(|cell| {
                    cell.split(|ch: char| !ch.is_alphanumeric())
                        .any(|word| word.eq_ignore_ascii_case(&charge.value))
                });
                if has_word {
                    row.unasked.get_or_insert_with(|| charge.reason.clone());
                }
            }
            let modality = match &map.modality_column {
                None => Ok(None),
                Some(column) => {
                    let text = at(&column.header)
                        .map(|at| plain(&cells[at]))
                        .unwrap_or_default();
                    column
                        .map
                        .get(&text)
                        .map(|modality| {
                            Some(PriceCondition {
                                description: text.to_lowercase(),
                                modalities: vec![*modality],
                                ..PriceCondition::default()
                            })
                        })
                        .ok_or_else(|| {
                            format!(
                                "the price list's {} {text:?} is not known",
                                column.header.to_lowercase()
                            )
                        })
                }
            };
            let shared = self
                .condition(&map.condition)
                .and_then(|table| both(table, modality?))
                .and_then(|condition| {
                    qualifiers.iter().try_fold(condition, |condition, text| {
                        both(condition, self.qualifier(text)?)
                    })
                });
            let shared = match shared {
                Ok(shared) => shared,
                Err(reason) => {
                    row.unread
                        .add(&reason, map.columns.iter().map(|column| slot(map, column)));
                    continue;
                }
            };
            for column in &map.columns {
                let cell = at(&column.header)
                    .map(|at| plain(&cells[at]))
                    .unwrap_or_default();
                match self.price(&cell, column, &shared) {
                    Ok(Some(price)) => row.prices.push(price),
                    Ok(None) => {}
                    Err(reason) => row.unread.add(&reason, [slot(map, column)]),
                }
            }
            for column in &map.ignore_columns {
                let cell = at(column).map(|at| plain(&cells[at])).unwrap_or_default();
                if cell.contains('$') {
                    row.unread
                        .add_media(&format!("{column}: {cell} (not a unit Pumas reads)"));
                }
            }
        }
    }

    fn price(
        &self,
        cell: &str,
        column: &PriceColumn,
        shared: &Option<PriceCondition>,
    ) -> Result<Option<Price>, String> {
        let Some(amount) = cell_amount(cell, &self.map.cells)
            .map_err(|reason| format!("{}: {reason}", column.header))?
        else {
            return Ok(None);
        };
        let condition = both(shared.clone(), self.condition(&column.condition)?)?;
        Price::new(column.unit, self.map.per_tokens, amount, condition)
            .map(Some)
            .ok_or_else(|| format!("{}: {cell} is out of range", column.header))
    }

    /// What text in parentheses after a name says about the row's prices.
    fn qualifier(&self, text: &str) -> Result<Option<PriceCondition>, String> {
        for qualifier in &self.map.qualifiers {
            let Some((tokens, following)) = qualifier_match(text, qualifier) else {
                continue;
            };
            if !following.is_empty() && !qualifier.prefix {
                continue;
            }
            if qualifier.note {
                return Ok(None);
            }
            if qualifier.condition.is_some() {
                return self.condition(&qualifier.condition);
            }
            return Ok(Some(PriceCondition {
                description: text.to_string(),
                prompt_tokens_up_to: tokens.filter(|_| qualifier.prompt_up_to),
                prompt_tokens_over: tokens.filter(|_| qualifier.prompt_over),
                ..PriceCondition::default()
            }));
        }
        Err(format!(
            "the price list's row says \"({text})\", which Pumas does not know how to read"
        ))
    }
}

fn qualifier_match(text: &str, qualifier: &RowQualifier) -> Option<(Option<u64>, String)> {
    if qualifier.text.contains("{tokens}") {
        let (tokens, following) = tokens_in(text, &qualifier.text, false)?;
        return Some((Some(tokens), following));
    }
    text.strip_prefix(qualifier.text.as_str())
        .map(|following| (None, following.to_string()))
}

fn both(
    a: Option<PriceCondition>,
    b: Option<PriceCondition>,
) -> Result<Option<PriceCondition>, String> {
    match (a, b) {
        (Some(a), Some(b)) => a.and(b).map(Some),
        (a, b) => Ok(a.or(b)),
    }
}

/// `$4 / MTok` as an amount, `-` as none.
fn cell_amount(cell: &str, map: &PriceCells) -> Result<Option<Amount>, String> {
    if cell.is_empty() || map.none.iter().any(|none| none == cell) {
        return Ok(None);
    }
    if map.free.iter().any(|free| free == cell) {
        return Ok(Some(Amount::ZERO));
    }
    let unknown = || format!("{cell} (not a price Pumas can read)");
    let rest = cell.strip_prefix('$').ok_or_else(unknown)?;
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.' && ch != ',')
        .unwrap_or(rest.len());
    let amount = Amount::parse(&rest[..end]).ok_or_else(unknown)?;
    let suffix = rest[end..].trim();
    let known = if map.suffixes.is_empty() {
        suffix.is_empty()
    } else {
        map.suffixes.iter().any(|known| known == suffix)
    };
    known.then_some(Some(amount)).ok_or_else(unknown)
}

/// `Name (one) (two)` as the name and what is in its parentheses.
fn named(text: &str) -> (String, Vec<String>) {
    let Some(start) = text.find(" (") else {
        return (text.to_string(), Vec::new());
    };
    let mut qualifiers = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for ch in text[start..].chars() {
        match ch {
            '(' => {
                depth += 1;
                if depth > 1 {
                    current.push(ch);
                }
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    qualifiers.push(flat(&std::mem::take(&mut current)));
                } else {
                    current.push(ch);
                }
            }
            _ if depth == 0 && ch.is_whitespace() => {}
            // Text after the parentheses is part of what must be known.
            _ => current.push(ch),
        }
    }
    let rest = flat(&current);
    if !rest.is_empty() {
        qualifiers.push(rest);
    }
    (text[..start].trim().to_string(), qualifiers)
}

/// The page name each entry joins, or why it joins none.
pub(super) fn join<'a>(
    reading: &'a PriceListReading,
    by: &RowJoin,
    entries: &[(&str, Option<&str>)],
) -> Vec<Result<&'a PricedRow, String>> {
    let key = |entry: &(&str, Option<&str>)| -> Option<String> {
        match by.field {
            JoinField::Id => Some(entry.0.to_string()),
            JoinField::Name => entry.1.map(str::to_string),
        }
    };
    let joined: Vec<Result<&String, String>> = entries
        .iter()
        .map(|entry| {
            let Some(key) = key(entry) else {
                return Err("the model list gives no name to find its price by".to_string());
            };
            let exact = reading.rows.get_key_value(&key);
            let untagged = || {
                key.split_once(':')
                    .filter(|_| by.without_tag)
                    .and_then(|(name, _)| reading.rows.get_key_value(name))
            };
            exact
                .or_else(untagged)
                .map(|(name, _)| name)
                .ok_or_else(|| format!("the price list has no row for {key:?}"))
        })
        .collect();
    let mut fits: HashMap<&String, usize> = HashMap::new();
    for name in joined.iter().flatten() {
        *fits.entry(name).or_default() += 1;
    }
    joined
        .iter()
        .map(|name| {
            let name = name.clone()?;
            let models = fits[name];
            if models > 1 {
                return Err(format!(
                    "the price list's row {name:?} fits {models} models, so it prices none of them"
                ));
            }
            Ok(&reading.rows[name])
        })
        .collect()
}

/// Whether `id` names a version of the model `name`, such as
/// `name-2026-01-31`.
pub(super) fn is_version(id: &str, name: &str) -> bool {
    id.strip_prefix(name)
        .is_some_and(|rest| rest.starts_with('-'))
}

/// Why a model without a row is charged for work no request asks for, if it
/// is: it is a version of one that has a row.
pub(super) fn unasked_by_version(reading: &PriceListReading, id: &str) -> Option<String> {
    (reading.rows.iter())
        .find(|(name, row)| row.unasked.is_some() && is_version(id, name))
        .and_then(|(_, row)| row.unasked.clone())
}

#[cfg(test)]
#[path = "price_list_tests.rs"]
mod tests;
