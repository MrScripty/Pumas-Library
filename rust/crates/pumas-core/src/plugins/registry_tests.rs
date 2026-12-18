use super::*;

fn manifest(id: &str, mode: &str, priority: i32) -> String {
    serde_json::json!({
        "manifestVersion": 1,
        "id": id,
        "displayName": id.to_uppercase(),
        "description": "test engine",
        "maintainer": "upstream",
        "license": {"spdx": "MIT", "source": "https://example.invalid"},
        "release": {"sources": [{"id": "gh", "kind": "github_release",
                                  "installer": "native_archive", "repo": "example/engine"}]},
        "storage": {"appIdAliases": [format!("{id}.alias")]},
        "variants": [{"id": "linux", "os": "linux", "qualification": "qualified",
                      "evidence": "e"}],
        "worker": {"program": "upstream", "unload": "stop_process",
                   "modes": [{"id": mode, "label": "Serve"}]},
        "adapter": {"tier": "custom", "custom": {"id": id}, "tasks": ["chat"],
                    "modelIdPolicy": "library_model_id"},
        "presentation": {"sidebarPriority": priority}
    })
    .to_string()
}

fn source<'a>(name: &'a str, json: &'a str) -> ManifestSource<'a> {
    ManifestSource { name, json }
}

#[test]
fn registry_keeps_embedding_order_and_breaks_priority_ties_by_it() {
    let alpha = manifest("alpha", "alpha_serve", 10);
    let bravo = manifest("bravo", "bravo_serve", 20);
    let charlie = manifest("charlie", "charlie_serve", 20);
    let registry = PluginRegistry::from_sources([
        source("bravo.json", &bravo),
        source("alpha.json", &alpha),
        source("charlie.json", &charlie),
    ]);
    let order: Vec<_> = registry.plugins().map(|p| p.id().to_string()).collect();
    assert_eq!(
        order,
        ["bravo", "alpha", "charlie"].map(String::from).to_vec()
    );
    // Priority 10 sorts first, then the two at 20 in registry order.
    let order = |r: &PluginRegistry| {
        r.enabled_plugin_configs()
            .into_iter()
            .map(|c| c.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&registry), ["alpha", "bravo", "charlie"]);
    let swapped = PluginRegistry::from_sources([
        source("charlie.json", &charlie),
        source("bravo.json", &bravo),
        source("alpha.json", &alpha),
    ]);
    assert_eq!(order(&swapped), ["alpha", "charlie", "bravo"]);
}

#[test]
fn an_invalid_manifest_disables_only_that_plugin_with_its_reason() {
    let good = manifest("alpha", "alpha_serve", 10);
    let registry = PluginRegistry::from_sources([
        source("broken.json", "{ not json"),
        source("alpha.json", &good),
    ]);
    assert_eq!(registry.plugins().count(), 1);
    assert!(registry.get("alpha").is_some());
    let unavailable = &registry.unavailable()[0];
    assert_eq!(unavailable.source, "broken.json");
    assert!(
        unavailable.reason.contains("not JSON"),
        "{}",
        unavailable.reason
    );
    assert!(registry
        .unavailable_reason("broken")
        .is_some_and(|reason| reason.contains("not JSON")));
    assert_eq!(registry.unavailable_reason("alpha"), None);

    let mut invalid: serde_json::Value = serde_json::from_str(&good).unwrap();
    invalid["id"] = serde_json::json!("bravo");
    invalid["description"] = serde_json::json!("");
    let invalid = invalid.to_string();
    let registry = PluginRegistry::from_sources([source("engine.json", &invalid)]);
    assert!(registry
        .unavailable_reason("bravo")
        .is_some_and(|reason| reason.contains("description must not be empty")));
}

#[test]
fn a_manifest_repeating_an_id_mode_or_alias_is_refused() {
    let first = manifest("alpha", "alpha_serve", 10);
    let same_mode = manifest("bravo", "alpha_serve", 10);
    let same_id = manifest("alpha", "other_serve", 10);
    let registry = PluginRegistry::from_sources([
        source("alpha.json", &first),
        source("bravo.json", &same_mode),
        source("alpha-again.json", &same_id),
    ]);
    assert_eq!(registry.plugins().count(), 1);
    let reasons: Vec<_> = registry
        .unavailable()
        .iter()
        .map(|u| u.reason.clone())
        .collect();
    assert!(
        reasons[0].contains("mode \"alpha_serve\" is already alpha's"),
        "{reasons:?}"
    );
    assert!(
        reasons[1].contains("\"alpha\" is already alpha's"),
        "{reasons:?}"
    );
}

#[test]
fn lookups_resolve_ids_aliases_and_provider_ids() {
    let json = manifest("alpha-engine", "alpha_engine_serve", 10);
    let registry = PluginRegistry::from_sources([source("alpha.json", &json)]);
    assert!(registry.resolve_app_id("alpha-engine.alias").is_some());
    let provider = PluginId::parse("alpha_engine").unwrap();
    assert_eq!(
        registry.by_provider(&provider).unwrap().id(),
        "alpha-engine"
    );
    assert!(registry.plugin_config("alpha-engine").is_some());
    assert!(registry.plugin_config("missing").is_none());
    assert!(PluginRegistry::empty().plugins().next().is_none());
}

#[test]
fn a_connector_is_registered_but_never_resolves_as_an_inference_backend() {
    let backend = manifest("alpha", "alpha_serve", 10);
    let mut connector: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../launcher-data/plugins/community-tokens.json"
    )))
    .unwrap();
    connector["storage"] = serde_json::json!({"appIdAliases": ["ct"]});
    let connector = connector.to_string();
    let registry = PluginRegistry::from_sources([
        source("alpha.json", &backend),
        source("community-tokens.json", &connector),
    ]);
    assert!(
        registry.unavailable().is_empty(),
        "{:?}",
        registry.unavailable()
    );
    assert_eq!(registry.plugins().count(), 2);
    let backends: Vec<_> = registry.inference_backends().map(|p| p.id()).collect();
    assert_eq!(backends, ["alpha"]);
    let connectors: Vec<_> = registry.connectors().map(|c| c.id.as_str()).collect();
    assert_eq!(connectors, ["community-tokens"]);
    assert!(registry.connector("community-tokens").is_some());
    assert!(registry.connector("alpha").is_none());

    // Every engine-facing lookup leaves the connector out.
    assert!(registry.get("community-tokens").is_none());
    assert!(registry.resolve_app_id("community-tokens").is_none());
    assert!(registry.resolve_app_id("ct").is_none());
    let provider = PluginId::parse("community_tokens").unwrap();
    assert!(registry.by_provider(&provider).is_none());
    assert!(registry.plugin_config("community-tokens").is_none());
    let enabled: Vec<_> = registry
        .enabled_plugin_configs()
        .into_iter()
        .map(|config| config.id)
        .collect();
    assert_eq!(enabled, ["alpha"]);
    let projection = crate::plugins::ProviderProjection::from_registry(&registry);
    // The test backend names no real adapter, so only it is reported; the
    // connector is never considered.
    let considered: Vec<_> = projection
        .unavailable
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(considered, ["alpha"]);

    // Its id and aliases stay reserved: a backend cannot take them.
    let clash = manifest("community-tokens", "ct_serve", 10);
    let registry = PluginRegistry::from_sources([
        source("community-tokens.json", &connector),
        source("clash.json", &clash),
    ]);
    assert!(registry
        .unavailable_reason("clash")
        .is_some_and(|reason| reason.contains("already community-tokens's")));
}
