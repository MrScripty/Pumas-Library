//! A request's record in the usage ledger (ADR 0018 section 7), filled in
//! along its way.
//!
//! [`record_request`] opens it for each `/v1` request that names a model and
//! hands it on in the request's [`Caller`]. The one place that matches a
//! request to a served model says which; what reads a runtime's answer
//! reports the `usage` in it; and [`observe`] sees the answer that goes to
//! the caller, and ends the record when that ends. Only `usage`, an error's
//! `code` and its `outcome` are read from an answer. No text is recorded.

use crate::access::Caller;
use crate::http_transport::RequestDisconnect;
use crate::request_scheduler::{FromNetwork, Hints, Slot};
use crate::server::{AppState, ShutdownRequest};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures::FutureExt;
use http_body::Body as _;
use pumas_library::access::{ModelRef, OperationName, Principal};
use pumas_library::models::ServedModelStatus;
use pumas_library::usage::{
    AskedFor, Label, OpenRecord, Outcome, RequestStart, Settlement, SpendCaps, SpendRefusal,
    UpperBound, UsageAmounts, UsageLedger, UsageUnit, APP_HEADER, GROUP_HEADER,
};
use serde::Deserialize;
use serde_json::Value;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

/// A request's open record. Clones are the same record; it is cancelled when
/// the last is dropped before it has ended.
#[derive(Clone, Debug)]
pub(crate) struct RequestRecord(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    open: OpenRecord,
    /// How far the request got, one of the constants below. It only grows.
    progress: AtomicU8,
    /// Usage of this request's earlier parts, and of the one that runs.
    usage: Mutex<(UsageAmounts, UsageAmounts)>,
    /// The spend caps the request carries. A local request costs nothing, so
    /// only a cloud one asks whether they are valid.
    caps: Result<SpendCaps, SpendRefusal>,
    /// Its place with the request scheduler, until the request ends.
    slot: Slot,
}

/// Nothing was asked of a runtime yet: an error is a refusal.
const NOT_SENT: u8 = 0;
/// The runtime may have the request: an error is a failure.
const SENT: u8 = 1;
/// The runtime may have the request, and its result will not be known.
const RESULT_UNKNOWN: u8 = 2;
/// The caller or Pumas stopped it.
const STOPPED: u8 = 3;

impl PartialEq for RequestRecord {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for RequestRecord {}

impl RequestRecord {
    pub(crate) fn begin(ledger: &UsageLedger, start: RequestStart) -> Self {
        Self::with_caps(ledger, start, Ok(SpendCaps::default()))
    }

    fn with_caps(
        ledger: &UsageLedger,
        start: RequestStart,
        caps: Result<SpendCaps, SpendRefusal>,
    ) -> Self {
        Self(Arc::new(Inner {
            open: ledger.begin(start),
            progress: AtomicU8::new(NOT_SENT),
            usage: Mutex::default(),
            caps,
            slot: Slot::default(),
        }))
    }

    /// The request's place with the request scheduler.
    pub(crate) fn slot(&self) -> &Slot {
        &self.0.slot
    }

    /// Hold the most a cloud request can use against every limit that covers
    /// it, or say which has no room.
    pub(crate) async fn reserve(&self, bound: UpperBound, free: bool) -> Result<(), SpendRefusal> {
        self.0.open.reserve(bound, self.0.caps.clone()?, free).await
    }

    /// A cloud request is sent: from now on it may be charged.
    pub(crate) fn may_be_charged(&self) {
        self.sent();
        self.0.open.may_be_charged();
    }

    /// What became of the reservation.
    pub(crate) fn settle(&self, settlement: Settlement) {
        self.0.open.settle(settlement);
    }

    /// What the answer says was used cannot be right after all.
    pub(crate) fn leave_unsettled(&self) {
        self.0.open.leave_unsettled();
    }

    pub(crate) fn set_provider_request_id(&self, id: String) {
        self.0.open.set_provider_request_id(id);
    }

    /// The served model the request is for, and by what name.
    pub(crate) fn set_model(&self, model: &ServedModelStatus, operation: &[OperationName]) {
        self.0.open.set_model(
            ModelRef::Local(model.model_id.clone()),
            crate::handlers::enum_name(&model.provider),
        );
        self.set_operation(operation);
    }

    /// The library model that was meant, when no served one was selected.
    pub(crate) fn set_meant_model(&self, model: ModelRef) {
        self.0.open.set_meant_model(model);
    }

    /// What a shared caller asked for and cannot have.
    pub(crate) fn set_asked_for(&self, asked_for: AskedFor) {
        self.0.open.set_asked_for(asked_for);
    }

    /// The cloud model the request is for, whether or not it can be used.
    pub(crate) fn set_cloud_model(
        &self,
        provider: &str,
        model: ModelRef,
        operation: &[OperationName],
    ) {
        self.0.open.set_model(model, provider);
        self.set_operation(operation);
    }

    /// What is asked of the model: the first of the names it goes by.
    pub(crate) fn set_operation(&self, names: &[OperationName]) {
        if let Some(name) = names.first() {
            self.0.open.set_operation(name.as_str());
        }
    }

    /// The model was found and allowed: the request is now in the ledger.
    pub(crate) fn started(&self) {
        self.0.open.started();
    }

    fn reached(&self, progress: u8) {
        self.0.progress.fetch_max(progress, Ordering::AcqRel);
    }

    /// The request is sent to the runtime.
    pub(crate) fn sent(&self) {
        self.reached(SENT);
    }

    /// The runtime may have run the request, and did not say.
    pub(crate) fn result_unknown(&self) {
        self.reached(RESULT_UNKNOWN);
    }

    /// The caller left, the model was stopped, or Pumas is quitting.
    pub(crate) fn stopped(&self) {
        self.reached(STOPPED);
    }

    fn progress(&self) -> u8 {
        self.0.progress.load(Ordering::Acquire)
    }

    /// The outcome of an answer that broke off. Whether the runtime went on
    /// is not known, unless the request was ended: `gone` when its caller
    /// left or Pumas is quitting.
    pub(crate) fn broken_off(&self, gone: bool) -> Outcome {
        if gone || self.progress() == STOPPED {
            Outcome::Cancelled
        } else {
            Outcome::Unknown
        }
    }

    /// What is reported from now on is for another part of the request, and
    /// adds to what was reported.
    #[cfg(feature = "inference-plugins")]
    pub(crate) fn next_part(&self) {
        let (earlier, part) = &mut *self.usage();
        for (unit, amount) in std::mem::take(part) {
            *earlier.entry(unit).or_default() += amount;
        }
    }

    fn usage(&self) -> MutexGuard<'_, (UsageAmounts, UsageAmounts)> {
        self.0.usage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report_usage(&self, unit: UsageUnit, amount: f64) {
        let (earlier, part) = &mut *self.usage();
        part.insert(unit, amount);
        let earlier = earlier.get(&unit).copied().unwrap_or_default();
        self.0.open.report_usage(unit, earlier + amount);
    }

    /// The usage an answer reports, when it reports any.
    pub(crate) fn report_answer(&self, answer: &Value) {
        if let Some(usage) = answer.get("usage") {
            for (unit, amount) in reported_usage(usage) {
                self.report_usage(unit, amount);
            }
        }
        if let Some(Ok(result)) = answer.get("result").map(OperationFigures::deserialize) {
            self.report_result(&result);
        }
    }

    fn report_result(&self, result: &OperationFigures) {
        match (&*result.kind, result.sample_count, result.sample_rate_hz) {
            ("image", ..) => self.report_images(1),
            ("audio", Some(samples), Some(rate)) if rate > 0 => {
                self.report_usage(UsageUnit::AudioSeconds, samples as f64 / f64::from(rate))
            }
            _ => {}
        }
    }

    /// The answer holds this many images.
    pub(crate) fn report_images(&self, images: usize) {
        self.report_usage(UsageUnit::Images, images as f64);
    }

    pub(crate) fn finish(&self, outcome: Outcome, code: Option<&str>) {
        self.0.open.finish(outcome, code);
    }

    /// End with an answer that is not a success, or with an error inside one.
    /// `error` is the answer's `error` object. Its `code` is kept when Pumas
    /// gave it: one of a runtime's own could be any text.
    pub(crate) fn finish_with_error(&self, error: Option<&Value>, status: StatusCode, gone: bool) {
        let text = |name| error.and_then(|error| error.get(name)?.as_str());
        // The typed contract says whether the operation was admitted.
        let admitted = match text("outcome") {
            Some("not_admitted") => Some(false),
            Some("unknown") => Some(true),
            _ => None,
        };
        let code = text("code")
            .filter(|_| admitted.is_some() || text("type") == Some("pumas_error"))
            .map_or_else(|| format!("http_{}", status.as_u16()), str::to_owned);
        let progress = self.progress();
        let stopped = progress == STOPPED || code == "cancelled";
        let outcome = if stopped || (gone && (code == "transport_lost" || progress > NOT_SENT)) {
            Outcome::Cancelled
        } else if progress == RESULT_UNKNOWN {
            Outcome::Unknown
        } else if !admitted.unwrap_or(progress > NOT_SENT) {
            Outcome::Refused
        } else if code == "transport_lost" {
            Outcome::Unknown
        } else {
            Outcome::Failed
        };
        self.finish(outcome, Some(&code));
    }
}

/// The amounts of a `usage` object: OpenAI's names for chat and completions,
/// or those of its responses and transcriptions.
fn reported_usage(usage: &Value) -> UsageAmounts {
    let count = |pointers: &[&str]| {
        pointers
            .iter()
            .find_map(|pointer| usage.pointer(pointer)?.as_u64())
            .map(|count| count as f64)
    };
    [
        (
            UsageUnit::InputTokens,
            count(&["/prompt_tokens", "/input_tokens"]),
        ),
        (
            UsageUnit::OutputTokens,
            count(&["/completion_tokens", "/output_tokens"]),
        ),
        (
            UsageUnit::CachedInputTokens,
            count(&[
                "/prompt_tokens_details/cached_tokens",
                "/input_tokens_details/cached_tokens",
            ]),
        ),
        (
            UsageUnit::ReasoningTokens,
            count(&[
                "/completion_tokens_details/reasoning_tokens",
                "/output_tokens_details/reasoning_tokens",
            ]),
        ),
        (
            UsageUnit::AudioSeconds,
            usage.get("seconds").and_then(Value::as_f64),
        ),
    ]
    .into_iter()
    .filter_map(|(unit, amount)| Some((unit, amount?)))
    .collect()
}

/// Who can end a request early.
#[derive(Clone)]
pub(crate) struct Ending {
    disconnect: Option<RequestDisconnect>,
    shutdown: ShutdownRequest,
}

impl Ending {
    pub(crate) fn new(disconnect: Option<RequestDisconnect>, shutdown: ShutdownRequest) -> Self {
        Self {
            disconnect,
            shutdown,
        }
    }

    /// Whether the caller has left or Pumas is quitting.
    pub(crate) fn has_come(&self) -> bool {
        self.shutdown.is_requested()
            || self
                .disconnect
                .clone()
                .is_some_and(|disconnect| disconnect.disconnected().now_or_never().is_some())
    }
}

/// The user an endpoint key belongs to.
pub(crate) fn user_of(state: &AppState, caller: &Caller) -> Option<String> {
    let Principal::EndpointKey(id) = caller.principal() else {
        return None;
    };
    let keys = state.api.access_policy().ok()?.snapshot().keys;
    keys.into_iter().find(|key| key.id == *id)?.user
}

/// What a header says of the request's app or group, when it can be read.
fn label(headers: &HeaderMap, name: &str) -> Option<Label> {
    // A header's bytes are UTF-8 text here, not only ASCII.
    Label::parse(std::str::from_utf8(headers.get(name)?.as_bytes()).ok()?)
}

/// What the app that sent this calls itself.
pub(crate) fn app_of(headers: &HeaderMap) -> Option<Label> {
    label(headers, APP_HEADER)
}

/// The start of a record for a request `caller` makes at `route`.
pub(crate) fn start(
    state: &AppState,
    caller: &Caller,
    route: &str,
    headers: Option<&HeaderMap>,
) -> RequestStart {
    RequestStart {
        user: user_of(state, caller),
        app: headers.and_then(app_of),
        group: headers.and_then(|headers| label(headers, GROUP_HEADER)),
        ..RequestStart::new(route, caller.principal().clone())
    }
}

/// Gateway middleware, inside `authenticate`: record a request that runs a
/// model. Every `POST` of the inference routes does.
pub(crate) async fn record_request(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = request.extensions().get::<Caller>().cloned();
    let (Some(caller), &Method::POST, Ok(ledger)) =
        (caller, request.method(), state.api.usage_ledger())
    else {
        return next.run(request).await;
    };
    let start = start(
        &state,
        &caller,
        request.uri().path(),
        Some(request.headers()),
    );
    let disconnect = request.extensions().get::<RequestDisconnect>().cloned();
    let headers = request.headers();
    let hints = Hints::read(
        headers,
        start.app.clone(),
        start.group.clone(),
        disconnect.clone(),
        request.extensions().get::<FromNetwork>().is_some(),
    );
    let caps = SpendCaps::read(|name| headers.get(name).map(HeaderValue::as_bytes));
    let record = RequestRecord::with_caps(&ledger, start, caps);
    record.slot().set_hints(hints);
    let ending = Ending::new(disconnect, state.shutdown_request.clone());
    request
        .extensions_mut()
        .insert(caller.with_record(record.clone()));
    let mut response = next.run(request).await;
    record.slot().advise(&mut response);
    observe(record, ending, response)
}

/// Pass `response` on unchanged, and end `record` when its body ends.
pub(crate) fn observe(record: RequestRecord, ending: Ending, response: Response) -> Response {
    let (parts, body) = response.into_parts();
    let content = |name| parts.headers.get(name)?.to_str().ok();
    let content_type = content(header::CONTENT_TYPE).unwrap_or_default();
    let reading = if content_type.starts_with("text/event-stream") {
        Reading::Events(Vec::new())
    } else if content_type.starts_with("application/json") {
        Reading::Json(Vec::new())
    } else {
        Reading::Nothing
    };
    let remaining = content(header::CONTENT_LENGTH).and_then(|length| length.parse().ok());
    let body = Body::new(ObservedBody {
        body,
        remaining,
        reading,
        status: parts.status,
        record,
        ending,
        ended: false,
    });
    Response::from_parts(parts, body)
}

/// How an answer is read for its `usage` and `error`.
enum Reading {
    /// One JSON document, kept as the pieces it came in.
    Json(Vec<Bytes>),
    /// Server-sent events; the line that is not complete yet.
    Events(Vec<u8>),
    /// Something else, such as audio.
    Nothing,
}

struct ObservedBody {
    body: Body,
    /// Bytes still to come, when the length is declared: the server does not
    /// ask for more after the last.
    remaining: Option<u64>,
    reading: Reading,
    status: StatusCode,
    record: RequestRecord,
    ending: Ending,
    ended: bool,
}

/// The parts of an answer that are read.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    usage: Option<Value>,
    error: Option<Value>,
    result: Option<OperationFigures>,
    /// What a typed operation's event is.
    kind: Option<Value>,
}

/// What a typed operation's result states about its size.
#[derive(Default, Deserialize)]
#[serde(default)]
struct OperationFigures {
    kind: String,
    sample_rate_hz: Option<u32>,
    sample_count: Option<u64>,
}

impl Answer {
    fn report(&mut self, record: &RequestRecord) {
        if let Some(usage) = self.usage.take() {
            record.report_answer(&serde_json::json!({"usage": usage}));
        }
        if let Some(result) = &self.result {
            record.report_result(result);
        }
    }
}

/// Joins the pieces of a body without copying them.
struct Pieces(std::collections::VecDeque<Bytes>);

impl std::io::Read for Pieces {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while let Some(piece) = self.0.front_mut() {
            if piece.is_empty() {
                self.0.pop_front();
                continue;
            }
            let count = piece.len().min(buffer.len());
            buffer[..count].copy_from_slice(&piece.split_to(count));
            return Ok(count);
        }
        Ok(0)
    }
}

impl ObservedBody {
    fn read(&mut self, data: &Bytes) {
        match &mut self.reading {
            Reading::Json(pieces) => pieces.push(data.clone()),
            Reading::Events(partial) => {
                let mut partial = std::mem::take(partial);
                let mut rest = &data[..];
                while let Some(end) = rest.iter().position(|byte| matches!(byte, b'\n' | b'\r')) {
                    partial.extend_from_slice(&rest[..end]);
                    rest = &rest[end + 1..];
                    self.event(&partial);
                    partial.clear();
                }
                partial.extend_from_slice(rest);
                self.reading = Reading::Events(partial);
            }
            Reading::Nothing => {}
        }
    }

    /// One line of an event stream. What follows the answer's end is not
    /// read.
    fn event(&mut self, line: &[u8]) {
        if self.ended {
            return;
        }
        match self.record.event(line) {
            Some(AnswerEnd::Completed) => self.record.finish(Outcome::Completed, None),
            Some(AnswerEnd::Failed(error)) => self.record.finish_with_error(
                Some(&error),
                StatusCode::BAD_GATEWAY,
                self.ending.has_come(),
            ),
            None => return,
        }
        self.ended = true;
    }

    /// The whole answer was given to the server.
    fn complete(&mut self) {
        if self.ended {
            return;
        }
        let mut answer = Answer::default();
        match std::mem::replace(&mut self.reading, Reading::Nothing) {
            Reading::Json(pieces) => {
                answer = match &pieces[..] {
                    [whole] => serde_json::from_slice(whole),
                    _ => serde_json::from_reader(std::io::BufReader::new(Pieces(pieces.into()))),
                }
                .unwrap_or_default();
                answer.report(&self.record);
            }
            Reading::Events(line) => self.event(&line),
            Reading::Nothing => {}
        }
        if !std::mem::replace(&mut self.ended, true) {
            let error = answer.error.filter(|error| !error.is_null());
            let status = match (self.status.is_success(), &error) {
                (true, None) => return self.record.finish(Outcome::Completed, None),
                (true, Some(_)) => {
                    // A runtime's error in an answer that says it is none.
                    self.record.sent();
                    StatusCode::BAD_GATEWAY
                }
                (false, _) => self.status,
            };
            let gone = self.ending.has_come();
            self.record.finish_with_error(error.as_ref(), status, gone);
        }
    }
}

/// How an event stream says that the answer has ended.
pub(crate) enum AnswerEnd {
    Completed,
    /// With the event's `error` object.
    Failed(Value),
}

impl RequestRecord {
    /// Report what one line of an event stream says was used, and return
    /// whether it ends the answer.
    pub(crate) fn event(&self, line: &[u8]) -> Option<AnswerEnd> {
        let data = line.strip_prefix(b"data:")?.trim_ascii();
        if data == b"[DONE]" {
            return Some(AnswerEnd::Completed);
        }
        let names = |name: &[u8]| data.windows(name.len()).any(|part| part == name);
        let read = [&b"\"usage\""[..], b"\"error\"", b"\"completed\""];
        if !read.into_iter().any(names) {
            return None;
        }
        let mut answer = serde_json::from_slice::<Answer>(data).ok()?;
        answer.report(self);
        if let Some(error) = answer.error.filter(|error| !error.is_null()) {
            // The stream had begun, so the runtime had the request.
            self.sent();
            return Some(AnswerEnd::Failed(error));
        }
        (answer.kind.as_ref()?.as_str()? == "completed").then_some(AnswerEnd::Completed)
    }
}

impl http_body::Body for ObservedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        let frame = std::task::ready!(Pin::new(&mut self.body).poll_frame(cx));
        match &frame {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    self.read(data);
                    if let Some(remaining) = &mut self.remaining {
                        *remaining = remaining.saturating_sub(data.len() as u64);
                    }
                }
                if self.remaining == Some(0) || self.body.is_end_stream() {
                    self.complete();
                }
            }
            Some(Err(_)) => {
                if !std::mem::replace(&mut self.ended, true) {
                    let outcome = self.record.broken_off(self.ending.has_come());
                    self.record.finish(outcome, None);
                }
            }
            None => self.complete(),
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

impl Drop for ObservedBody {
    fn drop(&mut self) {
        if !self.ended {
            if self.body.is_end_stream() {
                // An empty answer, which nobody needs to read.
                self.complete();
            } else {
                self.record.finish(Outcome::Cancelled, None);
            }
        }
    }
}

#[cfg(test)]
mod tests;
