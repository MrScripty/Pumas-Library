//! The schema rows of a database file, read without SQLite.
//!
//! SQLite parses every statement in the schema, and reads statistics tables
//! the file may bring, before the first query runs. A hostile file can make
//! that take any amount of memory or time. So its schema is read here first,
//! straight from the pages of the
//! [file format](https://www.sqlite.org/fileformat2.html) and within limits,
//! and SQLite only opens a file whose schema passed.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

const HEADER_BYTES: usize = 100;
const MAGIC: &[u8] = b"SQLite format 3\0";
const LEAF: u8 = 0x0d;
const INTERIOR: u8 = 0x05;

pub(super) struct SchemaRow {
    pub kind: String,
    pub name: String,
    pub table: String,
    pub sql: Option<String>,
}

pub(super) struct Schema {
    pub user_version: i32,
    /// UTF-8, the only text encoding Pumas writes.
    pub utf8: bool,
    pub rows: Vec<SchemaRow>,
}

pub(super) struct Limits {
    /// The schema of a later version is another one, so it is not read.
    pub newest_version: i64,
    pub rows: usize,
    /// The longest row: a statement and its names.
    pub row_bytes: usize,
}

#[derive(Debug)]
pub(super) enum SchemaProblem {
    Io(std::io::Error),
    Damaged,
    /// More rows, or a longer one, than any Pumas writes.
    OverLimit,
}

type Parsed<T> = std::result::Result<T, SchemaProblem>;

struct Pages<'a, F> {
    file: &'a mut F,
    size: usize,
    /// The part of a page that holds data.
    usable: usize,
}

impl<F: Read + Seek> Pages<'_, F> {
    fn read(&mut self, number: u32) -> Parsed<Vec<u8>> {
        let index = number.checked_sub(1).ok_or(SchemaProblem::Damaged)?;
        let start = u64::from(index) * self.size as u64;
        let mut page = vec![0; self.size];
        self.file.seek(SeekFrom::Start(start)).map_err(read_error)?;
        self.file.read_exact(&mut page).map_err(read_error)?;
        page.truncate(self.usable);
        Ok(page)
    }
}

fn read_error(error: std::io::Error) -> SchemaProblem {
    match error.kind() {
        std::io::ErrorKind::UnexpectedEof => SchemaProblem::Damaged,
        _ => SchemaProblem::Io(error),
    }
}

/// Read the schema table, which starts on page 1. The header alone is
/// answered for a file with another text encoding or a later version.
pub(super) fn read_schema(file: &mut (impl Read + Seek), limits: &Limits) -> Parsed<Schema> {
    let mut header = [0; HEADER_BYTES];
    file.seek(SeekFrom::Start(0)).map_err(read_error)?;
    file.read_exact(&mut header).map_err(read_error)?;
    if !header.starts_with(MAGIC) {
        return Err(SchemaProblem::Damaged);
    }
    let size = match be16(&header, 16)? {
        1 => 65_536,
        size => usize::from(size),
    };
    let usable = size
        .checked_sub(usize::from(header[20]))
        .filter(|usable| *usable >= 480 && size.is_power_of_two())
        .ok_or(SchemaProblem::Damaged)?;
    let mut schema = Schema {
        user_version: be32(&header, 60)?.cast_signed(),
        utf8: be32(&header, 56)? == 1,
        rows: Vec::new(),
    };
    if !schema.utf8 || i64::from(schema.user_version) > limits.newest_version {
        return Ok(schema);
    }
    let mut pages = Pages { file, size, usable };
    let mut waiting = vec![1];
    let mut seen = HashSet::new();
    while let Some(number) = waiting.pop() {
        // Every page of the table holds a row, or leads to one that does.
        if !seen.insert(number) {
            return Err(SchemaProblem::Damaged);
        }
        if seen.len() > 2 * limits.rows + 1 {
            return Err(SchemaProblem::OverLimit);
        }
        let page = pages.read(number)?;
        let start = if number == 1 { HEADER_BYTES } else { 0 };
        let cells = usize::from(be16(&page, start + 3)?);
        let kind = *page.get(start).ok_or(SchemaProblem::Damaged)?;
        let pointers = match kind {
            LEAF => start + 8,
            INTERIOR => start + 12,
            _ => return Err(SchemaProblem::Damaged),
        };
        if schema.rows.len() + cells > limits.rows {
            return Err(SchemaProblem::OverLimit);
        }
        for cell in 0..cells {
            let at = usize::from(be16(&page, pointers + 2 * cell)?);
            if kind == INTERIOR {
                waiting.push(be32(&page, at)?);
            } else {
                let payload = payload(&mut pages, &page, at, limits)?;
                schema.rows.push(row(&payload)?);
            }
        }
        if kind == INTERIOR {
            waiting.push(be32(&page, start + 8)?);
        }
    }
    Ok(schema)
}

/// The record of the leaf cell at `at`, with the part on overflow pages.
fn payload<F: Read + Seek>(
    pages: &mut Pages<'_, F>,
    page: &[u8],
    at: usize,
    limits: &Limits,
) -> Parsed<Vec<u8>> {
    let mut at = at;
    let length = varint(page, &mut at)?;
    let _row_id = varint(page, &mut at)?;
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length <= limits.row_bytes)
        .ok_or(SchemaProblem::OverLimit)?;
    let usable = pages.usable;
    let local = if length <= usable - 35 {
        length
    } else {
        let least = (usable - 12) * 32 / 255 - 23;
        let fitting = least + (length - least) % (usable - 4);
        if fitting <= usable - 35 {
            fitting
        } else {
            least
        }
    };
    let mut payload = slice(page, at, local)?.to_vec();
    if local < length {
        let mut next = be32(page, at + local)?;
        while payload.len() < length {
            let overflow = pages.read(next)?;
            next = be32(&overflow, 0)?;
            let part = (length - payload.len()).min(usable - 4);
            payload.extend_from_slice(slice(&overflow, 4, part)?);
        }
    }
    Ok(payload)
}

/// `type, name, tbl_name, rootpage, sql`.
fn row(record: &[u8]) -> Parsed<SchemaRow> {
    let mut at = 0;
    let header = usize::try_from(varint(record, &mut at)?).map_err(|_| SchemaProblem::Damaged)?;
    let mut values = [None, None, None, None, None];
    let mut start = header;
    for value in &mut values {
        if at >= header {
            return Err(SchemaProblem::Damaged);
        }
        let kind = varint(record, &mut at)?;
        let length = match kind {
            0 | 8 | 9 => 0,
            1..=4 => kind,
            5 => 6,
            6 | 7 => 8,
            10 | 11 => return Err(SchemaProblem::Damaged),
            _ => (kind - 12) / 2,
        };
        let length = usize::try_from(length).map_err(|_| SchemaProblem::Damaged)?;
        let bytes = slice(record, start, length)?;
        start += length;
        if kind >= 13 && kind % 2 == 1 {
            let text = std::str::from_utf8(bytes).map_err(|_| SchemaProblem::Damaged)?;
            *value = Some(text.to_string());
        } else if kind >= 12 {
            return Err(SchemaProblem::Damaged);
        }
    }
    let [kind, name, table, _root, sql] = values;
    Ok(SchemaRow {
        kind: kind.ok_or(SchemaProblem::Damaged)?,
        name: name.ok_or(SchemaProblem::Damaged)?,
        table: table.ok_or(SchemaProblem::Damaged)?,
        sql,
    })
}

fn slice(bytes: &[u8], at: usize, length: usize) -> Parsed<&[u8]> {
    at.checked_add(length)
        .and_then(|end| bytes.get(at..end))
        .ok_or(SchemaProblem::Damaged)
}

fn be16(bytes: &[u8], at: usize) -> Parsed<u16> {
    let bytes = slice(bytes, at, 2)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn be32(bytes: &[u8], at: usize) -> Parsed<u32> {
    let bytes = slice(bytes, at, 4)?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// 7 bits a byte, most significant first; a ninth byte gives all 8.
fn varint(bytes: &[u8], at: &mut usize) -> Parsed<u64> {
    let mut value = 0_u64;
    for position in 0..9 {
        let byte = *bytes.get(*at).ok_or(SchemaProblem::Damaged)?;
        *at += 1;
        if position == 8 {
            return Ok(value << 8 | u64::from(byte));
        }
        value = value << 7 | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            break;
        }
    }
    Ok(value)
}
