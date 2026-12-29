use super::*;
use crate::model_library::volumes::{INDEX_FILENAME, VOLUME_LIBRARY_DIR, VOLUME_STATE_DIR};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

const VOLUME: &str = "volume-1";

struct OneVolume {
    library: PathBuf,
    away: AtomicBool,
}

impl HomeVolumes for OneVolume {
    fn writable_library(&self, _volume_id: &str) -> Result<PathBuf> {
        if self.away.load(Ordering::Acquire) {
            return Err(PumasError::Other("the drive is away".into()));
        }
        Ok(self.library.clone())
    }
}

struct Fixture {
    temp: TempDir,
    main: ModelIndex,
    volume: Arc<OneVolume>,
}

fn record(main: &Path, id: &str) -> ModelRecord {
    let folder = main.join(id);
    ModelRecord {
        id: id.into(),
        path: folder.display().to_string(),
        cleaned_name: "m".into(),
        official_name: "M".into(),
        model_type: "llm".into(),
        tags: vec!["t".into()],
        hashes: HashMap::from([("sha256".into(), "abc".into())]),
        metadata: serde_json::json!({
            "notes": "old",
            "entry_path": folder.join("unet").join("w.safetensors").display().to_string(),
        }),
        updated_at: "2026-01-01T00:00:00Z".into(),
    }
}

impl Fixture {
    /// A main index with the model `llm/a/m`, at home on a volume.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let library = temp
            .path()
            .join("drive")
            .join(VOLUME_STATE_DIR)
            .join(VOLUME_LIBRARY_DIR);
        std::fs::create_dir_all(&library).unwrap();
        VolumeIndex::create(&library, || Ok(())).unwrap();
        let main_dir = temp.path().join("main");
        let main = ModelIndex::new(main_dir.join(INDEX_FILENAME)).unwrap();
        let volume = Arc::new(OneVolume {
            library,
            away: AtomicBool::new(false),
        });
        main.install_home_volumes(volume.clone());
        main.upsert(&record(&main_dir, "llm/a/m")).unwrap();
        main.upsert(&record(&main_dir, "llm/a/local")).unwrap();
        main.give_person_records("llm/a/m");
        let fixture = Self { temp, main, volume };
        fixture.main.raise_to_homes_schema().unwrap();
        fixture.settle_in("llm/a/m");
        fixture
    }

    fn main_dir(&self) -> PathBuf {
        self.temp.path().join("main")
    }

    fn home(&self) -> VolumeIndex {
        VolumeIndex::open_to_read(&self.volume.library).unwrap()
    }

    fn place(id: &str) -> ModelHome {
        ModelHome {
            model_id: id.into(),
            volume_id: VOLUME.into(),
            payload_id: None,
        }
    }

    /// Give the volume the records of `id` and make it the home.
    fn settle_in(&self, id: &str) {
        let library = &self.volume.library;
        let copied = self.main.copy_records_to(id, VOLUME, library).unwrap();
        let place = Self::place(id);
        self.main
            .enter_home(&place, library, Some(&copied), |_| Ok(()), |_, _| Ok(()))
            .unwrap();
    }

    fn take(&self, id: &str) -> Vec<String> {
        self.main
            .take_home_records(VOLUME, &self.volume.library, &[Self::place(id)], |_, _| {
                Ok(())
            })
            .unwrap()
    }

    fn agree(&self, id: &str) {
        assert!(
            self.main
                .records(id)
                .unwrap()
                .same(&self.home().records(id).unwrap()),
            "main: {:#?}\nhome: {:#?}",
            self.main.records(id).unwrap(),
            self.home().records(id).unwrap()
        );
    }
}

#[test]
fn every_change_of_a_record_reaches_the_home_first() {
    let fixture = Fixture::new();
    let id = "llm/a/m";
    let main = &fixture.main;
    fixture.agree(id);
    let mut seen = main.last_seen_change(VOLUME).unwrap();
    let mut changed = |what: &str| {
        fixture.agree(id);
        let now = main.last_seen_change(VOLUME).unwrap();
        assert_ne!(now, seen, "{what}");
        assert_eq!(now, fixture.home().last_change().unwrap());
        seen = now;
    };
    let mut edited = main.get(id).unwrap().unwrap();
    edited.metadata["notes"] = "new".into();
    main.upsert(&edited).unwrap();
    changed("row");
    main.apply_metadata_overlay(id, "o2", &serde_json::json!({"notes": "x"}), "person", None)
        .unwrap();
    changed("overlay");
    main.reset_metadata_overlay(id, "person", None).unwrap();
    changed("reset");
    let (_, token) = main
        .list_pending_metadata_projections()
        .unwrap()
        .into_iter()
        .find(|(model, _)| model == id)
        .unwrap();
    main.confirm_metadata_projection(id, &token).unwrap();
    changed("projection");
    main.set_link_exclusion(id, "comfyui", false).unwrap();
    changed("exclusion");
    let mut binding = main
        .get_model_dependency_binding(&format!("binding-{id}"))
        .unwrap()
        .unwrap();
    binding.status = "deprecated".into();
    main.upsert_model_dependency_binding(&binding).unwrap();
    changed("binding");
}

#[test]
fn a_change_that_says_nothing_new_writes_nothing_to_the_home() {
    let fixture = Fixture::new();
    let id = "llm/a/m";
    let db = fixture.volume.library.join(INDEX_FILENAME);
    let before = std::fs::read(&db).unwrap();
    let mut same = fixture.main.get(id).unwrap().unwrap();
    same.updated_at = "2027-01-01T00:00:00Z".into();
    fixture.main.upsert(&same).unwrap();
    let local = record(&fixture.main_dir(), "llm/a/local");
    let mut edited = local.clone();
    edited.official_name = "Other".into();
    fixture.main.upsert(&edited).unwrap();
    assert!(fixture.take(id).is_empty());
    assert_eq!(std::fs::read(&db).unwrap(), before);
}

#[test]
fn a_change_is_refused_whole_while_the_home_is_away() {
    let fixture = Fixture::new();
    let id = "llm/a/m";
    let main = &fixture.main;
    let rows = main.record_rows(id);
    let row = main.get(id).unwrap().unwrap();
    fixture.volume.away.store(true, Ordering::Release);
    let mut edited = row.clone();
    edited.metadata["notes"] = "new".into();
    let error = main.upsert(&edited).unwrap_err().to_string();
    assert!(error.contains("the drive is away"), "{error}");
    main.apply_metadata_overlay(id, "o2", &serde_json::json!({}), "person", None)
        .unwrap_err();
    main.set_link_exclusion(id, "other", true).unwrap_err();
    main.delete_with_records(id).unwrap_err();
    main.replace_model_id_preserving_references(id, &record(&fixture.main_dir(), "vlm/a/m"))
        .unwrap_err();
    main.clear().unwrap();
    assert_eq!(main.record_rows(id), rows);
    assert_eq!(main.get(id).unwrap().unwrap().metadata, row.metadata);
    // Other models are not concerned.
    let mut local = record(&fixture.main_dir(), "llm/a/other");
    local.official_name = "Other".into();
    main.upsert(&local).unwrap();
}

#[test]
fn a_home_that_went_another_way_takes_no_change() {
    let fixture = Fixture::new();
    let id = "llm/a/m";
    let older = std::fs::read(fixture.volume.library.join(INDEX_FILENAME)).unwrap();
    fixture
        .main
        .set_link_exclusion(id, "comfyui", false)
        .unwrap();
    std::fs::write(fixture.volume.library.join(INDEX_FILENAME), older).unwrap();
    let error = fixture
        .main
        .set_link_exclusion(id, "other", true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("do not continue"), "{error}");
}

#[test]
fn a_home_changed_elsewhere_is_read_before_it_is_written() {
    let fixture = Fixture::new();
    let id = "llm/a/m";
    let elsewhere = ModelIndex::new(fixture.temp.path().join("b").join(INDEX_FILENAME)).unwrap();
    elsewhere.raise_to_homes_schema().unwrap();
    elsewhere.install_home_volumes(fixture.volume.clone());
    let take = |index: &ModelIndex| {
        index
            .take_home_records(
                VOLUME,
                &fixture.volume.library,
                &[Fixture::place(id)],
                |_, _| Ok(()),
            )
            .unwrap()
    };
    assert_eq!(take(&elsewhere), [id]);
    elsewhere.set_link_exclusion(id, "other", true).unwrap();
    let error = fixture
        .main
        .set_link_exclusion(id, "third", true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not read yet"), "{error}");
    assert_eq!(take(&fixture.main), [id]);
    assert!(fixture.main.is_link_excluded(id, "other").unwrap());
    fixture.main.set_link_exclusion(id, "third", true).unwrap();
    fixture.agree(id);
}

#[test]
fn an_edit_between_copying_and_entering_the_home_goes_along() {
    let fixture = Fixture::new();
    let (id, library) = ("llm/a/local", &fixture.volume.library);
    let copied = fixture.main.copy_records_to(id, VOLUME, library).unwrap();
    fixture.main.set_link_exclusion(id, "late", true).unwrap();
    fixture
        .main
        .enter_home(
            &Fixture::place(id),
            library,
            Some(&copied),
            |_| panic!("the home did not change"),
            |_, _| Ok(()),
        )
        .unwrap();
    assert!(fixture.main.is_link_excluded(id, "late").unwrap());
    fixture.agree(id);
}

/// The drive was elsewhere between copying and entering. What was changed
/// there stays, also when this library has read, or forgotten, that change.
#[test]
fn an_edit_elsewhere_between_copying_and_entering_the_home_stays() {
    let id = "llm/a/local";
    for own_edit in [false, true] {
        for knows in ["the change", "nothing", "an older change"] {
            let fixture = Fixture::new();
            let library = &fixture.volume.library;
            let main = &fixture.main;
            let copied = main.copy_records_to(id, VOLUME, library).unwrap();
            if own_edit {
                main.set_link_exclusion(id, "own", true).unwrap();
            }
            let elsewhere =
                ModelIndex::new(fixture.temp.path().join("b").join(INDEX_FILENAME)).unwrap();
            elsewhere.raise_to_homes_schema().unwrap();
            elsewhere.install_home_volumes(fixture.volume.clone());
            elsewhere
                .take_home_records(VOLUME, library, &[Fixture::place(id)], |_, _| Ok(()))
                .unwrap();
            elsewhere.set_link_exclusion(id, "other", true).unwrap();
            match knows {
                "the change" => {
                    main.take_home_records(VOLUME, library, &[], |_, _| Ok(()))
                        .unwrap();
                }
                "nothing" => main.forget_volume_changes(VOLUME).unwrap(),
                _ => {}
            }
            let mut kept = None;
            main.enter_home(
                &Fixture::place(id),
                library,
                Some(&copied),
                |mine| {
                    kept = Some(mine.to_string());
                    Ok(())
                },
                |_, _| Ok(()),
            )
            .unwrap();
            assert!(main.is_link_excluded(id, "other").unwrap(), "{knows}");
            assert_eq!(
                kept.is_some_and(|kept| kept.contains("\"own\"")),
                own_edit,
                "{knows}"
            );
            fixture.agree(id);
        }
    }
}

#[test]
fn a_new_id_and_a_delete_reach_the_home() {
    let fixture = Fixture::new();
    let main = &fixture.main;
    main.replace_model_id_preserving_references("llm/a/m", &record(&fixture.main_dir(), "vlm/a/m"))
        .unwrap();
    assert_eq!(fixture.home().model_ids().unwrap(), ["vlm/a/m"]);
    fixture.agree("vlm/a/m");
    assert_eq!(
        main.record_rows("vlm/a/m").len(),
        7,
        "{:?}",
        main.record_rows("vlm/a/m")
    );
    assert!(main.home_of("llm/a/m").unwrap().is_none());
    assert_eq!(main.home_of("vlm/a/m").unwrap().unwrap().volume_id, VOLUME);
    main.delete_with_records("vlm/a/m").unwrap();
    assert!(fixture.home().model_ids().unwrap().is_empty());
    assert!(main.homes().unwrap().is_empty());
}

#[test]
fn the_same_records_read_from_every_place() {
    let fixture = Fixture::new();
    let row = fixture.main.get("llm/a/m").unwrap().unwrap();
    let moved = fixture.temp.path().join("elsewhere");
    std::fs::rename(fixture.temp.path().join("drive"), &moved).unwrap();
    let library = moved.join(VOLUME_STATE_DIR).join(VOLUME_LIBRARY_DIR);
    let alone = ModelIndex::open_read_only(library.join(INDEX_FILENAME)).unwrap();
    let there = alone.get("llm/a/m").unwrap().unwrap();
    let folder = library.join("llm").join("a").join("m");
    assert_eq!(there.path, folder.display().to_string());
    assert_eq!(
        there.metadata["entry_path"],
        folder
            .join("unet")
            .join("w.safetensors")
            .display()
            .to_string()
    );
    assert_eq!(portable(there).metadata, portable(row).metadata);
    assert_eq!(
        alone.record_rows("llm/a/m"),
        fixture.main.record_rows("llm/a/m")
    );
}

#[test]
fn opening_a_volumes_index_again_changes_no_byte_and_leaves_no_file() {
    let fixture = Fixture::new();
    let library = &fixture.volume.library;
    let db = library.join(INDEX_FILENAME);
    let before = (
        std::fs::read(&db).unwrap(),
        std::fs::metadata(&db).unwrap().modified().unwrap(),
    );
    VolumeIndex::create(library, || Ok(())).unwrap();
    drop(ModelIndex::new(&db).unwrap());
    fixture.home().model_ids().unwrap();
    let after = (
        std::fs::read(&db).unwrap(),
        std::fs::metadata(&db).unwrap().modified().unwrap(),
    );
    assert!(before == after);
    assert_eq!(std::fs::read_dir(library).unwrap().count(), 1);
}

#[test]
fn an_index_is_raised_once_and_keeps_its_rows() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join(INDEX_FILENAME);
    let index = ModelIndex::new(&path).unwrap();
    index.upsert(&record(temp.path(), "llm/a/m")).unwrap();
    index.give_person_records("llm/a/m");
    let rows = index.record_rows("llm/a/m");
    assert!(!index.has_homes_schema().unwrap());
    assert!(index.homes().unwrap().is_empty());
    let backup = temp.path().join("backup.db");
    index.back_up_to(&backup).unwrap();
    index.raise_to_homes_schema().unwrap();
    index.raise_to_homes_schema().unwrap();
    drop(index);
    let index = ModelIndex::new(&path).unwrap();
    assert!(index.has_homes_schema().unwrap());
    assert_eq!(index.record_rows("llm/a/m"), rows);
    let backup = ModelIndex::open_read_only(&backup).unwrap();
    assert!(!backup.has_homes_schema().unwrap());
    assert_eq!(backup.record_rows("llm/a/m"), rows);
}
