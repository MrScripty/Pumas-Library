//! Endpoint keys: their records, their form and how one is checked.
//!
//! A key is `pumas_<key id>_<64 hex digits>`. The id in it finds the record,
//! so only that key's entry is read from the secret store, once; after that a
//! digest held in memory checks it. The key itself is in the secret store and
//! in the answer that makes or rotates it, and nowhere else.

use crate::secret_store::Secret;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const PREFIX: &str = "pumas_";
const KEY_ID_LEN: usize = 16;
const KEY_SECRET_LEN: usize = 64;

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn is_key_id(value: &str) -> bool {
    is_hex(value, KEY_ID_LEN)
}

pub(super) fn random_id() -> String {
    use rand::RngExt;
    hex::encode(rand::rng().random::<[u8; KEY_ID_LEN / 2]>())
}

/// A new key value for the key `id`.
pub(super) fn generate(id: &str) -> Secret {
    let secret = crate::secret_store::generate_ephemeral_key();
    Secret::new(format!("{PREFIX}{id}_{}", secret.expose()))
}

/// Whether the text is meant as a key, whole and valid or not: it starts
/// with a key id in a key's form, whatever the case.
pub(super) fn resembles_key(text: &str) -> bool {
    has_prefix(text)
        && text[PREFIX.len()..]
            .get(..KEY_ID_LEN)
            .is_some_and(|id| id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether the text starts as a key does, whatever the case.
pub(super) fn has_prefix(text: &str) -> bool {
    text.get(..PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
}

/// Whether a word in the text starts as a key does, whatever stands around
/// it, or a key id in a key's form stands anywhere in it.
pub(super) fn holds_key_start(text: &str) -> bool {
    let in_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    text.char_indices().any(|(at, _)| {
        let rest = &text[at..];
        resembles_key(rest) || (has_prefix(rest) && !text[..at].ends_with(in_word))
    })
}

/// The key id a presented key names, when it has the form of one.
pub(super) fn id_of(presented: &str) -> Option<&str> {
    let (id, secret) = presented.strip_prefix(PREFIX)?.split_once('_')?;
    (is_key_id(id) && is_hex(secret, KEY_SECRET_LEN)).then_some(id)
}

pub(super) type KeyDigest = [u8; 32];

pub(super) fn digest(key: &str) -> KeyDigest {
    Sha256::digest(key.as_bytes()).into()
}

/// Compares in constant time.
pub(super) fn matches(left: &KeyDigest, right: &KeyDigest) -> bool {
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

/// An endpoint key without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EndpointKeyRecord {
    /// Names the key in grants, reports and `endpoint_key:<id>`.
    pub id: String,
    /// The owner's name for the key.
    pub label: String,
    /// Whoever holds the key, as the owner calls them. Keys with the same
    /// user are grouped in reports; it is not an account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated_at: Option<String>,
    /// Set once the key is revoked. The record stays, so reports can still
    /// name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
}

/// A key just made or rotated, with its value. This is the only time the
/// value is given out.
#[derive(Debug, Clone)]
pub struct IssuedEndpointKey {
    pub record: EndpointKeyRecord,
    pub key: Secret,
}

/// A revoked key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedEndpointKey {
    pub record: EndpointKeyRecord,
    /// Why the revoked key's value could not be removed from the secret
    /// store, if it could not. The key is refused either way; revoking it
    /// again tries the removal again.
    pub not_removed: Option<String>,
}

/// Why a presented key, or a request without one, was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRefusal {
    pub code: KeyRefusalCode,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyRefusalCode {
    /// No key was presented and this Pumas requires one.
    Missing,
    /// Not a key this Pumas made, or not its current value.
    Unknown,
    /// The owner revoked it.
    Revoked,
    /// It could not be checked now (the policy or the secret store could not
    /// be read). It is not known to be wrong.
    Unverifiable,
}
