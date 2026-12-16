//! SHA-256 values and the one streaming helper that produces them.
//!
//! A [`Sha256Digest`] holds the 32 digest bytes. Equality and hashing work on
//! those bytes, so two digests compare equal regardless of how their hex text
//! was cased. Hex text exists only at the edges: [`Sha256Digest::parse_hex`]
//! (also `FromStr`) accepts exactly 64 hex digits of either case and refuses
//! anything else with a reason, and `Display` writes the 64-digit lowercase hex
//! that Pumas stores and sends. That lowercase form is byte-for-byte the text
//! `format!("{:x}", sha2_0_10_output)` and `hex::encode(output)` produced, so
//! persisted records, cache paths and API fields keep their exact form.

use crate::error::{PumasError, Result};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::str::FromStr;

/// Bytes read per call while streaming a source into the hasher.
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Number of hex digits in a SHA-256 value's text form.
const HEX_DIGITS: usize = 64;

/// A SHA-256 digest: its 32 bytes, displayed as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    /// The digest whose bytes are `bytes`.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The SHA-256 of `data`.
    pub fn of(data: impl AsRef<[u8]>) -> Self {
        Self(Sha256::digest(data).into())
    }

    /// The digest's 32 bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Parse 64 hex digits of either case. Anything else is refused with the
    /// reason, never truncated, padded or guessed.
    pub fn parse_hex(text: &str) -> std::result::Result<Self, Sha256HexError> {
        if text.len() != HEX_DIGITS {
            return Err(Sha256HexError::Length { actual: text.len() });
        }
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(text, &mut bytes).map_err(|error| match error {
            hex::FromHexError::InvalidHexCharacter { index, .. } => {
                Sha256HexError::NotHex { index }
            }
            // The length was checked above, so only a bad digit remains.
            hex::FromHexError::OddLength | hex::FromHexError::InvalidStringLength => {
                Sha256HexError::Length { actual: text.len() }
            }
        })?;
        Ok(Self(bytes))
    }
}

impl From<[u8; 32]> for Sha256Digest {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl AsRef<[u8]> for Sha256Digest {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl FromStr for Sha256Digest {
    type Err = Sha256HexError;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        Self::parse_hex(text)
    }
}

/// The 64-digit lowercase hex form Pumas stores and sends.
impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Sha256Digest({self})")
    }
}

/// Why text is not a SHA-256 value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Sha256HexError {
    /// The text is not exactly 64 bytes long.
    #[error("a SHA-256 value is 64 hex digits, not {actual} bytes of text")]
    Length { actual: usize },
    /// The text has a byte that is not a hex digit.
    #[error("a SHA-256 value is hex digits only; byte {index} is not one")]
    NotHex { index: usize },
}

/// Hash every byte `reader` yields until end of input, reading in bounded
/// chunks, and return how many bytes that was with their digest.
///
/// An interrupted read transfers nothing and is retried, as `std::io::copy`
/// does; every other read error is returned unchanged.
pub fn digest_reader(reader: &mut (impl Read + ?Sized)) -> std::io::Result<(u64, Sha256Digest)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; READ_CHUNK_BYTES];
    let mut total = 0_u64;
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..count]);
        total += count as u64;
    }
    Ok((total, Sha256Digest(hasher.finalize().into())))
}

/// The SHA-256 of the whole file at `path`. Failures name the path.
pub fn digest_file(path: &Path) -> Result<Sha256Digest> {
    let mut file =
        std::fs::File::open(path).map_err(|error| PumasError::io_with_path(error, path))?;
    digest_reader(&mut file)
        .map(|(_, digest)| digest)
        .map_err(|error| PumasError::io_with_path(error, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    // FIPS 180-2 / NIST CAVS examples, written out so a formatting change
    // cannot pass by agreeing with itself.
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn displays_the_exact_lowercase_hex_pumas_persists() {
        assert_eq!(Sha256Digest::of(b"").to_string(), EMPTY);
        assert_eq!(Sha256Digest::of(b"abc").to_string(), ABC);
        let digest = Sha256Digest::of(b"abc");
        assert_eq!(digest.to_string(), hex::encode(digest.as_bytes()));
        assert_eq!(format!("verified-{digest}"), format!("verified-{ABC}"));
    }

    #[test]
    fn parses_either_case_and_compares_on_bytes() {
        let lower = Sha256Digest::parse_hex(ABC).unwrap();
        let upper: Sha256Digest = ABC.to_ascii_uppercase().parse().unwrap();
        assert_eq!(lower, upper);
        assert_eq!(lower, Sha256Digest::of(b"abc"));
        assert_eq!(upper.to_string(), ABC);
        assert_eq!(format!("{upper:?}"), format!("Sha256Digest({ABC})"));
    }

    #[test]
    fn refuses_text_that_is_not_64_hex_digits_with_the_reason() {
        assert_eq!(
            Sha256Digest::parse_hex(""),
            Err(Sha256HexError::Length { actual: 0 })
        );
        assert_eq!(
            Sha256Digest::parse_hex(&ABC[..63]),
            Err(Sha256HexError::Length { actual: 63 })
        );
        assert_eq!(
            Sha256Digest::parse_hex(&format!("{ABC}0")),
            Err(Sha256HexError::Length { actual: 65 })
        );
        let mut bad = ABC.to_owned();
        bad.replace_range(10..11, "g");
        assert_eq!(
            Sha256Digest::parse_hex(&bad),
            Err(Sha256HexError::NotHex { index: 10 })
        );
        // 64 bytes of text that is not 64 ASCII digits.
        let wide = format!("{}é", &ABC[..62]);
        assert_eq!(wide.len(), 64);
        assert!(matches!(
            Sha256Digest::parse_hex(&wide),
            Err(Sha256HexError::NotHex { index: 62 })
        ));
        assert!(Sha256HexError::Length { actual: 3 }
            .to_string()
            .contains("64 hex digits"));
    }

    struct Interrupting {
        input: std::io::Cursor<Vec<u8>>,
        interrupt_next: bool,
    }

    impl Read for Interrupting {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.interrupt_next = !self.interrupt_next;
            if self.interrupt_next {
                return Err(ErrorKind::Interrupted.into());
            }
            let limit = buffer.len().min(5);
            self.input.read(&mut buffer[..limit])
        }
    }

    #[test]
    fn reader_digest_counts_every_byte_across_chunks_and_interruptions() {
        let bytes: Vec<u8> = (0..(READ_CHUNK_BYTES * 2 + 7))
            .map(|index| (index % 251) as u8)
            .collect();
        let (count, digest) = digest_reader(&mut bytes.as_slice()).unwrap();
        assert_eq!(count, bytes.len() as u64);
        assert_eq!(digest, Sha256Digest::of(&bytes));

        let mut interrupting = Interrupting {
            input: std::io::Cursor::new(b"abc".to_vec()),
            interrupt_next: false,
        };
        let (count, digest) = digest_reader(&mut interrupting).unwrap();
        assert_eq!((count, digest.to_string().as_str()), (3, ABC));
    }

    #[test]
    fn reader_digest_returns_other_read_errors_unchanged() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(ErrorKind::InvalidData.into())
            }
        }
        let error = digest_reader(&mut Failing).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn file_digest_names_the_path_it_could_not_read() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("model.bin");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(digest_file(&file).unwrap().to_string(), ABC);

        let missing = directory.path().join("missing.bin");
        let error = digest_file(&missing).unwrap_err();
        assert!(matches!(error, PumasError::Io { path: Some(path), .. } if path == missing));
    }
}
