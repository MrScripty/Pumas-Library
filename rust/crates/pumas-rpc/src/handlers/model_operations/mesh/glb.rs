//! Bounded inspection of a generated glTF 2.0 binary (GLB): the header, the
//! JSON chunk, and the vertex and face counts its accessors declare.
//!
//! The runtime's file is untrusted. Pumas reads the 12-byte header and the
//! first chunk's header, refuses a JSON chunk larger than the contract's JSON
//! bound, and counts from the declared accessors with checked arithmetic. The
//! binary chunk (geometry and textures) is never read here.
use super::super::types::MAX_BYTES;
use std::io::Read;

/// "glTF" in little-endian.
const MAGIC: u32 = 0x4654_6C67;
/// "JSON" chunk type.
const JSON_CHUNK: u32 = 0x4E4F_534A;
/// glTF primitive modes (glTF 2.0 specification, 3.7.2.1).
const MODE_TRIANGLES: u64 = 4;
const MODE_TRIANGLE_STRIP: u64 = 5;
const MODE_TRIANGLE_FAN: u64 = 6;

/// What a GLB declares about its geometry and materials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GlbFacts {
    pub meshes: u64,
    pub vertices: u64,
    pub faces: u64,
    pub materials: u64,
    pub textures: u64,
    pub extensions_used: Vec<String>,
}

/// Inspect the GLB at `path`.
pub(crate) fn inspect_file(path: &std::path::Path) -> Result<GlbFacts, String> {
    let file =
        std::fs::File::open(path).map_err(|error| format!("cannot open the GLB: {error}"))?;
    let length = file
        .metadata()
        .map_err(|error| format!("cannot read the GLB size: {error}"))?
        .len();
    inspect(file, length)
}

/// Inspect a GLB of `file_length` bytes read from `reader`.
pub(crate) fn inspect(mut reader: impl Read, file_length: u64) -> Result<GlbFacts, String> {
    let mut header = [0u8; 20];
    reader
        .read_exact(&mut header)
        .map_err(|_| "the file is shorter than a GLB header".to_string())?;
    let word = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    if word(0) != MAGIC {
        return Err("the file is not a glTF binary (no glTF magic)".into());
    }
    if word(4) != 2 {
        return Err(format!("the GLB container is version {}, not 2", word(4)));
    }
    if u64::from(word(8)) != file_length {
        return Err(format!(
            "the GLB header declares {} bytes but the file has {file_length}",
            word(8)
        ));
    }
    let json_length = u64::from(word(12));
    if word(16) != JSON_CHUNK {
        return Err("the GLB's first chunk is not its JSON chunk".into());
    }
    if json_length > MAX_BYTES as u64 || json_length + 20 > file_length {
        return Err(format!(
            "the GLB JSON chunk of {json_length} bytes exceeds the file or the {MAX_BYTES}-byte JSON bound"
        ));
    }
    let mut json = vec![0u8; json_length as usize];
    reader
        .read_exact(&mut json)
        .map_err(|_| "the GLB JSON chunk is truncated".to_string())?;
    let document: serde_json::Value = serde_json::from_slice(&json)
        .map_err(|error| format!("the GLB JSON is invalid: {error}"))?;
    facts(&document)
}

fn facts(document: &serde_json::Value) -> Result<GlbFacts, String> {
    let version = document
        .pointer("/asset/version")
        .and_then(serde_json::Value::as_str);
    if !version.is_some_and(|version| version.starts_with("2.")) {
        return Err(format!("the glTF asset version is {version:?}, not 2.x"));
    }
    let list = |name: &str| -> Result<&[serde_json::Value], String> {
        match document.get(name) {
            None => Ok(&[]),
            Some(serde_json::Value::Array(items)) => Ok(items),
            Some(_) => Err(format!("glTF `{name}` is not an array")),
        }
    };
    let accessors = list("accessors")?;
    let meshes = list("meshes")?;
    if meshes.is_empty() {
        return Err("the glTF holds no mesh".into());
    }
    let accessor_count = |index: &serde_json::Value| -> Result<u64, String> {
        let index = index
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .ok_or("a glTF accessor index is not a whole number")?;
        accessors
            .get(index)
            .and_then(|accessor| accessor.get("count"))
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| format!("glTF accessor {index} is missing or has no count"))
    };
    let overflow = || "the glTF counts overflow".to_string();
    let (mut vertices, mut faces) = (0u64, 0u64);
    for mesh in meshes {
        let primitives = mesh
            .get("primitives")
            .and_then(serde_json::Value::as_array)
            .ok_or("a glTF mesh has no primitives")?;
        for primitive in primitives {
            let positions = primitive
                .pointer("/attributes/POSITION")
                .ok_or("a glTF primitive has no POSITION attribute")?;
            let position_count = accessor_count(positions)?;
            vertices = vertices.checked_add(position_count).ok_or_else(overflow)?;
            let corners = match primitive.get("indices") {
                Some(indices) => accessor_count(indices)?,
                None => position_count,
            };
            let mode = primitive
                .get("mode")
                .map(|mode| mode.as_u64().ok_or("a glTF primitive mode is not a number"))
                .transpose()?
                .unwrap_or(MODE_TRIANGLES);
            let primitive_faces = match mode {
                MODE_TRIANGLES => corners / 3,
                MODE_TRIANGLE_STRIP | MODE_TRIANGLE_FAN => corners.saturating_sub(2),
                // Points and lines have no faces.
                0..=3 => 0,
                other => return Err(format!("glTF primitive mode {other} is not defined")),
            };
            faces = faces.checked_add(primitive_faces).ok_or_else(overflow)?;
        }
    }
    Ok(GlbFacts {
        meshes: meshes.len() as u64,
        vertices,
        faces,
        materials: list("materials")?.len() as u64,
        textures: list("textures")?.len() as u64,
        extensions_used: list("extensionsUsed")?
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
    })
}

#[cfg(test)]
pub(crate) fn synthetic(json: &serde_json::Value, binary: &[u8]) -> Vec<u8> {
    let mut json = serde_json::to_vec(json).unwrap();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let mut bin = binary.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let total = 12 + 8 + json.len() + if bin.is_empty() { 0 } else { 8 + bin.len() };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    if !bin.is_empty() {
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn triangle_mesh(positions: u64, indices: Option<u64>, mode: Option<u64>) -> serde_json::Value {
        let mut primitive = json!({"attributes": {"POSITION": 0}});
        let mut accessors =
            vec![json!({"count": positions, "type": "VEC3", "componentType": 5126})];
        if let Some(indices) = indices {
            accessors.push(json!({"count": indices, "type": "SCALAR", "componentType": 5125}));
            primitive["indices"] = json!(1);
        }
        if let Some(mode) = mode {
            primitive["mode"] = json!(mode);
        }
        json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["EXT_texture_webp"],
            "accessors": accessors,
            "meshes": [{"primitives": [primitive]}],
            "materials": [{"pbrMetallicRoughness": {}}],
            "textures": [{}, {}],
        })
    }

    fn inspect_bytes(bytes: &[u8]) -> Result<GlbFacts, String> {
        inspect(bytes, bytes.len() as u64)
    }

    #[test]
    fn counts_vertices_and_faces_from_the_declared_accessors() {
        let glb = synthetic(&triangle_mesh(257_906, Some(870_726), None), &[0; 8]);
        let facts = inspect_bytes(&glb).unwrap();
        assert_eq!(
            (facts.meshes, facts.vertices, facts.faces),
            (1, 257_906, 290_242)
        );
        assert_eq!((facts.materials, facts.textures), (1, 2));
        assert_eq!(facts.extensions_used, ["EXT_texture_webp"]);
        // Without indices a triangle list is one face per three positions;
        // a strip has two fewer faces than corners; points have none.
        assert_eq!(
            inspect_bytes(&synthetic(&triangle_mesh(9, None, None), &[]))
                .unwrap()
                .faces,
            3
        );
        assert_eq!(
            inspect_bytes(&synthetic(&triangle_mesh(9, None, Some(5)), &[]))
                .unwrap()
                .faces,
            7
        );
        assert_eq!(
            inspect_bytes(&synthetic(&triangle_mesh(9, None, Some(0)), &[]))
                .unwrap()
                .faces,
            0
        );
    }

    #[test]
    fn refuses_files_that_are_not_a_complete_gltf_2_binary_with_a_mesh() {
        let good = synthetic(&triangle_mesh(3, None, None), &[]);
        let mut wrong_magic = good.clone();
        wrong_magic[0] = b'X';
        assert!(inspect_bytes(&wrong_magic).unwrap_err().contains("magic"));
        let mut version_one = good.clone();
        version_one[4] = 1;
        assert!(inspect_bytes(&version_one)
            .unwrap_err()
            .contains("version 1"));
        assert!(inspect(&good[..], good.len() as u64 + 4)
            .unwrap_err()
            .contains("declares"));
        assert!(inspect_bytes(&good[..10]).unwrap_err().contains("shorter"));
        let mut huge = good.clone();
        huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(inspect_bytes(&huge).unwrap_err().contains("JSON bound"));
        let no_mesh = synthetic(&json!({"asset": {"version": "2.0"}, "meshes": []}), &[]);
        assert!(inspect_bytes(&no_mesh).unwrap_err().contains("no mesh"));
        let old = synthetic(&json!({"asset": {"version": "1.0"}, "meshes": [{}]}), &[]);
        assert!(inspect_bytes(&old).unwrap_err().contains("not 2.x"));
        let dangling = synthetic(
            &json!({"asset": {"version": "2.0"}, "meshes": [{"primitives": [{"attributes": {"POSITION": 4}}]}]}),
            &[],
        );
        assert!(inspect_bytes(&dangling).unwrap_err().contains("accessor 4"));
        let overflowing = synthetic(
            &json!({"asset": {"version": "2.0"},
                    "accessors": [{"count": u64::MAX}],
                    "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}, {"attributes": {"POSITION": 0}}]}]}),
            &[],
        );
        assert!(inspect_bytes(&overflowing)
            .unwrap_err()
            .contains("overflow"));
    }
}
