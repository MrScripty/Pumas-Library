//! Several records made one.

use rusqlite::{params, Connection};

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
    // Figures an answer stated can be too large to add up. Those records keep
    // a row each.
    let fits: Vec<String> = ["cost", "tokens", "images"]
        .iter()
        .map(|part| format!("TOTAL(json_extract(details, '$.charged.{part}')) OVER kind < 9e18"))
        .collect();
    let fits = fits.join(" AND ");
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
                 SELECT *, IIF({fits}, 0, id) AS alone,
                        date(started_ms / 1000, 'unixepoch', 'localtime') AS day
                 FROM requests
                 WHERE {gone} AND started_ms >= ?2
                       AND json_extract(details, '$.charged.requests') > 0
                 WINDOW kind AS (
                     PARTITION BY date(started_ms / 1000, 'unixepoch', 'localtime'),
                                  principal, user_label, provider,
                                  json_extract(details, '$.charged.currency'), {part}
                 )
             )
             GROUP BY day, principal, user_label, provider, currency, alone, {part}"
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
