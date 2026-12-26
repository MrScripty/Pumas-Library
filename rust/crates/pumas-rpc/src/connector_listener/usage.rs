//! Per-session shared-call counts and token totals, and the response body
//! that names the model by its shared alias and records the call's outcome.

use super::ConnectorEndpoint;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// How a shared call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CallOutcome {
    /// The pipeline answered with success and the answer was delivered.
    Completed,
    /// The pipeline answered with an error, or the answer broke off.
    Failed,
    /// The caller left, the owner's generation could not run beside it, or
    /// the listener shut down before the answer was delivered.
    Cancelled,
    /// Refused by the listener's policy (a model not shared or not served,
    /// a refused field).
    Refused,
    /// Refused because the box was busy with the owner's work or closed.
    Busy,
}

/// One endpoint's shared calls with one outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct EndpointCallCount {
    pub(crate) endpoint: ConnectorEndpoint,
    pub(crate) outcome: CallOutcome,
    pub(crate) count: u64,
}

#[derive(Default)]
struct Totals {
    calls: BTreeMap<(ConnectorEndpoint, CallOutcome), u64>,
    tokens_in: u64,
    tokens_out: u64,
}

/// This session's totals.
pub(crate) struct UsageTotals {
    totals: Mutex<Totals>,
    /// How many calls are recorded: each record changes it, so a watcher
    /// (the supervisor, which persists usage) wakes for every call.
    recorded: watch::Sender<u64>,
}

impl Default for UsageTotals {
    fn default() -> Self {
        Self {
            totals: Mutex::default(),
            recorded: watch::Sender::new(0),
        }
    }
}

impl UsageTotals {
    pub(crate) fn record(&self, endpoint: ConnectorEndpoint, outcome: CallOutcome, tokens: Tokens) {
        {
            let mut totals = self
                .totals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *totals.calls.entry((endpoint, outcome)).or_default() += 1;
            totals.tokens_in = totals.tokens_in.saturating_add(tokens.input.unwrap_or(0));
            totals.tokens_out = totals.tokens_out.saturating_add(tokens.output.unwrap_or(0));
        }
        // After the totals hold the call, so a watcher reads it.
        self.recorded.send_modify(|count| *count += 1);
    }

    /// Changes each time a call is recorded.
    pub(crate) fn watch(&self) -> watch::Receiver<u64> {
        self.recorded.subscribe()
    }

    pub(crate) fn snapshot(&self) -> (Vec<EndpointCallCount>, u64, u64) {
        let totals = self
            .totals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let calls = totals
            .calls
            .iter()
            .map(|(&(endpoint, outcome), &count)| EndpointCallCount {
                endpoint,
                outcome,
                count,
            })
            .collect();
        (calls, totals.tokens_in, totals.tokens_out)
    }
}

/// Tokens the pipeline reported for one call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub(crate) input: Option<u64>,
    pub(crate) output: Option<u64>,
}

impl Tokens {
    /// The `usage` of a JSON answer: OpenAI's `prompt_tokens` and
    /// `completion_tokens`, or `input_tokens` and `output_tokens`.
    fn from_answer(answer: &Value) -> Option<Self> {
        let usage = answer.get("usage")?.as_object()?;
        let read = |names: [&str; 2]| names.iter().find_map(|name| usage.get(*name)?.as_u64());
        let tokens = Self {
            input: read(["prompt_tokens", "input_tokens"]),
            output: read(["completion_tokens", "output_tokens"]),
        };
        (tokens.input.is_some() || tokens.output.is_some()).then_some(tokens)
    }
}

/// How the answer body is read: one JSON document, server-sent events, or
/// opaque bytes (audio).
enum Shape {
    Json(Vec<u8>),
    Events(crate::handlers::SseModelEcho),
    Opaque,
}

/// What the response body needs to finish the call's record.
pub(crate) struct CallRecord {
    pub(crate) endpoint: ConnectorEndpoint,
    pub(crate) alias: String,
    pub(crate) success: bool,
    pub(crate) preempted: Arc<AtomicBool>,
    pub(crate) shared: Arc<super::Shared>,
    /// Stops the preemption watcher when the body ends or is dropped.
    pub(crate) watcher: tokio::task::AbortHandle,
    /// Told when the owner's generation cannot run beside this call.
    pub(crate) preempt: watch::Receiver<bool>,
}

/// Counts the call in flight, overall and for its model, until it ends.
pub(crate) struct InFlight(pub(crate) Arc<super::Shared>, String);

impl InFlight {
    /// Count the call and say how many shared calls on its model were
    /// already running, read and incremented under one lock.
    pub(crate) fn enter(shared: Arc<super::Shared>, served_id: String) -> (Self, usize) {
        let ahead = {
            let mut per_model = shared
                .per_model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let count = per_model.entry(served_id.clone()).or_default();
            *count += 1;
            *count - 1
        };
        shared.in_flight.send_modify(|count| *count += 1);
        (Self(shared, served_id), ahead)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut per_model = self
            .0
            .per_model
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = per_model.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                per_model.remove(&self.1);
            }
        }
        drop(per_model);
        self.0
            .in_flight
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// What a shared caller is told when an answer breaks off. An engine's own
/// words can hold a local path.
fn failed() -> Value {
    json!({"error": {"code": "call_failed", "message": "The model could not finish this answer."}})
}

/// Whether an engine's answer is an error, in any of the shapes engines use.
fn is_error(answer: &Value) -> bool {
    !answer.is_object()
        || answer.get("error").is_some_and(|error| !error.is_null())
        || answer["object"] == "error"
        || answer["type"] == "error"
}

/// Whether an event of an engine is part of an answer. The caller does not get
/// one that is not.
fn is_answer(data: &[u8]) -> bool {
    data == b"[DONE]" || serde_json::from_slice(data).is_ok_and(|event| !is_error(&event))
}

/// The complete `lines` of a local engine's event stream, without what the
/// engine says about itself: its errors and comments.
fn local_events(lines: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines.split_inclusive(|byte| *byte == b'\n') {
        let content = line.trim_ascii();
        if let Some(data) = content.strip_prefix(b"data:") {
            if is_answer(data.trim_ascii()) {
                out.extend_from_slice(line);
            } else {
                out.extend_from_slice(format!("data: {}\n", failed()).as_bytes());
            }
        } else if content.starts_with(b":") {
            // It keeps the connection open.
            out.extend_from_slice(b":\n");
        } else if content.is_empty() || is_event_name(content) {
            out.extend_from_slice(line);
        }
    }
    out
}

fn is_event_name(line: &[u8]) -> bool {
    line.strip_prefix(b"event:").is_some_and(|name| {
        name.trim_ascii()
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
    })
}

struct Recorder {
    record: CallRecord,
    tokens: Tokens,
    finished: bool,
    _in_flight: InFlight,
}

impl Recorder {
    fn finish(&mut self, outcome: CallOutcome) {
        if !self.finished {
            self.finished = true;
            self.record.watcher.abort();
            self.record
                .shared
                .usage
                .record(self.record.endpoint, outcome, self.tokens);
        }
    }

    fn scan_events(&mut self, lines: &[u8]) {
        for line in lines.split(|byte| *byte == b'\n') {
            let Some(payload) = line.trim_ascii().strip_prefix(b"data:") else {
                continue;
            };
            let payload = payload.trim_ascii();
            self.record.success &= is_answer(payload);
            if let Ok(answer) = serde_json::from_slice::<Value>(payload) {
                if let Some(tokens) = Tokens::from_answer(&answer) {
                    self.tokens = tokens;
                }
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Dropped before its end: the caller left or the call was cut off.
        self.finish(CallOutcome::Cancelled);
    }
}

/// The pipeline's answer, with `model` named by the shared alias, recorded
/// when its body ends (or cancelled when it is dropped first).
pub(crate) fn shared_answer(
    headers: &HeaderMap,
    body: Body,
    record: CallRecord,
    in_flight: InFlight,
) -> Body {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let shape = if content_type.starts_with("text/event-stream") {
        Shape::Events(crate::handlers::SseModelEcho::new(record.alias.clone()))
    } else if content_type.starts_with("application/json") {
        Shape::Json(Vec::new())
    } else {
        Shape::Opaque
    };
    let recorder = Recorder {
        record,
        tokens: Tokens::default(),
        finished: false,
        _in_flight: in_flight,
    };
    let stream = futures::stream::try_unfold(
        (Some(body.into_data_stream()), shape, recorder),
        |(stream, mut shape, mut recorder)| async move {
            let Some(mut stream) = stream else {
                return Ok(None);
            };
            loop {
                let mut preempt = recorder.record.preempt.clone();
                let chunk = tokio::select! {
                    biased;
                    _ = preempt.wait_for(|preempted| *preempted) => {
                        recorder.finish(CallOutcome::Cancelled);
                        return Err(std::io::Error::other("the shared call was cancelled for the owner's work"));
                    }
                    chunk = stream.next() => chunk,
                };
                match chunk {
                    Some(Ok(chunk)) => match &mut shape {
                        Shape::Opaque => return Ok(Some((chunk, (Some(stream), shape, recorder)))),
                        Shape::Json(buffer) => buffer.extend_from_slice(&chunk),
                        Shape::Events(echo) => {
                            let out = echo.push(&chunk);
                            recorder.scan_events(&out);
                            let out = local_events(&out);
                            if !out.is_empty() {
                                return Ok(Some((
                                    Bytes::from(out),
                                    (Some(stream), shape, recorder),
                                )));
                            }
                        }
                    },
                    Some(Err(error)) => {
                        let outcome = if recorder.record.preempted.load(Ordering::SeqCst) {
                            CallOutcome::Cancelled
                        } else {
                            CallOutcome::Failed
                        };
                        recorder.finish(outcome);
                        return Err(std::io::Error::other(error.to_string()));
                    }
                    None => {
                        let rest = match &mut shape {
                            Shape::Opaque => Vec::new(),
                            Shape::Json(buffer) => {
                                let buffer = std::mem::take(buffer);
                                let answer: Value =
                                    serde_json::from_slice(&buffer).unwrap_or_default();
                                if let Some(tokens) = Tokens::from_answer(&answer) {
                                    recorder.tokens = tokens;
                                }
                                if is_error(&answer) {
                                    recorder.record.success = false;
                                    failed().to_string().into_bytes()
                                } else {
                                    crate::handlers::echo_in_json(&buffer, &recorder.record.alias)
                                        .unwrap_or(buffer)
                                }
                            }
                            Shape::Events(echo) => {
                                let rest = echo.finish();
                                recorder.scan_events(&rest);
                                local_events(&rest)
                            }
                        };
                        let outcome = if recorder.record.success {
                            CallOutcome::Completed
                        } else {
                            CallOutcome::Failed
                        };
                        recorder.finish(outcome);
                        if rest.is_empty() {
                            return Ok(None);
                        }
                        return Ok(Some((Bytes::from(rest), (None, shape, recorder))));
                    }
                }
            }
        },
    );
    Body::from_stream(stream)
}
