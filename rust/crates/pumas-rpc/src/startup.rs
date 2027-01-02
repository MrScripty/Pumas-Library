//! Process-owned constructor sequencing into the existing generic HTTP owner.
use crate::{discovery, http_transport::HttpShutdownPolicy, server, Args};
use anyhow::Result;
use pumas_library::{
    discovery::{
        prepare_local_access, CompatibilityRequirements, HttpServiceDescription, LocalAccess,
        LocalStartupCustody, PreparedLocalAccess,
    },
    PumasApi,
};
use std::{path::PathBuf, sync::Arc};
#[cfg(feature = "inference-plugins")]
use {
    pumas_app_manager::{SizeCalculator, VersionManager},
    std::collections::HashMap,
    tracing::warn,
};

pub(crate) enum Started {
    Borrowed(Box<HttpServiceDescription>),
    Owned {
        server: server::ServerHandle,
        root: PathBuf,
    },
    Cancelled,
}

async fn failed_initialization(
    api: &PumasApi,
    #[cfg(feature = "inference-plugins")] managers: &HashMap<String, VersionManager>,
    custody: Option<LocalStartupCustody>,
    error: anyhow::Error,
) -> anyhow::Error {
    let mut failures = vec![format!("initialization: {error:#}")];
    if let Some(custody) = custody {
        if let Err(error) = custody.complete(Err(pumas_library::PumasError::Other(
            "local initializer failed before supervisor handoff".into(),
        ))) {
            failures.push(error.to_string());
        }
    }
    #[cfg(feature = "inference-plugins")]
    for result in futures::future::join_all(
        managers
            .values()
            .map(VersionManager::shutdown_installations),
    )
    .await
    {
        if let Err(error) = result {
            failures.push(format!("installation drain: {error}"));
        }
    }
    if let Err(error) = api.shutdown_instance().await {
        failures.push(format!("core cessation: {error}"));
    }
    anyhow::anyhow!(failures.join("; "))
}

/// The runtime's name in version manager and installer messages: its plugin
/// manifest's, the only source of runtime names, or the app id without one.
#[cfg(feature = "inference-plugins")]
fn runtime_display_name(
    plugins: &pumas_library::plugins::PluginRegistry,
    app: pumas_app_manager::AppId,
) -> &str {
    plugins
        .resolve_app_id(app.as_str())
        .map_or(app.as_str(), |manifest| manifest.display_name())
}

/// The providers this build's embedded plugins describe (ADR 0014). The
/// library-only build embeds none and keeps the library's own set.
#[cfg(feature = "inference-plugins")]
fn plugin_providers() -> pumas_library::ProviderRegistry {
    pumas_library::plugins::ProviderProjection::from_registry(&crate::plugins::registry()).providers
}

fn with_plugin_providers(
    builder: pumas_library::PumasApiBuilder,
) -> pumas_library::PumasApiBuilder {
    #[cfg(feature = "inference-plugins")]
    let builder = builder.with_provider_registry(plugin_providers());
    builder
}

/// Where to look for library drives: this computer's own drives, or only the
/// folders listed in `PUMAS_VOLUME_ROOTS` (separated as in `PATH`), each
/// standing for a drive. Empty, no drive is looked at or marked.
fn volume_search_source() -> pumas_library::model_library::MountSource {
    use pumas_library::model_library::MountSource;
    match std::env::var_os("PUMAS_VOLUME_ROOTS") {
        Some(roots) => MountSource::Folders(
            std::env::split_paths(&roots)
                .filter(|root| !root.as_os_str().is_empty())
                .collect(),
        ),
        // Unit tests start servers in this process, on scratch libraries.
        None if cfg!(test) => MountSource::Folders(Vec::new()),
        None => MountSource::System,
    }
}

async fn start_authority(
    authority: pumas_library::discovery::LocalStartAuthority,
) -> pumas_library::Result<pumas_library::discovery::LocalAccess> {
    #[cfg(feature = "inference-plugins")]
    return authority.start_with_providers(plugin_providers()).await;
    #[cfg(not(feature = "inference-plugins"))]
    authority.start().await
}

/// The caller spawns and observes this task without aborting it on a stop signal.
/// No inference runtime or model is selected/loaded by this control-plane start.
pub(crate) async fn start(
    args: Args,
    mut root: PathBuf,
    host: server::LoopbackHost,
    policy: HttpShutdownPolicy,
    stop: server::ShutdownRequest,
) -> Result<Started> {
    if stop.is_requested() {
        return Ok(Started::Cancelled);
    }
    let api = if args.attach_or_start_local_http {
        // Refuse invalid roots before opening/mutating the selected registry.
        root = root.canonicalize()?;
        anyhow::ensure!(
            root.is_dir(),
            "local bootstrap requires an existing directory root"
        );
        let registry = pumas_library::registry::LibraryRegistry::open()?;
        match prepare_local_access(registry, &root, &CompatibilityRequirements::default()).await? {
            PreparedLocalAccess::Borrowed(_) => {
                #[cfg(feature = "inference-plugins")]
                anyhow::ensure!(
                    !args.network.asked(),
                    "network access: a Pumas that is already running has this library; turn network access on there"
                );
                return Ok(Started::Borrowed(Box::new(
                    discovery::describe_local_http(&root).await?,
                )));
            }
            PreparedLocalAccess::Start(authority) => {
                root = authority.library_root().to_path_buf();
                if stop.is_requested() {
                    authority.cancel()?;
                    return Ok(Started::Cancelled);
                }
                match start_authority(authority).await? {
                    LocalAccess::Owned { api, .. } => api,
                    LocalAccess::Borrowed { .. } => {
                        unreachable!("opaque start creates its own generation")
                    }
                }
            }
        }
    } else {
        let mut builder = PumasApi::builder(&root).auto_create_dirs(true);
        if let Some(volume) = &args.library_volume {
            builder = builder.with_library_volume(volume);
        }
        let api = with_plugin_providers(builder).build().await?;
        root = api.instance_description()?.library_root;
        api
    };
    if let Err(error) = api.start_library_volume_search(volume_search_source()) {
        tracing::warn!(%error, "Library drives are not searched for");
    }
    // PumasApi is owning and its Drop initiates shutdown. Only Arc shares are
    // passive; the actual server state retains the one API through its drain.
    let api = Arc::new(api);
    let custody = if args.attach_or_start_local_http {
        Some(api.prepare_local_startup_custody()?)
    } else {
        None
    };
    #[cfg(feature = "inference-plugins")]
    let mut managers = HashMap::new();
    #[cfg(feature = "inference-plugins")]
    let plugins = crate::plugins::registry();
    #[cfg(feature = "inference-plugins")]
    for app in crate::VERSION_MANAGED_APPS {
        // Messages name the runtime as its manifest does (`llama.cpp`), those
        // of the recovery a manager runs while it is created included.
        let display_name = runtime_display_name(&plugins, *app);
        let with_acquisition = || {
            VersionManager::new_named_with_acquisition(
                &root,
                *app,
                api.acquisition().clone(),
                display_name,
            )
        };
        // Native archives and Python runtime wheels download through the one
        // shared acquisition owner, so they resume after network loss.
        let initialized =
            if app.uses_native_archive_installer() || *app == pumas_app_manager::AppId::Torch {
                with_acquisition().await
            } else if app.uses_python_server_installer() {
                // A Tier 1 server's builds come from its plugin manifest.
                match crate::plugins::openai_server_spec(app.as_str()) {
                    Some(spec) => with_acquisition()
                        .await
                        .map(|manager| manager.with_python_server_spec(spec)),
                    None => Err(pumas_library::PumasError::Config {
                        message: format!("{app} has no Tier 1 server manifest in this build"),
                    }),
                }
            } else {
                VersionManager::new(&root, *app)
                    .await
                    .map(|manager| manager.with_display_name(display_name))
            };
        match initialized {
            Ok(manager) => {
                managers.insert(app.as_str().to_owned(), manager);
            }
            Err(error) if args.attach_or_start_local_http => {
                return Err(failed_initialization(&api, &managers, custody, error.into()).await);
            }
            Err(error) => warn!(app = %app, error = %error, "Version manager unavailable"),
        }
    }
    #[cfg(feature = "inference-plugins")]
    let sizes = SizeCalculator::new_with_cache(root.join("launcher-data/cache")).await;
    // Keep observation shares for failures before the HTTP supervisor takes custody.
    let result = if args.attach_or_start_local_http {
        server::start_server_with_startup(
            api.clone(),
            #[cfg(feature = "inference-plugins")]
            managers.clone(),
            #[cfg(feature = "inference-plugins")]
            sizes,
            server::ServerStartup {
                host,
                port: args.port,
                http_policy: policy,
                custody,
                stop,
            },
        )
        .await
    } else {
        server::start_server(
            api.clone(),
            #[cfg(feature = "inference-plugins")]
            managers.clone(),
            #[cfg(feature = "inference-plugins")]
            sizes,
            host,
            args.port,
            policy,
        )
        .await
    };
    match result {
        Ok(server) => {
            #[cfg(feature = "inference-plugins")]
            if let Err(error) = server.start_network_access(args.network).await {
                // It was asked for in so many words, so running without it
                // would be the wrong surprise.
                return Err(match server.shutdown().await {
                    Ok(()) => error,
                    Err(stopping) => anyhow::anyhow!("{error:#}; {stopping:#}"),
                });
            }
            Ok(Started::Owned { server, root })
        }
        Err(error) => Err(failed_initialization(
            &api,
            #[cfg(feature = "inference-plugins")]
            &managers,
            None,
            error,
        )
        .await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn every_version_managed_runtime_is_named_by_its_manifest() {
        use pumas_app_manager::AppId;
        let plugins = crate::plugins::registry();
        for app in crate::VERSION_MANAGED_APPS {
            let manifest = plugins
                .resolve_app_id(app.as_str())
                .unwrap_or_else(|| panic!("{app} has no manifest to name it"));
            assert_eq!(
                runtime_display_name(&plugins, *app),
                manifest.display_name()
            );
        }
        assert_eq!(runtime_display_name(&plugins, AppId::LlamaCpp), "llama.cpp");
        assert_eq!(runtime_display_name(&plugins, AppId::Torch), "Torch");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn returned_creator_keeps_one_real_owner_ready_for_authenticated_rpc() {
        // Other RPC fixtures temporarily mutate the global registry setting.
        // Exercise the actual startup/observation contract in one isolated
        // process, without changing production registry selection or authority.
        const CHILD: &str = "PUMAS_STARTUP_OWNER_PROOF_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let fixture = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "startup::tests::returned_creator_keeps_one_real_owner_ready_for_authenticated_rpc",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("PUMAS_REGISTRY_DB_PATH", fixture.path().join("registry.db"))
                .env("XDG_CONFIG_HOME", fixture.path().join("config"))
                .env("XDG_CACHE_HOME", fixture.path().join("cache"))
                .output()
                .unwrap();
            print!("{}", String::from_utf8_lossy(&output.stdout));
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().to_path_buf();
        let args = Args::try_parse_from([
            "pumas-rpc",
            "--attach-or-start-local-http",
            "--launcher-root",
            root.to_str().unwrap(),
        ])
        .unwrap();
        let created = tokio::spawn(start(
            args,
            root.clone(),
            server::LoopbackHost::parse("127.0.0.1").unwrap(),
            HttpShutdownPolicy::default(),
            server::ShutdownRequest::default(),
        ))
        .await
        .unwrap()
        .unwrap();
        let Started::Owned { server, .. } = created else {
            panic!("expected actual owner");
        };
        let description = discovery::describe_local_http(&root).await.unwrap();
        let reply = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/rpc", description.endpoint.as_str()))
            .header(
                "Pumas-Instance-Generation",
                &description.instance.generation,
            )
            .header("Pumas-Service-Generation", &description.service_generation)
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"get_models"}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), reqwest::StatusCode::OK);
        assert_eq!(
            reply.json::<serde_json::Value>().await.unwrap()["result"]["models"],
            serde_json::json!({})
        );
        // A second start borrows this owner. It cannot open what flags ask
        // for, so it says so.
        #[cfg(feature = "inference-plugins")]
        for (flags, refused) in [
            (&[][..], false),
            (
                &["--network-address", "127.0.0.1", "--network-port", "9400"][..],
                true,
            ),
        ] {
            let args = Args::try_parse_from(
                [
                    &[
                        "pumas-rpc",
                        "--attach-or-start-local-http",
                        "--launcher-root",
                        root.to_str().unwrap(),
                    ],
                    flags,
                ]
                .concat(),
            )
            .unwrap();
            let second = start(
                args,
                root.clone(),
                server::LoopbackHost::parse("127.0.0.1").unwrap(),
                HttpShutdownPolicy::default(),
                server::ShutdownRequest::default(),
            )
            .await;
            match second {
                Ok(Started::Borrowed(_)) => assert!(!refused),
                Err(error) => {
                    assert!(refused, "{error:#}");
                    assert!(error.to_string().contains("already running"), "{error:#}");
                }
                Ok(_) => panic!("expected to borrow"),
            }
        }
        server.shutdown().await.unwrap();
        server.shutdown().await.unwrap();
        assert!(discovery::describe_local_http(&root).await.is_err());
    }

    #[tokio::test]
    async fn already_latched_stop_refuses_before_registry_or_constructor_effects() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("uncreated");
        let args = Args::try_parse_from([
            "pumas-rpc",
            "--attach-or-start-local-http",
            "--launcher-root",
            root.to_str().unwrap(),
        ])
        .unwrap();
        let stop = server::ShutdownRequest::default();
        stop.request();
        let result = start(
            args,
            root.clone(),
            server::LoopbackHost::parse("127.0.0.1").unwrap(),
            HttpShutdownPolicy::default(),
            stop,
        )
        .await
        .unwrap();
        assert!(matches!(result, Started::Cancelled));
        assert!(!root.exists());
        assert_eq!(std::fs::read_dir(fixture.path()).unwrap().count(), 0);
    }
}
