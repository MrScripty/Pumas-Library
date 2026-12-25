use super::*;
use crate::model_library::card_assets::{card_assets, open_card_asset, OpenedCardAsset};
use crate::models::{ModelCardAsset, ModelCardAssetKind, ModelCardAssetRefusalCode};
use crate::network::fixtures::FixtureServer;
use crate::network::HubAccess;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\npixels";
const GIF: &[u8] = b"GIF89a frames";
const HUB: &str = "https://huggingface.co";

struct Model {
    _root: tempfile::TempDir,
    dir: std::path::PathBuf,
    stage: std::path::PathBuf,
    repository: CardRepository,
    server: FixtureServer,
}

impl Model {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let (dir, stage) = (root.path().join("model"), root.path().join("stage"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        Self {
            _root: root,
            dir,
            stage,
            repository: CardRepository {
                hub: HUB.into(),
                repo_id: "acme/model".into(),
                aliases: Vec::new(),
                revision: "one".into(),
            },
            server: FixtureServer::start().await,
        }
    }

    /// `card` with `{}` as the fixture server's address.
    fn card(&self, card: &str) -> String {
        let address = self.server.url("").to_string();
        let card = card.replace("{}", address.trim_end_matches('/'));
        std::fs::write(self.dir.join("README.md"), &card).unwrap();
        card
    }

    fn plan(&self, card: &str) -> CardMediaPlan {
        plan_card_media(
            &self.dir,
            &CardSource {
                path: "README.md",
                content: card,
                repository: Some(&self.repository),
                arriving: &BTreeSet::new(),
            },
        )
        .unwrap()
    }

    /// Fetch and store what the card needs; the reasons of what was skipped.
    async fn save(
        &self,
        card: &str,
        limits: CardMediaLimits,
    ) -> Vec<(String, ModelCardAssetMissingCode)> {
        let fetcher = PublicFetcher::with_fixtures(
            HubAccess {
                base: Url::parse(HUB).unwrap(),
                authorization: None,
            },
            [self.server.address],
        );
        let mut plan = self.plan(card);
        let mut budget = MediaBudget::new(limits, &plan);
        let mut skipped = Vec::new();
        let mut outcomes = Vec::new();
        for wanted in std::mem::take(&mut plan.wanted) {
            let received = receive_media(&fetcher, &wanted, &self.stage, &mut budget).await;
            if let Err(refusal) = &received {
                skipped.push((wanted.reference.clone(), refusal.code));
            }
            outcomes.push((wanted, received));
        }
        place_card_media(&self.dir, &self.stage, plan, outcomes).unwrap();
        skipped
    }

    fn assets(&self, card: &str) -> Vec<ModelCardAsset> {
        card_assets(&self.dir, "README.md", card, Some(&self.repository)).unwrap()
    }

    fn read(&self, id: &str) -> std::result::Result<Vec<u8>, ModelCardAssetRefusalCode> {
        open_card_asset(&self.dir, &["README.md"], Some(&self.repository), id)
            .unwrap()
            .map(OpenedCardAsset::read)
            .map_err(|refusal| refusal.code)
    }

    fn media_files(&self) -> Vec<String> {
        let mut names = std::fs::read_dir(self.dir.join(CARD_MEDIA_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != MANIFEST)
            .collect::<Vec<_>>();
        names.sort();
        names
    }
}

fn limits(max_bytes: u64, max_files: u32) -> CardMediaLimits {
    CardMediaLimits {
        max_bytes,
        max_files,
    }
}

#[tokio::test]
async fn fetched_media_is_stored_beside_the_card_and_moves_with_it() {
    let mut model = Model::new().await;
    model.server.serve("/logo.png", PNG);
    model.server.serve("/same.png", PNG);
    model.server.serve("/page.png", b"<html>sign in</html>");
    let card = model.card(
        "![a]({}/logo.png) ![b]({}/logo.png#dark) ![c]({}/same.png)\n\n\
         ![d]({}/page.png) ![e]({}/gone.png) ![f](file:///etc/passwd)",
    );
    let skipped = model.save(&card, CardMediaLimits::default()).await;
    assert_eq!(
        skipped.iter().map(|(_, code)| *code).collect::<Vec<_>>(),
        [
            ModelCardAssetMissingCode::UnsupportedType,
            ModelCardAssetMissingCode::NotFound
        ]
    );
    assert_eq!(model.server.requests().len(), 4, "one request per file");
    assert_eq!(model.media_files().len(), 1, "one copy per content");

    // The whole folder moves, and nothing in it names its old place.
    let moved = model.dir.with_file_name("moved");
    std::fs::rename(&model.dir, &moved).unwrap();
    model.dir = moved;
    let assets = model.assets(&card);
    for asset in &assets[..3] {
        assert_eq!(asset.kind, ModelCardAssetKind::Stored, "{asset:?}");
        assert_eq!(asset.media_type.as_deref(), Some("image/png"));
        assert!(asset.path.as_ref().unwrap().starts_with(CARD_MEDIA_DIR));
        assert_eq!(model.read(&asset.id).unwrap(), PNG);
    }
    let codes = assets[3..]
        .iter()
        .map(|asset| asset.missing.as_ref().unwrap().code)
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        [
            ModelCardAssetMissingCode::UnsupportedType,
            ModelCardAssetMissingCode::NotFound,
            ModelCardAssetMissingCode::UnsupportedAddress,
        ]
    );
    assert_eq!(
        model.read(&assets[4].id),
        Err(ModelCardAssetRefusalCode::NotStored)
    );

    // A second run asks only for what is still missing.
    model.server.serve("/gone.png", GIF);
    assert_eq!(model.save(&card, CardMediaLimits::default()).await.len(), 1);
    assert_eq!(model.server.requests().len(), 6);
    assert_eq!(model.assets(&card)[4].kind, ModelCardAssetKind::Stored);
}

#[tokio::test]
async fn an_svg_is_saved_only_when_it_can_be_shown() {
    let model = Model::new().await;
    let badge = "<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
    let endless =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><g id=\"a\"><use href=\"#a\"/></g></svg>";
    model.server.serve("/badge", badge.as_bytes());
    model.server.serve("/endless", endless.as_bytes());
    let card = model.card("![]({}/badge) ![]({}/endless) ![](data:image/svg+xml,%3Csvg/%3E)");
    let skipped = model.save(&card, CardMediaLimits::default()).await;
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].1, ModelCardAssetMissingCode::UnsupportedType);
    let [file] = &model.media_files()[..] else {
        panic!("{:?}", model.media_files())
    };
    assert!(file.ends_with(".svg"), "{file}");
    let missing = model.assets(&card)[1].missing.clone().unwrap();
    assert!(missing.message.contains("<use>"), "{missing:?}");
}

#[tokio::test]
async fn a_repository_file_is_used_in_place_and_never_written() {
    let model = Model::new().await;
    std::fs::create_dir(model.dir.join("assets")).unwrap();
    std::fs::write(model.dir.join("assets/logo.png"), PNG).unwrap();
    std::fs::write(model.dir.join("assets/broken.png"), b"weights").unwrap();
    let card = model.card(&format!(
        "![](assets/logo.png) ![]({HUB}/acme/model/resolve/main/assets/logo.png) \
         ![](assets/broken.png) ![](assets/absent.png)"
    ));
    let plan = model.plan(&card);
    assert_eq!(plan.present, 1);
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(
        plan.skipped[0].refusal.code,
        ModelCardAssetMissingCode::UnsupportedType
    );
    let [wanted] = plan.wanted.as_slice() else {
        panic!("{:?}", plan.wanted)
    };
    assert_eq!(
        wanted.url.as_str(),
        "https://huggingface.co/acme/model/resolve/one/assets/absent.png"
    );
    assert!(wanted.own_repository);
    assert_eq!(
        std::fs::read(model.dir.join("assets/broken.png")).unwrap(),
        b"weights"
    );
}

#[tokio::test]
async fn the_limits_hold_whatever_size_the_server_gives() {
    let model = Model::new().await;
    let large = [PNG, &[0; 5000]].concat();
    model.server.serve("/large.png", &large);
    model.server.serve_unsized("/unsized.png", &large);
    model.server.serve("/a.png", PNG);
    model.server.serve("/b.gif", GIF);
    let card = model.card("![]({}/large.png) ![]({}/unsized.png) ![]({}/a.png) ![]({}/b.gif)");
    let skipped = model.save(&card, limits(1000, 1)).await;
    assert_eq!(
        skipped.iter().map(|(_, code)| *code).collect::<Vec<_>>(),
        [ModelCardAssetMissingCode::OverLimit; 3]
    );
    assert_eq!(model.media_files().len(), 1);
    assert!(
        !model.stage.join("receiving").exists(),
        "a stopped transfer leaves nothing"
    );
    assert!(model.assets(&card)[0]
        .missing
        .as_ref()
        .unwrap()
        .message
        .contains("card media setting"));

    // What is stored counts, and a larger setting fetches the rest.
    let skipped = model.save(&card, limits(1000, 1)).await;
    assert_eq!(skipped.len(), 3);
    assert_eq!(model.save(&card, limits(20_000, 10)).await, []);
    assert_eq!(model.media_files().len(), 3);
}

#[tokio::test]
async fn files_that_are_not_saved_are_limited_too() {
    let model = Model::new().await;
    let endless = [PNG, &[0; 5000]].concat();
    let mut card = String::new();
    for at in 0..60 {
        model.server.serve_unsized(&format!("/{at}.png"), &endless);
        card.push_str(&format!("![]({{}}/{at}.png)\n"));
    }
    let card = model.card(&card);
    let skipped = model.save(&card, limits(1000, 5)).await;
    assert_eq!(skipped.len(), 60);
    assert_eq!(model.server.requests().len(), 5 + SPARE_FILES);

    let mut budget = MediaBudget::new(limits(1000, 100), &CardMediaPlan::default());
    budget.fail(1000 + SPARE_BYTES);
    assert_eq!(
        budget.attempt(FILE_DEADLINE).unwrap_err().code,
        ModelCardAssetMissingCode::OverLimit
    );
    let mut budget = MediaBudget::new(limits(u64::MAX, 100), &CardMediaPlan::default());
    assert_eq!(budget.attempt(FILE_DEADLINE), Ok(FILE_DEADLINE));
    budget.until = tokio::time::Instant::now();
    assert_eq!(
        budget.attempt(FILE_DEADLINE).unwrap_err().code,
        ModelCardAssetMissingCode::Unreachable
    );
}

#[tokio::test]
async fn a_huge_manifest_is_not_read() {
    let model = Model::new().await;
    model.server.serve("/a.png", PNG);
    let card = model.card("![]({}/a.png)");
    model.save(&card, CardMediaLimits::default()).await;
    let held = held(&model.dir).unwrap();
    assert_eq!(read_manifest(&held).unwrap().assets.len(), 1);
    // Still valid JSON: only its size differs.
    let path = model.dir.join(CARD_MEDIA_DIR).join(MANIFEST);
    let mut manifest = std::fs::read(&path).unwrap();
    manifest.resize(MAX_MANIFEST_BYTES as usize + 1, b' ');
    std::fs::write(&path, manifest).unwrap();
    assert_eq!(read_manifest(&held).unwrap().assets.len(), 0);
}

#[tokio::test]
async fn files_a_crash_left_in_the_media_folder_are_removed() {
    let model = Model::new().await;
    model.server.serve("/a.png", PNG);
    let card = model.card("![]({}/a.png)");
    let media = model.dir.join(CARD_MEDIA_DIR);
    std::fs::create_dir(&media).unwrap();
    let placed = format!("{}.gif", "0".repeat(64));
    for name in [placed.as_str(), &temporary_name(), "note.txt"] {
        std::fs::write(media.join(name), GIF).unwrap();
    }
    model.save(&card, CardMediaLimits::default()).await;
    let left = model.media_files();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(media.join("note.txt").exists(), "not Pumas's own");
}

#[tokio::test]
async fn media_a_changed_card_no_longer_uses_is_removed() {
    let mut model = Model::new().await;
    model.server.serve("/a.png", PNG);
    model.server.serve("/b.gif", GIF);
    let card = model.card("![]({}/a.png) ![]({}/b.gif)");
    model.save(&card, CardMediaLimits::default()).await;
    assert_eq!(model.media_files().len(), 2);
    assert!(!model.plan(&card).outdated);
    let card = model.card("![]({}/b.gif)");
    let plan = model.plan(&card);
    assert!(plan.outdated && plan.wanted.is_empty());
    let card = model.card("![]({}/b.gif) ![](new.png)");
    model.save(&card, CardMediaLimits::default()).await;
    assert_eq!(model.media_files().len(), 1);
    assert_eq!(model.assets(&card)[0].kind, ModelCardAssetKind::Stored);

    // A repository file belongs to the revision it was read at.
    let wanted = model.plan(&card).wanted;
    let [new] = wanted.as_slice() else {
        panic!("{wanted:?}")
    };
    std::fs::write(model.stage.join("staged"), PNG).unwrap();
    let staged = StagedMedia {
        file: format!("{}.png", hex::encode(Sha256::digest(PNG))),
        size_bytes: PNG.len() as u64,
        media_type: "image/png",
    };
    std::fs::rename(model.stage.join("staged"), model.stage.join(&staged.file)).unwrap();
    place_card_media(
        &model.dir,
        &model.stage,
        model.plan(&card),
        vec![(new.clone(), Ok(staged))],
    )
    .unwrap();
    assert_eq!(model.assets(&card)[1].kind, ModelCardAssetKind::Stored);
    model.repository.revision = "two".into();
    assert_eq!(model.assets(&card)[1].kind, ModelCardAssetKind::Repository);
    assert_eq!(model.plan(&card).wanted.len(), 1);
}

#[tokio::test]
async fn a_manifest_from_elsewhere_reaches_nothing_but_stored_media() {
    let model = Model::new().await;
    let card = model.card("![]({}/a.png)");
    let media = model.dir.join(CARD_MEDIA_DIR);
    std::fs::create_dir(&media).unwrap();
    std::fs::write(model.dir.join("model.safetensors"), PNG).unwrap();
    let write = |file: &str, size: usize| {
        let key = model.server.url("/a.png").to_string();
        std::fs::write(
            media.join(MANIFEST),
            serde_json::json!({"version": 1, "assets": {key: {
                "source_url": "x", "fetched_at": "x", "state": "stored",
                "file": file, "size_bytes": size, "media_type": "image/png",
            }}})
            .to_string(),
        )
        .unwrap();
    };
    for file in [
        "../model.safetensors",
        "/etc/passwd",
        "assets.json",
        "..",
        "",
    ] {
        write(file, PNG.len());
        let asset = &model.assets(&card)[0];
        assert_ne!(asset.kind, ModelCardAssetKind::Stored, "{file}");
        assert_eq!(
            model.read(&asset.id),
            Err(ModelCardAssetRefusalCode::NotStored),
            "{file}"
        );
    }
    let name = format!("{}.png", "a".repeat(64));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../model.safetensors", media.join(&name)).unwrap();
        write(&name, PNG.len());
        assert_ne!(model.assets(&card)[0].kind, ModelCardAssetKind::Stored);
        std::fs::remove_file(media.join(&name)).unwrap();
    }
    // The stored bytes say what a file is, not the manifest.
    std::fs::write(media.join(&name), b"<script>alert(1)</script>").unwrap();
    write(&name, 25);
    let asset = &model.assets(&card)[0];
    assert_eq!(asset.media_type, None);
    assert_eq!(
        model.read(&asset.id),
        Err(ModelCardAssetRefusalCode::NotStored)
    );

    for broken in ["", "[]", "{\"version\":1}", "{\"version\":1,\"assets\":7}"] {
        std::fs::write(media.join(MANIFEST), broken).unwrap();
        assert_eq!(model.plan(&card).wanted.len(), 1, "{broken}");
    }
    std::fs::write(media.join(MANIFEST), "{\"version\":2}").unwrap();
    assert!(read_manifest(&held(&model.dir).unwrap()).is_err());
    assert_eq!(model.assets(&card).len(), 1, "the card can still be shown");
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_media_folder_is_neither_read_nor_written() {
    let model = Model::new().await;
    model.server.serve("/a.png", PNG);
    let card = model.card("![]({}/a.png)");
    let outside = model.dir.with_file_name("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, model.dir.join(CARD_MEDIA_DIR)).unwrap();
    let plan = model.plan(&card);
    assert!(place_card_media(&model.dir, &model.stage, plan, Vec::new()).is_err());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn only_digest_names_are_media_files() {
    let digest = "0123456789abcdef".repeat(4);
    assert!(is_media_file_name(&format!("{digest}.png")));
    for name in [
        digest.clone(),
        format!("{digest}."),
        format!("{digest}.PNG"),
        format!("{digest}.png/x"),
        format!("{digest}.p.g"),
        format!("{}.png", digest.to_uppercase()),
        "assets.json".into(),
    ] {
        assert!(!is_media_file_name(&name), "{name}");
    }
}
