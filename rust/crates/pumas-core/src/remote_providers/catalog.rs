//! A provider's model list, read by its manifest's JSON pointers (ADR 0018
//! section 4). A fact the list does not state is absent; Pumas never infers
//! one from an id.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pricing::{
    consistent, note, Amount, ModelPricing, Price, PriceCondition, Unread, UtcWindow,
};
use crate::access::OperationName;
use crate::plugins::remote_provider::{
    CatalogFields, CatalogPriceField, CatalogPricing, ModalityField, PriceUnit, RemoteModality,
};

/// One model of a provider, as its list describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RemoteModel {
    /// `<provider id>:<provider_model_id>`.
    pub id: String,
    /// The provider's own id, sent as it is.
    pub provider_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<RemoteModality>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_modalities: Option<Vec<RemoteModality>>,
    /// The library category of a use the modalities alone cannot tell apart,
    /// such as a reranker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The operations the provider says the model does. `None` when it states
    /// none, and then only its modalities tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<OperationName>>,
    /// `active`, `deprecated`, `retired`, or a value Pumas does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<String>,
    /// When the provider stops serving the model (RFC 3339 or `YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// For display and grouping only; it identifies nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weights_repo: Option<String>,
    /// What a rolling alias points at now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_target: Option<String>,
    /// Whether the model can be asked not to think before it answers. `None`
    /// when the list does not say, and then nobody may ask for it: a model
    /// that always thinks can refuse the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_optional: Option<bool>,
    /// The facts above that the provider's list does not state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
    /// Values of the list Pumas does not know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// Why there is no price from the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_reason: Option<String>,
    /// Why nobody can say what a request costs at most, whatever it asks for:
    /// the model does paid work by itself, such as a web search before every
    /// answer, or passes the request on to others of its choice. It is the
    /// provider's to say, so a price the owner enters does not change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charges_unasked: Option<String>,
}

pub const LIFECYCLE_RETIRED: &str = "retired";

/// The id a remote model has in Pumas.
pub fn remote_model_id(provider_id: &str, provider_model_id: &str) -> String {
    format!("{provider_id}:{provider_model_id}")
}

/// Reads one entry. `Err` says why it is no model.
pub(super) fn read_entry(
    provider_id: &str,
    fields: &CatalogFields,
    entry: &Value,
) -> Result<RemoteModel, String> {
    let raw = entry
        .pointer(&fields.id.pointer)
        .and_then(Value::as_str)
        .ok_or("an entry of the model list has no id")?;
    let id = match &fields.id.strip_prefix {
        Some(prefix) => raw.strip_prefix(prefix.as_str()).unwrap_or(raw),
        None => raw,
    };
    if id.is_empty() || id.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("an entry of the model list has an id Pumas cannot use".to_string());
    }
    let mut unread = Vec::new();
    let text = |pointer: &Option<String>| -> Option<String> {
        let value = entry.pointer(pointer.as_deref()?)?.as_str()?.trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    // Zero is how a list says "no such limit" for a media model.
    let count = |pointer: &Option<String>| -> Option<u64> {
        entry
            .pointer(pointer.as_deref()?)?
            .as_u64()
            .filter(|count| *count > 0)
    };
    let time = |pointer: &Option<String>| -> Option<Value> {
        Some(entry.pointer(pointer.as_deref()?)?.clone())
    };
    let input_modalities = modalities(entry, fields.input_modalities.as_ref(), &mut unread);
    let output_modalities = modalities(entry, fields.output_modalities.as_ref(), &mut unread);
    let category = fields.category.as_ref().and_then(|category| {
        entry
            .pointer(&category.list)?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .find_map(|name| category.map.get(name))
            .cloned()
    });
    let capabilities = fields.capabilities.as_ref().and_then(|field| {
        let stated = entry.pointer(&field.list)?.as_array()?;
        let named: BTreeSet<_> = stated
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|name| field.map.get(name).cloned())
            .collect();
        // Work Pumas does not know is still stated: nothing else is guessed.
        (!stated.is_empty()).then(|| named.into_iter().collect())
    });
    let thinking_optional = fields.thinking.as_ref().and_then(|field| {
        let settings = entry.pointer(&field.list)?.as_array()?;
        let takes_it = settings.iter().any(|name| *name == field.value.as_str());
        let always = entry.pointer(&field.always)?.as_bool()?;
        takes_it.then_some(!always)
    });
    let mut model = RemoteModel {
        id: remote_model_id(provider_id, id),
        provider_model_id: id.to_string(),
        name: text(&fields.name),
        created: time(&fields.created).and_then(|value| unix_seconds(&value)),
        context_length: count(&fields.context_length),
        max_output_tokens: count(&fields.max_output_tokens),
        input_modalities,
        output_modalities,
        category,
        capabilities,
        lifecycle: text(&fields.lifecycle).map(|text| text.to_lowercase()),
        expires_at: time(&fields.expires_at).and_then(|value| date_text(&value)),
        model_family: text(&fields.model_family),
        weights_repo: text(&fields.weights_repo),
        alias_target: text(&fields.alias_target),
        thinking_optional,
        unread,
        ..RemoteModel::default()
    };
    model.absent = [
        ("name", model.name.is_none()),
        ("created", model.created.is_none()),
        ("context_length", model.context_length.is_none()),
        ("max_output_tokens", model.max_output_tokens.is_none()),
        ("input_modalities", model.input_modalities.is_none()),
        ("output_modalities", model.output_modalities.is_none()),
        ("lifecycle", model.lifecycle.is_none()),
    ]
    .into_iter()
    .filter(|(_, absent)| *absent)
    .map(|(name, _)| name.to_string())
    .collect();
    Ok(model)
}

fn modalities(
    entry: &Value,
    field: Option<&ModalityField>,
    unread: &mut Vec<String>,
) -> Option<Vec<RemoteModality>> {
    let field = field?;
    let mut found: BTreeSet<RemoteModality> = field.protocol.iter().copied().collect();
    let listed = field
        .list
        .as_ref()
        .and_then(|list| entry.pointer(list))
        .and_then(Value::as_array);
    for name in listed.into_iter().flatten().filter_map(Value::as_str) {
        match field.map.get(name) {
            Some(modality) => {
                found.insert(*modality);
            }
            None if field.not_modalities.iter().any(|known| known == name) => {}
            None => note(unread, name),
        }
    }
    for (pointer, modality) in &field.flags {
        if entry.pointer(pointer).and_then(Value::as_bool) == Some(true) {
            found.insert(*modality);
        }
    }
    (!found.is_empty()).then(|| found.into_iter().collect())
}

fn unix_seconds(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|time| time.timestamp()),
        _ => None,
    }
}

fn date_text(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => DateTime::<Utc>::from_timestamp(number.as_i64()?, 0)
            .map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true)),
        Value::String(text) => (DateTime::parse_from_rfc3339(text).is_ok()
            || NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok())
        .then(|| text.clone()),
        _ => None,
    }
}

/// What one read of a price gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PriceReading {
    Prices {
        prices: Vec<Price>,
        unread: Unread,
    },
    /// The source states that there is no fixed price, or states none.
    None(String),
    /// A price may be there, but Pumas could not read it.
    Unreadable(String),
}

/// The prices in an entry of the model list.
pub(super) fn read_prices(entry: &Value, map: &CatalogPricing) -> PriceReading {
    let Some(object) = entry.pointer(&map.object).and_then(Value::as_object) else {
        return PriceReading::Unreadable("the model list gives this model no prices".to_string());
    };
    let mut covered: BTreeMap<&str, &str> = BTreeMap::new();
    for exception in &map.exceptions {
        let applies = entry
            .pointer(&exception.list)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|item| *item == exception.value));
        if applies && exception.fields.is_empty() {
            return PriceReading::None(exception.reason.clone());
        }
        if applies {
            covered.extend(
                exception
                    .fields
                    .iter()
                    .map(|name| (name.as_str(), exception.reason.as_str())),
            );
        }
    }
    let units = || {
        map.units
            .iter()
            .filter(|field| !covered.contains_key(field.field.as_str()))
    };
    let mut unread = Unread::default();
    let mut prices = Vec::new();
    let mut dynamic = false;
    let read = |object: &serde_json::Map<String, Value>,
                field: &CatalogPriceField,
                condition: Option<&PriceCondition>,
                unread: &mut Unread,
                dynamic: &mut bool|
     -> Option<Price> {
        let stated = match object.get(&field.field)? {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Null => return None,
            _ => "a value that is no number".to_string(),
        };
        if map.dynamic.contains(&stated) {
            *dynamic = true;
            return None;
        }
        let own = field.condition.as_ref().map(|rule| PriceCondition {
            description: rule.description.clone(),
            tier: rule.tier.clone(),
            modalities: rule.modalities.clone(),
            cache_ttl_seconds: rule.cache_ttl_seconds,
            ..PriceCondition::default()
        });
        let price = match (condition.cloned(), own) {
            (Some(a), Some(b)) => a.and(b).map(Some),
            (a, b) => Ok(a.or(b)),
        }
        .and_then(|condition| {
            Amount::parse(&stated)
                .and_then(|amount| Price::new(field.unit, 1, amount, condition))
                .ok_or_else(|| "not a price Pumas can read".to_string())
        });
        match price {
            Ok(price) => Some(price),
            Err(reason) => {
                let tier = field.condition.as_ref().and_then(|rule| rule.tier.clone());
                unread.add(
                    &format!("{}: {stated} ({reason})", field.field),
                    [(field.unit, tier)],
                );
                None
            }
        }
    };
    for field in units() {
        prices.extend(read(object, field, None, &mut unread, &mut dynamic));
    }
    let overrides = map.overrides.as_ref();
    let note_other = |name: &str, value: &Value, unread: &mut Unread| {
        let text = |reason: &str| format!("{name}: {} ({reason})", shown(value));
        if let Some(reason) = covered.get(name) {
            unread.add_unknown(&text(reason));
        } else if let Some(reason) = map.unclear.get(name) {
            unread.add_media(&text(reason));
        } else if let Some(reason) = map.reductions.get(name) {
            unread.add(&text(reason), []);
        } else {
            unread.add_unknown(&text("not a price Pumas knows"));
        }
    };
    for (name, value) in object {
        let known = units().any(|field| field.field == *name)
            || overrides.is_some_and(|overrides| overrides.field == *name);
        if known || is_nothing(value) {
            continue;
        }
        note_other(name, value, &mut unread);
    }
    if let Some(stated) = overrides.and_then(|overrides| object.get(&overrides.field)) {
        const UNKNOWN: &str = "the conditional prices are not in a form Pumas knows";
        // Any of the token prices may be another one under some condition.
        let tokens = || {
            [
                (PriceUnit::InputToken, None),
                (PriceUnit::OutputToken, None),
            ]
        };
        let listed = match stated {
            Value::Array(listed) => listed.as_slice(),
            Value::Null => &[],
            _ => {
                unread.add(UNKNOWN, tokens());
                &[]
            }
        };
        for change in listed {
            let Some(change) = change.as_object() else {
                unread.add(UNKNOWN, tokens());
                continue;
            };
            for (name, value) in change {
                if map.unclear.contains_key(name) && !is_nothing(value) {
                    note_other(name, value, &mut unread);
                }
            }
            match override_condition(change, map) {
                Ok(condition) => {
                    for field in units() {
                        prices.extend(read(
                            change,
                            field,
                            Some(&condition),
                            &mut unread,
                            &mut dynamic,
                        ));
                    }
                }
                Err(reason) => unread.add(&reason, tokens()),
            }
        }
    }
    if dynamic {
        return PriceReading::None(
            "the provider decides this model's price for each request".to_string(),
        );
    }
    let prices = consistent(prices, &mut unread);
    match (prices.is_empty(), unread.is_empty()) {
        (false, _) => PriceReading::Prices { prices, unread },
        (true, true) => PriceReading::None("the model list states no price".to_string()),
        (true, false) => PriceReading::Unreadable(unread.notes.join("; ")),
    }
}

/// Why the model is charged for work no request asks for, if it is.
pub(super) fn charges_unasked(entry: &Value, map: &CatalogPricing) -> Option<String> {
    let prices = entry.pointer(&map.object)?.as_object()?;
    // A router. Some ask several models and let them search.
    let conditional = (map.overrides.as_ref())
        .and_then(|overrides| prices.get(&overrides.field)?.as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_object);
    let is_dynamic = |prices: &serde_json::Map<String, Value>| {
        (map.units.iter())
            .filter_map(|field| prices.get(&field.field))
            .any(|price| map.dynamic.contains(&shown(price)))
    };
    if std::iter::once(prices).chain(conditional).any(is_dynamic) {
        return Some(
            "the provider decides for each request which models do the work, how much of it they \
             do and what it costs"
                .to_owned(),
        );
    }
    let charge = map.unasked.iter().find(|charge| {
        let does = (entry.pointer(&charge.list))
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|item| *item == charge.value));
        does && (prices.get(&charge.field)).is_some_and(|price| !is_nothing(price))
    });
    charge.map(|charge| charge.reason.clone())
}

/// A value that states no charge.
fn is_nothing(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => Amount::parse(text) == Some(Amount::ZERO),
        Value::Number(number) => number.as_f64() == Some(0.0),
        _ => false,
    }
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn override_condition(
    change: &serde_json::Map<String, Value>,
    map: &CatalogPricing,
) -> Result<PriceCondition, String> {
    let keys = map.overrides.as_ref().ok_or("no conditions are declared")?;
    let mut condition = PriceCondition::default();
    let mut words = Vec::new();
    let stated = |key: &str| change.get(key).filter(|value| !value.is_null());
    if let Some(tokens) = stated(&keys.min_prompt_tokens) {
        let tokens = tokens
            .as_u64()
            .ok_or("a conditional price has a prompt length Pumas cannot read")?;
        condition.prompt_tokens_over = Some(tokens);
        words.push(format!("prompts over {tokens} tokens"));
    }
    match (stated(&keys.utc_start), stated(&keys.utc_end)) {
        (None, None) if stated(&keys.utc_days).is_none() => {}
        (Some(start), Some(end)) => {
            let clock = |value: &Value| {
                let clock = value.as_u64()?;
                let (hour, minute) = (clock / 100, clock % 100);
                (hour <= 24 && minute < 60).then(|| format!("{hour:02}:{minute:02}"))
            };
            let (Some(start), Some(end)) = (clock(start), clock(end)) else {
                return Err("a conditional price has a time Pumas cannot read".to_string());
            };
            let days = match stated(&keys.utc_days) {
                None => Vec::new(),
                Some(Value::Array(days)) => days.iter().map(shown).collect::<Vec<_>>(),
                Some(_) => {
                    return Err("a conditional price has days Pumas cannot read".to_string());
                }
            };
            words.push(format!("{start} to {end} UTC"));
            if !days.is_empty() {
                words.push(format!("days {}", days.join(", ")));
            }
            condition.utc_window = Some(UtcWindow { start, end, days });
        }
        _ => return Err("a conditional price has half a time window".to_string()),
    }
    if words.is_empty() {
        return Err("a conditional price does not say when it applies".to_string());
    }
    for name in change.keys() {
        let known = [
            &keys.min_prompt_tokens,
            &keys.utc_start,
            &keys.utc_end,
            &keys.utc_days,
        ]
        .contains(&name)
            || map.units.iter().any(|field| field.field == *name)
            || map.unclear.contains_key(name);
        if !known {
            return Err(format!(
                "a conditional price has {name:?}, which Pumas does not know"
            ));
        }
    }
    condition.description = words.join(", ");
    Ok(condition)
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
