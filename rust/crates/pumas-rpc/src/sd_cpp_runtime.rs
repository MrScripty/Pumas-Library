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
use pumas_library::models::RuntimeProfileId;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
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
}

impl SdCppRuntimes {
    pub fn new(http: ProviderHttp) -> Self {
        Self {
            http,
            facts: Mutex::new(HashMap::new()),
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
