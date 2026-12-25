use super::*;
use std::time::Duration;
use tempfile::TempDir;

const INDEX_0_8_0: &str = include_str!("../schema_identity/index_0_8_0.sql");

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

/// The resolved path: a link above the file is refused too, and the
/// temporary folder is behind one on macOS.
fn folder(temp: &TempDir) -> std::path::PathBuf {
    temp.path().canonicalize().unwrap()
}

fn add(conn: &Connection, id: &str, name: &str) {
    conn.execute(
        "INSERT INTO models (id, path, cleaned_name, official_name, model_type, tags_json, \
         hashes_json, metadata_json, updated_at) \
         VALUES (?1, '/elsewhere/' || ?1, ?1, ?2, 'llm', '[]', '{}', '{}', '2026-01-01')",
        rusqlite::params![id, name],
    )
    .unwrap();
}

/// An index this build made, closed cleanly, with one model.
fn index(temp: &TempDir) -> std::path::PathBuf {
    let path = folder(temp).join("models.db");
    drop(ModelIndex::new(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    add(&conn, "llm/acme/tiny", "Tiny");
    conn.close().unwrap();
    path
}

fn change(path: &Path, sql: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(sql).unwrap();
    conn.close().unwrap();
}

fn read(path: &Path) -> std::result::Result<Vec<String>, FoundIndexProblem> {
    read_found_index(path, FoundIndexAccess::InPlace, soon())
        .map(|models| {
            models
                .into_iter()
                .map(|model| model.map_or_else(|reason| reason, |model| model.id))
                .collect()
        })
        .map_err(|error| error.problem)
}

fn names(temp: &TempDir) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_current_index_is_read_in_place_and_stays_as_it_was() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    // Bytes 18 and 19 say the file uses write-ahead logging, for which a
    // plain read-only open makes `-wal` and `-shm` files.
    let before = std::fs::read(&path).unwrap();
    assert_eq!(&before[18..20], [2, 2]);

    let models = read_found_index(&path, FoundIndexAccess::InPlace, soon()).unwrap();

    assert_eq!(
        models,
        [Ok(FoundIndexModel {
            id: "llm/acme/tiny".into(),
            official_name: Some("Tiny".into()),
            model_type: Some("llm".into()),
        })]
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(names(&temp), ["models.db"]);
}

#[test]
fn an_index_0_8_0_left_is_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = folder(&temp).join("models.db");
    change(&path, INDEX_0_8_0);
    let conn = Connection::open(&path).unwrap();
    add(&conn, "llm/acme/old", "Old");
    conn.close().unwrap();
    assert_eq!(read(&path).unwrap(), ["llm/acme/old"]);
}

#[test]
fn a_path_cannot_end_the_uri_or_add_parameters() {
    let temp = tempfile::tempdir().unwrap();
    // `?` is not a file name character on Windows.
    let odd = if cfg!(windows) {
        "a#b%41 &mode=rwc é"
    } else {
        "a?mode=rwc&immutable=0#b%41 é"
    };
    let odd_folder = folder(&temp).join(odd);
    std::fs::create_dir(&odd_folder).unwrap();
    let path = odd_folder.join("models.db");
    std::fs::rename(index(&temp), &path).unwrap();
    assert_eq!(read(&path).unwrap(), ["llm/acme/tiny"]);
    assert_eq!(names(&temp), [odd]);
}

#[test]
fn objects_pumas_does_not_make_are_refused() {
    let hostile = [
        ("view", "CREATE VIEW extra AS SELECT load_extension('x')"),
        (
            "table replaced by a view",
            "DROP TABLE models; CREATE VIEW models AS SELECT 1 AS id",
        ),
        (
            "trigger",
            "CREATE TRIGGER extra AFTER INSERT ON models BEGIN SELECT 1; END",
        ),
        (
            "own trigger with other code",
            "DROP TRIGGER model_search_ai; CREATE TRIGGER model_search_ai AFTER INSERT ON models \
             BEGIN SELECT 1; END",
        ),
        ("table", "CREATE TABLE extra (id TEXT)"),
        (
            "virtual table",
            "CREATE VIRTUAL TABLE extra USING fts5(text)",
        ),
        (
            "own table as a virtual one",
            "DROP TABLE model_dependency_bindings; \
             CREATE VIRTUAL TABLE model_dependency_bindings USING rtree(id, a, b)",
        ),
        ("index", "CREATE INDEX extra ON models (abs(length(id)))"),
        (
            "generated column",
            "ALTER TABLE models ADD COLUMN extra AS (upper(id))",
        ),
        ("column", "ALTER TABLE models ADD COLUMN extra TEXT"),
    ];
    for (what, sql) in hostile {
        let temp = tempfile::tempdir().unwrap();
        let path = index(&temp);
        change(&path, &format!("PRAGMA foreign_keys=OFF; {sql};"));
        assert_eq!(
            read(&path).unwrap_err(),
            FoundIndexProblem::UnknownSchema,
            "{what}"
        );
        assert_eq!(names(&temp), ["models.db"], "{what}");
    }
}

#[test]
fn versions_are_told_apart() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    change(&path, "PRAGMA user_version = 99; CREATE TABLE later (id)");
    let error = read_found_index(&path, FoundIndexAccess::InPlace, soon()).unwrap_err();
    // The version is checked first: its schema is newer, not foreign.
    assert_eq!(error.problem, FoundIndexProblem::NewerVersion);
    assert!(error.reason.contains("Update Pumas"), "{}", error.reason);
    change(&path, "PRAGMA user_version = -1");
    assert_eq!(read(&path).unwrap_err(), FoundIndexProblem::UnknownSchema);
}

#[test]
fn damage_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"not a database, but long enough to look").unwrap();
    assert_eq!(read(&path).unwrap_err(), FoundIndexProblem::Damaged);
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    assert_eq!(read(&path).unwrap_err(), FoundIndexProblem::Damaged);
    // Every page after the schema's first one filled with noise.
    let mut noise = whole.clone();
    noise[4096..].fill(0xa5);
    std::fs::write(&path, &noise).unwrap();
    assert_eq!(read(&path).unwrap_err(), FoundIndexProblem::Damaged);
}

#[test]
fn a_row_that_cannot_be_used_leaves_the_others() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    let conn = Connection::open(&path).unwrap();
    add(&conn, &"x".repeat(5000), "Long");
    add(&conn, "llm/acme/long-name", &"n".repeat(20_000));
    conn.close().unwrap();
    let models = read_found_index(&path, FoundIndexAccess::InPlace, soon()).unwrap();
    assert_eq!(models.iter().filter(|model| model.is_err()).count(), 1);
    let long = models
        .iter()
        .flatten()
        .find(|model| model.id == "llm/acme/long-name")
        .unwrap();
    assert_eq!(long.official_name, None);
    assert!(models
        .iter()
        .flatten()
        .any(|model| model.id == "llm/acme/tiny"));
}

#[test]
fn a_read_past_its_time_limit_stops() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    let mut conn = Connection::open(&path).unwrap();
    let batch = conn.transaction().unwrap();
    for number in 0..20_000 {
        add(&batch, &format!("llm/acme/m{number}"), "Many");
    }
    batch.commit().unwrap();
    conn.close().unwrap();
    let error = read_found_index(&path, FoundIndexAccess::InPlace, Instant::now()).unwrap_err();
    assert_eq!(error.problem, FoundIndexProblem::TimedOut);
}

/// One call of this uses about 1.4 GB, and one of `SLOW` runs for minutes.
fn huge() -> String {
    format!(
        "length(max({}))",
        vec!["hex(zeroblob(8000000))"; 60].join(",")
    )
}
const SLOW: &str = "instr(hex(zeroblob(4000000)), hex(zeroblob(1999999)) || 'x')";

/// SQLite cannot stop within a function, so SQL kept in the file must not
/// run at all, wherever it is.
#[test]
fn sql_kept_in_the_file_never_runs() {
    for code in [huge(), SLOW.to_string()] {
        // A table that is not read. Its column is swapped after the row is
        // there, because adding a row runs the SQL too.
        let temp = tempfile::tempdir().unwrap();
        let path = index(&temp);
        change(
            &path,
            &format!(
                "PRAGMA foreign_keys=OFF; DROP TABLE model_dependency_bindings; \
                 CREATE TABLE model_dependency_bindings (a, b TEXT AS (1)); \
                 INSERT INTO model_dependency_bindings (a) VALUES (1); \
                 PRAGMA writable_schema=ON; UPDATE sqlite_schema \
                 SET sql = replace(sql, 'AS (1)', 'AS ({})') \
                 WHERE name = 'model_dependency_bindings'; PRAGMA writable_schema=OFF;",
                code.replace('\'', "''")
            ),
        );
        let start = Instant::now();
        assert_eq!(read(&path).unwrap(), ["llm/acme/tiny"]);
        assert!(start.elapsed() < Duration::from_secs(2));

        // A column check of the table that is.
        let temp = tempfile::tempdir().unwrap();
        let path = index(&temp);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA writable_schema=ON; UPDATE sqlite_schema \
             SET sql = replace(sql, 'id TEXT PRIMARY KEY', 'id TEXT PRIMARY KEY CHECK ({})') \
             WHERE name = 'models'; PRAGMA writable_schema=OFF;",
            code.replace('\'', "''")
        ))
        .unwrap();
        conn.close().unwrap();
        let start = Instant::now();
        assert_eq!(read(&path).unwrap(), ["llm/acme/tiny"]);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

/// The table and name beside an index's SQL are only text in the file.
#[test]
fn an_index_that_hides_which_table_it_is_of_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    let conn = Connection::open(&path).unwrap();
    let (name, table): (String, String) = conn
        .query_row(
            "SELECT name, tbl_name FROM sqlite_schema \
             WHERE type = 'index' AND tbl_name <> 'models' AND sql IS NOT NULL LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    conn.execute_batch(&format!(
        "DROP INDEX {name}; CREATE INDEX extra ON models (abs(length(id))); \
         PRAGMA writable_schema=ON; UPDATE sqlite_schema \
         SET name = '{name}', tbl_name = '{table}' WHERE name = 'extra'; \
         PRAGMA writable_schema=OFF;"
    ))
    .unwrap();
    conn.close().unwrap();
    assert!(matches!(
        read(&path).unwrap_err(),
        FoundIndexProblem::UnknownSchema | FoundIndexProblem::Damaged
    ));
}

/// SQLite reads these tables while it loads the schema, before any query.
#[test]
fn statistics_tables_are_refused_before_sqlite_reads_them() {
    for table in ["sqlite_stat1", "sqlite_stat4"] {
        for code in [huge(), SLOW.to_string()] {
            let temp = tempfile::tempdir().unwrap();
            let path = index(&temp);
            change(&path, "ANALYZE");
            change(
                &path,
                &format!(
                    "PRAGMA writable_schema=ON; DELETE FROM sqlite_schema WHERE name = '{table}'; \
                     INSERT INTO sqlite_schema \
                     SELECT type, '{table}', '{table}', rootpage, \
                     'CREATE TABLE {table}(tbl, idx, stat AS ({}))' \
                     FROM sqlite_schema WHERE name = 'models'; PRAGMA writable_schema=OFF;",
                    code.replace('\'', "''")
                ),
            );
            let start = Instant::now();
            assert_eq!(read(&path).unwrap_err(), FoundIndexProblem::UnknownSchema);
            assert!(start.elapsed() < Duration::from_secs(2), "{table}");
        }
    }
}

#[test]
fn a_schema_too_large_to_be_pumas_s_is_refused_before_sqlite_reads_it() {
    let temp = tempfile::tempdir().unwrap();
    let long = index(&temp);
    change(
        &long,
        &format!(
            "PRAGMA foreign_keys=OFF; DROP TABLE model_dependency_bindings; \
             CREATE TABLE model_dependency_bindings (a DEFAULT '{}')",
            "x".repeat(100_000)
        ),
    );
    assert_eq!(read(&long).unwrap_err(), FoundIndexProblem::UnknownSchema);

    let temp = tempfile::tempdir().unwrap();
    let many = index(&temp);
    let tables: String = (0..5000)
        .map(|number| format!("CREATE TABLE t{number} (a);"))
        .collect();
    change(&many, &format!("BEGIN; {tables} COMMIT;"));
    assert_eq!(read(&many).unwrap_err(), FoundIndexProblem::UnknownSchema);
}

/// The reader and SQLite agree on every row, also with small pages, where
/// the schema fills many of them and long statements overflow.
#[test]
fn schema_rows_are_what_sqlite_reads() {
    for page_size in [512, 1024, 4096, 65_536] {
        let temp = tempfile::tempdir().unwrap();
        let path = index(&temp);
        change(
            &path,
            &format!(
                "PRAGMA journal_mode=DELETE; PRAGMA page_size={page_size}; VACUUM; \
                 PRAGMA user_version = 1;"
            ),
        );
        let conn = Connection::open(&path).unwrap();
        let expected: Vec<(String, String, String, Option<String>)> = conn
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY 1, 2")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        conn.close().unwrap();
        let schema = read_rows(&path, expected.len()).unwrap();
        assert_eq!((schema.user_version, schema.utf8), (1, true));
        let mut rows: Vec<_> = schema
            .rows
            .into_iter()
            .map(|row| (row.kind, row.name, row.table, row.sql))
            .collect();
        rows.sort();
        assert_eq!(rows, expected, "{page_size}");
    }
}

/// Damage anywhere on the first pages gives an answer, never a panic or an
/// endless walk.
#[test]
fn damaged_schema_pages_are_survived() {
    let temp = tempfile::tempdir().unwrap();
    let path = index(&temp);
    let whole = std::fs::read(&path).unwrap();
    let limits = Limits {
        newest_version: i64::MAX,
        rows: 200,
        row_bytes: 65_536,
    };
    for at in 0..8192.min(whole.len()) {
        for value in [0, 1, 0x7f, 0xff] {
            let mut damaged = whole.clone();
            damaged[at] = value;
            let _ = read_schema(&mut std::io::Cursor::new(damaged), &limits);
        }
    }
}

/// The folder for private copies is this computer's own (`/var` on macOS is
/// a link).
#[cfg(unix)]
#[test]
fn a_private_copy_may_be_behind_a_link() {
    let temp = tempfile::tempdir().unwrap();
    let real = folder(&temp).join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::rename(index(&temp), real.join("models.db")).unwrap();
    let link = folder(&temp).join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let path = link.join("models.db");
    let models = read_found_index(&path, FoundIndexAccess::PrivateCopy, soon()).unwrap();
    assert_eq!(models.len(), 1);
    // On its drive, the same link is refused.
    assert!(read(&path).is_err());
}
