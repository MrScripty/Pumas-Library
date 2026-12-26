use super::super::found_test_fixture::*;
use super::super::mounts::MountKind;
use super::super::registry::marker_path;
use super::super::types::MainDriveMarkerState;
use super::super::VOLUME_STATE_DIR;
use super::*;
use crate::model_library::{
    DismissFoundVolumeOutcome, LibraryVolumesReport, ModelLibrary, OpenFoundVolumeOutcome,
    RegisterVolumeOutcome,
};
use std::future::Future;

const VOLUME: &str = "816c25f1-85f6-4eca-9200-aabbd4cb16bb";
const OTHER: &str = "0c6f5c31-7f5f-4a55-8d6c-8b8c1f1d2a10";

type Listed = Arc<Mutex<Vec<Mount>>>;

fn listed(mounts: Vec<Mount>) -> (Listed, MountSource) {
    let list: Listed = Arc::new(Mutex::new(mounts));
    (Arc::clone(&list), MountSource::Listed(list))
}

async fn eventually<T, F: Future<Output = Option<T>>>(
    what: &str,
    mut check: impl FnMut() -> F,
) -> T {
    for _ in 0..600 {
        if let Some(found) = check().await {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not happen");
}

async fn finished(library: &ModelLibrary) -> LibraryVolumesReport {
    eventually("the search", || async {
        let report = library.list_library_volumes().await.unwrap();
        (report.found_search.state == FoundVolumeSearchState::Finished
            && report.main_drive_marker.is_some())
        .then_some(report)
    })
    .await
}

struct Search {
    task: tokio::task::JoinHandle<()>,
}

impl Search {
    fn start(library: &ModelLibrary, source: MountSource) -> Self {
        Self {
            task: tokio::spawn(library.find_volumes(source)),
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A library on its own drive, and that drive.
async fn own_library() -> (Drive, ModelLibrary) {
    let drive = Drive::new();
    let root = drive.top.join("pumas/models");
    let library = ModelLibrary::new(&root).await.unwrap();
    crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap();
    (drive, library)
}

#[tokio::test]
async fn a_library_that_was_not_asked_to_search_reports_that_and_does_nothing() {
    let (home, library) = own_library().await;
    let report = library.find_library_volumes().await.unwrap();
    assert_eq!(report.found_search.state, FoundVolumeSearchState::Off);
    assert!(report.found_search.reason.is_some());
    assert_eq!(report.main_drive_marker, None);
    assert!(!home.top.join(VOLUME_STATE_DIR).exists());
    let OpenFoundVolumeOutcome::Refused { code, .. } =
        library.open_found_library_volume("x").await.unwrap()
    else {
        panic!("nothing can be open")
    };
    assert_eq!(code, FoundVolumeCode::SearchOff);
}

#[tokio::test]
async fn a_found_drive_is_offered_opened_and_dismissed_without_changing_it() {
    let (home, library) = own_library().await;
    let drive = Drive::new();
    placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    let before = drive.snapshot();
    let mounts = vec![drive_at(&home.top), drive_at(&drive.top)];
    let search = Search::start(&library, listed(mounts.clone()).1);

    let report = finished(&library).await;

    // Offered, not added: the only volume is the library's own drive.
    assert_eq!(report.volumes.len(), 1);
    let marker = report.main_drive_marker.unwrap();
    assert_eq!(marker.state, MainDriveMarkerState::Marked, "{marker:?}");
    assert_eq!(report.found.len(), 1, "{:?}", report.found);
    let offer = &report.found[0];
    assert_eq!(offer.kind, Some(FoundVolumeKind::PlacedFiles));
    assert_eq!(offer.volume_id.as_deref(), Some(VOLUME));
    assert_eq!(
        (offer.model_count, offer.payload_bytes),
        (Some(1), Some(16))
    );
    assert!(offer.can_open && !offer.dismissed);
    let owner = offer.owner.as_ref().unwrap();
    assert_eq!(owner.library_root.as_deref(), Some("/home/me/other/models"));
    assert!(!owner.this_library);
    assert!(offer.reason.contains("/home/me/other/models"));

    let OpenFoundVolumeOutcome::Opened { contents } = library
        .open_found_library_volume(&offer.found_id)
        .await
        .unwrap()
    else {
        panic!("the drive can be opened")
    };
    assert_eq!(contents.volume.found_id, offer.found_id);
    assert_eq!(contents.models[0].model_id, "llm/acme/tiny");
    assert_eq!(contents.models[0].files.len(), 3);

    let DismissFoundVolumeOutcome::Recorded { volume } = library
        .dismiss_found_library_volume(&offer.found_id, true)
        .await
        .unwrap()
    else {
        panic!("the offer can be dismissed")
    };
    assert!(volume.dismissed);
    drop(search);

    // The next start of Pumas, with the drive mounted elsewhere.
    let root = library.library_root().to_path_buf();
    drop(library);
    let library = ModelLibrary::new(&root).await.unwrap();
    let _search = Search::start(&library, listed(mounts).1);
    let report = finished(&library).await;
    assert!(report.found[0].dismissed);
    library
        .dismiss_found_library_volume(&report.found[0].found_id, false)
        .await
        .unwrap();
    let report = library.list_library_volumes().await.unwrap();
    assert!(!report.found[0].dismissed);

    assert_eq!(drive.snapshot(), before);
}

#[tokio::test]
async fn a_drive_connected_later_is_offered_and_one_that_left_is_not() {
    let (home, library) = own_library().await;
    let drive = Drive::new();
    placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    let (list, source) = listed(vec![drive_at(&home.top)]);
    let _search = Search::start(&library, source);
    assert_eq!(finished(&library).await.found, []);

    lock_list(&list).push(drive_at(&drive.top));
    let offer = eventually("the offer", || async {
        library.list_library_volumes().await.unwrap().found.pop()
    })
    .await;

    lock_list(&list).pop();
    eventually("the end of the offer", || async {
        let report = library.list_library_volumes().await.unwrap();
        report.found.is_empty().then_some(())
    })
    .await;
    let OpenFoundVolumeOutcome::Refused { code, .. } = library
        .open_found_library_volume(&offer.found_id)
        .await
        .unwrap()
    else {
        panic!("the drive left")
    };
    assert_eq!(code, FoundVolumeCode::NotFound);
}

fn lock_list(list: &Listed) -> MutexGuard<'_, Vec<Mount>> {
    list.lock().unwrap()
}

#[tokio::test]
async fn a_library_made_on_a_drive_later_is_found_on_request() {
    let (home, library) = own_library().await;
    let drive = Drive::new();
    let mounts = vec![drive_at(&home.top), drive_at(&drive.top)];
    let _search = Search::start(&library, listed(mounts).1);
    assert_eq!(finished(&library).await.found, []);

    placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    let report = library.find_library_volumes().await.unwrap();
    // The look may already have ended, but then its find is in the answer.
    assert!(
        report.found_search.state == FoundVolumeSearchState::Searching || report.found.len() == 1,
        "{report:?}"
    );
    assert_eq!(finished(&library).await.found.len(), 1);
}

/// No thread runs here, so every moment between two steps can be looked at.
#[test]
fn a_search_is_finished_only_with_the_looks_of_every_request() {
    let drive = drive_at(Path::new("/drive"));
    let mounts = Arc::new(MountList::new(vec![drive]));
    let mut finder = VolumeFinder::new(Path::new("/library"), "/state".into(), Arc::default());
    lock(&finder.state).source = Some(listed(Vec::new()).1);
    let searching = |finder: &VolumeFinder| match lock(&finder.state).search().state {
        FoundVolumeSearchState::Searching => true,
        FoundVolumeSearchState::Finished => false,
        state => panic!("{state:?}"),
    };

    // A drive that appears by itself.
    let (looks, _) = finder.take_reading(&mounts, 0);
    assert!(looks.len() == 1 && searching(&finder));
    drop(looks);
    assert!(!searching(&finder));

    // A request, and a second one while the first is served.
    assert!(finder.search_again() && searching(&finder));
    let (first, _) = finder.take_reading(&mounts, 1);
    assert!(first.len() == 1 && searching(&finder));
    assert!(finder.search_again());
    let (none, _) = finder.take_reading(&mounts, 2);
    assert!(none.is_empty(), "one look at a time");
    drop(first);
    assert!(
        searching(&finder),
        "the first look began before the request"
    );
    let (second, _) = finder.take_reading(&mounts, 2);
    assert!(second.len() == 1 && searching(&finder));
    drop(second);
    assert!(!searching(&finder));

    // A reading that began before the request does not answer it.
    assert!(finder.search_again());
    assert!(finder.take_reading(&mounts, 2).0.is_empty() && searching(&finder));

    // A reading that fails says so, and the next one serves the request.
    finder.list_failed("no answer", 3);
    assert!(!searching(&finder));
    assert!(lock(&finder.state).search().reason.is_some());

    // A drive that hangs is named and holds up nothing. It is looked at again
    // once it answers.
    finder.limit = Duration::ZERO;
    let (hanging, _) = finder.take_reading(&mounts, 3);
    assert_eq!(hanging.len(), 1);
    assert!(finder.search_again());
    assert!(finder.take_reading(&mounts, 4).0.is_empty() && !searching(&finder));
    let not_checked = lock(&finder.state).search().not_checked;
    assert_eq!(not_checked[0].code, FoundVolumeCode::TimedOut);
    finder.limit = DRIVE_LIMIT;
    drop(hanging);
    assert!(searching(&finder));
    let (after, _) = finder.take_reading(&mounts, 4);
    assert!(after.len() == 1 && searching(&finder));
    drop(after);
    assert!(!searching(&finder));
}

#[tokio::test]
async fn network_shares_and_automount_points_are_not_offered() {
    let (home, library) = own_library().await;
    let share = Drive::new();
    placed_volume(&share.top, VOLUME, "llm/acme/tiny");
    let mounts = vec![
        drive_at(&home.top),
        Mount {
            kind: MountKind::Untouchable,
            ..drive_at(&share.top)
        },
    ];
    let _search = Search::start(&library, listed(mounts).1);
    let report = finished(&library).await;
    assert_eq!(report.found, []);
    assert_eq!(report.found_search.drives, 1);
    assert_eq!(report.found_search.not_checked, []);
}

#[tokio::test]
async fn drives_this_library_uses_are_not_offered_and_a_copy_is_refused() {
    let (home, library) = own_library().await;
    library.allow_same_filesystem_volumes_for_tests();
    let own = Drive::new();
    let RegisterVolumeOutcome::Registered { volume } = library
        .register_library_volume(&own.top, None, false)
        .await
        .unwrap()
    else {
        panic!("the volume is registered")
    };
    let copy = Drive::new();
    placed_volume(&copy.top, &volume.volume_id, "llm/acme/tiny");
    let (first, second) = (Drive::new(), Drive::new());
    placed_volume(&first.top, OTHER, "llm/acme/tiny");
    placed_volume(&second.top, OTHER, "llm/acme/tiny");
    let mounts = [&home, &own, &copy, &first, &second]
        .map(|drive| drive_at(&drive.top))
        .to_vec();
    let _search = Search::start(&library, listed(mounts).1);

    let report = finished(&library).await;

    let offer = |drive: &Drive| {
        let root = platform_display_path(&drive.top);
        report.found.iter().find(|offer| offer.root == root)
    };
    assert!(offer(&home).is_none());
    assert!(offer(&own).is_none());
    let copy = offer(&copy).unwrap();
    assert_eq!(copy.code, FoundVolumeCode::DuplicateVolume);
    assert!(!copy.can_open);
    let mut codes = [&first, &second].map(|drive| offer(drive).unwrap().code);
    codes.sort_by_key(|code| *code != FoundVolumeCode::Ready);
    assert_eq!(
        codes,
        [FoundVolumeCode::Ready, FoundVolumeCode::DuplicateVolume]
    );
    let OpenFoundVolumeOutcome::Refused { code, reason } = library
        .open_found_library_volume(&copy.found_id)
        .await
        .unwrap()
    else {
        panic!("a copy cannot be opened")
    };
    assert_eq!(code, FoundVolumeCode::DuplicateVolume);
    assert!(reason.contains("same volume ID"));
}

/// A drive that never answers holds only its own look.
#[tokio::test]
async fn a_drive_that_hangs_is_reported_and_not_looked_at_twice() {
    let (slow, drive) = (Drive::new(), Drive::new());
    placed_volume(&slow.top, OTHER, "llm/acme/tiny");
    placed_volume(&drive.top, VOLUME, "llm/acme/tiny");
    let home = Drive::new();
    let mut finder = VolumeFinder::new(&home.top, home.top.join("state"), Arc::default());
    finder.limit = Duration::from_millis(200);
    let (_, source) = listed(Vec::new());
    lock(&finder.state).source = Some(source);
    let hanging = {
        let mut state = lock(&finder.state);
        state
            .drives
            .insert(drive_at(&slow.top), DriveState::default());
        let until = Instant::now() + finder.limit;
        let look = Running {
            until,
            search: true,
        };
        finder
            .begin_look(&mut state, &drive_at(&slow.top), look)
            .unwrap()
    };
    let own = OwnVolumes {
        library_root: &home.top,
        library_id: None,
        registered: &[],
        resolutions: &[],
        dismissed: &[],
        owns: &|_| false,
    };

    finder.keep_up(
        MountList::new(vec![drive_at(&slow.top), drive_at(&drive.top)]),
        0,
    );
    let (found, search) = eventually("the search", || async {
        let (found, search, _) = finder.report(&own);
        (search.state == FoundVolumeSearchState::Finished).then_some((found, search))
    })
    .await;

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].volume_id.as_deref(), Some(VOLUME));
    assert_eq!(search.not_checked.len(), 1);
    assert_eq!(search.not_checked[0].code, FoundVolumeCode::TimedOut);
    assert_eq!(
        lock(&finder.state).drives[&drive_at(&slow.top)]
            .running
            .len(),
        1
    );

    // When it answers after all, the next search looks at it.
    drop(hanging);
    finder.keep_up(MountList::new(vec![drive_at(&slow.top)]), 1);
    eventually("the late drive", || async {
        (finder.report(&own).0.len() == 1).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_registration_at_the_top_of_another_librarys_drive_is_refused() {
    let (home, library) = own_library().await;
    library.allow_same_filesystem_volumes_for_tests();
    let _search = Search::start(&library, listed(vec![drive_at(&home.top)]).1);
    finished(&library).await;
    let before = std::fs::read(marker_path(&home.top)).unwrap();

    let (_other_home, other) = own_library().await;
    other.allow_same_filesystem_volumes_for_tests();
    let RegisterVolumeOutcome::Refused { reason, .. } = other
        .register_library_volume(&home.top, None, true)
        .await
        .unwrap()
    else {
        panic!("the drive is another library's")
    };
    assert!(reason.contains("another folder on this drive"), "{reason}");
    assert_eq!(std::fs::read(marker_path(&home.top)).unwrap(), before);
}

/// A marking that hangs is the only one; a request marks again once it ends.
#[tokio::test]
async fn the_main_drive_is_marked_once_at_a_time_and_again_on_request() {
    let (home, library) = own_library().await;
    let finder = VolumeFinder::new(
        library.library_root(),
        home.top.join("state"),
        Arc::default(),
    );
    let mounts = MountList::new(vec![drive_at(&home.top)]);
    let marking = RunningMark(Arc::clone(&finder.state));
    lock(&finder.state).marking = true;
    for _ in 0..3 {
        finder.keep_up(mounts.clone(), 0);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!home.top.join(VOLUME_STATE_DIR).exists());
    assert_eq!(lock(&finder.state).main_drive_marker, None);

    // A shutdown waits for the marker, and not for a drive that hangs.
    let soon = Duration::from_millis(100);
    assert!(tokio::time::timeout(soon, finder.finish_marking())
        .await
        .is_err());
    tokio::time::timeout(MARK_GRACE * 2, finder.finish_marking())
        .await
        .expect("a hanging drive is given up on");
    drop(marking);
    tokio::time::timeout(soon, finder.finish_marking())
        .await
        .unwrap();
    let state = || async {
        let state = lock(&finder.state);
        let marker = state.main_drive_marker.as_ref();
        marker.filter(|_| !state.marking).map(|marker| marker.state)
    };
    finder.keep_up(mounts.clone(), 0);
    assert_eq!(
        eventually("the marker", state).await,
        MainDriveMarkerState::Marked
    );

    std::fs::write(marker_path(&home.top), "{").unwrap();
    finder.keep_up(mounts.clone(), 0);
    assert_eq!(state().await, Some(MainDriveMarkerState::Marked));
    finder.keep_up(mounts, 1);
    eventually("the second look at the marker", || async {
        (state().await == Some(MainDriveMarkerState::Unavailable)).then_some(())
    })
    .await;
}
