//! Questions the ledger answers.

use super::budget::{Scope, Sum};
use super::charge::{CostSource, BUDGET_CURRENCY};
use super::fold::KEPT_FOR_BUDGETS;
use super::money::amount_text;
use super::{AskedFor, Outcome, UsageError, UsageUnit};
use crate::remote_providers::pricing::PriceOrigin;
use rusqlite::types::Value as Sql;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// What a report can be grouped by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    Principal,
    /// The label of whoever holds an endpoint key.
    User,
    App,
    Group,
    Provider,
    Model,
    Operation,
    /// The day the request arrived, in this machine's time zone.
    Day,
}

impl GroupBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Principal => "principal",
            Self::User => "user",
            Self::App => "app",
            Self::Group => "group",
            Self::Provider => "provider",
            Self::Model => "model",
            Self::Operation => "operation",
            Self::Day => "day",
        }
    }

    /// The expression that gives it. The names are ours, never a caller's.
    fn sql(self) -> &'static str {
        match self {
            Self::Principal => "r.principal",
            Self::User => "r.user_label",
            Self::App => "r.app_label",
            Self::Group => "r.group_label",
            Self::Provider => "r.provider",
            Self::Model => "r.model",
            Self::Operation => "r.operation",
            Self::Day => "date(r.started_ms / 1000, 'unixepoch', 'localtime')",
        }
    }
}

/// Only records with these values. An absent field allows any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct UsageFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_location: Option<crate::access::ExecutionLocation>,
}

impl UsageFilter {
    /// Whether it allows every record.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// `get_usage_report`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct UsageReportQuery {
    /// Requests that arrived at or after this time (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Requests that arrived before this time (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// One row for each combination. None gives only the totals.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<GroupBy>,
    #[serde(skip_serializing_if = "UsageFilter::is_empty")]
    pub filter: UsageFilter,
}

/// What requests cost, in one currency and from one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CostTotal {
    /// The currency (`USD`).
    pub unit: String,
    /// Never `unknown`: those are counted in `unknown_cost`.
    pub source: CostSource,
    /// For a computed cost, where the prices came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prices: Option<PriceOrigin>,
    /// A decimal amount.
    pub amount: String,
    pub requests: u64,
}

/// What was reserved for some requests, by currency.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ReservedTotal {
    pub requests: u64,
    /// Decimal amounts. A request whose cost had no bound is in none.
    pub amounts: BTreeMap<String, String>,
}

/// Requests that cost more than was reserved for them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OverrunTotal {
    pub requests: u64,
    /// What was reserved, by currency.
    pub reserved: BTreeMap<String, String>,
    /// What they cost.
    pub charged: BTreeMap<String, String>,
}

/// Requests and usage of some records.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UsageTotals {
    pub requests: u64,
    /// How many ended in each way. Ways that did not occur are absent.
    pub outcomes: BTreeMap<Outcome, u64>,
    /// How many were refused with each code.
    pub refusals: BTreeMap<String, u64>,
    /// How many of them had asked a shared cloud model for what.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub asked_for: BTreeMap<AskedFor, u64>,
    /// Usage by unit, as the responses reported it. A unit no response
    /// reported is absent, not zero.
    pub usage: BTreeMap<UsageUnit, f64>,
    /// Requests that ran and reported no usage in any unit. Not those taken
    /// over from an earlier version's counters, whose usage was kept only as
    /// one sum.
    pub without_usage: u64,
    /// What cloud requests cost, by currency and source.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cost: Vec<CostTotal>,
    /// What `cost` adds up to in each currency, as decimal amounts.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub known_cost: BTreeMap<String, String>,
    /// Cloud requests that ran and whose cost is not known. They are in no
    /// amount.
    #[serde(skip_serializing_if = "is_zero")]
    pub unknown_cost: u64,
    /// Cloud requests that ended without saying what they used. The provider
    /// may bill them, so all that was reserved stays charged to budgets. It
    /// is not in `cost`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsettled: Option<ReservedTotal>,
    /// Cloud requests that are running now. They are not in `requests`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<ReservedTotal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overruns: Option<OverrunTotal>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UsageReportRow {
    /// The value of each grouping, by its name; null where a record has none.
    pub key: BTreeMap<String, Option<String>>,
    pub totals: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UsageReport {
    /// Everything the filter and period select.
    pub totals: UsageTotals,
    /// In the order of the groupings' values.
    pub rows: Vec<UsageReportRow>,
    /// When the oldest record arrived (RFC 3339), whatever the period.
    pub oldest: Option<String>,
}

/// The owner's settings for the ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UsageSettings {
    /// Records older than this many days are deleted. Absent: they are kept
    /// until the owner deletes them.
    pub retention_days: Option<u32>,
}

/// One count of a connector's calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorCount {
    pub operation: String,
    pub outcome: Outcome,
    /// Why, when refused.
    pub code: Option<String>,
    pub count: u64,
}

/// The calls that came through a connector's enrolment or session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnectorTotals {
    pub calls: Vec<ConnectorCount>,
    pub usage: super::UsageAmounts,
}

impl ConnectorTotals {
    /// Count one more call that ended.
    pub(super) fn add(
        &mut self,
        operation: &Option<String>,
        outcome: Outcome,
        code: &Option<String>,
        usage: &super::UsageAmounts,
    ) {
        let operation = operation.as_deref().unwrap_or_default();
        let same = |call: &&mut ConnectorCount| {
            call.operation == operation && call.outcome == outcome && call.code == *code
        };
        match self.calls.iter_mut().find(same) {
            Some(call) => call.count += 1,
            None => self.calls.push(ConnectorCount {
                operation: operation.to_owned(),
                outcome,
                code: code.clone(),
                count: 1,
            }),
        }
        for (unit, amount) in usage {
            *self.usage.entry(*unit).or_default() += amount;
        }
    }
}

/// Milliseconds since 1970 of an RFC 3339 time.
pub(super) fn millis(what: &str, time: &str) -> Result<i64, UsageError> {
    chrono::DateTime::parse_from_rfc3339(time)
        .map(|time| time.timestamp_millis())
        .map_err(|error| {
            UsageError::invalid(format!(
                "{what} {time:?} is not an RFC 3339 time, such as 2026-12-25T00:00:00Z ({error})"
            ))
        })
}

/// Which records a query is over, running and ended.
fn conditions(query: &UsageReportQuery) -> Result<(String, Vec<Sql>), UsageError> {
    let mut sql = format!("r.route <> '{KEPT_FOR_BUDGETS}'");
    let mut values = Vec::new();
    let mut add = |condition: &str, value: Sql| {
        values.push(value);
        sql.push_str(&format!(" AND {condition} ?{}", values.len()));
    };
    if let Some(from) = &query.from {
        add("r.started_ms >=", millis("from", from)?.into());
    }
    if let Some(to) = &query.to {
        add("r.started_ms <", millis("to", to)?.into());
    }
    let UsageFilter {
        principal,
        user,
        app,
        group,
        provider,
        model,
        operation,
        outcome,
        execution_location,
    } = &query.filter;
    for (by, value) in [
        (GroupBy::Principal, principal),
        (GroupBy::User, user),
        (GroupBy::App, app),
        (GroupBy::Group, group),
        (GroupBy::Provider, provider),
        (GroupBy::Model, model),
        (GroupBy::Operation, operation),
    ] {
        if let Some(value) = value {
            add(&format!("{} =", by.sql()), value.clone().into());
        }
    }
    if let Some(outcome) = outcome {
        add("r.outcome =", outcome.as_str().to_owned().into());
    }
    if let Some(location) = execution_location {
        add(
            "r.execution_location =",
            super::ledger::location_name(*location).to_owned().into(),
        );
    }
    Ok((sql, values))
}

type Key = Vec<Option<String>>;

pub(super) fn report(
    connection: &Connection,
    query: &UsageReportQuery,
) -> Result<UsageReport, UsageError> {
    let mut group_by = query.group_by.clone();
    let mut seen = std::collections::BTreeSet::new();
    group_by.retain(|by| seen.insert(*by));
    let (selected, values) = conditions(query)?;
    // Requests still running are not counted yet.
    let conditions = format!("{selected} AND r.ended_ms IS NOT NULL");
    let columns: String = group_by
        .iter()
        .map(|by| format!("{}, ", by.sql()))
        .collect();
    let width = group_by.len();
    // The groupings are the first columns, by position.
    let grouped = |rest: usize| {
        (1..=width + rest)
            .map(|position| position.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let key = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Key> {
        (0..width).map(|index| row.get(index)).collect()
    };
    let mut rows = BTreeMap::<Key, UsageTotals>::new();

    let mut counts = connection.prepare(&format!(
        "SELECT {columns}r.outcome, r.code, json_extract(r.details, '$.asked_for'), SUM(r.calls),
                SUM(CASE WHEN r.outcome <> 'refused'
                    AND json_extract(r.details, '$.carried_over') IS NULL AND NOT EXISTS
                    (SELECT 1 FROM usage u WHERE u.request = r.id)
                    THEN r.calls ELSE 0 END)
         FROM requests r WHERE {conditions} GROUP BY {}",
        grouped(3)
    ))?;
    let mut found = counts.query(rusqlite::params_from_iter(&values))?;
    while let Some(row) = found.next()? {
        let totals = rows.entry(key(row)?).or_default();
        let outcome = Outcome::parse(&row.get::<_, String>(width)?);
        let code: Option<String> = row.get(width + 1)?;
        let asked_for: Option<AskedFor> = named(row.get(width + 2)?);
        let count: u64 = row.get(width + 3)?;
        totals.requests += count;
        totals.without_usage += row.get::<_, u64>(width + 4)?;
        if count > 0 {
            *totals.outcomes.entry(outcome).or_default() += count;
            if let (Outcome::Refused, Some(code)) = (outcome, code) {
                *totals.refusals.entry(code).or_default() += count;
            }
            if let Some(asked_for) = asked_for {
                *totals.asked_for.entry(asked_for).or_default() += count;
            }
        }
    }
    let mut usage = connection.prepare(&format!(
        "SELECT {columns}u.unit, SUM(u.amount)
         FROM requests r JOIN usage u ON u.request = r.id
         WHERE {conditions} GROUP BY {}",
        grouped(1)
    ))?;
    let mut found = usage.query(rusqlite::params_from_iter(&values))?;
    while let Some(row) = found.next()? {
        let unit: String = row.get(width)?;
        // A later version may know more units.
        if let Some(unit) = UsageUnit::ALL.into_iter().find(|u| u.as_str() == unit) {
            rows.entry(key(row)?)
                .or_default()
                .usage
                .insert(unit, row.get(width + 1)?);
        }
    }

    let mut costs = BTreeMap::<Key, Costs>::new();
    let mut ended = connection.prepare(&format!(
        "SELECT {columns}r.ended_ms IS NULL,
                json_extract(r.details, '$.settlement'), json_extract(r.details, '$.cost.source'),
                json_extract(r.details, '$.cost.prices.origin'),
                json_extract(r.details, '$.reserved.currency'),
                COALESCE(json_extract(r.details, '$.cost.unit'),
                         json_extract(r.details, '$.charged.currency')),
                json_extract(r.details, '$.overrun') IS NOT NULL,
                json_extract(r.details, '$.cost.amount') IS NOT NULL,
                SUM(r.calls),
                {}, {}
         FROM requests r WHERE {selected} AND r.details <> '{{}}'
              AND json_extract(r.details, '$.charged') IS NOT NULL
         GROUP BY {}",
        wide_sum("json_extract(r.details, '$.cost.amount')"),
        wide_sum("json_extract(r.details, '$.reserved.cost')"),
        grouped(8)
    ))?;
    let mut found = ended.query(rusqlite::params_from_iter(&values))?;
    while let Some(row) = found.next()? {
        let group = key(row)?;
        let part = CostPart {
            running: row.get(width)?,
            settlement: row.get(width + 1)?,
            source: named(row.get(width + 2)?),
            prices: named(row.get(width + 3)?),
            reserved_unit: row.get(width + 4)?,
            unit: row.get(width + 5)?,
            overrun: row.get(width + 6)?,
            has_cost: row.get(width + 7)?,
            requests: row.get(width + 8)?,
            cost: wide(row, width + 9)?,
            reserved: wide(row, width + 11)?,
        };
        costs.entry(group).or_default().add(&part);
    }
    let mut all_costs = Costs::default();
    for (key, group) in costs {
        all_costs.merge(&group);
        // A group whose only requests are running has a row too.
        group.write(rows.entry(key).or_default());
    }

    let mut totals = UsageTotals::default();
    all_costs.write(&mut totals);
    for row in rows.values() {
        totals.requests += row.requests;
        totals.without_usage += row.without_usage;
        for (outcome, count) in &row.outcomes {
            *totals.outcomes.entry(*outcome).or_default() += count;
        }
        for (code, count) in &row.refusals {
            *totals.refusals.entry(code.clone()).or_default() += count;
        }
        for (asked_for, count) in &row.asked_for {
            *totals.asked_for.entry(*asked_for).or_default() += count;
        }
        for (unit, amount) in &row.usage {
            *totals.usage.entry(*unit).or_default() += amount;
        }
    }
    let oldest: Option<i64> = connection.query_row(
        "SELECT MIN(started_ms) FROM requests WHERE route <> ?1",
        [KEPT_FOR_BUDGETS],
        |row| row.get(0),
    )?;
    Ok(UsageReport {
        totals,
        rows: if width == 0 {
            Vec::new()
        } else {
            rows.into_iter()
                .map(|(key, totals)| UsageReportRow {
                    key: group_by
                        .iter()
                        .map(|by| by.as_str().to_owned())
                        .zip(key)
                        .collect(),
                    totals,
                })
                .collect()
        },
        oldest: oldest
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| time.to_rfc3339()),
    })
}

/// The calls of the records where `column` (a connector's enrolment or
/// session) is `scope`.
pub(super) fn connector_totals(
    connection: &Connection,
    column: &'static str,
    scope: &str,
) -> Result<ConnectorTotals, UsageError> {
    let mut calls = connection.prepare(&format!(
        "SELECT operation, outcome, code, SUM(calls) FROM requests
         WHERE {column} = ?1 AND ended_ms IS NOT NULL
         GROUP BY 1, 2, 3 HAVING SUM(calls) > 0 ORDER BY 1, 2, 3"
    ))?;
    let calls = calls
        .query_map([scope], |row| {
            Ok(ConnectorCount {
                operation: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                outcome: Outcome::parse(&row.get::<_, String>(1)?),
                code: row.get(2)?,
                count: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut usage = connection.prepare(&format!(
        "SELECT u.unit, SUM(u.amount) FROM requests r JOIN usage u ON u.request = r.id
         WHERE r.{column} = ?1 GROUP BY 1"
    ))?;
    let usage = usage
        .query_map([scope], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|(name, amount)| {
            let unit = UsageUnit::ALL.into_iter().find(|u| u.as_str() == name)?;
            Some((unit, amount))
        })
        .collect();
    Ok(ConnectorTotals { calls, usage })
}

/// Amounts add up to more than SQLite's integers hold, so billions and the
/// rest are summed apart.
fn wide_sum(amount: &str) -> String {
    format!("SUM({amount} / 1000000000), SUM({amount} % 1000000000)")
}

fn wide(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<u128> {
    let part =
        |at| -> rusqlite::Result<u128> { Ok(row.get::<_, Option<u64>>(at)?.unwrap_or(0).into()) };
    Ok(part(at)? * 1_000_000_000 + part(at + 1)?)
}

/// A value by its name in a record. One that a later version wrote is none.
fn named<T: serde::de::DeserializeOwned>(name: Option<String>) -> Option<T> {
    serde_json::from_value(name?.into()).ok()
}

/// Records of one group that are alike in what their cost rests on.
struct CostPart {
    running: bool,
    settlement: Option<String>,
    source: Option<CostSource>,
    prices: Option<PriceOrigin>,
    reserved_unit: Option<String>,
    unit: Option<String>,
    overrun: bool,
    has_cost: bool,
    requests: u64,
    cost: u128,
    reserved: u128,
}

type Amounts = BTreeMap<String, u128>;

fn texts(amounts: Amounts) -> BTreeMap<String, String> {
    amounts
        .into_iter()
        .map(|(unit, amount)| (unit, amount_text(amount)))
        .collect()
}

fn merge(into: &mut Amounts, from: &Amounts) {
    for (unit, amount) in from {
        *into.entry(unit.clone()).or_default() += amount;
    }
}

type CostKey = (String, CostSource, Option<&'static str>);
type CostSum = (Option<PriceOrigin>, u128, u64);

#[derive(Default)]
struct Costs {
    /// By unit, source and prices: the amount and the requests.
    known: BTreeMap<CostKey, CostSum>,
    unknown: u64,
    unsettled: (u64, Amounts),
    held: (u64, Amounts),
    overruns: (u64, Amounts, Amounts),
}

fn origin_name(origin: PriceOrigin) -> &'static str {
    match origin {
        PriceOrigin::Catalog => "catalog",
        PriceOrigin::PriceList => "price_list",
        PriceOrigin::Free => "free",
        PriceOrigin::Owner => "owner",
    }
}

impl Costs {
    fn add(&mut self, part: &CostPart) {
        let unit = |unit: &Option<String>| unit.clone().unwrap_or_else(|| BUDGET_CURRENCY.into());
        let reserved = |(requests, amounts): &mut (u64, Amounts)| {
            *requests += part.requests;
            if let Some(unit) = &part.reserved_unit {
                *amounts.entry(unit.clone()).or_default() += part.reserved;
            }
        };
        if part.running {
            return reserved(&mut self.held);
        }
        match part.settlement.as_deref() {
            Some("released") => {}
            Some("settled") => match part.source {
                Some(source) if source != CostSource::Unknown && part.has_cost => {
                    let key = (unit(&part.unit), source, part.prices.map(origin_name));
                    let known = self.known.entry(key).or_insert((part.prices, 0, 0));
                    known.1 += part.cost;
                    known.2 += part.requests;
                    if part.overrun {
                        self.overruns.0 += part.requests;
                        *self
                            .overruns
                            .1
                            .entry(unit(&part.reserved_unit))
                            .or_default() += part.reserved;
                        *self.overruns.2.entry(unit(&part.unit)).or_default() += part.cost;
                    }
                }
                _ => self.unknown += part.requests,
            },
            _ => {
                reserved(&mut self.unsettled);
                if part.reserved_unit.is_none() {
                    self.unknown += part.requests;
                }
            }
        }
    }

    fn merge(&mut self, other: &Self) {
        for (key, (prices, amount, requests)) in &other.known {
            let known = self.known.entry(key.clone()).or_insert((*prices, 0, 0));
            known.1 += amount;
            known.2 += requests;
        }
        self.unknown += other.unknown;
        self.unsettled.0 += other.unsettled.0;
        merge(&mut self.unsettled.1, &other.unsettled.1);
        self.held.0 += other.held.0;
        merge(&mut self.held.1, &other.held.1);
        self.overruns.0 += other.overruns.0;
        merge(&mut self.overruns.1, &other.overruns.1);
        merge(&mut self.overruns.2, &other.overruns.2);
    }

    fn write(self, totals: &mut UsageTotals) {
        let reserved = |(requests, amounts): (u64, Amounts)| {
            (requests > 0).then(|| ReservedTotal {
                requests,
                amounts: texts(amounts),
            })
        };
        let mut known = Amounts::new();
        for ((unit, ..), (_, amount, _)) in &self.known {
            *known.entry(unit.clone()).or_default() += amount;
        }
        totals.known_cost = texts(known);
        totals.cost = self
            .known
            .into_iter()
            .map(
                |((unit, source, _), (prices, amount, requests))| CostTotal {
                    unit,
                    source,
                    prices,
                    amount: amount_text(amount),
                    requests,
                },
            )
            .collect();
        totals.unknown_cost = self.unknown;
        totals.unsettled = reserved(self.unsettled);
        totals.held = reserved(self.held);
        totals.overruns = (self.overruns.0 > 0).then(|| OverrunTotal {
            requests: self.overruns.0,
            reserved: texts(self.overruns.1),
            charged: texts(self.overruns.2),
        });
    }
}

/// What the ended records of `scope` since `from` are charged.
pub(super) fn charged(connection: &Connection, scope: &Scope, from: i64) -> rusqlite::Result<Sum> {
    let mut sql = String::from(
        "ended_ms IS NOT NULL AND started_ms >= ?1 AND details <> '{}'
         AND json_extract(details, '$.charged') IS NOT NULL",
    );
    let mut values: Vec<Sql> = vec![from.into()];
    for (column, value) in [
        ("provider", &scope.provider),
        ("principal", &scope.principal),
        ("user_label", &scope.user),
        ("app_label", &scope.app),
        ("group_label", &scope.group),
    ] {
        if let Some(value) = value {
            values.push(value.clone().into());
            sql.push_str(&format!(" AND {column} = ?{}", values.len()));
        }
    }
    // As `budget::unknown` says of one record.
    let requests = "json_extract(details, '$.charged.requests')";
    let is_known = format!(
        "json_extract(details, '$.charged.cost') = 0
         OR json_extract(details, '$.charged.cost') IS NOT NULL
            AND json_extract(details, '$.charged.currency') IS '{BUDGET_CURRENCY}'"
    );
    let mut parts = connection.prepare(&format!(
        "SELECT json_extract(details, '$.charged.currency'),
                SUM({requests}), SUM(IIF({is_known}, 0, {requests})),
                {}, {}, {}
         FROM requests WHERE {sql} GROUP BY 1",
        wide_sum("json_extract(details, '$.charged.cost')"),
        wide_sum("json_extract(details, '$.charged.tokens')"),
        wide_sum("json_extract(details, '$.charged.images')"),
    ))?;
    let mut found = parts.query(rusqlite::params_from_iter(&values))?;
    let mut sum = Sum::default();
    while let Some(row) = found.next()? {
        let currency: Option<String> = row.get(0)?;
        sum.requests += u128::from(row.get::<_, Option<u64>>(1)?.unwrap_or(0));
        sum.unknown_cost += row.get::<_, Option<u64>>(2)?.unwrap_or(0);
        if currency.as_deref() == Some(BUDGET_CURRENCY) {
            sum.usd += wide(row, 3)?;
        }
        sum.tokens += wide(row, 5)?;
        sum.images += wide(row, 7)?;
    }
    Ok(sum)
}
