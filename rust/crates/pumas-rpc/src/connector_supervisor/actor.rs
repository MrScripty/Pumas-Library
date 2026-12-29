//! One connector's actor: the only owner of its install, enrolment,
//! settings, listener and process.

use super::child::{self, ChildHandle, ChildMessage, ChildSpec};
use super::enrol_code;
use super::errors::{About, Errors};
use super::host::{ConnectorHost, ServedModelFact};
use super::installs::{self, Installer};
use super::policy::{self, Effective, Pick, StopDelivery};
use super::{Command, Request};
use crate::connector_listener::{
    CloudOffer, ConnectorEndpoint, ConnectorListener, ConnectorListenerConfig,
    ConnectorListenerHandle, ListenerState, ListenerUsage, PauseReason, SharedModel, BUSY_CODE,
    LISTENER_REFUSALS,
};
use crate::contract::{
    CloudSharingRefusal, ConnectorBlocker, ConnectorBlockerCode, ConnectorCommandOutcome,
    ConnectorEngine, ConnectorEnrolment, ConnectorInstall, ConnectorLink, ConnectorNetworkNotice,
    ConnectorPauseReason, ConnectorPickedCloudModel, ConnectorPolicyParts, ConnectorState,
    ConnectorStatus, ConnectorStatusParts, ConnectorTokenPlace, ConnectorUsageParts,
    SetConnectorPolicyParams,
};
use pumas_app_manager::release_binary::{self, direct};
use pumas_app_manager::source_build::{self, BuildStage, HostTools, SourceBuildReceipt};
use pumas_library::access::{AccessPolicy, Principal};
use pumas_library::connectors::events::{BoundedLine, DecodedLine, EventRecord, LineDecoder};
use pumas_library::connectors::process as connector_process;
use pumas_library::connectors::settings::{
    self, ConnectorSettings, Enrolment, NoticeAcceptance, PickedModel,
};
use pumas_library::connectors::template::{render, TemplateValues};
use pumas_library::connectors::{notice_version, restart_delay};
use pumas_library::network::GitHubClient;
use pumas_library::plugins::connector::{
    CommandName, ConnectorEvent, ConnectorManifest, Network, SecretPersistence,
};
use pumas_library::plugins::manifest::host_variant;
use pumas_library::secret_store::{
    connector_token_account, generate_ephemeral_key, Secret, SecretKind, SecretStore,
    SecretStoreStatus,
};
use pumas_library::usage::{
    CarriedOver, ConnectorScope, ConnectorTotals, Outcome, RequestStart, UsageError, UsageLedger,
    UsageUnit, REFUSED_BY_CONNECTOR,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

pub(super) enum Message {
    Request(Request),
    Shutdown(oneshot::Sender<()>),
}

/// How long a connector sent its drain or abort has to exit before Pumas
/// stops its process tree (on macOS and Linux SIGTERM to the group, then
/// SIGKILL; on Windows the Job ends). Shared calls have ended before a drain
/// is sent.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long the stale-instance scan waits for a leftover process.
const STALE_GRACE: Duration = Duration::from_secs(5);
/// How often the shared cloud models are looked at again while nothing says
/// that they changed: a budget resets by the clock, which can also be set.
const CLOUD_CHECK: Duration = Duration::from_secs(30);
/// Names the switches as the Sharing page does.
const NO_REQUEST_TYPE: &str = "no request type is allowed: turn on at least one under \"Requests\"";
/// What a refused box token needs: the owner's action, in Pumas's terms
/// (the connector's own wording names its own commands).
const TOKEN_REFUSED: &str = "the network no longer accepts this box's token; remove the enrolment and enrol again with a new enrolment code";

enum Phase {
    /// `configure` runs; `run` follows when it succeeds.
    Configuring {
        token: Secret,
    },
    Running,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopMode {
    Drain { signalled: bool },
    Abort,
}

struct Run {
    phase: Phase,
    listener: ConnectorListenerHandle,
    /// The listener's in-flight count; each change republishes the status.
    in_flight: watch::Receiver<usize>,
    /// Tells this launch's recorded calls from the last one's.
    launch: u64,
    /// The listener's recorded calls; each change reads the usage again.
    usage: watch::Receiver<u64>,
    key: Secret,
    effective: Effective,
    child: ChildHandle,
    messages: mpsc::UnboundedReceiver<ChildMessage>,
    pid: Option<u32>,
    stopping: Option<StopMode>,
    /// Why Pumas stops it, when not a plain stop (a version mismatch).
    stop_failure: Option<String>,
    /// Relaunch right after the exit (the argv must change).
    relaunch: bool,
    aborted_in_flight: usize,
    /// The `--slots` this process was launched with; model loads and unloads
    /// do not change it (see `Effective::launch_key`).
    launched_slots: Option<u32>,
    kill_at: Option<Instant>,
    /// Pumas stopped the tree because the stop bound passed.
    killed_at_bound: bool,
    configured: bool,
    last_stopped: Option<(String, bool)>,
    /// The last error line the connector wrote (code, message, time): it
    /// explains the exit that follows it.
    reported_error: Option<(Option<String>, String, String)>,
}

struct Enrol {
    listener: ConnectorListenerHandle,
    child: ChildHandle,
    messages: mpsc::UnboundedReceiver<ChildMessage>,
    server: String,
    confirm: Option<(String, String)>,
    token: Option<(Secret, Option<String>, Option<String>)>,
    error: Option<(Option<String>, String)>,
    cancelled: bool,
    /// The box is enrolled; only the process has not ended yet.
    kept: bool,
}

/// What a stop waits for once ending the connector has failed.
const TO_END: &str = "the connector to end; Pumas tries again";

enum EnrolState {
    None,
    Failed(Option<String>, String),
}

enum Event {
    Message(Option<Message>),
    Served,
    Library,
    Access,
    Cloud,
    Owner,
    Run(Option<ChildMessage>),
    Enrol(Option<ChildMessage>),
    Install(Option<InstallMessage>),
    RestartDue,
    KillDue,
    Drained,
    InFlight,
    Usage,
    UsageDeleted,
}

enum InstallMessage {
    Stage(BuildStage),
    Done(Box<Result<SourceBuildReceipt, source_build::SourceBuildError>>),
}

pub(super) struct Actor {
    id: String,
    manifest: ConnectorManifest,
    dir: PathBuf,
    host: Arc<dyn ConnectorHost>,
    secrets: SecretStore,
    access: AccessPolicy,
    /// Who the connector's callers are to the access policy.
    principal: Principal,
    /// The models granted to `principal`, read again whenever the policy
    /// changes. The policy owns them; the settings file only keeps a copy.
    picks: Vec<Pick>,
    /// The picks an earlier version kept in the settings are in the policy.
    /// Until they are, the settings file is their only copy.
    imported: bool,
    /// The settings file is there but could not be read. It is kept until
    /// the owner changes a setting.
    unreadable: bool,
    tools: HostTools,
    github: Option<Arc<GitHubClient>>,
    /// The kind of source the running install comes from.
    install_source: &'static str,
    /// The stages the running install goes through.
    install_stages: &'static [BuildStage],
    /// A loopback site in place of the manifest's.
    #[cfg(test)]
    download_site: Option<url::Url>,
    /// True once Pumas quits (see [`unless_stopping`]).
    stop: watch::Receiver<bool>,
    settings: ConnectorSettings,
    install: ConnectorInstall,
    executable: Option<PathBuf>,
    /// The install that runs, kept while a new one is made or after one
    /// fails.
    current: Option<SourceBuildReceipt>,
    /// The install it replaced, to go back to.
    previous: Option<SourceBuildReceipt>,
    install_messages: Option<mpsc::UnboundedReceiver<InstallMessage>>,
    /// Set on quit so a running build stops.
    install_cancel: Option<Arc<AtomicBool>>,
    /// The last standard-error line of a process that failed, redacted.
    stderr_tail: Option<String>,
    /// The library's models, read with the served set.
    library: Vec<super::host::LibraryModelFact>,
    enrol: Option<Enrol>,
    enrol_state: EnrolState,
    session_token: Option<(Secret, String)>,
    run: Option<Run>,
    state: ConnectorState,
    served: Vec<ServedModelFact>,
    /// The picked cloud models, each with whether it can be offered now.
    cloud: BTreeMap<String, Result<CloudOffer, CloudSharingRefusal>>,
    /// When they are looked at again.
    cloud_check: Option<Instant>,
    held: Option<String>,
    failures: u32,
    restart_at: Option<Instant>,
    engine: Option<ConnectorEngine>,
    errors: Errors,
    notice: Option<ConnectorNetworkNotice>,
    malformed: u64,
    reconciled: Option<String>,
    /// The one count of calls and tokens; `usage` is what it last said.
    ledger: UsageLedger,
    /// Names this session in the ledger: since the start, or since the box
    /// was last enrolled anew.
    session: String,
    usage: UsageShown,
    /// The last save failed: the settings in memory are newer than the file,
    /// so the next event saves them again.
    unsaved: bool,
    shutting_down: bool,
    /// The last stop's result (`stopped`) is shown until the next start or
    /// policy change, not replaced by `off` (ADR 0017 section 5: an
    /// incomplete drain is reported as such).
    keep_stopped: bool,
    /// Event lines of a type the manifest does not map.
    unknown_events: u64,
    status: watch::Sender<ConnectorStatus>,
    updates: broadcast::Sender<ConnectorStatus>,
}

/// Start the actor of `manifest`; it shares `config`'s secret store, host
/// tools and GitHub client.
pub(super) fn spawn(
    manifest: ConnectorManifest,
    dir: PathBuf,
    host: Arc<dyn ConnectorHost>,
    config: &super::SupervisorConfig,
    updates: broadcast::Sender<ConnectorStatus>,
    stop: watch::Receiver<bool>,
) -> (
    mpsc::UnboundedSender<Message>,
    watch::Receiver<ConnectorStatus>,
) {
    let (requests, messages) = mpsc::unbounded_channel();
    let (settings, settings_error) = match settings::load(&dir) {
        Ok(settings) => (settings, None),
        Err(error) => (
            ConnectorSettings {
                version: settings::SETTINGS_VERSION,
                ..Default::default()
            },
            Some(error),
        ),
    };
    let principal = Principal::Plugin(manifest.id.clone());
    let session = new_session(&manifest.id);
    let mut actor = Actor {
        id: manifest.id.clone(),
        manifest,
        dir,
        host,
        secrets: config.secrets.clone(),
        access: config.access.clone(),
        principal,
        picks: Vec::new(),
        imported: false,
        unreadable: settings_error.is_some(),
        tools: config.tools.clone(),
        github: config.github.clone(),
        install_source: "",
        install_stages: &BuildStage::ALL,
        #[cfg(test)]
        download_site: config.download_site.clone(),
        stop,
        settings,
        install: ConnectorInstall::NotInstalled,
        executable: None,
        current: None,
        previous: None,
        install_messages: None,
        install_cancel: None,
        stderr_tail: None,
        library: Vec::new(),
        enrol: None,
        enrol_state: EnrolState::None,
        session_token: None,
        run: None,
        state: ConnectorState::Off {
            missing: Vec::new(),
        },
        served: Vec::new(),
        cloud: BTreeMap::new(),
        cloud_check: None,
        held: settings_error.clone(),
        failures: 0,
        restart_at: None,
        engine: None,
        errors: Errors::default(),
        notice: None,
        malformed: 0,
        reconciled: None,
        ledger: config.usage.clone(),
        session,
        usage: UsageShown {
            stale: true,
            ..Default::default()
        },
        unsaved: false,
        shutting_down: false,
        keep_stopped: false,
        unknown_events: 0,
        status: watch::Sender::new(placeholder_status()),
        updates,
    };
    if let Some(error) = settings_error {
        actor.note(About::Settings, error);
    }
    actor.read_install();
    // Known to the policy first: only a known plugin is granted a model.
    let ready = register(&actor.access, &actor.manifest, &actor.settings)
        .and_then(|()| actor.import_picks());
    if let Err(error) = ready {
        actor.note(About::Access, error);
    }
    actor.read_picks();
    let status = actor.status.subscribe();
    actor.publish();
    tokio::spawn(actor.run_loop(messages));
    (requests, status)
}

/// Tell the access policy whether this connector's callers can be allowed
/// anything: only while the box is enrolled.
fn register(
    access: &AccessPolicy,
    manifest: &ConnectorManifest,
    settings: &ConnectorSettings,
) -> Result<(), String> {
    let not_current = settings.enrolment.is_none().then(|| {
        format!(
            "{} is not enrolled, so nobody can call through it",
            manifest.display_name
        )
    });
    access
        .set_plugin(&manifest.id, not_current)
        .map_err(|error| error.to_string())
}

/// Await a host read unless Pumas is quitting. The owners such a read
/// waits on (the serving status, the library) drain at quit alongside this
/// actor, so a read begun just before quit can wait on them forever; the
/// actor's own stop must not wait behind it. `None` means quitting.
async fn unless_stopping<T>(
    stop: &mut watch::Receiver<bool>,
    read: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        // A dropped supervisor is a stop as well.
        _ = stop.wait_for(|stopping| *stopping) => None,
        value = read => Some(value),
    }
}

/// A connector-reported JSON value with every string redacted, keeping its
/// shape (objects stay objects).
fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (redact(key), redact_value(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn placeholder_status() -> ConnectorStatus {
    ConnectorStatus::new(ConnectorStatusParts {
        connector_id: String::new(),
        state: ConnectorState::Off {
            missing: Vec::new(),
        },
        install: ConnectorInstall::NotInstalled,
        previous_install: None,
        enrolment: ConnectorEnrolment::NotEnrolled,
        policy: ConnectorPolicyParts {
            notice_version: String::new(),
            notice_accepted: None,
            sharing: false,
            picked_models: Vec::new(),
            picked_cloud_models: Vec::new(),
            allowed_endpoints: Vec::new(),
            endpoints: Vec::new(),
            served_models: Vec::new(),
            models: Vec::new(),
            allow_tools: false,
            vouched_only: false,
            slots: None,
        },
        listener: None,
        in_flight: 0,
        engine: None,
        session: Default::default(),
        totals: Default::default(),
        last_error: None,
        network_notice: None,
        malformed_lines: 0,
        unknown_events: 0,
        reconciled: None,
        models_note: None,
        links: Vec::new(),
    })
}

/// The wire name of a receipt's kind of source.
fn source_kind(source: &str) -> &'static str {
    match source {
        "download" => "download",
        "release" => "release",
        _ => "development",
    }
}

/// A build stage's wire name, such as `detect_tools`.
fn stage_name(stage: BuildStage) -> String {
    serde_json::to_value(stage)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Why the network refused a code, with what the manifest knows about it.
fn refusal(network: &Network, message: &str) -> String {
    let mut hints = network.enroll_hints.iter();
    match hints.find(|known| message.contains(&known.message)) {
        Some(known) => format!("{}. {}", redact(message), known.hint),
        None => redact(message),
    }
}

fn redact(text: &str) -> String {
    crate::public_text::public_reason_within(text, 512)
}

fn jitter() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    f64::from(nanos % 1_000_000) / 1_000_000.0
}

async fn next<T>(receiver: Option<&mut mpsc::UnboundedReceiver<T>>) -> Option<T> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn at(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

impl Actor {
    fn install_dir(&self) -> PathBuf {
        self.dir.join("installs")
    }

    fn instance_dir(&self) -> PathBuf {
        self.dir.join("instance")
    }

    fn pid_file(&self) -> PathBuf {
        self.instance_dir().join("connector.pid")
    }

    fn config_path(&self) -> String {
        self.instance_dir()
            .join("config.json")
            .to_string_lossy()
            .into_owned()
    }

    fn notice_version(&self) -> String {
        notice_version(&self.manifest.connector.network.discloses)
    }

    fn read_install(&mut self) {
        match source_build::installed(&self.install_dir()) {
            Ok(Some(receipt)) => self.installed(receipt),
            Ok(None) => self.install = ConnectorInstall::NotInstalled,
            Err(reason) => {
                self.previous = source_build::previous(&self.install_dir());
                self.install = ConnectorInstall::Failed {
                    stage: "install".into(),
                    reason,
                    source: None,
                    installed_commit: None,
                    installed: None,
                }
            }
        }
    }

    /// The commit of the install that runs, for one that has a commit.
    fn installed_commit(&self) -> Option<String> {
        self.current
            .as_ref()
            .map(|receipt| receipt.commit.clone())
            .filter(|commit| !commit.is_empty())
    }

    /// The install while `stage` runs, with its place among the install's
    /// stages and the program that stays meanwhile.
    fn installing(&self, stage: BuildStage) -> ConnectorInstall {
        let stages = self.install_stages;
        ConnectorInstall::Installing {
            stage: stage_name(stage),
            step: stages
                .iter()
                .position(|listed| *listed == stage)
                .map_or(1, |index| index as u32 + 1),
            steps: stages.len() as u32,
            source: self.install_source.into(),
            installed_commit: self.installed_commit(),
            installed: self.current.as_ref().map(installs::build),
        }
    }

    fn installed(&mut self, receipt: SourceBuildReceipt) {
        self.executable = Some(receipt.executable.clone());
        self.notice = None;
        self.previous = source_build::previous(&self.install_dir());
        self.install = ConnectorInstall::Installed {
            label: installs::label(&receipt),
            source: receipt.source.clone(),
            repo: receipt.repo.clone(),
            git_ref: receipt.git_ref.clone(),
            commit: receipt.commit.clone(),
            go_version: receipt.go_version.clone(),
            sha256: receipt.sha256.clone(),
            built_at: receipt.built_at.clone(),
            version: receipt.version.clone(),
            url: receipt.url.clone(),
        };
        self.current = Some(receipt);
    }

    async fn run_loop(mut self, mut messages: mpsc::UnboundedReceiver<Message>) {
        // The stale-instance scan: a connector a crashed Pumas left running.
        let pid_file = self.pid_file();
        self.reconciled = tokio::task::spawn_blocking(move || {
            connector_process::stop_stale(&pid_file, STALE_GRACE)
        })
        .await
        .ok()
        .flatten();
        let mut served_changes = self.host.served_changes();
        let mut library_changes = self.host.library_changes();
        let mut owner = self.host.owner_activity().subscribe();
        let mut access = self.access.subscribe();
        let mut deleted = self.ledger.subscribe_deleted();
        let mut cloud_changes = self.host.cloud().changes();
        // Whatever changed between the start and this subscription.
        self.retry_import();
        self.read_picks();
        self.carry_over_usage().await;
        self.refresh_served().await;
        self.refresh_library().await;
        self.refresh_cloud().await;
        self.reconcile().await;
        self.refresh_usage().await;
        self.publish();
        loop {
            let event = {
                let draining = matches!(
                    self.run.as_ref().and_then(|run| run.stopping),
                    Some(StopMode::Drain { signalled: false })
                );
                let kill_at = self.run.as_ref().and_then(|run| run.kill_at);
                let cloud_check = self.cloud_check;
                let (run_messages, listener, in_flight, usage) = match self.run.as_mut() {
                    Some(Run {
                        messages,
                        listener,
                        in_flight,
                        usage,
                        ..
                    }) => (
                        Some(messages),
                        Some(&*listener),
                        Some(in_flight),
                        Some(usage),
                    ),
                    None => (None, None, None, None),
                };
                let enrol_messages = self.enrol.as_mut().map(|enrol| &mut enrol.messages);
                let install_messages = self.install_messages.as_mut();
                tokio::select! {
                    message = messages.recv() => Event::Message(message),
                    changed = served_changes.recv() => match changed {
                        Err(broadcast::error::RecvError::Closed) => {
                            served_changes = broadcast::channel(1).1;
                            Event::Served
                        }
                        _ => Event::Served,
                    },
                    changed = library_changes.recv() => {
                        if matches!(changed, Err(broadcast::error::RecvError::Closed)) {
                            library_changes = broadcast::channel(1).1;
                        }
                        Event::Library
                    }
                    Ok(()) = owner.changed() => Event::Owner,
                    Ok(()) = access.changed() => Event::Access,
                    Ok(()) = deleted.changed() => Event::UsageDeleted,
                    () = cloud_changes.next(), if cloud_check.is_some() => Event::Cloud,
                    () = at(cloud_check) => Event::Cloud,
                    message = next(run_messages) => Event::Run(message),
                    message = next(enrol_messages) => Event::Enrol(message),
                    message = next(install_messages) => Event::Install(message),
                    () = at(self.restart_at) => Event::RestartDue,
                    () = at(kill_at) => Event::KillDue,
                    () = async {
                        match listener {
                            Some(listener) if draining => listener.drained().await,
                            _ => std::future::pending().await,
                        }
                    } => Event::Drained,
                    () = async {
                        let changed = match in_flight {
                            Some(in_flight) => in_flight.changed().await.is_ok(),
                            None => false,
                        };
                        if !changed {
                            std::future::pending::<()>().await;
                        }
                    } => Event::InFlight,
                    () = async {
                        let changed = match usage {
                            Some(usage) => usage.changed().await.is_ok(),
                            None => false,
                        };
                        if !changed {
                            std::future::pending::<()>().await;
                        }
                    } => Event::Usage,
                }
            };
            let mut access_changed = false;
            match event {
                Event::Message(None) => {
                    self.stop_everything().await;
                    return;
                }
                Event::Message(Some(Message::Shutdown(done))) => {
                    self.stop_everything().await;
                    self.refresh_usage().await;
                    self.publish();
                    let _ = done.send(());
                    return;
                }
                Event::Message(Some(Message::Request(request))) => {
                    let outcome = self.command(request.command).await;
                    self.refresh_cloud().await;
                    self.reconcile().await;
                    self.refresh_usage().await;
                    let status = self.publish();
                    let outcome = match outcome {
                        Ok(()) => ConnectorCommandOutcome::done(Some(status)),
                        Err(reason) => ConnectorCommandOutcome::refused(reason, Some(status)),
                    };
                    let _ = request.reply.send(outcome);
                    continue;
                }
                Event::Served => self.refresh_served().await,
                Event::Library => self.refresh_library().await,
                // The grants are read again below.
                Event::Access => access_changed = true,
                Event::Cloud => self.refresh_cloud().await,
                Event::Owner => {}
                Event::Run(message) => self.on_run_message(message).await,
                Event::Enrol(message) => self.on_enrol_message(message).await,
                Event::Install(message) => self.on_install_message(message),
                Event::RestartDue => self.restart_at = None,
                Event::KillDue => {
                    if let Some(run) = self.run.as_mut() {
                        run.kill_at = None;
                        run.killed_at_bound = true;
                        run.child.kill();
                    }
                }
                Event::Drained => self.signal_drain(),
                // The published count changes.
                Event::InFlight => {}
                // A call was recorded: it is read below.
                Event::Usage => {}
                Event::UsageDeleted => self.usage.stale = true,
            }
            if self.unsaved {
                if let Err(error) = self.save() {
                    self.errors.still(About::Settings, (None, error, now()));
                }
            }
            self.retry_import();
            if access_changed {
                self.read_picks();
                self.refresh_cloud().await;
            }
            self.reconcile().await;
            self.refresh_usage().await;
            self.publish();
        }
    }

    // ---------------------------------------------------------------- status

    fn blockers(&self, effective: &Effective) -> Vec<ConnectorBlocker> {
        let mut missing = Vec::new();
        match host_variant(&self.manifest.variants) {
            Some(variant) if variant.qualification.is_offered() => {}
            Some(variant) => missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::HostUnsupported,
                variant
                    .reason
                    .clone()
                    .unwrap_or_else(|| format!("variant {} is not qualified", variant.id)),
            )),
            None => missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::HostUnsupported,
                format!(
                    "{} has no variant for this host ({} {})",
                    self.manifest.display_name,
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            )),
        }
        if self.install_messages.is_some() {
            // A launch now would run the build being replaced.
            missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::NotInstalled,
                "an install is running; the connector starts once it finishes",
            ));
        } else if self.executable.is_none() {
            missing.push(
                ConnectorBlocker::new(
                    ConnectorBlockerCode::NotInstalled,
                    format!("{} is not installed", self.manifest.display_name),
                )
                .blocking_enrolment(),
            );
        }
        if !self.notice_accepted() {
            missing.push(
                ConnectorBlocker::new(
                    ConnectorBlockerCode::NoticeNotAccepted,
                    "the privacy notice has not been accepted (or it changed since)",
                )
                .blocking_enrolment(),
            );
        }
        if !self.settings.sharing {
            missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::SharingOff,
                "sharing is off",
            ));
        }
        if self.settings.enrolment.is_none() {
            missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::NotEnrolled,
                "this box is not enrolled",
            ));
        }
        // No served model is not a blocker (owner decision 2026-12-17): the
        // connector runs with an empty list, and the status says why.
        if effective.endpoints.is_empty() {
            // To the connector an empty list would mean no restriction.
            missing.push(
                ConnectorBlocker::new(ConnectorBlockerCode::NoEndpointAllowed, NO_REQUEST_TYPE)
                    .blocking_enrolment(),
            );
        }
        if let Some(held) = &self.held {
            missing.push(ConnectorBlocker::new(
                ConnectorBlockerCode::Held,
                format!("not restarted: {held}; change a setting to try again"),
            ));
        }
        missing
    }

    fn notice_accepted(&self) -> bool {
        self.settings
            .notice
            .as_ref()
            .is_some_and(|notice| notice.version == self.notice_version())
    }

    fn effective(&self) -> Effective {
        policy::effective(&self.manifest, &self.settings, &self.picks, &self.served)
    }

    /// Take over the picks an earlier version kept in the settings, once.
    fn import_picks(&mut self) -> Result<(), String> {
        if !self.imported && !self.unreadable {
            // What stopped the takeover at the start may have stopped this.
            register(&self.access, &self.manifest, &self.settings)?;
            policy::import_picks(&self.access, &self.principal, &self.id, &self.settings)?;
            self.imported = true;
            self.errors.over(About::Access);
        }
        Ok(())
    }

    /// Tell the access policy about the enrolment ([`register`]).
    fn register(&mut self) -> Result<(), String> {
        register(&self.access, &self.manifest, &self.settings)?;
        // A takeover that waits is about the policy as well.
        if self.imported || self.unreadable {
            self.errors.over(About::Access);
        }
        Ok(())
    }

    /// A takeover that could not be saved at the start is tried again, first
    /// when this actor runs and then with each event.
    fn retry_import(&mut self) {
        if !self.imported && self.import_picks().is_ok() {
            self.read_picks();
        }
    }

    /// Read what is shared from the access policy. The endpoints the
    /// connector relays are the ones a model is shared for; the setting
    /// holds them, and says which to use while no model is shared.
    fn read_picks(&mut self) {
        let routable = policy::routable_endpoints(&self.manifest);
        self.picks = policy::picks(&self.access.grants_of(&self.principal), &routable);
        let endpoints: Vec<String> = routable
            .into_iter()
            .filter(|endpoint| {
                self.picks
                    .iter()
                    .any(|pick| pick.endpoints.contains(endpoint))
            })
            .map(|endpoint| endpoint.name().to_owned())
            .collect();
        let mut changed = self.copy_picks();
        // Settings not taken over yet still say what the earlier version
        // allowed.
        if (self.imported || self.unreadable)
            && !self.picks.is_empty()
            && endpoints != self.settings.allowed_endpoints
        {
            self.settings.allowed_endpoints = endpoints;
            changed = true;
        }
        // Only the owner's own change replaces a file that cannot be read.
        if changed && !self.unreadable {
            if let Err(error) = self.save() {
                self.note(About::Settings, error);
            }
        }
    }

    /// Keep a copy of what is shared in the settings, for an earlier version
    /// of Pumas; this one reads the access policy. Whether it changed.
    fn copy_picks(&mut self) -> bool {
        if !self.imported || self.access.snapshot().unavailable.is_some() {
            return false;
        }
        // It would take a cloud model for one of the library.
        let copy = policy::copies(&self.picks, false);
        let changed = copy != self.settings.picked_models;
        self.settings.picked_models = copy;
        changed
    }

    fn publish(&mut self) -> ConnectorStatus {
        let effective = self.effective();
        let is_offered =
            |model: &SharedModel| matches!(self.cloud.get(&model.model_id), Some(Ok(_)));
        let offers_local = effective.shared.iter().any(|model| !model.is_cloud);
        let offers_cloud = effective.shared.iter().any(is_offered);
        let mut state = self.state.clone();
        let mut listener = None;
        let mut in_flight = 0;
        if let Some(run) = &self.run {
            let status = run.listener.status();
            listener = Some(run.listener.url());
            // As when usage was read: a call that left since is not in it yet.
            in_flight = self.usage.in_flight as u64;
            // Cloud models go on: they take nothing from the owner's work here.
            if matches!(state, ConnectorState::Online) && (offers_local || !offers_cloud) {
                if let ListenerState::Paused {
                    reason: PauseReason::OwnerActive,
                } = status.state
                {
                    state = ConnectorState::Paused {
                        reason: ConnectorPauseReason::OwnerActive,
                    };
                }
            }
            if let (ConnectorState::Stopping { .. }, Some(StopMode::Drain { signalled: false })) =
                (&state, run.stopping)
            {
                state = ConnectorState::Stopping {
                    waiting_on: vec![format!(
                        "{} shared call(s) in flight at the listener",
                        status.in_flight
                    )],
                };
            }
        }
        let enrolment = match (&self.enrol, &self.settings.enrolment, &self.enrol_state) {
            (Some(enrol), _, _) => ConnectorEnrolment::Enrolling {
                confirm_code: enrol.confirm.as_ref().map(|(code, _)| code.clone()),
                expires_at: enrol.confirm.as_ref().map(|(_, at)| at.clone()),
            },
            (None, Some(enrolment), _) => ConnectorEnrolment::Enrolled {
                server: enrolment.server.clone(),
                box_name: enrolment.box_name.clone(),
                enrolled_at: enrolment.enrolled_at.clone(),
                token: if self.session_token.is_some() {
                    ConnectorTokenPlace::Session
                } else {
                    ConnectorTokenPlace::Keychain
                },
                token_reason: self
                    .session_token
                    .as_ref()
                    .map(|(_, reason)| reason.clone()),
            },
            (None, None, EnrolState::Failed(code, reason)) => ConnectorEnrolment::Failed {
                code: code.clone(),
                reason: reason.clone(),
            },
            (None, None, EnrolState::None) => ConnectorEnrolment::NotEnrolled,
        };
        let served_ids: Vec<&str> = self
            .served
            .iter()
            .map(|fact| fact.model_id.as_str())
            .collect();
        let status = ConnectorStatus::new(ConnectorStatusParts {
            connector_id: self.id.clone(),
            state,
            install: self.install.clone(),
            previous_install: self.previous.as_ref().map(installs::build),
            enrolment,
            policy: ConnectorPolicyParts {
                notice_version: self.notice_version(),
                notice_accepted: self
                    .settings
                    .notice
                    .as_ref()
                    .map(|notice| (notice.version.clone(), notice.accepted_at.clone())),
                sharing: self.settings.sharing,
                picked_models: self
                    .picks
                    .iter()
                    .filter(|pick| !pick.is_cloud)
                    .map(|pick| {
                        (
                            pick.model_id.clone(),
                            pick.alias.clone(),
                            served_ids.contains(&pick.model_id.as_str()),
                        )
                    })
                    .collect(),
                picked_cloud_models: self
                    .picks
                    .iter()
                    .filter(|pick| pick.is_cloud)
                    .map(|pick| {
                        let offer = self.cloud.get(&pick.model_id);
                        ConnectorPickedCloudModel {
                            model_id: pick.model_id.clone(),
                            alias: pick.alias.clone(),
                            offered: matches!(offer, Some(Ok(_))),
                            refusal: offer.and_then(|offer| offer.as_ref().err().cloned()),
                            most_per_request: offer
                                .and_then(|offer| offer.as_ref().ok()?.most_cost.clone()),
                        }
                    })
                    .collect(),
                allowed_endpoints: self.settings.allowed_endpoints.clone(),
                endpoints: policy::endpoint_eligibility(&self.manifest),
                models: policy::model_eligibility(
                    &self.manifest,
                    &self.settings,
                    &self.library,
                    &self.served,
                ),
                served_models: self
                    .served
                    .iter()
                    .map(|fact| {
                        (
                            fact.model_id.clone(),
                            effective
                                .shared
                                .iter()
                                .find(|shared| {
                                    !shared.is_cloud && shared.served_id == fact.served_id
                                })
                                .map(|shared| shared.alias.clone()),
                            fact.endpoints
                                .iter()
                                .map(|endpoint| endpoint.name().to_owned())
                                .collect(),
                            fact.slots,
                        )
                    })
                    .collect(),
                allow_tools: effective.allow_tools,
                vouched_only: effective.vouched_only,
                // A running connector keeps the slots it was launched with;
                // otherwise the slots the next launch takes.
                slots: match &self.run {
                    Some(run) => run.launched_slots,
                    None => (!effective.shared.is_empty())
                        .then_some(effective.slots)
                        .flatten(),
                },
            },
            listener,
            in_flight,
            engine: self.engine.clone(),
            session: usage_parts(&self.usage.session),
            totals: usage_parts(&self.usage.totals),
            last_error: self.errors.shown(),
            network_notice: self.notice.clone(),
            malformed_lines: self.malformed,
            unknown_events: self.unknown_events,
            reconciled: self.reconciled.clone(),
            models_note: self.models_note(offers_local || offers_cloud),
            links: self.links(),
        });
        self.status.send_replace(status.clone());
        let _ = self.updates.send(status.clone());
        status
    }

    fn links(&self) -> Vec<ConnectorLink> {
        let network = &self.manifest.connector.network;
        let enrolment = self.settings.enrolment.as_ref();
        let server = enrolment.map_or(&network.default_server, |it| &it.server);
        let box_name = enrolment.map(|it| it.box_name.as_str());
        let website = ("Website".to_owned(), network.homepage_on(server));
        let pages = network.links.iter();
        let pages = pages.map(|link| (link.label.clone(), link.on(server, box_name)));
        std::iter::once(website)
            .chain(pages)
            .filter_map(|(label, url)| Some(ConnectorLink { label, url: url? }))
            .collect()
    }

    /// Why nothing is shared though the connector runs, or would not be once
    /// this box is enrolled. Neither keeps it from running or enrolling.
    fn models_note(&self, offers: bool) -> Option<String> {
        if self.settings.enrolment.is_none() {
            return (self.executable.is_some() && self.picks.is_empty()).then(|| {
                "no model is picked: this box can enrol, and shares nothing until you pick one"
                    .to_string()
            });
        }
        if offers || self.run.is_none() {
            return None;
        }
        let reason = if self.picks.is_empty() {
            "sharing runs with no models: no model is picked"
        } else if self.picks.iter().all(|pick| pick.is_cloud) {
            "sharing runs with no models: no picked cloud model can be offered now"
        } else {
            "sharing runs with no models served yet: no picked model is being served by a profile now"
        };
        Some(reason.to_string())
    }

    fn save(&mut self) -> Result<(), String> {
        self.copy_picks();
        let saved = settings::save(&self.dir, &self.settings);
        self.unsaved = saved.is_err();
        self.unreadable &= saved.is_err();
        if saved.is_ok() {
            self.errors.over(About::Settings);
        }
        saved
    }

    fn note(&mut self, about: About, message: String) {
        self.errors.note(about, (None, message, now()));
    }

    /// Names this enrolment in the ledger.
    fn enrolment_scope(&self) -> String {
        let enrolled_at = self.settings.enrolment.as_ref().map(|it| &*it.enrolled_at);
        format!("{}:{}", self.id, enrolled_at.unwrap_or_default())
    }

    fn listener_usage(&self) -> ListenerUsage {
        ListenerUsage {
            ledger: self.ledger.clone(),
            scope: ConnectorScope {
                enrolment: self.enrolment_scope(),
                session: self.session.clone(),
            },
        }
    }

    /// Give the ledger what an earlier version counted in the settings file.
    /// It takes each enrolment's counts once. The file keeps them for that
    /// version and is not counted from again.
    async fn carry_over_usage(&mut self) {
        if self.settings.usage.is_empty() {
            return;
        }
        let usage = self.listener_usage();
        let carried = CarriedOver {
            since: self
                .settings
                .enrolment
                .as_ref()
                .map_or_else(now, |enrolment| enrolment.enrolled_at.clone()),
            start: RequestStart {
                connector: Some(ConnectorScope {
                    session: format!("{}:earlier", usage.scope.enrolment),
                    ..usage.scope.clone()
                }),
                ..RequestStart::new("connector", self.principal.clone())
            },
            calls: earlier_calls(&self.settings.usage),
            usage: [
                (UsageUnit::InputTokens, self.settings.usage.tokens_in),
                (UsageUnit::OutputTokens, self.settings.usage.tokens_out),
            ]
            .into_iter()
            .filter(|(_, tokens)| *tokens > 0)
            .map(|(unit, tokens)| (unit, tokens as f64))
            .collect(),
        };
        match self
            .ledger
            .carry_over(&format!("connector:{}", usage.scope.enrolment), carried)
            .await
        {
            Ok(_) => self.errors.over(About::Usage),
            Err(error) => self.note(About::Usage, error.to_string()),
        }
    }

    /// Ask the ledger for this enrolment's and session's calls, when any was
    /// recorded or deleted since it was last asked. The listener records a
    /// call before it leaves flight, so the calls in flight are read first.
    async fn refresh_usage(&mut self) {
        let mut recorded = self.usage.recorded;
        match &self.run {
            Some(run) => {
                self.usage.in_flight = run.listener.in_flight();
                recorded = (run.launch, *run.listener.watch_usage().borrow());
            }
            None => self.usage.in_flight = 0,
        }
        if !self.usage.stale && recorded == self.usage.recorded {
            return;
        }
        let scope = self.listener_usage().scope;
        let read = async {
            let totals = self.ledger.enrolment_totals(&scope.enrolment).await?;
            let session = self.ledger.session_totals(&scope.session).await?;
            Ok::<_, UsageError>((counted(totals), counted(session)))
        };
        let read = read.await;
        self.usage.recorded = recorded;
        self.usage.stale = read.is_err();
        if let Ok((totals, session)) = read {
            self.usage.totals = totals;
            self.usage.session = session;
        } else if self.ledger.unavailable().is_some() {
            // Nothing is counted, and the usage report says why. What an
            // earlier version had counted for this enrolment can be shown.
            self.usage.totals = self.settings.usage.clone();
        }
    }

    async fn refresh_served(&mut self) {
        let read = self.host.served_models();
        let Some(read) = unless_stopping(&mut self.stop, read).await else {
            return;
        };
        match read {
            Ok(served) => {
                self.served = served;
                self.errors.over(About::Served);
            }
            Err(reason) => {
                let reported = (None, redact(&reason), now());
                self.errors.still(About::Served, reported);
            }
        }
    }

    /// Ask again whether each picked cloud model can be offered.
    async fn refresh_cloud(&mut self) {
        let host = self.host.cloud();
        let ids: Vec<String> = (self.picks.iter())
            .filter(|pick| pick.is_cloud)
            .map(|pick| pick.model_id.clone())
            .collect();
        self.cloud_check = (!ids.is_empty()).then(|| Instant::now() + CLOUD_CHECK);
        self.cloud.retain(|id, _| ids.contains(id));
        for id in ids {
            let offer = host.offer(&self.id, &id);
            let Some(offer) = unless_stopping(&mut self.stop, offer).await else {
                return;
            };
            self.cloud.insert(id, offer);
        }
    }

    /// Why the owner cannot start to share one of `models`, if so. One that
    /// is shared already stays, whatever it lacks: it is only not offered.
    async fn cloud_refusal(
        &mut self,
        models: &[PickedModel],
        endpoints: Option<&[String]>,
    ) -> Option<String> {
        let endpoints = endpoints.unwrap_or(&self.settings.allowed_endpoints);
        let chats = (endpoints.iter()).any(|name| name == ConnectorEndpoint::Chat.name());
        for model in models {
            let is_shared = |pick: &Pick| pick.is_cloud && pick.model_id == model.model_id;
            if self.picks.iter().any(is_shared) {
                continue;
            }
            if !chats {
                return Some(
                    "cloud models are shared for chat only, so allow chat requests first".into(),
                );
            }
            let refusal = self.host.cloud().cannot_start(&self.id, &model.model_id);
            match unless_stopping(&mut self.stop, refusal).await {
                None => return Some("Pumas is shutting down".into()),
                Some(Some(refusal)) => {
                    return Some(format!(
                        "{} cannot be shared: {}",
                        model.model_id, refusal.reason
                    ))
                }
                Some(None) => {}
            }
        }
        None
    }

    /// Re-read the library's models (start and library changes only).
    async fn refresh_library(&mut self) {
        let read = self.host.library_models();
        let Some(read) = unless_stopping(&mut self.stop, read).await else {
            return;
        };
        match read {
            Ok(library) => {
                self.library = library;
                self.errors.over(About::Library);
            }
            Err(reason) => self.note(About::Library, redact(&reason)),
        }
    }

    // -------------------------------------------------------------- commands

    async fn command(&mut self, command: Command) -> Result<(), String> {
        if self.shutting_down {
            return Err("Pumas is shutting down".into());
        }
        // A command is a policy change: the status shows what follows it.
        self.keep_stopped = false;
        match command {
            Command::Install { version, source } => self.start_install(version, source),
            Command::RestoreInstall => self.restore_install(),
            Command::StartEnrollment {
                invite_code,
                server,
            } => self.start_enrolment(invite_code, server).await,
            Command::CancelEnrollment => match self.enrol.as_mut() {
                Some(enrol) if enrol.kept => Err(
                    "this box is enrolled already; remove the enrolment once the connector has ended"
                        .into(),
                ),
                Some(enrol) => {
                    enrol.cancelled = true;
                    enrol.child.kill();
                    Ok(())
                }
                None => Err("no enrolment is running".into()),
            },
            Command::AcceptNotice { version } => {
                let current = self.notice_version();
                if version != current {
                    return Err(format!(
                        "the notice shown was version {version}, and the current notice is {current}; show the current notice and accept that"
                    ));
                }
                self.settings.notice = Some(NoticeAcceptance {
                    version,
                    accepted_at: now(),
                });
                self.held = None;
                self.save()
            }
            Command::SetSharing { enabled, abort } => {
                if enabled && !self.notice_accepted() {
                    return Err(
                        "sharing needs the privacy notice accepted first (accept_connector_notice)"
                            .into(),
                    );
                }
                self.settings.sharing = enabled;
                self.held = None;
                self.failures = 0;
                self.restart_at = None;
                self.save()?;
                if !enabled {
                    self.stop(if abort {
                        StopMode::Abort
                    } else {
                        StopMode::Drain { signalled: false }
                    });
                }
                Ok(())
            }
            Command::SetPolicy(params) => self.set_policy(*params).await,
            Command::RemoveEnrollment => self.remove_enrolment().await,
        }
    }

    async fn set_policy(&mut self, params: SetConnectorPolicyParams) -> Result<(), String> {
        let picks = params
            .picked_models
            .as_deref()
            .map(|picks| policy::validate_picks(picks, false, &[]))
            .transpose()?;
        let cloud = params
            .picked_cloud_models
            .as_deref()
            .map(|named| {
                let beside = match &picks {
                    Some(library) => library.clone(),
                    None => policy::copies(&self.picks, false),
                };
                policy::validate_picks(named, true, &beside)
            })
            .transpose()?;
        let endpoints = params
            .allowed_endpoints
            .as_deref()
            .map(|names| policy::validate_endpoints(&self.manifest, names))
            .transpose()?;
        let controls = &self.manifest.connector.controls;
        if params.allow_tools.is_some() && controls.allow_tools.is_none() {
            return Err(format!(
                "{} has no tool-call control",
                self.manifest.display_name
            ));
        }
        if params.vouched_only.is_some() && controls.vouched_only.is_none() {
            return Err(format!(
                "{} has no vouched-only control",
                self.manifest.display_name
            ));
        }
        if let Some(models) = &cloud {
            if let Some(reason) = self.cloud_refusal(models, endpoints.as_deref()).await {
                return Err(reason);
            }
        }
        if picks.is_some() || cloud.is_some() || endpoints.is_some() {
            if !self.imported {
                let shown = self.picks.clone();
                self.import_picks()?;
                self.read_picks();
                if picks.is_some() && self.picks != shown {
                    return Err(
                        "Pumas has only now taken over the models that an earlier version shared, so nothing was changed; look at the list and choose again"
                            .into(),
                    );
                }
            }
            let routable = policy::routable_endpoints(&self.manifest);
            self.access
                .replace_model_grants(&self.principal, |now| {
                    policy::grants(
                        &self.principal,
                        &policy::picks(now, &routable),
                        policy::Picked {
                            library: picks,
                            cloud,
                        },
                        endpoints.as_deref(),
                        &self.settings.allowed_endpoints,
                    )
                })
                .map_err(|error| error.to_string())?;
        }
        if let Some(endpoints) = endpoints {
            self.settings.allowed_endpoints = endpoints;
        }
        if let Some(allow) = params.allow_tools {
            self.settings.controls.allow_tools = Some(allow);
        }
        if let Some(vouched) = params.vouched_only {
            self.settings.controls.vouched_only = Some(vouched);
        }
        self.read_picks();
        self.held = None;
        self.save()
    }

    /// Refuse while the installed program is in use or being replaced.
    fn install_can_change(&self) -> Result<(), String> {
        if self.install_messages.is_some() {
            return Err("an install is already running".into());
        }
        if self.run.is_some() || self.enrol.is_some() {
            return Err("stop sharing and any enrolment before installing a new build".into());
        }
        Ok(())
    }

    fn start_install(
        &mut self,
        version: Option<String>,
        source: Option<String>,
    ) -> Result<(), String> {
        self.install_can_change()?;
        let choice = installs::choose(&self.manifest, source.as_deref())?;
        if let Some(version) = &version {
            let refused = |why: String| {
                Err(format!(
                    "{} {why}, so {version} cannot be chosen",
                    self.manifest.display_name
                ))
            };
            match &choice.installer {
                Installer::Release(_) => {}
                Installer::Build(spec) => {
                    return refused(format!(
                        "is built from the newest {} here and has no versions",
                        spec.git_ref
                    ))
                }
                Installer::Download(spec) => {
                    return refused(format!(
                        "comes from {}, which offers only its newest version",
                        spec.host()
                    ))
                }
            }
        }
        let install_root = self.install_dir();
        let scratch = self.dir.join("build-scratch");
        let (sender, receiver) = mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stages = sender.clone();
        let progress = move |stage| {
            let _ = stages.send(InstallMessage::Stage(stage));
        };
        let flag = cancel.clone();
        let (kind, listed) = (choice.installer.kind(), choice.installer.stages());
        match choice.installer {
            Installer::Release(spec) => {
                let github = self.github.clone().ok_or_else(|| {
                    "Pumas could not open its GitHub client, so releases cannot be installed"
                        .to_owned()
                })?;
                tokio::spawn(async move {
                    let result = release_binary::install(
                        &github,
                        &spec,
                        version.as_deref(),
                        &install_root,
                        &scratch,
                        &flag,
                        progress,
                    )
                    .await;
                    let _ = sender.send(InstallMessage::Done(Box::new(result)));
                });
            }
            #[cfg_attr(not(test), allow(unused_mut))]
            Installer::Download(mut spec) => {
                #[cfg(test)]
                if let Some(site) = &self.download_site {
                    spec.base = site.clone();
                }
                tokio::spawn(async move {
                    let result =
                        direct::install(&spec, &install_root, &scratch, &flag, progress).await;
                    let _ = sender.send(InstallMessage::Done(Box::new(result)));
                });
            }
            Installer::Build(spec) => {
                let tools = self.tools.clone();
                tokio::task::spawn_blocking(move || {
                    let result = source_build::build_and_install(
                        &spec,
                        &tools,
                        &install_root,
                        &scratch,
                        &flag,
                        progress,
                    );
                    let _ = sender.send(InstallMessage::Done(Box::new(result)));
                });
            }
        }
        self.install_began(kind, listed, receiver, cancel);
        Ok(())
    }

    /// Go back to the install the current one replaced.
    fn restore_install(&mut self) -> Result<(), String> {
        self.install_can_change()?;
        let previous = self
            .previous
            .as_ref()
            .ok_or("there is no earlier install to go back to")?;
        let kind = source_kind(&previous.source);
        let install_root = self.install_dir();
        let version_args = self.manifest.release.version_args.clone();
        let (sender, receiver) = mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        // It checks and starts the earlier program, which takes a moment.
        tokio::task::spawn_blocking(move || {
            let result = source_build::restore_previous(&install_root, &version_args, &cancelled)
                .map_err(|reason| source_build::SourceBuildError {
                    stage: BuildStage::Install,
                    reason,
                });
            let _ = sender.send(InstallMessage::Done(Box::new(result)));
        });
        self.install_began(kind, &[BuildStage::Install], receiver, cancel);
        Ok(())
    }

    fn install_began(
        &mut self,
        kind: &'static str,
        stages: &'static [BuildStage],
        messages: mpsc::UnboundedReceiver<InstallMessage>,
        cancel: Arc<AtomicBool>,
    ) {
        self.install_source = kind;
        self.install_stages = stages;
        self.install_messages = Some(messages);
        self.install_cancel = Some(cancel);
        self.install = self.installing(stages[0]);
    }

    fn on_install_message(&mut self, message: Option<InstallMessage>) {
        let failure = match message {
            Some(InstallMessage::Stage(stage)) => {
                self.install = self.installing(stage);
                return;
            }
            Some(InstallMessage::Done(done)) => match *done {
                Ok(receipt) => {
                    self.install_messages = None;
                    self.install_cancel = None;
                    self.held = None;
                    self.installed(receipt);
                    return;
                }
                Err(error) => error,
            },
            None => source_build::SourceBuildError {
                stage: BuildStage::Install,
                reason: "the install task ended without a result".into(),
            },
        };
        self.install_messages = None;
        self.install_cancel = None;
        // After a failed install the one before it, if any, still runs.
        if let Ok(Some(receipt)) = source_build::installed(&self.install_dir()) {
            self.installed(receipt);
        }
        self.install = ConnectorInstall::Failed {
            stage: stage_name(failure.stage),
            reason: redact(&failure.reason),
            source: Some(self.install_source.into()),
            installed_commit: self.installed_commit(),
            installed: self.current.as_ref().map(installs::build),
        };
    }

    // ------------------------------------------------------------- enrolment

    async fn start_enrolment(
        &mut self,
        invite_code: String,
        server: Option<String>,
    ) -> Result<(), String> {
        if self.enrol.is_some() {
            return Err("an enrolment is already running; cancel it first".into());
        }
        if let Some(enrolment) = &self.settings.enrolment {
            return Err(format!(
                "this box is already enrolled as {} on {}; remove that enrolment first",
                enrolment.box_name, enrolment.server
            ));
        }
        if self.run.is_some() {
            return Err("the connector is still stopping; try again when it has stopped".into());
        }
        let Some(executable) = self.executable.clone() else {
            return Err(format!(
                "{} is not installed (install_connector)",
                self.manifest.display_name
            ));
        };
        if !self.notice_accepted() {
            return Err(
                "enrolment needs the privacy notice accepted first (accept_connector_notice)"
                    .into(),
            );
        }
        let network = &self.manifest.connector.network;
        let chosen = server.map(|server| server.trim().to_owned());
        let chosen = chosen.filter(|server| !server.is_empty());
        let entered = enrol_code::read(network, &invite_code, chosen.as_deref())
            .map_err(|refused| refused.reason)?;
        if let (Some(named), None) = (&entered.server, &chosen) {
            return Err(format!(
                "nothing was sent: this command enrols with {named}, not {}. If that is right, enrol again (start_connector_enrollment with that server)",
                network.default_server
            ));
        }
        let server = chosen.unwrap_or_else(|| network.default_server.clone());
        // Using an enrolment code consumes it, so the store is checked first.
        let store = self.secrets.clone();
        let store_status = store
            .blocking(|store| store.status(SecretKind::ConnectorToken))
            .await
            .map_err(|error| error.to_string())?;
        if let SecretStoreStatus::Unavailable { reason } = store_status {
            return Err(reason);
        }
        let effective = self.effective();
        if effective.endpoints.is_empty() {
            return Err(format!(
                "{NO_REQUEST_TYPE} (set_connector_policy with allowed_endpoints)"
            ));
        }
        let key = generate_ephemeral_key();
        let listener = self.open_listener(&effective, key.clone()).await?;
        let template = self
            .manifest
            .connector
            .commands
            .get(CommandName::Enroll)
            .clone();
        let (models, endpoints) = policy::list_values(&effective);
        let mut args = render(
            &template.args,
            &TemplateValues {
                engine_url: Some(listener.url()),
                config_path: Some(self.config_path()),
                server_url: Some(server.clone()),
                invite_code: Some(entered.code),
                shared_models: Some(models),
                allowed_endpoints: Some(endpoints),
                concurrency: effective.slots,
                fd: None,
            },
        )?;
        let (secret_args, pipes) = policy::secret_delivery(
            &self.manifest,
            &template,
            &self.per_launch_secrets(&key, None),
        )?;
        args.extend(secret_args);
        std::fs::create_dir_all(self.instance_dir())
            .map_err(|error| format!("the instance directory cannot be created: {error}"))?;
        let (child, messages) = child::start(ChildSpec {
            label: self.id.to_string(),
            log_stderr: false,
            program: executable,
            args,
            working_dir: self.instance_dir(),
            secrets: pipes,
        });
        self.enrol_state = EnrolState::None;
        self.errors.over(About::Enrolment);
        self.state = ConnectorState::Starting;
        self.enrol = Some(Enrol {
            listener,
            child,
            messages,
            server,
            confirm: None,
            token: None,
            error: None,
            cancelled: false,
            kept: false,
        });
        Ok(())
    }

    fn per_launch_secrets(&self, key: &Secret, token: Option<&Secret>) -> BTreeMap<&str, Secret> {
        let mut values = BTreeMap::new();
        for secret in &self.manifest.connector.secrets {
            match secret.persistence {
                SecretPersistence::PerLaunch => {
                    values.insert(secret.id.as_str(), key.clone());
                }
                _ => {
                    if let Some(token) = token {
                        values.insert(secret.id.as_str(), token.clone());
                    }
                }
            }
        }
        values
    }

    async fn on_enrol_message(&mut self, message: Option<ChildMessage>) {
        let Some(enrol) = self.enrol.as_mut() else {
            return;
        };
        let line = match message {
            Some(ChildMessage::Spawned { .. } | ChildMessage::SignalFailed { .. }) => return,
            Some(ChildMessage::NotEnded { reason }) => {
                self.errors.still(About::Process, (None, reason, now()));
                enrol.confirm = None;
                self.state = ConnectorState::Stopping {
                    waiting_on: vec![TO_END.into()],
                };
                // The network has used up the code, so the token cannot wait.
                if let Some(token) = enrol.token.take().filter(|_| !enrol.cancelled) {
                    enrol.kept = true;
                    let server = enrol.server.clone();
                    self.keep_enrolment(token, server).await;
                }
                return;
            }
            Some(ChildMessage::StderrTail { line }) => {
                self.stderr_tail = Some(line);
                return;
            }
            Some(ChildMessage::Line(line)) => line,
            Some(ChildMessage::Exited { code, reason }) => {
                // As for a run: an error line the connector wrote explains
                // the exit, not the last status line it logged on standard
                // error.
                let reason = match enrol.error.clone() {
                    Some((code_name, message)) => {
                        self.stderr_tail = None;
                        self.errors
                            .note(About::Enrolment, (code_name, message, now()));
                        reason
                    }
                    None => self.with_stderr_tail(About::Enrolment, code, reason),
                };
                return self.finish_enrolment(code, reason).await;
            }
            None => {
                return self
                    .finish_enrolment(None, Some("the enrolment ended unobserved".into()))
                    .await
            }
        };
        let BoundedLine::Line(bytes) = line else {
            self.malformed += 1;
            self.note(
                About::Enrolment,
                "the connector wrote a line longer than Pumas reads".into(),
            );
            return;
        };
        let connector = &self.manifest.connector;
        let token_secret = connector.secrets.iter().find_map(|secret| {
            secret
                .obtain
                .as_ref()
                .filter(|obtain| obtain.command == CommandName::Enroll)
        });
        match LineDecoder::new(connector).decode(&bytes, true) {
            DecodedLine::Result { result_type, line } => {
                if let Some(confirm) = connector
                    .results
                    .confirm
                    .as_ref()
                    .filter(|confirm| confirm.result_type == result_type)
                {
                    let code = line
                        .pointer(&confirm.code)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let expires = line
                        .pointer(&confirm.expires_at)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    enrol.confirm = Some((code.to_owned(), expires.to_owned()));
                    self.state = ConnectorState::AwaitingConfirmation {
                        confirm_code: code.to_owned(),
                        expires_at: expires.to_owned(),
                    };
                } else if let Some(obtain) =
                    token_secret.filter(|obtain| obtain.result_type == result_type)
                {
                    if let Some(token) = line.pointer(&obtain.field).and_then(Value::as_str) {
                        // The box and server of an enrolment are read from
                        // the same result line.
                        enrol.token = Some((
                            Secret::new(token),
                            line.pointer("/box")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            line.pointer("/server")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        ));
                    }
                }
            }
            DecodedLine::Event(record) if record.event == ConnectorEvent::Error => {
                enrol.error = Some((
                    record.code.clone(),
                    refusal(
                        &self.manifest.connector.network,
                        record.message.as_deref().unwrap_or("the enrolment failed"),
                    ),
                ));
            }
            DecodedLine::Event(_) | DecodedLine::Unknown { .. } => {}
            DecodedLine::UnsupportedVersion { found, supported } => {
                enrol.error = Some((
                    None,
                    format!("the connector speaks protocol version {found}, and this Pumas supports {supported:?}"),
                ));
                enrol.child.kill();
            }
            DecodedLine::Malformed { reason } => {
                self.malformed += 1;
                self.note(About::Enrolment, redact(&reason));
            }
        }
    }

    async fn finish_enrolment(&mut self, code: Option<i32>, reason: Option<String>) {
        let Some(enrol) = self.enrol.take() else {
            return;
        };
        let _ = enrol.listener.shutdown().await;
        self.errors.over(About::Process);
        self.state = ConnectorState::Off {
            missing: Vec::new(),
        };
        if enrol.kept {
            // Its end may have noted once more what is past.
            self.errors.over(About::Enrolment);
            return;
        }
        if enrol.cancelled {
            self.enrol_state = EnrolState::Failed(None, "the enrolment was cancelled".into());
            return;
        }
        let Some(token) = enrol.token else {
            let (code_name, reason) = enrol.error.unwrap_or_else(|| {
                (
                    None,
                    reason.unwrap_or_else(|| match code {
                        Some(code) => {
                            format!("the enrolment ended with exit code {code} and no result")
                        }
                        None => "the enrolment was stopped by a signal".into(),
                    }),
                )
            });
            self.enrol_state = EnrolState::Failed(code_name, reason);
            return;
        };
        self.keep_enrolment(token, enrol.server).await;
    }

    /// Keep the token the network gave this box, and the enrolment. `asked`
    /// is the server the enrolment was started with.
    async fn keep_enrolment(
        &mut self,
        (token, box_name, server): (Secret, Option<String>, Option<String>),
        asked: String,
    ) {
        let server = server.unwrap_or(asked);
        let origin = url::Url::parse(&server)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or(server.clone());
        let Some(box_name) = box_name else {
            self.enrol_state = EnrolState::Failed(
                None,
                "the connector's enrolled line names no box; the token was not kept".into(),
            );
            return;
        };
        let account = match connector_token_account(&self.id, &origin, &box_name) {
            Ok(account) => account,
            Err(refusal) => {
                self.enrol_state = EnrolState::Failed(None, refusal.reason().to_owned());
                return;
            }
        };
        let store_account = account.clone();
        let stored = token.clone();
        let kept = self
            .secrets
            .blocking(move |store| {
                store
                    .store(SecretKind::ConnectorToken, &store_account, &stored)
                    .map_err(|refusal| refusal.into_reason())?;
                match store.load(SecretKind::ConnectorToken, &store_account) {
                    Ok(Some(read)) if read.expose() == stored.expose() => Ok(()),
                    Ok(_) => Err("the keychain did not return the token it was given".to_string()),
                    Err(refusal) => Err(refusal.into_reason()),
                }
            })
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
        if kept.is_ok() {
            self.errors.over(About::Token);
        }
        if let Err(reason) = kept {
            self.session_token = Some((
                token,
                format!(
                    "the keychain could not keep the box token ({reason}); sharing works until Pumas stops, and a new enrolment code is needed after that"
                ),
            ));
        }
        self.settings.enrolment = Some(Enrolment {
            server: origin,
            box_name,
            account,
            enrolled_at: now(),
        });
        self.settings.usage = Default::default();
        self.usage.stale = true;
        self.enrol_state = EnrolState::None;
        // What the connector wrote on its way to this enrolment is past too.
        self.errors.over(About::Enrolment);
        self.held = None;
        if let Err(reason) = self.register() {
            self.note(About::Access, reason);
        }
        if let Err(reason) = self.save() {
            self.note(About::Settings, reason);
        }
    }

    async fn remove_enrolment(&mut self) -> Result<(), String> {
        if self.enrol.is_some() {
            return Err("an enrolment is running; cancel it first".into());
        }
        if self.run.is_some() {
            return Err("sharing is running; turn it off and let it stop first".into());
        }
        let Some(enrolment) = self.settings.enrolment.clone() else {
            self.enrol_state = EnrolState::None;
            return Err("this box is not enrolled".into());
        };
        let account = enrolment.account.clone();
        self.secrets
            .blocking(move |store| {
                store
                    .delete(SecretKind::ConnectorToken, &account)
                    .map_err(|refusal| refusal.into_reason())
            })
            .await
            .map_err(|error| error.to_string())??;
        let _ = std::fs::remove_dir_all(self.instance_dir());
        self.session_token = None;
        self.settings.enrolment = None;
        self.notice = None;
        // What was wrong with the token or the connection went with it.
        self.errors.over(About::Token);
        self.errors.over(About::Connection);
        self.register()?;
        self.settings.usage = Default::default();
        self.session = new_session(&self.id);
        self.usage.stale = true;
        self.enrol_state = EnrolState::None;
        self.held = None;
        self.save()
    }

    // -------------------------------------------------------------- sharing

    async fn open_listener(
        &self,
        effective: &Effective,
        key: Secret,
    ) -> Result<ConnectorListenerHandle, String> {
        let deps = self.host.listener_deps()?;
        ConnectorListener::open(
            listener_config(&self.id, effective, key),
            deps,
            self.listener_usage(),
        )
        .await
        .map_err(|error| error.reason().to_owned())
    }

    async fn reconcile(&mut self) {
        if self.shutting_down || self.enrol.is_some() {
            return;
        }
        let effective = self.effective();
        let blockers = self.blockers(&effective);
        let Some(run) = self.run.as_mut() else {
            if blockers.is_empty() {
                if self.restart_at.is_none() {
                    self.launch(effective).await;
                }
            } else if self.held.is_none() {
                self.restart_at = None;
                if !self.keep_stopped {
                    self.state = ConnectorState::Off { missing: blockers };
                }
            }
            return;
        };
        if run.stopping.is_some() {
            return;
        }
        if !blockers.is_empty() {
            self.stop(StopMode::Drain { signalled: false });
            return;
        }
        if run.effective.launch_key() != effective.launch_key() {
            run.relaunch = true;
            self.stop(StopMode::Drain { signalled: false });
            return;
        }
        if run.effective.shared != effective.shared || run.effective.unserved != effective.unserved
        {
            // The connector polls the listener's model list (Community
            // Tokens ADR 0030), so updating the listener is the whole change.
            let config = listener_config(&self.id, &effective, run.key.clone());
            match run.listener.update(config) {
                Ok(()) => {
                    run.effective = effective;
                    self.errors.over(About::Models);
                }
                Err(error) => self.note(About::Models, error.reason().to_owned()),
            }
        }
    }

    fn token(&self) -> Option<Secret> {
        self.session_token.as_ref().map(|(token, _)| token.clone())
    }

    async fn launch(&mut self, effective: Effective) {
        self.keep_stopped = false;
        let (Some(executable), Some(enrolment)) =
            (self.executable.clone(), self.settings.enrolment.clone())
        else {
            return;
        };
        let token = match self.token() {
            Some(token) => token,
            None => {
                let account = enrolment.account.clone();
                let loaded = self
                    .secrets
                    .blocking(move |store| store.load(SecretKind::ConnectorToken, &account))
                    .await;
                match loaded {
                    Ok(Ok(Some(token))) => {
                        self.errors.over(About::Token);
                        token
                    }
                    Ok(Ok(None)) => {
                        return self.hold_failed(
                            About::Token,
                            "the box token is not in the keychain; remove the enrolment and enrol again with a new enrolment code".into(),
                        )
                    }
                    Ok(Err(refusal)) => return self.hold_failed(About::Token, refusal.into_reason()),
                    Err(error) => return self.hold_failed(About::Token, error.to_string()),
                }
            }
        };
        let key = generate_ephemeral_key();
        let listener = match self.open_listener(&effective, key.clone()).await {
            Ok(listener) => listener,
            Err(reason) => return self.schedule_restart(Some(reason)),
        };
        // It lists the models of now.
        self.errors.over(About::Models);
        let template = self
            .manifest
            .connector
            .commands
            .get(CommandName::Configure)
            .clone();
        let spawned = (|| {
            let (models, endpoints) = policy::list_values(&effective);
            let mut args = render(
                &template.args,
                &TemplateValues {
                    engine_url: Some(listener.url()),
                    config_path: Some(self.config_path()),
                    server_url: Some(enrolment.server.clone()),
                    invite_code: None,
                    shared_models: Some(models),
                    allowed_endpoints: Some(endpoints),
                    concurrency: effective.slots,
                    fd: None,
                },
            )?;
            let (secret_args, pipes) = policy::secret_delivery(
                &self.manifest,
                &template,
                &self.per_launch_secrets(&key, Some(&token)),
            )?;
            args.extend(secret_args);
            std::fs::create_dir_all(self.instance_dir())
                .map_err(|error| format!("the instance directory cannot be created: {error}"))?;
            Ok::<_, String>(child::start(ChildSpec {
                label: self.id.to_string(),
                log_stderr: true,
                program: executable,
                args,
                working_dir: self.instance_dir(),
                secrets: pipes,
            }))
        })();
        let (child, messages) = match spawned {
            Ok(started) => started,
            Err(reason) => {
                let _ = listener.shutdown().await;
                return self.hold_failed(About::Connection, reason);
            }
        };
        self.state = ConnectorState::Starting;
        self.notice = None;
        let effective_slots = effective.slots;
        self.run = Some(Run {
            phase: Phase::Configuring { token },
            in_flight: listener.watch_in_flight(),
            launch: self.usage.recorded.0 + 1,
            usage: listener.watch_usage(),
            listener,
            key,
            effective,
            child,
            messages,
            pid: None,
            stopping: None,
            stop_failure: None,
            relaunch: false,
            aborted_in_flight: 0,
            launched_slots: effective_slots,
            kill_at: None,
            killed_at_bound: false,
            configured: false,
            last_stopped: None,
            reported_error: None,
        });
    }

    /// Start `run` once `configure` succeeded.
    fn start_run(&mut self) -> Result<(), String> {
        let executable = self
            .executable
            .clone()
            .ok_or("the connector is not installed")?;
        let config_path = self.config_path();
        let instance_dir = self.instance_dir();
        let run = self.run.as_mut().ok_or("no launch is in progress")?;
        let Phase::Configuring { token } = &run.phase else {
            return Err("run started twice".into());
        };
        let token = token.clone();
        let template = self
            .manifest
            .connector
            .commands
            .get(CommandName::Run)
            .clone();
        let (models, endpoints) = policy::list_values(&run.effective);
        let mut args = render(
            &template.args,
            &TemplateValues {
                engine_url: None,
                config_path: Some(config_path),
                server_url: None,
                invite_code: None,
                shared_models: Some(models),
                allowed_endpoints: Some(endpoints),
                concurrency: run.effective.slots,
                fd: None,
            },
        )?;
        run.launched_slots = run.effective.slots;
        let mut values = BTreeMap::new();
        for secret in &self.manifest.connector.secrets {
            values.insert(
                secret.id.as_str(),
                match secret.persistence {
                    SecretPersistence::PerLaunch => run.key.clone(),
                    _ => token.clone(),
                },
            );
        }
        let (secret_args, pipes) = policy::secret_delivery(&self.manifest, &template, &values)?;
        args.extend(secret_args);
        args.extend(policy::run_extra_args(&self.manifest, &run.effective)?);
        let (child, messages) = child::start(ChildSpec {
            label: self.id.to_string(),
            log_stderr: true,
            program: executable,
            args,
            working_dir: instance_dir,
            secrets: pipes,
        });
        run.child = child;
        run.messages = messages;
        run.phase = Phase::Running;
        run.pid = None;
        Ok(())
    }

    fn hold_failed(&mut self, about: About, reason: String) {
        let reason = redact(&reason);
        self.held = Some(reason.clone());
        self.note(about, reason.clone());
        self.state = ConnectorState::Failed {
            reason,
            token_refused: false,
        };
    }

    /// Restart after a delay. `reason`, when given, is the last error; the
    /// state shows the last error as why it restarts.
    fn schedule_restart(&mut self, reason: Option<String>) {
        if let Some(reason) = reason {
            self.note(About::Connection, redact(&reason));
        }
        let delay = restart_delay(self.failures, jitter());
        self.failures = self.failures.saturating_add(1);
        self.restart_at = Some(Instant::now() + delay);
        self.state = ConnectorState::Reconnecting {
            retry_in_ms: Some(delay.as_millis() as u64),
            reason: self
                .errors
                .about(About::Connection)
                .map(|(_, message, _)| message.clone()),
            token_refused: false,
        };
    }

    fn stop(&mut self, mode: StopMode) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        if matches!(run.phase, Phase::Configuring { .. }) {
            run.stopping = Some(StopMode::Abort);
            run.child.kill();
            return;
        }
        run.listener.close_admission();
        // A new launch only changes the connector's arguments. Any other stop
        // is the end of sharing, also for the calls that cost money.
        if !run.relaunch || !self.settings.sharing {
            run.listener.end_cloud_calls();
        }
        match mode {
            StopMode::Drain { .. } => {
                if run.stopping.is_none() {
                    run.stopping = Some(StopMode::Drain { signalled: false });
                    self.state = ConnectorState::Stopping {
                        waiting_on: Vec::new(),
                    };
                }
            }
            StopMode::Abort => {
                run.stopping = Some(StopMode::Abort);
                run.aborted_in_flight = run.listener.in_flight();
                match policy::stop_delivery(&self.manifest.connector.stop.abort, cfg!(windows)) {
                    StopDelivery::Signal(signal) => run.child.signal(signal),
                    StopDelivery::Kill => run.child.kill(),
                }
                run.kill_at = Some(Instant::now() + STOP_GRACE);
                self.state = ConnectorState::Stopping {
                    waiting_on: vec!["the connector to exit".into()],
                };
            }
        }
    }

    /// Every shared call in flight ended: send the drain signal (the
    /// console event on Windows), and kill the tree if it has not exited
    /// within [`STOP_GRACE`].
    fn signal_drain(&mut self) {
        let delivery = policy::stop_delivery(&self.manifest.connector.stop.drain, cfg!(windows));
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.stopping = Some(StopMode::Drain { signalled: true });
        match delivery {
            StopDelivery::Signal(signal) if matches!(run.phase, Phase::Running) => {
                run.child.signal(signal);
                run.kill_at = Some(Instant::now() + STOP_GRACE);
            }
            _ => run.child.kill(),
        }
        self.state = ConnectorState::Stopping {
            waiting_on: vec!["the connector to exit".into()],
        };
    }

    async fn on_run_message(&mut self, message: Option<ChildMessage>) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        match message {
            Some(ChildMessage::StderrTail { line }) => {
                self.stderr_tail = Some(line);
            }
            Some(ChildMessage::SignalFailed { reason }) => {
                self.note(
                    About::Process,
                    format!("the connector could not be signalled, so it is killed if it has not exited when the stop bound passes: {reason}"),
                );
                let _ = self.publish();
            }
            Some(ChildMessage::NotEnded { reason }) => {
                // It may have been its own exit that left a process behind.
                // A `configure` that did its work goes on to share through
                // the same listener once it has ended.
                if run.stopping.is_some() || matches!(run.phase, Phase::Running) {
                    run.listener.close_admission();
                    self.state = ConnectorState::Stopping {
                        waiting_on: vec![TO_END.into()],
                    };
                }
                self.errors.still(About::Process, (None, reason, now()));
            }
            Some(ChildMessage::Spawned { pid }) => {
                run.pid = Some(pid);
                if matches!(run.phase, Phase::Running) {
                    let pid_file = self.pid_file();
                    match connector_process::record_process(&pid_file, pid) {
                        // The process a signal failed for is gone, too.
                        Ok(_) => self.errors.over(About::Process),
                        Err(error) => self.note(
                            About::Process,
                            format!(
                                "the connector's identity record could not be written: {error}"
                            ),
                        ),
                    }
                }
            }
            Some(ChildMessage::Line(BoundedLine::TooLong { bytes })) => {
                self.malformed += 1;
                self.note(
                    About::Output,
                    format!("the connector wrote a {bytes}-byte line, longer than Pumas reads"),
                );
            }
            Some(ChildMessage::Line(BoundedLine::Line(bytes))) => {
                let configuring = matches!(run.phase, Phase::Configuring { .. });
                let decoded =
                    LineDecoder::new(&self.manifest.connector).decode(&bytes, configuring);
                self.on_line(decoded);
            }
            Some(ChildMessage::Exited { code, reason }) => self.on_exit(code, reason).await,
            None => {
                self.on_exit(None, Some("the connector ended unobserved".into()))
                    .await
            }
        }
    }

    fn on_line(&mut self, decoded: DecodedLine) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        match decoded {
            DecodedLine::Result { result_type, .. } => {
                if result_type == "configured" {
                    run.configured = true;
                }
            }
            // Recorded as unknown, not an error: a newer connector may add
            // types (ADR 0017 section 5).
            DecodedLine::Unknown { source_type } => {
                self.unknown_events += 1;
                tracing::debug!(
                    connector = %self.id,
                    "the connector reported an event type this Pumas does not map: {}",
                    redact(&source_type)
                );
            }
            DecodedLine::Malformed { reason } => {
                self.malformed += 1;
                self.note(About::Output, redact(&reason));
            }
            DecodedLine::UnsupportedVersion { found, supported } => {
                let reason = format!(
                    "the connector speaks event protocol version {found}, and this Pumas supports {supported:?}; it was stopped"
                );
                run.stop_failure = Some(reason);
                self.stop(StopMode::Abort);
            }
            DecodedLine::Event(record) => self.on_event(*record),
        }
    }

    fn on_event(&mut self, record: EventRecord) {
        let scope = self.listener_usage().scope;
        let Some(run) = self.run.as_mut() else {
            return;
        };
        let stopping = run.stopping.is_some();
        match record.event {
            ConnectorEvent::Starting if !stopping => self.state = ConnectorState::Starting,
            ConnectorEvent::Online if !stopping => {
                self.failures = 0;
                self.errors.over(About::Connection);
                self.state = ConnectorState::Online;
            }
            ConnectorEvent::Reconnecting if !stopping => {
                self.state = ConnectorState::Reconnecting {
                    retry_in_ms: record.retry_in_ms,
                    reason: if record.token_refused {
                        Some(TOKEN_REFUSED.to_owned())
                    } else {
                        record.reason.as_deref().map(redact)
                    },
                    token_refused: record.token_refused,
                };
            }
            ConnectorEvent::EngineDetected => {
                self.errors.over(About::Engine);
                self.engine = Some(ConnectorEngine {
                    engine: record
                        .engine
                        .as_ref()
                        .map(|engine| match redact_value(engine) {
                            Value::Object(fields) => fields,
                            other => serde_json::Map::from_iter([("name".to_owned(), other)]),
                        }),
                    capabilities: record.capabilities.clone(),
                });
            }
            ConnectorEvent::EngineLost => {
                self.errors.note(
                    About::Engine,
                    (
                        Some("engine_lost".into()),
                        "the connector could not reach the listener".into(),
                        now(),
                    ),
                );
            }
            ConnectorEvent::Call => {
                if record.outcome.as_deref() == Some("refused") {
                    let endpoint = record
                        .endpoint
                        .map_or(UNKNOWN_ENDPOINT, |endpoint| endpoint.as_str());
                    let refused = self.ledger.begin(RequestStart {
                        connector: Some(scope),
                        ..RequestStart::new("connector", self.principal.clone())
                    });
                    refused.set_operation(operation_of(endpoint));
                    refused.finish(Outcome::Refused, Some(REFUSED_BY_CONNECTOR));
                    self.usage.stale = true;
                }
            }
            ConnectorEvent::Stopping if !stopping => {
                self.state = ConnectorState::Stopping {
                    waiting_on: vec!["the connector's own drain".into()],
                };
            }
            ConnectorEvent::Stopped => {
                run.last_stopped = record
                    .reason
                    .map(|reason| (redact(&reason), record.terminal_reason));
            }
            ConnectorEvent::Error => {
                let reported = (
                    record.code,
                    redact(
                        record
                            .message
                            .as_deref()
                            .unwrap_or("the connector reported an error"),
                    ),
                    now(),
                );
                run.reported_error = Some(reported.clone());
                // The listed codes are why it could not start or connect.
                let results = &self.manifest.connector.results;
                let listed = reported.0.as_ref().is_some_and(|code| {
                    results.terminal.contains(code) || results.retry.contains(code)
                });
                let about = if listed {
                    About::Connection
                } else {
                    About::Output
                };
                self.errors.note(about, reported);
            }
            ConnectorEvent::Notice => {
                if let Some(message) = record.message.filter(|text| !text.trim().is_empty()) {
                    self.notice = Some(ConnectorNetworkNotice {
                        code: record.code.map(|code| redact(&code)),
                        message: redact(&message),
                        about_update: record.about_update,
                        time: now(),
                    });
                }
            }
            _ => {}
        }
    }

    async fn on_exit(&mut self, code: Option<i32>, reason: Option<String>) {
        // An error line the connector wrote explains its exit. With JSON
        // events that line is on standard output, so the last standard-error
        // line is whatever it logged before (a call, say) and must not
        // replace it.
        let reported = self.run.as_ref().and_then(|run| run.reported_error.clone());
        let reason = if reported.is_some() {
            self.stderr_tail = None;
            reason
        } else {
            self.with_stderr_tail(About::Connection, code, reason)
        };
        let Some(mut run) = self.run.take() else {
            return;
        };
        if matches!(run.phase, Phase::Configuring { .. })
            && run.stopping.is_none()
            && code == Some(0)
            && run.configured
        {
            self.run = Some(run);
            if let Err(error) = self.start_run() {
                let run = self.run.take();
                if let Some(run) = run {
                    let _ = run.listener.shutdown().await;
                }
                self.hold_failed(About::Connection, error);
            }
            return;
        }
        // Its last calls are read below, and nothing more is recorded after
        // it stops.
        self.usage.stale = true;
        let _ = run.listener.shutdown().await;
        connector_process::forget_process(&self.pid_file());
        self.errors.over(About::Process);
        let results = &self.manifest.connector.results;
        let reported_code = reported.as_ref().and_then(|(code, _, _)| code.as_ref());
        let error_terminal = reported_code.is_some_and(|code| results.terminal.contains(code));
        let token_refused = reported_code.is_some_and(|code| results.token_refused.contains(code));
        if let Some(failure) = run.stop_failure.take() {
            self.hold_failed(About::Connection, failure);
        } else if let Some(mode) = run.stopping {
            let (reason, complete) = match mode {
                StopMode::Abort => ("aborted".to_string(), run.aborted_in_flight == 0),
                // Pumas stopped it: whatever it wrote last, it did not drain.
                StopMode::Drain { .. } if run.killed_at_bound => {
                    ("killed_at_stop_bound".to_string(), false)
                }
                StopMode::Drain { .. } => match run.last_stopped.clone() {
                    Some((reason, _)) => {
                        let complete = code == Some(0);
                        (reason, complete)
                    }
                    None => ("drained".to_string(), code == Some(0)),
                },
            };
            self.state = ConnectorState::Stopped { reason, complete };
            self.keep_stopped = !run.relaunch;
            if run.relaunch {
                self.state = ConnectorState::Starting;
            }
        } else if let Some((reason, true)) = run.last_stopped.clone() {
            self.held = Some(format!("the connector stopped with {reason}"));
            self.state = ConnectorState::Stopped {
                reason,
                complete: true,
            };
        } else if let Some((code_name, message, time)) = reported.clone().filter(|_| error_terminal)
        {
            if token_refused {
                // The owner's action, not the connector's own commands.
                self.hold_failed(About::Connection, TOKEN_REFUSED.to_owned());
                if let ConnectorState::Failed { token_refused, .. } = &mut self.state {
                    *token_refused = true;
                }
            } else {
                let reason = format!("{}: {message}", code_name.as_deref().unwrap_or_default());
                self.hold_failed(About::Connection, reason);
            }
            // The error keeps the code and words the connector gave it.
            self.errors
                .note(About::Connection, (code_name, message, time));
        } else if let Some(reported) = reported {
            // A retryable error stays shown, and says why, while the
            // restart waits.
            // It ended the run, whatever its code, so it is not about the
            // output. A line Pumas could not read is still that.
            if self.errors.about(About::Output) == Some(&reported) {
                self.errors.over(About::Output);
            }
            self.errors.note(About::Connection, reported);
            self.schedule_restart(None);
        } else {
            self.schedule_restart(Some(reason.unwrap_or_else(|| match code {
                Some(code) => format!("the connector exited with code {code}"),
                None => "the connector was ended by a signal".into(),
            })));
        }
    }

    /// For a non-zero exit, put the process's last standard-error line in
    /// the error `about` it and in the exit reason.
    fn with_stderr_tail(
        &mut self,
        about: About,
        code: Option<i32>,
        reason: Option<String>,
    ) -> Option<String> {
        let Some(tail) = self.stderr_tail.take() else {
            return reason;
        };
        if code == Some(0) {
            return reason;
        }
        let exited = match code {
            Some(code) => format!("the connector exited with code {code}"),
            None => "the connector was ended by a signal".into(),
        };
        let message = format!("{}: {tail}", reason.unwrap_or(exited));
        self.note(about, message.clone());
        Some(message)
    }

    /// Quit: drain the connector's shared calls (no deadline, as the
    /// generation lifetime sets none), send the drain, kill the tree if it
    /// has not exited within [`STOP_GRACE`], and end any enrolment.
    async fn stop_everything(&mut self) {
        self.shutting_down = true;
        self.restart_at = None;
        if let Some(cancel) = self.install_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        if let Some(enrol) = self.enrol.as_mut() {
            enrol.child.kill();
        }
        while let Some(enrol) = self.enrol.as_mut() {
            match enrol.messages.recv().await {
                // What cannot be ended does not hold up the quit.
                Some(ChildMessage::NotEnded { reason }) => {
                    tracing::warn!(connector = %self.id, "{reason}");
                }
                Some(ChildMessage::Exited { .. }) | None => {}
                // The token may be among its last lines.
                other => {
                    self.on_enrol_message(other).await;
                    continue;
                }
            }
            // The quit ends an attempt. One that has its token succeeded, and
            // its code is used up.
            if let Some(enrol) = self.enrol.as_mut() {
                enrol.cancelled |= enrol.token.is_none();
            }
            self.finish_enrolment(None, None).await;
        }
        self.stop(StopMode::Drain { signalled: false });
        while let Some(run) = self.run.as_mut() {
            let draining = matches!(run.stopping, Some(StopMode::Drain { signalled: false }));
            if draining {
                run.listener.drained().await;
                self.signal_drain();
                continue;
            }
            let kill_at = run.kill_at;
            let message = tokio::select! {
                message = run.messages.recv() => message,
                () = at(kill_at) => {
                    run.kill_at = None;
                    run.killed_at_bound = true;
                    run.child.kill();
                    continue;
                }
            };
            match message {
                Some(ChildMessage::Exited { code, reason }) => self.on_exit(code, reason).await,
                None => self.on_exit(None, None).await,
                Some(ChildMessage::NotEnded { reason }) => {
                    // It does not hold up the quit. The system ends it with
                    // Pumas, or the next start does: its record is kept.
                    tracing::warn!(connector = %self.id, "{reason}");
                    if let Some(run) = self.run.take() {
                        let _ = run.listener.shutdown().await;
                    }
                }
                Some(other) => self.on_run_message(Some(other)).await,
            }
            // A relaunch or a configure that finished starts nothing now.
            if let Some(run) = self.run.as_mut() {
                if run.stopping.is_none() {
                    self.stop(StopMode::Abort);
                }
            }
        }
    }
}

/// What a connector's listener serves for `effective`.
fn listener_config(id: &str, effective: &Effective, key: Secret) -> ConnectorListenerConfig {
    ConnectorListenerConfig {
        connector_id: id.to_owned(),
        key,
        shared_models: effective.shared.clone(),
        unserved_aliases: effective.unserved.clone(),
        endpoints: effective.endpoints.clone(),
        allow_tools: effective.allow_tools,
        cloud_calls: effective.cloud_calls,
    }
}

/// What the ledger last said, and when it has to be asked again.
#[derive(Default)]
struct UsageShown {
    session: settings::UsageTotals,
    totals: settings::UsageTotals,
    in_flight: usize,
    /// The launch, and how many calls its listener had recorded.
    recorded: (u64, u64),
    stale: bool,
}

/// A name no other session of the connector has.
fn new_session(connector_id: &str) -> String {
    format!("{connector_id}:{}", now())
}

/// What the ledger calls an endpoint Pumas does not know. A connector names
/// it, so it could be any text.
const UNKNOWN_ENDPOINT: &str = "unknown";

/// The ledger's name for what an endpoint does.
fn operation_of(endpoint: &str) -> String {
    ConnectorEndpoint::ALL
        .into_iter()
        .find(|known| known.name() == endpoint)
        .map_or_else(
            || UNKNOWN_ENDPOINT.to_owned(),
            |known| crate::handlers::capability_name(known.capability()),
        )
}

fn endpoint_of(operation: &str) -> String {
    ConnectorEndpoint::ALL
        .into_iter()
        .map(|known| known.name())
        .find(|name| operation_of(name) == operation)
        .unwrap_or(operation)
        .to_owned()
}

/// An earlier version's counters, in the ledger's words.
fn earlier_calls(usage: &settings::UsageTotals) -> Vec<(String, Outcome, Option<String>, u64)> {
    let calls = usage.calls.iter().map(|(key, count)| {
        let (endpoint, outcome) = key.split_once(':').unwrap_or((key, "failed"));
        let (outcome, code) = match outcome {
            "completed" => (Outcome::Completed, None),
            "cancelled" => (Outcome::Cancelled, None),
            "refused" => (Outcome::Refused, None),
            BUSY_CODE => (Outcome::Refused, Some(BUSY_CODE.to_owned())),
            _ => (Outcome::Failed, None),
        };
        (operation_of(endpoint), outcome, code, *count)
    });
    let refused = usage.refused_by_connector.iter().map(|(endpoint, count)| {
        let code = Some(REFUSED_BY_CONNECTOR.to_owned());
        (operation_of(endpoint), Outcome::Refused, code, *count)
    });
    calls.chain(refused).collect()
}

/// The ledger's counts, in the words of a connector's status.
fn counted(totals: ConnectorTotals) -> settings::UsageTotals {
    let tokens = |unit| totals.usage.get(&unit).map_or(0, |amount| *amount as u64);
    let mut counted = settings::UsageTotals {
        tokens_in: tokens(UsageUnit::InputTokens),
        tokens_out: tokens(UsageUnit::OutputTokens),
        ..Default::default()
    };
    for call in totals.calls {
        let endpoint = endpoint_of(&call.operation);
        let outcome = match (call.outcome, call.code.as_deref()) {
            (Outcome::Refused, Some(REFUSED_BY_CONNECTOR)) => {
                *counted.refused_by_connector.entry(endpoint).or_default() += call.count;
                continue;
            }
            (Outcome::Refused, Some(BUSY_CODE)) => BUSY_CODE,
            // A connector's status keeps its words: `refused` is said by the
            // listener itself, any error of the pipeline is `failed`, and so
            // is a result that is not known.
            (Outcome::Refused, Some(code)) if !LISTENER_REFUSALS.contains(&code) => {
                Outcome::Failed.as_str()
            }
            (Outcome::Cancelled, Some(_)) | (Outcome::Unknown, _) => Outcome::Failed.as_str(),
            (outcome, _) => outcome.as_str(),
        };
        *counted
            .calls
            .entry(format!("{endpoint}:{outcome}"))
            .or_default() += call.count;
    }
    counted
}

fn usage_parts(usage: &settings::UsageTotals) -> ConnectorUsageParts {
    ConnectorUsageParts {
        calls: usage
            .calls
            .iter()
            .map(|(key, count)| {
                let (endpoint, outcome) = key.split_once(':').unwrap_or((key, "unknown"));
                (endpoint.to_owned(), outcome.to_owned(), *count)
            })
            .collect(),
        refused_by_connector: usage
            .refused_by_connector
            .iter()
            .map(|(endpoint, count)| (endpoint.clone(), *count))
            .collect(),
        tokens_in: usage.tokens_in,
        tokens_out: usage.tokens_out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumas_library::usage::ConnectorCount;

    #[test]
    fn a_status_counts_calls_in_the_words_it_always_had() {
        let call = |operation: &str, outcome, code: Option<&str>| ConnectorCount {
            operation: operation.into(),
            outcome,
            code: code.map(str::to_owned),
            count: 1,
        };
        let chat = operation_of("chat");
        let calls = vec![
            call(&chat, Outcome::Completed, None),
            call(&chat, Outcome::Cancelled, None),
            call(&chat, Outcome::Refused, None),
            call(&chat, Outcome::Refused, Some("model_not_shared")),
            call(&chat, Outcome::Refused, Some(BUSY_CODE)),
            // Errors of the pipeline, and results nobody knows.
            call(&chat, Outcome::Refused, Some("endpoint_unavailable")),
            call(&chat, Outcome::Failed, Some("http_500")),
            call(&chat, Outcome::Cancelled, Some("http_502")),
            call(&chat, Outcome::Unknown, None),
            call(&chat, Outcome::Refused, Some(REFUSED_BY_CONNECTOR)),
        ];
        let counted = counted(ConnectorTotals {
            calls,
            usage: Default::default(),
        });
        let words = [
            ("chat:busy", 1),
            ("chat:cancelled", 1),
            ("chat:completed", 1),
            ("chat:failed", 4),
            ("chat:refused", 2),
        ];
        assert_eq!(
            counted.calls,
            words.map(|(name, count)| (name.to_owned(), count)).into()
        );
        assert_eq!(counted.refused_by_connector, [("chat".into(), 1)].into());
    }

    #[test]
    fn a_name_from_a_connector_is_not_an_operation() {
        let earlier = settings::UsageTotals {
            refused_by_connector: [("/some text of a caller".to_owned(), 2)].into(),
            ..Default::default()
        };
        assert_eq!(earlier_calls(&earlier)[0].0, "unknown");
    }
}
