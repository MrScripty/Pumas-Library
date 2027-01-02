//! Budgets and spend caps (ADR 0018 section 7): what a remote request must
//! fit before it is sent.
//!
//! A budget is the owner's. A spend cap is a caller's own, sent with a
//! request, and only tightens. Both are checked against the same totals: what
//! was charged in the period, and what running requests hold.

use super::charge::{Charge, BUDGET_CURRENCY};
use super::money::{amount_text, Nanos};
use super::UsageError;
use crate::access::Principal;
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};

/// When a budget starts again from zero. Days are the calendar's on this
/// machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BudgetPeriod {
    Day,
    /// From Monday.
    Week,
    Month,
    /// Today and the days before it, this many together. Every midnight the
    /// oldest day leaves.
    RollingDays {
        days: u32,
    },
    /// It never starts again: everything since the budget was made.
    None,
}

/// How much a budget allows in its period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(tag = "unit", rename_all = "snake_case", deny_unknown_fields)]
pub enum BudgetLimit {
    /// US dollars, as a decimal amount (`5` or `12.50`).
    Usd {
        amount: String,
    },
    /// Input and output tokens together.
    Tokens {
        amount: u64,
    },
    /// Images made.
    Images {
        amount: u64,
    },
    Requests {
        amount: u64,
    },
}

/// A limit the owner sets. What is absent from its scope is any: a budget
/// with no scope covers all cloud use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Pumas's own id of it.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// `owner`, `plugin:<plugin id>` or `endpoint_key:<key id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// The user label of endpoint keys, instead of one principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub period: BudgetPeriod,
    pub limit: BudgetLimit,
    /// RFC 3339.
    pub created_at: String,
}

/// A budget as the owner enters it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BudgetInput {
    /// The budget to change; absent makes a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub period: BudgetPeriod,
    pub limit: BudgetLimit,
}

/// A budget and what is left of it. Amounts are in the limit's unit; US
/// dollars are decimal text.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct BudgetStatus {
    pub budget: Budget,
    /// Charged in this period, unsettled requests included.
    pub spent: String,
    /// Held by requests that are running.
    pub reserved: String,
    /// What a new request may still use; zero when more than all is used.
    pub left: String,
    /// The part of the limit that is spent or reserved, from 0 to 1.
    pub used_fraction: f64,
    /// When this period began. RFC 3339.
    pub period_start: String,
    /// When it starts again from zero, or for a rolling budget, when its
    /// oldest day leaves. Absent: never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Requests in this period that a budget in money cannot count: neither
    /// their cost nor a bound of it is known in US dollars. One with a bound is
    /// in `spent` with that.
    pub unknown_cost: u64,
}

/// Which records a total is over. What is absent is any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct Scope {
    pub provider: Option<String>,
    pub principal: Option<String>,
    pub user: Option<String>,
    pub app: Option<String>,
    pub group: Option<String>,
}

impl Scope {
    /// Whether a record with these values, all of them stated, is in it.
    pub fn covers(&self, record: &Self) -> bool {
        let same =
            |wanted: &Option<String>, has: &Option<String>| wanted.is_none() || wanted == has;
        same(&self.provider, &record.provider)
            && same(&self.principal, &record.principal)
            && same(&self.user, &record.user)
            && same(&self.app, &record.app)
            && same(&self.group, &record.group)
    }
}

/// The first moment of `day` in this machine's time zone.
pub(super) fn start_of(day: NaiveDate) -> DateTime<Local> {
    let midnight = day.and_time(chrono::NaiveTime::MIN);
    // Where clocks skip midnight, the day begins an hour later.
    (0..24)
        .find_map(|hour| {
            Local
                .from_local_datetime(&(midnight + chrono::Duration::hours(hour)))
                .earliest()
        })
        .unwrap_or_else(|| midnight.and_utc().with_timezone(&Local))
}

impl BudgetPeriod {
    /// When the period that `now` is in began, and when the next begins.
    /// `since` is when a period without an end began.
    pub(super) fn around(
        self,
        now: DateTime<Local>,
        since: i64,
    ) -> (DateTime<Local>, Option<DateTime<Local>>) {
        let today = now.date_naive();
        let after = |day: NaiveDate, days: u64| day.checked_add_days(Days::new(days));
        let back = |days: u64| {
            today
                .checked_sub_days(Days::new(days))
                .unwrap_or(NaiveDate::MIN)
                .max(NaiveDate::default())
        };
        let (first, next) = match self {
            Self::Day => (today, after(today, 1)),
            Self::Week => {
                let monday = back(today.weekday().num_days_from_monday().into());
                (monday, after(monday, 7))
            }
            Self::Month => {
                let first = back(u64::from(today.day0()));
                (first, first.checked_add_months(chrono::Months::new(1)))
            }
            Self::RollingDays { days } => {
                (back(u64::from(days.saturating_sub(1))), after(today, 1))
            }
            Self::None => {
                let since = DateTime::from_timestamp_millis(since).unwrap_or_default();
                return (since.with_timezone(&Local), None);
            }
        };
        (start_of(first), next.map(start_of))
    }

    fn words(self) -> String {
        match self {
            Self::Day => "per day".to_owned(),
            Self::Week => "per week".to_owned(),
            Self::Month => "per month".to_owned(),
            Self::RollingDays { days: 1 } => "per day".to_owned(),
            Self::RollingDays { days } => format!("in any {days} days"),
            Self::None => "in total".to_owned(),
        }
    }

    /// When there is room again, as the end of a sentence.
    fn reset_words(self, next: Option<DateTime<Local>>) -> String {
        match (self, next) {
            (_, None) => "It does not reset".to_owned(),
            (Self::RollingDays { days }, Some(next)) if days > 1 => format!(
                "Its oldest day leaves it at {}",
                next.format("%Y-%m-%d %H:%M")
            ),
            (_, Some(next)) => format!("It resets at {}", next.format("%Y-%m-%d %H:%M")),
        }
    }
}

/// One of the units a limit can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Measure {
    Usd,
    Tokens,
    Images,
    Requests,
}

impl Measure {
    fn text(self, amount: u128) -> String {
        match self {
            Self::Usd => amount_text(amount),
            _ => amount.to_string(),
        }
    }

    fn words(self, amount: u128) -> String {
        match self {
            Self::Usd => format!("${}", amount_text(amount)),
            Self::Tokens => format!("{amount} tokens"),
            Self::Images => format!("{amount} images"),
            Self::Requests => format!("{amount} requests"),
        }
    }
}

impl BudgetLimit {
    /// The unit, and the limit in its smallest part.
    fn measure(&self) -> Result<(Measure, u128), UsageError> {
        Ok(match self {
            Self::Usd { amount } => {
                let nanos = Nanos::parse(amount.trim()).ok_or_else(|| {
                    UsageError::invalid(format!("{amount:?} is not an amount such as 5 or 12.50"))
                })?;
                (Measure::Usd, nanos.get().into())
            }
            Self::Tokens { amount } => (Measure::Tokens, (*amount).into()),
            Self::Images { amount } => (Measure::Images, (*amount).into()),
            Self::Requests { amount } => (Measure::Requests, (*amount).into()),
        })
    }
}

impl Budget {
    pub(super) fn scope(&self) -> Scope {
        Scope {
            provider: self.provider.clone(),
            principal: self.principal.clone(),
            user: self.user.clone(),
            ..Scope::default()
        }
    }

    pub(super) fn created_ms(&self) -> i64 {
        super::report::millis("created_at", &self.created_at).unwrap_or(0)
    }

    /// Whether the clock was set back since the budget was made. Its start is
    /// then moved to `now`, or what is charged before the clock has passed the
    /// old one would never count.
    pub(super) fn start_by(&mut self, now: DateTime<Local>) -> bool {
        let is_ahead = self.created_ms() > now.timestamp_millis();
        if is_ahead {
            self.created_at = now.to_rfc3339();
        }
        is_ahead
    }

    pub(super) fn period_at(
        &self,
        now: DateTime<Local>,
    ) -> (DateTime<Local>, Option<DateTime<Local>>) {
        self.period.around(now, self.created_ms())
    }

    /// The budget in words, such as `$5.00 per month for openai`.
    fn name(&self) -> String {
        let limit = self
            .limit
            .measure()
            .map_or_else(|_| "?".to_owned(), |(measure, limit)| measure.words(limit));
        let who = match (&self.principal, &self.user) {
            (Some(principal), _) => format!(" by {principal}"),
            (None, Some(user)) => format!(" by user {user:?}"),
            (None, None) => String::new(),
        };
        let what = self.provider.as_deref().unwrap_or("all cloud models");
        format!("{limit} {} for {what}{who}", self.period.words())
    }

    /// The most `bound` can use and this budget in words, when the first alone
    /// is more than the whole budget.
    pub(super) fn is_over(&self, bound: &UpperBound) -> Option<(String, String)> {
        let (measure, limit) = self.limit.measure().ok()?;
        let need = bound.of(measure).ok()?;
        (need > limit).then(|| (measure.words(need), self.name()))
    }

    pub(super) fn is_overdrawn(&self, totals: &Totals) -> bool {
        self.limit.measure().map_or(true, |(measure, limit)| {
            totals.settled.of(measure) + totals.held.of(measure) > limit
        })
    }

    pub(super) fn status(&self, totals: &Totals, now: DateTime<Local>) -> BudgetStatus {
        let (start, next) = self.period_at(now);
        let (measure, limit) = self.limit.measure().unwrap_or((Measure::Usd, 0));
        let (spent, reserved) = (totals.settled.of(measure), totals.held.of(measure));
        let used = spent + reserved;
        BudgetStatus {
            budget: self.clone(),
            spent: measure.text(spent),
            reserved: measure.text(reserved),
            left: measure.text(limit.saturating_sub(used)),
            used_fraction: if used >= limit {
                1.0
            } else {
                used as f64 / limit as f64
            },
            period_start: start.to_rfc3339(),
            resets_at: next.map(|next| next.to_rfc3339()),
            unknown_cost: totals.settled.unknown_cost,
        }
    }
}

impl BudgetInput {
    /// The budget it describes, or why it is none. `known` is the one it
    /// changes.
    pub(super) fn budget(
        self,
        known: Option<&Budget>,
        now: DateTime<Local>,
    ) -> Result<Budget, UsageError> {
        let text = |name: &str, value: Option<String>| match value {
            // Kept as a request states it.
            Some(value) => super::Label::parse(&value)
                .map(|label| Some(label.as_str().to_owned()))
                .ok_or_else(|| {
                    UsageError::invalid(format!("the {name} of a budget is one line of text"))
                }),
            None => Ok(None),
        };
        if self.principal.is_some() && self.user.is_some() {
            return Err(UsageError::invalid(
                "a budget is for one principal or for one user label, not both",
            ));
        }
        if let Some(principal) = &self.principal {
            principal
                .parse::<Principal>()
                .map_err(|error| UsageError::invalid(error.to_string()))?;
        }
        if self.period == (BudgetPeriod::RollingDays { days: 0 }) {
            return Err(UsageError::invalid(
                "a rolling budget covers at least one day",
            ));
        }
        self.limit.measure()?;
        Ok(Budget {
            id: known.map_or_else(
                || uuid::Uuid::new_v4().simple().to_string(),
                |known| known.id.clone(),
            ),
            provider: text("provider", self.provider)?,
            principal: self.principal,
            user: text("user", self.user)?,
            period: self.period,
            limit: self.limit,
            // A budget without a reset counts from when it was made, also
            // after its limit is changed.
            created_at: known
                .filter(|known| known.period == self.period)
                .map_or_else(
                    || now.to_utc().to_rfc3339(),
                    |known| known.created_at.clone(),
                ),
        })
    }
}

/// Charges added up. Sums are wide enough for any number of records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Sum {
    /// Billionths of a US dollar.
    pub usd: u128,
    pub tokens: u128,
    pub images: u128,
    pub requests: u128,
    pub unknown_cost: u64,
}

impl Sum {
    fn of(&self, measure: Measure) -> u128 {
        match measure {
            Measure::Usd => self.usd,
            Measure::Tokens => self.tokens,
            Measure::Images => self.images,
            Measure::Requests => self.requests,
        }
    }

    pub fn add(&mut self, charge: &Charge) {
        self.usd += in_dollars(charge);
        self.tokens += u128::from(charge.tokens.unwrap_or(0));
        self.images += u128::from(charge.images.unwrap_or(0));
        self.requests += u128::from(charge.requests);
        self.unknown_cost += unknown(charge);
    }

    pub fn subtract(&mut self, charge: &Charge) {
        self.usd = self.usd.saturating_sub(in_dollars(charge));
        self.tokens = self
            .tokens
            .saturating_sub(u128::from(charge.tokens.unwrap_or(0)));
        self.images = self
            .images
            .saturating_sub(u128::from(charge.images.unwrap_or(0)));
        self.requests = self.requests.saturating_sub(u128::from(charge.requests));
        self.unknown_cost = self.unknown_cost.saturating_sub(unknown(charge));
    }
}

fn in_dollars(charge: &Charge) -> u128 {
    charge
        .cost
        .filter(|_| charge.currency.as_deref() == Some(BUDGET_CURRENCY))
        .map_or(0, |cost| cost.get().into())
}

fn unknown(charge: &Charge) -> u64 {
    let is_known = charge.cost == Some(Nanos::ZERO)
        || charge.cost.is_some() && charge.currency.as_deref() == Some(BUDGET_CURRENCY);
    if is_known {
        0
    } else {
        charge.requests
    }
}

/// What the records of a scope and period add up to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub settled: Sum,
    pub held: Sum,
}

/// The most a request can use of each unit, or why there is no such bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpperBound {
    pub cost: Result<Nanos, String>,
    pub currency: String,
    pub tokens: Result<u64, String>,
    pub images: Result<u64, String>,
}

impl UpperBound {
    pub(super) fn charge(&self) -> Charge {
        Charge {
            cost: self.cost.clone().ok(),
            currency: self.cost.is_ok().then(|| self.currency.clone()),
            tokens: self.tokens.clone().ok(),
            images: self.images.clone().ok(),
            requests: 1,
        }
    }

    fn of(&self, measure: Measure) -> Result<u128, String> {
        match measure {
            Measure::Usd => match &self.cost {
                // Nothing is nothing in any currency.
                Ok(cost) if *cost == Nanos::ZERO || self.currency == BUDGET_CURRENCY => {
                    Ok(cost.get().into())
                }
                Ok(_) => Err(format!(
                    "the provider's prices are in {}, not in US dollars",
                    self.currency
                )),
                Err(reason) => Err(reason.clone()),
            },
            Measure::Tokens => self.tokens.clone().map(Into::into),
            Measure::Images => self.images.clone().map(Into::into),
            Measure::Requests => Ok(1),
        }
    }
}

/// Why a remote request is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendRefusal {
    pub kind: SpendRefusalKind,
    /// For the caller.
    pub reason: String,
    /// There is too little left for the longest answer: a lower output limit
    /// may fit.
    pub too_long: bool,
    /// It would fit if running requests held nothing. Most of what they hold is
    /// given back when they end.
    pub only_held: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendRefusalKind {
    /// The caller needs a budget and has none.
    NoBudget,
    /// A budget or the caller's own cap has no room for it, or cannot tell
    /// whether it has.
    BudgetExceeded,
    /// A spend cap of the caller is not valid.
    InvalidCap,
    /// Pumas cannot record the request, so it cannot hold it to a limit.
    Unavailable,
}

impl SpendRefusal {
    pub(super) fn new(kind: SpendRefusalKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
            too_long: false,
            only_held: false,
        }
    }

    /// For one with this much in the way that running requests hold.
    fn held(self, only_held: bool) -> Self {
        Self { only_held, ..self }
    }

    fn too_long(self, measure: Measure) -> Self {
        Self {
            too_long: matches!(measure, Measure::Usd | Measure::Tokens),
            ..self
        }
    }
}

/// Whether `bound` fits `budget` beside `totals`. `told_all`: whether the
/// caller may know what others spent under it.
pub(super) fn fits_budget(
    budget: &Budget,
    totals: &Totals,
    bound: &UpperBound,
    now: DateTime<Local>,
    told_all: bool,
) -> Result<(), SpendRefusal> {
    let refused = |reason| SpendRefusal::new(SpendRefusalKind::BudgetExceeded, reason);
    let name = if told_all {
        format!("the budget of {}", budget.name())
    } else {
        "a budget the owner set".to_owned()
    };
    let (measure, limit) = budget
        .limit
        .measure()
        .map_err(|error| refused(format!("{name} cannot be read: {error}")))?;
    let need = bound.of(measure).map_err(|reason| {
        refused(format!(
            "{name} covers this request, and what it can use has no bound: {reason}"
        ))
    })?;
    let (spent, held) = (totals.settled.of(measure), totals.held.of(measure));
    if need == 0 || spent + held + need <= limit {
        return Ok(());
    }
    let (_, next) = budget.period_at(now);
    let detail = if told_all {
        format!(
            " ({} spent and {} reserved by running requests, of {})",
            measure.words(spent),
            measure.words(held),
            measure.words(limit)
        )
    } else {
        String::new()
    };
    Err(refused(format!(
        "this request can use up to {}, and {name} has {} left{detail}. {}",
        measure.words(need),
        measure.words(limit.saturating_sub(spent + held)),
        budget.period.reset_words(next)
    ))
    .too_long(measure)
    .held(spent + need <= limit))
}

/// The header that caps one request, in US dollars.
pub const MAX_COST_HEADER: &str = "x-pumas-max-cost";
/// The header that caps everything in the request's group.
pub const GROUP_MAX_COST_HEADER: &str = "x-pumas-group-max-cost";
/// The header that caps everything under the request's app label in a period
/// (`5.00; period=day`).
pub const APP_MAX_COST_HEADER: &str = "x-pumas-app-max-cost";

/// The spend caps a request carries. They are its caller's own, only tighten,
/// and are not kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpendCaps {
    pub(super) request: Option<Nanos>,
    pub(super) group: Option<Nanos>,
    pub(super) app: Option<(Nanos, BudgetPeriod)>,
}

impl SpendCaps {
    /// Read them with `header`, which gives a header's text. `Err` when one
    /// is not valid: a cap that is not understood is never ignored.
    pub fn read<'a>(header: impl Fn(&str) -> Option<&'a [u8]>) -> Result<Self, SpendRefusal> {
        let invalid = |name: &str, needs: &str| {
            SpendRefusal::new(
                SpendRefusalKind::InvalidCap,
                format!("{name} needs {needs}"),
            )
        };
        let text = |name: &str| {
            header(name)
                .map(|value| {
                    std::str::from_utf8(value)
                        .map(str::trim)
                        .map_err(|_| invalid(name, "plain text"))
                })
                .transpose()
        };
        let amount = |name: &str, value: &str| {
            Nanos::parse(value)
                .ok_or_else(|| invalid(name, "an amount in US dollars, such as 0.50"))
        };
        let whole = |name: &str| text(name)?.map(|value| amount(name, value)).transpose();
        let app = match text(APP_MAX_COST_HEADER)? {
            None => None,
            Some(value) => {
                let period = |text: &str| match text {
                    "day" => Some(BudgetPeriod::Day),
                    "week" => Some(BudgetPeriod::Week),
                    "month" => Some(BudgetPeriod::Month),
                    _ => None,
                };
                let (cap, period) = value
                    .split_once(';')
                    .and_then(|(cap, rest)| {
                        let (name, value) = rest.split_once('=')?;
                        (name.trim() == "period").then_some((cap, period(value.trim())?))
                    })
                    .ok_or_else(|| {
                        invalid(
                            APP_MAX_COST_HEADER,
                            "an amount and a period of day, week or month, such as \
                             \"5.00; period=day\"",
                        )
                    })?;
                Some((amount(APP_MAX_COST_HEADER, cap.trim())?, period))
            }
        };
        Ok(Self {
            request: whole(MAX_COST_HEADER)?,
            group: whole(GROUP_MAX_COST_HEADER)?,
            app,
        })
    }

    /// Each cap with the records it is over, given the request's own values.
    pub(super) fn over(&self, request: &Scope) -> Result<Vec<Cap>, SpendRefusal> {
        let needs = |cap: &str, label: &str| {
            SpendRefusal::new(
                SpendRefusalKind::InvalidCap,
                format!(
                    "{cap} caps what is recorded under {label}, which this request does not carry"
                ),
            )
        };
        let mut caps = Vec::new();
        if let Some(limit) = self.request {
            caps.push(Cap {
                header: MAX_COST_HEADER,
                limit,
                scope: None,
            });
        }
        if let Some(limit) = self.group {
            let group = request.group.clone();
            let group = group.ok_or_else(|| needs(GROUP_MAX_COST_HEADER, super::GROUP_HEADER))?;
            caps.push(Cap {
                header: GROUP_MAX_COST_HEADER,
                limit,
                scope: Some((
                    Scope {
                        principal: request.principal.clone(),
                        group: Some(group),
                        ..Scope::default()
                    },
                    BudgetPeriod::None,
                )),
            });
        }
        if let Some((limit, period)) = self.app {
            let app = request.app.clone();
            let app = app.ok_or_else(|| needs(APP_MAX_COST_HEADER, super::APP_HEADER))?;
            caps.push(Cap {
                header: APP_MAX_COST_HEADER,
                limit,
                scope: Some((
                    Scope {
                        principal: request.principal.clone(),
                        app: Some(app),
                        ..Scope::default()
                    },
                    period,
                )),
            });
        }
        Ok(caps)
    }
}

/// One spend cap of a request.
pub(super) struct Cap {
    header: &'static str,
    limit: Nanos,
    /// The records it is over besides the request itself, and their period.
    pub scope: Option<(Scope, BudgetPeriod)>,
}

impl Cap {
    pub fn fits(
        &self,
        totals: &Totals,
        bound: &UpperBound,
        now: DateTime<Local>,
    ) -> Result<(), SpendRefusal> {
        let refused = |reason| SpendRefusal::new(SpendRefusalKind::BudgetExceeded, reason);
        let header = self.header;
        let need = bound.of(Measure::Usd).map_err(|reason| {
            refused(format!(
                "{header} caps this request, and what it can cost has no bound: {reason}"
            ))
        })?;
        let limit = u128::from(self.limit.get());
        let used = totals.settled.usd + totals.held.usd;
        if need == 0 || used + need <= limit {
            return Ok(());
        }
        let left = Measure::Usd.words(limit.saturating_sub(used));
        let reset = match &self.scope {
            Some((_, period)) if *period != BudgetPeriod::None => {
                format!(". {}", period.reset_words(period.around(now, 0).1))
            }
            _ => String::new(),
        };
        Err(refused(format!(
            "this request can cost up to {}, and {header} leaves {left} of {}{reset}",
            Measure::Usd.words(need),
            Measure::Usd.words(limit),
        ))
        .too_long(Measure::Usd)
        .held(totals.settled.usd + need <= limit))
    }
}
