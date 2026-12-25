//! The ledger's file, the thread that owns it, and the records still open.

use super::report::{self, millis};
use super::{
    CarriedOver, ConnectorTotals, Outcome, RequestStart, UsageAmounts, UsageError, UsageReport,
    UsageReportQuery, UsageSettings, UsageUnit,
};
use crate::access::{ExecutionLocation, ModelRef};
use crate::platform::store_lifetime::StoreLifetime;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};

/// The ledger's name, in the launcher data's `usage` directory.
pub const LEDGER_FILE: &str = "ledger.db";

const SCHEMA_VERSION: i64 = 1;

/// How often records past the retention are looked for.
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

/// `id` is the time the request arrived in microseconds, made unique.
/// `calls` is 1, except for totals taken over from an earlier version's
/// counters. `ended_ms` is null while the request runs. `details` is a JSON
/// object for facts that no question here groups by, so that later ones
/// (cost, reservations) need no new schema.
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
    /// Each connector scope that was asked about, by its column and value.
    /// Every record goes through this thread, so a sum is made once and each
    /// call that ends is added to it.
    totals: HashMap<(&'static str, String), ConnectorTotals>,
    /// How often records were deleted.
    deleted: Arc<watch::Sender<u64>>,
}

const ENROLMENT: &str = "connector_enrolment";
const SESSION: &str = "connector_session";

impl Store {
    fn records_deleted(&mut self) {
        self.totals.clear();
        self.deleted.send_modify(|count| *count += 1);
    }

    /// Delete the records older than the owner's retention.
    fn prune(&mut self) -> rusqlite::Result<()> {
        if let Some(days) = read_settings(&self.connection)?.retention_days {
            let oldest = now_ms() - i64::from(days) * 24 * 60 * 60 * 1000;
            let pruned = self.connection.execute(
                "DELETE FROM requests WHERE started_ms < ?1 AND ended_ms IS NOT NULL",
                [oldest],
            )?;
            if pruned > 0 {
                self.records_deleted();
            }
        }
        Ok(())
    }

    /// Save a request that ended.
    fn save_ended(&mut self, row: Row) -> rusqlite::Result<()> {
        let (state, end) = (row.state.clone(), row.end.clone());
        let transaction = self.connection.transaction()?;
        row.save(&transaction)?;
        transaction.commit()?;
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
        prune_every: Duration,
        store_lifetime: StoreLifetime,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Work>();
        let thread = std::thread::Builder::new()
            .name("pumas-usage".into())
            .spawn(move || {
                let _store_lifetime = store_lifetime;
                let mut prune_at = Instant::now();
                loop {
                    // Also while there is always work to do.
                    if Instant::now() >= prune_at {
                        prune_at = Instant::now() + prune_every;
                        if let Err(error) = store.prune() {
                            tracing::warn!("Old usage records were not deleted: {error}");
                        }
                    }
                    let wait = prune_at.saturating_duration_since(Instant::now());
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
        Self::open_pruning(directory, store_lifetime, PRUNE_EVERY)
    }

    pub(super) fn open_pruning(
        directory: &Path,
        store_lifetime: StoreLifetime,
        prune_every: Duration,
    ) -> Self {
        let deleted = Arc::new(watch::Sender::new(0));
        let mut last_id = 0;
        let worker = connect(directory).and_then(|connection| {
            last_id = connection
                .query_row("SELECT COALESCE(MAX(id), 0) FROM requests", [], |row| {
                    row.get(0)
                })
                .map_err(|error| format!("the usage ledger cannot be read: {error}"))?;
            let store = Store {
                connection,
                totals: HashMap::new(),
                deleted: deleted.clone(),
            };
            Worker::start(store, prune_every, store_lifetime)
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
            Ok(store.prune()?)
        })
        .await
    }

    /// Delete every record of a finished request, and say how many requests
    /// they stood for.
    pub async fn clear(&self) -> Result<u64, UsageError> {
        self.ask(move |store| {
            let transaction = store.connection.transaction()?;
            let calls = transaction.query_row(
                "SELECT COALESCE(SUM(calls), 0) FROM requests WHERE ended_ms IS NOT NULL",
                [],
                |row| row.get(0),
            )?;
            transaction.execute("DELETE FROM requests WHERE ended_ms IS NOT NULL", [])?;
            transaction.commit()?;
            store.records_deleted();
            // So that the deleted records are not left in the file. They are
            // gone also when this fails, such as on a full disk.
            let emptied = store
                .connection
                .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
            if let Err(error) = emptied {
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
                },
                end: Some((started_ms, outcome, code)),
                calls,
                details: r#"{"carried_over":true}"#,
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
}

/// One row, running or ended.
struct Row {
    id: i64,
    state: State,
    end: Option<(i64, Outcome, Option<String>)>,
    calls: u64,
    details: &'static str,
}

impl Row {
    fn save(self, connection: &Connection) -> rusqlite::Result<()> {
        let Self {
            id,
            state,
            end,
            calls,
            details,
        } = self;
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
                 ON CONFLICT (id) DO UPDATE SET ended_ms = excluded.ended_ms,
                     model = excluded.model, execution_location = excluded.execution_location,
                     provider = excluded.provider,
                     provider_request_id = excluded.provider_request_id,
                     operation = excluded.operation, outcome = excluded.outcome,
                     code = excluded.code",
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
                details: "{}",
            };
            self.ledger.write(row);
        }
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
            details: "{}",
        };
        self.ledger.write(row);
    }
}

impl Drop for OpenRecord {
    fn drop(&mut self) {
        self.finish(Outcome::Cancelled, None);
    }
}
