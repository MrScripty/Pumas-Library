//! Several records made one.

use super::budget::start_of;
use chrono::{DateTime, Days, Local};
use rusqlite::{params, Connection, OptionalExtension};

/// The `route` of a row that stands for deleted records: only what they were
/// charged, for the budgets whose period they are in. Reports leave it out.
pub(super) const KEPT_FOR_BUDGETS: &str = "kept for budgets";

/// Which of `starts` a record of `requests` is after, as an SQL expression.
/// One term however many there are, since SQLite takes no more than 2,000.
fn part_of_day(connection: &Connection, starts: &[i64]) -> rusqlite::Result<&'static str> {
    connection.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS budget_starts (at INTEGER PRIMARY KEY);
         DELETE FROM temp.budget_starts;",
    )?;
    let mut add =
        connection.prepare("INSERT OR IGNORE INTO temp.budget_starts (at) VALUES (?1)")?;
    for start in starts {
        add.execute([start])?;
    }
    Ok("(SELECT MAX(at) FROM temp.budget_starts WHERE at <= started_ms)")
}

/// Parts of a window `kind` whose sums of each of `figures` SQLite's integers
/// can hold: a new one begins about where a sum passes half of what they can.
/// `running` is the window that adds up to the row. A figure that is larger
/// than that by itself stays alone.
fn summable(figures: &[&str]) -> String {
    let parts: Vec<String> = figures
        .iter()
        .map(|figure| {
            let figure = format!("json_extract(details, '$.{figure}')");
            format!(
                "CAST(TOTAL({figure}) OVER running / 4e18 AS INTEGER) || '/' ||
                 IIF({figure} > 4000000000000000000, id, 0)"
            )
        })
        .collect();
    parts.join(" || '/' || ")
}

/// Adds up to each row of a window `kind`.
const RUNNING: &str = "running AS (kind ORDER BY id ROWS UNBOUNDED PRECEDING)";

/// The day of a record, as reports have it.
const DAY: &str = "date(started_ms / 1000, 'unixepoch', 'localtime')";

/// Delete the finished records from before `before`. What those since the
/// earliest of `budget_starts`, when the budgets' periods began, were charged
/// is kept, by day, provider and caller, so that deleting records gives no
/// budget room. A day in which a period began is kept in two parts. Returns
/// how many records are gone.
pub(super) fn delete_keeping_spend(
    connection: &Connection,
    before: i64,
    budget_starts: &[i64],
) -> rusqlite::Result<usize> {
    let gone = "ended_ms IS NOT NULL AND started_ms < ?1 AND ended_ms < ?1";
    let budgets_from = budget_starts.iter().min();
    let part = part_of_day(connection, budget_starts)?;
    let parts = summable(&["charged.cost", "charged.tokens", "charged.images"]);
    // A cost that is not known, and nothing in any currency, count otherwise.
    let kind = format!(
        "{DAY}, principal, user_label, provider, json_extract(details, '$.charged.currency'),
         json_extract(details, '$.charged.cost') = 0, {part}"
    );
    connection.execute_batch("DROP TABLE IF EXISTS temp.kept;")?;
    connection.execute(
        &format!(
            "CREATE TEMP TABLE kept AS
             SELECT MIN(id) AS id, MIN(started_ms) AS started_ms, MAX(ended_ms) AS ended_ms,
                    principal, user_label, provider,
                    json_extract(details, '$.charged.currency') AS currency,
                    SUM(json_extract(details, '$.charged.cost')) AS cost,
                    SUM(json_extract(details, '$.charged.tokens')) AS tokens,
                    SUM(json_extract(details, '$.charged.images')) AS images,
                    SUM(json_extract(details, '$.charged.requests')) AS requests
             FROM (
                 SELECT *, {parts} AS part FROM requests
                 WHERE {gone} AND started_ms >= ?2
                       AND json_extract(details, '$.charged.requests') > 0
                 WINDOW kind AS (PARTITION BY {kind}), {RUNNING}
             )
             GROUP BY {kind}, part"
        ),
        params![before, budgets_from.unwrap_or(&i64::MAX)],
    )?;
    let deleted = connection.query_row(
        &format!("SELECT COUNT(*) FROM requests WHERE {gone} AND route <> ?2"),
        params![before, KEPT_FOR_BUDGETS],
        |row| row.get(0),
    )?;
    connection.execute(&format!("DELETE FROM requests WHERE {gone}"), [before])?;
    connection.execute(
        "INSERT INTO requests (id, started_ms, ended_ms, calls, route, principal, user_label,
                               provider, outcome, details)
         SELECT id, started_ms, ended_ms, 0, ?1, principal, user_label, provider, 'completed',
                json_object('charged', json_object('cost', cost, 'currency', currency,
                    'tokens', tokens, 'images', images, 'requests', requests))
         FROM temp.kept",
        [KEPT_FOR_BUDGETS],
    )?;
    connection.execute_batch("DROP TABLE temp.kept;")?;
    Ok(deleted)
}

/// The `route` of a row that stands for a day's requests.
const DAILY_TOTAL: &str = "daily total";

/// How many records one step makes into totals. Whoever asks the ledger
/// something waits for no more than a step, some tenths of a second at most.
const STEP: i64 = 1_000;

/// What is folded, and when.
pub(super) struct Folding {
    /// The setting that holds how far it is done.
    done_to: &'static str,
    /// How many days stay as they are.
    after_days: u64,
    /// Also forget the app and the group. Callers choose those freely, so a
    /// caller that makes up a new one for each request would otherwise keep
    /// the ledger growing with its requests.
    without_labels: bool,
}

/// Longer than a month, so all that an owner compares month by month still
/// has its requests one by one; and than any period of a cap, which goes by
/// app and group. Then a year of days, and a month to compare it with.
pub(super) const FOLDINGS: [Folding; 2] = [
    Folding {
        done_to: "daily_totals_to",
        after_days: 35,
        without_labels: false,
    },
    Folding {
        done_to: "labels_dropped_to",
        after_days: 400,
        without_labels: true,
    },
];

impl Folding {
    /// Make some of the next day's finished records into totals, one for each
    /// kind of request in it. Whether there were any.
    ///
    /// `newest` is when the time to look back from is, and `budget_starts` are
    /// when the budgets' periods began: a day in which one begins is split
    /// there, so that every budget counts what it did.
    pub(super) fn fold_next(
        &self,
        connection: &mut Connection,
        newest: DateTime<Local>,
        budget_starts: &[i64],
    ) -> rusqlite::Result<bool> {
        let Some(last) = newest
            .date_naive()
            .checked_sub_days(Days::new(self.after_days))
        else {
            return Ok(false);
        };
        let before = start_of(last).timestamp_millis();
        let transaction = connection.transaction()?;
        // Where it got to is no use when it is later than this: a clock was
        // wrong then. Folding totals again changes nothing.
        let next: Option<i64> = transaction.query_row(
            "SELECT MIN(started_ms) FROM requests
             WHERE started_ms < ?1 AND ended_ms IS NOT NULL AND started_ms >= COALESCE(
                 (SELECT CAST(value AS INTEGER) FROM settings
                  WHERE name = ?2 AND CAST(value AS INTEGER) <= ?1), ?3)",
            params![before, self.done_to, i64::MIN],
            |row| row.get(0),
        )?;
        let Some(from) = next else {
            return Ok(false);
        };
        let day = DateTime::from_timestamp_millis(from)
            .map(|time| time.with_timezone(&Local).date_naive());
        let day_start = day.map_or(from, |day| start_of(day).timestamp_millis());
        let day_end = day
            .and_then(|day| day.succ_opt())
            .map_or(before, |day| start_of(day).timestamp_millis())
            .clamp(from + 1, before);
        let last_of_step: Option<i64> = transaction
            .query_row(
                "SELECT started_ms FROM requests
                 WHERE started_ms >= ?1 AND started_ms < ?2 AND ended_ms IS NOT NULL
                 ORDER BY started_ms LIMIT 1 OFFSET ?3",
                params![from, day_end, STEP - 1],
                |row| row.get(0),
            )
            .optional()?;
        let to = last_of_step.map_or(day_end, |last| last + 1);
        // With the totals of the day's earlier steps. A caller that names a
        // new app for each request leaves more of those than a step can take.
        transaction.execute_batch(
            "DROP TABLE IF EXISTS temp.step;
             CREATE TEMP TABLE step (id INTEGER PRIMARY KEY);",
        )?;
        transaction.execute(
            "INSERT INTO temp.step
             SELECT id FROM requests
             WHERE started_ms >= ?1 AND started_ms < ?2 AND ended_ms IS NOT NULL AND route <> ?3
             UNION
             SELECT id FROM (
                 SELECT id FROM requests
                 WHERE started_ms >= ?4 AND started_ms < ?1 AND ended_ms IS NOT NULL
                       AND route = ?5
                 ORDER BY started_ms DESC LIMIT ?6)",
            params![from, to, KEPT_FOR_BUDGETS, day_start, DAILY_TOTAL, STEP],
        )?;
        self.fold(&transaction, budget_starts)?;
        transaction.execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![self.done_to, to.to_string()],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Make the records of `temp.step` into totals.
    fn fold(&self, connection: &Connection, budget_starts: &[i64]) -> rusqlite::Result<()> {
        let detail = |path: &str| format!("json_extract(details, '$.{path}')");
        let labels = if self.without_labels {
            ""
        } else {
            "app_label, group_label, "
        };
        // Callers choose how much a request reserves. Once it is given back,
        // nothing asks for it.
        connection.execute(
            "UPDATE requests SET details = json_remove(details, '$.reserved')
             WHERE id IN (SELECT id FROM temp.step)
                   AND json_extract(details, '$.settlement') = 'released'",
            [],
        )?;
        // Requests that differ in anything a report, a connector's totals or
        // a budget tells apart stay apart. So do those with and without a
        // figure: a sum of both would hide that some are not known.
        let mut kind = format!(
            "{DAY}, principal, user_label, {labels}connector_enrolment, connector_session, model,
             execution_location, provider, operation, outcome, code,
             EXISTS (SELECT 1 FROM usage WHERE request = requests.id)"
        );
        for part in [
            "carried_over",
            "settlement",
            "refused_with",
            "overrun",
            "asked_for",
            "cost.source",
            "cost.unit",
            "cost.prices.origin",
            "reserved.currency",
            "charged.currency",
        ] {
            kind.push_str(&format!(", {}", detail(part)));
        }
        for part in [
            "charged",
            "reserved.cost",
            "reserved.tokens",
            "reserved.images",
            "charged.cost",
            "charged.tokens",
            "charged.images",
            "cost.amount",
        ] {
            kind.push_str(&format!(", {} IS NULL", detail(part)));
        }
        // Nothing is nothing in any currency.
        kind.push_str(&format!(", {} = 0", detail("charged.cost")));
        kind.push_str(&format!(", {}", part_of_day(connection, budget_starts)?));
        let parts = summable(&[
            "charged.cost",
            "charged.tokens",
            "charged.images",
            "reserved.cost",
            "reserved.tokens",
            "reserved.images",
            "cost.amount",
        ]);
        connection.execute_batch(
            "DROP TABLE IF EXISTS temp.folded; DROP TABLE IF EXISTS temp.totals;
             DROP TABLE IF EXISTS temp.used;
             CREATE TEMP TABLE folded (id INTEGER PRIMARY KEY, total INTEGER NOT NULL);",
        )?;
        connection.execute(
            &format!(
                "INSERT INTO temp.folded
                 SELECT id, MIN(id) OVER (PARTITION BY first, part) FROM (
                     SELECT id, MIN(id) OVER kind AS first, {parts} AS part
                     FROM temp.step CROSS JOIN requests USING (id)
                     WINDOW kind AS (PARTITION BY {kind}), {RUNNING}
                 )"
            ),
            [],
        )?;
        let sum = |part: &str| format!("SUM({})", detail(part));
        let charge = |name: &str| {
            format!(
                "json_object('cost', {}, 'currency', {}, 'tokens', {}, 'images', {}, 'requests', {})",
                sum(&format!("{name}.cost")),
                detail(&format!("{name}.currency")),
                sum(&format!("{name}.tokens")),
                sum(&format!("{name}.images")),
                sum(&format!("{name}.requests")),
            )
        };
        // `CROSS JOIN` reads only the folded records; the planner alone would
        // go through the whole ledger for each day. `json_patch` leaves out
        // what is null. The other columns are the same in all of a kind.
        connection.execute_batch(&format!(
            "CREATE TEMP TABLE totals AS
             SELECT total AS id, MIN(started_ms) AS started_ms, MAX(ended_ms) AS ended_ms,
                    SUM(calls) AS calls, principal, user_label, {labels}connector_enrolment,
                    connector_session, model, execution_location, provider, operation, outcome,
                    code,
                    json_patch('{{}}', json_object(
                        'carried_over', json(IIF({carried_over}, 'true', NULL)),
                        'reserved', json(IIF({reserved} IS NULL, NULL, {reserved_sum})),
                        'charged', json(IIF({charged} IS NULL, NULL, {charged_sum})),
                        'settlement', {settlement},
                        'refused_with', {refused_with},
                        'asked_for', {asked_for},
                        'cost', json(IIF({cost} IS NULL, NULL, json_object(
                            'amount', {amount}, 'unit', {unit}, 'source', {source},
                            'prices', json(IIF({origin} IS NULL, NULL, json_object(
                                'origin', {origin}, 'observed_at', MAX({observed_at}))))))),
                        'overrun', json(IIF({overrun}, 'true', NULL)))) AS details
             FROM temp.folded CROSS JOIN requests USING (id) GROUP BY total;
             CREATE TEMP TABLE used AS
             SELECT total AS request, unit, SUM(amount) AS amount
             FROM temp.folded CROSS JOIN usage ON request = id GROUP BY total, unit;
             DELETE FROM requests WHERE id IN (SELECT id FROM temp.folded);
             INSERT INTO requests (id, started_ms, ended_ms, calls, route, principal, user_label,
                 {labels}connector_enrolment, connector_session, model, execution_location,
                 provider, operation, outcome, code, details)
             SELECT id, started_ms, ended_ms, calls, '{DAILY_TOTAL}', principal, user_label,
                 {labels}connector_enrolment, connector_session, model, execution_location,
                 provider, operation, outcome, code, details FROM temp.totals;
             INSERT INTO usage (request, unit, amount) SELECT request, unit, amount FROM temp.used;
             DROP TABLE temp.folded; DROP TABLE temp.totals; DROP TABLE temp.used;
             DROP TABLE temp.step;",
            carried_over = detail("carried_over"),
            reserved = detail("reserved"),
            reserved_sum = charge("reserved"),
            charged = detail("charged"),
            charged_sum = charge("charged"),
            settlement = detail("settlement"),
            refused_with = detail("refused_with"),
            asked_for = detail("asked_for"),
            cost = detail("cost"),
            amount = sum("cost.amount"),
            unit = detail("cost.unit"),
            source = detail("cost.source"),
            origin = detail("cost.prices.origin"),
            observed_at = detail("cost.prices.observed_at"),
            overrun = detail("overrun"),
        ))
    }
}
