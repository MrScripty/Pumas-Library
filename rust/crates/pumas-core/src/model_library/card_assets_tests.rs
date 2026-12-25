use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\npixels";

fn repository() -> CardRepository {
    CardRepository {
        hub: "https://huggingface.co".into(),
        repo_id: "acme/model".into(),
        aliases: Vec::new(),
        revision: "abc123".into(),
    }
}

fn write(dir: &Path, path: &str, bytes: &[u8]) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// What reading the asset behind `reference` gives.
fn open(dir: &Path, reference: &str) -> std::result::Result<Vec<u8>, ModelCardAssetRefusalCode> {
    let card = std::fs::read_to_string(dir.join("README.md")).unwrap();
    let asset = card_assets(dir, "README.md", &card, Some(&repository()))
        .unwrap()
        .into_iter()
        .find(|asset| asset.reference == reference)
        .unwrap_or_else(|| panic!("{reference} is not in the card"));
    open_card_asset(dir, Some("README.md"), Some(&repository()), &asset.id)
        .unwrap()
        .map(|mut opened| {
            let mut bytes = Vec::new();
            opened.file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes.len() as u64, opened.size_bytes);
            bytes
        })
        .map_err(|refusal| refusal.code)
}

#[test]
fn assets_say_where_each_file_is() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    write(dir, "assets/logo.png", PNG);
    write(dir, "page.png", b"<html>not an image</html>");
    write(dir, "docs/guide.md", b"# Guide");
    let body = "![](assets/logo.png) ![](page.png) ![](gone.png) ![](https://example.com/x.png)\n\
                ![](file:///etc/passwd) [g](docs/guide.md) [n](docs/none.md)\n";
    let assets = card_assets(dir, "README.md", body, Some(&repository())).unwrap();
    let summary = assets
        .iter()
        .map(|asset| {
            (
                asset.reference.as_str(),
                asset.kind,
                asset.missing.as_ref().map(|missing| missing.code),
            )
        })
        .collect::<Vec<_>>();
    use ModelCardAssetKind::*;
    use ModelCardAssetMissingCode::*;
    assert_eq!(
        summary,
        [
            ("assets/logo.png", Stored, None),
            ("page.png", Stored, Some(UnsupportedType)),
            ("gone.png", Repository, Some(NotStored)),
            ("https://example.com/x.png", Remote, Some(NotStored)),
            ("file:///etc/passwd", Remote, Some(UnsupportedAddress)),
            ("docs/guide.md", Stored, None),
            ("docs/none.md", Repository, None),
        ]
    );
    assert_eq!(assets[0].media_type.as_deref(), Some("image/png"));
    assert_eq!(assets[0].size_bytes, Some(PNG.len() as u64));
    assert_eq!(assets[0].path.as_deref(), Some("assets/logo.png"));
    assert_eq!(
        assets[2].url.as_deref(),
        Some("https://huggingface.co/acme/model/resolve/abc123/gone.png")
    );
    assert_eq!(assets[4].url, None);
    assert_eq!(
        assets[6].url.as_deref(),
        Some("https://huggingface.co/acme/model/blob/abc123/docs/none.md")
    );
}

#[test]
fn only_media_the_card_embeds_can_be_opened() {
    use ModelCardAssetRefusalCode::*;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("model");
    let dir = dir.as_path();
    write(dir, "logo.png", PNG);
    write(dir, "unnamed.png", PNG);
    write(dir, "metadata.json", PNG);
    write(dir, ".hidden/a.png", PNG);
    write(dir, "weights.safetensors", b"weights");
    write(temp.path(), "outside.png", PNG);
    write(
        dir,
        "README.md",
        b"![](logo.png) ![](metadata.json) ![](.hidden/a.png) ![](weights.safetensors)\n\
          ![](../outside.png) ![](gone.png) [l](unnamed.png) ![](https://example.com/logo.png)\n",
    );
    assert_eq!(open(dir, "logo.png").unwrap(), PNG);
    for reference in [
        "metadata.json",
        ".hidden/a.png",
        "weights.safetensors",
        "../outside.png",
        "gone.png",
        "https://example.com/logo.png",
    ] {
        assert_eq!(open(dir, reference), Err(NotStored), "{reference}");
    }
    // A link's id, a made-up id and a file the card does not name.
    assert_eq!(open(dir, "unnamed.png"), Err(NotACardAsset));
    for id in ["", "logo.png", "00000000000000000000000000000000"] {
        let refusal = open_card_asset(dir, Some("README.md"), None, id)
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.code, NotACardAsset);
    }
    let refusal = open_card_asset(dir, None, None, "x").unwrap().unwrap_err();
    assert_eq!(refusal.code, NotACardAsset);
}

#[cfg(unix)]
#[test]
fn links_and_special_files_are_never_opened() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("model");
    let dir = dir.as_path();
    write(temp.path(), "secret/key.png", PNG);
    write(
        dir,
        "README.md",
        b"![](link.png) ![](folder/key.png) ![](pipe.png)\n",
    );
    std::os::unix::fs::symlink(temp.path().join("secret/key.png"), dir.join("link.png")).unwrap();
    std::os::unix::fs::symlink(temp.path().join("secret"), dir.join("folder")).unwrap();
    nix::unistd::mkfifo(&dir.join("pipe.png"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    for reference in ["link.png", "folder/key.png", "pipe.png"] {
        assert_eq!(
            open(dir, reference),
            Err(ModelCardAssetRefusalCode::NotStored),
            "{reference}"
        );
    }
}
