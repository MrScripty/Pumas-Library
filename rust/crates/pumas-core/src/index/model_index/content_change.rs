//! One answer to "did anything meaningful change?".
//!
//! Scans derive the same rows over and over. A change is recorded in a history
//! and announced to consumers only when the content differs. A time is not
//! content: at most it is updated in the row that is already there.
use super::*;
use serde_json::Value;

/// The metadata field that says when `metadata.json` was last written.
pub(super) const METADATA_TIME: &str = "updated_date";

pub(crate) fn same_model(stored: &ModelRecord, new: &ModelRecord) -> bool {
    // `updated_at` is a time.
    stored.id == new.id
        && stored.path == new.path
        && stored.cleaned_name == new.cleaned_name
        && stored.official_name == new.official_name
        && stored.model_type == new.model_type
        && stored.tags == new.tags
        && stored.hashes == new.hashes
        && same_metadata(&stored.metadata, &new.metadata)
}

fn same_metadata(stored: &Value, new: &Value) -> bool {
    match (stored.as_object(), new.as_object()) {
        (Some(stored), Some(new)) => {
            let content = |entry: &(&String, &Value)| entry.0 != METADATA_TIME;
            stored.iter().filter(content).eq(new.iter().filter(content))
        }
        _ => stored == new,
    }
}

pub(super) fn same_binding(
    stored: &ModelDependencyBindingRecord,
    new: &ModelDependencyBindingRecord,
) -> bool {
    // `attached_at` is a time. The profile fields belong to another table.
    stored.binding_id == new.binding_id
        && stored.model_id == new.model_id
        && stored.profile_id == new.profile_id
        && stored.profile_version == new.profile_version
        && stored.binding_kind == new.binding_kind
        && stored.backend_key == new.backend_key
        && stored.platform_selector == new.platform_selector
        && stored.status == new.status
        && stored.priority == new.priority
        && stored.attached_by == new.attached_by
}

pub(super) fn same_facts(
    stored: &ModelPackageFactsCacheRecord,
    new: &ModelPackageFactsCacheRecord,
) -> bool {
    // `producer_revision` is the metadata's `updated_date`, a time.
    stored.package_facts_contract_version == new.package_facts_contract_version
        && stored.source_fingerprint == new.source_fingerprint
        && same_json(&stored.facts_json, &new.facts_json)
}

/// The order of keys is not content either.
fn same_json(stored: &str, new: &str) -> bool {
    stored == new
        || matches!(
            (
                serde_json::from_str::<Value>(stored),
                serde_json::from_str::<Value>(new),
            ),
            (Ok(stored), Ok(new)) if stored == new
        )
}
