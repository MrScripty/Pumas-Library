//! A shared call's record in the usage ledger, and the response body that
//! names the model by its shared alias and ends the record.

use super::ConnectorEndpoint;
use crate::access::{capability_names, Caller};
use crate::request_record::{AnswerEnd, Ending, RequestRecord};
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, StatusCode};
use futures::{Stream, StreamExt};
use pumas_library::usage::{ConnectorScope, Outcome, RequestStart, UsageLedger};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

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
pub(crate) const LISTENER_REFUSALS: [&str; 9] = [
    "integrations_not_allowed",
    "tools_not_allowed",
    "model_required",
    "model_unavailable",
    "model_not_shared",
    "access_denied",
    "field_not_allowed",
    "max_tokens_required",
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

/// What a shared caller is told when an answer breaks off. An engine's own
/// words can hold a local path.
pub(super) fn failed() -> Value {
    json!({"error": {"code": "call_failed", "message": "The model could not finish this answer."}})
}

/// Whether an engine's answer is an error, in any of the shapes engines use.
fn is_error(answer: &Value) -> bool {
    !answer.is_object()
        || answer.get("error").is_some_and(|error| !error.is_null())
        || answer["object"] == "error"
        || answer["type"] == "error"
}

/// Whether an event of a local engine is part of an answer. The caller does
/// not get one that is not.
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

    /// The answer is, or ends with, an error.
    fn fail(&mut self, error: Option<&Value>) {
        self.finished = true;
        self.record.watcher.abort();
        // An answer came, so the engine had the request.
        self.record.usage.record.sent();
        let gone = self.record.gone();
        let status = StatusCode::BAD_GATEWAY;
        self.record.usage.finish_with_error(error, status, gone);
    }

    /// Event lines as the caller gets them.
    fn told(&self, lines: Vec<u8>) -> Vec<u8> {
        match &self.record.retold {
            Some(retold) => retold.events(&lines),
            None => local_events(&lines),
        }
    }

    fn scan_events(&mut self, lines: &[u8]) {
        for line in lines.split(|byte| *byte == b'\n') {
            if self.finished {
                return;
            }
            match self.record.usage.record.event(line) {
                Some(AnswerEnd::Completed) => self.finish(Outcome::Completed),
                Some(AnswerEnd::Failed(error)) => self.fail(Some(&error)),
                None => {
                    let event = line.trim_ascii().strip_prefix(b"data:");
                    if self.record.retold.is_none()
                        && event.is_some_and(|data| !is_answer(data.trim_ascii()))
                    {
                        self.fail(None);
                    }
                }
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
    let is_cloud = record.retold.is_some();
    let taken_back = record.preempt.clone();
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
                    () = comes(&mut preempt) => {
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
                                let answer: Value =
                                    serde_json::from_slice(&buffer).unwrap_or_default();
                                recorder.record.usage.record.report_answer(&answer);
                                match &recorder.record.retold {
                                    Some(retold) => retold.whole(&buffer),
                                    None if is_error(&answer) => {
                                        let error = answer.get("error").cloned();
                                        recorder.fail(error.as_ref());
                                        failed().to_string().into_bytes()
                                    }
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
    match is_cloud {
        true => Body::from_stream(at_any_pace(stream, taken_back)),
        false => Body::from_stream(stream),
    }
}

/// Waits until the call has to end. Nobody says so once it has ended.
async fn comes(preempt: &mut watch::Receiver<bool>) {
    if preempt.wait_for(|preempted| *preempted).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// How long a caller may leave a part of its answer unread. One that takes
/// longer has gone, and gives its place to another.
const PATIENCE: Duration = Duration::from_secs(120);

/// `answer`, read by a task of its own, so that a call the owner takes back
/// ends at once also when its caller has stopped reading.
fn at_any_pace(
    answer: impl Stream<Item = std::io::Result<Bytes>> + Send + 'static,
    mut taken_back: watch::Receiver<bool>,
) -> impl Stream<Item = std::io::Result<Bytes>> {
    let (tell, told) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut answer = Box::pin(answer);
        loop {
            // Being taken back also ends the answer, with an error.
            let next = tokio::select! {
                next = answer.next() => next,
                () = tell.closed() => return,
            };
            let Some(part) = next else { return };
            tokio::select! {
                biased;
                sent = tell.send(part) => if sent.is_err() { return },
                () = async {
                    tokio::select! {
                        () = comes(&mut taken_back) => {}
                        () = tokio::time::sleep(PATIENCE) => {}
                    }
                } => {
                    // The provider is left before the caller is told.
                    drop(answer);
                    let error = std::io::Error::other("the shared call was ended before its answer");
                    let _ = tell.send(Err(error)).await;
                    return;
                }
            }
        }
    });
    futures::stream::unfold(
        told,
        |mut told| async move { Some((told.recv().await?, told)) },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Left(Arc<AtomicBool>);

    impl Drop for Left {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// An answer that never ends, and whether it was left.
    fn endless() -> (
        impl Stream<Item = std::io::Result<Bytes>> + Send,
        Arc<AtomicBool>,
    ) {
        let left = Arc::new(AtomicBool::new(false));
        let guard = Left(left.clone());
        let answer = futures::stream::repeat_with(move || {
            let _ = &guard;
            Ok(Bytes::from_static(b"data"))
        });
        (answer, left)
    }

    async fn is_left(left: &AtomicBool) {
        let wait = async {
            while !left.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        };
        let limit = std::time::Duration::from_secs(10);
        tokio::time::timeout(limit, wait).await.expect("still read");
    }

    #[tokio::test]
    async fn a_call_that_is_taken_back_ends_though_nobody_reads_it() {
        let (answer, left) = endless();
        let (take, taken) = watch::channel(false);
        let mut told = Box::pin(at_any_pace(answer, taken));
        assert!(told.next().await.unwrap().is_ok());
        assert!(!left.load(Ordering::SeqCst));
        take.send_replace(true);
        is_left(&left).await;
        // The caller learns that the answer is not whole.
        let rest: Vec<_> = told.collect().await;
        assert!(rest.last().unwrap().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_that_stops_reading_gives_up_its_place() {
        let (answer, left) = endless();
        let (_take, taken) = watch::channel(false);
        let mut told = Box::pin(at_any_pace(answer, taken));
        // A slow one is no such caller.
        for _ in 0..3 {
            assert!(told.next().await.unwrap().is_ok());
            tokio::time::sleep(PATIENCE / 2).await;
        }
        assert!(!left.load(Ordering::SeqCst));
        tokio::time::sleep(PATIENCE).await;
        assert!(left.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_call_whose_caller_leaves_is_left() {
        let (answer, left) = endless();
        let (_take, taken) = watch::channel(false);
        drop(Box::pin(at_any_pace(answer, taken)));
        is_left(&left).await;
    }
}
