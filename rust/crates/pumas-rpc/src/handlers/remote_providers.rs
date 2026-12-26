//! Remote provider JSON-RPC methods and the `/events/remote-provider-updates`
//! stream (ADR 0018 section 4). Every refusal carries a reason.

use super::shared::parse_params;
use crate::contract::{
    RemoteCatalogOutcome, RemoteProviderIdParams, RemoteProviderOutcome, RemoteProvidersOutcome,
    SetRemoteProviderParams,
};
use crate::server::AppState;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;

use pumas_library::remote_providers::{RemoteProviderChange, RemoteProviders};
use serde_json::Value;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

/// Waits for `work`, but not past the start of a shutdown, which waits for
/// every admitted request: a read can take minutes, and a keychain prompt as
/// long as the owner likes.
async fn until_shutdown<T>(
    state: &AppState,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {
        done = work => done,
        () = state.shutdown_request.clone().requested() => {
            Err("Pumas is shutting down, so it did not wait for this to end".to_string())
        }
    }
}

pub(crate) async fn get_remote_providers(state: &AppState) -> pumas_library::Result<Value> {
    let providers = until_shutdown(state, async { Ok(state.remote_providers.list().await) })
        .await
        .map_err(pumas_library::PumasError::Other)?;
    Ok(serde_json::to_value(RemoteProvidersOutcome::new(
        providers,
    ))?)
}

pub(crate) async fn set_remote_provider(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let mut params: SetRemoteProviderParams = parse_params("set_remote_provider", params)?;
    let id = params.provider_id.clone();
    let accepted = params.accept_sharing_notice.take();
    let accepted = accepted
        .map(|notice| {
            super::cloud_sharing::connector(state, &notice.connector_id)
                .map(|connector| {
                    let with = super::cloud_sharing::shared_with(connector);
                    (with, notice.version)
                })
                .map_err(|refusal| refusal.reason)
        })
        .transpose();
    let change = accepted.and_then(|accepted| {
        Ok(RemoteProviderChange {
            accept_sharing_notice: accepted,
            ..params.into_change()?
        })
    });
    let result = match change {
        Ok(change) => until_shutdown(state, state.remote_providers.set(&id, change)).await,
        Err(reason) => Err(reason),
    };
    Ok(serde_json::to_value(RemoteProviderOutcome::from(result))?)
}

pub(crate) async fn get_remote_catalog(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: RemoteProviderIdParams = parse_params("get_remote_catalog", params)?;
    let result = state.remote_providers.catalog(&params.provider_id);
    Ok(serde_json::to_value(RemoteCatalogOutcome::from(result))?)
}

pub(crate) async fn refresh_remote_catalog(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: RemoteProviderIdParams = parse_params("refresh_remote_catalog", params)?;
    let refresh = state.remote_providers.refresh(&params.provider_id);
    let result = until_shutdown(state, refresh).await;
    Ok(serde_json::to_value(RemoteProviderOutcome::from(result))?)
}

async fn update_event(providers: &RemoteProviders) -> Event {
    let outcome = RemoteProvidersOutcome::new(providers.list().await);
    match serde_json::to_string(&outcome) {
        Ok(payload) => Event::default()
            .event("remote-provider-update")
            .data(payload),
        Err(_) => Event::default()
            .event("remote-provider-error")
            .data(r#"{"reason":"the providers' state did not encode"}"#),
    }
}

/// `/events/remote-provider-updates`: every provider's state on connect, and
/// again after each change. Changes that come together are sent once.
pub(crate) async fn handle_remote_provider_update_events(
    State(state): State<Arc<AppState>>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let providers = state.remote_providers.clone();
    let mut changes = providers.subscribe();
    changes.mark_changed();
    let stream = futures::stream::unfold(
        (changes, providers),
        |(mut changes, providers)| async move {
            changes.changed().await.ok()?;
            let event = update_event(&providers).await;
            Some((Ok::<_, Infallible>(event), (changes, providers)))
        },
    )
    .take_until(shutdown.requested())
    .boxed();
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::build_test_app_state;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    const KEY: &str = "fixture-key-4711";

    /// OpenRouter's manifest pointed at a server on this machine, with its
    /// key from the environment.
    async fn state(root: &std::path::Path) -> Arc<AppState> {
        let api = Router::new()
            .route(
                "/api/v1/models",
                get(|| async {
                    Json(json!({"data": [{"id": "example/one", "name": "One",
                        "pricing": {"prompt": "0.000002", "completion": "0.000004"}}]}))
                }),
            )
            .route("/api/v1/key", get(|| async { Json(json!({"data": {}})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut manifest = crate::plugins::registry()
            .remote_providers()
            .find(|manifest| manifest.id == "openrouter")
            .unwrap()
            .clone();
        manifest.remote.base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, api).await });
        let mut state = build_test_app_state(root).await;
        state.remote_providers = RemoteProviders::with_manifests(
            vec![manifest],
            &state.api.launcher_data_dir(),
            state.api.secret_store(),
            Arc::new(|name| (name == "OPENROUTER_API_KEY").then(|| KEY.to_string())),
        );
        Arc::new(state)
    }

    #[tokio::test]
    async fn a_provider_is_turned_on_read_and_priced_over_rpc() {
        let root = tempfile::tempdir().unwrap();
        let state = state(root.path()).await;
        let listed = get_remote_providers(&state).await.unwrap();
        let provider = &listed["providers"][0];
        assert_eq!(provider["enabled"], false);
        assert_eq!(provider["credential"]["source"], "environment");
        let id = json!({"provider_id": "openrouter"});

        for refused in [
            get_remote_catalog(&state, &id).await.unwrap(),
            refresh_remote_catalog(&state, &id).await.unwrap(),
            set_remote_provider(
                &state,
                &json!({"provider_id": "openrouter", "enabled": true}),
            )
            .await
            .unwrap(),
            get_remote_catalog(&state, &json!({"provider_id": "nobody"}))
                .await
                .unwrap(),
        ] {
            assert_eq!(refused["success"], false);
            assert!(!refused["reason"].as_str().unwrap().is_empty());
        }

        let accepted = set_remote_provider(
            &state,
            &json!({"provider_id": "openrouter", "enabled": true,
                    "accept_notice": provider["notice"]["version"]}),
        )
        .await
        .unwrap();
        assert_eq!(accepted["provider"]["enabled"], true, "{accepted}");
        let read = refresh_remote_catalog(&state, &id).await.unwrap();
        assert_eq!(read["provider"]["status"]["state"], "reachable", "{read}");
        let catalog = get_remote_catalog(&state, &id).await.unwrap();
        let model = &catalog["catalog"]["models"][0];
        assert_eq!(model["id"], "openrouter:example/one");
        assert_eq!(model["pricing"]["source"], "catalog");
        assert_eq!(model["headline_price"]["input"]["amount"], "2");
        assert!(!format!("{listed}{accepted}{read}{catalog}").contains(KEY));
    }

    #[tokio::test]
    async fn a_shutdown_waits_for_no_read() {
        let root = tempfile::tempdir().unwrap();
        // Accepts and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (asked, was_asked) = tokio::sync::oneshot::channel();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _open = listener.accept().await.unwrap();
            asked.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let mut manifest = crate::plugins::registry()
            .remote_providers()
            .find(|manifest| manifest.id == "openrouter")
            .unwrap()
            .clone();
        manifest.remote.base_url = format!("http://{address}");
        let mut state = build_test_app_state(root.path()).await;
        state.remote_providers = RemoteProviders::with_manifests(
            vec![manifest],
            &state.api.launcher_data_dir(),
            state.api.secret_store(),
            Arc::new(|_| None),
        );
        let state = Arc::new(state);
        let id = json!({"provider_id": "openrouter"});
        let listed = get_remote_providers(&state).await.unwrap();
        let notice = &listed["providers"][0]["notice"]["version"];
        let on = json!({"provider_id": "openrouter", "enabled": true, "accept_notice": notice});
        let accepted = set_remote_provider(&state, &on).await.unwrap();
        assert_eq!(accepted["success"], true, "{accepted}");
        was_asked.await.unwrap();
        let (refused, ()) = tokio::join!(refresh_remote_catalog(&state, &id), async {
            tokio::task::yield_now().await;
            state.shutdown_request.request();
        });
        let refused = refused.unwrap();
        assert_eq!(refused["success"], false);
        assert!(refused["reason"]
            .as_str()
            .unwrap()
            .contains("shutting down"));
    }

    #[tokio::test]
    async fn the_running_server_routes_the_methods_and_the_stream() {
        let root = tempfile::tempdir().unwrap();
        let api = crate::handlers::test_support::build_test_api(root.path()).await;
        let server = crate::server::tests::start_test_server(api, root.path())
            .await
            .unwrap();
        let base = format!("http://{}", server.addr());
        let client = reqwest::Client::new();
        let call = |method: &'static str, params: Value| {
            let request = client
                .post(format!("{base}/rpc"))
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
            async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
        };
        // Every provider is off, so nothing outside this machine is asked.
        let listed = call("get_remote_providers", json!({})).await;
        let providers = listed["result"]["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 6, "{listed}");
        let id = json!({"provider_id": "anthropic"});
        for method in [
            "set_remote_provider",
            "get_remote_catalog",
            "refresh_remote_catalog",
        ] {
            let mut params = id.clone();
            if method == "set_remote_provider" {
                params["enabled"] = json!(true);
            }
            let refused = call(method, params).await;
            assert_eq!(refused["result"]["success"], false, "{method}: {refused}");
            assert!(refused["result"]["reason"].is_string(), "{refused}");
        }
        let stream = client.get(format!("{base}/events/remote-provider-updates"));
        let mut stream = stream.send().await.unwrap().error_for_status().unwrap();
        let first = stream.chunk().await.unwrap().unwrap();
        let first = String::from_utf8(first.to_vec()).unwrap();
        assert!(first.contains("event: remote-provider-update"), "{first}");
        drop(stream);
        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn the_stream_sends_every_provider_first_and_after_a_change() {
        let root = tempfile::tempdir().unwrap();
        let state = state(root.path()).await;
        let mut body = handle_remote_provider_update_events(State(state.clone()))
            .await
            .into_body()
            .into_data_stream();
        let mut next = async || {
            let sent = tokio::time::timeout(std::time::Duration::from_secs(20), body.next());
            let bytes = sent.await.unwrap().unwrap().unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        let first = next().await;
        assert!(first.contains("event: remote-provider-update"), "{first}");
        assert!(first.contains(r#""id":"openrouter""#), "{first}");
        set_remote_provider(
            &state,
            &json!({"provider_id": "openrouter", "refresh_interval_seconds": 4321}),
        )
        .await
        .unwrap();
        let second = next().await;
        assert!(
            second.contains(r#""refresh_interval_seconds":4321"#),
            "{second}"
        );
    }
}
