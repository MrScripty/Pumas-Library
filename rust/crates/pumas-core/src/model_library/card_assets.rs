//! The files a stored model card embeds or links to, and reading the stored
//! ones for display.
//!
//! The card names them, so every lookup goes through a held handle on the
//! model's folder: nothing outside it, no link and no special file is read,
//! whatever the card says.

use super::card_svg::{check_svg, MAX_SVG_BYTES};
use super::companion_files::is_reserved_model_path;
use super::model_card::{
    asset_id, card_references, media_type, resolve_reference, split_card, CardReference,
    CardRepository, ReferenceTarget, ReferenceUse, MEDIA_TYPE_PREFIX,
};
use crate::models::{
    ModelCardAsset, ModelCardAssetKind, ModelCardAssetMissing, ModelCardAssetMissingCode,
    ModelCardAssetRefusal, ModelCardAssetRefusalCode, ModelCardAssetUse,
};
use crate::platform::capability_fs::open_directory;
use crate::{PumasError, Result};
use cap_std::fs::Dir;
use std::io::{Read, Seek};
use std::path::Path;

/// The bytes of a card asset.
#[derive(Debug)]
pub enum CardAssetContent {
    /// A stored file, open at its first byte.
    File(std::fs::File),
    /// An image written into the document itself.
    Embedded(Vec<u8>),
}

/// A card asset that Pumas shows.
#[derive(Debug)]
pub struct OpenedCardAsset {
    pub content: CardAssetContent,
    pub size_bytes: u64,
    /// The type read from the bytes.
    pub media_type: &'static str,
}

#[cfg(test)]
impl OpenedCardAsset {
    pub(crate) fn read(self) -> Vec<u8> {
        match self.content {
            CardAssetContent::Embedded(bytes) => bytes,
            CardAssetContent::File(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                bytes
            }
        }
    }
}

impl From<ReferenceUse> for ModelCardAssetUse {
    fn from(used_as: ReferenceUse) -> Self {
        match used_as {
            ReferenceUse::Image => Self::Image,
            ReferenceUse::Video => Self::Video,
            ReferenceUse::Audio => Self::Audio,
            ReferenceUse::Link => Self::Link,
        }
    }
}

/// Every asset of a document body, with where it is. Blocking.
pub(crate) fn card_assets(
    model_dir: &Path,
    card_path: &str,
    body: &str,
    repository: Option<&CardRepository>,
) -> Result<Vec<ModelCardAsset>> {
    let references = card_references(body);
    if references.is_empty() {
        return Ok(Vec::new());
    }
    let dir = held(model_dir)?;
    Ok(references
        .iter()
        .map(|reference| describe(&dir, card_path, reference, repository))
        .collect())
}

/// Open the asset `id` of one of the model's shown documents: its card and
/// its Markdown licenses. Blocking.
pub(crate) fn open_card_asset(
    model_dir: &Path,
    document_paths: &[&str],
    repository: Option<&CardRepository>,
    id: &str,
) -> Result<std::result::Result<OpenedCardAsset, ModelCardAssetRefusal>> {
    let refuse = |code, message: &str| {
        Ok(Err(ModelCardAssetRefusal {
            code,
            message: message.to_owned(),
        }))
    };
    let mut found = None;
    for path in document_paths {
        let content = std::fs::read(model_dir.join(path))?;
        let content = String::from_utf8_lossy(&content);
        found = card_references(split_card(&content).body)
            .into_iter()
            .find(|reference| {
                reference.used_as != ReferenceUse::Link && asset_id(path, reference) == id
            })
            .map(|reference| (*path, reference));
        if found.is_some() {
            break;
        }
    }
    let Some((card_path, reference)) = found else {
        return refuse(
            ModelCardAssetRefusalCode::NotACardAsset,
            "The model's card embeds no file with this id",
        );
    };
    let dir = held(model_dir)?;
    match locate(&dir, card_path, &reference, repository).stored {
        Some(Ok(Stored {
            opened: Ok(opened), ..
        })) => Ok(Ok(opened)),
        Some(Err(error)) => refuse(
            ModelCardAssetRefusalCode::Unavailable,
            &format!("The stored file could not be read: {error}"),
        ),
        Some(Ok(Stored {
            opened: Err(reason),
            ..
        })) => refuse(ModelCardAssetRefusalCode::NotStored, &reason),
        None => refuse(
            ModelCardAssetRefusalCode::NotStored,
            "No image, video or audio file is stored for this part of the card",
        ),
    }
}

fn held(model_dir: &Path) -> Result<Dir> {
    open_directory(model_dir).map_err(|error| PumasError::io_with_path(error, model_dir))
}

struct Stored {
    /// Where the file is in the model's folder; none for an image written
    /// into the card itself.
    path: Option<String>,
    size_bytes: u64,
    /// The file, or why Pumas does not show it.
    opened: std::result::Result<OpenedCardAsset, String>,
}

struct Located {
    target: ReferenceTarget,
    /// The stored file, or why an existing one could not be read.
    stored: Option<std::io::Result<Stored>>,
}

fn locate(
    dir: &Dir,
    card_path: &str,
    reference: &CardReference,
    repository: Option<&CardRepository>,
) -> Located {
    let target = resolve_reference(reference, card_path, repository);
    let stored = match &target {
        ReferenceTarget::Repository { path, .. } if !is_reserved_model_path(path) => {
            open_regular(dir, path).transpose().map(|opened| {
                let (file, size_bytes) = opened?;
                Ok(Stored {
                    path: Some(path.clone()),
                    size_bytes,
                    opened: identify(file, size_bytes)?,
                })
            })
        }
        ReferenceTarget::Embedded(image) => Some(Ok(open_embedded(image))),
        _ => None,
    };
    Located { target, stored }
}

/// Open a regular file of the model's folder. `None` when there is none:
/// nothing is there, or it is a link, a directory or a special file.
fn open_regular(dir: &Dir, path: &str) -> std::io::Result<Option<(std::fs::File, u64)>> {
    // Checked before opening: opening a FIFO would wait for its writer.
    match dir.symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        // Also a name this system cannot hold, or a file used as a folder.
        Err(_) => return Ok(None),
    }
    let file = dir.open(path)?.into_std();
    let metadata = file.metadata()?;
    Ok(metadata.is_file().then_some((file, metadata.len())))
}

/// The open file with its media type, or why Pumas does not show it.
fn identify(
    mut file: std::fs::File,
    size_bytes: u64,
) -> std::io::Result<std::result::Result<OpenedCardAsset, String>> {
    let mut content = Vec::new();
    (&mut file)
        .take(MEDIA_TYPE_PREFIX as u64)
        .read_to_end(&mut content)?;
    let Some(media_type) = media_type(&content) else {
        return Ok(Err(
            "The stored file is not an image, video or audio type Pumas shows".into(),
        ));
    };
    if media_type == SVG {
        // One byte more than is allowed shows that a file is too large.
        (&mut file)
            .take(MAX_SVG_BYTES as u64 + 1)
            .read_to_end(&mut content)?;
        if let Err(reason) = check_svg(&content) {
            return Ok(Err(reason));
        }
    }
    file.rewind()?;
    Ok(Ok(OpenedCardAsset {
        content: CardAssetContent::File(file),
        size_bytes,
        media_type,
    }))
}

const SVG: &str = "image/svg+xml";

/// An image written into the card, as a file of its own.
fn open_embedded(image: &[u8]) -> Stored {
    let size_bytes = image.len() as u64;
    Stored {
        path: None,
        size_bytes,
        opened: check_svg(image).map(|()| OpenedCardAsset {
            content: CardAssetContent::Embedded(image.to_vec()),
            size_bytes,
            media_type: SVG,
        }),
    }
}

fn describe(
    dir: &Dir,
    card_path: &str,
    reference: &CardReference,
    repository: Option<&CardRepository>,
) -> ModelCardAsset {
    let Located { target, stored } = locate(dir, card_path, reference, repository);
    let is_link = reference.used_as == ReferenceUse::Link;
    let mut asset = ModelCardAsset {
        id: asset_id(card_path, reference),
        reference: reference.reference.clone(),
        used_as: reference.used_as.into(),
        kind: ModelCardAssetKind::Remote,
        path: None,
        url: None,
        size_bytes: None,
        media_type: None,
        missing: None,
    };
    let missing = |code, message: String| Some(ModelCardAssetMissing { code, message });
    match target {
        ReferenceTarget::Repository { url, .. } => {
            asset.kind = ModelCardAssetKind::Repository;
            asset.url = url.map(String::from);
        }
        ReferenceTarget::Remote { url } => asset.url = Some(url.into()),
        ReferenceTarget::Embedded(_) => {}
        ReferenceTarget::Refused(reason) => {
            asset.missing = missing(ModelCardAssetMissingCode::UnsupportedAddress, reason);
            return asset;
        }
    }
    match stored {
        Some(Ok(stored)) => {
            asset.kind = ModelCardAssetKind::Stored;
            asset.path = stored.path;
            asset.size_bytes = Some(stored.size_bytes);
            match stored.opened {
                Ok(opened) => asset.media_type = Some(opened.media_type.to_owned()),
                Err(reason) if !is_link => {
                    asset.missing = missing(ModelCardAssetMissingCode::UnsupportedType, reason);
                }
                Err(_) => {}
            }
        }
        Some(Err(error)) if !is_link => {
            asset.missing = missing(
                ModelCardAssetMissingCode::NotStored,
                format!("The stored file could not be read: {error}"),
            );
        }
        _ if !is_link => {
            asset.missing = missing(
                ModelCardAssetMissingCode::NotStored,
                "This file is not saved with the model".into(),
            );
        }
        _ => {}
    }
    asset
}

#[cfg(test)]
#[path = "card_assets_tests.rs"]
mod tests;
