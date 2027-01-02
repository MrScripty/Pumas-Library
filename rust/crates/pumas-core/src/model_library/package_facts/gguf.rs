use crate::error::{PumasError, Result};
use crate::models::{GgufPackageEvidence, PackageFactStatus, PackageFactValueSource};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const GGUF_HEADER_LEN: u64 = 24;
const MAX_METADATA_KV_COUNT: u64 = 4096;
const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STRING_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ARRAY_ELEMENTS: u64 = 1_000_000;
const MAX_ARRAY_DEPTH: usize = 10;

pub(crate) fn gguf_package_evidence(
    path: &Path,
    companion_artifacts: &[String],
) -> Result<GgufPackageEvidence> {
    let file = File::open(path).map_err(|err| PumasError::io_with_path(err, path))?;
    read_gguf_package_evidence(&mut BufferedGguf::new(file), path, companion_artifacts)
}

/// Read buffer for walking a GGUF header. A header is a run of small fields
/// (key lengths, type tags, tokenizer strings, tensor-index entries), so
/// reading the file directly costs one system call per field: millions for a
/// large tokenizer or tensor index.
const GGUF_READ_BUFFER_BYTES: usize = 64 * 1024;

/// A GGUF file read through a buffer. Skips that land inside the buffer move
/// within it instead of discarding it, as [`std::io::BufReader::seek`] does.
struct BufferedGguf<R> {
    inner: std::io::BufReader<R>,
    /// The logical read position, tracked here so that a relative seek needs
    /// no system call to report it. The source starts at its beginning. A
    /// failed seek can leave it unknown, so a reader is dropped on any error,
    /// as every header walk here does.
    position: u64,
}

impl<R: Read + Seek> BufferedGguf<R> {
    fn new(source: R) -> Self {
        Self {
            inner: std::io::BufReader::with_capacity(GGUF_READ_BUFFER_BYTES, source),
            position: 0,
        }
    }
}

impl<R: Read> Read for BufferedGguf<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for BufferedGguf<R> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match position {
            SeekFrom::Current(offset) => {
                let target = self.position.checked_add_signed(offset).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "seek before the start of the GGUF file",
                    )
                })?;
                self.inner.seek_relative(offset)?;
                self.position = target;
            }
            absolute => self.position = self.inner.seek(absolute)?,
        }
        Ok(self.position)
    }
}

/// GGUF facts that decide how llama.cpp must serve a model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GgufServingFacts {
    /// Trained context length, when the header records one.
    pub context_length: Option<u64>,
    /// `<arch>.attention.causal = false`: an encoder such as ModernBERT
    /// (Laya), whose whole input llama.cpp evaluates in one micro-batch.
    pub non_causal: bool,
    /// A `cls.output.weight` tensor: the classification head llama.cpp's
    /// reranking mode scores with. Without it the scores are meaningless.
    pub ranking_head: bool,
}

/// Upper bound on tensors listed in one GGUF file.
const MAX_TENSOR_COUNT: u64 = 1 << 20;
/// ggml tensors have at most four dimensions; allow headroom, not abuse.
const MAX_TENSOR_DIMS: u32 = 8;
/// llama.cpp's name for the classification output of a ranking head.
const RANKING_HEAD_TENSOR: &str = "cls.output.weight";

/// Serving facts from a GGUF header and tensor index, when readable.
pub(crate) fn gguf_serving_facts(path: &Path) -> Option<GgufServingFacts> {
    let file = File::open(path).ok()?;
    read_gguf_serving_facts(&mut BufferedGguf::new(file)).ok()
}

/// The thinking controls a GGUF's `tokenizer.chat_template` reads.
///
/// Reading a template walks the tokenizer arrays before it, so the result is
/// kept per file and read again only when the file's size or modification
/// time changes. A file without a template has no thinking controls; one
/// that cannot be read fails with the reason.
pub(crate) fn gguf_chat_template_thinking(
    path: &Path,
) -> Result<crate::models::ChatTemplateThinking> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Identity = (u64, Option<std::time::SystemTime>);
    static READ: OnceLock<
        Mutex<HashMap<std::path::PathBuf, (Identity, crate::models::ChatTemplateThinking)>>,
    > = OnceLock::new();

    let unreadable = |err: &dyn std::fmt::Display| PumasError::Validation {
        field: "chat_template".into(),
        message: format!(
            "The chat template of {} could not be read: {err}",
            path.display()
        ),
    };
    let file = File::open(path).map_err(|err| unreadable(&err))?;
    let metadata = file.metadata().map_err(|err| unreadable(&err))?;
    let identity = (metadata.len(), metadata.modified().ok());
    let cache = READ.get_or_init(Default::default);
    if let Some((known, thinking)) = cache.lock().ok().and_then(|read| read.get(path).copied()) {
        if known == identity {
            return Ok(thinking);
        }
    }
    let thinking = read_gguf_chat_template_thinking(&mut BufferedGguf::new(file))
        .map_err(|err| unreadable(&err))?;
    if let Ok(mut read) = cache.lock() {
        read.insert(path.to_path_buf(), (identity, thinking));
    }
    Ok(thinking)
}

fn read_gguf_chat_template_thinking<R: Read + Seek>(
    reader: &mut R,
) -> Result<crate::models::ChatTemplateThinking> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Err(PumasError::Other("not a GGUF file".into()));
    }
    let metadata_kv_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if metadata_kv_count > MAX_METADATA_KV_COUNT {
        return Err(PumasError::Other(format!(
            "GGUF key count {metadata_kv_count} exceeds bounded limit {MAX_METADATA_KV_COUNT}"
        )));
    }
    for _ in 0..metadata_kv_count {
        let key = cursor.read_string()?;
        let value_type = cursor.read_u32()?;
        if let GgufValue::String(template) = read_value(&mut cursor, value_type)? {
            if key == "tokenizer.chat_template" {
                return Ok(crate::models::ChatTemplateThinking::from_template(
                    &template,
                ));
            }
        }
    }
    Ok(crate::models::ChatTemplateThinking::NONE)
}

/// Whether the GGUF package at `primary` has a ranking head, checking every
/// shard of a split package (`name-00001-of-00003.gguf`): the head may sit in
/// any of them. `None` when any shard is missing or unreadable, so the
/// runtime reports its own reason.
pub(crate) fn gguf_package_has_ranking_head(primary: &Path) -> Option<bool> {
    let shards = gguf_split_shards(primary).unwrap_or_else(|| vec![primary.to_path_buf()]);
    let mut found = false;
    for shard in shards {
        found |= gguf_serving_facts(&shard)?.ranking_head;
    }
    Some(found)
}

/// Every shard path of a split GGUF named `<stem>-NNNNN-of-MMMMM.gguf`.
pub(crate) fn gguf_split_shards(primary: &Path) -> Option<Vec<std::path::PathBuf>> {
    let name = primary.file_name()?.to_str()?;
    let stem = name.strip_suffix(".gguf")?;
    let (head, total) = stem.rsplit_once("-of-")?;
    let (base, index) = head.rsplit_once('-')?;
    if total.len() != 5
        || index.len() != 5
        || !total
            .bytes()
            .chain(index.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let count: u32 = total.parse().ok().filter(|count| *count > 1)?;
    let directory = primary.parent()?;
    Some(
        (1..=count)
            .map(|shard| directory.join(format!("{base}-{shard:05}-of-{total}.gguf")))
            .collect(),
    )
}

fn read_gguf_serving_facts<R: Read + Seek>(reader: &mut R) -> Result<GgufServingFacts> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Err(PumasError::Other("not a GGUF file".into()));
    }
    let tensor_count = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let metadata_kv_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if metadata_kv_count > MAX_METADATA_KV_COUNT || tensor_count > MAX_TENSOR_COUNT {
        return Err(PumasError::Other(
            "GGUF key or tensor count exceeds bounded limit".into(),
        ));
    }
    let mut facts = GgufServingFacts::default();
    for _ in 0..metadata_kv_count {
        let key = cursor.read_string()?;
        let value_type = cursor.read_u32()?;
        match read_value(&mut cursor, value_type)? {
            GgufValue::Bool(causal) if key.ends_with(".attention.causal") => {
                facts.non_causal = !causal;
            }
            GgufValue::Unsigned(tokens) if key.ends_with(".context_length") && tokens > 0 => {
                facts.context_length = Some(tokens);
            }
            GgufValue::Signed(tokens) if key.ends_with(".context_length") && tokens > 0 => {
                facts.context_length = u64::try_from(tokens).ok();
            }
            _ => {}
        }
    }
    // Tensor infos follow the metadata: name, dimension count, dimensions,
    // element type (u32) and data offset (u64).
    for _ in 0..tensor_count {
        let name = cursor.read_string()?;
        let dims = cursor.read_u32()?;
        if dims > MAX_TENSOR_DIMS {
            return Err(PumasError::Other(format!(
                "GGUF tensor {name} has {dims} dimensions"
            )));
        }
        if name == RANKING_HEAD_TENSOR {
            facts.ranking_head = true;
            break;
        }
        cursor.skip_bytes(u64::from(dims) * 8 + 4 + 8)?;
    }
    Ok(facts)
}

/// A file name that can carry a package's decision-head evidence: a GGUF
/// that is not a projector (`mmproj`) and, for a split package
/// (`name-00002-of-00003.gguf`), its first shard, which holds the model keys.
/// The download preflight and classification after download read the same
/// set: top-level files with such a name.
pub(crate) fn is_primary_gguf_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let Some(stem) = lower.strip_suffix(".gguf") else {
        return false;
    };
    if lower.contains("mmproj") {
        return false;
    }
    match stem
        .rsplit_once("-of-")
        .and_then(|(head, _)| head.rsplit_once('-'))
    {
        Some((_, index)) if index.len() == 5 && index.bytes().all(|b| b.is_ascii_digit()) => {
            index == "00001"
        }
        _ => true,
    }
}

/// A GGUF header with string-valued keys, as llama.cpp writes them, followed
/// by `tail` zero bytes standing in for the rest of the file.
#[cfg(test)]
pub(crate) fn test_gguf_with_string_keys(keys: &[(&str, &str)], tail: usize) -> Vec<u8> {
    let mut bytes = GGUF_MAGIC.to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes());
    bytes.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    for (key, value) in keys {
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
    bytes.resize(bytes.len() + tail, 0);
    bytes
}

/// Bytes a decision-head read may need: the header and the bounded metadata
/// section. A remote header read never buffers more than this.
pub(crate) const MAX_GGUF_METADATA_PREFIX_BYTES: u64 = GGUF_HEADER_LEN + MAX_METADATA_BYTES;

/// What a GGUF's model keys show about a llama.cpp decision head
/// (`<arch>.decision.type`, which precedes the tokenizer keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GgufDecisionHeadProbe {
    /// The model keys were read to their end (the first `tokenizer.*` key, or
    /// the declared key count).
    Declared(bool),
    /// The bytes end before the model keys do.
    NeedMore,
    /// Not a GGUF, or its metadata breaks a bound; the reason says which.
    Unreadable(String),
}

/// Whether the GGUF at `path` declares a decision head. `None` when it is not
/// a readable GGUF. Classification after download uses this; the download
/// preflight reads the same keys from a remote header prefix.
pub(crate) fn gguf_declares_decision_head(path: &Path) -> Option<bool> {
    let file = File::open(path).ok()?;
    read_gguf_decision_head(&mut BufferedGguf::new(file)).ok()
}

/// Read the decision-head evidence from the first bytes of a GGUF.
/// `complete_file` says the prefix is the whole file, so running out of bytes
/// is a malformed file rather than a reason to read further.
pub(crate) fn probe_gguf_decision_head(
    prefix: &[u8],
    complete_file: bool,
) -> GgufDecisionHeadProbe {
    let mut reader = PrefixReader {
        inner: std::io::Cursor::new(prefix),
        ran_out: false,
    };
    match read_gguf_decision_head(&mut reader) {
        Ok(declared) => GgufDecisionHeadProbe::Declared(declared),
        Err(_) if reader.ran_out && !complete_file => GgufDecisionHeadProbe::NeedMore,
        Err(error) => GgufDecisionHeadProbe::Unreadable(error.to_string()),
    }
}

fn read_gguf_decision_head<R: Read + Seek>(reader: &mut R) -> Result<bool> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Err(PumasError::Other("not a GGUF file".into()));
    }
    let metadata_kv_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if metadata_kv_count > MAX_METADATA_KV_COUNT {
        return Err(PumasError::Other(format!(
            "GGUF key count {metadata_kv_count} exceeds bounded limit {MAX_METADATA_KV_COUNT}"
        )));
    }
    for _ in 0..metadata_kv_count {
        let key = cursor.read_string()?;
        // Model keys precede the (large) tokenizer arrays.
        if key.starts_with("tokenizer.") {
            return Ok(false);
        }
        if key.ends_with(".decision.type") {
            return Ok(true);
        }
        let value_type = cursor.read_u32()?;
        read_value(&mut cursor, value_type)?;
    }
    Ok(false)
}

/// A byte prefix that records whether a read or seek ran past its end.
struct PrefixReader<'a> {
    inner: std::io::Cursor<&'a [u8]>,
    ran_out: bool,
}

impl Read for PrefixReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read < buf.len() {
            self.ran_out = true;
        }
        Ok(read)
    }
}

impl Seek for PrefixReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        let offset = self.inner.seek(position)?;
        if offset > self.inner.get_ref().len() as u64 {
            self.ran_out = true;
        }
        Ok(offset)
    }
}
pub(crate) fn invalid_gguf_package_evidence(companion_artifacts: &[String]) -> GgufPackageEvidence {
    GgufPackageEvidence {
        status: PackageFactStatus::Invalid,
        companion_artifacts: companion_artifacts.to_vec(),
        ..GgufPackageEvidence::default()
    }
}

fn read_gguf_package_evidence<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
    companion_artifacts: &[String],
) -> Result<GgufPackageEvidence> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Ok(invalid_gguf_package_evidence(companion_artifacts));
    }

    let _version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let _tensor_count = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let metadata_kv_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if metadata_kv_count > MAX_METADATA_KV_COUNT {
        return Err(PumasError::Other(format!(
            "GGUF metadata key count {metadata_kv_count} exceeds bounded limit {MAX_METADATA_KV_COUNT}"
        )));
    }

    let mut evidence = GgufPackageEvidence {
        status: PackageFactStatus::Present,
        companion_artifacts: companion_artifacts.to_vec(),
        ..GgufPackageEvidence::default()
    };
    let mut metadata_keys = BTreeSet::new();

    for _ in 0..metadata_kv_count {
        let key = cursor.read_string()?;
        metadata_keys.insert(key.clone());
        let value_type = cursor.read_u32()?;
        match read_value(&mut cursor, value_type)? {
            GgufValue::String(value) => apply_string_value(&mut evidence, &key, value),
            GgufValue::Unsigned(value) => apply_unsigned_value(&mut evidence, &key, value),
            GgufValue::Signed(value) => apply_signed_value(&mut evidence, &key, value),
            GgufValue::Bool(_) | GgufValue::Other => {}
        }
    }

    evidence.metadata_keys = metadata_keys.into_iter().collect();
    apply_filename_quantization_fallback(&mut evidence, path);
    Ok(evidence)
}

fn apply_string_value(evidence: &mut GgufPackageEvidence, key: &str, value: String) {
    match key {
        "general.architecture" => evidence.architecture = non_empty(value),
        "general.file_type" => {
            evidence.file_type = non_empty(value.clone());
            set_header_quantization(evidence, value);
        }
        "general.quantization" | "general.quantization_type" | "quantization" => {
            set_header_quantization(evidence, value);
        }
        "tokenizer.ggml.model" | "tokenizer.model" => evidence.tokenizer_model = non_empty(value),
        "tokenizer.chat_template" => evidence.chat_template_present = Some(!value.is_empty()),
        "general.type" | "general.task" | "general.task_type" => {
            evidence.task_type = non_empty(value)
        }
        _ => {}
    }
}

fn apply_unsigned_value(evidence: &mut GgufPackageEvidence, key: &str, value: u64) {
    match key {
        "general.file_type" => {
            let label = gguf_file_type_label(value).to_string();
            evidence.file_type = Some(label.clone());
            set_header_quantization(evidence, label);
        }
        key if key.ends_with(".context_length") => evidence.context_length = Some(value),
        key if key.ends_with(".embedding_length") => evidence.embedding_length = Some(value),
        key if key.ends_with(".block_count") => evidence.block_count = Some(value),
        key if key.ends_with(".attention.head_count") => {
            evidence.attention_head_count = Some(value)
        }
        _ => {}
    }
}

fn apply_signed_value(evidence: &mut GgufPackageEvidence, key: &str, value: i64) {
    let Ok(unsigned) = u64::try_from(value) else {
        return;
    };
    apply_unsigned_value(evidence, key, unsigned);
}

fn set_header_quantization(evidence: &mut GgufPackageEvidence, value: String) {
    if value.is_empty() {
        return;
    }
    evidence.quantization = Some(value);
    evidence.value_source = Some(PackageFactValueSource::Header);
}

fn apply_filename_quantization_fallback(evidence: &mut GgufPackageEvidence, path: &Path) {
    if evidence.quantization.is_some() {
        return;
    }
    if let Some(quantization) = quantization_from_filename(path) {
        evidence.quantization = Some(quantization);
        evidence.value_source = Some(PackageFactValueSource::FilenameWeak);
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum GgufValue {
    String(String),
    Unsigned(u64),
    Signed(i64),
    Bool(bool),
    Other,
}

fn read_value<R: Read + Seek>(
    cursor: &mut BoundedGgufReader<'_, R>,
    value_type: u32,
) -> Result<GgufValue> {
    match value_type {
        0 => Ok(GgufValue::Unsigned(u64::from(cursor.read_u8()?))),
        1 => Ok(GgufValue::Signed(i64::from(cursor.read_i8()?))),
        2 => Ok(GgufValue::Unsigned(u64::from(cursor.read_u16()?))),
        3 => Ok(GgufValue::Signed(i64::from(cursor.read_i16()?))),
        4 => Ok(GgufValue::Unsigned(u64::from(cursor.read_u32()?))),
        5 => Ok(GgufValue::Signed(i64::from(cursor.read_i32()?))),
        6 => {
            cursor.skip_bytes(4)?;
            Ok(GgufValue::Other)
        }
        7 => Ok(GgufValue::Bool(cursor.read_u8()? != 0)),
        8 => Ok(GgufValue::String(cursor.read_string()?)),
        9 => {
            skip_array(cursor, 0)?;
            Ok(GgufValue::Other)
        }
        10 => Ok(GgufValue::Unsigned(cursor.read_u64()?)),
        11 => Ok(GgufValue::Signed(cursor.read_i64()?)),
        12 => {
            cursor.skip_bytes(8)?;
            Ok(GgufValue::Other)
        }
        _ => Err(PumasError::Other(format!(
            "Unsupported GGUF metadata value type {value_type}"
        ))),
    }
}

fn skip_array<R: Read + Seek>(cursor: &mut BoundedGgufReader<'_, R>, depth: usize) -> Result<()> {
    if depth > MAX_ARRAY_DEPTH {
        return Err(PumasError::Other(
            "GGUF metadata array nesting exceeds bounded limit".into(),
        ));
    }
    let array_type = cursor.read_u32()?;
    let len = cursor.read_u64()?;
    if len > MAX_ARRAY_ELEMENTS {
        return Err(PumasError::Other(format!(
            "GGUF metadata array length {len} exceeds bounded limit {MAX_ARRAY_ELEMENTS}"
        )));
    }
    for _ in 0..len {
        skip_value(cursor, array_type, depth + 1)?;
    }
    Ok(())
}

fn skip_value<R: Read + Seek>(
    cursor: &mut BoundedGgufReader<'_, R>,
    value_type: u32,
    depth: usize,
) -> Result<()> {
    match value_type {
        0 | 1 | 7 => cursor.skip_bytes(1),
        2 | 3 => cursor.skip_bytes(2),
        4..=6 => cursor.skip_bytes(4),
        8 => {
            let len = cursor.read_u64()?;
            cursor.skip_string_bytes(len)
        }
        9 => skip_array(cursor, depth),
        10..=12 => cursor.skip_bytes(8),
        _ => Err(PumasError::Other(format!(
            "Unsupported GGUF metadata value type {value_type}"
        ))),
    }
}

struct BoundedGgufReader<'a, R> {
    inner: &'a mut R,
    metadata_bytes_read: u64,
}

impl<'a, R: Read + Seek> BoundedGgufReader<'a, R> {
    fn new(inner: &'a mut R) -> Self {
        Self {
            inner,
            metadata_bytes_read: 0,
        }
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0_u8; N];
        self.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        self.track_bytes(buf.len() as u64)?;
        self.inner
            .read_exact(buf)
            .map_err(|err| PumasError::Other(format!("Corrupt GGUF metadata: {err}")))
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_array::<1>()?[0])
    }

    fn read_i8(&mut self) -> Result<i8> {
        Ok(i8::from_le_bytes(self.read_array::<1>()?))
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_string(&mut self) -> Result<String> {
        let len = self.read_u64()?;
        if len > MAX_STRING_BYTES {
            return Err(PumasError::Other(format!(
                "GGUF metadata string length {len} exceeds bounded limit {MAX_STRING_BYTES}"
            )));
        }
        let len = usize::try_from(len).map_err(|_| {
            PumasError::Other("GGUF metadata string length does not fit usize".into())
        })?;
        let mut bytes = vec![0_u8; len];
        self.read_exact(&mut bytes)?;
        String::from_utf8(bytes)
            .map_err(|_| PumasError::Other("Invalid UTF-8 in GGUF metadata string".into()))
    }

    fn skip_bytes(&mut self, len: u64) -> Result<()> {
        self.track_bytes(len)?;
        let offset = i64::try_from(len)
            .map_err(|_| PumasError::Other("GGUF metadata skip length does not fit i64".into()))?;
        self.inner
            .seek(SeekFrom::Current(offset))
            .map_err(|err| PumasError::Other(format!("Corrupt GGUF metadata: {err}")))?;
        Ok(())
    }

    /// Bytes read or skipped from the start of the file.
    fn position(&self) -> u64 {
        self.metadata_bytes_read
    }

    fn skip_string_bytes(&mut self, len: u64) -> Result<()> {
        if len > MAX_STRING_BYTES {
            return Err(PumasError::Other(format!(
                "GGUF metadata string length {len} exceeds bounded limit {MAX_STRING_BYTES}"
            )));
        }
        self.skip_bytes(len)
    }

    fn track_bytes(&mut self, len: u64) -> Result<()> {
        self.metadata_bytes_read = self
            .metadata_bytes_read
            .checked_add(len)
            .ok_or_else(|| PumasError::Other("GGUF metadata byte count overflow".into()))?;
        let metadata_without_header = self.metadata_bytes_read.saturating_sub(GGUF_HEADER_LEN);
        if metadata_without_header > MAX_METADATA_BYTES {
            return Err(PumasError::Other(format!(
                "GGUF metadata section exceeds bounded limit {MAX_METADATA_BYTES}"
            )));
        }
        Ok(())
    }
}

// Persisted numeric values follow llama_ftype, not ggml_type/ggml_ftype.
// Never compress retired enum slots: 5 and 6 remain unsupported.
// Source: ggml-org/llama.cpp@99b95488cac0f00ce3f05af113a8c1e287753f87/include/llama.h.
pub(super) const GGUF_FILE_TYPE_INSPECTOR_REVISION: &str = "llama-ftype-v1";

fn gguf_file_type_label(value: u64) -> &'static str {
    match value {
        0 => "ALL_F32",
        1 => "MOSTLY_F16",
        2 => "MOSTLY_Q4_0",
        3 => "MOSTLY_Q4_1",
        4 => "MOSTLY_Q4_1_SOME_F16",
        7 => "MOSTLY_Q8_0",
        8 => "MOSTLY_Q5_0",
        9 => "MOSTLY_Q5_1",
        10 => "MOSTLY_Q2_K",
        11 => "MOSTLY_Q3_K_S",
        12 => "MOSTLY_Q3_K_M",
        13 => "MOSTLY_Q3_K_L",
        14 => "MOSTLY_Q4_K_S",
        15 => "MOSTLY_Q4_K_M",
        16 => "MOSTLY_Q5_K_S",
        17 => "MOSTLY_Q5_K_M",
        18 => "MOSTLY_Q6_K",
        19 => "MOSTLY_IQ2_XXS",
        20 => "MOSTLY_IQ2_XS",
        21 => "MOSTLY_Q2_K_S",
        22 => "MOSTLY_IQ3_XS",
        23 => "MOSTLY_IQ3_XXS",
        24 => "MOSTLY_IQ1_S",
        25 => "MOSTLY_IQ4_NL",
        26 => "MOSTLY_IQ3_S",
        27 => "MOSTLY_IQ3_M",
        28 => "MOSTLY_IQ2_S",
        29 => "MOSTLY_IQ2_M",
        30 => "MOSTLY_IQ4_XS",
        31 => "MOSTLY_IQ1_M",
        32 => "MOSTLY_BF16",
        33 => "MOSTLY_Q4_0_4_4",
        34 => "MOSTLY_Q4_0_4_8",
        35 => "MOSTLY_Q4_0_8_8",
        36 => "MOSTLY_TQ1_0",
        37 => "MOSTLY_TQ2_0",
        38 => "MOSTLY_MXFP4_MOE",
        39 => "MOSTLY_NVFP4",
        40 => "MOSTLY_Q1_0",
        41 => "MOSTLY_Q2_0",
        _ => "UNKNOWN",
    }
}

fn quantization_from_filename(path: &Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    let upper = file_name.to_uppercase();
    KNOWN_GGUF_QUANTS
        .iter()
        .find(|quant| upper.contains(**quant))
        .map(|quant| (*quant).to_string())
}

const KNOWN_GGUF_QUANTS: &[&str] = &[
    "IQ2_XXS", "IQ3_XXS", "Q3_K_S", "Q3_K_M", "Q3_K_L", "Q4_K_S", "Q4_K_M", "Q5_K_S", "Q5_K_M",
    "IQ2_XS", "IQ3_XS", "IQ4_XS", "IQ4_NL", "IQ1_S", "IQ1_M", "IQ2_S", "IQ2_M", "IQ3_S", "IQ3_M",
    "Q2_K", "Q3_K", "Q4_0", "Q4_1", "Q4_K", "Q5_0", "Q5_1", "Q5_K", "Q6_K", "Q8_0",
];

#[path = "gguf_placement.rs"]
mod placement;
#[cfg(test)]
pub(crate) use placement::LayerBytes;
pub(crate) use placement::{gguf_tensor_placement, GgufTensorPlacement};

#[path = "gguf_layout.rs"]
mod layout;
pub(crate) use layout::{gguf_layout, GgufLayout};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_type_labels_preserve_upstream_numeric_gaps_and_variants() {
        for (number, expected) in [
            (5, "UNKNOWN"),
            (6, "UNKNOWN"),
            (7, "MOSTLY_Q8_0"),
            (10, "MOSTLY_Q2_K"),
            (13, "MOSTLY_Q3_K_L"),
            (14, "MOSTLY_Q4_K_S"),
            (15, "MOSTLY_Q4_K_M"),
            (16, "MOSTLY_Q5_K_S"),
            (17, "MOSTLY_Q5_K_M"),
            (18, "MOSTLY_Q6_K"),
            (32, "MOSTLY_BF16"),
            (36, "MOSTLY_TQ1_0"),
            (37, "MOSTLY_TQ2_0"),
            (38, "MOSTLY_MXFP4_MOE"),
            (39, "MOSTLY_NVFP4"),
            (40, "MOSTLY_Q1_0"),
            (41, "MOSTLY_Q2_0"),
            (1024, "UNKNOWN"),
        ] {
            assert_eq!(gguf_file_type_label(number), expected, "file type {number}");
        }
    }

    #[test]
    fn extracts_header_metadata_without_tensor_data() {
        let temp_dir = tempfile::tempdir().unwrap();
        let path = temp_dir.path().join("model.gguf");
        write_minimal_gguf(
            &path,
            &[
                kv_string("general.architecture", "llama"),
                kv_u32("general.file_type", 15),
                kv_string("tokenizer.ggml.model", "llama"),
                kv_string("tokenizer.chat_template", "{{ messages }}"),
                kv_u64("llama.context_length", 4096),
                kv_u64("llama.embedding_length", 4096),
                kv_u64("llama.block_count", 32),
                kv_u64("llama.attention.head_count", 32),
                kv_string("general.type", "model"),
            ],
        );
        append_unread_tensor_payload_marker(&path);

        let evidence = gguf_package_evidence(&path, &[]).unwrap();

        assert_eq!(evidence.status, PackageFactStatus::Present);
        assert_eq!(evidence.architecture.as_deref(), Some("llama"));
        assert_eq!(evidence.file_type.as_deref(), Some("MOSTLY_Q4_K_M"));
        assert_eq!(evidence.quantization.as_deref(), Some("MOSTLY_Q4_K_M"));
        assert_eq!(evidence.value_source, Some(PackageFactValueSource::Header));
        assert_eq!(evidence.tokenizer_model.as_deref(), Some("llama"));
        assert_eq!(evidence.chat_template_present, Some(true));
        assert_eq!(evidence.context_length, Some(4096));
        assert_eq!(evidence.embedding_length, Some(4096));
        assert_eq!(evidence.block_count, Some(32));
        assert_eq!(evidence.attention_head_count, Some(32));
        assert_eq!(evidence.task_type.as_deref(), Some("model"));
        assert!(evidence
            .metadata_keys
            .contains(&"general.architecture".to_string()));
    }

    #[test]
    fn reports_invalid_or_corrupt_headers() {
        let temp_dir = tempfile::tempdir().unwrap();
        let invalid_path = temp_dir.path().join("invalid.gguf");
        let mut invalid_header = [0_u8; 24];
        invalid_header[..4].copy_from_slice(b"NOTG");
        std::fs::write(&invalid_path, invalid_header).unwrap();

        let invalid = gguf_package_evidence(&invalid_path, &[]).unwrap();
        assert_eq!(invalid.status, PackageFactStatus::Invalid);
        assert!(invalid.metadata_keys.is_empty());

        let corrupt_path = temp_dir.path().join("corrupt.gguf");
        std::fs::write(&corrupt_path, b"GGUF").unwrap();

        let error = gguf_package_evidence(&corrupt_path, &[]).unwrap_err();
        assert!(error.to_string().contains("Corrupt GGUF metadata"));
    }

    #[test]
    fn uses_filename_quantization_only_as_weak_fallback() {
        let temp_dir = tempfile::tempdir().unwrap();
        let path = temp_dir.path().join("tiny-Q4_K_M.gguf");
        write_minimal_gguf(&path, &[kv_string("general.architecture", "llama")]);

        let evidence = gguf_package_evidence(&path, &[]).unwrap();

        assert_eq!(evidence.quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(
            evidence.value_source,
            Some(PackageFactValueSource::FilenameWeak)
        );
        assert_eq!(evidence.file_type, None);
    }

    #[test]
    fn preserves_caller_supplied_companion_evidence() {
        let temp_dir = tempfile::tempdir().unwrap();
        let path = temp_dir.path().join("model.gguf");
        write_minimal_gguf(&path, &[kv_string("general.architecture", "llava")]);

        let evidence = gguf_package_evidence(
            &path,
            &[
                "mmproj-model-f16.gguf".to_string(),
                "vision/mmproj.gguf".to_string(),
            ],
        )
        .unwrap();

        assert_eq!(
            evidence.companion_artifacts,
            vec![
                "mmproj-model-f16.gguf".to_string(),
                "vision/mmproj.gguf".to_string()
            ]
        );
    }

    fn write_minimal_gguf(path: &Path, metadata: &[Vec<u8>]) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(GGUF_MAGIC);
        bytes.extend_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.extend_from_slice(&(metadata.len() as u64).to_le_bytes());
        for kv in metadata {
            bytes.extend_from_slice(kv);
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn append_unread_tensor_payload_marker(path: &Path) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"tensor-data-must-not-be-read").unwrap();
    }

    /// A GGUF with the given metadata entries and tensor names.
    fn gguf_with(entries: &[Vec<u8>], tensors: &[&str]) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for entry in entries {
            bytes.extend_from_slice(entry);
        }
        for name in tensors {
            write_string(&mut bytes, name);
            bytes.extend_from_slice(&2_u32.to_le_bytes());
            bytes.extend_from_slice(&1024_u64.to_le_bytes());
            bytes.extend_from_slice(&2_u64.to_le_bytes());
            bytes.extend_from_slice(&8_u32.to_le_bytes());
            bytes.extend_from_slice(&0_u64.to_le_bytes());
        }
        bytes
    }

    fn kv_bool(key: &str, value: bool) -> Vec<u8> {
        let mut bytes = kv_header(key, 7);
        bytes.push(u8::from(value));
        bytes
    }

    fn serving_facts(bytes: Vec<u8>) -> GgufServingFacts {
        read_gguf_serving_facts(&mut std::io::Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn serving_facts_read_causality_context_and_the_ranking_head() {
        // Laya: a non-causal ModernBERT encoder with a classification head.
        let laya = serving_facts(gguf_with(
            &[
                kv_string("general.architecture", "modern-bert"),
                kv_u32("modern-bert.context_length", 8192),
                kv_bool("modern-bert.attention.causal", false),
            ],
            &[
                "token_embd.weight",
                "blk.0.attn_qkv.weight",
                "cls.output.weight",
            ],
        ));
        assert_eq!(laya.context_length, Some(8192));
        assert!(laya.non_causal);
        assert!(laya.ranking_head);

        // A reranker GGUF converted as a plain language model has only the
        // vocabulary head, which llama.cpp's reranking mode cannot score with.
        let headless = serving_facts(gguf_with(
            &[
                kv_string("general.architecture", "qwen3"),
                kv_u64("qwen3.context_length", 40960),
            ],
            &["output.weight", "output_norm.weight", "token_embd.weight"],
        ));
        assert_eq!(headless.context_length, Some(40960));
        assert!(!headless.non_causal);
        assert!(!headless.ranking_head);

        // Causal unless the header says otherwise.
        assert!(
            !serving_facts(gguf_with(&[kv_bool("qwen35.attention.causal", true)], &[])).non_causal
        );
        assert!(read_gguf_serving_facts(&mut std::io::Cursor::new(b"NOPE".repeat(6))).is_err());
    }

    /// A source that counts the reads and seeks that reach it.
    struct CountingSource {
        inner: std::io::Cursor<Vec<u8>>,
        calls: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Read for CountingSource {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.calls.set(self.calls.get() + 1);
            self.inner.read(buf)
        }
    }

    impl Seek for CountingSource {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.calls.set(self.calls.get() + 1);
            self.inner.seek(position)
        }
    }

    #[test]
    fn a_header_is_walked_through_the_buffer_not_field_by_field() {
        // A tokenizer array and tensor index of tens of thousands of small
        // fields, with the ranking head last: every field is read or skipped.
        let tokens = (0..20_000)
            .map(|token| format!("tok{token}"))
            .collect::<Vec<_>>();
        let mut vocabulary = kv_header("tokenizer.ggml.tokens", 9);
        vocabulary.extend_from_slice(&8_u32.to_le_bytes());
        vocabulary.extend_from_slice(&(tokens.len() as u64).to_le_bytes());
        for token in &tokens {
            write_string(&mut vocabulary, token);
        }
        let mut tensors = (0..10_000)
            .map(|tensor| format!("blk.{tensor}.weight"))
            .collect::<Vec<_>>();
        tensors.push(RANKING_HEAD_TENSOR.to_string());
        let names = tensors.iter().map(String::as_str).collect::<Vec<_>>();
        let bytes = gguf_with(&[kv_u32("qwen3.context_length", 40960), vocabulary], &names);
        let expected = serving_facts(bytes.clone());
        assert!(expected.ranking_head);

        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut source = BufferedGguf::new(CountingSource {
            inner: std::io::Cursor::new(bytes.clone()),
            calls: calls.clone(),
        });
        assert_eq!(read_gguf_serving_facts(&mut source).unwrap(), expected);
        let fields = tokens.len() * 2 + tensors.len() * 3;
        assert!(
            calls.get() * 100 < fields,
            "{} reads and seeks reached the file for {fields} fields",
            calls.get()
        );

        // Skips across and within the buffer keep the reported position.
        let mut source = BufferedGguf::new(std::io::Cursor::new(bytes.clone()));
        let mut magic = [0_u8; 4];
        source.read_exact(&mut magic).unwrap();
        assert_eq!(source.seek(SeekFrom::Current(10)).unwrap(), 14);
        let far = i64::try_from(GGUF_READ_BUFFER_BYTES * 2).unwrap();
        assert_eq!(
            source.seek(SeekFrom::Current(far)).unwrap(),
            14 + far as u64
        );
        let mut byte = [0_u8; 1];
        source.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], bytes[14 + far as usize]);
        assert_eq!(source.seek(SeekFrom::Current(-1)).unwrap(), 14 + far as u64);
        assert!(source.seek(SeekFrom::Current(-(15 + far))).is_err());
    }

    #[test]
    fn the_chat_template_declares_its_thinking_controls() {
        let read = |bytes: Vec<u8>| {
            read_gguf_chat_template_thinking(&mut std::io::Cursor::new(bytes)).unwrap()
        };
        let thinking = |template: &str| {
            read(gguf_with(
                &[kv_string("tokenizer.chat_template", template)],
                &[],
            ))
        };
        let toggle = thinking("{% if enable_thinking is defined and not enable_thinking %}");
        let effort = thinking("{{ reasoning_effort | default('medium') }}");
        let plain = thinking("{{ messages }}");
        assert_ne!(toggle, plain);
        assert_ne!(effort, plain);
        assert_ne!(toggle, effort);
        assert_eq!(plain, crate::models::ChatTemplateThinking::NONE);
        assert_eq!(
            read(gguf_with(&[], &[])),
            crate::models::ChatTemplateThinking::NONE
        );
    }

    #[test]
    fn a_chat_template_is_read_again_when_its_file_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("model.gguf");
        let write = |template: &str| {
            std::fs::write(
                &path,
                gguf_with(&[kv_string("tokenizer.chat_template", template)], &[]),
            )
            .unwrap();
        };
        write("{{ messages }}");
        assert_eq!(
            gguf_chat_template_thinking(&path).unwrap(),
            crate::models::ChatTemplateThinking::NONE
        );
        // A longer file: its size changes even when the clock is coarse.
        write("{% if enable_thinking is defined and not enable_thinking %}");
        assert_ne!(
            gguf_chat_template_thinking(&path).unwrap(),
            crate::models::ChatTemplateThinking::NONE
        );
        let missing = gguf_chat_template_thinking(&root.path().join("gone.gguf"))
            .unwrap_err()
            .to_string();
        assert!(missing.contains("could not be read"), "{missing}");
    }

    #[test]
    fn a_split_reranker_has_a_ranking_head_when_any_shard_holds_it() {
        let root = tempfile::tempdir().unwrap();
        let shard = |index: u32, tensors: &[&str]| {
            let path = root
                .path()
                .join(format!("reranker-{index:05}-of-00002.gguf"));
            std::fs::write(&path, gguf_with(&[], tensors)).unwrap();
            path
        };
        let first = shard(1, &["token_embd.weight"]);
        // Only the first shard exists yet: unreadable, so the runtime decides.
        assert_eq!(gguf_package_has_ranking_head(&first), None);
        shard(2, &["cls.output.weight"]);
        assert_eq!(gguf_package_has_ranking_head(&first), Some(true));
        shard(2, &["output.weight"]);
        assert_eq!(gguf_package_has_ranking_head(&first), Some(false));

        let single = root.path().join("single.gguf");
        std::fs::write(&single, gguf_with(&[], &["cls.output.weight"])).unwrap();
        assert_eq!(gguf_package_has_ranking_head(&single), Some(true));
    }

    fn kv_string(key: &str, value: &str) -> Vec<u8> {
        let mut bytes = kv_header(key, 8);
        write_string(&mut bytes, value);
        bytes
    }

    fn kv_u32(key: &str, value: u32) -> Vec<u8> {
        let mut bytes = kv_header(key, 4);
        bytes.extend_from_slice(&value.to_le_bytes());
        bytes
    }

    fn kv_u64(key: &str, value: u64) -> Vec<u8> {
        let mut bytes = kv_header(key, 10);
        bytes.extend_from_slice(&value.to_le_bytes());
        bytes
    }

    fn kv_header(key: &str, value_type: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_string(&mut bytes, key);
        bytes.extend_from_slice(&value_type.to_le_bytes());
        bytes
    }

    fn write_string(bytes: &mut Vec<u8>, value: &str) {
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
}
