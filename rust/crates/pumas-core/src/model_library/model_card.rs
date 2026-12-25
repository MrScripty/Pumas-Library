//! Parsing of a stored model card: its front matter, its Markdown body and
//! the media and files the body refers to.
//!
//! A card is untrusted input. Nothing here fetches or renders anything: the
//! frontend renders [`CardText::body`], and [`resolve_reference`] says which
//! stored file or address a reference names.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use url::Url;

/// A document split into its front matter and the text to render.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CardText<'a> {
    /// The text after the front matter, without a byte order mark.
    pub body: &'a str,
    /// The YAML front matter as a JSON object.
    pub front_matter: Option<Map<String, Value>>,
    /// Why a front matter block could not be read. The block is still left
    /// out of `body`.
    pub front_matter_error: Option<String>,
}

/// The nesting the front matter may have. `serde_json` reads 127 levels, and
/// a response or a stored record wraps the front matter in a few of its own,
/// so this leaves room for them. It also keeps the YAML loader's recursion
/// well inside a thread's stack.
const MAX_FRONT_MATTER_DEPTH: usize = 100;

/// Split a document into front matter and body.
///
/// Front matter is a leading `---` line, a YAML mapping and a closing `---`
/// line, which may end in a comment. A leading `---` that opens something else (a thematic break) is
/// part of the body.
pub(crate) fn split_card(content: &str) -> CardText<'_> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let whole = CardText {
        body: content,
        ..CardText::default()
    };
    let Some((yaml, body)) = front_matter_block(content) else {
        return whole;
    };
    match parse_front_matter(yaml) {
        Ok(FrontMatter::Mapping(front_matter)) => CardText {
            body,
            front_matter: Some(front_matter),
            front_matter_error: None,
        },
        Ok(FrontMatter::Empty) => CardText {
            body,
            ..CardText::default()
        },
        Ok(FrontMatter::Other) => whole,
        Err(error) => CardText {
            body,
            front_matter: None,
            front_matter_error: Some(error),
        },
    }
}

/// The YAML between the `---` lines, and the text after them.
fn front_matter_block(content: &str) -> Option<(&str, &str)> {
    let content = content.trim_start();
    let opening = content.split_inclusive('\n').next()?;
    if opening.trim_end() != "---" {
        return None;
    }
    let block = &content[opening.len()..];
    let mut offset = 0;
    for line in block.split_inclusive('\n') {
        let end = offset + line.len();
        if closes_front_matter(line) {
            return Some((&block[..offset], &block[end..]));
        }
        offset = end;
    }
    None
}

fn closes_front_matter(line: &str) -> bool {
    line.strip_prefix("---").is_some_and(|rest| {
        let text = rest.trim();
        text.is_empty() || (text.starts_with('#') && rest.starts_with(char::is_whitespace))
    })
}

enum FrontMatter {
    Mapping(Map<String, Value>),
    Empty,
    /// Valid YAML that is not a mapping: the text between two thematic
    /// breaks, not front matter.
    Other,
}

fn parse_front_matter(yaml: &str) -> Result<FrontMatter, String> {
    let unreadable =
        |error: yaml_rust2::ScanError| format!("The front matter is not valid YAML: {error}");
    check_expansion(yaml)?;
    let documents = yaml_rust2::YamlLoader::load_from_str(yaml).map_err(unreadable)?;
    Ok(match documents.first() {
        None | Some(yaml_rust2::Yaml::Null) => FrontMatter::Empty,
        Some(document) => match yaml_to_json(document) {
            Value::Object(map) => FrontMatter::Mapping(map),
            _ => FrontMatter::Other,
        },
    })
}

/// How many times its own size aliases may expand front matter to.
const MAX_FRONT_MATTER_EXPANSION: usize = 10;

/// Refuse YAML that the loader would expand far past its own size through
/// aliases, or that nests too deep for it, before loading it. The loader
/// copies an anchored node for every alias to it and recurses per level.
fn check_expansion(yaml: &str) -> Result<(), String> {
    use yaml_rust2::parser::Parser;
    use yaml_rust2::Event;
    let limit = yaml.len().saturating_mul(MAX_FRONT_MATTER_EXPANSION);
    let mut parser = Parser::new_from_str(yaml);
    let mut anchors = HashMap::<usize, usize>::new();
    // The open collections: their anchor and their size so far.
    let mut open = Vec::<(usize, usize)>::new();
    let mut total = 0_usize;
    loop {
        let (event, _) = parser
            .next_token()
            .map_err(|error| format!("The front matter is not valid YAML: {error}"))?;
        let (anchor, size) = match event {
            Event::StreamEnd => return Ok(()),
            Event::Scalar(text, _, anchor, _) => (anchor, text.len().saturating_add(1)),
            Event::Alias(anchor) => (0, anchors.get(&anchor).copied().unwrap_or(1)),
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                if open.len() >= MAX_FRONT_MATTER_DEPTH {
                    return Err(format!(
                        "The front matter nests more than {MAX_FRONT_MATTER_DEPTH} levels deep"
                    ));
                }
                open.push((anchor, 1));
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => match open.pop() {
                Some(closed) => closed,
                None => continue,
            },
            _ => continue,
        };
        if anchor != 0 {
            anchors.insert(anchor, size);
        }
        match open.last_mut() {
            Some((_, parent)) => *parent = parent.saturating_add(size),
            None => total = total.saturating_add(size),
        }
        if open
            .iter()
            .fold(total, |sum, (_, size)| sum.saturating_add(*size))
            > limit
        {
            return Err("The front matter's aliases expand it past ten times its size".into());
        }
    }
}

fn yaml_to_json(value: &yaml_rust2::Yaml) -> Value {
    use yaml_rust2::Yaml;
    match value {
        Yaml::String(text) | Yaml::Real(text) => Value::String(text.clone()),
        Yaml::Integer(number) => Value::from(*number),
        Yaml::Boolean(flag) => Value::Bool(*flag),
        Yaml::Array(items) => Value::Array(items.iter().map(yaml_to_json).collect()),
        Yaml::Hash(map) => Value::Object(
            map.iter()
                .filter_map(|(key, value)| {
                    key.as_str()
                        .map(|key| (key.to_owned(), yaml_to_json(value)))
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

/// What a card uses a reference for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ReferenceUse {
    Image,
    Video,
    Audio,
    /// A link to a file by a relative address.
    Link,
}

/// One reference in a card body, as the author wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CardReference {
    pub reference: String,
    pub used_as: ReferenceUse,
}

/// The images, video and audio a card body embeds, in Markdown or raw HTML,
/// and the files it links to by a relative address, in document order and
/// once each. Links to web addresses and to sections are not included:
/// they name nothing Pumas stores or resolves.
pub(crate) fn card_references(body: &str) -> Vec<CardReference> {
    let mut found = References::default();
    // An HTML block arrives line by line; a tag may span its lines.
    let mut html_block: Option<String> = None;
    for event in Parser::new_ext(
        body,
        Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES,
    ) {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => found.add(&dest_url, ReferenceUse::Image),
            Event::Start(Tag::Link { dest_url, .. }) => found.add(&dest_url, ReferenceUse::Link),
            Event::Start(Tag::HtmlBlock) => html_block = Some(String::new()),
            Event::End(TagEnd::HtmlBlock) => {
                if let Some(html) = html_block.take() {
                    found.add_html(&html);
                }
            }
            Event::Html(html) => match &mut html_block {
                Some(block) => block.push_str(&html),
                None => found.add_html(&html),
            },
            Event::InlineHtml(html) => found.add_html(&html),
            _ => {}
        }
    }
    found.list
}

#[derive(Default)]
struct References {
    list: Vec<CardReference>,
    seen: HashSet<(String, bool)>,
}

impl References {
    fn add(&mut self, reference: &str, used_as: ReferenceUse) {
        let reference = reference.trim();
        let is_link = used_as == ReferenceUse::Link;
        if reference.is_empty()
            || (is_link && !is_relative_file(reference))
            // The page shows embedded images itself, except SVG.
            || (is_data_address(reference) && embedded_svg(reference).is_none())
            || !self.seen.insert((reference.to_owned(), is_link))
        {
            return;
        }
        self.list.push(CardReference {
            reference: reference.to_owned(),
            used_as,
        });
    }

    fn add_html(&mut self, html: &str) {
        for Ok(token) in html5gum::Tokenizer::new(html) {
            let html5gum::Token::StartTag(tag) = token else {
                continue;
            };
            let attribute = |name: &str| {
                tag.attributes
                    .get(name.as_bytes())
                    .map(|value| String::from_utf8_lossy(value).into_owned())
            };
            let uses: &[(&str, ReferenceUse)] = match tag.name.as_slice() {
                b"img" => &[("src", ReferenceUse::Image)],
                b"video" => &[
                    ("poster", ReferenceUse::Image),
                    ("src", ReferenceUse::Video),
                ],
                b"audio" => &[("src", ReferenceUse::Audio)],
                b"source" => &[("src", ReferenceUse::Video)],
                b"a" => &[("href", ReferenceUse::Link)],
                _ => &[],
            };
            for (name, used_as) in uses {
                if let Some(reference) = attribute(name) {
                    self.add(&reference, *used_as);
                }
            }
        }
    }
}

/// Whether a link names a file by a relative address, rather than a web
/// address or a section of the card.
fn is_relative_file(reference: &str) -> bool {
    !reference.starts_with(['#', '?'])
        && !reference.starts_with("//")
        && Url::parse(reference) == Err(url::ParseError::RelativeUrlWithoutBase)
}

/// The Hugging Face repository a model came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CardRepository {
    /// The Hub's address, without a trailing slash.
    pub hub: String,
    pub repo_id: String,
    /// Earlier names of the repository, which its card may still use.
    pub aliases: Vec<String>,
    pub revision: String,
}

impl CardRepository {
    /// The repository `metadata` records, at its recorded revision or, when
    /// none is recorded, the default branch.
    pub(crate) fn of(metadata: &crate::models::ModelMetadata, hub: &str) -> Option<Self> {
        Some(Self {
            hub: hub.trim_end_matches('/').to_owned(),
            repo_id: metadata.repo_id.clone()?,
            aliases: metadata.repo_id_aliases.clone().unwrap_or_default(),
            revision: metadata
                .upstream_revision
                .clone()
                .unwrap_or_else(|| "main".to_owned()),
        })
    }

    fn file_url(&self, view: &str, path: &str) -> Option<Url> {
        let mut url = Url::parse(&self.hub).ok()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(self.repo_id.split('/'))
            .extend([view, &self.revision])
            .extend(path.split('/'));
        Some(url)
    }

    /// The repository path and view a Hub URL names, when it names a file
    /// of this repository.
    fn own_file(&self, url: &Url) -> Option<String> {
        let hub = Url::parse(&self.hub).ok()?;
        if url.origin() != hub.origin() {
            return None;
        }
        let segments = url.path_segments()?.collect::<Vec<_>>();
        let [owner, name, view, _revision, path @ ..] = segments.as_slice() else {
            return None;
        };
        if !matches!(*view, "resolve" | "raw" | "blob" | "media") || path.is_empty() {
            return None;
        }
        let repo = format!("{owner}/{name}");
        std::iter::once(&self.repo_id)
            .chain(&self.aliases)
            .any(|id| id.eq_ignore_ascii_case(&repo))
            .then(|| repository_path("", &path.join("/")))?
    }
}

/// Where a reference leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReferenceTarget {
    /// A file of the model's own repository.
    Repository {
        /// Its path in the repository, and in the model's folder.
        path: String,
        /// Its address on Hugging Face at the recorded revision (as the card
        /// gives it when the card gives a full address). `None` when the
        /// model records no repository.
        url: Option<Url>,
    },
    /// An address outside the repository.
    Remote { url: Url },
    /// An SVG image written into the document itself.
    Embedded(Vec<u8>),
    /// An address Pumas does not follow, with the reason.
    Refused(String),
}

/// Resolve a card reference. `card_path` is the card's path in the model's
/// folder; relative references start from its directory.
pub(crate) fn resolve_reference(
    reference: &CardReference,
    card_path: &str,
    repository: Option<&CardRepository>,
) -> ReferenceTarget {
    let text = reference.reference.as_str();
    let is_link = reference.used_as == ReferenceUse::Link;
    if let Some(image) = embedded_svg(text) {
        return ReferenceTarget::Embedded(image);
    }
    let absolute = match Url::parse(text) {
        Ok(url) => Some(url),
        Err(url::ParseError::RelativeUrlWithoutBase) if text.starts_with('/') => {
            // `/org/name/...` and `//host/...`, as on the card's own page.
            let hub = repository.map_or(super::hf::HF_HUB_BASE, |repository| &repository.hub);
            match Url::parse(hub).and_then(|hub| hub.join(text)) {
                Ok(url) => Some(url),
                Err(error) => {
                    return ReferenceTarget::Refused(format!("The address is not valid: {error}"))
                }
            }
        }
        Err(url::ParseError::RelativeUrlWithoutBase) => None,
        Err(error) => {
            return ReferenceTarget::Refused(format!("The address is not valid: {error}"))
        }
    };
    let Some(mut url) = absolute else {
        let directory = card_path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let file = text.split(['?', '#']).next().unwrap_or_default();
        let Some(path) = repository_path(directory, file) else {
            return ReferenceTarget::Refused(
                "The address does not name a file inside the model's repository".into(),
            );
        };
        let view = if is_link { "blob" } else { "resolve" };
        return ReferenceTarget::Repository {
            url: repository.and_then(|repository| repository.file_url(view, &path)),
            path,
        };
    };
    if !matches!(url.scheme(), "http" | "https") {
        return ReferenceTarget::Refused(format!(
            "Pumas does not open {}: addresses from a model card",
            url.scheme()
        ));
    }
    let Some(path) = repository.and_then(|repository| repository.own_file(&url)) else {
        return ReferenceTarget::Remote { url };
    };
    if !is_link {
        // A `blob` address is the file's web page, not the file.
        let segments = url
            .path_segments()
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if segments.get(2).is_some_and(|view| view == "blob") {
            let resolved = segments
                .iter()
                .enumerate()
                .map(|(index, segment)| if index == 2 { "resolve" } else { segment })
                .collect::<Vec<_>>()
                .join("/");
            url.set_path(&resolved);
        }
    }
    ReferenceTarget::Repository {
        path,
        url: Some(url),
    }
}

/// Join a percent-encoded relative address to `directory` inside the
/// repository. `None` when it leaves the repository or names no file.
fn repository_path(directory: &str, address: &str) -> Option<String> {
    let decoded = urlencoding::decode(address).ok()?;
    if address.is_empty() || decoded.ends_with('/') || decoded.contains(['\0', '\\']) {
        return None;
    }
    let mut parts = directory
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The id an asset is fetched by: it names the document and the reference, so
/// it stays the same while the document refers to the file the same way.
pub(crate) fn asset_id(document_path: &str, reference: &CardReference) -> String {
    let use_name: &[u8] = if reference.used_as == ReferenceUse::Link {
        b"link:"
    } else {
        b"media:"
    };
    let mut hasher = Sha256::new();
    hasher.update(use_name);
    hasher.update(document_path.as_bytes());
    hasher.update([0]);
    hasher.update(reference.reference.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

pub(crate) fn is_data_address(reference: &str) -> bool {
    reference
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// The SVG image written into a document as a `data:` address. One whose data
/// cannot be decoded is empty, so it is refused where it would be shown.
pub(crate) fn embedded_svg(reference: &str) -> Option<Vec<u8>> {
    use base64::engine::{general_purpose::GeneralPurpose, DecodePaddingMode};
    use base64::{alphabet, engine::GeneralPurposeConfig, Engine};
    // As lenient as the page is.
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    // Read as the page would: without line breaks and without a fragment.
    let url = Url::parse(reference).ok()?;
    if url.scheme() != "data" {
        return None;
    }
    let address = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let (description, data) = address.split_once(',')?;
    let mut parameters = description.split(';').map(str::trim);
    if !parameters.next()?.eq_ignore_ascii_case("image/svg+xml") {
        return None;
    }
    let mut data = urlencoding::decode_binary(data.as_bytes()).into_owned();
    if parameters
        .next_back()
        .is_some_and(|last| last.eq_ignore_ascii_case("base64"))
    {
        data.retain(|byte| !byte.is_ascii_whitespace());
        data = BASE64.decode(&data).unwrap_or_default();
    }
    Some(data)
}

/// How much of a file [`media_type`] needs to see.
pub(crate) const MEDIA_TYPE_PREFIX: usize = 16 * 1024;

/// The media type of an image, video or audio file a card can show, from
/// its first bytes. The name and the server's `Content-Type` are never
/// asked: a card may call anything an image.
pub(crate) fn media_type(prefix: &[u8]) -> Option<&'static str> {
    let at = |offset: usize, magic: &[u8]| {
        prefix
            .get(offset..offset + magic.len())
            .is_some_and(|bytes| bytes == magic)
    };
    let within = |magic: &[u8]| {
        prefix[..prefix.len().min(128)]
            .windows(magic.len())
            .any(|bytes| bytes == magic)
    };
    if at(0, b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if at(0, b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        Some("image/gif")
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        Some("image/webp")
    } else if at(0, b"RIFF") && at(8, b"WAVE") {
        Some("audio/wav")
    } else if at(0, b"BM") && at(6, &[0; 4]) && at(15, &[0; 3]) {
        // The reserved fields and the high bytes of the header size.
        Some("image/bmp")
    } else if at(4, b"ftyp") {
        match prefix.get(8..12)? {
            b"avif" | b"avis" => Some("image/avif"),
            // HEIF and Canon raw stills: Chromium shows neither.
            b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1" | b"crx " => None,
            b"M4A " | b"M4B " => Some("audio/mp4"),
            b"qt  " => Some("video/quicktime"),
            _ => Some("video/mp4"),
        }
    } else if at(0, b"\x1a\x45\xdf\xa3") {
        within(b"webm").then_some("video/webm")
    } else if at(0, b"OggS") {
        Some(if within(b"\x80theora") {
            "video/ogg"
        } else {
            "audio/ogg"
        })
    } else if at(0, b"fLaC") {
        Some("audio/flac")
    } else if at(0, b"ID3") || at(0, b"\xff\xfb") || at(0, b"\xff\xf3") || at(0, b"\xff\xf2") {
        Some("audio/mpeg")
    } else {
        is_svg(prefix).then_some("image/svg+xml")
    }
}

/// Whether the text starts an SVG document: `<svg` after nothing but an XML
/// declaration, comments and a document type.
fn is_svg(prefix: &[u8]) -> bool {
    let text = String::from_utf8_lossy(prefix);
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        let after = if let Some(comment) = rest.strip_prefix("<!--") {
            comment.split_once("-->").map(|(_, after)| after)
        } else if rest.starts_with("<?") {
            rest.split_once("?>").map(|(_, after)| after)
        } else if rest
            .get(..9)
            .is_some_and(|start| start.eq_ignore_ascii_case("<!doctype"))
        {
            // An internal subset can hold `>`; such a document is refused.
            rest.split_once('>')
                .filter(|(doctype, _)| !doctype.contains('['))
                .map(|(_, after)| after)
        } else {
            return rest.strip_prefix("<svg").is_some_and(|after| {
                after.starts_with(|next: char| next.is_whitespace() || matches!(next, '>' | '/'))
            });
        };
        match after {
            Some(after) => rest = after.trim_start(),
            None => return false,
        }
    }
}

#[cfg(test)]
#[path = "model_card_tests.rs"]
mod tests;
