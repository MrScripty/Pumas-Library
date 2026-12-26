//! A shared call's record in the usage ledger, and the response body that
//! names the model by its shared alias and ends the record.

use super::ConnectorEndpoint;
use crate::access::{capability_names, Caller};
use crate::request_record::{AnswerEnd, Ending, RequestRecord};
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, StatusCode};
use futures::StreamExt;
use pumas_library::usage::{ConnectorScope, Outcome, RequestStart, UsageLedger};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::watch;

/// Where a listener's calls are recorded: the usage ledger, as one enrolment
/// and session of one connector.
#[derive(Clone, Debug)]
pub(crate) struct ListenerUsage {
    pub(crate) ledger: UsageLedger,
    pub(crate) scope: ConnectorScope,
}

/// The code of a call refused because the box was busy with the owner's work
/// or closed.
pub(crate) const BUSY_CODE: &str = "busy";

/// The codes the listener itself refuses a call with, before the pipeline.
pub(crate) const LISTENER_REFUSALS: [&str; 8] = [
    "integrations_not_allowed",
    "tools_not_allowed",
    "model_required",
    "model_unavailable",
    "model_not_shared",
    "access_denied",
    "field_not_allowed",
    BUSY_CODE,
];

/// One shared call's record. Every way out of a call ends it.
#[derive(Clone)]
pub(crate) struct CallUsage {
    pub(crate) record: RequestRecord,
    shared: Arc<super::Shared>,
}

impl CallUsage {
    pub(crate) fn begin(
        shared: &Arc<super::Shared>,
        connector_id: &str,
        endpoint: ConnectorEndpoint,
    ) -> Self {
        let caller = Caller::connector(connector_id);
        let record = RequestRecord::begin(
            &shared.usage.ledger,
            RequestStart {
                connector: Some(shared.usage.scope.clone()),
                ..RequestStart::new("connector", caller.principal().clone())
            },
        );
        record.set_operation(&capability_names(endpoint.capability()));
        Self {
            record,
            shared: shared.clone(),
        }
    }

    pub(crate) fn finish(&self, outcome: Outcome, code: Option<&str>) {
        self.record.finish(outcome, code);
        self.tell();
    }

    /// End the call with an error of the pipeline, as on any other route.
    pub(crate) fn finish_with_error(&self, error: Option<&Value>, status: StatusCode, gone: bool) {
        self.record.finish_with_error(error, status, gone);
        self.tell();
    }

    /// After the ledger has the call, so a watcher finds it there.
    fn tell(&self) {
        self.shared.recorded.send_modify(|count| *count += 1);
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
    pub(crate) usage: CallUsage,
    pub(crate) alias: String,
    /// Writes a cloud model's answer anew.
    pub(crate) retold: Option<super::cloud::Retold>,
    pub(crate) preempted: Arc<AtomicBool>,
    /// The caller leaving, or the owner.
    pub(crate) ending: Ending,
    /// Stops the preemption watcher when the body ends or is dropped.
    pub(crate) watcher: tokio::task::AbortHandle,
    /// Told when the call has to give way to the owner.
    pub(crate) preempt: watch::Receiver<bool>,
}

impl CallRecord {
    /// Whether the call was ended before its answer.
    pub(crate) fn gone(&self) -> bool {
        self.preempted.load(Ordering::SeqCst) || self.ending.has_come()
    }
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

struct Recorder {
    record: CallRecord,
    finished: bool,
    _in_flight: InFlight,
}

impl Recorder {
    fn finish(&mut self, outcome: Outcome) {
        if !self.finished {
            self.finished = true;
            self.record.watcher.abort();
            self.record.usage.finish(outcome, None);
        }
    }

    /// Event lines as the caller gets them.
    fn told(&self, lines: Vec<u8>) -> Vec<u8> {
        match &self.record.retold {
            Some(retold) => retold.events(&lines),
            None => lines,
        }
    }

    fn scan_events(&mut self, lines: &[u8]) {
        for line in lines.split(|byte| *byte == b'\n') {
            if self.finished {
                return;
            }
            match self.record.usage.record.event(line) {
                Some(AnswerEnd::Completed) => self.finish(Outcome::Completed),
                Some(AnswerEnd::Failed(error)) => {
                    self.finished = true;
                    self.record.watcher.abort();
                    self.record.usage.finish_with_error(
                        Some(&error),
                        StatusCode::BAD_GATEWAY,
                        self.record.gone(),
                    );
                }
                None => {}
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Dropped before its end: the caller left or the call was cut off.
        self.finish(Outcome::Cancelled);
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
    } else if content_type.starts_with("application/json") || record.retold.is_some() {
        Shape::Json(Vec::new())
    } else {
        Shape::Opaque
    };
    let recorder = Recorder {
        record,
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
                        recorder.finish(Outcome::Cancelled);
                        return Err(std::io::Error::other("the shared call was cancelled by its owner"));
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
                            let out = recorder.told(out);
                            if !out.is_empty() {
                                return Ok(Some((
                                    Bytes::from(out),
                                    (Some(stream), shape, recorder),
                                )));
                            }
                        }
                    },
                    Some(Err(error)) => {
                        let gone = recorder.record.gone();
                        recorder.finish(recorder.record.usage.record.broken_off(gone));
                        return Err(std::io::Error::other(error.to_string()));
                    }
                    None => {
                        let rest = match &mut shape {
                            Shape::Opaque => Vec::new(),
                            Shape::Json(buffer) => {
                                let buffer = std::mem::take(buffer);
                                if let Ok(answer) = serde_json::from_slice::<Value>(&buffer) {
                                    recorder.record.usage.record.report_answer(&answer);
                                }
                                match &recorder.record.retold {
                                    Some(retold) => retold.whole(&buffer),
                                    None => crate::handlers::echo_in_json(
                                        &buffer,
                                        &recorder.record.alias,
                                    )
                                    .unwrap_or(buffer),
                                }
                            }
                            Shape::Events(echo) => {
                                let rest = echo.finish();
                                recorder.scan_events(&rest);
                                recorder.told(rest)
                            }
                        };
                        recorder.finish(Outcome::Completed);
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
