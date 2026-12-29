//! The supervisor against a fake ct-agent (`tests/fixtures/fake-ct-agent.sh`)
//! with the shipped Community Tokens manifest and an in-memory secret store:
//! enrolment, sharing, events, the live model list (the listener's
//! `/v1/models`, which the connector polls), stop, restart, and a focused
//! test for each refusal.

use super::*;
use crate::connector_listener::{
    cloud::fake::FakeCloud, CloudSharing, ConnectorEndpoint, ConnectorListenerDeps,
    ConnectorServingPath, OwnerActivity,
};
use crate::contract::{ConnectorModelPick, ConnectorStatus};
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use futures::future::BoxFuture;
use pumas_library::access::{
    AccessPolicy, Grant, GrantRequest, ModelRef, ModelSelector, OperationName, Principal,
};
use pumas_library::secret_store::{MemorySecrets, SecretKind};
use pumas_library::usage::{Outcome, UsageFilter, UsageLedger, UsageReportQuery};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const CONNECTOR: &str = "community-tokens";
const COMMIT: &str = "e7ce08f94bc1b3be1e319a2e05c90dae972a8365";

/// Serves nothing; a call waits while a test holds `hold`.
struct NoServing {
    hold: Arc<tokio::sync::Mutex<()>>,
    /// What the host serves now, as the serving path lists it live.
    served: Arc<Mutex<Vec<ServedModelFact>>>,
}

impl ConnectorServingPath for NoServing {
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<Value>, String>> {
        let served: Vec<Value> = self
            .served
            .lock()
            .unwrap()
            .iter()
            .map(|fact| json!({"id": fact.served_id}))
            .collect();
        Box::pin(async move { Ok(served) })
    }
    fn serve(&self, _request: Request<Body>) -> BoxFuture<'static, Response> {
        let hold = self.hold.clone();
        Box::pin(async move {
            let _held = hold.lock().await;
            Response::new(Body::empty())
        })
    }
    fn runs_beside(&self, _served_id: &str, _shared_running: usize) -> BoxFuture<'static, bool> {
        Box::pin(async { false })
    }
}

struct FakeHost {
    served: Arc<Mutex<Vec<ServedModelFact>>>,
    changes: broadcast::Sender<()>,
    owner: OwnerActivity,
    cloud: FakeCloud,
    /// `(model_id, record metadata)`.
    library: Mutex<Vec<(String, serde_json::Value)>>,
    library_changes: broadcast::Sender<()>,
    /// Held by a test to keep shared calls in flight.
    hold: Arc<tokio::sync::Mutex<()>>,
}

impl FakeHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            served: Arc::new(Mutex::new(vec![served("llm/qwen/qwen3-8b")])),
            changes: broadcast::channel(8).0,
            cloud: FakeCloud::default(),
            library: Mutex::new(vec![
                (
                    "llm/qwen/qwen3-8b".into(),
                    serde_json::json!({"task_type_primary": "text-generation"}),
                ),
                (
                    "llm/meta/llama-3".into(),
                    serde_json::json!({"task_type_primary": "text-generation"}),
                ),
                (
                    "diffusion/flux/flux-2".into(),
                    serde_json::json!({"task_type_primary": "text-to-image"}),
                ),
                (
                    "audio/kokoro/kokoro".into(),
                    serde_json::json!({"task_type_primary": "text-to-speech"}),
                ),
                (
                    "video/ltx/ltx-2".into(),
                    serde_json::json!({"task_type_primary": "text-to-video"}),
                ),
            ]),
            library_changes: broadcast::channel(8).0,
            owner: OwnerActivity::default(),
            hold: Default::default(),
        })
    }

    fn import(&self, model_id: &str, metadata: serde_json::Value) {
        self.library
            .lock()
            .unwrap()
            .push((model_id.into(), metadata));
        let _ = self.library_changes.send(());
    }

    fn serve(&self, models: &[&str]) {
        *self.served.lock().unwrap() = models.iter().map(|id| served(id)).collect();
        let _ = self.changes.send(());
    }
}

fn served(model_id: &str) -> ServedModelFact {
    ServedModelFact {
        model_id: model_id.into(),
        served_id: model_id.into(),
        endpoints: [ConnectorEndpoint::Chat].into(),
        slots: Some(4),
        endpoint: None,
        is_this_pumas: false,
    }
}

impl ConnectorHost for FakeHost {
    fn library_models(
        &self,
    ) -> BoxFuture<'static, Result<Vec<super::host::LibraryModelFact>, String>> {
        let library = self.library.lock().unwrap().clone();
        Box::pin(async move {
            Ok(library
                .into_iter()
                .map(|(model_id, metadata)| super::host::LibraryModelFact {
                    endpoints: super::host::declared_endpoints(&metadata),
                    model_id,
                })
                .collect())
        })
    }
    fn listener_deps(&self) -> Result<ConnectorListenerDeps, String> {
        Ok(ConnectorListenerDeps {
            serving: Arc::new(NoServing {
                hold: self.hold.clone(),
                served: self.served.clone(),
            }),
            owner_activity: self.owner.clone(),
            cloud: Arc::new(self.cloud.clone()),
        })
    }
    fn cloud(&self) -> Arc<dyn CloudSharing> {
        Arc::new(self.cloud.clone())
    }
    fn owner_activity(&self) -> OwnerActivity {
        self.owner.clone()
    }
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<ServedModelFact>, String>> {
        let served = self.served.lock().unwrap().clone();
        Box::pin(async move { Ok(served) })
    }
    fn served_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
    fn library_changes(&self) -> broadcast::Receiver<()> {
        self.library_changes.subscribe()
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    supervisor: ConnectorSupervisor,
    secrets: pumas_library::secret_store::SecretStore,
    memory: Arc<MemorySecrets>,
    host: Arc<FakeHost>,
    access: AccessPolicy,
    usage: UsageLedger,
}

/// Install the fake as if `source_build` had built it.
pub(crate) fn install_fake(connector_dir: &Path) {
    let dir = connector_dir.join("installs").join(COMMIT);
    std::fs::create_dir_all(&dir).unwrap();
    let executable = dir.join("ct-agent");
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/fake-ct-agent.sh"
        ),
        &executable,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let bytes = std::fs::read(&executable).unwrap();
    let sha = {
        use sha2_digest::digest;
        digest(&bytes)
    };
    std::fs::write(
        dir.join("receipt.json"),
        serde_json::to_vec(&json!({
            "source": "development", "repo": "economyofwisdom/communitytokens.org",
            "ref": "main", "commit": COMMIT, "go_version": "go1.27.5",
            "go_mod_go": "1.27.0", "sha256": sha, "built_at": "2026-12-17T00:00:00Z",
            "executable": executable,
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(connector_dir.join("installs").join("current"), COMMIT).unwrap();
}

mod sha2_digest {
    pub(super) fn digest(bytes: &[u8]) -> String {
        // The same SHA-256 the installer records, via the library's helper.
        pumas_library::sha256::Sha256Digest::of(bytes).to_string()
    }
}

fn start(install: bool) -> Harness {
    start_with(install, None)
}

/// [`start`], with `site` in place of the network's download site.
fn start_with(install: bool, site: Option<url::Url>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("connectors");
    if install {
        install_fake(&root.join(CONNECTOR));
    }
    let (secrets, memory) = pumas_library::secret_store::SecretStore::in_memory();
    let host = FakeHost::new();
    let access = open_access(&root, &secrets);
    let usage = open_usage(&root);
    let supervisor = supervise(&root, &secrets, &host, &access, &usage, site);
    Harness {
        _dir: dir,
        dir: root.join(CONNECTOR),
        supervisor,
        secrets,
        memory,
        host,
        access,
        usage,
    }
}

fn policy_file(root: &Path) -> PathBuf {
    root.join("metadata")
        .join(pumas_library::access::POLICY_FILE)
}

fn open_access(root: &Path, secrets: &pumas_library::secret_store::SecretStore) -> AccessPolicy {
    AccessPolicy::open(&root.join("metadata"), secrets.clone())
}

fn open_usage(root: &Path) -> UsageLedger {
    UsageLedger::open(&root.join("usage"))
}

/// Nothing answers here: no test may reach the real download site.
fn no_site() -> Option<url::Url> {
    url::Url::parse("http://127.0.0.1:9/dl/").ok()
}

fn supervise(
    root: &Path,
    secrets: &pumas_library::secret_store::SecretStore,
    host: &Arc<FakeHost>,
    access: &AccessPolicy,
    usage: &UsageLedger,
    site: Option<url::Url>,
) -> ConnectorSupervisor {
    ConnectorSupervisor::start(
        SupervisorConfig {
            connectors_dir: root.to_owned(),
            registry: Arc::new(crate::plugins::registry()),
            secrets: secrets.clone(),
            access: access.clone(),
            usage: usage.clone(),
            tools: HostTools {
                git: None,
                go: None,
                path: Default::default(),
            },
            github: None,
            download_site: site.or_else(no_site),
        },
        host.clone(),
    )
}

impl Harness {
    /// Quit Pumas and start it again on the same settings, keychain and
    /// host, as after a restart.
    async fn restart(&mut self) {
        tokio::time::timeout(Duration::from_secs(30), self.supervisor.shutdown())
            .await
            .expect("the supervisor stops");
        let root = self.dir.parent().unwrap().to_owned();
        self.access = open_access(&root, &self.secrets);
        self.usage = open_usage(&root);
        self.supervisor = supervise(
            &root,
            &self.secrets,
            &self.host,
            &self.access,
            &self.usage,
            None,
        );
    }

    fn instance(&self) -> PathBuf {
        self.dir.join("instance")
    }

    async fn command(&self, command: Command) -> Value {
        serde_json::to_value(self.supervisor.command(CONNECTOR, command).await).unwrap()
    }

    fn status(&self) -> Value {
        serde_json::to_value(self.supervisor.status(CONNECTOR).unwrap()).unwrap()
    }

    async fn wait(&self, what: &str, test: impl Fn(&Value) -> bool) -> Value {
        self.wait_within(what, Duration::from_secs(15), test).await
    }

    async fn wait_within(
        &self,
        what: &str,
        within: Duration,
        test: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let status = self.status();
            if test(&status) {
                return status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}; last status {status:#}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn accept_notice(&self) {
        let version = self.status()["policy"]["notice_version"]
            .as_str()
            .unwrap()
            .to_owned();
        let outcome = self.command(Command::AcceptNotice { version }).await;
        assert_eq!(outcome["success"], true, "{outcome}");
    }

    async fn pick(&self, models: &[&str]) {
        let outcome = self
            .command(Command::SetPolicy(Box::new(SetConnectorPolicyParams {
                connector_id: CONNECTOR.into(),
                picked_models: Some(
                    models
                        .iter()
                        .map(|model| ConnectorModelPick {
                            model_id: (*model).into(),
                            alias: None,
                        })
                        .collect(),
                ),
                picked_cloud_models: None,
                allowed_endpoints: Some(vec!["chat".into()]),
                allow_tools: None,
                vouched_only: None,
            })))
            .await;
        assert_eq!(outcome["success"], true, "{outcome}");
    }

    async fn enrol(&self) {
        let outcome = self
            .command(Command::StartEnrollment {
                invite_code: "INVITE1".into(),
                server: Some("http://127.0.0.1:9".into()),
            })
            .await;
        assert_eq!(outcome["success"], true, "{outcome}");
        self.wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    }

    async fn share(&self) {
        let outcome = self
            .command(Command::SetSharing {
                enabled: true,
                abort: false,
            })
            .await;
        assert_eq!(outcome["success"], true, "{outcome}");
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.instance().join(file)).unwrap_or_default()
    }

    /// The model names the running connector's listener lists, as the
    /// connector's poll of `/v1/models` sees them.
    async fn listed(&self) -> Vec<String> {
        let listener = self.status()["listener"].as_str().unwrap().to_owned();
        let secrets = self.read("run.secrets");
        let key = secrets.lines().nth(1).unwrap().to_owned();
        let list: Value = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{listener}/v1/models"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// A shared chat call for `model` at the running connector's listener:
    /// its status and error code.
    async fn shared_chat(&self, model: &str) -> (u16, Value) {
        self.try_shared_chat(model).await.unwrap()
    }

    /// The same, or why the listener cannot be reached, as while the
    /// connector is relaunched.
    async fn try_shared_chat(&self, model: &str) -> Result<(u16, Value), String> {
        let listener = self.status()["listener"]
            .as_str()
            .ok_or("no listener")?
            .to_owned();
        let secrets = self.read("run.secrets");
        let key = secrets.lines().nth(1).ok_or("no key")?.to_owned();
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{listener}/v1/chat/completions"))
            .bearer_auth(key)
            .json(&json!({"model": model, "messages": []}))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        Ok((status, response.json().await.unwrap_or(Value::Null)))
    }

    /// Wait until the listener lists `models`.
    async fn wait_listed(&self, models: &[&str]) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let listed = self.listed().await;
            if listed == models {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for the listener to list {models:?}; it lists {listed:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Pumas sends a connector only its drain and abort: the fake records
    /// any other signal.
    fn assert_no_unexpected_signal(&self) {
        assert_eq!(self.read("signals.unexpected"), "", "unexpected signal");
    }
}

/// The connectors that act as if the system did not end them, by PID.
static CANNOT_END: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// What `child.rs` ends a process with in these tests.
pub(super) fn end(
    child: &mut pumas_library::platform::managed_child::ManagedChild,
    deadline: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    if CANNOT_END.lock().unwrap().contains(&child.id()) {
        return Err(std::io::Error::other("the system did not end it"));
    }
    child.terminate_and_drain(deadline)
}

fn on_this_host() -> bool {
    cfg!(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn enrols_shares_reports_events_lists_models_live_and_drains() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness
        .pick(&["llm/qwen/qwen3-8b", "llm/other/second"])
        .await;

    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("hold-confirm"), "").unwrap();
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: Some("http://127.0.0.1:9".into()),
        })
        .await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let waiting = harness
        .wait("the confirmation code", |status| {
            status["state"]["state"] == "awaiting_confirmation"
        })
        .await;
    assert_eq!(waiting["state"]["confirm_code"], "ABC-123");
    let enroll_args = harness.read("enroll.args");
    assert!(
        enroll_args.contains("INVITE1\n--server\nhttp://127.0.0.1:9\n--engine\nhttp://127.0.0.1:")
    );
    assert!(enroll_args.contains("--no-save-token\n--json"));
    assert!(enroll_args.contains("--engine-key-fd\n3\n"));
    std::fs::write(harness.instance().join("confirm"), "").unwrap();
    let enrolled = harness
        .wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    assert_eq!(enrolled["enrolment"]["box_name"], "testbox");
    assert_eq!(enrolled["enrolment"]["token"], "keychain");
    let account = "community-tokens:http://127.0.0.1:9:testbox";
    assert_eq!(
        harness
            .memory
            .get(SecretKind::ConnectorToken, account)
            .as_deref(),
        Some("ctt_secret_token")
    );
    let settings = std::fs::read_to_string(harness.dir.join("settings.json")).unwrap();
    assert!(!settings.contains("ctt_secret_token"), "{settings}");

    harness.share().await;
    let online = harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    let listener = online["listener"].as_str().unwrap().to_owned();
    assert_eq!(
        online["policy"]["slots"], 2,
        "the served model's capacity, within the maximum"
    );
    let configure = harness.read("configure.args");
    assert!(
        configure.contains(&format!("--engine\n{listener}\n")),
        "{configure}"
    );
    let run = harness.read("run.args");
    assert!(!run.contains("--engine\n"), "run takes no --engine: {run}");
    for flag in [
        "--token-fd\n3\n",
        "--engine-key-fd\n4\n",
        "--events\njson\n",
        "--vouched-only\n",
        "--slots\n2\n",
        "--allow-endpoints\nchat\n",
    ] {
        assert!(run.contains(flag), "{flag} missing from {run}");
    }
    assert!(!run.contains("--allow-tools"));
    let secrets = harness.read("run.secrets");
    let mut lines = secrets.lines();
    assert_eq!(lines.next(), Some("ctt_secret_token"));
    assert!(lines.next().is_some_and(|key| key.len() >= 32));

    // Events: the refused call is counted, the bad line is counted.
    let counted = harness
        .wait("the connector's refusal and bad line", |status| {
            status["malformed_lines"] == 1
                && status["session"]["refused_by_connector"][0]["endpoint"] == "chat"
        })
        .await;
    assert!(counted["last_error"]["message"].is_string());
    // The enrolment's totals include the running session before its exit
    // persists it: on the first session the two are the same.
    assert_eq!(counted["totals"], counted["session"], "{counted:#}");

    // A served model appears: the listener lists it, with no restart and
    // no signal; the connector's poll picks it up.
    harness.wait_listed(&["qwen3-8b"]).await;
    harness
        .host
        .serve(&["llm/qwen/qwen3-8b", "llm/other/second"]);
    harness.wait_listed(&["qwen3-8b", "second"]).await;
    // Every event the fake writes is one the manifest maps. The engine is
    // an object, and a served model shows the name it is shared under.
    let reloaded = harness
        .wait("the served models", |status| {
            status["engine"]["engine"].is_object()
                && status["policy"]["served_models"]
                    .as_array()
                    .is_some_and(|served| served.len() == 2)
        })
        .await;
    assert_eq!(reloaded["unknown_events"], 0, "{reloaded:#}");
    assert_eq!(
        reloaded["engine"]["engine"]["name"], "Pumas",
        "{reloaded:#}"
    );
    assert!(
        !reloaded["last_error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("event type"),
        "{reloaded:#}"
    );
    let served = reloaded["policy"]["served_models"].as_array().unwrap();
    let shared_as = |model: &str| {
        served
            .iter()
            .find(|entry| entry["model_id"] == model)
            .map(|entry| entry["shared_as"].clone())
    };
    assert_eq!(shared_as("llm/qwen/qwen3-8b"), Some(json!("qwen3-8b")));
    assert_eq!(shared_as("llm/other/second"), Some(json!("second")));
    assert_eq!(harness.read("run.count").trim(), "1");
    assert_eq!(harness.status()["listener"], listener);
    harness.host.serve(&["llm/qwen/qwen3-8b"]);
    harness.wait_listed(&["qwen3-8b"]).await;
    assert_eq!(harness.read("run.count").trim(), "1");
    harness.assert_no_unexpected_signal();

    // Turning sharing off drains and stops.
    let outcome = harness
        .command(Command::SetSharing {
            enabled: false,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], true);
    // The stop's result stays shown (not replaced by `off`) until the
    // next start or policy change.
    let stopped = harness
        .wait("stopped", |status| status["state"]["state"] == "stopped")
        .await;
    assert_eq!(stopped["state"]["complete"], true, "{stopped:#}");
    assert!(stopped["state"]["reason"].is_string(), "{stopped:#}");
    assert!(stopped.get("listener").is_none());
    assert_eq!(
        stopped["totals"]["refused_by_connector"][0]["count"], 1,
        "{stopped:#}"
    );
    assert!(!harness.instance().join("connector.pid").exists());
    // A policy change replaces the stop's result with what now holds.
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness
        .wait("off after a policy change", |status| {
            status["state"]["state"] == "off"
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn already_serving_is_not_restarted() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("already-serving"), "").unwrap();
    harness.share().await;
    let stopped = harness
        .wait("already_serving", |status| {
            status["state"]["state"] == "stopped" && status["state"]["reason"] == "already_serving"
        })
        .await;
    assert_eq!(stopped["state"]["complete"], true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(harness.read("run.count").trim(), "1");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unexpected_exit_is_restarted_with_backoff() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("crash"), "").unwrap();
    harness.share().await;
    let waiting = harness
        .wait("a restart", |status| {
            status["state"]["state"] == "reconnecting" && status["state"]["retry_in_ms"].is_u64()
        })
        .await;
    assert!(waiting["state"]["retry_in_ms"].as_u64().unwrap() <= 1000);
    // The last standard-error line, with the launch's secrets redacted.
    let message = waiting["last_error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("giving up"), "{waiting}");
    assert!(message.contains("[redacted]"), "{message}");
    // The state says why it restarts.
    assert_eq!(
        waiting["state"]["reason"].as_str(),
        Some(message),
        "{waiting}"
    );
    for secret in harness
        .read("run.secrets")
        .lines()
        .filter(|line| !line.is_empty())
    {
        assert!(
            !waiting.to_string().contains(secret),
            "a secret reached the status"
        );
    }
    harness
        .wait("the second run", |_| {
            harness.read("run.count").trim() == "2"
        })
        .await;
}

/// A run that ends with an error line, then a non-zero exit, as ct-agent's
/// JSON events do: the error line explains the exit, not the last line it
/// logged on standard error.
async fn run_error(code: &str) -> (Harness, Value) {
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("run-error"), code).unwrap();
    harness.share().await;
    let ended = harness
        .wait("the run's error", |status| {
            status["last_error"]["code"] == code
                && matches!(
                    status["state"]["state"].as_str(),
                    Some("failed" | "reconnecting")
                )
        })
        .await;
    (harness, ended)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_error_line_is_the_failure_shown() {
    if !on_this_host() {
        return;
    }
    let (harness, failed) = run_error("box_disabled").await;
    assert_eq!(failed["state"]["state"], "failed", "{failed:#}");
    assert_eq!(
        failed["state"]["reason"], "box_disabled: the run ended with box_disabled",
        "{failed:#}"
    );
    assert_eq!(
        failed["last_error"]["message"], "the run ended with box_disabled",
        "{failed:#}"
    );
    // Terminal: no restart.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(harness.read("run.count").trim(), "1");
    assert_eq!(harness.status()["state"]["state"], "failed");
}

/// The network requires a newer connector: starting the same one again
/// cannot help, so it stops and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_connector_too_old_for_the_network_is_not_restarted() {
    if !on_this_host() {
        return;
    }
    let (harness, failed) = run_error("unsupported_version").await;
    assert_eq!(failed["state"]["state"], "failed", "{failed:#}");
    assert_eq!(
        failed["state"]["reason"], "unsupported_version: the run ended with unsupported_version",
        "{failed:#}"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(harness.read("run.count").trim(), "1", "not restarted");
    assert_eq!(harness.status()["state"]["state"], "failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retryable_error_line_stays_shown_while_it_restarts() {
    if !on_this_host() {
        return;
    }
    let (_harness, waiting) = run_error("gateway_unreachable").await;
    assert_eq!(waiting["state"]["state"], "reconnecting", "{waiting:#}");
    assert_eq!(
        waiting["last_error"]["message"], "the run ended with gateway_unreachable",
        "{waiting:#}"
    );
    assert_eq!(
        waiting["state"]["reason"], "the run ended with gateway_unreachable",
        "{waiting:#}"
    );
    assert!(
        waiting["state"].get("token_refused").is_none(),
        "{waiting:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_box_token_fails_with_the_owners_action() {
    if !on_this_host() {
        return;
    }
    let (harness, failed) = run_error("token_refused").await;
    assert_eq!(failed["state"]["state"], "failed", "{failed:#}");
    assert_eq!(failed["state"]["token_refused"], true, "{failed:#}");
    let reason = failed["state"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("no longer accepts this box's token")
            && reason.contains("remove the enrolment and enrol again"),
        "{reason}"
    );
    // The connector's own code and words stay in the last error.
    assert_eq!(failed["last_error"]["code"], "token_refused", "{failed:#}");
    assert_eq!(
        failed["last_error"]["message"], "the run ended with token_refused",
        "{failed:#}"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(harness.read("run.count").trim(), "1", "not restarted");

    // Done as told, that is over. The line it wrote that was no JSON still is
    // one Pumas could not read.
    let outcome = harness.command(Command::RemoveEnrollment).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let error = &harness.status()["last_error"];
    assert!(error["message"].is_string(), "{error}");
    assert!(error.get("code").is_none(), "{error}");
}

/// A run that reports `disconnected` and keeps reconnecting.
async fn disconnected(reason: &str, token_refused: bool) -> Value {
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("disconnect"), reason).unwrap();
    if token_refused {
        std::fs::write(harness.instance().join("disconnect-token"), "").unwrap();
    }
    harness.share().await;
    harness
        .wait("reconnecting", |status| {
            status["state"]["state"] == "reconnecting"
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnecting_carries_the_connectors_reason() {
    if !on_this_host() {
        return;
    }
    let waiting = disconnected("box switched off by the gateway steward", false).await;
    assert_eq!(
        waiting["state"],
        json!({
            "state": "reconnecting",
            "retry_in_ms": 1000,
            "reason": "box switched off by the gateway steward",
        }),
        "{waiting:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnecting_after_a_refused_token_says_to_enrol_again() {
    if !on_this_host() {
        return;
    }
    let waiting = disconnected("the gateway refused the box token", true).await;
    assert_eq!(waiting["state"]["token_refused"], true, "{waiting:#}");
    let reason = waiting["state"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("remove the enrolment and enrol again"),
        "{reason}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unsupported_event_version_stops_with_both_versions() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("bad-version"), "").unwrap();
    harness.share().await;
    let failed = harness
        .wait("failed", |status| status["state"]["state"] == "failed")
        .await;
    let reason = failed["state"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("version 2") && reason.contains("[1]"),
        "{reason}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_enrolment_shows_its_code_and_cancel_stops_it() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("enroll-fail"), "").unwrap();
    harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: None,
        })
        .await;
    let failed = harness
        .wait("the failure", |status| {
            status["enrolment"]["state"] == "failed"
        })
        .await;
    assert_eq!(failed["enrolment"]["code"], "confirm_timeout");
    // The error line explains the failure, not the status line before it.
    let failed = harness
        .wait("the enrolment's error", |status| {
            status["last_error"]["code"] == "confirm_timeout"
        })
        .await;
    assert_eq!(
        failed["last_error"]["message"], "nobody pressed Confirm",
        "{failed:#}"
    );

    std::fs::remove_file(harness.instance().join("enroll-fail")).unwrap();
    std::fs::write(harness.instance().join("hold-confirm"), "").unwrap();
    harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: None,
        })
        .await;
    harness
        .wait("awaiting", |status| {
            status["state"]["state"] == "awaiting_confirmation"
        })
        .await;
    let outcome = harness.command(Command::CancelEnrollment).await;
    assert_eq!(outcome["success"], true);
    let cancelled = harness
        .wait("cancelled", |status| {
            status["enrolment"]["state"] == "failed"
        })
        .await;
    assert!(cancelled["enrolment"]["reason"]
        .as_str()
        .unwrap()
        .contains("cancelled"));
    assert!(harness.memory.services().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn links_lead_to_the_server_this_box_is_enrolled_with() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    let before = harness.status()["links"].clone();
    assert_eq!(
        before,
        json!([
            {"label": "Website", "url": "https://communitytokens.org/"},
            {"label": "Live network", "url": "https://communitytokens.org/dashboard"},
        ])
    );
    harness.enrol().await;
    assert_eq!(
        harness.status()["links"],
        json!([
            {"label": "Website", "url": "http://127.0.0.1:9/"},
            {"label": "Live network", "url": "http://127.0.0.1:9/dashboard"},
            {"label": "This computer", "url": "http://127.0.0.1:9/hero?box=testbox"},
        ])
    );
    let outcome = harness.command(Command::RemoveEnrollment).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    assert_eq!(harness.status()["links"], before);
}

/// Issue #502, as it happened: the gateway refuses a wrong code, a good one
/// enrols, and sharing goes online. The refusal is over from the second
/// attempt on, also after a restart of Pumas.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_code_is_gone_for_good_once_a_good_one_enrols() {
    if !on_this_host() {
        return;
    }
    let mut harness = refused_a_wrong_code().await;
    let mut updates = harness.supervisor.subscribe();
    let seen = tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Ok(status) = updates.recv().await {
            seen.push(serde_json::to_value(status).unwrap());
        }
        seen
    });
    std::fs::write(harness.instance().join("hold-confirm"), "").unwrap();
    enrol_with(&harness, "EXAMPLE2").await;
    harness
        .wait("awaiting", |status| {
            status["state"]["state"] == "awaiting_confirmation"
        })
        .await;
    std::fs::write(harness.instance().join("confirm"), "").unwrap();
    share_until_online(&harness).await;
    assert!(harness.status().get("last_error").is_none());

    harness.restart().await;
    let seen = tokio::time::timeout(Duration::from_secs(30), seen)
        .await
        .expect("the first supervisor is gone")
        .unwrap();
    let first = seen
        .iter()
        .position(|status| status["state"]["state"] == "awaiting_confirmation")
        .expect("the second attempt was seen");
    assert!(
        seen.iter()
            .any(|status| status["state"]["state"] == "online"),
        "{seen:#?}"
    );
    for status in &seen[first..] {
        assert!(status.get("last_error").is_none(), "{status:#}");
    }
    assert!(harness.status().get("last_error").is_none());
    share_until_online(&harness).await;
    let online = harness.status();
    assert!(online.get("last_error").is_none(), "{online:#}");
}

/// The same, but between the two codes the settings can no longer be saved.
/// That is still wrong while the box is online, so it stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_good_code_after_a_refused_one_leaves_an_error_about_something_still_wrong() {
    use std::os::unix::fs::PermissionsExt;
    if !on_this_host() {
        return;
    }
    let harness = refused_a_wrong_code().await;
    let writable = std::fs::metadata(&harness.dir).unwrap().permissions();
    std::fs::set_permissions(&harness.dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    enrol_with(&harness, "EXAMPLE2").await;
    harness
        .wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    let outcome = harness
        .command(Command::SetSharing {
            enabled: true,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], false, "{outcome}");
    let online = harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    let error = &online["last_error"];
    assert_eq!(error["message"], outcome["reason"], "{online:#}");
    assert!(error.get("code").is_none(), "{online:#}");

    // Saving works again, so nothing is left, the refused code included.
    std::fs::set_permissions(&harness.dir, writable).unwrap();
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness
        .wait("the settings saved", |status| {
            status.get("last_error").is_none()
        })
        .await;

    // Nor does getting online end what was wrong just before it, such as a
    // line Pumas cannot read.
    let outcome = harness
        .command(Command::SetSharing {
            enabled: false,
            abort: true,
        })
        .await;
    assert_eq!(outcome["success"], true, "{outcome}");
    harness
        .wait("stopped", |status| status["state"]["state"] == "stopped")
        .await;
    std::fs::write(harness.instance().join("noise-first"), "").unwrap();
    share_until_online(&harness).await;
    let online = harness.status();
    assert!(online["last_error"]["message"].is_string(), "{online:#}");
}

/// A box whose first code the gateway refused, and which takes the next one.
async fn refused_a_wrong_code() -> Harness {
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("quiet"), "").unwrap();
    let refuse = harness.instance().join("enroll-refused");
    std::fs::write(&refuse, "").unwrap();
    enrol_with(&harness, "EXAMPLE1").await;
    let refused = harness
        .wait("the refusal", |status| {
            status["last_error"]["code"] == "gateway_refused"
        })
        .await;
    let reason = refused["last_error"]["message"].as_str().unwrap();
    assert!(
        reason.starts_with("unknown enrollment code. A code works only on the gateway"),
        "{reason}"
    );
    std::fs::remove_file(refuse).unwrap();
    harness
}

async fn enrol_with(harness: &Harness, code: &str) {
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: code.into(),
            server: None,
        })
        .await;
    assert_eq!(outcome["success"], true, "{outcome}");
}

async fn share_until_online(harness: &Harness) {
    harness
        .wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
}

/// Issue #504: the system does not end the connector when Pumas does.
#[tokio::test(flavor = "multi_thread")]
async fn a_connector_that_does_not_end_is_shown_and_ended_again() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("quiet"), "").unwrap();
    let (pid, outcome) = abort_one_that_does_not_end(&harness).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let stopping = harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    assert_eq!(stopping["state"]["state"], "stopping", "{stopping:#}");
    let message = stopping["last_error"]["message"].as_str().unwrap();
    assert!(
        message.contains("could not be ended yet") && message.contains("did not end it"),
        "{message}"
    );

    // It goes on trying, so once the system ends it, that is over.
    CANNOT_END.lock().unwrap().retain(|held| *held != pid);
    let stopped = harness
        .wait("stopped", |status| status["state"]["state"] == "stopped")
        .await;
    assert_eq!(stopped["state"]["reason"], "aborted", "{stopped:#}");
    assert!(stopped.get("last_error").is_none(), "{stopped:#}");
    share_until_online(&harness).await;

    // Nor does one that cannot be ended hold up Pumas when it quits.
    let (pid, _) = abort_one_that_does_not_end(&harness).await;
    tokio::time::timeout(Duration::from_secs(30), harness.supervisor.shutdown())
        .await
        .expect("Pumas quits");
    CANNOT_END.lock().unwrap().retain(|held| *held != pid);
}

/// The PID of the fake's `command`, which the system does not end from now on.
async fn cannot_end(harness: &Harness, command: &str) -> u32 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let pid = loop {
        if let Ok(pid) = harness.read(&format!("{command}.pid")).trim().parse() {
            break pid;
        }
        assert!(tokio::time::Instant::now() < deadline, "no {command}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    CANNOT_END.lock().unwrap().push(pid);
    pid
}

/// The same for the one that enrols. Its token is kept before it has ended,
/// because the network does not accept the code again.
#[tokio::test(flavor = "multi_thread")]
async fn an_enrolment_that_does_not_end_keeps_its_token_and_shows_no_code() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("hold-confirm"), "").unwrap();
    let not_ended = |status: &Value| {
        status["state"]["state"] == "stopping"
            && status["last_error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("could not be ended yet"))
    };

    // Cancelled before anybody confirmed it.
    enrol_with(&harness, "EXAMPLE1").await;
    let pid = cannot_end(&harness, "enroll").await;
    harness
        .wait("the code", |status| {
            status["enrolment"]["confirm_code"] == "ABC-123"
        })
        .await;
    let outcome = harness.command(Command::CancelEnrollment).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let stopping = harness.wait("the reason", not_ended).await;
    assert!(
        stopping["enrolment"]["confirm_code"].is_null(),
        "{stopping:#}"
    );
    CANNOT_END.lock().unwrap().retain(|held| *held != pid);
    let cancelled = harness
        .wait("cancelled", |status| {
            status["enrolment"]["state"] == "failed"
        })
        .await;
    assert!(cancelled.get("last_error").is_none(), "{cancelled:#}");
    assert!(harness.memory.services().is_empty());

    // Confirmed: it is enrolled whatever becomes of the process.
    std::fs::remove_file(harness.instance().join("enroll.pid")).unwrap();
    std::fs::write(harness.instance().join("enroll-complains"), "").unwrap();
    enrol_with(&harness, "EXAMPLE2").await;
    let pid = cannot_end(&harness, "enroll").await;
    std::fs::write(harness.instance().join("confirm"), "").unwrap();
    harness.wait("the reason", not_ended).await;
    harness
        .wait("the token kept", |_| !harness.memory.services().is_empty())
        .await;
    let outcome = harness.command(Command::CancelEnrollment).await;
    assert_eq!(outcome["success"], false, "{outcome}");
    let reason = outcome["reason"].as_str().unwrap();
    assert!(reason.contains("enrolled already"), "{reason}");
    CANNOT_END.lock().unwrap().retain(|held| *held != pid);
    let enrolled = harness
        .wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    assert_eq!(enrolled["enrolment"]["token"], "keychain", "{enrolled:#}");
    assert!(enrolled.get("last_error").is_none(), "{enrolled:#}");
}

/// Pumas quits when the box is enrolled and the program has not exited yet.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_keeps_an_enrolment_that_has_its_token() {
    if !on_this_host() {
        return;
    }
    let mut harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("enroll-stays"), "").unwrap();
    enrol_with(&harness, "EXAMPLE1").await;
    harness
        .wait("the token written", |_| {
            harness.instance().join("enrolled").exists()
        })
        .await;
    harness.restart().await;
    let status = harness.status();
    assert_eq!(status["enrolment"]["state"], "enrolled", "{status:#}");
    assert_eq!(status["enrolment"]["token"], "keychain", "{status:#}");
}

/// The same for the one that configures: sharing goes on once it has ended,
/// and its listener answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_configure_that_ends_late_still_leads_to_sharing_that_answers() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("quiet"), "").unwrap();
    std::fs::write(harness.instance().join("hold-configure"), "").unwrap();
    harness.share().await;
    let pid = cannot_end(&harness, "configure").await;
    std::fs::write(harness.instance().join("configure-go"), "").unwrap();
    harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    CANNOT_END.lock().unwrap().retain(|held| *held != pid);
    let online = harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert!(online.get("last_error").is_none(), "{online:#}");
    let (status, answer) = harness.shared_chat("qwen3-8b").await;
    assert_eq!(status, 200, "{answer}");
}

/// Share, then stop at once a connector that the system does not end.
async fn abort_one_that_does_not_end(harness: &Harness) -> (u32, Value) {
    share_until_online(harness).await;
    let pid = harness.read("connector.pid").trim().parse().unwrap();
    CANNOT_END.lock().unwrap().push(pid);
    let outcome = harness
        .command(Command::SetSharing {
            enabled: false,
            abort: true,
        })
        .await;
    (pid, outcome)
}

/// Being online ends the error of getting there, and says nothing about
/// settings that cannot be saved.
#[tokio::test(flavor = "multi_thread")]
async fn being_online_ends_a_connection_error_and_keeps_a_settings_error() {
    use std::os::unix::fs::PermissionsExt;
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("quiet"), "").unwrap();
    // Every start is refused until the file goes.
    let run_error = harness.instance().join("run-error");
    std::fs::write(&run_error, "gateway_refused").unwrap();
    let writable = std::fs::metadata(&harness.dir).unwrap().permissions();
    std::fs::set_permissions(&harness.dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = harness
        .command(Command::SetSharing {
            enabled: true,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], false, "{outcome}");
    harness
        .wait("the refused start", |status| {
            status["last_error"]["code"] == "gateway_refused"
        })
        .await;
    std::fs::remove_file(&run_error).unwrap();
    let online = harness
        .wait_within("online for good", Duration::from_secs(30), |status| {
            status["state"]["state"] == "online"
                && !status["last_error"].is_null()
                && status["last_error"].get("code").is_none()
        })
        .await;
    let message = online["last_error"]["message"].as_str().unwrap();
    assert_eq!(outcome["reason"], message, "{online:#}");

    // Saving works again, so that is over as well.
    std::fs::set_permissions(&harness.dir, writable).unwrap();
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness
        .wait("the settings saved", |status| {
            status.get("last_error").is_none()
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_failure_after_enrolment_keeps_the_token_for_the_session() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness
        .memory
        .fail_next(pumas_library::secret_store::MemoryOperation::Store);
    harness.enrol().await;
    let status = harness.status();
    assert_eq!(status["enrolment"]["token"], "session");
    assert!(status["enrolment"]["token_reason"]
        .as_str()
        .unwrap()
        .contains("new enrolment code"));
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert!(harness
        .read("run.secrets")
        .starts_with("ctt_secret_token\n"));
}

// ------------------------------------------------------------- refusals

#[tokio::test(flavor = "multi_thread")]
async fn enrolment_is_refused_without_the_notice() {
    let harness = start(true);
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: None,
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"].as_str().unwrap().contains("notice"));
}

/// Issue #502: the network's other code, and a whole command.
#[tokio::test(flavor = "multi_thread")]
async fn enrolment_reads_the_code_out_of_a_command_and_refuses_an_invite_code() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    let enrol = |text: String, server: Option<&str>| {
        harness.command(Command::StartEnrollment {
            invite_code: text,
            server: server.map(Into::into),
        })
    };
    let invite = format!("cti_{}", "a2".repeat(26));
    let outcome = enrol(invite.clone(), None).await;
    assert_eq!(outcome["success"], false);
    let reason = outcome["reason"].as_str().unwrap();
    assert!(reason.starts_with("This is an invite code."), "{reason}");

    // The server of a command is used only once it is given as well.
    let command =
        "curl -fsSL http://127.0.0.1:9/install.sh | CT_SERVER=http://127.0.0.1:9 sh -s -- EXAMPLE1";
    let outcome = enrol(command.into(), None).await;
    assert_eq!(outcome["success"], false);
    let reason = outcome["reason"].as_str().unwrap();
    assert!(
        reason.contains("enrols with http://127.0.0.1:9"),
        "{reason}"
    );
    assert!(!harness.instance().join("enroll.args").exists());

    let outcome = enrol(command.into(), Some("http://127.0.0.1:9")).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let status = harness
        .wait("enrolment", |status| {
            status["enrolment"]["state"] == "enrolled"
        })
        .await;
    let args = harness.read("enroll.args");
    assert!(args.contains("EXAMPLE1"), "{args}");
    assert!(!args.contains("install.sh"), "{args}");
    // Neither code is kept.
    for kept in [status.to_string(), harness.settings().to_string()] {
        assert!(
            !kept.contains("EXAMPLE1") && !kept.contains(&invite),
            "{kept}"
        );
    }
}

/// Issue #502: installed, the notice accepted, one chat model served, and
/// nothing picked or allowed yet.
#[tokio::test(flavor = "multi_thread")]
async fn before_enrolling_the_status_says_that_a_request_type_is_missing() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    let blocking = |status: &Value| -> Vec<Value> {
        let missing = status["state"]["missing"].as_array();
        missing
            .into_iter()
            .flatten()
            .filter(|blocker| blocker["blocks_enrolment"] == true)
            .cloned()
            .collect()
    };
    let status = harness
        .wait("only the request type to be missing", |status| {
            blocking(status).len() == 1
        })
        .await;
    // Nothing is allowed by itself.
    assert_eq!(status["policy"]["allowed_endpoints"], json!([]));
    assert_eq!(status["policy"]["picked_models"], json!([]));
    assert!(!status["policy"]["served_models"]
        .as_array()
        .unwrap()
        .is_empty());
    let reason = "no request type is allowed: turn on at least one under \"Requests\"";
    assert_eq!(
        blocking(&status)[0],
        json!({"code": "no_endpoint_allowed", "reason": reason, "blocks_enrolment": true})
    );
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: Some("http://127.0.0.1:9".into()),
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert_eq!(
        outcome["reason"],
        format!("{reason} (set_connector_policy with allowed_endpoints)")
    );
    assert!(
        !harness.instance().join("enroll.args").exists(),
        "the invite was not used"
    );

    // With one allowed the same code enrols. A model need not be picked, and
    // the status says what follows from that.
    harness.pick(&[]).await;
    let status = harness.status();
    assert_eq!(blocking(&status), Vec::<Value>::new());
    assert_eq!(
        status["shared_models_reason"],
        "no model is picked: this box can enrol, and shares nothing until you pick one"
    );
    harness.enrol().await;
    assert!(harness.status().get("shared_models_reason").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn enrolment_is_refused_before_the_invite_is_used_without_a_keychain() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.memory.set_available(false);
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: None,
        })
        .await;
    assert_eq!(outcome["success"], false);
    // ADR 0016's wording: the store's own refusal reason.
    let (store, memory) = pumas_library::secret_store::SecretStore::in_memory();
    memory.set_available(false);
    let pumas_library::secret_store::SecretStoreStatus::Unavailable { reason: expected } =
        store.status(SecretKind::ConnectorToken)
    else {
        panic!("the store reports unavailable");
    };
    assert_eq!(outcome["reason"], expected);
    assert!(
        !harness.instance().join("enroll.args").exists(),
        "the invite was not used"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn enrolment_refuses_an_unsafe_invite_and_a_disallowed_server() {
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "--config=/etc/passwd".into(),
            server: None,
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"].as_str().unwrap().contains("'-'"));
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "OK".into(),
            server: Some("ftp://example".into()),
        })
        .await;
    assert_eq!(outcome["success"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn enrolment_is_refused_when_not_installed() {
    let harness = start(false);
    harness.accept_notice().await;
    let outcome = harness
        .command(Command::StartEnrollment {
            invite_code: "INVITE1".into(),
            server: None,
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"]
        .as_str()
        .unwrap()
        .contains("not installed"));
}

/// Building from source, which only Linux offers.
fn build_from_source() -> Command {
    Command::Install {
        version: None,
        source: Some("upstream-main".into()),
    }
}

fn install_default() -> Command {
    Command::Install {
        version: None,
        source: None,
    }
}

fn builds_here() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

#[tokio::test(flavor = "multi_thread")]
async fn building_without_git_is_refused_with_its_reason() {
    if !builds_here() {
        return;
    }
    let harness = start(false);
    let outcome = harness.command(build_from_source()).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    assert_eq!(
        outcome["status"]["install"],
        serde_json::json!({"state": "installing", "stage": "detect_tools", "step": 1, "steps": 6,
                           "source": "development"}),
        "the first stage and its place among the build's stages"
    );
    let failed = harness
        .wait("the install failure", |status| {
            status["install"]["state"] == "failed"
        })
        .await;
    assert_eq!(failed["install"]["source"], "development");
    assert!(failed["install"]["reason"]
        .as_str()
        .unwrap()
        .contains("git is not installed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_names_the_build_that_keeps_running() {
    if !builds_here() {
        return;
    }
    let harness = start(true);
    let outcome = harness.command(build_from_source()).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let install = &outcome["status"]["install"];
    assert_eq!(install["installed_commit"], COMMIT);
    // Pumas 0.9 never asked a build for its version.
    let label = format!("{} (main)", &COMMIT[..7]);
    assert_eq!(install["installed"]["label"], label);
    let failed = harness
        .wait("the rebuild failure", |status| {
            status["install"]["state"] == "failed"
        })
        .await;
    assert_eq!(
        failed["install"]["installed_commit"], COMMIT,
        "the earlier build still runs: {failed:#}"
    );
    assert_eq!(failed["install"]["installed"]["source"], "development");
}

/// A loopback download site that offers one version of the fake ct-agent.
struct Site {
    url: url::Url,
    files: Arc<Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Site {
    async fn new() -> Self {
        type Files = Arc<Mutex<std::collections::BTreeMap<String, Vec<u8>>>>;
        let files = Files::default();
        let app = axum::Router::new()
            .route(
                "/dl/{name}",
                axum::routing::get(
                    |axum::extract::Path(name): axum::extract::Path<String>,
                     axum::extract::State(files): axum::extract::State<Files>| async move {
                        let files = files.lock().unwrap();
                        let version = files
                            .get("version")
                            .map(|version| String::from_utf8_lossy(version).into_owned())
                            .unwrap_or_default();
                        match files.get(&name) {
                            Some(body) => Ok(([("X-CT-Agent-Version", version)], body.clone())),
                            None => Err(axum::http::StatusCode::NOT_FOUND),
                        }
                    },
                ),
            )
            .with_state(files.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/dl/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            url: url::Url::parse(&url).unwrap(),
            files,
            server,
        }
    }

    /// Offer the fake ct-agent, answering `version`.
    fn offer(&self, version: &str) {
        let agent = include_str!("../../tests/fixtures/fake-ct-agent.sh")
            .replacen(
                "set -u\n",
                &format!("[ \"$1\" = version ] && {{ echo '{version}'; exit 0; }}\nset -u\n"),
                1,
            )
            .into_bytes();
        let sha = sha2_digest::digest(&agent);
        let sums = ["linux-amd64", "darwin-arm64"]
            .map(|platform| format!("{sha}  ct-agent-{platform}\n"))
            .concat();
        let mut files = self.files.lock().unwrap();
        for platform in ["linux-amd64", "darwin-arm64"] {
            files.insert(format!("ct-agent-{platform}"), agent.clone());
        }
        files.insert("SHA256SUMS".into(), sums.into_bytes());
        files.insert("version".into(), version.as_bytes().to_vec());
    }
}

impl Harness {
    async fn install_ends(&self) -> Value {
        self.wait("the install", |status| {
            status["install"]["state"] != "installing"
        })
        .await
    }

    async fn offered(&self) -> Value {
        serde_json::to_value(self.supervisor.versions(CONNECTOR, false).await).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ready_made_program_installs_updates_when_asked_and_goes_back() {
    if !on_this_host() {
        return;
    }
    let site = Site::new().await;
    site.offer("ct-agent 1 (aaa)");
    // Neither git nor Go is there.
    let harness = start_with(false, Some(site.url.clone()));
    let refused = harness.command(Command::RestoreInstall).await;
    assert_eq!(
        refused["reason"],
        "there is no earlier install to go back to"
    );
    let outcome = harness.command(install_default()).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    assert_eq!(outcome["status"]["install"]["source"], "download");
    assert_eq!(outcome["status"]["install"]["steps"], 3);
    let status = harness.install_ends().await;
    let install = &status["install"];
    assert_eq!(install["state"], "installed", "{status:#}");
    assert_eq!(install["version"], "ct-agent 1 (aaa)");
    assert_eq!(install["label"], "ct-agent 1 (aaa)");
    assert!(install["url"]
        .as_str()
        .unwrap()
        .starts_with(site.url.as_str()));
    assert!(status.get("previous_install").is_none());
    let listing = harness.offered().await;
    assert_eq!(listing["success"], true, "{listing}");
    assert_eq!(listing["offered"]["installed"], true);
    assert_eq!(listing["offered"]["source"], "upstream-download");

    // A newer one is told of, and installed only when asked.
    site.offer("ct-agent 2 (bbb)");
    let listing = harness.offered().await;
    assert_eq!(listing["offered"]["version"], "ct-agent 2 (bbb)");
    assert_eq!(listing["offered"]["installed"], false);
    assert_eq!(harness.status()["install"]["version"], "ct-agent 1 (aaa)");
    harness.command(install_default()).await;
    let status = harness.install_ends().await;
    assert_eq!(status["install"]["version"], "ct-agent 2 (bbb)");
    assert_eq!(status["previous_install"]["label"], "ct-agent 1 (aaa)");

    let outcome = harness.command(Command::RestoreInstall).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let status = harness.install_ends().await;
    assert_eq!(status["install"]["version"], "ct-agent 1 (aaa)");
    assert_eq!(status["previous_install"]["label"], "ct-agent 2 (bbb)");
    assert_eq!(harness.offered().await["offered"]["installed"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_0_9_build_switches_to_the_ready_made_program_with_its_enrolment() {
    if !on_this_host() {
        return;
    }
    let site = Site::new().await;
    site.offer("ct-agent 2 (bbb)");
    let harness = start_from_v0_9_0_with(|_| (), Some(site.url.clone()));
    let before = harness.status();
    assert_eq!(before["install"]["commit"], COMMIT);
    assert_eq!(before["enrolment"]["state"], "enrolled");
    harness.command(install_default()).await;
    let status = harness.install_ends().await;
    assert_eq!(status["install"]["source"], "download", "{status:#}");
    assert_eq!(status["enrolment"], before["enrolment"]);
    assert_eq!(status["previous_install"]["source"], "development");

    // The new program shares with the token the keychain has, and is not
    // replaced while it runs, whatever the network says about an update.
    let said = "ct-agent 3 is available (this box runs 2)";
    std::fs::create_dir_all(harness.instance()).unwrap();
    std::fs::write(harness.instance().join("update-notice"), said).unwrap();
    harness.share().await;
    let told = harness
        .wait("the notice", |status| !status["network_notice"].is_null())
        .await;
    assert_eq!(told["network_notice"]["message"], said);
    assert_eq!(told["network_notice"]["code"], "update_available");
    assert_eq!(told["network_notice"]["about_update"], true);
    assert_eq!(told["install"], status["install"]);
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert!(harness.read("run.secrets").contains("ctt_secret_token"));
    for command in [install_default(), Command::RestoreInstall] {
        let refused = harness.command(command).await;
        assert_eq!(refused["success"], false);
        assert!(refused["reason"].as_str().unwrap().contains("stop sharing"));
    }

    // Stopping keeps it, and another program ends it.
    let sharing = |enabled| Command::SetSharing {
        enabled,
        abort: false,
    };
    harness.command(sharing(false)).await;
    harness
        .wait("the stop", |status| status["state"]["state"] == "stopped")
        .await;
    assert_eq!(harness.status()["network_notice"]["message"], said);
    harness.command(Command::RestoreInstall).await;
    let status = harness.install_ends().await;
    assert!(status.get("network_notice").is_none(), "{status:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_that_cannot_be_read_leaves_the_install_and_says_why() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    let listing = harness.offered().await;
    assert_eq!(listing["success"], false);
    assert!(listing["reason"]
        .as_str()
        .unwrap()
        .contains("SHA256SUMS cannot be read"));
    harness.command(install_default()).await;
    let status = harness.install_ends().await;
    assert_eq!(status["install"]["state"], "failed");
    assert_eq!(status["install"]["source"], "download");
    assert_eq!(status["install"]["installed_commit"], COMMIT);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_install_source_or_version_that_is_not_there_is_refused() {
    if !builds_here() {
        return;
    }
    let harness = start(false);
    for (version, source, reason) in [
        (
            None,
            Some("upstream-release"),
            "its sources are: upstream-download, upstream-main",
        ),
        (
            Some("v1"),
            None,
            "offers only its newest version, so v1 cannot be chosen",
        ),
        (
            Some("v1"),
            Some("upstream-main"),
            "is built from the newest main here and has no versions",
        ),
    ] {
        let outcome = harness
            .command(Command::Install {
                version: version.map(str::to_owned),
                source: source.map(str::to_owned),
            })
            .await;
        assert_eq!(outcome["success"], false, "{outcome}");
        let given = outcome["reason"].as_str().unwrap();
        assert!(given.contains(reason), "{given}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_is_refused_without_the_notice() {
    let harness = start(true);
    let outcome = harness
        .command(Command::SetSharing {
            enabled: true,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"].as_str().unwrap().contains("notice"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_notice_version_is_refused() {
    let harness = start(true);
    let outcome = harness
        .command(Command::AcceptNotice {
            version: "0-old".into(),
        })
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"]
        .as_str()
        .unwrap()
        .contains("current notice"));
}

#[tokio::test(flavor = "multi_thread")]
async fn videos_and_unknown_endpoints_and_duplicate_aliases_are_refused() {
    let harness = start(true);
    for endpoints in [vec!["videos".to_string()], vec!["embeddings".to_string()]] {
        let outcome = harness
            .command(Command::SetPolicy(Box::new(SetConnectorPolicyParams {
                connector_id: CONNECTOR.into(),
                picked_models: None,
                picked_cloud_models: None,
                allowed_endpoints: Some(endpoints),
                allow_tools: None,
                vouched_only: None,
            })))
            .await;
        assert_eq!(outcome["success"], false);
        assert!(outcome["reason"].is_string());
    }
    let outcome = harness
        .command(Command::SetPolicy(Box::new(SetConnectorPolicyParams {
            connector_id: CONNECTOR.into(),
            picked_models: Some(vec![
                ConnectorModelPick {
                    model_id: "a/x".into(),
                    alias: None,
                },
                ConnectorModelPick {
                    model_id: "b/x".into(),
                    alias: None,
                },
            ]),
            picked_cloud_models: None,
            allowed_endpoints: None,
            allow_tools: None,
            vouched_only: None,
        })))
        .await;
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"]
        .as_str()
        .unwrap()
        .contains("more than one"));
}

#[tokio::test(flavor = "multi_thread")]
async fn off_names_every_missing_condition() {
    let harness = start(false);
    let status = harness
        .wait("the first reconcile", |status| {
            status["state"]["missing"]
                .as_array()
                .is_some_and(|missing| !missing.is_empty())
        })
        .await;
    assert_eq!(status["state"]["state"], "off");
    let codes: Vec<&str> = status["state"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|blocker| blocker["code"].as_str().unwrap())
        .collect();
    for code in [
        "not_installed",
        "notice_not_accepted",
        "sharing_off",
        "not_enrolled",
        "no_endpoint_allowed",
    ] {
        assert!(codes.contains(&code), "{code} missing from {codes:?}");
    }
    assert!(status["state"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .all(|blocker| blocker["reason"].is_string()));
    // Videos are never eligible.
    let videos = status["policy"]["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|endpoint| endpoint["endpoint"] == "videos")
        .unwrap()
        .clone();
    assert_eq!(videos["eligible"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_does_not_start_by_itself_after_a_restart() {
    if !on_this_host() {
        return;
    }
    let mut harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert_eq!(harness.read("run.count").trim(), "1");

    // Pumas quits while sharing and starts again: everything sharing needs
    // is still set up, but it stays off until the owner turns it on.
    harness.restart().await;
    // The first status, before the first reconcile, is `off` with nothing
    // missing; wait for what the reconcile decides.
    let off = harness
        .wait("the first reconcile after the restart", |status| {
            status["state"]["state"] != "off"
                || status["state"]["missing"]
                    .as_array()
                    .is_some_and(|missing| !missing.is_empty())
        })
        .await;
    assert_eq!(off["state"]["state"], "off", "{off:#}");
    assert_eq!(
        off["state"]["missing"],
        json!([{"code": "sharing_off", "reason": "sharing is off"}]),
        "{off:#}"
    );
    assert_eq!(off["policy"]["sharing"], false, "{off:#}");
    assert_eq!(off["enrolment"]["state"], "enrolled", "{off:#}");
    assert_eq!(
        off["policy"]["picked_models"][0]["model_id"],
        "llm/qwen/qwen3-8b"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(harness.read("run.count").trim(), "1", "no process started");
    assert!(!harness.instance().join("connector.pid").exists());

    // The owner turns it on: it launches.
    harness.share().await;
    harness
        .wait("online again", |status| {
            status["state"]["state"] == "online"
        })
        .await;
    assert_eq!(harness.read("run.count").trim(), "2");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_connector_is_refused_with_the_list() {
    let harness = start(false);
    let outcome = serde_json::to_value(
        harness
            .supervisor
            .command("nope", Command::CancelEnrollment)
            .await,
    )
    .unwrap();
    assert_eq!(outcome["success"], false);
    assert!(outcome["reason"].as_str().unwrap().contains(CONNECTOR));
    let _: Option<ConnectorStatus> = harness.supervisor.status("nope");
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_starts_with_no_model_served_and_picks_one_up_when_it_loads() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.host.serve(&[]);
    harness.share().await;
    let online = harness
        .wait("online with no models", |status| {
            status["state"]["state"] == "online" && status["shared_models_reason"].is_string()
        })
        .await;
    assert!(online["shared_models_reason"]
        .as_str()
        .unwrap()
        .contains("no picked model is being served"));
    assert!(
        !harness.read("run.args").contains("--slots"),
        "no capacity is known yet"
    );
    assert!(online["policy"].get("slots").is_none(), "{online:#}");
    harness.wait_listed(&[]).await;
    harness.host.serve(&["llm/qwen/qwen3-8b"]);
    harness
        .wait("the model on load", |status| {
            status.get("shared_models_reason").is_none()
        })
        .await;
    harness.wait_listed(&["qwen3-8b"]).await;
    assert_eq!(harness.read("run.count").trim(), "1", "not restarted");
    // The running process keeps the `--slots` it was launched with (none).
    let loaded = harness.status();
    assert!(loaded["policy"].get("slots").is_none(), "{loaded:#}");
    harness.assert_no_unexpected_signal();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picked_model_no_longer_served_is_refused_for_now_not_as_unknown() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    harness.wait_listed(&["qwen3-8b"]).await;
    // Its profile stops serving it. Until the connector's next rescan
    // withdraws it, the network may still route a call here.
    harness.host.serve(&[]);
    // The supervisor has updated the listener once it publishes that no
    // picked model is served (it updates, then publishes): the refusal
    // below is the listener's, not the window before the update.
    harness
        .wait("no picked model served", |status| {
            status["shared_models_reason"].is_string()
                && status["policy"]["served_models"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
        })
        .await;
    harness.wait_listed(&[]).await;
    let (status, body) = harness.shared_chat("qwen3-8b").await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "model_unavailable", "{body}");
    // A model the owner never picked is not offered at all.
    let (status, body) = harness.shared_chat("llama-3").await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "model_not_shared", "{body}");
    assert_eq!(harness.read("run.count").trim(), "1", "not restarted");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_loaded_during_configure_reaches_the_run() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.host.serve(&[]);
    std::fs::write(harness.instance().join("hold-configure"), "").unwrap();
    harness.share().await;
    harness
        .wait("configure to start", |status| {
            status["state"]["state"] == "starting"
        })
        .await;
    harness.host.serve(&["llm/qwen/qwen3-8b"]);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    std::fs::write(harness.instance().join("configure-go"), "").unwrap();
    harness
        .wait("online with the model", |status| {
            status["state"]["state"] == "online" && status.get("shared_models_reason").is_none()
        })
        .await;
    harness.wait_listed(&["qwen3-8b"]).await;
    assert_eq!(harness.read("run.count").trim(), "1");
    harness.assert_no_unexpected_signal();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connector_that_ignores_its_drain_is_killed_when_the_stop_bound_passes() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    std::fs::write(harness.instance().join("ignore-drain"), "").unwrap();
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    let outcome = harness
        .command(Command::SetSharing {
            enabled: false,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], true, "{outcome}");
    harness
        .wait("the drain to be sent", |_| {
            harness.read("drain.ignored").trim() == "1"
        })
        .await;
    let stopped = harness
        .wait_within("the stop bound", Duration::from_secs(30), |status| {
            status["state"]["state"] == "stopped"
        })
        .await;
    assert_eq!(stopped["state"]["complete"], false, "{stopped:#}");
    assert_eq!(
        stopped["state"]["reason"], "killed_at_stop_bound",
        "{stopped:#}"
    );
    assert!(!harness.instance().join("connector.pid").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_policy_lists_each_library_model_with_whether_it_can_be_picked() {
    let harness = start(true);
    harness.host.serve(&["llm/qwen/qwen3-8b"]);
    let outcome = harness
        .command(Command::SetPolicy(Box::new(
            serde_json::from_value(serde_json::json!({
                "connector_id": CONNECTOR,
                "allowed_endpoints": ["chat"],
            }))
            .unwrap(),
        )))
        .await;
    assert_eq!(outcome["success"], true, "{outcome}");
    let status = harness
        .wait("the library", |status| {
            status["policy"]["models"]
                .as_array()
                .is_some_and(|models| models.len() == 5)
        })
        .await;
    let model = |id: &str| {
        status["policy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["model_id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(model("llm/qwen/qwen3-8b")["eligible"], true);
    assert_eq!(
        model("llm/meta/llama-3")["eligible"],
        true,
        "not served yet, still pickable"
    );
    let flux = model("diffusion/flux/flux-2");
    assert_eq!(flux["eligible"], false);
    assert!(
        flux["reason"]
            .as_str()
            .unwrap()
            .contains("allowed endpoint"),
        "{flux}"
    );
    let video = model("video/ltx/ltx-2");
    assert_eq!(video["eligible"], false);
    assert!(video["reason"].is_string(), "{video}");
    // A text-to-speech model offers speech only, so allowing only
    // transcriptions does not make it pickable.
    let kokoro = model("audio/kokoro/kokoro");
    assert_eq!(kokoro["eligible"], false, "{kokoro}");
    // A model imported with no serving change appears.
    harness.host.import(
        "audio/whisper/whisper",
        serde_json::json!({"input_modalities": ["audio"], "output_modalities": ["text"]}),
    );
    harness
        .wait("the import", |status| {
            status["policy"]["models"].as_array().is_some_and(|models| {
                models
                    .iter()
                    .any(|m| m["model_id"] == "audio/whisper/whisper")
            })
        })
        .await;
}

/// A host whose model reads never answer, like an owner that is draining
/// while Pumas quits.
struct StalledHost(Arc<FakeHost>);

impl ConnectorHost for StalledHost {
    fn library_models(
        &self,
    ) -> BoxFuture<'static, Result<Vec<super::host::LibraryModelFact>, String>> {
        Box::pin(std::future::pending())
    }
    fn listener_deps(&self) -> Result<ConnectorListenerDeps, String> {
        self.0.listener_deps()
    }
    fn owner_activity(&self) -> OwnerActivity {
        self.0.owner_activity()
    }
    fn cloud(&self) -> Arc<dyn CloudSharing> {
        self.0.cloud()
    }
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<ServedModelFact>, String>> {
        Box::pin(std::future::pending())
    }
    fn served_changes(&self) -> broadcast::Receiver<()> {
        self.0.served_changes()
    }
    fn library_changes(&self) -> broadcast::Receiver<()> {
        self.0.library_changes()
    }
}

#[tokio::test]
async fn quitting_does_not_wait_behind_a_host_read_that_never_answers() {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, _memory) = pumas_library::secret_store::SecretStore::in_memory();
    let supervisor = ConnectorSupervisor::start(
        SupervisorConfig {
            connectors_dir: dir.path().join("connectors"),
            registry: Arc::new(crate::plugins::registry()),
            access: AccessPolicy::open(&dir.path().join("metadata"), secrets.clone()),
            usage: open_usage(dir.path()),
            secrets,
            tools: HostTools {
                git: None,
                go: None,
                path: Default::default(),
            },
            github: None,
            download_site: no_site(),
        },
        Arc::new(StalledHost(FakeHost::new())),
    );
    // The actor is now inside its first served-models read, which never ends.
    tokio::time::timeout(Duration::from_secs(10), supervisor.shutdown())
        .await
        .expect("quit waited behind a stalled host read");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_follows_shared_calls_in_flight() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.share().await;
    let online = harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert_eq!(online["in_flight"], 0, "{online:#}");
    let url = online["listener"].as_str().unwrap().to_owned();
    let key = harness
        .read("run.secrets")
        .lines()
        .nth(1)
        .unwrap()
        .to_owned();
    let hold = harness.host.hold.clone().lock_owned().await;
    let call = tokio::spawn(async move {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{url}/v1/chat/completions"))
            .bearer_auth(key)
            .json(&json!({
                "model": "qwen3-8b",
                "messages": [{"role": "user", "content": "hi"}],
            }))
            .send()
            .await
            .map(|response| response.status())
    });
    // Nothing else wakes the actor: only the call entering the listener.
    harness
        .wait("one call in flight", |status| status["in_flight"] == 1)
        .await;
    drop(hold);
    call.await.unwrap().unwrap();
    harness
        .wait("no call in flight", |status| status["in_flight"] == 0)
        .await;
    // The finished call counts in the enrolment's totals while sharing runs.
    let counted = harness
        .wait("the call counted", |status| {
            status["session"]["calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
        })
        .await;
    assert_eq!(counted["totals"], counted["session"], "{counted:#}");
}

/// How many calls of this enrolment the ledger holds with this outcome and
/// code: what a killed Pumas finds when it starts again.
async fn in_ledger(harness: &Harness, outcome: Outcome, code: Option<&str>) -> u64 {
    let report = harness
        .usage
        .report(UsageReportQuery {
            filter: UsageFilter {
                principal: Some(format!("plugin:{CONNECTOR}")),
                operation: Some("chat_generation".into()),
                outcome: Some(outcome),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    match code {
        Some(code) => report.totals.refusals.get(code).copied().unwrap_or(0),
        None => report.totals.requests,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_call_is_in_the_ledger_as_it_ends_and_counted_once() {
    if !on_this_host() {
        return;
    }
    let mut harness = start(true);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    assert_eq!(harness.shared_chat("qwen3-8b").await.0, 200);
    // A call the listener refuses never enters flight, and the connector
    // reports nothing for it: it is recorded all the same.
    assert_eq!(harness.shared_chat("never-picked").await.0, 404);

    // The connector refused one call itself (the fake reports one at start).
    let running = harness
        .wait("the calls in the status", |status| {
            let count = |outcome: &str| {
                status["totals"]["calls"].as_array().and_then(|calls| {
                    calls
                        .iter()
                        .find(|call| call["outcome"] == outcome)
                        .map(|call| call["count"].clone())
                })
            };
            count("completed") == Some(json!(1))
                && count("refused") == Some(json!(1))
                && status["totals"]["refused_by_connector"][0]["count"] == 1
        })
        .await;
    assert_eq!(running["state"]["state"], "online", "{running:#}");
    assert_eq!(running["totals"], running["session"], "{running:#}");
    // The ledger holds them while sharing still runs.
    assert_eq!(in_ledger(&harness, Outcome::Completed, None).await, 1);
    for code in ["model_not_shared", "refused_by_connector"] {
        assert_eq!(
            in_ledger(&harness, Outcome::Refused, Some(code)).await,
            1,
            "{code}"
        );
    }

    let outcome = harness
        .command(Command::SetSharing {
            enabled: false,
            abort: false,
        })
        .await;
    assert_eq!(outcome["success"], true);
    let stopped = harness
        .wait("stopped", |status| status["state"]["state"] == "stopped")
        .await;
    assert_eq!(stopped["totals"], running["totals"], "{stopped:#}");

    // A new session of the same enrolment.
    harness.restart().await;
    let restarted = harness
        .wait("the totals", |status| status["totals"] == running["totals"])
        .await;
    assert_eq!(restarted["session"]["calls"], json!([]));

    // Clearing the ledger clears what is counted from it.
    harness.usage.clear().await.unwrap();
    harness
        .wait("no calls", |status| {
            status["totals"]["calls"] == json!([])
                && status["totals"]["refused_by_connector"] == json!([])
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_that_could_not_be_saved_are_saved_on_the_next_event() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness.accept_notice().await;
    // The settings file cannot be replaced while its temporary path is a
    // directory.
    let blocker = harness.dir.join("settings.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let outcome = harness
        .command(Command::SetPolicy(Box::new(SetConnectorPolicyParams {
            connector_id: CONNECTOR.into(),
            picked_models: None,
            picked_cloud_models: None,
            allowed_endpoints: None,
            allow_tools: Some(true),
            vouched_only: None,
        })))
        .await;
    assert_eq!(outcome["success"], false, "{outcome}");
    assert!(outcome["reason"]
        .as_str()
        .unwrap()
        .contains("cannot be saved"));
    std::fs::remove_dir(&blocker).unwrap();
    harness.host.serve(&["llm/other/second"]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let saved: Value =
            serde_json::from_slice(&std::fs::read(harness.dir.join("settings.json")).unwrap())
                .unwrap();
        if saved["controls"]["allow_tools"] == true {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{saved:#}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The settings and the `get_connector_status` answer that v0.9.0 wrote for
/// three picked models (one named by the owner), two endpoints, both
/// controls, an enrolment and one finished call.
const SETTINGS_V0_9_0: &str = include_str!("../../tests/fixtures/connector_v0_9_0/settings.json");
const STATUS_V0_9_0: &str = include_str!("../../tests/fixtures/connector_v0_9_0/status.json");

/// A connector whose settings v0.9.0 left, not started yet by this version.
fn start_from_v0_9_0() -> Harness {
    start_from_v0_9_0_after(|_| ())
}

fn start_from_v0_9_0_after(prepare: impl FnOnce(&Path)) -> Harness {
    start_from_v0_9_0_with(prepare, None)
}

/// The same, with `prepare` run on the policy file's path once the policy is
/// open and before the connector starts.
fn start_from_v0_9_0_with(prepare: impl FnOnce(&Path), site: Option<url::Url>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("connectors");
    install_fake(&root.join(CONNECTOR));
    std::fs::write(root.join(CONNECTOR).join("settings.json"), SETTINGS_V0_9_0).unwrap();
    let (secrets, memory) = pumas_library::secret_store::SecretStore::in_memory();
    memory.put(
        SecretKind::ConnectorToken,
        "community-tokens:http://127.0.0.1:9:testbox",
        "ctt_secret_token",
    );
    let host = FakeHost::new();
    host.serve(&["llm/qwen/qwen3-8b", "llm/meta/llama-3"]);
    let access = open_access(&root, &secrets);
    prepare(&policy_file(&root));
    let usage = open_usage(&root);
    let supervisor = supervise(&root, &secrets, &host, &access, &usage, site);
    Harness {
        _dir: dir,
        dir: root.join(CONNECTOR),
        supervisor,
        secrets,
        memory,
        host,
        access,
        usage,
    }
}

impl Harness {
    fn settings(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.dir.join("settings.json")).unwrap()).unwrap()
    }

    /// The models granted to the connector, with the names they go by.
    fn granted(&self) -> Vec<(String, String)> {
        self.grants()
            .into_iter()
            .map(|grant| {
                let ModelSelector::Model { model } = grant.selector else {
                    panic!("a connector shares single models");
                };
                (model.to_string(), grant.alias.unwrap())
            })
            .collect()
    }

    fn grants(&self) -> Vec<Grant> {
        self.access
            .grants_of(&Principal::plugin(CONNECTOR).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn v0_9_0_settings_become_grants_once_and_the_connector_is_as_it_was() {
    if !on_this_host() {
        return;
    }
    let mut harness = start_from_v0_9_0();
    let mut before: Value = serde_json::from_str(STATUS_V0_9_0).unwrap();
    // The fake program has changed since that status was taken.
    let fake = include_bytes!("../../tests/fixtures/fake-ct-agent.sh");
    before["install"]["sha256"] = sha2_digest::digest(fake).into();
    let names = [
        ("llm/qwen/qwen3-8b", "my-qwen"),
        ("diffusion/flux/flux-2", "flux-2"),
        ("llm/meta/llama-3", "llama-3"),
    ]
    .map(|(id, name)| (id.to_owned(), name.to_owned()));
    // The first start takes the settings over; the second finds them taken.
    for _ in 0..2 {
        harness
            .wait("the status v0.9.0 reported", |status| {
                // Added since: what to call the install.
                let mut status = status.clone();
                let install = status["install"].as_object_mut().unwrap();
                let label = install.remove("label");
                // And the network's pages.
                status.as_object_mut().unwrap().remove("links");
                label == Some(json!("e7ce08f (main)")) && status == before
            })
            .await;
        assert_eq!(
            harness.settings(),
            serde_json::from_str::<Value>(SETTINGS_V0_9_0).unwrap()
        );
        assert_eq!(harness.granted(), names);
        for grant in harness.grants() {
            let operations = serde_json::to_value(grant.operations).unwrap();
            assert_eq!(operations, json!(["chat", "images"]));
        }
        // The counts in that status are the ledger's, taken over once.
        assert_eq!(in_ledger(&harness, Outcome::Completed, None).await, 1);
        let refused = in_ledger(&harness, Outcome::Refused, Some("refused_by_connector")).await;
        assert_eq!(refused, 1);
        harness.restart().await;
    }

    // What the owner removes is not taken over again.
    let removed = harness.grants().remove(0);
    harness.access.remove_grant(&removed.id).unwrap();
    harness
        .wait("the removed model gone", |status| {
            status["policy"]["picked_models"]
                .as_array()
                .is_some_and(|picks| picks.len() == 2)
        })
        .await;
    // Nor would an earlier version share it.
    let copy = harness.settings()["picked_models"].clone();
    assert_eq!(copy.as_array().unwrap().len(), 2);
    harness.restart().await;
    assert_eq!(harness.granted(), names[1..]);
    harness.pick(&["llm/meta/llama-3"]).await;
    harness.restart().await;
    assert_eq!(harness.granted(), names[2..]);
    // An earlier version finds the owner's present choice.
    assert_eq!(
        harness.settings()["picked_models"],
        json!([{"model_id": "llm/meta/llama-3", "alias": "llama-3"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_ledger_the_earlier_counts_show_until_the_enrolment_goes() {
    if !on_this_host() {
        return;
    }
    let harness = start_from_v0_9_0_after(|policy| {
        let usage = policy.parent().unwrap().parent().unwrap().join("usage");
        std::fs::create_dir_all(&usage).unwrap();
        std::fs::write(usage.join("ledger.db"), "not a database").unwrap();
    });
    assert!(harness.usage.unavailable().is_some());
    let before: Value = serde_json::from_str(STATUS_V0_9_0).unwrap();
    harness
        .wait("the earlier counts", |status| {
            status["totals"] == before["totals"]
        })
        .await;
    assert_ne!(before["totals"]["calls"], json!([]));
    harness.command(Command::RemoveEnrollment).await;
    harness
        .wait("no counts", |status| status["totals"]["calls"] == json!([]))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn v0_9_0_settings_wait_for_a_policy_that_can_be_read() {
    if !on_this_host() {
        return;
    }
    let mut harness = start_from_v0_9_0();
    harness.supervisor.shutdown().await;
    let policy = policy_file(harness.dir.parent().unwrap());
    std::fs::write(&policy, "{").unwrap();
    std::fs::write(harness.dir.join("settings.json"), SETTINGS_V0_9_0).unwrap();
    harness.restart().await;
    let status = harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    assert!(status["last_error"]["message"]
        .as_str()
        .unwrap()
        .contains("access policy"));
    assert_eq!(status["policy"]["picked_models"], json!([]));
    // A change that saves the settings does not lose what they hold.
    harness.accept_notice().await;
    let kept = harness.settings()["picked_models"].clone();
    assert_eq!(kept.as_array().unwrap().len(), 3);
    std::fs::remove_file(&policy).unwrap();
    harness.restart().await;
    assert_eq!(harness.granted().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_that_cannot_be_saved_is_tried_again_and_loses_nothing() {
    if !on_this_host() {
        return;
    }
    // The policy file cannot be written while a directory has its name.
    let block = |file: &Path| std::fs::create_dir_all(file).unwrap();
    let change = |picked: Option<&str>| {
        Command::SetPolicy(Box::new(SetConnectorPolicyParams {
            connector_id: CONNECTOR.into(),
            picked_models: picked.map(|model| {
                vec![ConnectorModelPick {
                    model_id: model.into(),
                    alias: None,
                }]
            }),
            picked_cloud_models: None,
            allowed_endpoints: Some(vec!["chat".into()]),
            allow_tools: None,
            vouched_only: None,
        }))
    };
    let harness = start_from_v0_9_0_after(block);
    let file = policy_file(harness.dir.parent().unwrap());
    harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    let refused = harness.command(change(None)).await;
    assert_eq!(refused["success"], false, "{refused}");
    assert_eq!(
        harness.settings()["picked_models"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    // A choice made from the empty list does not replace the models that
    // were not on it.
    std::fs::remove_dir(&file).unwrap();
    let refused = harness.command(change(Some("llm/meta/llama-3"))).await;
    assert_eq!(refused["success"], false, "{refused}");
    assert!(refused["reason"].as_str().unwrap().contains("choose again"));
    assert_eq!(harness.granted().len(), 3);
    // Now that it is shown, the choice is the owner's.
    let endpoints = harness.command(change(None)).await;
    assert_eq!(endpoints["success"], true, "{endpoints}");
    assert!(endpoints["status"]["last_error"].is_null(), "{endpoints}");
    assert_eq!(harness.granted().len(), 3);
    for grant in harness.grants() {
        assert_eq!(
            serde_json::to_value(grant.operations).unwrap(),
            json!(["chat"])
        );
    }

    // Without a choice by the owner, any event finishes the takeover. A
    // grant made meanwhile does not change what the others are for.
    let harness = start_from_v0_9_0_after(block);
    harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    let unsaved = harness.status()["last_error"].clone();
    std::fs::remove_dir(policy_file(harness.dir.parent().unwrap())).unwrap();
    let other = GrantRequest::new(
        Principal::plugin(CONNECTOR).unwrap(),
        ModelSelector::Model {
            model: ModelRef::local("llm/other/second").unwrap(),
        },
    )
    .with_alias("second")
    .with_operations([OperationName::parse("chat").unwrap()]);
    harness.access.set_grant(other).unwrap();
    harness
        .wait("the models taken over", |status| {
            status["policy"]["picked_models"]
                .as_array()
                .is_some_and(|picks| picks.len() == 4)
        })
        .await;
    for grant in harness.grants() {
        let endpoints = match grant.alias.as_deref() {
            Some("second") => json!(["chat"]),
            _ => json!(["chat", "images"]),
        };
        assert_eq!(serde_json::to_value(grant.operations).unwrap(), endpoints);
    }
    // The takeover was what could not be saved.
    let after = harness.status()["last_error"].clone();
    assert_ne!(after, unsaved);
    assert!(after.is_null(), "{after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_that_cannot_be_read_are_kept_until_the_owner_changes_one() {
    if !on_this_host() {
        return;
    }
    let mut harness = start_from_v0_9_0();
    harness
        .wait("the takeover", |status| {
            status["policy"]["picked_models"]
                .as_array()
                .is_some_and(|picks| picks.len() == 3)
        })
        .await;
    harness.supervisor.shutdown().await;
    let file = harness.dir.join("settings.json");
    std::fs::write(&file, "{").unwrap();
    harness.restart().await;
    harness
        .wait("the reason", |status| !status["last_error"].is_null())
        .await;
    let removed = harness.grants().remove(0);
    harness.access.remove_grant(&removed.id).unwrap();
    harness
        .wait("the removed model gone", |status| {
            status["policy"]["picked_models"]
                .as_array()
                .is_some_and(|picks| picks.len() == 2)
        })
        .await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
    harness.pick(&["llm/meta/llama-3"]).await;
    assert_eq!(harness.settings()["version"], 1);
    assert_eq!(
        harness.granted(),
        [("llm/meta/llama-3".into(), "llama-3".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_grant_reaches_the_running_connector() {
    if !on_this_host() {
        return;
    }
    let harness = start(true);
    harness
        .host
        .serve(&["llm/qwen/qwen3-8b", "llm/meta/llama-3"]);
    harness.accept_notice().await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    harness.enrol().await;
    harness.share().await;
    harness
        .wait("online", |status| status["state"]["state"] == "online")
        .await;
    harness.wait_listed(&["qwen3-8b"]).await;

    let principal = Principal::plugin(CONNECTOR).unwrap();
    let grant = |id: &str, name: &str, operation: &str| {
        GrantRequest::new(
            principal.clone(),
            ModelSelector::Model {
                model: ModelRef::local(id).unwrap(),
            },
        )
        .with_alias(name)
        .with_operations([pumas_library::access::OperationName::parse(operation).unwrap()])
    };
    harness
        .access
        .set_grant(grant("llm/meta/llama-3", "llama", "chat"))
        .unwrap();
    harness.wait_listed(&["qwen3-8b", "llama"]).await;
    // One model for another endpoint: chat still works with the other one.
    harness
        .access
        .set_grant(grant("llm/qwen/qwen3-8b", "qwen3-8b", "images"))
        .unwrap();
    harness
        .wait("both endpoints", |status| {
            status["policy"]["allowed_endpoints"] == json!(["chat", "images"])
        })
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        // A changed endpoint relaunches the connector.
        let answer = harness.try_shared_chat("qwen3-8b").await;
        if let Ok((403, body)) = &answer {
            assert_eq!(body["error"]["code"], "access_denied");
            let reason = body["error"]["message"].as_str().unwrap();
            assert!(!reason.contains("llm/qwen"), "{reason}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "still answered {answer:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (status, body) = harness.shared_chat("llama").await;
    assert_ne!(status, 403, "{body}");
}

const CLOUD_MODEL: &str = "openrouter:example/one:free";

fn cloud_pick(alias: Option<&str>) -> Command {
    let params = json!({"connector_id": CONNECTOR,
        "picked_cloud_models": [{"model_id": CLOUD_MODEL, "alias": alias}]});
    Command::SetPolicy(Box::new(serde_json::from_value(params).unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_models_are_picked_beside_the_library_models() {
    let harness = start(true);
    let refused = async |command: Command, part: &str| {
        let outcome = harness.command(command).await;
        assert_eq!(outcome["success"], false, "{part}: {outcome}");
        let reason = outcome["reason"].as_str().unwrap();
        assert!(reason.contains(part), "{reason}");
    };
    // Every reason it cannot be offered stands in the way of a new one.
    refused(cloud_pick(None), "allow chat requests first").await;
    harness.pick(&["llm/qwen/qwen3-8b"]).await;
    refused(cloud_pick(None), "UnknownModel").await;
    harness.host.cloud.offer_now(CLOUD_MODEL);
    refused(cloud_pick(Some("qwen3-8b")), "names more than one model").await;
    let outcome = harness.command(cloud_pick(None)).await;
    assert_eq!(outcome["success"], true, "{outcome}");
    // The name says neither who runs it nor where.
    let picked = outcome["status"]["policy"]["picked_cloud_models"].clone();
    assert_eq!(
        picked,
        json!([{"model_id": CLOUD_MODEL, "alias": "one:free", "offered": true,
            "most_per_request": "0.012"}])
    );
    // The same model of another provider gets a name of its own.
    let other = "anthropic:one:free";
    harness.host.cloud.offer_now(other);
    let both = json!({"connector_id": CONNECTOR, "picked_cloud_models": [
        {"model_id": CLOUD_MODEL, "alias": "one:free"}, {"model_id": other}]});
    let both = Command::SetPolicy(Box::new(serde_json::from_value(both).unwrap()));
    let outcome = harness.command(both).await;
    let named = &outcome["status"]["policy"]["picked_cloud_models"];
    let names: Vec<_> = (named.as_array().unwrap().iter())
        .map(|pick| pick["alias"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{outcome}");
    assert!(names.contains(&"one:free") && names.contains(&"one:free-2"));
    let outcome = harness.command(cloud_pick(None)).await;
    assert_eq!(outcome["success"], true, "{outcome}");

    let settings = harness.settings();
    assert_eq!(settings["picked_models"].as_array().unwrap().len(), 1);
    assert!(!settings.to_string().contains("openrouter"), "{settings}");

    // Each list replaces its own kind only.
    harness.pick(&[]).await;
    assert_eq!(harness.status()["policy"]["picked_models"], json!([]));
    assert_eq!(
        harness.status()["policy"]["picked_cloud_models"],
        picked,
        "the cloud model stays"
    );
    // A cloud model has no place among the library's, nor the reverse.
    for (field, id) in [
        ("picked_models", CLOUD_MODEL),
        ("picked_cloud_models", "llm/qwen/qwen3-8b"),
    ] {
        let params = json!({"connector_id": CONNECTOR, field: [{"model_id": id}]});
        let params = serde_json::from_value(params).unwrap();
        refused(Command::SetPolicy(Box::new(params)), "is not").await;
    }

    // One that is shared stays so while it is not offered, and says why.
    use crate::contract::CloudSharingCode;
    let withhold = |code| harness.host.cloud.withhold(CLOUD_MODEL, code);
    withhold(CloudSharingCode::NoBudget);
    harness
        .wait("the reason", |status| {
            let model = &status["policy"]["picked_cloud_models"][0];
            model["offered"] == false && model["refusal"]["code"] == "no_budget"
        })
        .await;
    let again = harness.command(cloud_pick(Some("renamed"))).await;
    assert_eq!(again["success"], true, "{again}");
}

#[test]
fn a_library_model_behind_an_address_that_leads_back_is_not_shared() {
    let registry = crate::plugins::registry();
    let manifest = registry.connector(CONNECTOR).unwrap();
    let settings = pumas_library::connectors::settings::ConnectorSettings {
        enrolment: Some(
            serde_json::from_value(
                json!({"server": "http://127.0.0.1:9", "box_name": "testbox",
            "enrolled_at": "2026-12-17T00:00:00Z", "account": "a"}),
            )
            .unwrap(),
        ),
        ..Default::default()
    };
    let policy = AccessPolicy::open(
        tempfile::tempdir().unwrap().path(),
        pumas_library::secret_store::SecretStore::in_memory().0,
    );
    let principal = Principal::plugin(CONNECTOR).unwrap();
    policy.set_plugin(CONNECTOR, None).unwrap();
    let model = ModelRef::local("llm/a/b").unwrap();
    let grant = GrantRequest::new(principal.clone(), ModelSelector::Model { model });
    policy.set_grant(grant).unwrap();
    let picks = policy::picks(
        &policy.grants_of(&principal),
        &policy::routable_endpoints(manifest),
    );
    for (endpoint, is_this_pumas, loops) in [
        (None, false, false),
        (Some("http://127.0.0.1:8080/v1"), false, false),
        (Some("http://192.168.1.5:8000/v1"), false, false),
        (Some("https://notcommunitytokens.org/v1"), false, false),
        (Some("http://127.0.0.1:3456/v1"), true, true),
        (Some("http://127.0.0.1:9/v1"), false, true),
        (Some("https://communitytokens.org/v1"), false, true),
        (Some("https://api.communitytokens.org:8443/v1"), false, true),
    ] {
        let fact = ServedModelFact {
            endpoint: endpoint.map(str::to_owned),
            is_this_pumas,
            ..served("llm/a/b")
        };
        let effective = policy::effective(manifest, &settings, &picks, std::slice::from_ref(&fact));
        assert_eq!(effective.shared.is_empty(), loops, "{endpoint:?}");
        let shown = policy::model_eligibility(manifest, &settings, &[], &[fact]);
        let reason = shown[0].1.clone().unwrap_or_default();
        assert_eq!(reason.contains("round in a loop"), loops, "{endpoint:?}");
    }
}
