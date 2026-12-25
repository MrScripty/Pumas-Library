//! Card media through the public API: the backfill's dry run and real run,
//! the fetch after an import, and the setting.

use super::*;
use crate::model_library::card_media::CARD_MEDIA_DIR;
use crate::model_library::CardMediaLimits;
use crate::models::{ModelCardAssetKind, ModelCardAssetMissingCode};
use crate::network::fixtures::FixtureServer;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\npixels";
/// A safetensors file the importer can read: one tensor of one number.
const MODEL: &[u8] =
    b"\x38\0\0\0\0\0\0\0{\"a\":{\"dtype\":\"F32\",\"shape\":[1],\"data_offsets\":[0,4]}}  \0\0\0\0";

struct Fixture {
    hub: Hub,
    web: FixtureServer,
    api: PumasApi,
    _root: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let hub = Hub::start().await;
        let web = FixtureServer::start().await;
        web.serve("/logo.png", PNG);
        web.serve_unsized("/chart.png", PNG);
        let root = tempfile::TempDir::new().unwrap();
        let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
        *api.primary().card_media.fixtures.lock().unwrap() = vec![
            web.address,
            hub.base.trim_start_matches("http://").parse().unwrap(),
        ];
        Self {
            hub,
            web,
            api,
            _root: root,
        }
    }

    fn card(&self) -> String {
        format!(
            "---\nlicense: mit\n---\n![logo]({0}logo.png)\n\n<img src=\"{0}chart.png\">\n\n\
             ![own](assets/own.png)\n\n![gone]({0}gone.png)\n",
            self.web.url("/")
        )
    }

    fn web_paths(&self) -> Vec<String> {
        self.web
            .requests()
            .into_iter()
            .map(|request| request.path)
            .collect()
    }

    async fn stored(&self, model_id: &str) -> Vec<(String, ModelCardAssetKind)> {
        self.api
            .get_model_documents(model_id)
            .await
            .unwrap()
            .model_card
            .unwrap()
            .assets
            .into_iter()
            .map(|asset| {
                let name = asset.reference.rsplit('/').next().unwrap().to_owned();
                (name, asset.kind)
            })
            .collect()
    }

    /// Wait until the background fetch stored something for the model.
    async fn wait_for_media(&self, model_dir: &Path) {
        let manifest = model_dir.join(CARD_MEDIA_DIR).join("assets.json");
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !manifest.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the card media was stored");
    }
}

#[tokio::test]
async fn the_dry_run_measures_the_media_and_stores_nothing() {
    let fixture = Fixture::new().await;
    let card = fixture.card();
    fixture.hub.publish(
        "acme/model",
        COMMIT,
        &[("README.md", card.as_bytes()), ("config.json", b"{}")],
        &[("model.safetensors", WEIGHTS)],
    );
    fixture.hub.route(
        format!("/acme/model/resolve/{COMMIT}/assets/own.png"),
        200,
        PNG,
    );
    let model_dir = install_model(
        &fixture.api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;

    // The card itself is still to come: the dry run reads it from the Hub.
    let dry = fixture
        .api
        .backfill_library_companion_files(true)
        .await
        .unwrap();
    assert_eq!(paths(&dry.models[0]), ["README.md"]);
    let media = dry.models[0].card_media.as_ref().unwrap();
    assert_eq!(media.files.len(), 3, "{media:?}");
    assert_eq!(media.total_bytes, 2 * PNG.len() as u64);
    assert_eq!(media.unknown_size_files, 1);
    assert_eq!(media.skipped.len(), 1);
    assert_eq!(media.skipped[0].code, ModelCardAssetMissingCode::NotFound);
    assert_eq!(
        (dry.card_media_files, dry.card_media_bytes),
        (3, 2 * PNG.len() as u64)
    );
    assert_eq!(dry.card_media_unknown_size_files, 1);
    assert_eq!(dry.card_media_skipped, 1);
    assert_eq!(dry.file_count, 1, "the companion figures are as before");
    assert!(!model_dir.join(CARD_MEDIA_DIR).exists());
    assert_eq!(staging_dirs(&fixture.api), 0);

    let real = fixture
        .api
        .backfill_library_companion_files(false)
        .await
        .unwrap();
    assert_eq!(real.card_media_files, 3);
    assert_eq!(real.card_media_bytes, 3 * PNG.len() as u64);
    use ModelCardAssetKind::*;
    assert_eq!(
        fixture.stored("llm/acme/model").await,
        [
            ("logo.png".into(), Stored),
            ("chart.png".into(), Stored),
            ("own.png".into(), Stored),
            ("gone.png".into(), Remote),
        ]
    );
    assert!(
        !model_dir.join("assets").exists(),
        "card media never fills in repository files"
    );
    assert_eq!(staging_dirs(&fixture.api), 0);

    let again = fixture
        .api
        .backfill_library_companion_files(true)
        .await
        .unwrap();
    assert_eq!(again.card_media_files, 0);
    assert_eq!(again.models[0].card_media.as_ref().unwrap().stored_files, 3);
}

#[tokio::test]
async fn a_model_without_a_repository_still_gets_its_cards_media() {
    let fixture = Fixture::new().await;
    let model_dir = install_model(&fixture.api, "llm/acme/local", None, None, None).await;
    std::fs::write(model_dir.join("README.md"), fixture.card()).unwrap();
    let report = fixture
        .api
        .backfill_model_companion_files("llm/acme/local", false)
        .await
        .unwrap();
    let model = &report.models[0];
    assert_eq!(model.reason, Some(CompanionBackfillReason::NoRepoId));
    let media = model.card_media.as_ref().unwrap();
    assert_eq!(media.files.len(), 2);
    let skipped = media
        .skipped
        .iter()
        .map(|skipped| skipped.code)
        .collect::<Vec<_>>();
    assert_eq!(
        skipped,
        [
            ModelCardAssetMissingCode::NoSource,
            ModelCardAssetMissingCode::NotFound
        ]
    );
}

#[tokio::test]
async fn an_import_fetches_its_media_and_an_existing_model_is_left_alone() {
    let fixture = Fixture::new().await;
    let existing = install_model(&fixture.api, "llm/acme/old", None, None, None).await;
    std::fs::write(existing.join("README.md"), fixture.card()).unwrap();
    let new = fixture
        .api
        .primary()
        .model_library
        .library_root()
        .join("llm/acme/new");
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(new.join("model.safetensors"), MODEL).unwrap();
    std::fs::write(new.join("README.md"), fixture.card()).unwrap();
    let spec = |model_dir: &Path| crate::model_library::InPlaceImportSpec {
        model_dir: model_dir.to_path_buf(),
        official_name: "New".into(),
        family: "acme".into(),
        model_type: Some("llm".into()),
        repo_id: None,
        download_request: None,
        known_sha256: None,
        compute_hashes: false,
        expected_files: None,
        pipeline_tag: None,
        huggingface_evidence: None,
        release_date: None,
        download_url: None,
        model_card_json: None,
        license_status: None,
        source_unavailable: None,
    };
    let imported = fixture
        .api
        .import_model_in_place(&spec(&new))
        .await
        .unwrap();
    assert!(imported.success, "{imported:?}");
    fixture.wait_for_media(&new).await;
    assert_eq!(
        fixture.stored("llm/acme/new").await[0].1,
        ModelCardAssetKind::Stored
    );

    // A folder brought in with its record is new to the library too.
    let brought = new.with_file_name("brought");
    std::fs::create_dir(&brought).unwrap();
    for file in ["model.safetensors", "README.md"] {
        std::fs::copy(new.join(file), brought.join(file)).unwrap();
    }
    let record = std::fs::read_to_string(new.join("metadata.json")).unwrap();
    std::fs::write(
        brought.join("metadata.json"),
        record.replace("acme/new", "acme/brought"),
    )
    .unwrap();
    let imported = fixture.api.import_model_in_place(&spec(&brought)).await;
    assert!(imported.as_ref().unwrap().success, "{imported:?}");
    fixture.wait_for_media(&brought).await;

    // Neither reading a card, adopting orphans nor importing a model that is
    // already in the library fetches anything.
    let before = fixture.web_paths().len();
    for model_dir in [&existing, &new] {
        let again = fixture.api.import_model_in_place(&spec(model_dir)).await;
        assert!(again.unwrap().success);
    }
    fixture.stored("llm/acme/old").await;
    fixture.api.adopt_orphan_models().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(fixture.web_paths().len(), before);
    assert!(!existing.join(CARD_MEDIA_DIR).exists());
}

#[tokio::test]
async fn the_dry_run_asks_for_no_more_files_than_the_limit_allows() {
    let fixture = Fixture::new().await;
    let model_dir = install_model(&fixture.api, "llm/acme/local", None, None, None).await;
    let card = (0..200)
        .map(|at| format!("![]({})\n", fixture.web.url(&format!("/gone-{at}.png"))))
        .collect::<String>();
    std::fs::write(
        model_dir.join("README.md"),
        format!("{}\n{card}", fixture.card()),
    )
    .unwrap();
    let limits = CardMediaLimits {
        max_files: 1,
        ..CardMediaLimits::default()
    };
    fixture.api.set_card_media_settings(limits).await.unwrap();
    let report = fixture
        .api
        .backfill_model_companion_files("llm/acme/local", true)
        .await
        .unwrap();
    let media = report.models[0].card_media.as_ref().unwrap();
    assert_eq!(media.files.len(), 1);
    assert_eq!(media.skipped.len(), 203);
    let asked = fixture.web_paths().len();
    assert!(asked < 30, "{asked} files were asked for");
}

#[tokio::test]
async fn new_limits_replace_a_damaged_setting() {
    let fixture = Fixture::new().await;
    let path = &fixture.api.primary().card_media.settings_path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "{").unwrap();
    assert!(fixture.api.get_card_media_settings().await.is_err());
    let limits = CardMediaLimits::default();
    fixture.api.set_card_media_settings(limits).await.unwrap();
    let read = fixture.api.get_card_media_settings().await.unwrap();
    assert_eq!(read.limits, limits);
}

#[tokio::test]
async fn media_goes_when_its_card_no_longer_shows_any() {
    let fixture = Fixture::new().await;
    let model_dir = install_model(&fixture.api, "llm/acme/local", None, None, None).await;
    std::fs::write(model_dir.join("README.md"), fixture.card()).unwrap();
    let media = || {
        std::fs::read_dir(model_dir.join(CARD_MEDIA_DIR))
            .unwrap()
            .count()
    };
    let backfill = || {
        fixture
            .api
            .backfill_model_companion_files("llm/acme/local", false)
    };
    backfill().await.unwrap();
    assert!(media() > 1);
    std::fs::write(model_dir.join("README.md"), "No images").unwrap();
    backfill().await.unwrap();
    assert_eq!(media(), 1, "only the manifest is left");
}

#[tokio::test]
async fn the_setting_is_kept_and_zero_turns_saving_off() {
    let fixture = Fixture::new().await;
    let model_dir = install_model(&fixture.api, "llm/acme/local", None, None, None).await;
    std::fs::write(model_dir.join("README.md"), fixture.card()).unwrap();
    let defaults = CardMediaLimits::default();
    let read = fixture.api.get_card_media_settings().await.unwrap();
    assert_eq!((read.limits, read.defaults), (defaults, defaults));

    let off = CardMediaLimits {
        max_bytes: 0,
        ..defaults
    };
    let saved = fixture.api.set_card_media_settings(off).await.unwrap();
    assert_eq!(saved.limits, off);
    let report = fixture
        .api
        .backfill_model_companion_files("llm/acme/local", false)
        .await
        .unwrap();
    let media = report.models[0].card_media.as_ref().unwrap();
    assert!(media.message.as_ref().unwrap().contains("turned off"));
    assert_eq!(fixture.web_paths(), Vec::<String>::new());

    let small = CardMediaLimits {
        max_bytes: 1000,
        max_files: 1,
    };
    fixture.api.set_card_media_settings(small).await.unwrap();
    assert_eq!(
        fixture.api.get_card_media_settings().await.unwrap().limits,
        small
    );
    let report = fixture
        .api
        .backfill_model_companion_files("llm/acme/local", false)
        .await
        .unwrap();
    let media = report.models[0].card_media.as_ref().unwrap();
    assert_eq!(media.files.len(), 1);
    assert!(media
        .skipped
        .iter()
        .any(|skipped| skipped.code == ModelCardAssetMissingCode::OverLimit));
}

#[tokio::test]
async fn a_completed_download_fetches_its_cards_media() {
    let fixture = Fixture::new().await;
    let card = fixture.card();
    fixture.hub.publish(
        "acme/model",
        COMMIT,
        &[("README.md", card.as_bytes()), ("config.json", b"{}")],
        &[("model.safetensors", MODEL)],
    );
    fixture.hub.route(
        "/api/models/acme/model/revision/main",
        200,
        format!(r#"{{"modelId":"acme/model","sha":"{COMMIT}"}}"#),
    );
    let api = &fixture.api;
    let download = api
        .start_hf_download(&crate::model_library::DownloadRequest {
            repo_id: "acme/model".into(),
            family: "acme".into(),
            official_name: "model".into(),
            model_type: Some("llm".into()),
            quant: None,
            filename: None,
            filenames: Some(vec!["model.safetensors".into(), "README.md".into()]),
            pipeline_tag: Some("text-generation".into()),
            bundle_format: None,
            pipeline_class: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let progress = api.get_hf_download_progress(&download).await.unwrap();
            let progress = progress.expect("the download is known");
            match progress.status {
                crate::models::DownloadStatus::Completed => return,
                crate::models::DownloadStatus::Error => panic!("{progress:?}"),
                _ => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    let models = api.primary().model_library.list_models().await.unwrap();
    let [model] = models.as_slice() else {
        panic!("one model: {models:?}")
    };
    let model_dir = api.primary().model_library.library_root().join(&model.id);
    fixture.wait_for_media(&model_dir).await;
    let stored = fixture.stored(&model.id).await;
    assert_eq!(
        stored
            .iter()
            .filter(|(_, kind)| *kind == ModelCardAssetKind::Stored)
            .count(),
        2,
        "{stored:?}"
    );
    api.shutdown_downloads().await.unwrap();
}
