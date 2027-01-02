//! The ledger's file, the thread that owns it, and the records still open.

use super::allowance::{is_own_in_money, Allowance};
use super::budget::{
    fits_budget, Budget, BudgetInput, BudgetStatus, Scope, SpendCaps, SpendRefusal,
    SpendRefusalKind, Sum, Totals, UpperBound,
};
use super::charge::{Charge, Details, Settlement, MOST_COST};
use super::fold;
use super::report::{self, millis};
use super::{
    AskedFor, CarriedOver, ConnectorTotals, Outcome, RequestStart, UsageAmounts, UsageError,
    UsageReport, UsageReportQuery, UsageSettings, UsageUnit,
};
use crate::access::{ExecutionLocation, ModelRef, Principal};
use crate::platform::store_lifetime::StoreLifetime;
use crate::sqlite_space::{shrink, FileSpace};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};

/// The ledger's name, in the launcher data's `usage` directory.
pub const LEDGER_FILE: &str = "ledger.db";

const SCHEMA_VERSION: i64 = 1;

/// How often records past the retention, and old ones to fold, are looked for.
const TIDY_EVERY: Duration = Duration::from_secs(60 * 60);

/// `id` is the time the request arrived in microseconds, made unique.
/// `calls` is 1, except for totals taken over from an earlier version's
/// counters and the daily totals that old records are made into ([`fold`]),
/// which have no `provider_request_id`. `ended_ms` is null while the request
/// runs. `details` is a JSON
/// object for what no question here groups by: [`Details`], what a remote
/// request reserved and cost.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS requests (
    id INTEGER PRIMARY KEY,
    started_ms INTEGER NOT NULL,
    ended_ms INTEGER,
    calls INTEGER NOT NULL DEFAULT 1,
    route TEXT NOT NULL,
    principal TEXT NOT NULL,
    user_label TEXT,
    app_label TEXT,
    group_label TEXT,
    connector_enrolment TEXT,
    connector_session TEXT,
    model TEXT,
    execution_location TEXT,
    provider TEXT,
    provider_request_id TEXT,
    operation TEXT,
    outcome TEXT NOT NULL,
    code TEXT,
    details TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS requests_started ON requests (started_ms);
CREATE INDEX IF NOT EXISTS requests_running ON requests (id) WHERE ended_ms IS NULL;
CREATE INDEX IF NOT EXISTS requests_enrolment ON requests (connector_enrolment)
    WHERE connector_enrolment IS NOT NULL;
CREATE INDEX IF NOT EXISTS requests_session ON requests (connector_session)
    WHERE connector_session IS NOT NULL;
CREATE TABLE IF NOT EXISTS usage (
    request INTEGER NOT NULL REFERENCES requests (id) ON DELETE CASCADE,
    unit TEXT NOT NULL,
    amount REAL NOT NULL,
    PRIMARY KEY (request, unit)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS settings (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
";

/// What the ledger's thread works on.
struct Store {
    connection: Connection,
    /// Where its file is.
    directory: PathBuf,
    /// Each connector scope that was asked about, by its column and value.
    /// Every record goes through this thread, so a sum is made once and each
    /// call that ends is added to it.
    totals: HashMap<(&'static str, String), ConnectorTotals>,
    /// How often records were deleted.
    deleted: Arc<watch::Sender<u64>>,
    /// How often a budget or what counts against one changed.
    spending: Arc<watch::Sender<u64>>,
    budgets: Budgets,
    /// Each scope and period start that a limit was checked for, summed once
    /// and kept up like `totals`.
    spend: HashMap<(Scope, i64), Totals>,
    /// What running requests hold, by record id.
    held: HashMap<i64, (Scope, i64, Charge)>,
}

/// The owner's budgets, or why they cannot be read. Only the ledger's thread
/// changes them.
type Budgets = Arc<RwLock<Result<Vec<Budget>, String>>>;

/// Sums kept for limits. A caller can name a new group with each request.
const SPEND_SUMS: usize = 1024;

/// The setting that says a provider that charges nothing has charged.
fn charged_though_free(provider: &str) -> String {
    format!("charged_though_free:{provider}")
}

const ENROLMENT: &str = "connector_enrolment";
const SESSION: &str = "connector_session";

impl Store {
    fn records_deleted(&mut self) {
        self.totals.clear();
        self.spend.clear();
        self.deleted.send_modify(|count| *count += 1);
        self.spending_changed();
    }

    fn spending_changed(&self) {
        self.spending.send_modify(|count| *count += 1);
    }

    /// Delete the records older than the owner's retention, and keep what they
    /// were charged since `budget_starts`.
    fn prune(&mut self, budget_starts: &[i64]) -> rusqlite::Result<()> {
        if let Some(days) = read_settings(&self.connection)?.retention_days {
            let oldest = now_ms() - i64::from(days) * 24 * 60 * 60 * 1000;
            let transaction = self.connection.transaction()?;
            let pruned = fold::delete_keeping_spend(&transaction, oldest, budget_starts)?;
            transaction.commit()?;
            if pruned > 0 {
                self.records_deleted();
            }
        }
        Ok(())
    }

    /// Do some of the tidying that is due. Whether there is more to do now.
    fn tidy_now(&mut self) -> rusqlite::Result<bool> {
        let now = chrono::Local::now();
        let newest: Option<i64> =
            self.connection
                .query_row("SELECT MAX(started_ms) FROM requests", [], |row| row.get(0))?;
        // Age is counted from the newest record, so a clock that is years
        // ahead makes nothing old until a request is recorded then.
        let newest = newest
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map_or(now, |time| time.with_timezone(&chrono::Local).min(now));
        self.tidy(now, newest)
    }

    /// Delete what the owner keeps no longer, make old records into totals,
    /// some at a time, and give the space back. Records are as old as they are
    /// at `newest`.
    fn tidy(
        &mut self,
        now: chrono::DateTime<chrono::Local>,
        newest: chrono::DateTime<chrono::Local>,
    ) -> rusqlite::Result<bool> {
        let Ok(mut budgets) = self.read_budgets() else {
            // Which periods matter, and where to split a day, is not known.
            self.prune(&[i64::MIN])?;
            return Ok(false);
        };
        // One that was made later than now, by a clock that is or was wrong,
        // begins after all that is old here. Its start stays as it is saved.
        let budget_starts: Vec<i64> = budgets
            .iter_mut()
            .map(|budget| {
                budget.start_by(now);
                budget.period_at(now).0.timestamp_millis()
            })
            .collect();
        self.prune(&budget_starts)?;
        for folding in &fold::FOLDINGS {
            if folding.fold_next(&mut self.connection, newest, &budget_starts)? {
                // A sum for a group may count records that no longer name it.
                self.spend.clear();
                return Ok(true);
            }
        }
        self.give_back_space(false)?;
        Ok(false)
    }

    /// Make the file as small as its contents when most of it is empty, or
    /// `always`.
    fn give_back_space(&self, always: bool) -> rusqlite::Result<()> {
        let space = FileSpace::read(&self.connection)?;
        if !always && !space.mostly_empty() {
            return Ok(());
        }
        let free = |folder: &Path| fs2::available_space(folder);
        if let Some((reason, detail)) = space.no_room_to_shrink(&self.directory, free) {
            tracing::warn!(
                "The usage ledger's file stays larger than its contents: {reason} ({detail})"
            );
            return Ok(());
        }
        shrink(&self.connection)
    }

    /// Save a request that ended.
    fn save_ended(&mut self, row: Row) -> rusqlite::Result<()> {
        let (id, state, end) = (row.id, row.state.clone(), row.end.clone());
        let details = state.details(true);
        let transaction = self.connection.transaction()?;
        row.save(&transaction)?;
        let charged_though_free_by = state
            .reserved
            .as_ref()
            .filter(|reserved| reserved.free && reserved.states_a_cost())
            .and(state.provider.as_deref());
        if let Some(provider) = charged_though_free_by {
            transaction.execute(
                "INSERT INTO settings (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO NOTHING",
                params![
                    charged_though_free(provider),
                    chrono::Utc::now().to_rfc3339()
                ],
            )?;
        }
        transaction.commit()?;
        self.release(id);
        if let Some(charged) = details.charged {
            let scope = state.scope();
            self.count(&scope, state.started_ms, |totals| {
                totals.settled.add(&charged);
            });
            self.spending_changed();
        }
        if let (Some(scope), Some((_, outcome, code))) = (state.start.connector, end) {
            for key in [(ENROLMENT, scope.enrolment), (SESSION, scope.session)] {
                if let Some(totals) = self.totals.get_mut(&key) {
                    totals.add(&state.operation, outcome, &code, &state.usage);
                }
            }
        }
        Ok(())
    }

    fn connector_totals(
        &mut self,
        column: &'static str,
        scope: String,
    ) -> Result<ConnectorTotals, UsageError> {
        let key = (column, scope);
        if let Some(totals) = self.totals.get(&key) {
            return Ok(totals.clone());
        }
        let totals = report::connector_totals(&self.connection, column, &key.1)?;
        self.totals.insert(key, totals.clone());
        Ok(totals)
    }

    /// Change every sum that a record is part of.
    fn count(&mut self, record: &Scope, started_ms: i64, change: impl Fn(&mut Totals)) {
        for ((scope, from), totals) in &mut self.spend {
            if started_ms >= *from && scope.covers(record) {
                change(totals);
            }
        }
    }

    fn release(&mut self, id: i64) {
        if let Some((scope, started_ms, charge)) = self.held.remove(&id) {
            self.count(&scope, started_ms, |totals| totals.held.subtract(&charge));
            self.spending_changed();
        }
    }

    /// What the records of `scope` since `from` are charged and hold.
    fn spend(&mut self, scope: Scope, from: i64) -> rusqlite::Result<Totals> {
        let key = (scope, from);
        if let Some(totals) = self.spend.get(&key) {
            return Ok(totals.clone());
        }
        let mut totals = Totals {
            settled: report::charged(&self.connection, &key.0, from)?,
            held: Sum::default(),
        };
        for (scope, started_ms, charge) in self.held.values() {
            if *started_ms >= from && key.0.covers(scope) {
                totals.held.add(charge);
            }
        }
        if self.spend.len() >= SPEND_SUMS {
            self.spend.clear();
        }
        self.spend.insert(key, totals.clone());
        Ok(totals)
    }

    /// Check a request against every limit that covers it, and hold what it
    /// may use. Both happen here, on the one thread that writes, so requests
    /// at the same time cannot pass a limit together.
    fn reserve(
        &mut self,
        id: i64,
        mut state: State,
        mut bound: UpperBound,
        caps: &SpendCaps,
    ) -> Result<Result<State, SpendRefusal>, UsageError> {
        let refused = |kind, reason: String| Ok(Err(SpendRefusal::new(kind, reason)));
        let scope = state.scope();
        // It counts from now, however long it waited: the limits are checked
        // for now, and a budget made since it came covers it.
        let now = chrono::Local::now();
        state.started_ms = now.timestamp_millis();
        let budgets = match self.budgets_at(now) {
            Ok(budgets) => budgets,
            Err(error) => return refused(SpendRefusalKind::Unavailable, error.reason),
        };
        let covering: Vec<Budget> = budgets
            .into_iter()
            .filter(|budget| budget.scope().covers(&scope))
            .collect();
        let is_owner = state.start.principal == Principal::Owner;
        if covering.is_empty() && !is_owner {
            return refused(
                SpendRefusalKind::NoBudget,
                needs_budget(state.provider.as_deref().unwrap_or_default()),
            );
        }
        let free = state
            .reserved
            .as_ref()
            .is_some_and(|reserved| reserved.free);
        if let (true, Some(provider)) = (free, &state.provider) {
            let since: Option<String> = self
                .connection
                .query_row(
                    "SELECT value FROM settings WHERE name = ?1",
                    [charged_though_free(provider)],
                    |row| row.get(0),
                )
                .optional()?;
            if since.is_some() {
                bound.cost = Err(format!(
                    "{provider} says it charges nothing, and an answer from it stated a cost"
                ));
            }
        }
        if bound
            .cost
            .as_ref()
            .is_ok_and(|cost| cost.get() >= MOST_COST)
        {
            bound.cost = Err("it asks for more than any request can cost".into());
        }
        // The first limit in the way is the one that is told. Whether waiting for
        // running requests helps depends on all of them.
        let mut held: Option<SpendRefusal> = None;
        let in_vain = |held: Option<SpendRefusal>, refusal| {
            let first = held.unwrap_or(refusal);
            Ok(Err(SpendRefusal {
                only_held: false,
                ..first
            }))
        };
        for budget in &covering {
            let (from, _) = budget.period_at(now);
            let totals = self.spend(budget.scope(), from.timestamp_millis())?;
            let own = budget.principal.is_some() || budget.user.is_some();
            match fits_budget(budget, &totals, &bound, now, is_owner || own) {
                Err(refusal) if refusal.only_held => held = held.or(Some(refusal)),
                Err(refusal) => return in_vain(held, refusal),
                Ok(()) => {}
            }
        }
        let caps = match caps.over(&scope) {
            Ok(caps) => caps,
            Err(refusal) => return in_vain(held, refusal),
        };
        for cap in &caps {
            let totals = match cap.scope.clone() {
                None => Totals::default(),
                Some((scope, period)) => {
                    let (from, _) = period.around(now, 0);
                    self.spend(scope, from.timestamp_millis())?
                }
            };
            match cap.fits(&totals, &bound, now) {
                Err(refusal) if refusal.only_held => held = held.or(Some(refusal)),
                Err(refusal) => return in_vain(held, refusal),
                Ok(()) => {}
            }
        }
        if let Some(refusal) = held {
            return Ok(Err(refusal));
        }
        let charge = bound.charge();
        let state = State {
            saved: true,
            reserved: Some(Reserved {
                bound: charge.clone(),
                free,
                sent: false,
                settlement: None,
            }),
            ..state
        };
        let row = Row {
            id,
            state: state.clone(),
            end: None,
            calls: 1,
        };
        // On the disk before the request is sent, also if the power fails.
        self.connection.pragma_update(None, "synchronous", "FULL")?;
        let saved = row.save_whole(&mut self.connection);
        self.connection
            .pragma_update(None, "synchronous", "NORMAL")?;
        saved?;
        self.count(&scope, state.started_ms, |totals| totals.held.add(&charge));
        self.held.insert(id, (scope, state.started_ms, charge));
        self.spending_changed();
        Ok(Ok(state))
    }

    /// Replace the owner's budgets.
    fn set_budgets(&mut self, budgets: Vec<Budget>) -> Result<(), UsageError> {
        let text = serde_json::to_string(&budgets)
            .map_err(|error| UsageError::unavailable(error.to_string()))?;
        self.connection.execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            [BUDGETS, &text],
        )?;
        *self.budgets.write().unwrap_or_else(PoisonError::into_inner) = Ok(budgets);
        self.spending_changed();
        Ok(())
    }

    fn read_budgets(&self) -> Result<Vec<Budget>, UsageError> {
        self.budgets
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .map_err(UsageError::unavailable)
    }

    /// The budgets, none of which begins after `now`.
    fn budgets_at(
        &mut self,
        now: chrono::DateTime<chrono::Local>,
    ) -> Result<Vec<Budget>, UsageError> {
        let mut budgets = self.read_budgets()?;
        let mut moved = false;
        for budget in &mut budgets {
            moved |= budget.start_by(now);
        }
        if moved {
            self.set_budgets(budgets.clone())?;
        }
        Ok(budgets)
    }

    /// When the periods that the budgets are in now began. What was charged
    /// since then still counts when its record is deleted.
    fn budget_starts(&mut self) -> Vec<i64> {
        let now = chrono::Local::now();
        match self.budgets_at(now) {
            Ok(budgets) => budgets
                .iter()
                .map(|budget| budget.period_at(now).0.timestamp_millis())
                .collect(),
            // Which periods matter is not known.
            Err(_) => vec![i64::MIN],
        }
    }

    /// What the budgets that cover `caller` leave it at `now`.
    fn allowance(
        &mut self,
        caller: &Scope,
        now: chrono::DateTime<chrono::Local>,
    ) -> Result<Allowance, UsageError> {
        let budgets = self
            .budgets_at(now)?
            .into_iter()
            .filter(|budget| budget.scope().covers(caller))
            .map(|budget| {
                let (from, _) = budget.period_at(now);
                let totals = self.spend(budget.scope(), from.timestamp_millis())?;
                Ok((budget, totals))
            })
            .collect::<Result<_, UsageError>>()?;
        Ok(Allowance { budgets, at: now })
    }

    fn budget_statuses(&mut self) -> Result<Vec<BudgetStatus>, UsageError> {
        let now = chrono::Local::now();
        self.budgets_at(now)?
            .iter()
            .map(|budget| {
                let (from, _) = budget.period_at(now);
                let totals = self.spend(budget.scope(), from.timestamp_millis())?;
                Ok(budget.status(&totals, now))
            })
            .collect()
    }
}

const BUDGETS: &str = "budgets";

fn load_budgets(connection: &Connection) -> Result<Vec<Budget>, String> {
    let failed = |error: &dyn std::fmt::Display| {
        format!("the saved budgets cannot be read, so no request is sent to a cloud model: {error}")
    };
    let text: Option<String> = connection
        .query_row(
            "SELECT value FROM settings WHERE name = ?1",
            [BUDGETS],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| failed(&error))?;
    text.map_or_else(
        || Ok(Vec::new()),
        |text| serde_json::from_str(&text).map_err(|error| failed(&error)),
    )
}

fn needs_budget(provider: &str) -> String {
    format!(
        "the owner has set no budget that covers this caller's use of {provider}, and only the owner may use a cloud model without one"
    )
}

type Work = Box<dyn FnOnce(&mut Store) + Send>;

/// The thread that owns the file. Dropping it waits until all that was asked
/// of it is done and the file is closed.
struct Worker {
    /// `None` only while it is dropped.
    work: Option<mpsc::Sender<Work>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(
        mut store: Store,
        tidy_every: Duration,
        store_lifetime: StoreLifetime,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Work>();
        let thread = std::thread::Builder::new()
            .name("pumas-usage".into())
            .spawn(move || {
                let _store_lifetime = store_lifetime;
                let mut tidy_at = Instant::now();
                loop {
                    // Also while there is always work to do.
                    let started = Instant::now();
                    if started >= tidy_at {
                        let more = store.tidy_now().unwrap_or_else(|error| {
                            tracing::warn!("The usage ledger was not made smaller: {error}");
                            false
                        });
                        // Requests that wait for the ledger get as much of it
                        // as a long tidying takes.
                        let rest = if more { started.elapsed() } else { tidy_every };
                        tidy_at = Instant::now() + rest;
                    }
                    let wait = tidy_at.saturating_duration_since(Instant::now());
                    match receiver.recv_timeout(wait) {
                        Ok(work) => work(&mut store),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self {
            work: Some(sender),
            thread: Some(thread),
        })
    }

    /// Whether the thread still takes work.
    fn send(&self, work: Work) -> bool {
        self.work
            .as_ref()
            .is_some_and(|sender| sender.send(work).is_ok())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.work = None;
        if let Some(thread) = self.thread.take() {
            // Its own work can hold the last handle; it ends by itself then.
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

struct Inner {
    /// The thread that owns the file, or why there is none.
    worker: Result<Worker, String>,
    /// The last id given out.
    last_id: AtomicI64,
    /// How often records were deleted.
    deleted: Arc<watch::Sender<u64>>,
    /// How often a budget or what counts against one changed.
    spending: Arc<watch::Sender<u64>>,
    budgets: Budgets,
    /// How many ended requests could not be saved, and why the last.
    unsaved: Mutex<Option<(u64, String)>>,
}

/// The one usage ledger. Cloning shares it.
#[derive(Clone)]
pub struct UsageLedger {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for UsageLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageLedger").finish_non_exhaustive()
    }
}

pub(super) fn location_name(location: ExecutionLocation) -> &'static str {
    match location {
        ExecutionLocation::Local => "local",
        ExecutionLocation::Remote => "remote",
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn connect(directory: &Path) -> Result<Connection, String> {
    let path = directory.join(LEDGER_FILE);
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "the usage ledger at {} cannot be used: {error}",
            path.display()
        )
    };
    std::fs::create_dir_all(directory).map_err(|error| failed(&error))?;
    let connection = Connection::open(&path).map_err(|error| failed(&error))?;
    let prepare = || -> rusqlite::Result<i64> {
        let version = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Ok(version);
        }
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        // The disk with the system's temporary files can be a full one.
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        connection.execute_batch(SCHEMA)?;
        connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        // Requests that were running when the last Pumas was killed.
        connection.execute(
            "UPDATE requests SET ended_ms = started_ms WHERE ended_ms IS NULL",
            [],
        )?;
        Ok(version)
    };
    match prepare() {
        Ok(version) if version > SCHEMA_VERSION => Err(failed(&format!(
            "it is version {version}, from a newer Pumas; this one reads version {SCHEMA_VERSION}"
        ))),
        Ok(_) => Ok(connection),
        Err(error) => Err(failed(&error)),
    }
}

fn read_settings(connection: &Connection) -> rusqlite::Result<UsageSettings> {
    let days: Option<String> = connection
        .query_row(
            "SELECT value FROM settings WHERE name = 'retention_days'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(UsageSettings {
        retention_days: days.and_then(|days| days.parse().ok()),
    })
}

impl UsageLedger {
    /// Open the ledger in `directory`. A file that cannot be used is kept as
    /// it is; requests then run without being recorded, and
    /// [`Self::unavailable`] says why.
    pub fn open(directory: &Path) -> Self {
        Self::open_owned(directory, StoreLifetime::default())
    }

    /// [`Self::open`] in launcher data that `store_lifetime` holds, until the
    /// last record is written.
    pub(crate) fn open_owned(directory: &Path, store_lifetime: StoreLifetime) -> Self {
        Self::open_tidying(directory, store_lifetime, TIDY_EVERY)
    }

    pub(super) fn open_tidying(
        directory: &Path,
        store_lifetime: StoreLifetime,
        tidy_every: Duration,
    ) -> Self {
        let deleted = Arc::new(watch::Sender::new(0));
        let spending = Arc::new(watch::Sender::new(0));
        let budgets = Budgets::new(RwLock::new(Ok(Vec::new())));
        let mut last_id = 0;
        let worker = connect(directory).and_then(|connection| {
            last_id = connection
                .query_row("SELECT COALESCE(MAX(id), 0) FROM requests", [], |row| {
                    row.get(0)
                })
                .map_err(|error| format!("the usage ledger cannot be read: {error}"))?;
            *budgets.write().unwrap_or_else(PoisonError::into_inner) = load_budgets(&connection);
            let store = Store {
                connection,
                directory: directory.to_owned(),
                totals: HashMap::new(),
                deleted: deleted.clone(),
                spending: spending.clone(),
                budgets: budgets.clone(),
                spend: HashMap::new(),
                held: HashMap::new(),
            };
            Worker::start(store, tidy_every, store_lifetime)
                .map_err(|error| format!("the usage ledger could not start: {error}"))
        });
        if let Err(reason) = &worker {
            tracing::warn!("{reason}");
        }
        Self {
            inner: Arc::new(Inner {
                worker,
                last_id: AtomicI64::new(last_id),
                deleted,
                spending,
                budgets,
                unsaved: Mutex::new(None),
            }),
        }
    }

    /// Why requests are not recorded, when they are not.
    pub fn unavailable(&self) -> Option<&str> {
        self.inner.worker.as_ref().err().map(String::as_str)
    }

    /// What is missing from the ledger since it was opened, when anything
    /// is: requests whose record could not be saved.
    pub fn unsaved(&self) -> Option<String> {
        let unsaved = self
            .inner
            .unsaved
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        unsaved.as_ref().map(|(count, error)| {
            format!("Not recorded since Pumas started: {count} request(s) ({error})")
        })
    }

    /// Changes each time records are deleted, so totals became smaller.
    pub fn subscribe_deleted(&self) -> watch::Receiver<u64> {
        self.inner.deleted.subscribe()
    }

    /// Changes each time what [`Self::allowance`] or
    /// [`Self::own_budget_missing`] answers may, except when only time passes.
    pub fn subscribe_spending(&self) -> watch::Receiver<u64> {
        self.inner.spending.subscribe()
    }

    fn next_id(&self) -> i64 {
        let now = chrono::Utc::now().timestamp_micros();
        let next = |last: i64| now.max(last + 1);
        self.inner
            .last_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                Some(next(last))
            })
            .map_or(now, next)
    }

    /// Start the record of a request that just arrived.
    pub fn begin(&self, start: RequestStart) -> OpenRecord {
        OpenRecord {
            ledger: self.clone(),
            id: self.next_id(),
            state: Mutex::new(Some(State {
                started_ms: now_ms(),
                start,
                model: None,
                provider: None,
                provider_request_id: None,
                operation: None,
                usage: UsageAmounts::new(),
                saved: false,
                reserved: None,
                carried_over: false,
                asked_for: None,
            })),
        }
    }

    fn write(&self, row: Row) {
        let Ok(worker) = &self.inner.worker else {
            return;
        };
        // Not a handle of the ledger, which the thread would then outlive.
        let inner = Arc::downgrade(&self.inner);
        worker.send(Box::new(move |store| {
            let ended = row.end.is_some();
            let saved = if ended {
                store.save_ended(row)
            } else {
                row.save(&store.connection)
            };
            let Err(error) = saved else {
                return;
            };
            tracing::warn!("A usage record was not saved: {error}");
            // One that has started is saved again when it ends.
            if let Some(inner) = inner.upgrade().filter(|_| ended) {
                let mut unsaved = inner.unsaved.lock().unwrap_or_else(PoisonError::into_inner);
                let count = unsaved.as_ref().map_or(0, |(count, _)| *count) + 1;
                *unsaved = Some((count, error.to_string()));
            }
        }));
    }

    async fn ask<T: Send + 'static>(
        &self,
        question: impl FnOnce(&mut Store) -> Result<T, UsageError> + Send + 'static,
    ) -> Result<T, UsageError> {
        let worker = self
            .inner
            .worker
            .as_ref()
            .map_err(|reason| UsageError::unavailable(reason.clone()))?;
        let (answer, answered) = oneshot::channel();
        let stopped = || UsageError::unavailable("the usage ledger has stopped");
        let sent = worker.send(Box::new(move |store| {
            let _ = answer.send(question(store));
        }));
        if !sent {
            return Err(stopped());
        }
        answered.await.map_err(|_| stopped())?
    }

    /// Wait until every record so far is written.
    pub async fn flush(&self) {
        // Without a ledger there is nothing to write.
        let _ = self.ask(|_| Ok(())).await;
    }

    /// Requests and usage of a period, grouped and filtered.
    pub async fn report(&self, query: UsageReportQuery) -> Result<UsageReport, UsageError> {
        self.ask(move |store| report::report(&store.connection, &query))
            .await
    }

    /// The calls that came through one enrolment of a connector.
    pub async fn enrolment_totals(&self, enrolment: &str) -> Result<ConnectorTotals, UsageError> {
        let enrolment = enrolment.to_owned();
        self.ask(move |store| store.connector_totals(ENROLMENT, enrolment))
            .await
    }

    /// The calls that came through one session of a connector.
    pub async fn session_totals(&self, session: &str) -> Result<ConnectorTotals, UsageError> {
        let session = session.to_owned();
        self.ask(move |store| store.connector_totals(SESSION, session))
            .await
    }

    pub async fn settings(&self) -> Result<UsageSettings, UsageError> {
        self.ask(|store| Ok(read_settings(&store.connection)?))
            .await
    }

    /// Set how long records are kept. Older ones are deleted now.
    pub async fn set_settings(&self, settings: UsageSettings) -> Result<(), UsageError> {
        if settings.retention_days == Some(0) {
            return Err(UsageError::invalid(
                "records are kept for at least one day; leave the retention out to keep them all",
            ));
        }
        self.ask(move |store| {
            let connection = &store.connection;
            match settings.retention_days {
                Some(days) => connection.execute(
                    "INSERT INTO settings (name, value) VALUES ('retention_days', ?1)
                     ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                    [days.to_string()],
                )?,
                None => {
                    connection.execute("DELETE FROM settings WHERE name = 'retention_days'", [])?
                }
            };
            let budget_starts = store.budget_starts();
            Ok(store.prune(&budget_starts)?)
        })
        .await
    }

    /// Do all the tidying that is due at `now`, whenever the last request was.
    /// How long the longest step took.
    #[cfg(test)]
    pub(super) async fn tidy_as_at(&self, now: chrono::DateTime<chrono::Local>) -> Duration {
        self.ask(move |store| {
            let mut longest = Duration::ZERO;
            loop {
                let started = Instant::now();
                let more = store.tidy(now, now)?;
                longest = longest.max(started.elapsed());
                if !more {
                    return Ok(longest);
                }
            }
        })
        .await
        .unwrap()
    }

    /// The owner's budgets and what is left of each.
    pub async fn budgets(&self) -> Result<Vec<BudgetStatus>, UsageError> {
        self.ask(Store::budget_statuses).await
    }

    /// Make a budget, or change the one it names.
    pub async fn set_budget(&self, input: BudgetInput) -> Result<Vec<BudgetStatus>, UsageError> {
        self.ask(move |store| {
            let mut budgets = store.read_budgets()?;
            let now = chrono::Local::now();
            match input.id.clone() {
                None => budgets.push(input.budget(None, now)?),
                Some(id) => {
                    let known = budgets
                        .iter_mut()
                        .find(|budget| budget.id == id)
                        .ok_or_else(|| UsageError::invalid("there is no such budget"))?;
                    *known = input.budget(Some(known), now)?;
                }
            }
            store.set_budgets(budgets)?;
            store.budget_statuses()
        })
        .await
    }

    pub async fn remove_budget(&self, id: &str) -> Result<Vec<BudgetStatus>, UsageError> {
        let id = id.to_owned();
        self.ask(move |store| {
            let mut budgets = store.read_budgets()?;
            let before = budgets.len();
            budgets.retain(|budget| budget.id != id);
            if budgets.len() == before {
                return Err(UsageError::invalid("there is no such budget"));
            }
            store.set_budgets(budgets)?;
            store.budget_statuses()
        })
        .await
    }

    /// What the budgets that cover `principal`'s use of `provider` leave it.
    pub async fn allowance(
        &self,
        principal: &Principal,
        provider: &str,
    ) -> Result<Allowance, UsageError> {
        self.allowance_at(principal, provider, chrono::Local::now)
            .await
    }

    pub(super) async fn allowance_at(
        &self,
        principal: &Principal,
        provider: &str,
        now: impl FnOnce() -> chrono::DateTime<chrono::Local> + Send + 'static,
    ) -> Result<Allowance, UsageError> {
        let caller = Scope {
            provider: Some(provider.to_owned()),
            principal: Some(principal.to_string()),
            ..Scope::default()
        };
        self.ask(move |store| store.allowance(&caller, now())).await
    }

    /// Why others may not spend the owner's money as `principal` at
    /// `provider`: the owner has set no budget in US dollars for that
    /// principal itself. One for everybody would let them use up what the
    /// owner's own requests need, and one in requests does not limit the cost.
    pub fn own_budget_missing(&self, principal: &Principal, provider: &str) -> Option<String> {
        if let Some(reason) = self.unavailable() {
            return Some(reason.to_owned());
        }
        let budgets = self
            .inner
            .budgets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match &*budgets {
            Err(reason) => Some(reason.clone()),
            Ok(budgets) => (!budgets
                .iter()
                .any(|budget| is_own_in_money(budget, principal, provider)))
            .then(|| {
                format!(
                    "it needs a budget in US dollars that is for {principal} and covers {provider}"
                )
            }),
        }
    }

    /// Why a caller may not use the models of `provider` whatever it asks:
    /// only the owner may without a budget.
    pub fn budget_missing(
        &self,
        principal: &Principal,
        user: Option<&str>,
        provider: &str,
    ) -> Option<String> {
        if *principal == Principal::Owner {
            return None;
        }
        if let Some(reason) = self.unavailable() {
            return Some(reason.to_owned());
        }
        let caller = Scope {
            provider: Some(provider.to_owned()),
            principal: Some(principal.to_string()),
            user: user.map(str::to_owned),
            ..Scope::default()
        };
        let budgets = self
            .inner
            .budgets
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match &*budgets {
            Err(reason) => Some(reason.clone()),
            Ok(budgets) => (!budgets.iter().any(|budget| budget.scope().covers(&caller)))
                .then(|| needs_budget(provider)),
        }
    }

    /// Delete every record of a finished request, and say how many requests
    /// they stood for. What they were charged goes on counting in the budgets'
    /// present periods.
    pub async fn clear(&self) -> Result<u64, UsageError> {
        self.ask(move |store| {
            let budget_starts = store.budget_starts();
            let transaction = store.connection.transaction()?;
            let calls = transaction.query_row(
                "SELECT COALESCE(SUM(calls), 0) FROM requests WHERE ended_ms IS NOT NULL",
                [],
                |row| row.get(0),
            )?;
            fold::delete_keeping_spend(&transaction, i64::MAX, &budget_starts)?;
            transaction.commit()?;
            store.records_deleted();
            // So that the deleted records are not left in the file. They are
            // gone also when this fails, such as on a full disk.
            if let Err(error) = store.give_back_space(true) {
                tracing::warn!("The usage ledger's file was not made smaller: {error}");
            }
            Ok(calls)
        })
        .await
    }

    /// Take over the counters that `source` kept, once. Whether they were
    /// taken over now.
    pub async fn carry_over(&self, source: &str, totals: CarriedOver) -> Result<bool, UsageError> {
        let started_ms = millis("since", &totals.since)?;
        let name = format!("carried_over:{source}");
        let ledger = self.clone();
        self.ask(move |store| {
            let transaction = store.connection.transaction()?;
            let new = transaction.execute(
                "INSERT INTO settings (name, value) VALUES (?1, ?2)
                     ON CONFLICT (name) DO NOTHING",
                params![name, chrono::Utc::now().to_rfc3339()],
            )?;
            if new == 0 {
                return Ok(false);
            }
            let row = |operation: Option<String>, outcome, code, calls, usage| Row {
                id: ledger.next_id(),
                state: State {
                    started_ms,
                    start: totals.start.clone(),
                    model: None,
                    provider: None,
                    provider_request_id: None,
                    operation,
                    usage,
                    saved: true,
                    reserved: None,
                    carried_over: true,
                    asked_for: None,
                },
                end: Some((started_ms, outcome, code)),
                calls,
            };
            for (operation, outcome, code, calls) in totals.calls {
                let usage = UsageAmounts::new();
                row(Some(operation), outcome, code, calls, usage).save(&transaction)?;
            }
            if !totals.usage.is_empty() {
                // Which calls used it is not known.
                row(None, Outcome::Completed, None, 0, totals.usage).save(&transaction)?;
            }
            transaction.commit()?;
            store.totals.clear();
            Ok(true)
        })
        .await
    }
}

#[derive(Clone)]
struct State {
    started_ms: i64,
    start: RequestStart,
    model: Option<ModelRef>,
    provider: Option<String>,
    provider_request_id: Option<String>,
    operation: Option<String>,
    usage: UsageAmounts,
    /// Its row exists.
    saved: bool,
    reserved: Option<Reserved>,
    carried_over: bool,
    asked_for: Option<AskedFor>,
}

/// What a remote request holds until it ends.
#[derive(Clone)]
struct Reserved {
    bound: Charge,
    /// The provider says it charges nothing.
    free: bool,
    /// The provider may have the request.
    sent: bool,
    settlement: Option<Settlement>,
}

impl Reserved {
    /// The provider charged for it, whether or not the figure can be right.
    fn states_a_cost(&self) -> bool {
        match &self.settlement {
            Some(Settlement::Used { cost, .. }) => cost.amount.is_some_and(|cost| cost.get() > 0),
            _ => false,
        }
    }
}

impl State {
    /// The values limits are looked up by.
    fn scope(&self) -> Scope {
        let text = |label: &Option<super::Label>| label.as_ref().map(|l| l.as_str().to_owned());
        Scope {
            provider: self.provider.clone(),
            principal: Some(self.start.principal.to_string()),
            user: self.start.user.clone(),
            app: text(&self.start.app),
            group: text(&self.start.group),
        }
    }

    fn details(&self, ended: bool) -> Details {
        let mut details = match &self.reserved {
            None => Details::default(),
            Some(reserved) if !ended => Details::held(reserved.bound.clone()),
            Some(reserved) => {
                let settlement = if reserved.sent {
                    reserved.settlement.clone()
                } else {
                    Some(Settlement::Released { refused_with: None })
                };
                Details::ended(reserved.bound.clone(), settlement)
            }
        };
        details.carried_over = self.carried_over;
        details.asked_for = self.asked_for;
        details
    }
}

/// One row, running or ended.
struct Row {
    id: i64,
    state: State,
    end: Option<(i64, Outcome, Option<String>)>,
    calls: u64,
}

impl Row {
    fn save_whole(self, connection: &mut Connection) -> rusqlite::Result<()> {
        let transaction = connection.transaction()?;
        self.save(&transaction)?;
        transaction.commit()
    }

    fn save(self, connection: &Connection) -> rusqlite::Result<()> {
        let Self {
            id,
            state,
            end,
            calls,
        } = self;
        let details = state.details(end.is_some()).json();
        let (ended_ms, outcome, code) = match end {
            Some((ended_ms, outcome, code)) => (Some(ended_ms), outcome, code),
            None => (None, Outcome::Unknown, None),
        };
        let RequestStart {
            route,
            principal,
            user,
            app,
            group,
            connector,
        } = state.start;
        connection
            .prepare_cached(
                "INSERT INTO requests (id, started_ms, ended_ms, calls, route, principal,
                     user_label, app_label, group_label, connector_enrolment, connector_session,
                     model, execution_location, provider, provider_request_id, operation,
                     outcome, code, details)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19)
                 ON CONFLICT (id) DO UPDATE SET started_ms = excluded.started_ms,
                     ended_ms = excluded.ended_ms,
                     model = excluded.model, execution_location = excluded.execution_location,
                     provider = excluded.provider,
                     provider_request_id = excluded.provider_request_id,
                     operation = excluded.operation, outcome = excluded.outcome,
                     code = excluded.code, details = excluded.details",
            )?
            .execute(params![
                id,
                state.started_ms,
                ended_ms,
                calls,
                route,
                principal.to_string(),
                user,
                app.as_ref().map(super::Label::as_str),
                group.as_ref().map(super::Label::as_str),
                connector.as_ref().map(|scope| &scope.enrolment),
                connector.as_ref().map(|scope| &scope.session),
                state.model.as_ref().map(ToString::to_string),
                state
                    .model
                    .as_ref()
                    .map(|model| location_name(model.location())),
                state.provider,
                state.provider_request_id,
                state.operation,
                outcome.as_str(),
                code,
                details,
            ])?;
        let mut usage = connection.prepare_cached(
            "INSERT INTO usage (request, unit, amount) VALUES (?1, ?2, ?3)
             ON CONFLICT (request, unit) DO UPDATE SET amount = excluded.amount",
        )?;
        for (unit, amount) in &state.usage {
            usage.execute(params![id, unit.as_str(), amount])?;
        }
        Ok(())
    }
}

/// A code is a name of ours; anything else could be a runtime's own text.
fn code_name(code: &str) -> String {
    if !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        code.to_owned()
    } else {
        "other".to_owned()
    }
}

/// The record of a request that has not ended. Dropped before
/// [`Self::finish`], the request was cancelled: its caller left.
pub struct OpenRecord {
    ledger: UsageLedger,
    id: i64,
    /// `None` once finished.
    state: Mutex<Option<State>>,
}

impl std::fmt::Debug for OpenRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenRecord")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl OpenRecord {
    /// Pumas's own id of the request.
    pub fn id(&self) -> i64 {
        self.id
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(state) = state.as_mut() {
            change(state);
        }
    }

    /// The model that was selected and what serves it.
    pub fn set_model(&self, model: ModelRef, provider: impl Into<String>) {
        let provider = provider.into();
        self.update(|state| {
            state.model = Some(model);
            state.provider = Some(provider);
        });
    }

    /// The model that was meant, when nothing was selected to serve it.
    pub fn set_meant_model(&self, model: ModelRef) {
        self.update(|state| state.model = Some(model));
    }

    /// What is asked of the model, by the name a grant would use.
    pub fn set_operation(&self, operation: impl Into<String>) {
        let operation = operation.into();
        self.update(|state| state.operation = Some(operation));
    }

    /// What it asked for and cannot have.
    pub fn set_asked_for(&self, asked_for: AskedFor) {
        self.update(|state| state.asked_for = Some(asked_for));
    }

    /// The provider's own id of the request.
    pub fn set_provider_request_id(&self, id: impl Into<String>) {
        let id = id.into();
        self.update(|state| state.provider_request_id = Some(id));
    }

    /// Usage that the response reported. The last figure of a unit counts.
    pub fn report_usage(&self, unit: UsageUnit, amount: f64) {
        if amount.is_finite() && amount >= 0.0 {
            self.update(|state| {
                state.usage.insert(unit, amount);
            });
        }
    }

    /// The request goes on with the model that was set. From now on it is in
    /// the ledger, and stays there as `unknown` if Pumas is killed.
    pub fn started(&self) {
        let mut saved = None;
        self.update(|state| {
            if !state.saved {
                state.saved = true;
                saved = Some(state.clone());
            }
        });
        if let Some(state) = saved {
            let row = Row {
                id: self.id,
                state,
                end: None,
                calls: 1,
            };
            self.ledger.write(row);
        }
    }

    /// Hold what the request may use at most, or say why it may not be sent:
    /// no budget where one is needed, a limit without room, or no ledger to
    /// hold it to. `free`: the provider says it charges nothing. The model
    /// must be set.
    pub async fn reserve(
        &self,
        bound: UpperBound,
        caps: SpendCaps,
        free: bool,
    ) -> Result<(), SpendRefusal> {
        let unavailable = |reason: String| {
            SpendRefusal::new(
                SpendRefusalKind::Unavailable,
                format!("a cloud request is sent only when it can be recorded: {reason}"),
            )
        };
        let asked = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(state) = state.as_mut() else {
                return Err(unavailable("the request has ended".to_owned()));
            };
            if state.reserved.is_some() {
                return Err(unavailable("it was sent before".to_owned()));
            }
            // From here on, also if this call is given up while it waits.
            state.reserved = Some(Reserved {
                bound: bound.charge(),
                free,
                sent: false,
                settlement: None,
            });
            state.clone()
        };
        let id = self.id;
        let answer = self
            .ledger
            .ask(move |store| store.reserve(id, asked, bound, &caps))
            .await
            .map_err(|error| unavailable(error.to_string()))
            .and_then(|answer| answer);
        self.update(|state| match &answer {
            Ok(reserved) => {
                state.saved = true;
                state.started_ms = reserved.started_ms;
                state.reserved.clone_from(&reserved.reserved);
            }
            Err(_) => state.reserved = None,
        });
        answer.map(|_| ())
    }

    /// The provider may have the request from now on. Unless it is settled,
    /// all that was reserved stays charged.
    pub fn may_be_charged(&self) {
        self.update(|state| {
            if let Some(reserved) = &mut state.reserved {
                reserved.sent = true;
            }
        });
    }

    /// How the reservation ends. It takes effect when the record is finished.
    pub fn settle(&self, settlement: Settlement) {
        self.update(|state| {
            if let Some(reserved) = &mut state.reserved {
                // What was used was sent.
                reserved.sent |= matches!(settlement, Settlement::Used { .. });
                reserved.settlement = Some(settlement);
            }
        });
    }

    /// Take back what `settle` said: all of the reservation stays charged.
    pub fn leave_unsettled(&self) {
        self.update(|state| {
            if let Some(reserved) = &mut state.reserved {
                reserved.settlement = None;
            }
        });
    }

    /// Complete the record. Only the first end counts.
    pub fn finish(&self, outcome: Outcome, code: Option<&str>) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(state) = state else {
            return;
        };
        let row = Row {
            id: self.id,
            state,
            end: Some((now_ms(), outcome, code.map(code_name))),
            calls: 1,
        };
        self.ledger.write(row);
    }
}

impl Drop for OpenRecord {
    fn drop(&mut self) {
        self.finish(Outcome::Cancelled, None);
    }
}
