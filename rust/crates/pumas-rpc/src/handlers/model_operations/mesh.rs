//! Image-to-3D generation (ADR 0010) through a managed trellis.cpp runtime,
//! published into the generated-artifact store.
//!
//! `trellis-server` takes one `POST /generate` at a time and answers with the
//! whole GLB after several minutes. It has no progress, queue or cancel
//! endpoint, so this adapter:
//!
//! - admits one generation per runtime profile and refuses the next as busy
//!   (`capability_unavailable`), instead of queueing it unseen;
//! - streams progress from the server's own stage lines in its log
//!   ([`stages`]);
//! - cancels by restarting the process when the caller leaves: the server
//!   keeps computing otherwise. Nothing is published for a cancelled request;
//! - checks the GLB (glTF 2.0 with at least one mesh, counted from its
//!   accessors, [`glb`]) before the artifact store publishes it;
//! - after each generation, restarts the process when its resident memory is
//!   above the restart policy's limit ([`crate::trellis_runtime`]).
mod glb;
mod multipart;
mod stages;

use super::{error, reject, stream, types::*};
use crate::artifacts::{retention::Limit, ArtifactStore, PublishError};
use crate::handlers::artifacts::store;
use crate::handlers::engine_exit::EngineWatch;
use crate::handlers::serving_trellis;
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{Body, Bytes},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::StreamExt;
use pumas_library::models::{RuntimeLifecycleState, RuntimeProviderId, ServedModelStatus};
use pumas_library::trellis_cpp_distribution as trellis;
use std::path::{Path, PathBuf};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// How often the runtime log is read for progress while a generation runs.
const PROGRESS_POLL: Duration = Duration::from_millis(250);
/// The most runtime output read per poll; the rest is read on the next one.
const MAX_LOG_READ_BYTES: u64 = 1 << 20;
/// The longest runtime error body read for a failure reason.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// The staged file name the artifact store requires for a GLB.
const GLB_FILE: &str = "mesh.glb";
const GLB_MEDIA_TYPE: &str = "model/gltf-binary";

/// Whether a served model's trellis.cpp runtime can take a generation now:
/// its owned process runs at the served endpoint, answers `/health`, and the
/// weight files it loads are present.
pub(super) async fn runtime_ready(state: &AppState, served: &ServedModelStatus) -> bool {
    if served.provider != RuntimeProviderId::TrellisCpp {
        return false;
    }
    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return false;
    };
    let Ok(Some(owned)) = state.api.observe_owned_runtime_profile(&served.profile_id) else {
        return false;
    };
    if &owned.endpoint_url != endpoint || owned.state != RuntimeLifecycleState::Running {
        return false;
    }
    let Some(models_dir) = owned.model_path.clone() else {
        return false;
    };
    let complete =
        tokio::task::spawn_blocking(move || trellis::missing_model_files(&models_dir).is_empty())
            .await
            .unwrap_or(false);
    if !complete {
        return false;
    }
    // A server busy generating a mesh may answer `/health` late; that is not
    // a lost runtime. The owned process and its listener decide whether the
    // session is gone, so an unanswered probe keeps its last answer.
    let key = crate::handlers::runtime_probes::ProbeKey::new(&served.profile_id, &owned, "health");
    let Some((ok, provenance)) = state
        .runtime_probes
        .trellis_health
        .answer(
            key,
            serving_trellis::HEALTH_TIMEOUT,
            serving_trellis::health_answer(state, endpoint.as_str()),
        )
        .await
    else {
        return false;
    };
    ok && (provenance == crate::handlers::runtime_probes::Provenance::Answered
        || state
            .api
            .owned_runtime_profile_has_listener(&served.profile_id, &owned)
            .unwrap_or(false))
}

/// The options the trellis.cpp adapter accepts, with the image bounds.
pub(super) fn bounds() -> Vec<OptionBound> {
    let resolutions = trellis::RESOLUTIONS;
    let step = resolutions[0];
    std::iter::once(OptionBound {
        option: OptionName::Resolution,
        minimum: f64::from(step),
        maximum: f64::from(resolutions[resolutions.len() - 1]),
        multiple_of: Some(f64::from(step)),
        offset: None,
        default: None,
    })
    .chain(std::iter::once(super::bound(
        OptionName::Seed,
        0.,
        f64::from(u32::MAX),
    )))
    .chain(super::parts::image_bounds(1, false))
    .collect()
}

/// The named-value options the trellis.cpp adapter accepts. Only
/// `background_removal` has a default Pumas knows (`auto` sends nothing, as
/// omitting it does); the others fall back to the runtime's own default.
pub(super) fn choices() -> Vec<OptionChoices> {
    fn names<T: serde::Serialize>(values: &[T]) -> Vec<String> {
        values.iter().map(super::enum_name).collect()
    }
    vec![
        OptionChoices {
            option: ChoiceOptionName::BackgroundRemoval,
            values: names(&[
                MeshBackgroundRemoval::Auto,
                MeshBackgroundRemoval::Matting,
                MeshBackgroundRemoval::Threshold,
            ]),
            default: Some(super::enum_name(&MeshBackgroundRemoval::Auto)),
        },
        OptionChoices {
            option: ChoiceOptionName::UvUnwrap,
            values: names(&[MeshUvUnwrap::Atlas, MeshUvUnwrap::Box]),
            default: None,
        },
        OptionChoices {
            option: ChoiceOptionName::TextureFormat,
            values: names(&[MeshTextureFormat::Webp, MeshTextureFormat::Png]),
            default: None,
        },
    ]
}

/// A checked request, before its image is decoded.
#[derive(Debug, Clone, PartialEq)]
struct Prepared {
    encoding: ImageEncoding,
    seed: u32,
    /// The form fields sent to the server.
    fields: Vec<(&'static str, String)>,
    resolution: Option<u32>,
}

fn prepare(
    request: &OperationRequest,
    random_seed: impl FnOnce() -> u32,
) -> Result<(Prepared, String), Rejection> {
    let OperationOptions::MeshGeneration {
        seed,
        resolution,
        background_removal,
        uv_unwrap,
        texture_format,
    } = request.options
    else {
        return Err(Rejection::invalid("mesh_generation options are required"));
    };
    let (encoding, data) = match &request.input {
        OperationInput::Image {
            encoding,
            data_base64,
        } => (*encoding, data_base64.clone()),
        OperationInput::Prompt { parts }
            if parts.len() == 1 && matches!(parts[0], ContentPart::Image { role: None, .. }) =>
        {
            let ContentPart::Image {
                encoding,
                data_base64,
                role: None,
            } = &parts[0]
            else {
                unreachable!("matched an image part above")
            };
            (*encoding, data_base64.clone())
        }
        _ => {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "this image-to-3D model takes one image and no text",
            ))
        }
    };
    if let Some(resolution) = resolution {
        if !trellis::RESOLUTIONS.contains(&resolution) {
            return Err(Rejection::invalid(format!(
                "resolution must be one of {:?} for this runtime; got {resolution}",
                trellis::RESOLUTIONS
            )));
        }
    }
    let seed = seed.unwrap_or_else(random_seed);
    let mut fields = vec![("seed", seed.to_string())];
    if let Some(resolution) = resolution {
        fields.push(("resolution", resolution.to_string()));
    }
    match background_removal {
        // trellis.cpp's own default keeps an image's alpha, else mattes.
        None | Some(MeshBackgroundRemoval::Auto) => {}
        Some(MeshBackgroundRemoval::Matting) => fields.push(("bg_removal", "birefnet".into())),
        Some(MeshBackgroundRemoval::Threshold) => fields.push(("bg_removal", "threshold".into())),
    }
    match uv_unwrap {
        None => {}
        Some(MeshUvUnwrap::Atlas) => fields.push(("uv", "xatlas".into())),
        Some(MeshUvUnwrap::Box) => fields.push(("uv", "box".into())),
    }
    match texture_format {
        None => {}
        Some(MeshTextureFormat::Webp) => fields.push(("webp", "on".into())),
        Some(MeshTextureFormat::Png) => fields.push(("webp", "off".into())),
    }
    Ok((
        Prepared {
            encoding,
            seed,
            fields,
            resolution,
        },
        data,
    ))
}

/// A seed from the same randomness as artifact ids (a v4 UUID's random bits).
fn random_seed() -> u32 {
    let id = pumas_library::runtime_profiles::new_generated_artifact_id();
    u32::from_str_radix(&id[..8], 16).unwrap_or_default()
}

/// Why a generation ended without a published artifact.
enum Failure {
    /// The caller left; the runtime is restarted and nothing is published.
    CallerLeft,
    /// Pumas is shutting down.
    Shutdown,
    /// The response or rejection to report, and whether it was admitted.
    Report(Rejection, bool),
}

fn failure_status(rejection: &Rejection, admitted: bool) -> StatusCode {
    match (rejection.code, admitted) {
        (ErrorCode::InvalidRequest, false) => StatusCode::BAD_REQUEST,
        (ErrorCode::CapabilityUnavailable, false) => StatusCode::SERVICE_UNAVAILABLE,
        (ErrorCode::RequestLimit, _) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::BAD_GATEWAY,
    }
}

pub(super) async fn dispatch_mesh(
    state: Arc<AppState>,
    caller: &crate::access::Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: OperationRequest,
    served: &ServedModelStatus,
) -> Response {
    let id = Some(request.request_id.clone());
    let unavailable = |message: String| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            id.clone(),
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
            false,
        )
    };
    let (prepared, data) = match prepare(&request, random_seed) {
        Ok(prepared) => prepared,
        Err(rejection) => return reject(id, rejection),
    };
    // Decode once with the shared image primitive, off the async runtime.
    let encoding = prepared.encoding;
    let image = tokio::task::spawn_blocking(move || {
        super::parts::checked_image(encoding, &data)?;
        STANDARD
            .decode(data.as_bytes())
            .map_err(|_| Rejection::invalid("the image is not valid base64"))
    })
    .await;
    let image = match image {
        Ok(Ok(image)) => image,
        Ok(Err(rejection)) => return reject(id, rejection),
        Err(_) => return reject(id, Rejection::invalid("image decoding failed")),
    };
    let Some(endpoint) = served.endpoint_url.clone() else {
        return unavailable("the served 3D model has no trellis.cpp endpoint".into());
    };
    // The process serving the model now, and a signal that fires if it stops.
    let owned = match state.api.observe_owned_runtime_profile(&served.profile_id) {
        Ok(Some(owned))
            if owned.endpoint_url == endpoint && owned.state == RuntimeLifecycleState::Running =>
        {
            owned
        }
        _ => return unavailable("the trellis.cpp runtime for this model is not running".into()),
    };
    let Ok(stopped) = state
        .api
        .bind_owned_runtime_transport_stop(&served.profile_id, &owned)
    else {
        return unavailable("the trellis.cpp runtime for this model is not running".into());
    };
    let Some(admission) = state.trellis_runtimes.try_admit(&served.profile_id) else {
        return unavailable(
            "busy: the trellis.cpp runtime serializes generations and is running another one \
             (or restarting after one); retry when it finishes"
                .into(),
        );
    };
    let store = store(&state).made_by(caller);
    let (artifact_id, staging) = match store.stage().await {
        Ok(staged) => staged,
        Err(error) => {
            return unavailable(format!(
                "the generated-artifact store cannot stage output: {}",
                error.kind()
            ))
        }
    };
    let max_bytes = match store.retention().await {
        Ok((policy, _)) => match policy.max_bytes {
            Limit::Active { value, .. } => Some(value),
            Limit::Unavailable(_) => None,
        },
        Err(_) => None,
    };
    let log = serving_trellis::log_path(&state, &served.profile_id).await;
    let log_start = match &log {
        Some(log) => tokio::fs::metadata(log).await.map(|m| m.len()).unwrap_or(0),
        None => 0,
    };
    let (events, received) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let _ = events.send(StreamEvent::Started {
        contract_version: CONTRACT_VERSION,
        request_id: request.request_id.clone(),
        capability: request.capability,
        model: request.model.clone(),
        profile: served.profile_id.as_str().to_owned(),
    });
    let generation = Generation {
        state: state.clone(),
        served: served.clone(),
        request: request.clone(),
        prepared,
        image,
        endpoint: endpoint.as_str().to_owned(),
        pid: owned.pid,
        process_generation: owned.generation,
        store,
        artifact_id,
        staging,
        max_bytes,
        log,
        log_start,
        stopped,
        engine: EngineWatch::new(&state, served),
        events,
    };
    // The task owns the generation, the admission and any restart after it.
    tokio::spawn(generation.run(admission));
    if request.stream {
        return sse(received);
    }
    finite(id, disconnect, received).await
}

/// Stream the task's events until its terminal one.
fn sse(received: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>) -> Response {
    let body = futures::stream::unfold((received, false), |(mut received, done)| async move {
        if done {
            return None;
        }
        let event = received.recv().await?;
        let terminal = matches!(
            event,
            StreamEvent::Completed { .. } | StreamEvent::Failed { .. }
        );
        Some((
            Ok::<Bytes, Infallible>(stream::encode(&event)),
            (received, terminal),
        ))
    });
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(body),
    )
        .into_response()
}

/// Wait for the terminal event. A disconnect drops the receiver, which the
/// task observes as the caller leaving.
async fn finite(
    id: Option<String>,
    disconnect: Option<Extension<RequestDisconnect>>,
    mut received: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
) -> Response {
    let terminal = async {
        while let Some(event) = received.recv().await {
            match event {
                StreamEvent::Completed {
                    request_id,
                    result: Some(result),
                    ..
                } => {
                    return Json(OperationResponse {
                        contract_version: CONTRACT_VERSION,
                        request_id,
                        result,
                    })
                    .into_response()
                }
                StreamEvent::Failed { error: failed, .. } => {
                    let admitted = failed.outcome == Outcome::Unknown;
                    let rejection = Rejection::new(failed.code, failed.message);
                    return error(
                        failure_status(&rejection, admitted),
                        id.clone(),
                        rejection,
                        admitted,
                    );
                }
                _ => {}
            }
        }
        error(
            StatusCode::BAD_GATEWAY,
            id.clone(),
            ErrorCode::TransportLost,
            true,
        )
    };
    tokio::select! {
        biased;
        () = async { match disconnect { Some(Extension(signal)) => signal.disconnected().await, None => std::future::pending().await } } => {
            error(StatusCode::BAD_GATEWAY, id.clone(), ErrorCode::TransportLost, true)
        }
        response = terminal => response,
    }
}

/// How a generation ended, for the restart decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Completed,
    CallerLeft,
    Shutdown,
    Failed,
}

/// Why the server must restart once a generation ended, if it must. A caller
/// that left leaves the server computing, so it always restarts. Any other
/// generation that reached the server, published or failed, can have grown
/// its memory, so `memory` decides; a process that already stopped and a
/// shutdown restart nothing.
fn restart_reason(
    ended: Ended,
    runtime_stopped: bool,
    memory: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match ended {
        Ended::Shutdown => None,
        Ended::CallerLeft => {
            Some("the caller left and trellis.cpp cannot cancel a generation".to_string())
        }
        Ended::Completed | Ended::Failed if runtime_stopped => None,
        Ended::Completed | Ended::Failed => memory(),
    }
}

struct Generation {
    state: Arc<AppState>,
    served: ServedModelStatus,
    request: OperationRequest,
    prepared: Prepared,
    image: Vec<u8>,
    endpoint: String,
    pid: Option<u32>,
    /// The launch generation of the process the generation runs on; a
    /// restart applies to that process only.
    process_generation: u64,
    store: ArtifactStore,
    artifact_id: String,
    staging: PathBuf,
    max_bytes: Option<u64>,
    log: Option<PathBuf>,
    log_start: u64,
    stopped: tokio::sync::watch::Receiver<bool>,
    engine: EngineWatch,
    events: tokio::sync::mpsc::UnboundedSender<StreamEvent>,
}

impl Generation {
    async fn run(mut self, admission: tokio::sync::OwnedMutexGuard<()>) {
        let request_id = self.request.request_id.clone();
        let closed = self.events.clone();
        let mut stopped = self.stopped.clone();
        let shutdown = self.state.shutdown_request.clone();
        let outcome = tokio::select! {
            biased;
            () = shutdown.requested() => Err(Failure::Shutdown),
            () = closed.closed() => Err(Failure::CallerLeft),
            () = async { let _ = stopped.wait_for(|stopped| *stopped).await; } => Err(Failure::Report(
                Rejection::new(ErrorCode::ProviderFailure, "the trellis.cpp runtime stopped during the generation; inspect its runtime log"),
                true,
            )),
            result = self.generate() => result,
        };
        let published = match outcome {
            Ok(facts) => self.publish(facts).await,
            Err(failure) => Err(failure),
        };
        let ended = match published {
            Ok(result) => {
                // A caller that left while the mesh was being published never
                // learns its id, so the artifact is removed instead.
                if let Err(unsent) = self.events.send(StreamEvent::Completed {
                    request_id,
                    finish_reason: None,
                    result: Some(result),
                }) {
                    if let StreamEvent::Completed {
                        result: Some(OperationResult::Mesh { artifact, .. }),
                        ..
                    } = unsent.0
                    {
                        let _ = self.store.delete(&artifact.id).await;
                    }
                }
                Ended::Completed
            }
            Err(Failure::CallerLeft) => {
                self.store.discard(&self.artifact_id).await;
                Ended::CallerLeft
            }
            Err(Failure::Shutdown) => {
                self.store.discard(&self.artifact_id).await;
                let _ = self.events.send(StreamEvent::Failed {
                    request_id,
                    error: OperationError::new(ErrorCode::TransportLost.into(), true),
                });
                Ended::Shutdown
            }
            Err(Failure::Report(rejection, admitted)) => {
                self.store.discard(&self.artifact_id).await;
                let rejection = self.engine.explain(rejection).await;
                let _ = self.events.send(StreamEvent::Failed {
                    request_id,
                    error: OperationError::new(rejection, admitted),
                });
                Ended::Failed
            }
        };
        let runtime_stopped = *self.stopped.borrow();
        if let Some(reason) =
            restart_reason(ended, runtime_stopped, || self.memory_restart_reason())
        {
            tracing::info!(
                model_id = %self.served.model_id,
                reason = reason.as_str(),
                "restarting trellis.cpp"
            );
            match serving_trellis::restart(&self.state, &self.served, self.process_generation).await
            {
                Ok(serving_trellis::Restart::Restarted) => {}
                Ok(serving_trellis::Restart::Superseded) => tracing::info!(
                    model_id = %self.served.model_id,
                    "trellis.cpp was stopped or replaced before its restart; not restarted"
                ),
                Err(error) => tracing::warn!(
                    model_id = %self.served.model_id,
                    error = error.as_str(),
                    "trellis.cpp did not restart; serve the model again"
                ),
            }
            // It was neither loaded nor gone until now.
            self.state.request_scheduler.look_again();
        }
        drop(admission);
    }

    /// Why the server must restart after this generation, if it must.
    fn memory_restart_reason(&self) -> Option<String> {
        let rss = self
            .pid
            .and_then(pumas_library::system::memory::process_resident_bytes);
        let reason = self.state.trellis_runtimes.policy().restart_reason(rss);
        reason.map(|reason| format!("after a generation {reason}"))
    }

    /// Send the request, report progress from the runtime log meanwhile, and
    /// write the GLB into staging.
    async fn generate(&mut self) -> Result<glb::GlbFacts, Failure> {
        let boundary = format!(
            "pumas-{}",
            pumas_library::runtime_profiles::new_generated_artifact_id()
        );
        let (file_name, media_type) = match self.prepared.encoding {
            ImageEncoding::Png => ("input.png", "image/png"),
            ImageEncoding::Jpeg => ("input.jpg", "image/jpeg"),
        };
        let form = multipart::form(
            &boundary,
            (file_name, media_type, &self.image),
            &self.prepared.fields,
        )
        .map_err(|reason| Failure::Report(Rejection::invalid(reason), false))?;
        self.image = Vec::new();
        let url = format!("{}/generate", self.endpoint.trim_end_matches('/'));
        let send = self
            .state
            .trellis_runtimes
            .client(&self.endpoint)
            .post(url)
            .header(header::CONTENT_TYPE, form.content_type)
            .body(form.body)
            .send();
        let target = self.staging.join(GLB_FILE);
        let max_bytes = self.max_bytes;
        let receive = async move {
            let response = send
                .await
                .map_err(|_| Failure::Report(ErrorCode::TransportLost.into(), true))?;
            receive(response, &target, max_bytes).await
        };
        tokio::pin!(receive);
        let mut parser = stages::StageParser::default();
        let mut offset = self.log_start;
        let mut poll = tokio::time::interval(PROGRESS_POLL);
        let received = loop {
            tokio::select! {
                result = &mut receive => break result,
                _ = poll.tick() => self.report_progress(&mut parser, &mut offset).await,
            }
        };
        self.report_progress(&mut parser, &mut offset).await;
        received?;
        let path = self.staging.join(GLB_FILE);
        tokio::task::spawn_blocking(move || glb::inspect_file(&path))
            .await
            .map_err(|_| Failure::Report(ErrorCode::InvalidProviderResult.into(), true))?
            .and_then(|facts| {
                if facts.faces == 0 {
                    Err("the GLB's meshes have no faces".to_string())
                } else {
                    Ok(facts)
                }
            })
            .map_err(|reason| {
                tracing::warn!(reason = reason.as_str(), "trellis.cpp output was refused");
                Failure::Report(
                    Rejection::new(
                        ErrorCode::InvalidProviderResult,
                        format!("trellis.cpp returned an invalid GLB: {reason}"),
                    ),
                    true,
                )
            })
    }

    /// Read the runtime output written since the last poll into progress.
    async fn report_progress(&self, parser: &mut stages::StageParser, offset: &mut u64) {
        let Some(log) = &self.log else { return };
        let Ok(bytes) = read_from(log, offset).await else {
            return;
        };
        for progress in parser.push(&bytes) {
            let _ = self.events.send(StreamEvent::Progress {
                request_id: self.request.request_id.clone(),
                phase: progress.phase,
                step: progress.step,
                total_steps: progress.total_steps,
            });
        }
    }

    async fn publish(&self, facts: glb::GlbFacts) -> Result<OperationResult, Failure> {
        let rss = self
            .pid
            .and_then(pumas_library::system::memory::process_resident_bytes);
        let record = self
            .store
            .publish(
                &self.artifact_id,
                GLB_FILE,
                GLB_MEDIA_TYPE,
                serde_json::json!({
                    "capability": "mesh_generation",
                    "model": self.request.model,
                    "runtime": "trellis.cpp",
                    "seed": self.prepared.seed,
                    "resolution": self.prepared.resolution,
                    "vertices": facts.vertices,
                    "faces": facts.faces,
                    "meshes": facts.meshes,
                    "materials": facts.materials,
                    "textures": facts.textures,
                    "extensions_used": facts.extensions_used,
                    "runtime_rss_bytes": rss,
                }),
            )
            .await
            .map_err(|error| match error {
                PublishError::Invalid(reason) => {
                    tracing::warn!(reason, "trellis.cpp output was refused by the store");
                    Failure::Report(ErrorCode::InvalidProviderResult.into(), true)
                }
                PublishError::Io(reason) => Failure::Report(
                    Rejection::new(
                        ErrorCode::ProviderFailure,
                        format!("the generated mesh could not be stored: {reason}"),
                    ),
                    true,
                ),
            })?;
        Ok(OperationResult::Mesh {
            artifact: ArtifactRef {
                id: record.id,
                media_type: record.media_type,
                bytes: record.bytes,
                sha256: record.sha256,
            },
            vertices: facts.vertices,
            faces: facts.faces,
            seed: self.prepared.seed,
        })
    }
}

/// Write a successful response's GLB to `target`, within `max_bytes`; turn a
/// refusal into the runtime's own reason.
async fn receive(
    response: reqwest::Response,
    target: &Path,
    max_bytes: Option<u64>,
) -> Result<(), Failure> {
    let status = response.status();
    if !status.is_success() {
        let body = bounded_body(response).await;
        let reason = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("error")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        let reason = crate::public_text::public_reason_within(reason.trim(), 512);
        return Err(if status.is_client_error() {
            Failure::Report(
                Rejection::invalid(format!("trellis.cpp refused the request: {reason}")),
                false,
            )
        } else {
            Failure::Report(
                Rejection::new(
                    ErrorCode::ProviderFailure,
                    format!(
                        "trellis.cpp failed to generate the mesh ({}): {reason}",
                        status.as_u16()
                    ),
                ),
                true,
            )
        });
    }
    let declared = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if !declared.starts_with(GLB_MEDIA_TYPE) {
        return Err(Failure::Report(
            Rejection::new(
                ErrorCode::InvalidProviderResult,
                format!("trellis.cpp answered {declared:?}, not {GLB_MEDIA_TYPE}"),
            ),
            true,
        ));
    }
    let io = |error: std::io::Error| {
        Failure::Report(
            Rejection::new(
                ErrorCode::ProviderFailure,
                format!("the generated mesh could not be staged: {}", error.kind()),
            ),
            true,
        )
    };
    let mut file = tokio::fs::File::create(target).await.map_err(io)?;
    let mut written: u64 = 0;
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| Failure::Report(ErrorCode::TransportLost.into(), true))?;
        written = written.saturating_add(chunk.len() as u64);
        if max_bytes.is_some_and(|max| written > max) {
            return Err(Failure::Report(
                Rejection::new(
                    ErrorCode::ResponseLimit,
                    format!(
                        "the generated mesh exceeds the artifact store's size limit of {} bytes",
                        max_bytes.unwrap_or_default()
                    ),
                ),
                true,
            ));
        }
        file.write_all(&chunk).await.map_err(io)?;
    }
    file.sync_all().await.map_err(io)?;
    Ok(())
}

async fn bounded_body(response: reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = MAX_ERROR_BODY_BYTES - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() == MAX_ERROR_BODY_BYTES {
            break;
        }
    }
    body
}

/// The bytes appended to `log` since `offset`, at most [`MAX_LOG_READ_BYTES`].
async fn read_from(log: &Path, offset: &mut u64) -> std::io::Result<Vec<u8>> {
    let mut file = tokio::fs::File::open(log).await?;
    let length = file.metadata().await?.len();
    if length < *offset {
        // A new process truncated the log.
        *offset = 0;
    }
    file.seek(std::io::SeekFrom::Start(*offset)).await?;
    let mut bytes = Vec::new();
    file.take(MAX_LOG_READ_BYTES)
        .read_to_end(&mut bytes)
        .await?;
    *offset += bytes.len() as u64;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(input: OperationInput, options: OperationOptions) -> OperationRequest {
        OperationRequest {
            contract_version: 1,
            request_id: "m".into(),
            model: "trellis".into(),
            profile: None,
            capability: Capability::MeshGeneration,
            input,
            output: OutputFormat::MeshArtifact,
            options,
            stream: false,
        }
    }

    fn options(seed: Option<u32>, resolution: Option<u32>) -> OperationOptions {
        OperationOptions::MeshGeneration {
            seed,
            resolution,
            background_removal: Some(MeshBackgroundRemoval::Matting),
            uv_unwrap: Some(MeshUvUnwrap::Box),
            texture_format: Some(MeshTextureFormat::Png),
        }
    }

    fn image() -> OperationInput {
        OperationInput::Image {
            encoding: ImageEncoding::Png,
            data_base64: "AA==".into(),
        }
    }

    #[test]
    fn options_become_the_runtime_form_fields_and_a_reported_seed() {
        let (prepared, data) =
            prepare(&request(image(), options(Some(42), Some(1024))), || 7).unwrap();
        assert_eq!(data, "AA==");
        assert_eq!(prepared.seed, 42);
        assert_eq!(
            prepared.fields,
            [
                ("seed", "42".to_string()),
                ("resolution", "1024".into()),
                ("bg_removal", "birefnet".into()),
                ("uv", "box".into()),
                ("webp", "off".into()),
            ]
        );
        // An omitted seed is chosen by Pumas and sent, so the result reports it.
        let (prepared, _) = prepare(&request(image(), options(None, None)), || 7).unwrap();
        assert_eq!(prepared.seed, 7);
        assert_eq!(prepared.fields[0], ("seed", "7".to_string()));
        assert!(!prepared
            .fields
            .iter()
            .any(|(name, _)| *name == "resolution"));
    }

    #[test]
    fn undeclared_resolutions_and_text_are_refused() {
        let refused = prepare(&request(image(), options(None, Some(768))), || 0).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidRequest);
        assert!(refused.message.contains("[512, 1024, 1536]"));
        let text = OperationInput::Text {
            text: "a goblin".into(),
        };
        assert_eq!(
            prepare(&request(text, options(None, None)), || 0)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedModality
        );
    }

    #[test]
    fn failed_generations_restart_for_memory_unless_the_process_stopped() {
        let above = || Some("above the limit".to_string());
        assert_eq!(
            restart_reason(Ended::Failed, false, above).as_deref(),
            Some("above the limit")
        );
        assert_eq!(
            restart_reason(Ended::Completed, false, above).as_deref(),
            Some("above the limit")
        );
        assert_eq!(restart_reason(Ended::Failed, false, || None), None);
        // A stopped process and a shutdown never restart; memory is not read.
        for ended in [Ended::Failed, Ended::Completed] {
            assert_eq!(restart_reason(ended, true, || unreachable!()), None);
        }
        assert_eq!(
            restart_reason(Ended::Shutdown, false, || unreachable!()),
            None
        );
        assert!(restart_reason(Ended::CallerLeft, false, || unreachable!()).is_some());
    }

    #[test]
    fn bounds_declare_the_runtime_resolutions_and_seed() {
        let bounds = bounds();
        let resolution = bounds
            .iter()
            .find(|bound| matches!(bound.option, OptionName::Resolution))
            .unwrap();
        assert_eq!(
            (
                resolution.minimum,
                resolution.maximum,
                resolution.multiple_of
            ),
            (512., 1536., Some(512.))
        );
        assert!(bounds
            .iter()
            .any(|bound| matches!(bound.option, OptionName::Seed)));
        assert!(bounds
            .iter()
            .any(|bound| matches!(bound.option, OptionName::ImageBytes)));
    }

    #[test]
    fn choices_declare_every_named_value_the_request_accepts() {
        let choices = serde_json::to_value(choices()).unwrap();
        assert_eq!(
            choices,
            serde_json::json!([
                {"option": "background_removal", "values": ["auto", "matting", "threshold"], "default": "auto"},
                {"option": "uv_unwrap", "values": ["atlas", "box"]},
                {"option": "texture_format", "values": ["webp", "png"]},
            ])
        );
        // Every declared value is one a request can carry.
        for choice in choices.as_array().unwrap() {
            for value in choice["values"].as_array().unwrap() {
                let mut options = serde_json::json!({"kind": "mesh_generation"});
                options[choice["option"].as_str().unwrap()] = value.clone();
                serde_json::from_value::<OperationOptions>(options).unwrap();
            }
        }
    }

    /// A stand-in `trellis-server` `/generate` with each answer the adapter
    /// must handle.
    async fn stub_runtime() -> (String, tokio::sync::oneshot::Sender<()>) {
        use axum::routing::post;
        let glb = glb::synthetic(
            &serde_json::json!({"asset": {"version": "2.0"},
                "accessors": [{"count": 3}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            &[0; 4],
        );
        let failed = r#"{"error":"CUDA error: out of memory"}"#;
        let app = axum::Router::new()
            .route(
                "/ok",
                post(move || async move { ([(header::CONTENT_TYPE, GLB_MEDIA_TYPE)], glb) }),
            )
            .route(
                "/failed",
                post(move || async move {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        [(header::CONTENT_TYPE, "application/json")],
                        failed,
                    )
                }),
            )
            .route(
                "/refused",
                post(|| async {
                    (
                        StatusCode::BAD_REQUEST,
                        "model must be trellis or pixal3d\n",
                    )
                }),
            )
            .route(
                "/json",
                post(|| async { ([(header::CONTENT_TYPE, "application/json")], "{}") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        (base, stop)
    }

    fn reported(result: Result<(), Failure>) -> (ErrorCode, String, bool) {
        match result {
            Err(Failure::Report(rejection, admitted)) => {
                (rejection.code, rejection.message, admitted)
            }
            Err(_) => panic!("unexpected failure kind"),
            Ok(()) => panic!("expected a failure"),
        }
    }

    #[tokio::test]
    async fn runtime_answers_are_staged_or_refused_with_the_runtimes_reason() {
        let (base, stop) = stub_runtime().await;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(GLB_FILE);
        let client = reqwest::Client::new();
        let call = |path: &str| client.post(format!("{base}{path}")).send();

        assert!(receive(call("/ok").await.unwrap(), &target, None)
            .await
            .is_ok());
        let facts = glb::inspect_file(&target).unwrap();
        assert_eq!((facts.vertices, facts.faces), (3, 1));

        let (code, message, admitted) =
            reported(receive(call("/failed").await.unwrap(), &target, None).await);
        assert_eq!(code, ErrorCode::ProviderFailure);
        assert!(message.contains("CUDA error: out of memory") && message.contains("500"));
        assert!(admitted);

        let (code, message, admitted) =
            reported(receive(call("/refused").await.unwrap(), &target, None).await);
        assert_eq!(code, ErrorCode::InvalidRequest);
        assert!(message.contains("model must be trellis") && !admitted);

        let (code, _, _) = reported(receive(call("/json").await.unwrap(), &target, None).await);
        assert_eq!(code, ErrorCode::InvalidProviderResult);

        // A mesh larger than the store's size limit is not staged whole.
        let (code, message, _) =
            reported(receive(call("/ok").await.unwrap(), &target, Some(8)).await);
        assert_eq!(code, ErrorCode::ResponseLimit);
        assert!(message.contains("size limit of 8 bytes"));
        stop.send(()).unwrap();
    }

    #[tokio::test]
    async fn the_log_is_read_from_the_offset_and_restarts_after_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("runtime.log");
        std::fs::write(&log, b"before\n[1/6] preprocess\n").unwrap();
        let mut offset = 7;
        assert_eq!(
            read_from(&log, &mut offset).await.unwrap(),
            b"[1/6] preprocess\n"
        );
        assert_eq!(offset, 24);
        assert!(read_from(&log, &mut offset).await.unwrap().is_empty());
        std::fs::write(&log, b"new\n").unwrap();
        assert_eq!(read_from(&log, &mut offset).await.unwrap(), b"new\n");
    }
}
