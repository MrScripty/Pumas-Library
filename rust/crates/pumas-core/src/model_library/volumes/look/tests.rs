use super::super::found_test_fixture::*;
use super::super::mounts::{Mount, MountKind};
use super::*;
use std::time::Duration;

const VOLUME: &str = "816c25f1-85f6-4eca-9200-aabbd4cb16bb";

fn look_with(drive: &Drive, mounts: &MountList) -> DriveLook {
    let scratch = tempfile::tempdir().unwrap();
    let before = drive.snapshot();
    let look = Look {
        mounts,
        scratch: scratch.path(),
        asked: true,
        deadline: Deadline(Instant::now() + Duration::from_secs(60)),
    }
    .at_drive(&drive.top);
    // Every look, also at a hostile drive, leaves each name, byte and
    // modification time as it was, and no copy behind.
    assert_eq!(drive.snapshot(), before);
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
    look
}

fn look(drive: &Drive) -> DriveLook {
    look_with(drive, &drive.mounts())
}

fn only(drive: &Drive) -> Sighting {
    let mut look = look(drive);
    assert_eq!(look.problem, None);
    assert_eq!(look.sightings.len(), 1, "{:?}", look.sightings);
    look.sightings.remove(0)
}

fn refusal(drive: &Drive) -> FoundVolumeCode {
    only(drive).contents.unwrap_err().code
}

fn pointer(path: &str) -> VolumeMarker {
    VolumeMarker {
        library_path: Some(path.into()),
        ..marker(VOLUME)
    }
}

/// A library with one model, at the top of a drive.
fn library_drive() -> Drive {
    let drive = Drive::new();
    library(&drive.top.join("models"), &["llm/acme/tiny"]);
    mark(&drive.top, &pointer("models"));
    drive
}

fn change_index(drive: &Drive, sql: &str) {
    let conn = rusqlite::Connection::open(drive.top.join("models/models.db")).unwrap();
    conn.execute_batch(sql).unwrap();
    conn.close().unwrap();
}

#[test]
fn a_library_is_found_through_the_marker_at_the_top() {
    let drive = Drive::new();
    let deep = "software/pumas/shared-resources/models";
    library(&drive.top.join(deep), &["llm/acme/tiny", "vision/acme/b"]);
    mark(&drive.top, &pointer(deep));

    let found = only(&drive);

    assert_eq!(found.kind, Some(FoundVolumeKind::Library));
    assert_eq!(found.root.path, drive.top.join(deep));
    let contents = found.contents.unwrap();
    assert_eq!(contents.left_out, []);
    let ids: Vec<&str> = contents
        .models
        .iter()
        .map(|m| m.model_id.as_str())
        .collect();
    assert_eq!(ids, ["llm/acme/tiny", "vision/acme/b"]);
    assert_eq!(contents.models[0].name, "Tiny");
    assert_eq!(contents.models[0].payload_bytes, 11);
    // The paths the index records are ignored: its row says `/etc`.
    assert_eq!(
        contents.models[0].files,
        [FoundModelFile {
            path: "tiny.gguf".into(),
            size_bytes: Some(11),
            state: FoundModelFileState::Present,
        }]
    );
}

#[test]
fn a_v0_9_0_volume_in_a_folder_shows_what_its_records_say() {
    let drive = Drive::new();
    placed_volume(&drive.top.join("Pumas"), VOLUME, "llm/acme/tiny");

    let found = only(&drive);

    assert_eq!(found.kind, Some(FoundVolumeKind::PlacedFiles));
    assert_eq!(found.marked.path, drive.top.join("Pumas"));
    let contents = found.contents.unwrap();
    assert_eq!(contents.left_out, []);
    let model = &contents.models[0];
    assert_eq!(model.model_id, "llm/acme/tiny");
    let files: Vec<_> = model
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size_bytes, file.state))
        .collect();
    assert_eq!(
        files,
        [
            ("tiny.gguf", Some(11), FoundModelFileState::Present),
            (
                "text_encoder/a.safetensors",
                Some(5),
                FoundModelFileState::DifferentSize
            ),
            ("gone.bin", Some(3), FoundModelFileState::Missing),
        ]
    );
    assert_eq!(model.payload_bytes, 16);
}

#[test]
fn a_volume_with_its_own_library_is_a_library() {
    let drive = Drive::new();
    library(&drive.top.join(".pumas-volume/library"), &["llm/acme/tiny"]);
    mark(&drive.top, &marker(VOLUME));
    let found = only(&drive);
    assert_eq!(found.kind, Some(FoundVolumeKind::Library));
    assert_eq!(found.contents.unwrap().models.len(), 1);
}

#[test]
fn folders_deeper_than_one_level_are_not_searched() {
    let drive = Drive::new();
    placed_volume(&drive.top.join("a/b"), VOLUME, "llm/acme/tiny");
    std::fs::write(drive.top.join("file"), b"").unwrap();
    assert!(look(&drive).sightings.is_empty());
}

#[test]
fn other_mounts_below_the_drive_are_not_touched() {
    let drive = Drive::new();
    placed_volume(&drive.top.join("share"), VOLUME, "llm/acme/tiny");
    library(&drive.top.join("nas/models"), &["llm/acme/tiny"]);
    mark(&drive.top, &pointer("nas/models"));
    let below = |name: &str| Mount {
        point: drive.top.join(name),
        kind: MountKind::Untouchable,
        token: name.into(),
    };
    let mounts = MountList::new(vec![drive_at(&drive.top), below("share"), below("nas")]);

    let found = look_with(&drive, &mounts);

    assert_eq!(found.sightings.len(), 1);
    assert_eq!(
        found.sightings[0].contents.as_ref().unwrap_err().code,
        FoundVolumeCode::UnsafePath
    );
}

#[test]
fn a_marker_cannot_lead_out_of_its_drive() {
    let outside = tempfile::tempdir().unwrap();
    library(&outside.path().join("models"), &["llm/acme/tiny"]);
    let absolute = outside.path().join("models").display().to_string();
    for path in [
        "../models",
        "a/../../models",
        "/etc",
        absolute.as_str(),
        "",
        "a//b",
        "./a",
        "a/.",
        "a\\..\\b",
        "a\u{0}b",
        "a\u{202e}b",
    ] {
        let drive = Drive::new();
        std::fs::create_dir_all(drive.top.join("a")).unwrap();
        mark(&drive.top, &pointer(path));
        assert_eq!(refusal(&drive), FoundVolumeCode::UnsafePath, "{path:?}");
    }
}

#[test]
fn a_marker_that_points_to_nothing_or_marks_nothing_says_so() {
    let drive = Drive::new();
    mark(&drive.top, &pointer("models"));
    assert_eq!(refusal(&drive), FoundVolumeCode::LibraryMissing);
    std::fs::create_dir(drive.top.join("models")).unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::LibraryMissing);
    mark(&drive.top, &marker(VOLUME));
    assert_eq!(refusal(&drive), FoundVolumeCode::Empty);
}

#[test]
fn damaged_foreign_and_oversized_markers_are_refused() {
    let large = format!(
        r#"{{"volume_id":"{VOLUME}","pad":"{}"}}"#,
        "x".repeat(70_000)
    );
    for (text, code) in [
        ("{", FoundVolumeCode::MarkerDamaged),
        ("[1]", FoundVolumeCode::MarkerDamaged),
        (r#"{"volume_id":"../x"}"#, FoundVolumeCode::MarkerDamaged),
        (large.as_str(), FoundVolumeCode::TooLarge),
    ] {
        let drive = Drive::new();
        std::fs::create_dir(drive.top.join(VOLUME_STATE_DIR)).unwrap();
        std::fs::write(marker_path(&drive.top), text).unwrap();
        assert_eq!(refusal(&drive), code);
    }
}

/// An empty marker is a place taken for one, unless there are files that it
/// should say something about.
#[test]
fn an_empty_marker_is_offered_only_with_files_beside_it() {
    let drive = Drive::new();
    let state = drive.top.join(VOLUME_STATE_DIR);
    std::fs::create_dir(&state).unwrap();
    std::fs::write(marker_path(&drive.top), "").unwrap();
    assert_eq!(look(&drive).sightings, []);
    std::fs::create_dir(state.join(PAYLOADS_DIR)).unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::MarkerDamaged);
}

#[test]
fn hostile_databases_are_refused_and_never_run() {
    for (sql, code) in [
        (
            "CREATE TRIGGER extra AFTER INSERT ON models BEGIN SELECT 1; END",
            FoundVolumeCode::UnknownSchema,
        ),
        ("CREATE TABLE extra (a)", FoundVolumeCode::UnknownSchema),
        ("PRAGMA user_version = 99", FoundVolumeCode::NewerVersion),
    ] {
        let drive = library_drive();
        change_index(&drive, sql);
        assert_eq!(refusal(&drive), code);
    }
    let drive = library_drive();
    std::fs::write(drive.top.join("models/models.db"), vec![7_u8; 8192]).unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::DatabaseDamaged);
    std::fs::write(drive.top.join("models/models.db"), b"").unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::DatabaseDamaged);
}

#[test]
fn a_model_with_a_hostile_id_is_left_out_and_the_rest_are_listed() {
    let drive = library_drive();
    let conn = rusqlite::Connection::open(drive.top.join("models/models.db")).unwrap();
    for id in ["../../outside", "/etc", "llm/../../x", "llm\\x", ""] {
        list_model(&conn, id);
    }
    conn.close().unwrap();
    let contents = only(&drive).contents.unwrap();
    assert_eq!(contents.models.len(), 1);
    assert_eq!(contents.left_out.len(), 5);
    assert!(contents
        .left_out
        .iter()
        .all(|left| left.code == FoundVolumeCode::UnsafePath));
}

#[test]
fn hostile_payload_records_are_left_out() {
    let file = |path: &'static str| vec![(path, 1_u64)];
    for (volume, model, files, code) in [
        (VOLUME, "../x", vec![], FoundVolumeCode::UnsafePath),
        (
            VOLUME,
            "llm/a/b",
            file("../../x"),
            FoundVolumeCode::UnsafePath,
        ),
        (
            VOLUME,
            "llm/a/b",
            file("/etc/passwd"),
            FoundVolumeCode::UnsafePath,
        ),
        (
            "00000000-85f6-4eca-9200-aabbd4cb16bb",
            "llm/a/b",
            vec![],
            FoundVolumeCode::MarkerDamaged,
        ),
    ] {
        let drive = Drive::new();
        let payload = placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
        write_record(&payload, volume, model, &files);
        let contents = only(&drive).contents.unwrap();
        assert!(contents.models.is_empty());
        assert_eq!(contents.left_out[0].code, code, "{model} {files:?}");
    }

    let drive = Drive::new();
    let payload = placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    let record = std::fs::File::create(payload.join(PAYLOAD_RECORD)).unwrap();
    record.set_len(MAX_RECORD_BYTES + 1).unwrap();
    drop(record);
    std::fs::create_dir(payload.with_file_name("not-a-payload")).unwrap();
    let left_out = only(&drive).contents.unwrap().left_out;
    let codes: Vec<_> = left_out.iter().map(|left| left.code).collect();
    assert_eq!(
        codes,
        [FoundVolumeCode::TooLarge, FoundVolumeCode::MarkerDamaged]
    );
}

/// A download to a volume has no record there before it is whole.
#[test]
fn an_unfinished_download_is_not_called_damaged() {
    let drive = Drive::new();
    let payload = placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    std::fs::remove_file(payload.join(PAYLOAD_RECORD)).unwrap();
    let left_out = only(&drive).contents.unwrap().left_out;
    assert_eq!(left_out[0].code, FoundVolumeCode::Empty);
    assert!(left_out[0].reason.contains("not finished"));
}

/// The `-wal` a stopped Pumas left holds its last changes. It is applied to
/// a private copy, and the drive keeps both files as they were.
#[test]
fn an_index_left_open_is_read_from_a_private_copy() {
    let drive = library_drive();
    let index = drive.top.join("models/models.db");
    let live = tempfile::tempdir().unwrap();
    let working = live.path().join("models.db");
    std::fs::copy(&index, &working).unwrap();
    let conn = rusqlite::Connection::open(&working).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    list_model(&conn, "llm/acme/in-the-wal");
    // Copied while it is open, as a power loss would leave it.
    std::fs::copy(&working, &index).unwrap();
    std::fs::copy(
        live.path().join("models.db-wal"),
        drive.top.join("models/models.db-wal"),
    )
    .unwrap();
    drop(conn);

    // The search alone copies nothing, and says that the models wait.
    let searched = Look {
        mounts: &drive.mounts(),
        scratch: Path::new("/nonexistent"),
        asked: false,
        deadline: Deadline(Instant::now() + Duration::from_secs(60)),
    }
    .at_folder(&drive.top)
    .unwrap();
    assert!(searched.contents.unwrap().not_listed);

    let contents = only(&drive).contents.unwrap();

    let ids: Vec<&str> = contents
        .models
        .iter()
        .map(|m| m.model_id.as_str())
        .collect();
    assert_eq!(ids, ["llm/acme/in-the-wal", "llm/acme/tiny"]);
}

/// SQLite deletes or opens the file such a journal names.
#[test]
fn a_journal_that_names_another_file_is_refused() {
    let drive = library_drive();
    let victim = tempfile::NamedTempFile::new().unwrap();
    let name = victim.path().to_str().unwrap().as_bytes();
    let mut journal = vec![0_u8; 512];
    journal.extend_from_slice(name);
    journal.extend_from_slice(&u32::try_from(name.len()).unwrap().to_be_bytes());
    let sum: u32 = name.iter().map(|byte| u32::from(*byte)).sum();
    journal.extend_from_slice(&sum.to_be_bytes());
    journal.extend_from_slice(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]);
    std::fs::write(drive.top.join("models/models.db-journal"), journal).unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::DatabaseDamaged);
    assert!(victim.path().exists());
}

#[test]
fn a_drive_past_its_time_limit_is_given_up() {
    let drive = library_drive();
    let scratch = tempfile::tempdir().unwrap();
    let look = Look {
        mounts: &drive.mounts(),
        scratch: scratch.path(),
        asked: true,
        deadline: Deadline(Instant::now()),
    }
    .at_drive(&drive.top);
    assert_eq!(look.problem.unwrap().code, FoundVolumeCode::TimedOut);
}

#[test]
fn text_from_the_drive_cannot_hide_or_reorder_what_is_shown() {
    assert_eq!(
        shown("a\u{202e}gpj.exe\u{7}\nb"),
        "a\u{fffd}gpj.exe\u{fffd} b"
    );
    // Two names never look the same because of what cannot be seen.
    for unseen in ['\u{61c}', '\u{200b}', '\u{200d}', '\u{feff}', '\u{e0061}'] {
        assert_ne!(shown(&format!("llm/a{unseen}")), "llm/a");
        assert!(shown(&format!("llm/a{unseen}")).ends_with('\u{fffd}'));
    }
    assert!(shown(&"é".repeat(10_000)).len() <= MAX_PATH_BYTES + '…'.len_utf8());
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_not_followed() {
    use std::os::unix::fs::symlink;
    let outside = Drive::new();
    library(&outside.top.join("models"), &["llm/acme/tiny"]);
    placed_volume(&outside.top, VOLUME, "llm/acme/tiny");

    // The state folder, the marker, the library folder and the database.
    let drive = Drive::new();
    symlink(
        outside.top.join(VOLUME_STATE_DIR),
        drive.top.join(VOLUME_STATE_DIR),
    )
    .unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::UnsafeLink);

    let drive = Drive::new();
    std::fs::create_dir(drive.top.join(VOLUME_STATE_DIR)).unwrap();
    symlink(marker_path(&outside.top), marker_path(&drive.top)).unwrap();
    assert_eq!(refusal(&drive), FoundVolumeCode::UnsafeLink);

    let drive = Drive::new();
    symlink(outside.top.join("models"), drive.top.join("models")).unwrap();
    mark(&drive.top, &pointer("models"));
    assert_eq!(refusal(&drive), FoundVolumeCode::UnsafeLink);

    for name in ["models.db", "models.db-wal"] {
        let drive = library_drive();
        let path = drive.top.join("models").join(name);
        let _ = std::fs::remove_file(&path);
        symlink(outside.top.join("models/models.db"), &path).unwrap();
        assert_eq!(refusal(&drive), FoundVolumeCode::UnsafeLink, "{name}");
    }

    // A folder that is a link is not a folder of this drive.
    let drive = Drive::new();
    symlink(&outside.top, drive.top.join("linked")).unwrap();
    assert!(look(&drive).sightings.is_empty());

    // Links among a model's files are named, not followed.
    let drive = library_drive();
    let model = drive.top.join("models/llm/acme/tiny");
    symlink("/etc/passwd", model.join("secret.gguf")).unwrap();
    symlink(
        format!("/media/me/Second/.pumas-volume/payloads/{PAYLOAD}/big.gguf"),
        model.join("big.gguf"),
    )
    .unwrap();
    let contents = only(&drive).contents.unwrap();
    let states: Vec<_> = contents.models[0]
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size_bytes, file.state))
        .collect();
    assert_eq!(
        states,
        [
            ("big.gguf", None, FoundModelFileState::OnAnotherDrive),
            ("secret.gguf", None, FoundModelFileState::LinkNotFollowed),
            ("tiny.gguf", Some(11), FoundModelFileState::Present),
        ]
    );
    assert_eq!(contents.models[0].payload_bytes, 11);

    // A pipe at the marker's name must not make the look wait.
    let drive = Drive::new();
    std::fs::create_dir(drive.top.join(VOLUME_STATE_DIR)).unwrap();
    nix::unistd::mkfifo(&marker_path(&drive.top), nix::sys::stat::Mode::S_IRUSR).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let found = Look {
        mounts: &drive.mounts(),
        scratch: scratch.path(),
        asked: true,
        deadline: Deadline(Instant::now() + Duration::from_secs(60)),
    }
    .at_folder(&drive.top)
    .unwrap();
    assert_eq!(
        found.contents.unwrap_err().code,
        FoundVolumeCode::Unreadable
    );
}

/// Only the numbers of a drive are kept, whatever it holds, and what it
/// holds is bounded.
#[test]
fn a_drive_full_of_markers_and_bad_models_stays_small() {
    let drive = Drive::new();
    for number in 0..MAX_MARKED + 5 {
        mark(
            &drive.top.join(format!("folder-{number:04}")),
            &marker(VOLUME),
        );
    }
    let look = look(&drive);
    assert_eq!(look.sightings.len(), MAX_MARKED);
    assert_eq!(look.problem.unwrap().code, FoundVolumeCode::TooLarge);

    let drive = library_drive();
    let conn = rusqlite::Connection::open(drive.top.join("models/models.db")).unwrap();
    for number in 0..MAX_LEFT_OUT + 20 {
        list_model(&conn, &format!("../{number}"));
    }
    conn.close().unwrap();
    let mut contents = only(&drive).contents.unwrap();
    assert_eq!(contents.left_out.len(), MAX_LEFT_OUT + 1);
    assert_eq!(contents.left_out[MAX_LEFT_OUT].name, "20 more");
    let totals = contents.totals();
    assert_eq!((totals.models, totals.left_out), (1, MAX_LEFT_OUT + 20));
    contents.summarise();
    assert_eq!(contents.totals(), totals);
    assert!(contents.models.is_empty() && contents.left_out.is_empty());

    // The search does so for the top of a drive too.
    let searched = Look {
        mounts: &drive.mounts(),
        scratch: Path::new("/nonexistent"),
        asked: false,
        deadline: Deadline(Instant::now() + Duration::from_secs(60)),
    }
    .at_drive(&drive.top);
    assert_eq!(searched.sightings[0].contents, Ok(contents));
}

/// The state folder behind a marker's path is checked like the one that
/// holds the marker.
#[cfg(unix)]
#[test]
fn the_state_folder_behind_a_marker_cannot_lead_out_either() {
    let outside = Drive::new();
    placed_volume(&outside.top, VOLUME, "llm/acme/tiny");
    let before = outside.snapshot();
    let drive = Drive::new();
    let state = drive.top.join("container").join(VOLUME_STATE_DIR);
    std::fs::create_dir(drive.top.join("container")).unwrap();
    std::os::unix::fs::symlink(outside.top.join(VOLUME_STATE_DIR), &state).unwrap();
    // The folder itself holds a marker too, so it is a second sighting.
    mark(&drive.top, &pointer("container"));
    let found = look(&drive);
    assert!(!found.sightings.is_empty());
    for sighting in found.sightings {
        assert_eq!(
            sighting.contents.unwrap_err().code,
            FoundVolumeCode::UnsafeLink
        );
    }

    // The same with a share mounted there: refused from the list alone.
    std::fs::remove_file(&state).unwrap();
    std::fs::create_dir(&state).unwrap();
    let share = Mount {
        kind: MountKind::Untouchable,
        ..drive_at(&state)
    };
    let mounts = MountList::new(vec![drive_at(&drive.top), share]);
    for sighting in look_with(&drive, &mounts).sightings {
        assert_eq!(
            sighting.contents.unwrap_err().code,
            FoundVolumeCode::UnsafePath
        );
    }
    assert_eq!(outside.snapshot(), before);
}

/// Models without files count too, and the longest list still fits the app's
/// limit of a million values in one reply.
#[test]
fn models_and_files_share_one_limit_that_the_app_can_take() {
    fn values(value: &serde_json::Value) -> usize {
        1 + match value {
            serde_json::Value::Array(items) => items.iter().map(values).sum(),
            serde_json::Value::Object(fields) => fields.values().map(values).sum::<usize>(),
            _ => 0,
        }
    }
    let file = FoundModelFile {
        path: "a".into(),
        size_bytes: Some(1),
        state: FoundModelFileState::Present,
    };
    let without = found_model("llm/a/b", None, Some("llm"), Vec::new());
    let with = found_model("llm/a/b", None, Some("llm"), vec![file]);
    let without = values(&serde_json::to_value(without).unwrap());
    let with = values(&serde_json::to_value(with).unwrap());
    let largest = without.max(with - without);
    assert!(largest * MAX_LISTED + 10 * MAX_LEFT_OUT < 1_000_000);

    let mut kept = Kept::default();
    for _ in 0..MAX_LISTED / 2 {
        kept.model("m").unwrap();
        kept.file("f").unwrap();
    }
    assert_eq!(kept.model("m").unwrap_err().code, FoundVolumeCode::TooLarge);
}

/// A volume with a library of its own and files another library placed there
/// lists both, under one limit.
#[test]
fn a_library_and_placed_files_on_one_volume_share_the_limit() {
    let drive = Drive::new();
    placed_volume(&drive.top, VOLUME, "llm/acme/placed");
    let own = drive.top.join(VOLUME_STATE_DIR).join(VOLUME_LIBRARY_DIR);
    library(&own, &["llm/acme/own"]);

    let contents = only(&drive).contents.unwrap();

    assert_eq!(contents.left_out, []);
    let ids: Vec<_> = contents.models.iter().map(|m| &m.model_id).collect();
    assert_eq!(ids, ["llm/acme/own", "llm/acme/placed"]);
    let files: usize = contents.models.iter().map(|m| m.files.len()).sum();
    assert_eq!(contents.kept.listed, contents.models.len() + files);
}
