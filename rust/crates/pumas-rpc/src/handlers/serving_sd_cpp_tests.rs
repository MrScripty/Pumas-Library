use super::*;
use axum::{
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use pumas_library::model_library::components::ModelComponents;

const KEY: &str = "fixture-key";

/// A loopback `sd-server` that answers the control documents the serve path
/// reads, for its key only.
async fn fixture_server() -> String {
    fn authorized(headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            == Some(&format!("Bearer {KEY}"))
    }
    let recipes = |headers: HeaderMap| async move {
        if !authorized(&headers) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(serde_json::json!({"recipes": [{
            "id": "ltx25-dev",
            "slots": [
                {"id": "diffusion_model", "required": true},
                {"id": "llm", "required": true, "label": "Gemma text encoder"},
                {"id": "vae", "required": false},
                {"id": "audio_vae", "required": false}
            ],
            "video_constraints": {"frame_step": 8, "frame_offset": 1}
        }]})))
    };
    let capabilities = |headers: HeaderMap| async move {
        if !authorized(&headers) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(serde_json::json!({"supported_modes": ["vid_gen"]})))
    };
    let app = Router::new()
        .route("/sdcpp/v1/recipes", get(recipes))
        .route("/sdcpp/v1/capabilities", get(capabilities));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    endpoint
}

fn declaration(runtime: &str, recipe: Option<&str>, slots: &[&str]) -> ModelComponents {
    serde_json::from_value(serde_json::json!({
        "runtime": runtime,
        "recipe": recipe,
        "slots": slots
            .iter()
            .map(|slot| serde_json::json!({"slot": slot, "file": format!("{slot}.gguf")}))
            .collect::<Vec<_>>(),
    }))
    .unwrap()
}

#[tokio::test]
async fn served_facts_follow_the_runtimes_recipe_and_refuse_with_the_reason() {
    let endpoint = fixture_server().await;
    let runtimes = sd_cpp_runtime::SdCppRuntimes::new(reqwest::Client::new().into());
    let facts = |declared: ModelComponents, key: &'static str| {
        let runtimes = &runtimes;
        let endpoint = endpoint.clone();
        async move { served_facts(runtimes, &endpoint, key, &declared).await }
    };

    let served = facts(
        declaration(
            "sd-cpp",
            Some("ltx25-dev"),
            &["diffusion_model", "llm", "vae", "audio_vae"],
        ),
        KEY,
    )
    .await
    .unwrap();
    assert_eq!(served.recipe.id, "ltx25-dev");
    assert!(served.audio);
    assert!(served.supports(sd_cpp_runtime::Mode::Video));

    let refusals = [
        (
            declaration("strata", Some("ltx25-dev"), &["diffusion_model"]),
            "strata",
        ),
        (
            declaration("sd-cpp", None, &["diffusion_model"]),
            "names no recipe",
        ),
        (
            declaration("sd-cpp", Some("flux3-klein"), &["diffusion_model"]),
            "no recipe \"flux3-klein\"",
        ),
        (
            declaration(
                "sd-cpp",
                Some("ltx25-dev"),
                &["diffusion_model", "llm", "clip_l"],
            ),
            "has no slot clip_l",
        ),
        (
            declaration("sd-cpp", Some("ltx25-dev"), &["diffusion_model"]),
            "llm (Gemma text encoder)",
        ),
    ];
    for (declared, reason) in refusals {
        let refusal = facts(declared, KEY).await.unwrap_err();
        assert!(refusal.contains(reason), "{reason}: {refusal}");
    }

    // A runtime that refuses the key is reported, not taken as an empty catalog.
    let refusal = facts(
        declaration("sd-cpp", Some("ltx25-dev"), &["diffusion_model", "llm"]),
        "wrong-key",
    )
    .await
    .unwrap_err();
    assert!(refusal.contains("401"), "{refusal}");
}
