//! Speech voices a model package declares in its own files (ADR 0007: Pumas
//! reads declarations; it holds no per-model voice lists).
//!
//! Sources, in order; the first that declares any voice wins:
//!
//! 1. `config.json` `voice_aliases`: an object of display label to the voice
//!    value the model takes (a string, or an object with `value`, `id` or
//!    `voice`).
//! 2. `config.json` `voices`: a list of names, an object keyed by name, or the
//!    name of a voices file in the package whose entries are the voices
//!    (`.npz` archive entries, `.json` object keys, `.safetensors` tensors;
//!    `.npz` needs the `voice-archives` feature, which builds with inference
//!    carry).
//! 3. Speaker maps in `config.json`: `id2speaker`/`id2spk` (id to name) or
//!    `speaker_id`/`spk2id`/`speaker2id` (name to id). The voice value is the
//!    speaker id.
//! 4. A `voices/` directory whose files are the voices (their stems).
//!
//! A package that declares none takes only its default voice. Names are
//! bounded labels, never paths; files are read within fixed byte bounds.
use serde_json::Value;
use std::io::Read;
use std::path::Path;

const MAX_VOICES: usize = 256;
const MAX_LABEL_BYTES: usize = 128;
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_JSON_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SAFETENSORS_HEADER_BYTES: u64 = 16 * 1024 * 1024;
/// A voices archive holds small per-voice embeddings; a larger file is not
/// read, so its directory cannot cost unbounded memory.
#[cfg(feature = "voice-archives")]
const MAX_VOICE_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;

/// Where a package declared its voices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceSource {
    /// `voice_aliases`: labels mapped to the model's voice values.
    Aliases,
    /// An inline `voices` list or object.
    List,
    /// The entries of the voices file `voices` names.
    File,
    /// A speaker-id map; values are speaker ids.
    SpeakerMap,
    /// The files of a `voices/` directory.
    Directory,
}

/// One voice: the label a caller names and the value the model takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceOption {
    pub label: String,
    pub value: String,
}

/// The voices a package declares and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceDeclaration {
    pub source: VoiceSource,
    pub voices: Vec<VoiceOption>,
}

fn label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= MAX_LABEL_BYTES
        && !trimmed.chars().any(char::is_control))
    .then(|| trimmed.to_owned())
}

fn option(label_raw: &str, value_raw: &str) -> Option<VoiceOption> {
    Some(VoiceOption {
        label: label(label_raw)?,
        value: label(value_raw)?,
    })
}

fn named(names: impl IntoIterator<Item = String>) -> Vec<VoiceOption> {
    names
        .into_iter()
        .filter_map(|name| option(&name, &name))
        .collect()
}

/// Sorted by label, one entry per label, bounded.
fn finish(source: VoiceSource, mut voices: Vec<VoiceOption>) -> Option<VoiceDeclaration> {
    voices.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.value.cmp(&b.value))
    });
    voices.dedup_by(|a, b| a.label.eq_ignore_ascii_case(&b.label));
    voices.truncate(MAX_VOICES);
    (!voices.is_empty()).then_some(VoiceDeclaration { source, voices })
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn aliases(config: &Value) -> Option<VoiceDeclaration> {
    let map = config.get("voice_aliases")?.as_object()?;
    let voices = map
        .iter()
        .filter_map(|(label_raw, value)| {
            let value = match value {
                Value::Object(object) => ["value", "id", "voice"]
                    .iter()
                    .find_map(|key| object.get(*key).and_then(scalar))?,
                other => scalar(other)?,
            };
            option(label_raw, &value)
        })
        .collect();
    finish(VoiceSource::Aliases, voices)
}

fn inline_list(config: &Value) -> Option<VoiceDeclaration> {
    let voices = match config.get("voices")? {
        Value::Array(items) => named(items.iter().filter_map(scalar)),
        Value::Object(map) => named(map.keys().cloned()),
        _ => return None,
    };
    finish(VoiceSource::List, voices)
}

fn speaker_map(config: &Value) -> Option<VoiceDeclaration> {
    // id -> name
    for key in ["id2speaker", "id2spk"] {
        if let Some(map) = config.get(key).and_then(Value::as_object) {
            let voices = map
                .iter()
                .filter_map(|(id, name)| option(&scalar(name)?, id))
                .collect();
            if let Some(found) = finish(VoiceSource::SpeakerMap, voices) {
                return Some(found);
            }
        }
    }
    // name -> id
    for key in ["speaker_id", "spk2id", "speaker2id"] {
        if let Some(map) = config.get(key).and_then(Value::as_object) {
            let voices = map
                .iter()
                .filter_map(|(name, id)| option(name, &scalar(id)?))
                .collect();
            if let Some(found) = finish(VoiceSource::SpeakerMap, voices) {
                return Some(found);
            }
        }
    }
    None
}

/// The voices `config.json` declares by itself: aliases, inline lists and
/// speaker maps. A voices file or directory needs the package.
pub fn voices_from_config(config: &Value) -> Option<VoiceDeclaration> {
    aliases(config)
        .or_else(|| inline_list(config))
        .or_else(|| speaker_map(config))
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The entries of a voices file inside the package.
fn voices_file(package: &Path, name: &str) -> Option<VoiceDeclaration> {
    // The name is the package's own relative file name; anything that could
    // leave the package is ignored.
    let relative = Path::new(name);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    let path = package.join(relative);
    let extension = relative.extension()?.to_str()?.to_ascii_lowercase();
    let names: Vec<String> = match extension.as_str() {
        // Builds without inference (headless) carry no archive reader.
        #[cfg(feature = "voice-archives")]
        "npz" => {
            // Only the archive's directory is read; nothing is decompressed.
            let file = std::fs::File::open(&path).ok()?;
            if file.metadata().ok()?.len() > MAX_VOICE_ARCHIVE_BYTES {
                return None;
            }
            let archive = zip::ZipArchive::new(file).ok()?;
            archive
                .file_names()
                .filter_map(Result::ok)
                .filter_map(|entry| entry.strip_suffix(".npy").map(str::to_owned))
                .take(MAX_VOICES * 4)
                .collect()
        }
        "json" => {
            let value: Value =
                serde_json::from_slice(&read_bounded(&path, MAX_JSON_FILE_BYTES)?).ok()?;
            value.as_object()?.keys().cloned().collect()
        }
        "safetensors" => {
            let mut file = std::fs::File::open(&path).ok()?;
            let mut length = [0_u8; 8];
            file.read_exact(&mut length).ok()?;
            let length = u64::from_le_bytes(length);
            if length > MAX_SAFETENSORS_HEADER_BYTES {
                return None;
            }
            let mut header = Vec::new();
            file.take(length).read_to_end(&mut header).ok()?;
            let value: Value = serde_json::from_slice(&header).ok()?;
            value
                .as_object()?
                .keys()
                .filter(|key| *key != "__metadata__")
                .cloned()
                .collect()
        }
        _ => return None,
    };
    finish(VoiceSource::File, named(names))
}

fn voices_directory(package: &Path) -> Option<VoiceDeclaration> {
    let entries = std::fs::read_dir(package.join("voices")).ok()?;
    let names = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            Path::new(&entry.file_name())
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
        })
        .take(MAX_VOICES * 4)
        .collect::<Vec<_>>();
    finish(VoiceSource::Directory, named(names))
}

/// The speakers a package declares in a `config.json` speaker map, whatever
/// else it declares. A runtime that selects speakers by id (a Transformers
/// multi-speaker model) reads these; aliases or voice files do not apply to
/// it.
pub fn declared_speakers(package: &Path) -> Option<VoiceDeclaration> {
    let config = read_bounded(&package.join("config.json"), MAX_CONFIG_BYTES)?;
    speaker_map(&serde_json::from_slice::<Value>(&config).ok()?)
}

/// The voices a package directory declares, or `None` when it declares none.
pub fn declared_voices(package: &Path) -> Option<VoiceDeclaration> {
    let config = read_bounded(&package.join("config.json"), MAX_CONFIG_BYTES)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if let Some(config) = &config {
        if let Some(found) = aliases(config).or_else(|| inline_list(config)) {
            return Some(found);
        }
        if let Some(found) = config
            .get("voices")
            .and_then(Value::as_str)
            .and_then(|name| voices_file(package, name))
        {
            return Some(found);
        }
        if let Some(found) = speaker_map(config) {
            return Some(found);
        }
    }
    voices_directory(package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(feature = "voice-archives")]
    use std::io::Write;

    fn labels(declaration: &VoiceDeclaration) -> Vec<(&str, &str)> {
        declaration
            .voices
            .iter()
            .map(|voice| (voice.label.as_str(), voice.value.as_str()))
            .collect()
    }

    #[test]
    fn aliases_map_labels_to_the_model_values() {
        let config = json!({"voices": "voices.npz", "voice_aliases": {
            "Leo": "expr-voice-5-m", "Bella": {"value": "expr-voice-2-f"}, " ": "x", "Bad": 3.5}});
        let declared = voices_from_config(&config).unwrap();
        assert_eq!(declared.source, VoiceSource::Aliases);
        assert_eq!(
            labels(&declared),
            [
                ("Bad", "3.5"),
                ("Bella", "expr-voice-2-f"),
                ("Leo", "expr-voice-5-m")
            ]
        );
    }

    #[test]
    fn inline_lists_and_speaker_maps_are_voices() {
        let list = voices_from_config(&json!({"voices": ["alba", "marius", "alba"]})).unwrap();
        assert_eq!(list.source, VoiceSource::List);
        assert_eq!(labels(&list), [("alba", "alba"), ("marius", "marius")]);
        let by_id = voices_from_config(&json!({"id2speaker": {"0": "p225", "1": "p226"}})).unwrap();
        assert_eq!(by_id.source, VoiceSource::SpeakerMap);
        assert_eq!(labels(&by_id), [("p225", "0"), ("p226", "1")]);
        let by_name = voices_from_config(&json!({"spk2id": {"anna": 4}})).unwrap();
        assert_eq!(labels(&by_name), [("anna", "4")]);
        assert!(voices_from_config(&json!({"num_speakers": 3})).is_none());
        assert!(voices_from_config(&json!({"voices": "voices.npz"})).is_none());
    }

    #[test]
    fn voices_files_and_directories_list_their_entries() {
        let package = tempfile::TempDir::new().unwrap();
        let root = package.path();
        #[cfg(feature = "voice-archives")]
        {
            std::fs::write(root.join("config.json"), r#"{"voices": "voices.npz"}"#).unwrap();
            let mut archive =
                zip::ZipWriter::new(std::fs::File::create(root.join("voices.npz")).unwrap());
            for name in ["expr-voice-2-f.npy", "expr-voice-2-m.npy", "README"] {
                archive
                    .start_file(
                        name,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                archive.write_all(b"x").unwrap();
            }
            archive.finish().unwrap();
            let declared = declared_voices(root).unwrap();
            assert_eq!(declared.source, VoiceSource::File);
            assert_eq!(
                labels(&declared),
                [
                    ("expr-voice-2-f", "expr-voice-2-f"),
                    ("expr-voice-2-m", "expr-voice-2-m")
                ]
            );
        }

        // A voices file outside the package is not read.
        std::fs::write(root.join("config.json"), r#"{"voices": "../voices.npz"}"#).unwrap();
        assert!(declared_voices(root).is_none());

        // A JSON voices file's keys.
        std::fs::write(root.join("config.json"), r#"{"voices": "speakers.json"}"#).unwrap();
        std::fs::write(
            root.join("speakers.json"),
            r#"{"ryan": [0.1], "ava": [0.2]}"#,
        )
        .unwrap();
        assert_eq!(
            labels(&declared_voices(root).unwrap()),
            [("ava", "ava"), ("ryan", "ryan")]
        );

        // A voices directory (Kokoro's layout) when config names none.
        std::fs::write(root.join("config.json"), r#"{"model_type": "x"}"#).unwrap();
        std::fs::create_dir(root.join("voices")).unwrap();
        for name in ["af_heart.pt", "am_adam.pt"] {
            std::fs::write(root.join("voices").join(name), b"").unwrap();
        }
        let directory = declared_voices(root).unwrap();
        assert_eq!(directory.source, VoiceSource::Directory);
        assert_eq!(
            labels(&directory),
            [("af_heart", "af_heart"), ("am_adam", "am_adam")]
        );
    }

    #[test]
    fn speakers_are_found_beside_other_voice_declarations() {
        let package = tempfile::TempDir::new().unwrap();
        std::fs::write(
            package.path().join("config.json"),
            r#"{"voice_aliases": {"Ava": "a"}, "id2speaker": {"0": "p225"}}"#,
        )
        .unwrap();
        // The general declaration prefers aliases; speakers are still found.
        assert_eq!(
            declared_voices(package.path()).unwrap().source,
            VoiceSource::Aliases
        );
        let speakers = declared_speakers(package.path()).unwrap();
        assert_eq!(labels(&speakers), [("p225", "0")]);
    }

    #[test]
    fn a_package_without_declarations_has_no_voices() {
        let package = tempfile::TempDir::new().unwrap();
        assert!(declared_voices(package.path()).is_none());
        std::fs::write(
            package.path().join("config.json"),
            r#"{"model_type":"vits"}"#,
        )
        .unwrap();
        assert!(declared_voices(package.path()).is_none());
    }
}
