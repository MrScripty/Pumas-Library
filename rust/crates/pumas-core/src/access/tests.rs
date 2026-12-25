use super::*;
use crate::secret_store::{MemoryOperation, MemorySecrets, SecretKind, SecretStore};
use std::path::Path;
use std::sync::Arc;

fn local(id: &str) -> ModelRef {
    ModelRef::local(id).unwrap()
}

fn remote(id: &str) -> ModelRef {
    let model: ModelRef = id.parse().unwrap();
    assert_eq!(model.location(), ExecutionLocation::Remote);
    model
}

fn operation(name: &str) -> OperationName {
    OperationName::parse(name).unwrap()
}

fn one(model: ModelRef) -> ModelSelector {
    ModelSelector::Model { model }
}

fn open(dir: &Path) -> (AccessPolicy, Arc<MemorySecrets>) {
    let (secrets, memory) = SecretStore::in_memory();
    (AccessPolicy::open(dir, secrets), memory)
}

fn decide(
    policy: &AccessPolicy,
    principal: &Principal,
    model: &ModelRef,
    names: &[&str],
) -> Decision {
    let operation: Vec<_> = names.iter().map(|name| operation(name)).collect();
    policy.decide(&AccessQuery {
        principal,
        model,
        model_exists: true,
        operation: &operation,
    })
}

fn denial(decision: Decision) -> DenialCode {
    let denial = decision.denied().expect("denied");
    assert!(!denial.reason.is_empty());
    denial.code
}

fn community_tokens(policy: &AccessPolicy) -> Principal {
    policy.set_plugin("community-tokens", None).unwrap();
    Principal::plugin("community-tokens").unwrap()
}

#[test]
fn ids_split_at_the_first_colon_and_round_trip() {
    for (id, provider, model) in [
        ("openrouter:anthropic/x", "openrouter", "anthropic/x"),
        ("ollama-cloud:gemma4:31b", "ollama-cloud", "gemma4:31b"),
    ] {
        let parsed = remote(id);
        assert_eq!(parsed, ModelRef::remote(provider, model).unwrap());
        assert_eq!(parsed.provider(), Some(provider));
        assert_eq!(parsed.to_string(), id);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), id);
    }
    assert_eq!(
        "llm/qwen/qwen3-8b".parse::<ModelRef>().unwrap(),
        local("llm/qwen/qwen3-8b")
    );
    for bad in ["", " x", "openrouter:", ":x", "Open Router:x", "a\nb"] {
        assert!(bad.parse::<ModelRef>().is_err(), "{bad:?}");
    }
    assert!(ModelRef::local("a:b").is_err());
}

#[test]
fn principals_have_one_written_form() {
    for text in [
        "owner",
        "plugin:community-tokens",
        "endpoint_key:0123456789abcdef",
    ] {
        assert_eq!(text.parse::<Principal>().unwrap().to_string(), text);
    }
    for bad in [
        "",
        "Owner",
        "owner:x",
        "plugin:",
        "plugin:A",
        "endpoint_key:x",
        "user:x",
    ] {
        assert!(bad.parse::<Principal>().is_err(), "{bad:?}");
    }
}

#[test]
fn by_default_the_owner_has_every_local_model_and_no_one_has_anything_else() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let plugin = community_tokens(&policy);
    assert_eq!(
        decide(&policy, &Principal::Owner, &local("llm/a/b"), &["chat"]),
        Decision::Allow {
            grant: OWNER_LOCAL_GRANT.into()
        }
    );
    assert_eq!(
        denial(decide(
            &policy,
            &Principal::Owner,
            &remote("openai:gpt"),
            &[]
        )),
        DenialCode::ModelNotGranted
    );
    assert_eq!(
        denial(decide(&policy, &plugin, &local("llm/a/b"), &["chat"])),
        DenialCode::ModelNotGranted
    );
    assert_eq!(
        denial(decide(
            &policy,
            &Principal::plugin("unheard-of").unwrap(),
            &local("llm/a/b"),
            &[]
        )),
        DenialCode::UnknownPrincipal
    );
    // Reading the defaults writes nothing.
    assert!(!dir.path().join(POLICY_FILE).exists());
}

#[test]
fn a_selector_covers_one_model_a_provider_or_every_model_of_a_kind() {
    let router_a = remote("openrouter:a");
    let router_b = remote("openrouter:b:free");
    let other = remote("openai:a");
    let library = local("llm/a/b");
    let covers = |selector: &ModelSelector| {
        [&router_a, &router_b, &other, &library].map(|model| selector.covers(model))
    };
    assert_eq!(covers(&one(router_a.clone())), [true, false, false, false]);
    assert_eq!(covers(&one(library.clone())), [false, false, false, true]);
    assert_eq!(
        covers(&ModelSelector::Provider {
            provider: "openrouter".into()
        }),
        [true, true, false, false]
    );
    assert_eq!(
        covers(&ModelSelector::AllRemote {}),
        [true, true, true, false]
    );
    assert_eq!(
        covers(&ModelSelector::AllLocal {}),
        [false, false, false, true]
    );
    for (selector, json) in [
        (
            one(router_b),
            serde_json::json!({"kind": "model", "model": "openrouter:b:free"}),
        ),
        (
            ModelSelector::Provider {
                provider: "openrouter".into(),
            },
            serde_json::json!({"kind": "provider", "provider": "openrouter"}),
        ),
        (
            ModelSelector::AllRemote {},
            serde_json::json!({"kind": "all_remote"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&selector).unwrap(), json);
        assert_eq!(
            serde_json::from_value::<ModelSelector>(json).unwrap(),
            selector
        );
    }
}

#[test]
fn an_operation_is_granted_by_either_of_its_names() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let plugin = community_tokens(&policy);
    let model = local("diffusion/a/b");
    policy
        .set_grant(
            GrantRequest::new(plugin.clone(), one(model.clone()))
                .with_operations([operation("images")]),
        )
        .unwrap();
    assert!(decide(&policy, &plugin, &model, &["images", "image_generation"]).is_allowed());
    assert!(decide(&policy, &plugin, &model, &[]).is_allowed());
    assert_eq!(
        denial(decide(
            &policy,
            &plugin,
            &model,
            &["chat", "chat_generation"]
        )),
        DenialCode::OperationNotGranted
    );
    // An empty list keeps the choice of model and grants nothing.
    policy
        .set_grant(GrantRequest::new(plugin.clone(), one(model.clone())).with_operations([]))
        .unwrap();
    assert_eq!(
        denial(decide(&policy, &plugin, &model, &[])),
        DenialCode::OperationNotGranted
    );
}

#[test]
fn the_first_failing_step_gives_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let model = local("llm/a/b");
    let ask = |principal: &Principal, model_exists| {
        denial(policy.decide(&AccessQuery {
            principal,
            model: &model,
            model_exists,
            operation: &[],
        }))
    };
    let plugin = Principal::plugin("community-tokens").unwrap();
    assert_eq!(ask(&plugin, false), DenialCode::UnknownPrincipal);
    policy
        .set_plugin("community-tokens", Some("not enrolled".into()))
        .unwrap();
    assert_eq!(ask(&plugin, false), DenialCode::PrincipalNotCurrent);
    policy.set_plugin("community-tokens", None).unwrap();
    assert_eq!(ask(&plugin, false), DenialCode::UnknownModel);
    assert_eq!(ask(&plugin, true), DenialCode::ModelNotGranted);
}

#[test]
fn grants_are_kept_across_a_restart_and_the_later_one_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let plugin = community_tokens(&policy);
    let mut changes = policy.subscribe();
    let first = policy
        .set_grant(GrantRequest::new(plugin.clone(), one(local("llm/a/b"))).with_alias("my-model"))
        .unwrap();
    assert!(changes.has_changed().unwrap());
    changes.mark_unchanged();
    let again = policy
        .set_grant(
            GrantRequest::new(plugin.clone(), one(local("llm/a/b")))
                .with_operations([operation("chat")]),
        )
        .unwrap();
    assert_eq!(again.id, first.id);
    policy
        .set_grant(GrantRequest::new(
            Principal::Owner,
            ModelSelector::Provider {
                provider: "openrouter".into(),
            },
        ))
        .unwrap();
    policy.set_require_endpoint_key(true).unwrap();
    let (reopened, _) = open(dir.path());
    assert_eq!(reopened.snapshot(), policy.snapshot());
    assert_eq!(reopened.snapshot().grants.len(), 3);
    assert!(reopened.requires_endpoint_key());
    assert!(decide(&reopened, &Principal::Owner, &remote("openrouter:x"), &[]).is_allowed());

    // A change takes effect at the next decision, and one that changes
    // nothing is not a change.
    assert_eq!(policy.remove_grant(&first.id).unwrap().id, first.id);
    assert_eq!(
        denial(decide(&policy, &plugin, &local("llm/a/b"), &[])),
        DenialCode::ModelNotGranted
    );
    changes.mark_unchanged();
    policy.set_require_endpoint_key(true).unwrap();
    assert!(!changes.has_changed().unwrap());
}

#[test]
fn refused_changes_say_why_and_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let kind = |result: Result<Grant, AccessError>| {
        let error = result.unwrap_err();
        assert!(!error.reason().is_empty());
        error.kind()
    };
    assert_eq!(
        kind(policy.remove_grant(OWNER_LOCAL_GRANT)),
        AccessErrorKind::Invalid
    );
    assert_eq!(
        kind(policy.remove_grant("grant-x")),
        AccessErrorKind::NotFound
    );
    assert_eq!(
        kind(policy.set_grant(GrantRequest::new(Principal::Owner, one(local("llm/a/b"))))),
        AccessErrorKind::Invalid
    );
    for unknown in ["plugin:unheard-of", "endpoint_key:0123456789abcdef"] {
        assert_eq!(
            kind(policy.set_grant(GrantRequest::new(
                unknown.parse().unwrap(),
                ModelSelector::AllLocal {}
            ))),
            AccessErrorKind::NotFound
        );
    }
    // A connector's models can be chosen before it is enrolled.
    policy
        .set_plugin("community-tokens", Some("not enrolled".into()))
        .unwrap();
    policy
        .set_grant(GrantRequest::new(
            Principal::plugin("community-tokens").unwrap(),
            one(local("llm/a/b")),
        ))
        .unwrap();
    assert_eq!(policy.snapshot().grants.len(), 2);
}

#[test]
fn a_plugins_models_are_replaced_together_and_keep_their_order_and_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let plugin = community_tokens(&policy);
    let request = |id: &str| GrantRequest::new(plugin.clone(), one(local(id))).with_alias(id);
    let everything = policy
        .set_grant(GrantRequest::new(
            plugin.clone(),
            ModelSelector::AllRemote {},
        ))
        .unwrap();
    let first = policy
        .replace_model_grants(&plugin, vec![request("llm/a"), request("llm/b")])
        .unwrap();
    let second = policy
        .replace_model_grants(&plugin, vec![request("llm/c"), request("llm/b")])
        .unwrap();
    assert_eq!(second[1].id, first[1].id);
    let ids: Vec<_> = policy
        .grants_of(&plugin)
        .into_iter()
        .map(|grant| grant.id)
        .collect();
    assert_eq!(
        ids,
        [everything.id, second[0].id.clone(), second[1].id.clone()]
    );
    assert!(policy
        .replace_model_grants(&plugin, vec![request("llm/a"), request("llm/a")])
        .is_err());
    // A name can move to another model, but cannot name two.
    let named = |id: &str, name: &str| request(id).with_alias(name);
    let swapped = policy
        .replace_model_grants(
            &plugin,
            vec![named("llm/b", "llm/c"), named("llm/c", "llm/b")],
        )
        .unwrap();
    assert_eq!(swapped[0].id, second[1].id);
    let before = policy.snapshot();
    assert!(policy
        .replace_model_grants(&plugin, vec![named("llm/b", "x"), named("llm/c", "x")])
        .is_err());
    assert!(policy.set_grant(named("llm/d", "llm/b")).is_err());
    assert_eq!(policy.snapshot(), before);
}

#[test]
fn a_grant_follows_a_library_model_that_moves() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, _) = open(dir.path());
    let plugin = community_tokens(&policy);
    let grant = policy
        .set_grant(GrantRequest::new(plugin.clone(), one(local("llm/a/b"))).with_alias("my-model"))
        .unwrap();
    policy.relocate_model("llm/a/b", "diffusion/a/b").unwrap();
    let moved = policy.grants_of(&plugin);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].id, grant.id);
    assert_eq!(moved[0].alias.as_deref(), Some("my-model"));
    assert_eq!(moved[0].selector, one(local("diffusion/a/b")));
    // A model that no grant names changes nothing.
    policy.relocate_model("llm/x", "llm/y").unwrap();
    assert_eq!(policy.grants_of(&plugin), moved);
}

#[tokio::test]
async fn a_policy_that_cannot_be_read_is_kept_and_allows_only_what_is_built_in() {
    for content in [
        "{",
        r#"{"version": 2}"#,
        r#"{"version": 1, "from_a_newer_pumas": true}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(POLICY_FILE);
        std::fs::write(&file, content).unwrap();
        let (policy, _) = open(dir.path());
        assert!(policy.snapshot().unavailable.is_some());
        assert!(decide(&policy, &Principal::Owner, &local("llm/a"), &[]).is_allowed());
        assert_eq!(
            denial(decide(&policy, &Principal::Owner, &remote("openai:x"), &[])),
            DenialCode::PolicyUnavailable
        );
        let plugin = community_tokens(&policy);
        assert_eq!(
            denial(decide(&policy, &plugin, &local("llm/a"), &[])),
            DenialCode::PolicyUnavailable
        );
        assert_eq!(
            policy
                .set_grant(GrantRequest::new(plugin, ModelSelector::AllLocal {}))
                .unwrap_err()
                .kind(),
            AccessErrorKind::Unavailable
        );
        assert_eq!(
            policy
                .create_endpoint_key("laptop", None)
                .await
                .unwrap_err()
                .kind(),
            AccessErrorKind::Unavailable
        );
        let key = format!("pumas_0123456789abcdef_{}", "0".repeat(64));
        assert_eq!(
            policy.authenticate(&key).await.unwrap_err().code,
            KeyRefusalCode::Unverifiable
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
    }
}

#[tokio::test]
async fn an_endpoint_key_is_only_in_the_secret_store_and_its_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, memory) = open(dir.path());
    let issued = policy
        .create_endpoint_key(" Laptop ", Some("Sam"))
        .await
        .unwrap();
    assert_eq!(issued.record.label, "Laptop");
    assert_eq!(issued.record.user.as_deref(), Some("Sam"));
    let key = issued.key.expose().to_owned();
    assert_eq!(
        memory.get(SecretKind::EndpointKey, &issued.record.id),
        Some(key.clone())
    );
    assert_eq!(
        SecretKind::EndpointKey.service(),
        "pumas-library.endpoint-key"
    );
    let saved = std::fs::read_to_string(dir.path().join(POLICY_FILE)).unwrap();
    let secret_part = key.rsplit('_').next().unwrap();
    for text in [
        saved,
        format!("{issued:?}"),
        format!("{policy:?}"),
        format!("{:?}", policy.snapshot()),
    ] {
        assert!(!text.contains(secret_part), "{text}");
        assert!(
            !text.contains(&hex::encode(keys::digest(&key))),
            "not a digest either"
        );
    }

    let principal = Principal::EndpointKey(issued.record.id.clone());
    assert_eq!(policy.authenticate(&key).await.unwrap(), principal);
    // A new key may use nothing.
    assert_eq!(
        denial(decide(&policy, &principal, &local("llm/a"), &[])),
        DenialCode::ModelNotGranted
    );
    // After a restart the value is checked against the secret store.
    let (secrets, reopened_memory) = SecretStore::in_memory();
    reopened_memory.put(SecretKind::EndpointKey, &issued.record.id, &key);
    let reopened = AccessPolicy::open(dir.path(), secrets);
    assert_eq!(reopened.authenticate(&key).await.unwrap(), principal);
}

#[tokio::test]
async fn a_wrong_rotated_or_revoked_key_is_refused_and_never_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, memory) = open(dir.path());
    let refused = |key: String| {
        let policy = policy.clone();
        async move {
            let refusal = policy.authenticate(&key).await.unwrap_err();
            assert!(!refusal.reason.contains(&key) || key.is_empty());
            refusal.code
        }
    };
    let first = policy.create_endpoint_key("a", None).await.unwrap();
    let id = first.record.id.clone();
    let old = first.key.expose().to_owned();
    let mut wrong = old.clone();
    wrong.replace_range(
        wrong.len() - 1..,
        if old.ends_with('0') { "1" } else { "0" },
    );
    for bad in [
        String::new(),
        "x".into(),
        wrong,
        old.to_uppercase(),
        format!("pumas_0123456789abcdef_{}", "0".repeat(64)),
    ] {
        assert_eq!(refused(bad).await, KeyRefusalCode::Unknown);
    }

    let rotated = policy.rotate_endpoint_key(&id).await.unwrap();
    assert!(rotated.record.rotated_at.is_some());
    assert_eq!(refused(old).await, KeyRefusalCode::Unknown);
    let current = rotated.key.expose().to_owned();
    let principal = policy.authenticate(&current).await.unwrap();
    policy
        .set_grant(GrantRequest::new(
            principal.clone(),
            ModelSelector::AllLocal {},
        ))
        .unwrap();

    // A keychain that cannot delete does not keep the key working, and
    // revoking again finishes the removal.
    memory.fail_next(MemoryOperation::Delete);
    let revoked = policy.revoke_endpoint_key(&id).await.unwrap();
    assert!(revoked.not_removed.is_some());
    assert_eq!(refused(current.clone()).await, KeyRefusalCode::Revoked);
    assert!(memory.get(SecretKind::EndpointKey, &id).is_some());
    let again = policy.revoke_endpoint_key(&id).await.unwrap();
    assert_eq!(again.not_removed, None);
    assert_eq!(again.record.revoked_at, revoked.record.revoked_at);
    assert!(memory.get(SecretKind::EndpointKey, &id).is_none());
    assert!(policy.grants_of(&principal).is_empty());
    assert_eq!(
        denial(decide(&policy, &principal, &local("llm/a"), &[])),
        DenialCode::PrincipalNotCurrent
    );
    assert_eq!(
        policy.rotate_endpoint_key(&id).await.unwrap_err().kind(),
        AccessErrorKind::Invalid
    );
    assert_eq!(
        policy
            .revoke_endpoint_key("0123456789abcdef")
            .await
            .unwrap_err()
            .kind(),
        AccessErrorKind::NotFound
    );
}

#[tokio::test]
async fn without_a_keychain_keys_are_refused_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, memory) = open(dir.path());
    let issued = policy.create_endpoint_key("a", None).await.unwrap();
    let key = issued.key.expose().to_owned();
    let before = std::fs::read(dir.path().join(POLICY_FILE)).unwrap();

    memory.fail_next(MemoryOperation::Store);
    assert_eq!(
        policy
            .create_endpoint_key("b", None)
            .await
            .unwrap_err()
            .kind(),
        AccessErrorKind::Unavailable
    );
    memory.fail_next(MemoryOperation::Store);
    assert!(policy.rotate_endpoint_key(&issued.record.id).await.is_err());
    assert_eq!(std::fs::read(dir.path().join(POLICY_FILE)).unwrap(), before);
    assert!(
        policy.authenticate(&key).await.is_ok(),
        "the old value stays"
    );

    // A key not read yet cannot be checked: it is refused, not let through.
    let (secrets, memory) = SecretStore::in_memory();
    memory.set_available(false);
    let reopened = AccessPolicy::open(dir.path(), secrets);
    let refusal = reopened.authenticate(&key).await.unwrap_err();
    assert_eq!(refusal.code, KeyRefusalCode::Unverifiable);
    assert!(refusal.reason.contains("keychain"));
    memory.set_available(true);
    let refusal = reopened.authenticate(&key).await.unwrap_err();
    assert_eq!(refusal.code, KeyRefusalCode::Unknown);
    assert!(refusal.reason.contains("rotate"));
}

#[tokio::test]
async fn a_key_whose_record_cannot_be_saved_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, memory) = SecretStore::in_memory();
    let policy = AccessPolicy::open(dir.path(), secrets);
    let issued = policy.create_endpoint_key("a", None).await.unwrap();
    let key = issued.key.expose().to_owned();
    // The policy file becomes a directory, so it can no longer be replaced.
    let file = dir.path().join(POLICY_FILE);
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    std::fs::write(file.join("x"), "x").unwrap();
    assert!(policy.create_endpoint_key("b", None).await.is_err());
    assert_eq!(memory.services().len(), 1);
    assert!(policy.rotate_endpoint_key(&issued.record.id).await.is_err());
    assert!(policy.authenticate(&key).await.is_ok());
    assert_eq!(
        memory.get(SecretKind::EndpointKey, &issued.record.id),
        Some(key)
    );
}
