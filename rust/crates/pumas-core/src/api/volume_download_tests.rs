//! Downloads that go straight to a library volume (ADR 0019 §10), from a
//! loopback Hub whose first file stalls after a few bytes. A folder stands for
//! the volume's drive; the file `filesystem-name` in it is the drive's name.

use super::resume_busy_tests::{
    request, status, wait_for, Hub, COMMIT, FIRST, REPO, SECOND, SENT, WAIT,
};
use crate::api::hf::tests::recovery_api_fixture;
use crate::model_library::volumes::filesystem::{FilesystemFacts, FilesystemProbe};
use crate::model_library::volumes::placement::same_path;
use crate::model_library::volumes::{
    ForgetVolumeOutcome, MountSource, RegisterVolumeOutcome, UnregisterVolumeOutcome,
    VolumeRefusalCode,
};
use crate::model_library::{DownloadStatus, HuggingFaceClient, ModelLibrary};
use crate::{PumasApi, PumasError};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

mod alone;

const NAME: &str = "filesystem-name";
const FILES: [(&str, &[u8]); 2] = [
    ("model-00001.safetensors", FIRST),
    ("model-00002.safetensors", SECOND),
];

/// Every step of finishing, in order.
const STEPS: [&str; 9] = [
    "download: recorded",
    "download: placed",
    "migrate: started",
    "migrate: small files copied",
    "migrate: records copied",
    "migrate: folder renamed",
    "migrate: a link replaced",
    "migrate: home entered",
    "download: at home",
];

fn named(path: &Path) -> Option<u64> {
    let name = path
        .ancestors()
        .find_map(|folder| std::fs::read_to_string(folder.join(NAME)).ok())?;
    name.trim().parse().ok()
}

fn exfat(_: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("exfat".into()),
        ..FilesystemFacts::default()
    }
}

fn ext4(_: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("ext4".into()),
        ..FilesystemFacts::default()
    }
}

struct Setup {
    top: TempDir,
    api: PumasApi,
    hub: Hub,
    volume: String,
    drive: PathBuf,
    facts: fn(&Path) -> FilesystemFacts,
}

/// Open the library of `top` with its drive at `drive`, as a start does.
async fn open(
    top: &Path,
    drive: &Path,
    facts: fn(&Path) -> FilesystemFacts,
    hub: &str,
) -> PumasApi {
    let api = recovery_api_fixture(&top.join("pumas"), Some(hub.to_string())).await;
    let library = &api.primary().model_library;
    library.allow_same_filesystem_volumes_for_tests();
    library.set_filesystem_probe(FilesystemProbe {
        identity: named,
        facts,
        ..FilesystemProbe::SYSTEM
    });
    library.set_mounted_drives(MountSource::Folders(vec![drive.to_path_buf()]));
    api
}

impl Setup {
    /// `None` where this computer makes no links, so that nothing can be on
    /// a volume.
    async fn new(facts: fn(&Path) -> FilesystemFacts) -> Option<Self> {
        let top = tempfile::tempdir().unwrap();
        let drive = top.path().canonicalize().unwrap().join("drive");
        std::fs::create_dir(&drive).unwrap();
        std::fs::write(drive.join(NAME), "7").unwrap();
        let link = drive.join("link");
        let made = crate::model_library::volumes::filesystem::create_file_symlink(
            &drive.join(NAME),
            &link,
        );
        let _ = std::fs::remove_file(link);
        assert!(
            made.is_ok() || std::env::var_os("CI").is_none(),
            "CI hosts must allow links"
        );
        made.ok()?;
        let hub = Hub::start().await;
        let api = open(top.path(), &drive, facts, &hub.base).await;
        let volume = register(&api, &drive.join("pumas")).await;
        Some(Self {
            top,
            api,
            hub,
            volume,
            drive,
            facts,
        })
    }

    fn library(&self) -> &Arc<ModelLibrary> {
        &self.api.primary().model_library
    }

    fn client(&self) -> &Arc<HuggingFaceClient> {
        self.api.primary().hf_client.as_ref().unwrap()
    }

    async fn start(&self) -> Result<String, PumasError> {
        self.api
            .start_hf_download_to(&request(), Some(&self.volume))
            .await
    }

    /// Start, and wait until the first file stalls.
    async fn stalled(&self) -> String {
        let id = self.start().await.unwrap();
        self.until(&id, "the first bytes arrive", |now| {
            now.downloaded_bytes == Some(SENT as u64)
        })
        .await;
        id
    }

    async fn until(
        &self,
        id: &str,
        what: &str,
        done: impl Fn(&crate::models::ModelDownloadProgress) -> bool,
    ) -> crate::models::ModelDownloadProgress {
        let mut last = None;
        for _ in 0..WAIT.as_millis() / 10 {
            last = status(&self.api, id).await;
            if let Some(now) = &last {
                if done(now) {
                    return now.clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}: {last:?}");
    }

    /// A download whose finishing stopped at `step`.
    async fn stopped_at(facts: fn(&Path) -> FilesystemFacts, step: &str) -> Option<(Self, String)> {
        let setup = Self::new(facts).await?;
        setup.hub.stalls.store(false, Ordering::SeqCst);
        setup.library().stop_volume_work_at(Some(step));
        let id = setup.start().await.unwrap();
        setup
            .until(&id, step, |now| {
                matches!(now.status, DownloadStatus::Error | DownloadStatus::Paused)
                    // The model is there then: it ends.
                    || (step == "migrate: home entered" && now.status == DownloadStatus::Completed)
            })
            .await;
        Some((setup, id))
    }

    /// Start Pumas again. A download that does not go on by itself is resumed.
    async fn go_on(&mut self, id: &str) {
        self.restart().await;
        self.look().await;
        let now = status(&self.api, id).await.unwrap().status;
        if matches!(now, DownloadStatus::Error | DownloadStatus::Paused) {
            self.api.resume_hf_download(id).await.unwrap();
        }
    }

    async fn restart(&mut self) {
        let (top, drive) = (self.top.path().to_path_buf(), self.drive.clone());
        self.client().shutdown_downloads().await.unwrap();
        self.api = open(&top, &drive, self.facts, &self.hub.base).await;
        self.client().restore_persisted_downloads().await.unwrap();
    }

    /// The look at the drives when one came or left, and what follows it.
    async fn look(&self) {
        look(&self.api).await;
        self.client().resume_returned_volume_downloads().await;
    }

    fn model(&self) -> String {
        let homes = self.library().index().homes().unwrap();
        assert_eq!(homes.len(), 1, "{homes:?}");
        assert_eq!(homes[0].volume_id, self.volume);
        homes[0].model_id.clone()
    }

    fn state(&self) -> PathBuf {
        self.drive.join("pumas").join(".pumas-volume")
    }

    fn payloads(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.state().join("payloads"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| path.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The model is whole and at home on the volume, the library reads it
    /// from there, and nothing waits.
    async fn assert_at_home(&self, when: &str) {
        let model = self.model();
        let home = self.state().join("library").join(&model);
        let main = self.library().library_root().join(&model);
        for (name, bytes) in FILES {
            assert_eq!(std::fs::read(home.join(name)).unwrap(), bytes, "{when}");
            let link = std::fs::read_link(main.join(name)).unwrap();
            assert!(same_path(&link, &home.join(name)), "{when}: {link:?}");
        }
        assert!(self.payloads().is_empty(), "{when}: {:?}", self.payloads());
        assert!(self.library().index().get(&model).unwrap().is_some());
        let report = self.library().list_library_volumes().await.unwrap();
        assert!(report.issues.is_empty(), "{when}: {:?}", report.issues);
        assert!(self
            .library()
            .pending_volume_downloads()
            .unwrap()
            .is_empty());
        let part = walkdir::WalkDir::new(&self.drive)
            .into_iter()
            .map(|entry| entry.unwrap().path().to_path_buf())
            .find(|path| path.to_string_lossy().ends_with(".part"));
        assert_eq!(part, None, "{when}");
    }

    /// How often the first file was asked for, whole or from an offset.
    fn asked_for_first(&self) -> Vec<String> {
        let file = format!("/{REPO}/resolve/{COMMIT}/model-00001.safetensors ");
        self.hub
            .requests()
            .into_iter()
            .filter_map(|line| line.strip_prefix(&file).map(str::to_string))
            .collect()
    }
}

/// What this process has open in `folder`. Windows neither renames nor
/// removes a folder while something in it is open; Linux tells what is.
#[cfg(target_os = "linux")]
fn open_below(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter(|path| path.starts_with(folder))
        .collect()
}

/// Rename a folder that Pumas may still be closing.
async fn rename(from: &Path, to: &Path) {
    for _ in 0..WAIT.as_millis() / 10 {
        #[cfg(target_os = "linux")]
        let closed = open_below(from).is_empty();
        #[cfg(not(target_os = "linux"))]
        let closed = true;
        if closed && std::fs::rename(from, to).is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} is still open", from.display());
}

async fn look(api: &PumasApi) {
    let library = api.primary().model_library.clone();
    tokio::task::spawn_blocking(move || {
        library.look_after_volumes(&Default::default()).unwrap();
    })
    .await
    .unwrap();
}

async fn register(api: &PumasApi, folder: &Path) -> String {
    std::fs::create_dir_all(folder).unwrap();
    match api
        .primary()
        .model_library
        .register_library_volume(folder, None, false)
        .await
        .unwrap()
    {
        RegisterVolumeOutcome::Registered { volume } => volume.volume_id,
        RegisterVolumeOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
    }
}

fn refused(result: Result<String, PumasError>) -> (VolumeRefusalCode, String) {
    match result {
        Err(PumasError::VolumeRefused { code, reason }) => (code, reason),
        other => panic!("{other:?}"),
    }
}

/// Copy a drive and remove the first one, as far as open files see it: what
/// they belong to is gone.
#[cfg(unix)]
fn pull(drive: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(drive) {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(drive).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(target).unwrap();
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
    std::fs::remove_dir_all(drive).unwrap();
}

#[tokio::test]
async fn a_download_goes_straight_to_the_volume() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    let now = status(&setup.api, &id).await.unwrap();
    assert_eq!(now.volume_id.as_deref(), Some(setup.volume.as_str()));
    let model = now.library_model_id.unwrap();
    // Nothing of it is on the main drive, and the library is free.
    let main = setup.library().library_root().join(&model);
    assert!(!main.exists());
    assert!(setup.library().index().get(&model).unwrap().is_none());
    let authority = setup.library().mutation_authority().unwrap();
    drop(authority.root().try_acquire_execution_grant().unwrap());
    assert_eq!(setup.payloads().len(), 1);
    let report = setup.library().list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);

    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    assert_eq!(setup.model(), model);
    setup.assert_at_home("after a pause").await;
    assert_eq!(
        setup.asked_for_first(),
        ["range=None".to_string(), format!("range=Some({SENT})")]
    );
    let done = status(&setup.api, &id).await.unwrap();
    assert_eq!(done.library_model_id.as_deref(), Some(model.as_str()));
}

/// The drive is pulled out while a file arrives, and comes back at another
/// place. The download goes on there by itself, from the bytes it had.
#[cfg(unix)]
#[tokio::test]
async fn a_download_goes_on_when_its_drive_is_back_somewhere_else() {
    let mut setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    let elsewhere = setup.drive.with_file_name("elsewhere");
    let kept = setup.drive.with_file_name("kept");
    pull(&setup.drive, &kept);
    setup.hub.dropped.notify_waiters();
    let waiting = setup
        .until(&id, "it waits for its drive", |now| {
            now.status == DownloadStatus::Paused
        })
        .await;
    assert!(waiting.waiting_for_volume.is_some(), "{waiting:?}");
    assert_eq!(waiting.error, None);
    // Looking again without the drive changes nothing.
    setup.look().await;
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Paused);
    let error = setup.api.resume_hf_download(&id).await.unwrap_err();
    assert!(error.to_string().contains("not connected"), "{error}");

    std::fs::rename(&kept, &elsewhere).unwrap();
    setup.drive = elsewhere.clone();
    setup
        .library()
        .set_mounted_drives(MountSource::Folders(vec![elsewhere]));
    setup.look().await;
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("back somewhere else").await;
    assert_eq!(
        setup.asked_for_first().last(),
        Some(&format!("range=Some({SENT})"))
    );
}

/// The same with a restart of Pumas while the drive is away. A person resumes
/// it, as every download after a restart.
#[tokio::test]
async fn a_download_survives_a_restart_without_its_drive() {
    let Some(mut setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    let elsewhere = setup.drive.with_file_name("elsewhere");
    rename(&setup.drive, &elsewhere).await;
    setup.restart().await;
    let away = status(&setup.api, &id).await.unwrap();
    assert_eq!(away.status, DownloadStatus::Paused);
    assert_eq!(away.volume_id.as_deref(), Some(setup.volume.as_str()));

    setup.drive = elsewhere;
    setup.restart().await;
    let back = status(&setup.api, &id).await.unwrap();
    assert_eq!(back.downloaded_bytes, Some(SENT as u64));
    setup.look().await;
    let paused = status(&setup.api, &id).await.unwrap();
    assert_eq!(paused.status, DownloadStatus::Paused, "a person paused it");
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after a restart").await;
}

/// Nothing in the folder is open when it is renamed into the library, the
/// first time and after a stop.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_folder_is_closed_before_it_is_renamed() {
    for stopped in [
        None,
        Some("download: placed"),
        Some("migrate: records copied"),
    ] {
        let mut setup = match stopped {
            Some(step) => Setup::stopped_at(ext4, step).await.unwrap(),
            None => {
                let setup = Setup::new(ext4).await.unwrap();
                setup.hub.stalls.store(false, Ordering::SeqCst);
                (setup, String::new())
            }
        };
        if stopped.is_some() {
            setup.0.restart().await;
        }
        let (setup, id) = setup;
        let payloads = setup.state().join("payloads");
        let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&steps);
        setup.library().at_volume_steps(move |step| {
            // `payloads` itself is not renamed, and may be open.
            let mut open = open_below(&payloads);
            open.retain(|path| *path != payloads);
            seen.lock().unwrap().push((step.to_string(), open));
        });
        let id = if stopped.is_some() {
            setup.look().await;
            let now = status(&setup.api, &id).await.unwrap().status;
            if matches!(now, DownloadStatus::Error | DownloadStatus::Paused) {
                setup.api.resume_hf_download(&id).await.unwrap();
            }
            id
        } else {
            setup.start().await.unwrap()
        };
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
        setup.assert_at_home("closed").await;
        let steps = steps.lock().unwrap().clone();
        let renamed = |(step, _): &(String, _)| step == "migrate: folder renamed";
        assert!(steps.iter().any(renamed), "{stopped:?}: {steps:?}");
        for (step, open) in steps {
            assert_eq!(open, Vec::<PathBuf>::new(), "{stopped:?}, {step}");
        }
    }
}

/// Finishing fails at each step. After a restart it goes on when a person
/// resumes it, and no file is fetched twice.
#[tokio::test]
async fn finishing_goes_on_after_every_step() {
    for facts in [ext4 as fn(&Path) -> FilesystemFacts, exfat] {
        for step in STEPS {
            let Some(mut setup) = Setup::new(facts).await else {
                return;
            };
            setup.hub.stalls.store(false, Ordering::SeqCst);
            setup.library().stop_volume_work_at(Some(step));
            let id = setup.start().await.unwrap();
            setup
                .until(&id, step, |now| {
                    // With its home entered, the model is there: it ends.
                    matches!(
                        now.status,
                        DownloadStatus::Error | DownloadStatus::Paused | DownloadStatus::Completed
                    )
                })
                .await;
            setup.restart().await;
            setup.look().await;
            // One that had completed is not listed any more.
            let last = status(&setup.api, &id).await;
            if last.is_some_and(|last| last.status == DownloadStatus::Error) {
                assert!(setup.api.resume_hf_download(&id).await.unwrap());
            }
            for _ in 0..WAIT.as_millis() / 20 {
                if setup
                    .library()
                    .pending_volume_downloads()
                    .unwrap()
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let last = status(&setup.api, &id).await;
            assert!(
                setup
                    .library()
                    .pending_volume_downloads()
                    .unwrap()
                    .is_empty(),
                "{step}: {last:?}"
            );
            setup.assert_at_home(step).await;
            assert_eq!(setup.asked_for_first(), ["range=None"], "{step}");
        }
    }
}

/// On a filesystem that can lose a renamed folder, the folder is gone after
/// the rename: the library does not list a broken model, the download says
/// what happened, and resuming fetches it again.
#[tokio::test]
async fn a_folder_that_disappears_at_the_rename_is_fetched_again() {
    for step in ["migrate: folder renamed", "migrate: home entered"] {
        disappears_at(step).await;
    }
}

async fn disappears_at(step: &'static str) {
    let Some(setup) = Setup::new(exfat).await else {
        return;
    };
    setup.hub.stalls.store(false, Ordering::SeqCst);
    let library = setup.state().join("library");
    setup.library().at_volume_steps(move |now| {
        if now == step {
            for entry in std::fs::read_dir(&library).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                }
            }
        }
    });
    let id = setup.start().await.unwrap();
    let failed = setup
        .until(&id, "the loss is told", |now| {
            now.status == DownloadStatus::Error
        })
        .await;
    let error = failed.error.unwrap();
    assert!(error.contains("disappeared from the drive"), "{error}");
    let model = failed.library_model_id.unwrap();
    assert!(setup.library().index().get(&model).unwrap().is_none());
    assert!(setup.library().index().homes().unwrap().is_empty());
    assert!(!setup.library().library_root().join(&model).exists());
    let report = setup.library().list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    // It is not fetched again without being asked.
    setup.look().await;
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Error);

    setup.library().at_volume_steps(|_| {});
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("fetched again").await;
    assert_eq!(setup.asked_for_first(), ["range=None", "range=None"]);
}

/// The drive is pulled right at the rename, and the folder is not there when
/// it is back.
#[tokio::test]
async fn a_folder_lost_while_the_drive_was_away_is_fetched_again() {
    for step in ["migrate: folder renamed", "download: at home"] {
        let Some((mut setup, id)) = Setup::stopped_at(exfat, step).await else {
            return;
        };
        for entry in std::fs::read_dir(setup.state().join("library")).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            }
        }
        setup.go_on(&id).await;
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
        setup.assert_at_home(step).await;
        let told = status(&setup.api, &id).await.unwrap().notices;
        let told = told
            .iter()
            .find(|notice| notice.contains("disappeared from the drive"))
            .unwrap_or_else(|| panic!("{step}: {told:?}"));
        assert!(told.contains("forgotten"), "{told}");
        assert_eq!(setup.asked_for_first(), ["range=None", "range=None"]);
    }
}

/// A person writes about a model whose download stopped after its import.
#[tokio::test]
async fn what_a_person_wrote_stays_when_a_download_goes_on() {
    let Some((setup, id)) = Setup::stopped_at(exfat, "migrate: started").await else {
        return;
    };
    setup.library().stop_volume_work_at(None);
    let model = status(&setup.api, &id)
        .await
        .unwrap()
        .library_model_id
        .unwrap();
    assert!(setup.library().index().homes().unwrap().is_empty());
    let noted = setup
        .api
        .update_model_notes(&model, Some("mine".into()))
        .await
        .unwrap();
    assert!(noted.success, "{noted:?}");
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("with notes").await;
    let row = setup.library().index().get(&model).unwrap().unwrap();
    assert_eq!(row.metadata["notes"], "mine", "{:?}", row.metadata);
    let main = setup.library().library_root().join(&model);
    let details = std::fs::read_to_string(main.join("metadata.json")).unwrap();
    assert!(details.contains("mine"), "{details}");
}

/// The drive leaves after the main drive has its links, and comes back at
/// another place before the model is in the library.
#[tokio::test]
async fn a_placed_download_goes_on_when_its_drive_is_back_somewhere_else() {
    for facts in [ext4 as fn(&Path) -> FilesystemFacts, exfat] {
        let Some((mut setup, id)) = Setup::stopped_at(facts, "download: placed").await else {
            return;
        };
        let elsewhere = setup.drive.with_file_name("elsewhere");
        rename(&setup.drive, &elsewhere).await;
        setup.drive = elsewhere;
        setup.go_on(&id).await;
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
        setup.assert_at_home("placed, then moved").await;
        assert_eq!(setup.asked_for_first(), ["range=None"]);
    }
}

/// The folder is gone, but not by a rename: an older copy of the drive, or a
/// person moved it. The model is not taken out of the library for that.
#[tokio::test]
async fn a_folder_that_was_moved_away_is_not_taken_for_lost() {
    let Some((setup, id)) = Setup::stopped_at(exfat, "migrate: started").await else {
        return;
    };
    setup.library().stop_volume_work_at(None);
    let folder = setup.payloads().remove(0);
    let aside = setup.drive.join("aside");
    rename(&folder, &aside).await;
    // It is told at once, or by the download that goes on.
    let error = match setup.api.resume_hf_download(&id).await {
        Err(error) => error.to_string(),
        Ok(_) => setup
            .until(&id, "it says that the folder is gone", |now| {
                now.status == DownloadStatus::Error && now.error.is_some()
            })
            .await
            .error
            .unwrap(),
    };
    let model = status(&setup.api, &id)
        .await
        .unwrap()
        .library_model_id
        .unwrap();
    assert!(
        setup.library().index().get(&model).unwrap().is_some(),
        "{error}"
    );
    assert!(setup.library().library_root().join(&model).exists());
    rename(&aside, &folder).await;
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("moved back").await;
    assert_eq!(setup.asked_for_first(), ["range=None"]);
}

/// A file of the home is cut off when the drive is back: the download does
/// not say that it is complete.
#[tokio::test]
async fn a_home_with_a_file_that_is_not_whole_is_not_completed() {
    let Some((mut setup, id)) = Setup::stopped_at(exfat, "download: at home").await else {
        return;
    };
    let home = setup.state().join("library").join(setup.model());
    std::fs::write(home.join(FILES[1].0), "cut").unwrap();
    setup.go_on(&id).await;
    let failed = setup
        .until(&id, "it says what is wrong", |now| {
            now.status == DownloadStatus::Error && now.error.is_some()
        })
        .await;
    let error = failed.error.unwrap();
    assert!(error.contains("not whole"), "{error}");
}

/// What a person put beside the files may be the only copy, so on such a
/// filesystem the folder is not renamed. The model works from where it is.
#[tokio::test]
async fn a_folder_with_a_file_of_a_person_is_not_renamed_on_exfat() {
    let Some(setup) = Setup::new(exfat).await else {
        return;
    };
    let id = setup.stalled().await;
    let folder = setup.payloads().remove(0);
    std::fs::write(folder.join("notes.txt"), "mine").unwrap();
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    assert_eq!(setup.payloads(), std::slice::from_ref(&folder));
    assert_eq!(std::fs::read(folder.join("notes.txt")).unwrap(), b"mine");
    let done = status(&setup.api, &id).await.unwrap();
    let main = setup
        .library()
        .library_root()
        .join(done.library_model_id.unwrap());
    for (name, bytes) in FILES {
        assert_eq!(std::fs::read(main.join(name)).unwrap(), bytes);
    }
    assert!(setup.library().index().homes().unwrap().is_empty());
    assert!(setup
        .library()
        .pending_volume_downloads()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn what_speaks_against_a_volume_is_told_before_the_download() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let unknown = setup
        .api
        .start_hf_download_to(&request(), Some("not-a-volume"))
        .await;
    assert_eq!(refused(unknown).0, VolumeRefusalCode::VolumeNotFound);

    let too_big = setup.library().plan_volume_download(
        &setup.volume,
        "llm/acme/huge",
        &[
            ("a.gguf".into(), Some(u64::MAX / 2)),
            ("b.gguf".into(), Some(u64::MAX)),
        ],
    );
    let too_big = too_big.unwrap().err().unwrap();
    assert_eq!(too_big.code, VolumeRefusalCode::InsufficientSpace);
    assert!(too_big.reason.contains("free, and"), "{}", too_big.reason);
    assert!(setup.payloads().is_empty());

    // One download of a model at a time, wherever it goes.
    let (one, two) = tokio::join!(setup.start(), setup.start());
    let (id, second) = if one.is_ok() { (one, two) } else { (two, one) };
    let id = id.unwrap();
    assert_eq!(refused(second).0, VolumeRefusalCode::ModelExistsOnVolume);
    let main = setup.api.start_hf_download(&request()).await;
    assert_eq!(refused(main).0, VolumeRefusalCode::ModelExistsOnVolume);
    // The volume stays registered for it.
    let outcome = setup
        .library()
        .unregister_library_volume(&setup.volume)
        .await
        .unwrap();
    let UnregisterVolumeOutcome::Refused { code, reason } = outcome else {
        panic!("the volume was removed under a download");
    };
    assert_eq!(code, VolumeRefusalCode::VolumeInUse);
    assert!(reason.contains("not finished"), "{reason}");
    setup
        .until(&id, "the first bytes arrive", |now| {
            now.downloaded_bytes == Some(SENT as u64)
        })
        .await;
    assert_eq!(setup.payloads().len(), 1);
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;

    // The model is on one volume now, and is not downloaded to another.
    let asked = setup.hub.requests().len();
    let other = register(&setup.api, &setup.drive.join("other")).await;
    let again = setup
        .api
        .start_hf_download_to(&request(), Some(&other))
        .await;
    let (code, reason) = refused(again);
    assert_eq!(code, VolumeRefusalCode::ModelExistsOnVolume);
    assert!(reason.contains("is already on"), "{reason}");
    let resolved = setup.hub.requests()[asked..]
        .iter()
        .any(|line| line.contains("/resolve/"));
    assert!(!resolved, "no file was asked for");
    let left = setup.drive.join("other/.pumas-volume/payloads");
    assert!(!left.exists() || std::fs::read_dir(left).unwrap().next().is_none());

    // Away.
    let away = setup.drive.with_file_name("away");
    std::fs::rename(&setup.drive, &away).unwrap();
    let offline = refused(
        setup
            .api
            .start_hf_download_to(&request(), Some(&other))
            .await,
    );
    assert_eq!(offline.0, VolumeRefusalCode::VolumeOffline, "{}", offline.1);
}

/// A download whose drive does not come back is cancelled without it, and
/// then the drive can be forgotten.
#[tokio::test]
async fn a_download_is_cancelled_without_its_drive() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    let away = setup.drive.with_file_name("away");
    std::fs::rename(&setup.drive, &away).unwrap();
    let ForgetVolumeOutcome::Refused { code, reason } = setup
        .library()
        .forget_library_volume(&setup.volume, None)
        .await
        .unwrap()
    else {
        panic!("the drive was forgotten under a download");
    };
    assert_eq!(code, VolumeRefusalCode::VolumeInUse, "{reason}");

    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    assert!(setup
        .library()
        .pending_volume_downloads()
        .unwrap()
        .is_empty());
    let asked = setup
        .library()
        .forget_library_volume(&setup.volume, None)
        .await
        .unwrap();
    assert!(
        matches!(asked, ForgetVolumeOutcome::NeedsConfirmation { .. }),
        "{asked:?}"
    );
    // What was on the drive is still there.
    let part = walkdir::WalkDir::new(&away)
        .into_iter()
        .any(|entry| entry.unwrap().path().to_string_lossy().ends_with(".part"));
    assert!(part);
}

#[tokio::test]
async fn a_cancelled_download_leaves_no_empty_folder() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    assert!(setup.payloads().is_empty(), "{:?}", setup.payloads());
    // It can start again, there or on the main drive.
    setup.hub.stalls.store(false, Ordering::SeqCst);
    let id = setup.start().await.unwrap();
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("started again").await;
}

/// It had begun to finish: nothing of it is in the library, and what a person
/// changed on the drive stays.
#[tokio::test]
async fn a_download_that_is_cancelled_while_finishing_leaves_nothing_behind() {
    for changed in [false, true] {
        let Some((setup, id)) = Setup::stopped_at(ext4, "download: placed").await else {
            return;
        };
        let folder = setup.payloads().remove(0);
        if changed {
            std::fs::write(folder.join(FILES[1].0), "a person's version").unwrap();
        }
        let model = status(&setup.api, &id)
            .await
            .unwrap()
            .library_model_id
            .unwrap();
        let main = setup.library().library_root().join(&model);
        assert!(main.exists());
        assert!(setup.api.cancel_hf_download(&id).await.unwrap());
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
        assert!(!main.exists());
        assert!(!folder.join(FILES[0].0).exists());
        if changed {
            let kept = std::fs::read(folder.join(FILES[1].0)).unwrap();
            assert_eq!(kept, b"a person's version");
        } else {
            assert!(setup.payloads().is_empty(), "{:?}", setup.payloads());
        }
        setup.library().stop_volume_work_at(None);
        let id = setup.start().await.unwrap();
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    }
}

/// A cancel waits while another one removes files, which takes long, and while
/// all jobs for cancels are in use. Then it ends as any other.
#[tokio::test]
async fn a_cancel_waits_for_its_turn() {
    for jobs in [false, true] {
        let Some((setup, id)) = Setup::stopped_at(ext4, "download: placed").await else {
            return;
        };
        let folder = setup.payloads().remove(0);
        let (mut all_jobs, mut removals) = (None, None);
        if jobs {
            all_jobs = Some(setup.client().hold_cancel_jobs().await);
        } else {
            removals = Some(setup.client().hold_removals().await);
        }
        let (cancelled, ()) = tokio::join!(setup.api.cancel_hf_download(&id), async {
            setup
                .until(&id, "the cancel begins", |now| {
                    now.status == DownloadStatus::Cancelling
                })
                .await;
            tokio::time::sleep(Duration::from_millis(700)).await;
            let now = status(&setup.api, &id).await.unwrap().status;
            assert_eq!(now, DownloadStatus::Cancelling);
            assert!(folder.join(FILES[0].0).exists());
            // Other work goes on meanwhile.
            let authority = setup.library().mutation_authority().unwrap();
            drop(authority.root().try_acquire_execution_grant().unwrap());
            drop((removals, all_jobs));
        });
        assert!(cancelled.unwrap());
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
        assert!(setup.payloads().is_empty(), "{:?}", setup.payloads());
        // Nothing holds the library up.
        setup.library().stop_volume_work_at(None);
        let id = setup.start().await.unwrap();
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    }
}

/// The same for one that had begun to finish. It goes on by itself after a
/// stop, but not when a person paused it.
#[tokio::test]
async fn a_finishing_download_that_a_person_paused_stays_paused() {
    let Some((setup, id)) = Setup::stopped_at(ext4, "download: placed").await else {
        return;
    };
    setup.library().stop_volume_work_at(None);
    setup.library().forget_reading_for_tests(&setup.volume);
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    setup
        .until(&id, "it says what it waits for", |now| {
            now.waiting_for_volume.is_some()
        })
        .await;
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    setup.look().await;
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Paused);
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after a pause").await;
}

/// The model got another ID after its import, by a person who renamed its
/// folder. Cancelling the download does not take its files away.
#[tokio::test]
async fn cancelling_keeps_the_files_of_a_model_that_was_renamed() {
    let Some((setup, id)) = Setup::stopped_at(exfat, "migrate: started").await else {
        return;
    };
    let folder = setup.payloads().remove(0);
    let model = status(&setup.api, &id)
        .await
        .unwrap()
        .library_model_id
        .unwrap();
    let main = setup.library().library_root().join(&model);
    assert!(setup.library().volume_move_holds(&model, &main));
    let renamed = setup.library().library_root().join("llm/acme/renamed");
    std::fs::create_dir_all(renamed.parent().unwrap()).unwrap();
    rename(&main, &renamed).await;
    setup.library().index().delete_with_records(&model).unwrap();
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    for (name, bytes) in FILES {
        assert_eq!(std::fs::read(folder.join(name)).unwrap(), bytes);
        assert_eq!(std::fs::read(renamed.join(name)).unwrap(), bytes);
    }
    // No file is called left over, also while the drive is not connected.
    assert!(told_to_stay(&setup).await.is_empty());
    rename(&setup.drive, &setup.drive.with_file_name("away")).await;
    assert!(told_to_stay(&setup).await.is_empty());
}

/// A download that is complete waits for the records of its volume. It says
/// so, and can be paused.
#[tokio::test]
async fn a_download_that_waits_for_the_records_can_be_paused() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    // As after its drive was away for a moment.
    setup.library().forget_reading_for_tests(&setup.volume);
    setup.hub.stalls.store(false, Ordering::SeqCst);
    setup.hub.dropped.notify_waiters();
    let waiting = setup
        .until(&id, "it says what it waits for", |now| {
            now.waiting_for_volume.is_some()
        })
        .await;
    assert_eq!(waiting.error, None);
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    look(&setup.api).await;
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after the records were read").await;
}

/// The drive is pulled during a transfer, and the download is cancelled
/// before anything asked how it is.
#[cfg(unix)]
#[tokio::test]
async fn a_waiting_download_is_cancelled_cleanly() {
    let setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    pull(&setup.drive, &setup.drive.with_file_name("kept"));
    setup.hub.dropped.notify_waiters();
    for _ in 0..WAIT.as_millis() / 10 {
        if setup.client().waits_for_volume(&id).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(setup.client().waits_for_volume(&id).await);
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    let ended = setup
        .until(&id, "it ends", |now| {
            matches!(
                now.status,
                DownloadStatus::Cancelled | DownloadStatus::Error
            )
        })
        .await;
    assert_eq!(ended.status, DownloadStatus::Cancelled, "{ended:?}");
    assert_eq!(ended.waiting_for_volume, None);
}

/// The drive goes while a cancel waits for its turn to remove files. It may be
/// back by then, or another Pumas has it open by itself.
#[cfg(unix)]
#[tokio::test]
async fn a_drive_is_pulled_while_a_cancel_waits() {
    for then in ["away", "back", "moved", "elsewhere"] {
        let (mut setup, id) = Setup::stopped_at(ext4, "download: placed").await.unwrap();
        let kept = setup.drive.with_file_name("kept");
        let scratch = tempfile::tempdir().unwrap();
        let removals = setup.client().hold_removals().await;
        let (cancelled, other) = tokio::join!(setup.api.cancel_hf_download(&id), async {
            setup
                .until(&id, "the cancel begins", |now| {
                    now.status == DownloadStatus::Cancelling
                })
                .await;
            tokio::time::sleep(Duration::from_millis(700)).await;
            if then == "moved" {
                // The same drive, at another place.
                std::fs::rename(&setup.drive, &kept).unwrap();
                let drives = MountSource::Folders(vec![kept.clone()]);
                setup.library().set_mounted_drives(drives);
            } else {
                pull(&setup.drive, &kept);
            }
            if matches!(then, "back" | "elsewhere") {
                pull(&kept, &setup.drive);
            }
            let other = (then == "elsewhere").then(|| {
                let root = setup.drive.join("pumas");
                crate::model_library::volumes::alone::AloneVolume::open(&root, scratch.path())
                    .unwrap()
            });
            drop(removals);
            other
        });
        assert!(cancelled.unwrap(), "{then}");
        let ended = setup
            .until(&id, "it ends", |now| {
                matches!(
                    now.status,
                    DownloadStatus::Cancelled | DownloadStatus::Error
                )
            })
            .await;
        assert_eq!(ended.status, DownloadStatus::Cancelled, "{then}: {ended:?}");
        drop(other);
        if then == "away" {
            pull(&kept, &setup.drive);
        }
        if then == "moved" {
            setup.drive = kept;
        }
        let left = usize::from(matches!(then, "away" | "elsewhere"));
        assert_eq!(setup.payloads().len(), left, "{then}");
        // Nothing holds the library up.
        setup.library().stop_volume_work_at(None);
        setup.look().await;
        let id = setup.start().await.unwrap();
        wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    }
}

/// A person who pauses a download that waits for its drive decides when it
/// goes on.
#[cfg(unix)]
#[tokio::test]
async fn a_waiting_download_can_be_paused() {
    let setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    let kept = setup.drive.with_file_name("kept");
    pull(&setup.drive, &kept);
    setup.hub.dropped.notify_waiters();
    setup
        .until(&id, "it waits for its drive", |now| {
            now.status == DownloadStatus::Paused && now.waiting_for_volume.is_some()
        })
        .await;
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    setup.hub.stalls.store(false, Ordering::SeqCst);
    pull(&kept, &setup.drive);
    setup.look().await;
    assert!(!setup.client().resume_returned_volume_downloads().await);
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Paused);
    assert_eq!(still.waiting_for_volume, None);
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after a pause while it waited").await;
}

/// A pause wins over the download going on by itself, also when it comes while
/// that is under way.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_wins_over_a_download_that_is_about_to_go_on() {
    let setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    let kept = setup.drive.with_file_name("kept");
    pull(&setup.drive, &kept);
    setup.hub.dropped.notify_waiters();
    setup
        .until(&id, "it waits for its drive", |now| {
            now.status == DownloadStatus::Paused && now.waiting_for_volume.is_some()
        })
        .await;
    setup.hub.stalls.store(false, Ordering::SeqCst);
    pull(&kept, &setup.drive);
    look(&setup.api).await;

    let (came, mut comes) = tokio::sync::mpsc::unbounded_channel();
    let (go_on, goes_on) = std::sync::mpsc::channel::<()>();
    let goes_on = std::sync::Mutex::new(goes_on);
    setup.client().at_download_starts(move |step| {
        if step == "resume" && came.send(()).is_ok() {
            let _ = goes_on.lock().unwrap().recv_timeout(WAIT);
        }
    });
    let client = setup.client().clone();
    let by_itself = tokio::spawn(async move { client.resume_returned_volume_downloads().await });
    tokio::time::timeout(WAIT, comes.recv()).await.unwrap();
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    go_on.send(()).unwrap();
    by_itself.await.unwrap();
    setup.client().at_download_starts(|_| {});
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Paused);
    assert_eq!(still.waiting_for_volume, None);
    setup.look().await;
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!(still.status, DownloadStatus::Paused);

    // A person has the last word.
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after the pause").await;
}

/// Its file work failed because the drive was gone. That is no reason to doubt
/// the cancel, also when a person paused it before or after that was noticed.
#[cfg(unix)]
#[tokio::test]
async fn a_download_that_was_paused_without_its_drive_is_cancelled_cleanly() {
    for noticed in [false, true] {
        let setup = Setup::new(ext4).await.unwrap();
        let id = setup.stalled().await;
        let kept = setup.drive.with_file_name("kept");
        pull(&setup.drive, &kept);
        setup.hub.dropped.notify_waiters();
        if noticed {
            setup
                .until(&id, "it waits for its drive", |now| {
                    now.waiting_for_volume.is_some()
                })
                .await;
        }
        assert!(setup.api.pause_hf_download(&id).await.unwrap());
        wait_for(&setup.api, &id, DownloadStatus::Paused).await;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let now = status(&setup.api, &id).await.unwrap();
            assert_eq!(now.status, DownloadStatus::Paused, "{noticed}: {now:?}");
            assert_eq!((now.error, now.waiting_for_volume), (None, None));
        }
        pull(&kept, &setup.drive);
        assert!(setup.api.cancel_hf_download(&id).await.unwrap());
        let ended = setup
            .until(&id, "it ends", |now| {
                matches!(
                    now.status,
                    DownloadStatus::Cancelled | DownloadStatus::Error
                )
            })
            .await;
        assert_eq!(
            ended.status,
            DownloadStatus::Cancelled,
            "{noticed}: {ended:?}"
        );
    }
}

/// Nothing but the return of the drive is needed, also when the look at all
/// volumes is over or waits for the library.
#[cfg(unix)]
#[tokio::test]
async fn a_waiting_download_looks_for_its_drive_by_itself() {
    let setup = Setup::new(ext4).await.unwrap();
    let (client, library) = (setup.client().clone(), setup.library().clone());
    let keeping = tokio::spawn(async move { client.keep_volume_downloads(library).await });
    let id = setup.stalled().await;
    let kept = setup.drive.with_file_name("kept");
    pull(&setup.drive, &kept);
    setup.hub.dropped.notify_waiters();
    setup
        .until(&id, "it waits for its drive", |now| {
            now.waiting_for_volume.is_some()
        })
        .await;
    std::fs::rename(&kept, &setup.drive).unwrap();
    // The bytes come before anything read the records of the volume. Only the
    // end needs them.
    setup
        .until(&id, "it goes on", |now| now.waiting_for_volume.is_none())
        .await;
    for _ in 0..WAIT.as_millis() / 50 {
        look(&setup.api).await;
        if status(&setup.api, &id).await.unwrap().status == DownloadStatus::Completed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    setup.assert_at_home("by itself").await;
    keeping.abort();
}

/// One start of a model goes to the main drive and one to a volume, in either
/// order. The second looks only when the first one's record is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_to_a_volume_and_one_to_the_main_drive_take_turns() {
    for volume_first in [true, false] {
        let Some(setup) = Setup::new(ext4).await else {
            return;
        };
        let setup = Arc::new(setup);
        let (arrived, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = std::sync::Mutex::new(released);
        setup.client().at_download_starts(move |step| {
            if step == "prepare-download-task" {
                let _ = arrived.send(());
                // Ends at once when the test let go of the other side.
                let _ = released.lock().unwrap().recv_timeout(WAIT);
            }
        });
        let start = |to_volume: bool| {
            let setup = Arc::clone(&setup);
            tokio::spawn(async move {
                let volume = to_volume.then_some(setup.volume.as_str());
                setup.api.start_hf_download_to(&request(), volume).await
            })
        };
        let first = start(volume_first);
        tokio::time::timeout(WAIT, arrivals.recv())
            .await
            .unwrap()
            .unwrap();
        let second = start(!volume_first);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!second.is_finished(), "volume first: {volume_first}");
        assert!(arrivals.try_recv().is_err(), "volume first: {volume_first}");
        drop(release);

        let id = first.await.unwrap().unwrap();
        let (code, reason) = refused(second.await.unwrap());
        assert_eq!(code, VolumeRefusalCode::ModelExistsOnVolume);
        assert!(reason.contains("already being downloaded"), "{reason}");
        assert!(setup.api.cancel_hf_download(&id).await.unwrap());
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    }
}

/// The same files as another model: its ID has another family.
fn request_for(name: &str) -> crate::model_library::DownloadRequest {
    crate::model_library::DownloadRequest {
        family: name.to_lowercase(),
        ..request()
    }
}

static SLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The drive with the name 7 does not answer while it is `SLOW`.
fn slow_ext4(path: &Path) -> FilesystemFacts {
    while SLOW.load(Ordering::SeqCst) && named(path) == Some(7) {
        ASKED.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(10));
    }
    ext4(path)
}

/// A drive that answers slowly holds up the starts to it, and no others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_drive_holds_up_only_the_downloads_to_it() {
    let Some(setup) = Setup::new(slow_ext4).await else {
        return;
    };
    let other = setup.drive.with_file_name("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join(NAME), "8").unwrap();
    let drives = vec![setup.drive.clone(), other.clone()];
    setup
        .library()
        .set_mounted_drives(MountSource::Folders(drives));
    let other = register(&setup.api, &other.join("pumas")).await;
    setup.look().await;
    let setup = Arc::new(setup);
    let start = |name: &'static str, volume: Option<String>| {
        let setup = Arc::clone(&setup);
        tokio::spawn(async move {
            let request = request_for(name);
            let start = setup.api.start_hf_download_to(&request, volume.as_deref());
            start.await
        })
    };
    SLOW.store(true, Ordering::SeqCst);
    let slow = start("Slow", Some(setup.volume.clone()));
    while !ASKED.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let waits = Duration::from_secs(10);
    let to_main = tokio::time::timeout(waits, start("Main", None)).await;
    let to_other = tokio::time::timeout(waits, start("Other", Some(other))).await;
    let waited = !slow.is_finished();
    SLOW.store(false, Ordering::SeqCst);
    let slow = slow.await.unwrap().unwrap();
    let to_main = to_main.expect("one to the main drive starts").unwrap();
    let to_other = to_other.expect("one to another drive starts").unwrap();
    assert!(waited);
    for id in [slow, to_main.unwrap(), to_other.unwrap()] {
        assert!(setup.api.cancel_hf_download(&id).await.unwrap());
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    }
}

/// What the volumes report says about files of a cancelled download.
async fn told_to_stay(setup: &Setup) -> Vec<String> {
    let report = setup.library().list_library_volumes().await.unwrap();
    report
        .issues
        .into_iter()
        .map(|issue| issue.reason)
        .filter(|reason| reason.contains("cancelled download of"))
        .collect()
}

/// The drive was pulled and is back at another place, and another download still
/// holds it as it was. A cancel waits for that one, and does not wait for ever.
#[cfg(unix)]
#[tokio::test]
async fn a_cancel_waits_for_a_download_that_holds_the_pulled_drive() {
    for lets_go in [true, false] {
        let mut setup = Setup::new(ext4).await.unwrap();
        let volume = Some(setup.volume.as_str());
        let other = request_for("Other");
        let other = setup
            .api
            .start_hf_download_to(&other, volume)
            .await
            .unwrap();
        setup
            .until(&other, "its first bytes arrive", |now| {
                now.downloaded_bytes == Some(SENT as u64)
            })
            .await;
        let others = setup.payloads();
        let id = setup.stalled().await;
        let kept = setup.drive.with_file_name("kept");
        std::fs::rename(&setup.drive, &kept).unwrap();
        let drives = MountSource::Folders(vec![kept.clone()]);
        setup.library().set_mounted_drives(drives);
        setup.drive = kept;
        assert!(setup.api.cancel_hf_download(&id).await.unwrap());
        tokio::time::sleep(Duration::from_millis(700)).await;
        if lets_go {
            assert!(setup.api.pause_hf_download(&other).await.unwrap());
            setup
                .until(&other, "it lets go of the drive", |now| {
                    matches!(now.status, DownloadStatus::Paused | DownloadStatus::Error)
                })
                .await;
        }
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
        let notices = status(&setup.api, &id).await.unwrap().notices;
        if lets_go {
            assert_eq!(setup.payloads().len(), 1, "{notices:?}");
            assert_eq!(setup.payloads()[0].file_name(), others[0].file_name());
            assert_eq!(notices, Vec::<String>::new());
            assert_eq!(told_to_stay(&setup).await, Vec::<String>::new());
        } else {
            assert_eq!(setup.payloads().len(), 2);
            assert!(
                notices[0].contains("another download still uses"),
                "{notices:?}"
            );
            let told = told_to_stay(&setup).await;
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(told[0].starts_with(&notices[0]), "{told:?}");
        }
    }
}

#[cfg(unix)]
fn allow(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Nothing proves that a file which cannot be read can be fetched again. It
/// stays, and the download is cancelled.
#[cfg(unix)]
#[tokio::test]
async fn a_download_with_a_file_that_cannot_be_read_is_cancelled() {
    for step in ["download: recorded", "download: placed"] {
        let (setup, id) = Setup::stopped_at(ext4, step).await.unwrap();
        setup.library().stop_volume_work_at(None);
        let folder = setup.payloads().remove(0);
        let file = folder.join(FILES[0].0);
        allow(&file, 0o000);
        if std::fs::read(&file).is_ok() {
            return; // Root reads everything.
        }
        // It fails at the file.
        let _ = setup.api.resume_hf_download(&id).await;
        setup
            .until(&id, "it fails", |now| now.status == DownloadStatus::Error)
            .await;
        assert!(setup.api.cancel_hf_download(&id).await.unwrap(), "{step}");
        wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
        assert!(file.exists() && !folder.join(FILES[1].0).exists(), "{step}");
        let told = told_to_stay(&setup).await;
        assert!(told[0].contains(FILES[0].0), "{step}: {told:?}");
        // Nothing holds the library up, and a person can remove the folder.
        let again = setup.start().await.unwrap();
        wait_for(&setup.api, &again, DownloadStatus::Completed).await;
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(told_to_stay(&setup).await.is_empty(), "{step}");
    }
}

/// The folder in the library has a small file, and the one on the drive that
/// shows that it came with the download cannot be read. It is saved first.
#[cfg(unix)]
#[tokio::test]
async fn a_small_file_that_cannot_be_compared_is_saved_when_a_download_is_cancelled() {
    let (setup, id) = Setup::stopped_at(ext4, "download: placed").await.unwrap();
    setup.library().stop_volume_work_at(None);
    let model = status(&setup.api, &id).await.unwrap().library_model_id;
    let main = setup.library().library_root().join(model.unwrap());
    let there = setup.payloads().remove(0).join("notes.txt");
    std::fs::write(main.join("notes.txt"), "my notes").unwrap();
    std::fs::write(&there, "my notes").unwrap();
    allow(&there, 0o000);
    if std::fs::read(&there).is_ok() {
        return; // Root reads everything.
    }
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    assert!(!main.exists() && there.exists());
    let saved = walkdir::WalkDir::new(setup.library().library_root())
        .into_iter()
        .map(|entry| entry.unwrap().into_path())
        .find(|path| path.ends_with("notes.txt"))
        .expect("the small file is saved");
    assert_eq!(std::fs::read(saved).unwrap(), b"my notes");
    assert_eq!(told_to_stay(&setup).await.len(), 1);
}

/// Pumas knows the checksums of a download only while it runs. After a restart
/// it cannot tell whether someone changed a file, so the files stay.
#[tokio::test]
async fn files_without_a_checksum_stay_with_the_right_reason() {
    let Some((mut setup, id)) = Setup::stopped_at(ext4, "download: recorded").await else {
        return;
    };
    setup.restart().await;
    setup.library().stop_volume_work_at(None);
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    let folder = setup.payloads().remove(0);
    assert!(folder.join(FILES[0].0).exists());
    let told = told_to_stay(&setup).await;
    assert!(told[0].contains("no checksum of"), "{told:?}");
    // The drive is named while it is not connected, too.
    let away = setup.drive.with_file_name("away");
    rename(&setup.drive, &away).await;
    let told = told_to_stay(&setup).await;
    assert!(told[0].contains("may still be on"), "{told:?}");
}

/// The drive fails after the last look at it.
#[cfg(unix)]
#[tokio::test]
async fn a_cancel_ends_when_a_part_cannot_be_removed() {
    let setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    let folder = setup.payloads().remove(0);
    let removals = setup.client().hold_removals().await;
    let (cancelled, ()) = tokio::join!(setup.api.cancel_hf_download(&id), async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        allow(&folder, 0o500);
        drop(removals);
    });
    assert!(cancelled.unwrap());
    if std::fs::write(folder.join("as root"), "").is_ok() {
        return;
    }
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    allow(&folder, 0o700);
    let told = told_to_stay(&setup).await;
    assert!(told[0].contains("could not be removed"), "{told:?}");
    setup.hub.stalls.store(false, Ordering::SeqCst);
    let again = setup.start().await.unwrap();
    wait_for(&setup.api, &again, DownloadStatus::Completed).await;
}

/// The model is on its way to the main drive, and a second download to the
/// same volume needs the space that the first one still fills.
#[tokio::test]
async fn unfinished_downloads_count_before_a_new_one() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let main = setup.api.start_hf_download(&request()).await.unwrap();
    let (code, reason) = refused(setup.start().await);
    assert_eq!(code, VolumeRefusalCode::ModelExistsOnVolume);
    assert!(reason.contains("Resume or cancel"), "{reason}");
    assert!(setup.api.cancel_hf_download(&main).await.unwrap());
    wait_for(&setup.api, &main, DownloadStatus::Cancelled).await;
    drop(setup);

    let setup = Setup::new(ext4).await.unwrap();
    let folder = setup.drive.join("pumas");
    let coming = || {
        setup
            .library()
            .bytes_still_coming_to(&setup.volume, &folder)
            .unwrap()
    };
    assert_eq!(coming(), 0);
    let id = setup.stalled().await;
    let whole = (FIRST.len() + SECOND.len()) as u64;
    let left = coming();
    assert!(left > 0 && left < whole, "{left} of {whole}");
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    assert_eq!(coming(), 0);
}

/// The drive turns read-only while a file arrives. Nothing is lost, and the
/// download goes on when it can be written again.
#[cfg(unix)]
#[tokio::test]
async fn a_drive_that_turns_read_only_fails_the_download_with_a_reason() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new(ext4).await.unwrap();
    let id = setup.stalled().await;
    let folder = setup.payloads().remove(0);
    let allow = |mode| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0o555);
    if std::fs::write(folder.join("probe"), "").is_ok() {
        // This user may write everywhere.
        return;
    }
    setup.hub.dropped.notify_waiters();
    let failed = setup
        .until(&id, "it fails", |now| now.status == DownloadStatus::Error)
        .await;
    assert!(failed.error.is_some());
    assert_eq!(failed.waiting_for_volume, None);
    allow(0o755);
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("written again").await;
}

/// Pumas is killed at each step of finishing. The next start goes on by itself.
#[cfg(target_os = "linux")]
mod killed {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    const PLACE: &str = "PUMAS_TEST_DOWNLOAD_PLACE";
    const HUB: &str = "PUMAS_TEST_DOWNLOAD_HUB";
    const VOLUME: &str = "PUMAS_TEST_DOWNLOAD_VOLUME";
    const HERE: &str = "api::volume_download_tests::killed::download_until_killed";

    #[tokio::test]
    #[ignore = "started by a_killed_download_goes_on_by_itself"]
    async fn download_until_killed() {
        let (Some(top), Ok(hub), Ok(volume)) = (
            std::env::var_os(PLACE).map(PathBuf::from),
            std::env::var(HUB),
            std::env::var(VOLUME),
        ) else {
            return;
        };
        let api = open(&top, &top.join("drive"), exfat, &hub).await;
        look(&api).await;
        let id = api
            .start_hf_download_to(&request(), Some(&volume))
            .await
            .unwrap();
        wait_for(&api, &id, DownloadStatus::Completed).await;
    }

    #[tokio::test]
    async fn a_killed_download_goes_on_by_itself() {
        for step in STEPS {
            let mut setup = Setup::new(exfat).await.unwrap();
            setup.hub.stalls.store(false, Ordering::SeqCst);
            setup.client().shutdown_downloads().await.unwrap();
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", HERE, "--ignored", "--nocapture"])
                .env(PLACE, setup.drive.parent().unwrap())
                .env(HUB, &setup.hub.base)
                .env(VOLUME, &setup.volume)
                .env("PUMAS_TEST_KILL_AT", step)
                .output()
                .await
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.signal(), Some(9), "{step}: {error}");
            setup.restart().await;
            setup.look().await;
            for _ in 0..WAIT.as_millis() / 20 {
                if setup
                    .library()
                    .pending_volume_downloads()
                    .unwrap()
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let left = setup.library().pending_volume_downloads().unwrap();
            assert!(left.is_empty(), "{step}: {left:?}");
            setup.assert_at_home(step).await;
            assert_eq!(setup.asked_for_first(), ["range=None"], "{step}");
        }
    }
}
