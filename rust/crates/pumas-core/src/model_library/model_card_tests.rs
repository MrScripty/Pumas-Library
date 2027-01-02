use super::*;
use serde_json::json;

fn references(body: &str) -> Vec<(String, ReferenceUse)> {
    card_references(body)
        .into_iter()
        .map(|found| (found.reference, found.used_as))
        .collect()
}

fn repository() -> CardRepository {
    CardRepository {
        hub: "https://huggingface.co".into(),
        repo_id: "acme/model".into(),
        aliases: vec!["acme/old-name".into()],
        revision: "abc123".into(),
    }
}

fn resolve(reference: &str, used_as: ReferenceUse) -> ReferenceTarget {
    resolve_reference(
        &CardReference {
            reference: reference.into(),
            used_as,
        },
        "README.md",
        Some(&repository()),
    )
}

#[test]
fn front_matter_is_separated_from_the_text_to_render() {
    let card = split_card(
        "\u{feff}---\r\nlicense: mit\r\ntags:\r\n- a\r\n- b\r\nnested: {x: 1, y: true}\r\n---\r\n# Card\r\n",
    );
    assert_eq!(card.body, "# Card\r\n");
    assert_eq!(
        serde_json::Value::Object(card.front_matter.unwrap()),
        json!({"license": "mit", "tags": ["a", "b"], "nested": {"x": 1, "y": true}})
    );
    assert_eq!(card.front_matter_error, None);

    for whole in [
        "# No front matter\n",
        "",
        "---\nnever closed: true\n",
        // Two thematic breaks around prose.
        "---\nJust a sentence.\n---\nMore.\n",
        "text\n---\na: 1\n---\n",
    ] {
        assert_eq!(
            split_card(whole),
            CardText {
                body: whole,
                ..CardText::default()
            },
            "{whole:?}"
        );
    }
    assert_eq!(split_card("---\n---\nbody").body, "body");
    // The closing line may carry a comment, as YAML allows.
    let commented = split_card("---\nlicense: mit\n--- # end\n# Card\n");
    assert_eq!(commented.body, "# Card\n");
    assert_eq!(commented.front_matter.unwrap()["license"], "mit");
    // `----` inside the block does not close it.
    assert_eq!(split_card("---\na: |\n  ----\n---\nbody").body, "body");
}

#[test]
fn unreadable_front_matter_is_reported_and_left_out_of_the_body() {
    let card = split_card("---\nlicense: [mit\n---\n# Card\n");
    assert_eq!(card.body, "# Card\n");
    assert_eq!(card.front_matter, None);
    assert!(card.front_matter_error.unwrap().contains("not valid YAML"));
}

#[test]
fn hostile_front_matter_is_refused_before_it_is_loaded() {
    // Ten levels of ten aliases each: ten billion nodes when loaded.
    let mut bomb = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
    for level in 1..10 {
        let aliases = vec![format!("*a{}", level - 1); 10].join(", ");
        bomb.push_str(&format!("a{level}: &a{level} [{aliases}]\n"));
    }
    let card = format!("---\n{bomb}---\nbody");
    let card = split_card(&card);
    assert_eq!(card.body, "body");
    assert!(card.front_matter_error.unwrap().contains("aliases expand"));

    // One long text copied many times.
    let copies = format!(
        "---\ntext: &t {}\nall: [{}]\n---\nbody",
        "x".repeat(10_000),
        vec!["*t"; 1_000].join(", ")
    );
    assert!(split_card(&copies).front_matter_error.is_some());

    // Compact nesting: one level for every two bytes.
    let deep = format!("---\n{}x\n---\nbody", "- ".repeat(200_000));
    assert!(split_card(&deep)
        .front_matter_error
        .unwrap()
        .contains("levels deep"));

    // The deepest front matter that is accepted.
    let nested = |levels: usize| {
        format!(
            "---\na: {}x{}\n---\n",
            "[".repeat(levels),
            "]".repeat(levels)
        )
    };
    assert!(split_card(&nested(MAX_FRONT_MATTER_DEPTH))
        .front_matter_error
        .is_some());
    assert!(split_card(&nested(MAX_FRONT_MATTER_DEPTH - 1))
        .front_matter
        .is_some());

    // Ordinary aliases stay readable.
    let ordinary = split_card("---\na: &a [1, 2]\nb: *a\n---\n");
    assert_eq!(ordinary.front_matter.unwrap()["b"], json!([1, 2]));
}

#[test]
fn references_come_from_markdown_and_raw_html() {
    use ReferenceUse::*;
    let body = r#"
![logo](assets/logo.png "Title") and [guide](docs/guide.md), [web](https://example.com),
[section](#usage), <https://example.org>, [mail](mailto:a@example.com)

![by name][ref]

[ref]: <with space.png>

<div align="center">
  <img
    src="https://example.com/a.png?x=1&amp;y=2" width="40%">
  <video controls poster="poster.jpg"><source src="demo.mp4"></video>
</div>

| a | b |
|---|---|
| ![cell](cell.webp) | <img src='inline.gif'/> |

<audio src="voice.wav"></audio> again ![logo](assets/logo.png)
"#;
    assert_eq!(
        references(body),
        [
            ("assets/logo.png".to_string(), Image),
            ("docs/guide.md".to_string(), Link),
            ("with space.png".to_string(), Image),
            ("https://example.com/a.png?x=1&y=2".to_string(), Image),
            ("poster.jpg".to_string(), Image),
            ("demo.mp4".to_string(), Video),
            ("cell.webp".to_string(), Image),
            ("inline.gif".to_string(), Image),
            ("voice.wav".to_string(), Audio),
        ]
    );
}

#[test]
fn code_comments_and_embedded_data_name_no_files() {
    assert_eq!(
        references(
            "```html\n<img src=\"x.png\">\n```\n\n`![a](b.png)`\n\n<!-- <img src=\"c.png\"> -->\n\n\
             ![d](data:image/png;base64,AAAA)\n\n<script src=\"evil.js\"></script>\n\
             <iframe src=\"https://example.com\"></iframe>\n"
        ),
        []
    );
}

#[test]
fn an_embedded_svg_is_read_as_the_page_would() {
    let expected = Some(b"<svg a='?'/>".to_vec());
    for address in [
        "data:image/svg+xml,<svg a='?'/>",
        "data:image/svg+xml,%3Csvg%20a='?'/%3E",
        "DATA:image/s\nvg+xml;charset=utf-8,<svg a='?'/>#fragment",
        "data:image/svg+xml;base64,PHN2ZyBhPSc/Jy8+",
        "data:image/svg+xml;charset=utf-8;base64,PHN2 ZyBhPSc%2FJy8%2B",
    ] {
        assert_eq!(embedded_svg(address), expected, "{address}");
        assert_eq!(
            references(&format!("<img src=\"{address}\">")).len(),
            1,
            "{address}"
        );
    }
    for address in ["data:image/png,<svg/>", "data:image/svg+xml", "logo.svg"] {
        assert_eq!(embedded_svg(address), None, "{address}");
    }
}

#[test]
fn relative_references_stay_inside_the_repository() {
    let file = |reference: &str| match resolve(reference, ReferenceUse::Image) {
        ReferenceTarget::Repository { path, url } => (path, url.unwrap().to_string()),
        other => panic!("{reference}: {other:?}"),
    };
    assert_eq!(
        file("./assets/My%20logo.png?raw=true#x"),
        (
            "assets/My logo.png".into(),
            "https://huggingface.co/acme/model/resolve/abc123/assets/My%20logo.png".into()
        )
    );
    assert_eq!(file("a/../b.png").0, "b.png");
    for refused in [
        "../secret.png",
        "a/../../secret.png",
        "%2e%2e/secret.png",
        "..%2fsecret.png",
        "a\\..\\..\\secret.png",
        "assets/",
        "?raw=true",
        "a%00.png",
    ] {
        assert!(
            matches!(
                resolve(refused, ReferenceUse::Image),
                ReferenceTarget::Refused(_)
            ),
            "{refused}"
        );
    }
    // A card in a folder resolves from that folder.
    let nested = resolve_reference(
        &CardReference {
            reference: "../logo.png".into(),
            used_as: ReferenceUse::Image,
        },
        "docs/README.md",
        None,
    );
    assert_eq!(
        nested,
        ReferenceTarget::Repository {
            path: "logo.png".into(),
            url: None
        }
    );
}

#[test]
fn addresses_of_the_models_own_repository_are_its_files() {
    for (address, url) in [
        (
            "https://huggingface.co/acme/model/resolve/main/a%20b.png",
            "https://huggingface.co/acme/model/resolve/main/a%20b.png",
        ),
        (
            "https://huggingface.co/Acme/Old-Name/blob/main/a%20b.png?download=true",
            "https://huggingface.co/Acme/Old-Name/resolve/main/a%20b.png?download=true",
        ),
        (
            "/acme/model/raw/main/a%20b.png",
            "https://huggingface.co/acme/model/raw/main/a%20b.png",
        ),
    ] {
        assert_eq!(
            resolve(address, ReferenceUse::Image),
            ReferenceTarget::Repository {
                path: "a b.png".into(),
                url: Some(Url::parse(url).unwrap())
            },
            "{address}"
        );
    }
    for remote in [
        "https://huggingface.co/other/model/resolve/main/a.png",
        "https://huggingface.co.example.com/acme/model/resolve/main/a.png",
        "http://huggingface.co/acme/model/resolve/main/a.png",
        "//cdn.example.com/a.png",
        "/datasets/acme/images/resolve/main/a.png",
    ] {
        assert!(
            matches!(
                resolve(remote, ReferenceUse::Image),
                ReferenceTarget::Remote { .. }
            ),
            "{remote}"
        );
    }
    assert_eq!(
        resolve("docs/guide.md#top", ReferenceUse::Link),
        ReferenceTarget::Repository {
            path: "docs/guide.md".into(),
            url: Some(
                Url::parse("https://huggingface.co/acme/model/blob/abc123/docs/guide.md").unwrap()
            )
        }
    );
}

#[test]
fn only_web_addresses_are_followed() {
    for refused in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ftp://example.com/a.png",
        "blob:https://example.com/x",
        "pumas-artifact://0123456789abcdef0123456789abcdef",
        "C:\\Windows\\a.png",
        "https://",
    ] {
        assert!(
            matches!(
                resolve(refused, ReferenceUse::Image),
                ReferenceTarget::Refused(_)
            ),
            "{refused}"
        );
    }
}

#[test]
fn media_types_come_from_the_bytes() {
    for (bytes, expected) in [
        (&b"\x89PNG\r\n\x1a\n...."[..], Some("image/png")),
        (b"\xff\xd8\xff\xe0", Some("image/jpeg")),
        (b"GIF89a", Some("image/gif")),
        (b"RIFF\0\0\0\0WEBPVP8 ", Some("image/webp")),
        (b"RIFF\0\0\0\0WAVEfmt ", Some("audio/wav")),
        (b"BM\x36\x00\x0c\x00\0\0\0\0\x36\0\0\0\x28\0\0\0", Some("image/bmp")),
        (b"BM is how this sentence begins", None),
        (b"\0\0\0\x1cftypavif", Some("image/avif")),
        (b"\0\0\0\x1cftypheic", None),
        (b"\0\0\0\x20ftypisom", Some("video/mp4")),
        (b"\0\0\0\x14ftypqt  ", Some("video/quicktime")),
        (b"\0\0\0\x20ftypM4A ", Some("audio/mp4")),
        (b"\x1a\x45\xdf\xa3\x01\x42\x82\x84webm", Some("video/webm")),
        (b"\x1a\x45\xdf\xa3\x01\x42\x82\x88matroska", None),
        (b"OggS\0\x02OpusHead", Some("audio/ogg")),
        (b"OggS\0\x02\x80theora", Some("video/ogg")),
        (b"fLaC\0", Some("audio/flac")),
        (b"ID3\x04", Some("audio/mpeg")),
        (b"<svg xmlns=\"http://www.w3.org/2000/svg\">", Some("image/svg+xml")),
        (
            b"\xef\xbb\xbf<?xml version=\"1.0\"?>\n<!-- a > b -->\n<!DOCTYPE svg PUBLIC \"x\" \"y\">\n<svg>",
            Some("image/svg+xml"),
        ),
        (b"<!DOCTYPE html><html><svg>", None),
        (b"<html><svg></svg></html>", None),
        (b"<svgx>", None),
        (b"<!DOCTYPE svg [<!ENTITY x \"y\">]><svg>", None),
        (b"<!-- never closed <svg>", None),
        (b"%PDF-1.7", None),
        (b"", None),
    ] {
        assert_eq!(
            media_type(bytes),
            expected,
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}
