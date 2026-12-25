//! Questions the ledger answers.

use super::{Outcome, UsageError, UsageUnit};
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

/// Requests and usage of some records.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UsageTotals {
    pub requests: u64,
    /// How many ended in each way. Ways that did not occur are absent.
    pub outcomes: BTreeMap<Outcome, u64>,
    /// How many were refused with each code.
    pub refusals: BTreeMap<String, u64>,
    /// Usage by unit, as the responses reported it. A unit no response
    /// reported is absent, not zero.
    pub usage: BTreeMap<UsageUnit, f64>,
    /// Requests that ran and reported no usage in any unit. Not those taken
    /// over from an earlier version's counters, whose usage was kept only as
    /// one sum.
    pub without_usage: u64,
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

fn conditions(query: &UsageReportQuery) -> Result<(String, Vec<Sql>), UsageError> {
    // Requests still running are not counted yet.
    let mut sql = String::from("r.ended_ms IS NOT NULL");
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
    let (conditions, values) = conditions(query)?;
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
        "SELECT {columns}r.outcome, r.code, SUM(r.calls),
                SUM(CASE WHEN r.outcome <> 'refused'
                    AND json_extract(r.details, '$.carried_over') IS NULL AND NOT EXISTS
                    (SELECT 1 FROM usage u WHERE u.request = r.id)
                    THEN r.calls ELSE 0 END)
         FROM requests r WHERE {conditions} GROUP BY {}",
        grouped(2)
    ))?;
    let mut found = counts.query(rusqlite::params_from_iter(&values))?;
    while let Some(row) = found.next()? {
        let totals = rows.entry(key(row)?).or_default();
        let outcome = Outcome::parse(&row.get::<_, String>(width)?);
        let code: Option<String> = row.get(width + 1)?;
        let count: u64 = row.get(width + 2)?;
        totals.requests += count;
        totals.without_usage += row.get::<_, u64>(width + 3)?;
        if count > 0 {
            *totals.outcomes.entry(outcome).or_default() += count;
            if let (Outcome::Refused, Some(code)) = (outcome, code) {
                *totals.refusals.entry(code).or_default() += count;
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

    let mut totals = UsageTotals::default();
    for row in rows.values() {
        totals.requests += row.requests;
        totals.without_usage += row.without_usage;
        for (outcome, count) in &row.outcomes {
            *totals.outcomes.entry(*outcome).or_default() += count;
        }
        for (code, count) in &row.refusals {
            *totals.refusals.entry(code.clone()).or_default() += count;
        }
        for (unit, amount) in &row.usage {
            *totals.usage.entry(*unit).or_default() += amount;
        }
    }
    let oldest: Option<i64> =
        connection.query_row("SELECT MIN(started_ms) FROM requests", [], |row| row.get(0))?;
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
