//! Test support: give a model a person's records and read back every row that
//! belongs to it, straight from SQLite.
use super::*;

/// The tables that hold a model's records, with the columns that say what
/// each row is.
const RECORD_TABLES: [(&str, &str); 6] = [
    ("model_metadata_baselines", "baseline_json"),
    ("model_metadata_overlays", "overlay_json || status"),
    (
        "model_metadata_history",
        "action || actor || COALESCE(new_value_json, '')",
    ),
    (
        "model_dependency_bindings",
        "binding_id || COALESCE(attached_by, '')",
    ),
    ("dependency_binding_history", "action || actor"),
    ("model_link_exclusions", "app_id"),
];

impl ModelIndex {
    /// A review edit, a binding a person attached, and a link exclusion.
    pub(crate) fn give_person_records(&self, model_id: &str) {
        self.apply_metadata_overlay(
            model_id,
            &format!("overlay-{model_id}"),
            &serde_json::json!({"notes": "a person wrote this"}),
            "person",
            Some("test"),
        )
        .unwrap();
        self.upsert_dependency_profile(&DependencyProfileRecord {
            profile_id: "person-profile".into(),
            profile_version: 1,
            profile_hash: None,
            environment_kind: "python-venv".into(),
            spec_json: r#"{"python_packages":[{"name":"torch","version":"==2.13.0"}]}"#.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        })
        .unwrap();
        self.upsert_model_dependency_binding(&ModelDependencyBindingRecord {
            binding_id: format!("binding-{model_id}"),
            model_id: model_id.into(),
            profile_id: "person-profile".into(),
            profile_version: 1,
            binding_kind: "required_core".into(),
            backend_key: Some("transformers".into()),
            platform_selector: None,
            status: "active".into(),
            priority: 100,
            attached_by: Some("person".into()),
            attached_at: "2026-01-01T00:00:00Z".into(),
            profile_hash: None,
            environment_kind: None,
            spec_json: None,
        })
        .unwrap();
        self.set_link_exclusion(model_id, "comfyui", true).unwrap();
    }

    pub(crate) fn execute_for_test(&self, sql: &str) -> rusqlite::Result<usize> {
        self.conn.lock().unwrap().execute(sql, [])
    }

    /// Every record row of `model_id`, as `table: content`.
    pub(crate) fn record_rows(&self, model_id: &str) -> Vec<String> {
        let conn = self.conn.lock().unwrap();
        let mut rows = Vec::new();
        for (table, content) in RECORD_TABLES {
            let mut statement = conn
                .prepare(&format!(
                    "SELECT {content} FROM {table} WHERE model_id = ?1 ORDER BY 1"
                ))
                .unwrap();
            let found = statement
                .query_map(params![model_id], |row| row.get::<_, String>(0))
                .unwrap();
            for content in found {
                rows.push(format!("{table}: {}", content.unwrap()));
            }
        }
        rows
    }
}
