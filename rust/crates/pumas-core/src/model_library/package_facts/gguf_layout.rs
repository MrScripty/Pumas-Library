//! A GGUF file's scalar keys and tensor shapes, for telling what kind of file
//! it is (a language model, a vision projector, a diffusion model's weights).

use super::{
    read_value, BoundedGgufReader, BufferedGguf, GgufValue, GGUF_MAGIC, MAX_METADATA_KV_COUNT,
    MAX_TENSOR_COUNT, MAX_TENSOR_DIMS,
};
use crate::error::{PumasError, Result};
use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::Path;

/// The longest text value kept: names and addresses, not chat templates.
const MAX_KEPT_TEXT_BYTES: usize = 1024;

/// A GGUF header without its arrays and long texts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GgufLayout {
    pub texts: BTreeMap<String, String>,
    pub numbers: BTreeMap<String, u64>,
    /// Every tensor's name and shape, outermost dimension first (as
    /// safetensors lists them; GGUF stores the reverse).
    pub tensors: Vec<(String, Vec<u64>)>,
}

impl GgufLayout {
    pub(crate) fn architecture(&self) -> Option<&str> {
        self.texts.get("general.architecture").map(String::as_str)
    }

    /// The value of `<architecture>.<name>`.
    pub(crate) fn model_number(&self, name: &str) -> Option<u64> {
        let architecture = self.architecture()?;
        self.numbers.get(&format!("{architecture}.{name}")).copied()
    }
}

pub(crate) fn gguf_layout(path: &Path) -> Result<GgufLayout> {
    let file = std::fs::File::open(path).map_err(|err| PumasError::io_with_path(err, path))?;
    read_gguf_layout(&mut BufferedGguf::new(file))
}

fn read_gguf_layout<R: Read + Seek>(reader: &mut R) -> Result<GgufLayout> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Err(PumasError::Other("not a GGUF file".into()));
    }
    let tensor_count = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let key_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if key_count > MAX_METADATA_KV_COUNT || tensor_count > MAX_TENSOR_COUNT {
        return Err(PumasError::Other(
            "GGUF key or tensor count exceeds bounded limit".into(),
        ));
    }
    let mut layout = GgufLayout::default();
    for _ in 0..key_count {
        let key = cursor.read_string()?;
        let value_type = cursor.read_u32()?;
        match read_value(&mut cursor, value_type)? {
            GgufValue::String(text) if text.len() <= MAX_KEPT_TEXT_BYTES => {
                layout.texts.insert(key, text);
            }
            GgufValue::Unsigned(number) => {
                layout.numbers.insert(key, number);
            }
            GgufValue::Signed(number) => {
                if let Ok(number) = u64::try_from(number) {
                    layout.numbers.insert(key, number);
                }
            }
            _ => {}
        }
    }
    for _ in 0..tensor_count {
        let name = cursor.read_string()?;
        let dims = cursor.read_u32()?;
        if dims > MAX_TENSOR_DIMS {
            return Err(PumasError::Other(format!(
                "GGUF tensor {name} has {dims} dimensions"
            )));
        }
        let mut shape = (0..dims)
            .map(|_| cursor.read_u64())
            .collect::<Result<Vec<_>>>()?;
        shape.reverse();
        // Element type (u32) and data offset (u64).
        cursor.skip_bytes(4 + 8)?;
        layout.tensors.push((name, shape));
    }
    Ok(layout)
}
