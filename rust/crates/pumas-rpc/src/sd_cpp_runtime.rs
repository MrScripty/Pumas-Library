//! The managed stable-diffusion.cpp runtimes this server owns (ADR 0011): the
//! loopback client for `sd-server`'s native API and what each served process
//! declared when it was served.
//!
//! `sd-server` is launched with the model's declared component files and a
//! per-launch key. When it is served, Pumas reads its recipe catalog and its
//! generation capabilities once; those are the runtime's declarations of what
//! the model can do (modes, reference-image and start-frame inputs, size and
//! frame alignment, defaults), and they do not change while the process runs.
//! Generations are `sd-server` jobs: submitted, polled for progress, and
//! cancelled through the job API when the caller leaves.
use crate::provider_clients::ProviderHttp;
use pumas_library::model_library::parts::{PartsRecipe, PartsRecipeSlot};
use pumas_library::models::RuntimeProfileId;
use pumas_library::sd_cpp_distribution::RecipeServer;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long one control request (status, capabilities, recipes, job poll,
/// cancel) may take. Generation itself has no deadline; it is polled.
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest control document read (recipes and capabilities are tens of KiB).
const MAX_CONTROL_BYTES: usize = 8 * 1024 * 1024;

/// A recipe slot as the runtime declares it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RecipeSlot {
    pub id: String,
    pub required: bool,
    #[serde(default)]
    pub label: Option<String>,
}

/// A recipe's frame alignment for video.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
pub struct VideoConstraints {
    #[serde(default)]
    pub frame_step: Option<u32>,
    #[serde(default)]
    pub frame_offset: Option<u32>,
}

/// One recipe of the runtime's catalog (`GET /sdcpp/v1/recipes`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Recipe {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// The page of the model the recipe is for.
    #[serde(default)]
    pub model_url: Option<String>,
    #[serde(default)]
    pub slots: Vec<RecipeSlot>,
    #[serde(default)]
    pub required_any: Vec<Vec<String>>,
    #[serde(default)]
    pub effective_features: HashMap<String, bool>,
    #[serde(default)]
    pub size_multiple: Option<u32>,
    #[serde(default)]
    pub video_constraints: Option<VideoConstraints>,
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
}

impl From<&Recipe> for PartsRecipe {
    fn from(recipe: &Recipe) -> Self {
        Self {
            id: recipe.id.clone(),
            name: recipe.name.clone(),
            description: recipe.description.clone(),
            model_url: recipe.model_url.clone(),
            slots: recipe
                .slots
                .iter()
                .map(|slot| PartsRecipeSlot {
                    id: slot.id.clone(),
                    label: slot.label.clone(),
                    required: slot.required,
                })
                .collect(),
            required_any: recipe.required_any.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RecipeCatalog {
    #[serde(default)]
    recipes: Vec<Recipe>,
}

/// Size limits the runtime declares.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
pub struct Limits {
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
}

/// The current model's generation capabilities (`GET /sdcpp/v1/capabilities`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Capabilities {
    #[serde(default)]
    pub supported_modes: Vec<String>,
    #[serde(default)]
    pub defaults_by_mode: HashMap<String, serde_json::Value>,
    #[serde(default)]
    pub features_by_mode: HashMap<String, HashMap<String, bool>>,
    #[serde(default)]
    pub limits: Limits,
    /// The sampling methods this build offers.
    #[serde(default)]
    pub samplers: Vec<String>,
    /// The sigma schedulers this build offers.
    #[serde(default)]
    pub schedulers: Vec<String>,
}

/// A generation mode of `sd-server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Image,
    Video,
}

impl Mode {
    pub fn path(self) -> &'static str {
        match self {
            Self::Image => "img_gen",
            Self::Video => "vid_gen",
        }
    }
}

/// What a served process declared, read once when it was served.
#[derive(Debug, Clone, PartialEq)]
pub struct ServedFacts {
    pub endpoint: String,
    pub key: String,
    pub recipe: Recipe,
    pub capabilities: Capabilities,
    /// The model's declaration fills the audio VAE slot, so videos carry sound.
    pub audio: bool,
}

impl ServedFacts {
    pub fn supports(&self, mode: Mode) -> bool {
        self.capabilities
            .supported_modes
            .iter()
            .any(|supported| supported == mode.path())
    }

    /// A generation feature both the recipe and the loaded model enable.
    pub fn feature(&self, mode: Mode, name: &str) -> bool {
        self.recipe_feature(name) && self.mode_feature(mode, name)
    }

    fn recipe_feature(&self, name: &str) -> bool {
        self.recipe
            .effective_features
            .get(name)
            .copied()
            .unwrap_or(false)
    }

    fn mode_feature(&self, mode: Mode, name: &str) -> bool {
        self.capabilities
            .features_by_mode
            .get(mode.path())
            .and_then(|features| features.get(name))
            .copied()
            .unwrap_or(false)
    }

    /// Whether an image generation can start from a source image. The recipe
    /// calls this `img2img`; the loaded model's capabilities call it
    /// `init_image`.
    pub fn starts_from_image(&self) -> bool {
        self.recipe_feature("img2img") && self.mode_feature(Mode::Image, "init_image")
    }

    /// A numeric default the runtime declares for a mode (recipe defaults
    /// first, then the capabilities' mode defaults).
    pub fn default_u32(&self, mode: Mode, key: &str) -> Option<u32> {
        self.declared_default(mode, key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
    }

    fn declared_default(&self, mode: Mode, key: &str) -> Option<&serde_json::Value> {
        self.recipe.defaults.get(key).or_else(|| {
            self.capabilities
                .defaults_by_mode
                .get(mode.path())
                .and_then(|defaults| defaults.get(key))
        })
    }

    /// A named default the runtime declares for a mode (recipe first).
    pub fn default_text(&self, mode: Mode, key: &str) -> Option<String> {
        self.declared_default(mode, key)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    }

    /// A finite non-negative numeric default the runtime declares for a mode.
    pub fn default_f64(&self, mode: Mode, key: &str) -> Option<f64> {
        self.declared_default(mode, key)
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 0.)
    }

    /// The step count of a fixed sigma schedule the recipe declares
    /// (`custom_sigmas`, whose count minus one is the steps), if it declares
    /// one. A fixed schedule replaces the scheduler and the step count.
    pub fn fixed_schedule_steps(&self, mode: Mode) -> Option<u32> {
        self.declared_default(mode, "custom_sigmas")
            .and_then(serde_json::Value::as_array)
            .filter(|sigmas| sigmas.len() >= 2)
            .and_then(|sigmas| u32::try_from(sigmas.len() - 1).ok())
    }

    /// The width and height increment the recipe declares (8 when absent, as
    /// upstream's own interface assumes).
    pub fn size_multiple(&self) -> u32 {
        self.recipe.size_multiple.filter(|m| *m > 0).unwrap_or(8)
    }

    /// Legal frame counts are `step * n + offset`.
    pub fn frame_alignment(&self) -> (u32, u32) {
        let constraints = self.recipe.video_constraints.unwrap_or_default();
        (
            constraints.frame_step.filter(|s| *s > 0).unwrap_or(1),
            constraints.frame_offset.unwrap_or(0),
        )
    }
}

/// The slots a declaration leaves unfilled that the recipe needs: every
/// required slot, and one slot of each `required_any` group.
pub fn missing_slots(recipe: &Recipe, filled: &HashSet<&str>) -> Vec<String> {
    let mut missing: Vec<String> = recipe
        .slots
        .iter()
        .filter(|slot| slot.required && !filled.contains(slot.id.as_str()))
        .map(|slot| match &slot.label {
            Some(label) => format!("{} ({label})", slot.id),
            None => slot.id.clone(),
        })
        .collect();
    for group in &recipe.required_any {
        if !group.iter().any(|slot| filled.contains(slot.as_str())) {
            missing.push(format!("one of {}", group.join(", ")));
        }
    }
    missing
}

/// Slots the declaration fills that the recipe does not have.
pub fn unknown_slots<'a>(recipe: &Recipe, filled: &HashSet<&'a str>) -> Vec<&'a str> {
    let mut unknown: Vec<&str> = filled
        .iter()
        .copied()
        .filter(|slot| !recipe.slots.iter().any(|declared| declared.id == *slot))
        .collect();
    unknown.sort_unstable();
    unknown
}

/// A job as `GET /sdcpp/v1/jobs/{id}` reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct Job {
    pub status: String,
    #[serde(default)]
    pub progress: Option<JobProgress>,
    #[serde(default)]
    pub result: Option<serde_json::Value>,
    #[serde(default)]
    pub error: Option<JobError>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct JobProgress {
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub pass: u32,
    #[serde(default)]
    pub completed: Option<u32>,
    #[serde(default)]
    pub total: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JobError {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// Why a request to a runtime did not produce its document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// No response (connection refused, reset or timed out).
    Transport,
    /// The runtime answered with this status and reason.
    Refused(u16, String),
    /// The answer was not the declared document.
    Malformed(String),
    /// The answer exceeded the byte bound the caller set.
    TooLarge(usize),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport => write!(f, "stable-diffusion.cpp did not answer"),
            Self::Refused(status, reason) => {
                write!(f, "stable-diffusion.cpp answered {status}: {reason}")
            }
            Self::Malformed(reason) => {
                write!(f, "stable-diffusion.cpp answered malformed: {reason}")
            }
            Self::TooLarge(max_bytes) => {
                write!(f, "stable-diffusion.cpp's answer exceeds {max_bytes} bytes")
            }
        }
    }
}

/// Per-profile facts and the loopback client for the servers.
pub struct SdCppRuntimes {
    http: ProviderHttp,
    facts: Mutex<HashMap<RuntimeProfileId, Arc<ServedFacts>>>,
    /// The recipes read from each installed version, by its server file, and
    /// which build they came from. The lock is held while they are read, so a version is
    /// started once for all who ask.
    installed: tokio::sync::Mutex<InstalledRecipes>,
}

/// Recipes by the server file they were read from.
type InstalledRecipes = HashMap<PathBuf, (InstalledBuild, Arc<Vec<Recipe>>)>;

/// The server file recipes were read from: another version, or the same one
/// installed again, is read again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledBuild {
    bytes: u64,
    modified: Option<std::time::SystemTime>,
}

/// How long a version may take to answer its recipes. It answers in well
/// under a second from a disk that is awake.
const RECIPES_BUDGET: Duration = Duration::from_secs(60);

impl SdCppRuntimes {
    pub fn new(http: ProviderHttp) -> Self {
        Self {
            http,
            facts: Mutex::new(HashMap::new()),
            installed: Default::default(),
        }
    }

    pub fn client(&self, endpoint: &str) -> &reqwest::Client {
        self.http.for_url(endpoint)
    }

    pub fn record(&self, profile: &RuntimeProfileId, facts: ServedFacts) {
        self.facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(profile.clone(), Arc::new(facts));
    }

    pub fn facts(&self, profile: &RuntimeProfileId) -> Option<Arc<ServedFacts>> {
        self.facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(profile)
            .cloned()
    }

    pub fn forget(&self, profile: &RuntimeProfileId) {
        self.facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(profile);
    }

    /// `GET` a control document with the key.
    pub async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        key: &str,
        path: &str,
    ) -> Result<T, RuntimeError> {
        let url = format!("{}{path}", endpoint.trim_end_matches('/'));
        let response = self
            .client(endpoint)
            .get(url)
            .bearer_auth(key)
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|_| RuntimeError::Transport)?;
        decode(response, MAX_CONTROL_BYTES).await
    }

    /// The runtime's recipe catalog.
    pub async fn recipes(&self, endpoint: &str, key: &str) -> Result<Vec<Recipe>, RuntimeError> {
        self.get::<RecipeCatalog>(endpoint, key, "/sdcpp/v1/recipes")
            .await
            .map(|catalog| catalog.recipes)
    }

    /// The recipes of the version installed in `version_dir`, read from its
    /// own server without a model. `hold` keeps the version installed while
    /// it runs.
    pub async fn installed_recipes(
        &self,
        version_dir: &Path,
        hold: impl Send + 'static,
    ) -> Result<Arc<Vec<Recipe>>, String> {
        let server = version_dir.join(pumas_library::sd_cpp_distribution::entry_relative_path());
        let metadata = tokio::fs::metadata(&server)
            .await
            .map_err(|error| format!("its server file cannot be read: {error}"))?;
        let build = InstalledBuild {
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
        };
        let mut installed = self.installed.lock().await;
        if let Some((known, recipes)) = installed.get(&server) {
            if *known == build {
                return Ok(recipes.clone());
            }
        }
        let running = RecipeServer::start(version_dir, hold)
            .await
            .map_err(|error| error.to_string())?;
        let deadline = tokio::time::Instant::now() + RECIPES_BUDGET;
        let recipes = loop {
            match self.recipes(running.endpoint(), running.key()).await {
                Ok(recipes) => break Arc::new(recipes),
                Err(RuntimeError::Transport) => {}
                Err(error) => return Err(error.to_string()),
            }
            if let Some(reason) = running.ended() {
                return Err(reason);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "it did not answer within {} seconds",
                    RECIPES_BUDGET.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        installed.insert(server, (build, recipes.clone()));
        Ok(recipes)
    }

    /// Submit a job; returns its id.
    pub async fn submit(
        &self,
        endpoint: &str,
        key: &str,
        mode: Mode,
        body: &serde_json::Value,
    ) -> Result<String, RuntimeError> {
        #[derive(Deserialize)]
        struct Accepted {
            id: String,
        }
        let url = format!(
            "{}/sdcpp/v1/{}",
            endpoint.trim_end_matches('/'),
            mode.path()
        );
        let response = self
            .client(endpoint)
            .post(url)
            .bearer_auth(key)
            .timeout(CONTROL_TIMEOUT)
            .json(body)
            .send()
            .await
            .map_err(|_| RuntimeError::Transport)?;
        let accepted: Accepted = decode(response, MAX_CONTROL_BYTES).await?;
        if accepted.id.is_empty() || accepted.id.len() > 256 || accepted.id.contains('/') {
            return Err(RuntimeError::Malformed(
                "the job id is not a plain id".into(),
            ));
        }
        Ok(accepted.id)
    }

    /// Read a job; `max_bytes` bounds a completed job's encoded result.
    pub async fn job(
        &self,
        endpoint: &str,
        key: &str,
        job: &str,
        max_bytes: usize,
    ) -> Result<Job, RuntimeError> {
        let url = format!("{}/sdcpp/v1/jobs/{job}", endpoint.trim_end_matches('/'));
        // The response must start within the control timeout; a completed
        // job's body may be large, so only a stall in it times out
        // (`decode`), not its whole transfer.
        let response = tokio::time::timeout(
            CONTROL_TIMEOUT,
            self.client(endpoint).get(url).bearer_auth(key).send(),
        )
        .await
        .map_err(|_| RuntimeError::Transport)?
        .map_err(|_| RuntimeError::Transport)?;
        decode(response, max_bytes).await
    }

    /// Ask the runtime to cancel a job; it stops at its next checkpoint.
    pub async fn cancel(&self, endpoint: &str, key: &str, job: &str) -> Result<(), RuntimeError> {
        let url = format!(
            "{}/sdcpp/v1/jobs/{job}/cancel",
            endpoint.trim_end_matches('/')
        );
        let response = self
            .client(endpoint)
            .post(url)
            .bearer_auth(key)
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|_| RuntimeError::Transport)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(RuntimeError::Refused(
                response.status().as_u16(),
                bounded_text(response).await,
            ))
        }
    }
}

async fn bounded_text(response: reqwest::Response) -> String {
    let mut body = Vec::new();
    let mut response = response;
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len() + chunk.len() > 64 * 1024 {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body);
    // The native API answers `{"error": "...", "code": "..."}`.
    let reason = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| {
            value.get("error").and_then(|error| {
                error.as_str().map(str::to_owned).or_else(|| {
                    error
                        .get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_owned)
                })
            })
        })
        .unwrap_or_else(|| text.into_owned());
    crate::public_text::public_reason_within(reason.trim(), 512)
}

async fn decode<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<T, RuntimeError> {
    let status = response.status();
    if !status.is_success() {
        return Err(RuntimeError::Refused(
            status.as_u16(),
            bounded_text(response).await,
        ));
    }
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = tokio::time::timeout(CONTROL_TIMEOUT, response.chunk())
        .await
        .map_err(|_| RuntimeError::Transport)?
        .map_err(|_| RuntimeError::Transport)?
    {
        if body.len() + chunk.len() > max_bytes {
            return Err(RuntimeError::TooLarge(max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|error| RuntimeError::Malformed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ltx() -> Recipe {
        serde_json::from_value(serde_json::json!({
            "id": "ltx25-dev",
            "slots": [
                {"id": "diffusion_model", "required": true},
                {"id": "llm", "required": true, "label": "LTX-2.5 Gemma 4 12B with projection"},
                {"id": "vae", "required": false},
                {"id": "tae", "required": false},
                {"id": "audio_vae", "required": false}
            ],
            "required_any": [["vae", "tae"]],
            "size_multiple": 32,
            "video_constraints": {"frame_step": 8, "frame_offset": 1},
            "effective_features": {"init_image": true, "ref_images": false},
            "defaults": {"steps": 20, "fps": 24, "video_frames": 33}
        }))
        .unwrap()
    }

    #[test]
    fn a_declaration_must_fill_what_the_recipe_requires() {
        let recipe = ltx();
        let filled: HashSet<&str> = ["diffusion_model", "vae"].into();
        assert_eq!(
            missing_slots(&recipe, &filled),
            ["llm (LTX-2.5 Gemma 4 12B with projection)"]
        );
        let filled: HashSet<&str> = ["diffusion_model", "llm"].into();
        assert_eq!(missing_slots(&recipe, &filled), ["one of vae, tae"]);
        let filled: HashSet<&str> = ["diffusion_model", "llm", "vae", "clip_l"].into();
        assert!(missing_slots(&recipe, &filled).is_empty());
        assert_eq!(unknown_slots(&recipe, &filled), ["clip_l"]);
    }

    /// Set only for the process that `installed_recipes` starts in the test
    /// below: the arguments it was started with.
    #[cfg(unix)]
    const FAKE_SERVER_ARGS: &str = "PUMAS_TEST_FAKE_SD_SERVER_ARGS";

    /// Not a check of its own: stands in for `sd-server` when the test below
    /// runs this executable, and does nothing otherwise.
    #[cfg(unix)]
    #[test]
    fn fake_sd_server_process() {
        use std::io::{Read, Write};
        let Ok(args) = std::env::var(FAKE_SERVER_ARGS) else {
            return;
        };
        let args: Vec<&str> = args.lines().collect();
        let value = |name: &str| {
            let at = args.iter().position(|arg| *arg == name).unwrap();
            args[at + 1]
        };
        assert!(std::fs::read_dir(value("--model-dir"))
            .unwrap()
            .next()
            .is_none());
        let key = std::fs::read_to_string(value("--api-key-file")).unwrap();
        let address = format!("{}:{}", value("--listen-ip"), value("--listen-port"));
        let listener = std::net::TcpListener::bind(address).unwrap();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_ascii_lowercase();
            let bearer = format!("authorization: bearer {}", key.trim()).to_ascii_lowercase();
            let (status, body) = if request.contains(&bearer) {
                (
                    "200 OK",
                    r#"{"recipes":[{"id":"flux3-klein","name":"Klein","slots":[{"id":"vae","required":true}],"size_multiple":16}]}"#,
                )
            } else {
                ("401 Unauthorized", "{}")
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_installed_version_is_asked_once_for_its_recipes() {
        use std::os::unix::fs::PermissionsExt;
        let version = tempfile::tempdir().unwrap();
        let server = version
            .path()
            .join(pumas_library::sd_cpp_distribution::entry_relative_path());
        std::fs::create_dir_all(server.parent().unwrap()).unwrap();
        let write_server = |script: String| {
            std::fs::write(&server, script).unwrap();
            std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let starts = version.path().join("starts");
        write_server(format!(
            "#!/bin/sh\necho start >> '{}'\n{FAKE_SERVER_ARGS}=\"$(printf '%s\\n' \"$@\")\"\n\
             export {FAKE_SERVER_ARGS}\n\
             exec '{}' --exact sd_cpp_runtime::tests::fake_sd_server_process --nocapture\n",
            starts.display(),
            std::env::current_exe().unwrap().display()
        ));
        let runtimes = SdCppRuntimes::new(ProviderHttp::build(|builder| builder).unwrap());
        // What keeps the version installed is let go once its server is gone.
        let (hold, released) = tokio::sync::oneshot::channel::<()>();
        let recipes = runtimes
            .installed_recipes(version.path(), hold)
            .await
            .unwrap();
        assert_eq!(recipes[0].id, "flux3-klein");
        tokio::time::timeout(Duration::from_secs(20), released)
            .await
            .expect("the server is stopped once it answered")
            .unwrap_err();
        runtimes
            .installed_recipes(version.path(), ())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&starts).unwrap().lines().count(),
            1,
            "the same build is not started again"
        );

        // Another build is, and one that cannot start says why.
        write_server("#!/bin/sh\necho 'error: unknown argument: --model-dir'\nexit 1\n".into());
        let refused = runtimes
            .installed_recipes(version.path(), ())
            .await
            .unwrap_err();
        assert!(
            refused.contains("unknown argument: --model-dir"),
            "{refused}"
        );
    }

    /// Upstream's `minimax-h3-image` recipe, as its server reports it.
    fn minimax_h3_image() -> Recipe {
        serde_json::from_value(serde_json::json!({
            "id": "minimax-h3-image",
            "size_multiple": 32,
            "slots": [
                {"id": "diffusion_model", "required": true},
                {"id": "llm", "required": true},
                {"id": "llm_vision", "required": false},
                {"id": "embeddings_connectors", "required": false},
                {"id": "vae", "required": true}
            ],
            "effective_features": {"ref_images": true},
            "defaults": {"sampling_method": "euler", "cfg_scale": 1, "steps": 6}
        }))
        .unwrap()
    }

    #[test]
    fn a_minimax_declaration_with_the_combined_encoder_fills_the_recipe() {
        let recipe = minimax_h3_image();
        // The P-H3 encoder carries the vision tower and the text connector.
        let filled: HashSet<&str> = ["diffusion_model", "llm", "vae"].into();
        assert!(missing_slots(&recipe, &filled).is_empty());
        assert!(unknown_slots(&recipe, &filled).is_empty());
        // A plain encoder adds the separate pieces.
        let filled: HashSet<&str> = [
            "diffusion_model",
            "llm",
            "llm_vision",
            "embeddings_connectors",
            "vae",
        ]
        .into();
        assert!(unknown_slots(&recipe, &filled).is_empty());
        // Every slot the recipe names is one Pumas launches with an option.
        let vocabulary = pumas_library::model_library::components::runtime_slots("sd-cpp").unwrap();
        for slot in &recipe.slots {
            assert!(
                vocabulary
                    .slot(&slot.id)
                    .and_then(|spec| spec.option)
                    .is_some(),
                "{}",
                slot.id
            );
        }
    }

    #[test]
    fn facts_combine_the_recipe_and_the_loaded_model() {
        let facts = ServedFacts {
            endpoint: "http://127.0.0.1:1".into(),
            key: "k".into(),
            recipe: ltx(),
            capabilities: serde_json::from_value(serde_json::json!({
                "supported_modes": ["vid_gen"],
                "defaults_by_mode": {"vid_gen": {"width": 768, "height": 512, "fps": 25}},
                "features_by_mode": {"vid_gen": {"init_image": true, "end_image": true}},
                "limits": {"min_width": 64, "max_width": 4096}
            }))
            .unwrap(),
            audio: true,
        };
        assert!(facts.supports(Mode::Video) && !facts.supports(Mode::Image));
        assert!(facts.feature(Mode::Video, "init_image"));
        // The recipe does not enable end frames, so the model does not offer them.
        assert!(!facts.feature(Mode::Video, "end_image"));
        assert_eq!(facts.default_u32(Mode::Video, "fps"), Some(24));
        assert_eq!(facts.default_u32(Mode::Video, "width"), Some(768));
        assert_eq!(facts.size_multiple(), 32);
        assert_eq!(facts.frame_alignment(), (8, 1));
    }

    /// A loopback runtime that answers a job of `result_bytes` encoded bytes
    /// and accepts a submission with job id `id`.
    async fn fixture(result_bytes: usize, id: &'static str) -> String {
        use axum::{routing::get, routing::post, Json, Router};
        let job = move || async move {
            Json(serde_json::json!({
                "status": "completed",
                "result": {"images": [{"b64_json": "A".repeat(result_bytes)}]}
            }))
        };
        let submit = move || async move { Json(serde_json::json!({"id": id})) };
        let app = Router::new()
            .route("/sdcpp/v1/jobs/{id}", get(job))
            .route("/sdcpp/v1/img_gen", post(submit));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        endpoint
    }

    #[tokio::test]
    async fn a_job_past_the_byte_bound_and_a_job_id_that_is_a_path_are_refused() {
        let runtimes = SdCppRuntimes::new(reqwest::Client::new().into());
        let endpoint = fixture(4096, "job-1").await;
        let job = runtimes
            .job(&endpoint, "k", "job-1", 1 << 20)
            .await
            .unwrap();
        assert_eq!(job.status, "completed");
        assert_eq!(
            runtimes
                .job(&endpoint, "k", "job-1", 1024)
                .await
                .unwrap_err(),
            RuntimeError::TooLarge(1024)
        );
        let body = serde_json::json!({"prompt": "p"});
        assert_eq!(
            runtimes.submit(&endpoint, "k", Mode::Image, &body).await,
            Ok("job-1".to_string())
        );
        let endpoint = fixture(1, "a/b").await;
        assert!(matches!(
            runtimes.submit(&endpoint, "k", Mode::Image, &body).await,
            Err(RuntimeError::Malformed(_))
        ));
    }
}
