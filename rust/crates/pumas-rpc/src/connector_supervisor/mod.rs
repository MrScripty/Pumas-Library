//! The connector supervisor (ADR 0017 sections 2, 3, 5 and 7).
//!
//! One actor task per connector plugin owns everything about it: its
//! install, enrolment, settings, the connector listener and the connector
//! process. JSON-RPC handlers send it commands and read the status it
//! publishes; nothing else changes its state.
//!
//! - **Install** takes a ready-made program with the `release_binary`
//!   installer (`pumas_app_manager::release_binary`) or builds a development
//!   source with the `source_build` one (`pumas_app_manager::source_build`).
//!   The program that runs is replaced only once the new one has started and
//!   answered, and can be gone back to.
//! - **Enrolment** checks the secret store before the enrolment code is used, runs
//!   `enroll` against a listener, shows the `confirm` code, and keeps the
//!   `box_token` of the `enrolled` line only in the secret store (or, if the
//!   store fails after enrolment, in memory for this session, with that
//!   reason).
//! - **Sharing** starts when every condition holds, and the status names
//!   each one that does not. Every launch opens a listener with a new key,
//!   runs `configure` against it, then `run`. Secrets travel on pipes.
//! - **Live model list.** When the shared models being served change, only
//!   the listener is updated, from the serving-status update stream. The
//!   connector polls the listener's `/v1/models` (`--rescan-every`, 30 s by
//!   default; Community Tokens ADR 0030) and is not restarted or signalled.
//! - **Events** are decoded at the boundary and mapped onto the closed state
//!   set. Exits are restarted with backoff unless the manifest calls them
//!   terminal.
//! - **Stop** closes listener admission, waits for shared calls in flight,
//!   then sends the drain: the manifest's signal on macOS and Linux, its
//!   console event (`CTRL_BREAK_EVENT` to the connector's own process group)
//!   on Windows. An abort sends the abort signal at once, or on Windows ends
//!   the process tree. Either way, if the connector has not exited 10
//!   seconds after, Pumas stops its tree (SIGTERM to the group, then SIGKILL;
//!   on Windows the Job ends); a drain stopped this way reports
//!   `killed_at_stop_bound`.

mod actor;
mod child;
mod enrol_code;
mod errors;
mod host;
mod installs;
mod policy;

#[cfg(all(test, unix))]
pub(crate) mod tests;

#[cfg(all(test, unix))]
pub(crate) use host::ServedModelFact;
pub(crate) use host::{AppConnectorHost, ConnectorHost};
pub(crate) use policy::shared_name;

use crate::contract::{
    ConnectorCommandOutcome, ConnectorEnrollmentCodeOutcome, ConnectorOffer, ConnectorStatus,
    ConnectorVersionsListing, ConnectorVersionsOutcome, SetConnectorPolicyParams,
};
use installs::Installer;
use pumas_app_manager::release_binary::{self, direct};
use pumas_app_manager::source_build::HostTools;
use pumas_library::access::AccessPolicy;
use pumas_library::network::GitHubClient;
use pumas_library::plugins::connector::ConnectorManifest;
use pumas_library::plugins::manifest::{host_variant, Qualification};
use pumas_library::plugins::PluginRegistry;
use pumas_library::secret_store::SecretStore;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// What the supervisor is built from.
pub(crate) struct SupervisorConfig {
    /// `<launcher data>/connectors`; each connector gets `<id>/` inside.
    pub(crate) connectors_dir: PathBuf,
    pub(crate) registry: Arc<PluginRegistry>,
    pub(crate) secrets: SecretStore,
    /// Where the shared models are granted to each connector.
    pub(crate) access: AccessPolicy,
    /// Where the calls through each connector are recorded.
    pub(crate) usage: pumas_library::usage::UsageLedger,
    pub(crate) tools: HostTools,
    /// Lists and fetches `release_binary` installs; `None` refuses them
    /// with the reason.
    pub(crate) github: Option<Arc<pumas_library::network::GitHubClient>>,
    /// A loopback site that stands in for a download source's.
    #[cfg(test)]
    pub(crate) download_site: Option<url::Url>,
}

/// A command to one connector's actor.
pub(crate) enum Command {
    /// Install from `source`, or from the host's default one; release
    /// `version` of it where it has releases.
    Install {
        version: Option<String>,
        source: Option<String>,
    },
    /// Go back to the install the current one replaced.
    RestoreInstall,
    StartEnrollment {
        invite_code: String,
        server: Option<String>,
    },
    CancelEnrollment,
    AcceptNotice {
        version: String,
    },
    SetSharing {
        enabled: bool,
        abort: bool,
    },
    SetPolicy(Box<SetConnectorPolicyParams>),
    RemoveEnrollment,
}

struct Request {
    command: Command,
    reply: oneshot::Sender<ConnectorCommandOutcome>,
}

struct ActorHandle {
    requests: mpsc::UnboundedSender<actor::Message>,
    status: watch::Receiver<ConnectorStatus>,
    /// Set at quit, so a host read in flight does not hold up the stop.
    stopping: watch::Sender<bool>,
}

/// The supervisor: one actor per connector plugin.
#[derive(Clone)]
pub(crate) struct ConnectorSupervisor {
    actors: Arc<BTreeMap<String, ActorHandle>>,
    manifests: Arc<BTreeMap<String, ConnectorManifest>>,
    github: Option<Arc<GitHubClient>>,
    #[cfg(test)]
    download_site: Option<url::Url>,
    updates: broadcast::Sender<ConnectorStatus>,
}

impl ConnectorSupervisor {
    /// Start an actor for every connector in the registry. Each first runs
    /// the stale-instance scan for its instance.
    pub(crate) fn start(config: SupervisorConfig, host: Arc<dyn ConnectorHost>) -> Self {
        let (updates, _) = broadcast::channel(64);
        let mut actors = BTreeMap::new();
        let mut manifests = BTreeMap::new();
        for manifest in config.registry.connectors() {
            manifests.insert(manifest.id.clone(), manifest.clone());
            let (stopping, stop) = watch::channel(false);
            let (requests, status) = actor::spawn(
                manifest.clone(),
                config.connectors_dir.join(&manifest.id),
                host.clone(),
                &config,
                updates.clone(),
                stop,
            );
            actors.insert(
                manifest.id.clone(),
                ActorHandle {
                    requests,
                    status,
                    stopping,
                },
            );
        }
        Self {
            actors: Arc::new(actors),
            manifests: Arc::new(manifests),
            github: config.github,
            #[cfg(test)]
            download_site: config.download_site,
            updates,
        }
    }

    /// Every connector's status, in id order.
    pub(crate) fn statuses(&self) -> Vec<ConnectorStatus> {
        self.actors
            .values()
            .map(|actor| actor.status.borrow().clone())
            .collect()
    }

    pub(crate) fn status(&self, connector_id: &str) -> Option<ConnectorStatus> {
        self.actors
            .get(connector_id)
            .map(|actor| actor.status.borrow().clone())
    }

    /// What `text` is as an enrolment code of this connector's network, by
    /// its manifest alone.
    pub(crate) fn read_code(
        &self,
        connector_id: &str,
        text: &str,
        server: Option<&str>,
    ) -> ConnectorEnrollmentCodeOutcome {
        let read = match self.manifests.get(connector_id) {
            Some(manifest) => enrol_code::read(&manifest.connector.network, text, server),
            None => Err(enrol_code::Refused {
                reason: format!("no connector plugin is named {connector_id:?}"),
                chosen_server: false,
            }),
        };
        match read {
            Ok(entered) => ConnectorEnrollmentCodeOutcome {
                success: true,
                command: entered.command,
                server: entered.server,
                ..Default::default()
            },
            Err(refused) => ConnectorEnrollmentCodeOutcome {
                reason: Some(refused.reason),
                server_refused: refused.chosen_server,
                ..Default::default()
            },
        }
    }

    /// What the default source of `connector_id` offers on this host: the
    /// releases of the shared GitHub listing (its cache, refreshed when stale
    /// or when `force_refresh`), or a download site's newest version, for
    /// which the site is asked each time.
    pub(crate) async fn versions(
        &self,
        connector_id: &str,
        force_refresh: bool,
    ) -> ConnectorVersionsOutcome {
        let refused = |reason: String| {
            ConnectorVersionsOutcome::Refused(Box::new(ConnectorCommandOutcome::refused(
                reason, None,
            )))
        };
        let Some(manifest) = self.manifests.get(connector_id) else {
            return refused(format!("no connector plugin is named {connector_id:?}"));
        };
        let listed = |reason: String| {
            ConnectorVersionsOutcome::Listed(ConnectorVersionsListing {
                success: true,
                versions: Vec::new(),
                reason: Some(reason),
                offered: None,
            })
        };
        if host_variant(&manifest.variants).is_none() {
            return listed(format!(
                "{} has no variant for this host ({} {})",
                manifest.display_name,
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
        }
        let choice = match installs::choose(manifest, None) {
            Ok(choice) => choice,
            Err(reason) => return refused(reason),
        };
        let spec = match choice.installer {
            Installer::Release(spec) => spec,
            Installer::Build(spec) => {
                return listed(format!(
                    "{} installs here by building {} of {} from source, which has no versions to \
                     choose",
                    manifest.display_name, spec.git_ref, spec.repo
                ))
            }
            #[cfg_attr(not(test), allow(unused_mut))]
            Installer::Download(mut spec) => {
                #[cfg(test)]
                if let Some(site) = &self.download_site {
                    spec.base = site.clone();
                }
                let offer = match direct::offer(&spec).await {
                    Ok(offer) => offer,
                    Err(reason) => return refused(reason),
                };
                let status = self.status(connector_id);
                let installed = status
                    .as_ref()
                    .and_then(ConnectorStatus::installed_sha256)
                    .is_some_and(|sha256| sha256 == offer.sha256);
                return ConnectorVersionsOutcome::Listed(ConnectorVersionsListing {
                    success: true,
                    versions: Vec::new(),
                    reason: Some(format!(
                        "{} offers only its newest version, so there are none to choose",
                        spec.host()
                    )),
                    offered: Some(ConnectorOffer {
                        source: choice.source.id.clone(),
                        version: offer.version,
                        sha256: offer.sha256,
                        url: offer.url,
                        installed,
                    }),
                });
            }
        };
        let variant = choice.variant;
        let Some(github) = &self.github else {
            return refused(
                "Pumas could not open its GitHub client, so releases cannot be listed".into(),
            );
        };
        let releases = match github.get_releases(&spec.repo, force_refresh).await {
            Ok(releases) => releases,
            Err(error) => {
                return refused(format!(
                    "the releases of {} cannot be listed: {error}",
                    spec.repo
                ))
            }
        };
        let versions = releases
            .into_iter()
            .map(|release| {
                let unavailable = release_binary::unavailable_reason(&release, &spec);
                let mut info = pumas_library::models::VersionReleaseInfo::from(release);
                info.unavailable_reason = unavailable;
                info
            })
            .collect::<Vec<_>>();
        let reason = if variant.qualification != Qualification::Qualified {
            variant.reason.clone()
        } else if versions.is_empty() {
            Some(format!("{} has published no release yet", spec.repo))
        } else {
            None
        };
        ConnectorVersionsOutcome::Listed(ConnectorVersionsListing {
            success: true,
            versions,
            reason,
            offered: None,
        })
    }

    /// Status changes from now on.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ConnectorStatus> {
        self.updates.subscribe()
    }

    /// Run `command` on `connector_id` and answer with its outcome.
    pub(crate) async fn command(
        &self,
        connector_id: &str,
        command: Command,
    ) -> ConnectorCommandOutcome {
        let Some(actor) = self.actors.get(connector_id) else {
            return ConnectorCommandOutcome::refused(
                format!(
                    "no connector plugin is named {connector_id:?}; the connectors are: {}",
                    self.actors.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
                None,
            );
        };
        let (reply, answer) = oneshot::channel();
        if actor
            .requests
            .send(actor::Message::Request(Request { command, reply }))
            .is_err()
        {
            return ConnectorCommandOutcome::refused(
                "the connector supervisor has stopped because Pumas is shutting down",
                None,
            );
        }
        answer.await.unwrap_or_else(|_| {
            ConnectorCommandOutcome::refused(
                "the connector supervisor stopped before answering because Pumas is shutting down",
                None,
            )
        })
    }

    /// Quit: drain every running connector and wait for it to exit.
    pub(crate) async fn shutdown(&self) {
        let waits = self.actors.values().map(|actor| {
            let (done, wait) = oneshot::channel();
            actor.stopping.send_replace(true);
            let sent = actor.requests.send(actor::Message::Shutdown(done)).is_ok();
            async move {
                if sent {
                    let _ = wait.await;
                }
            }
        });
        futures::future::join_all(waits).await;
    }
}

/// The server's slot for the supervisor, filled once the server state
/// exists (the supervisor's host refers back to that state).
#[derive(Clone, Default)]
pub(crate) struct ConnectorSlot(Arc<OnceLock<ConnectorSupervisor>>);

impl ConnectorSlot {
    pub(crate) fn set(&self, supervisor: ConnectorSupervisor) {
        let _ = self.0.set(supervisor);
    }

    pub(crate) fn get(&self) -> Option<&ConnectorSupervisor> {
        self.0.get()
    }
}
