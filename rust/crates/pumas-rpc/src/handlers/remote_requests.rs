//! Requests to a cloud provider's models (ADR 0018 sections 3 and 7).
//!
//! `/v1` and typed operations both come here with a request in OpenAI's
//! form, once the model was found and the caller may use it. The request's
//! family adapter (`crate::plugins::remote`) turns it into the provider's.
//! Before it is sent, the most it can cost is held against every limit that
//! covers it; after it, the record says what it did cost. It is sent once. A
//! request that fails here is never sent to another model.

use super::gateway_stream::{self, GenerationTransport};
use super::model_operations::SseDecoder;
use super::remote_models;
use crate::access::Caller;
use crate::contract::model_operations::{ErrorCode, MAX_BYTES};
use crate::http_transport::RequestDisconnect;
use crate::plugins::remote::{self, Answer, Asked, Events, Most, Unusable, Usage};
use crate::request_record::RequestRecord;
use crate::request_scheduler::ScheduleRefusal;
use crate::server::AppState;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use pumas_library::access::OperationName;
use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{PriceCap, PriceUnit, RequestErrorCode};
use pumas_library::remote_providers::cost::{upper_bound, Quote, Used};
use pumas_library::remote_providers::requests::{
    KeyGuard, ProviderAnswer, ProviderCall, ProviderRefusal,
};
use pumas_library::remote_providers::DiscoveredRemoteModel;
use pumas_library::usage::{CostSource, RequestCost, Settlement, SpendRefusal, SpendRefusalKind};
use pumas_library::OpenAiGatewayEndpoint;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;

/// The answer to a request, up to here. A larger one is broken off.
const MAX_ANSWER: usize = MAX_BYTES;
/// One event of a stream, up to here.
const MAX_EVENT: usize = 8 * 1024 * 1024;
/// Official OpenAI and Anthropic clients send a request again after a server
/// error, unless this header says not to. The first may have been charged.
pub(crate) const NO_RETRY: &str = "x-should-retry";

/// A request for one cloud model, in OpenAI's form.
pub(super) struct RemoteRequest<'a> {
    pub(super) caller: &'a Caller,
    pub(super) endpoint: OpenAiGatewayEndpoint,
    /// The names its use is granted by.
    pub(super) operation: &'a [OperationName],
    pub(super) body: Value,
    pub(super) disconnect: Option<RequestDisconnect>,
    /// The typed operations take text alone: what else an answer holds, such
    /// as the model's reasoning, is left out.
    pub(super) only_text: bool,
}

/// An answer in OpenAI's form.
pub(super) enum Reply {
    Whole(Map<String, Value>),
    /// Its events, as they arrive.
    Stream(Response),
}

impl Reply {
    pub(super) fn into_response(self) -> Response {
        match self {
            Self::Whole(body) => Json(body).into_response(),
            Self::Stream(events) => events,
        }
    }
}

/// Why there is no answer.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
    retry_at: Option<DateTime<Utc>>,
    /// The provider had the request.
    pub(super) sent: bool,
}

impl Refusal {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: crate::public_text::public_reason(&message.into()),
            retry_at: None,
            sent: false,
        }
    }

    fn after_sending(self) -> Self {
        Self { sent: true, ..self }
    }

    pub(super) fn status(&self) -> StatusCode {
        match self.code {
            ErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
            ErrorCode::BudgetExceeded => StatusCode::PAYMENT_REQUIRED,
            ErrorCode::AccessDenied => StatusCode::FORBIDDEN,
            ErrorCode::ModelNotFound => StatusCode::NOT_FOUND,
            ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::CapabilityUnavailable
            | ErrorCode::QueueFull
            | ErrorCode::WaitExpired
            | ErrorCode::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_GATEWAY,
        }
    }

    /// The headers that tell a client whether and when to ask again.
    pub(super) fn advise(&self, response: &mut Response) {
        let headers = response.headers_mut();
        if let Some(at) = self.retry_at {
            let seconds = (at - Utc::now()).num_seconds().max(1);
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        } else if self.code != ErrorCode::RateLimited {
            headers.insert(NO_RETRY, HeaderValue::from_static("false"));
        }
    }

    fn error(&self) -> Value {
        json!({"message": self.message, "type": "pumas_error", "code": self.code})
    }

    /// In the OpenAI form.
    pub(super) fn into_response(self) -> Response {
        let body = Json(json!({"error": self.error()}));
        let mut response = (self.status(), body).into_response();
        self.advise(&mut response);
        response
    }
}

impl From<ScheduleRefusal> for Refusal {
    fn from(refusal: ScheduleRefusal) -> Self {
        let wait = refusal.retry_after.map(|wait| {
            let wait = i64::try_from(wait).unwrap_or(i64::MAX);
            chrono::TimeDelta::try_milliseconds(wait).unwrap_or_default()
        });
        Self {
            retry_at: wait.map(|wait| Utc::now() + wait),
            ..Self::new(refusal.code, refusal.reason)
        }
    }
}

impl From<SpendRefusal> for Refusal {
    fn from(refusal: SpendRefusal) -> Self {
        let code = match refusal.kind {
            SpendRefusalKind::NoBudget => ErrorCode::AccessDenied,
            SpendRefusalKind::BudgetExceeded => ErrorCode::BudgetExceeded,
            SpendRefusalKind::InvalidCap => ErrorCode::InvalidRequest,
            SpendRefusalKind::Unavailable => ErrorCode::CapabilityUnavailable,
        };
        Self::new(code, refusal.reason)
    }
}

/// Answer `request` with `model`, or say why not.
pub(super) async fn answer(
    state: &Arc<AppState>,
    model: &DiscoveredRemoteModel,
    request: RemoteRequest<'_>,
) -> Result<Reply, Refusal> {
    let RemoteRequest {
        caller,
        endpoint,
        operation,
        body,
        disconnect,
        only_text,
    } = request;
    let facts = &model.entry.model;
    let unavailable = |reason: String| Refusal::new(ErrorCode::CapabilityUnavailable, reason);
    let invalid = |reason: String| Refusal::new(ErrorCode::InvalidRequest, reason);
    let record = caller.open_record().ok_or_else(|| {
        unavailable("a cloud request is sent only when it can be recorded".into())
    })?;
    let (manifest, _) = state
        .remote_providers
        .split_model_id(&facts.id)
        .ok_or_else(|| unavailable("its provider is not there any more".into()))?;
    // With scheduling on, one may wait for the provider or for money.
    let scheduler = &state.request_scheduler;
    if let Some(refusal) = unavailable_now(model, caller, scheduler.schedules_cloud(caller)) {
        return Err(refusal);
    }
    let serves = |endpoint: &GatewayEndpointKey| {
        remote::adapter(manifest).is_some_and(|adapter| adapter.serves(manifest, *endpoint))
    };
    let (adapter, endpoint) = remote::adapter(manifest)
        .zip(GatewayEndpointKey::of(endpoint).filter(serves))
        .ok_or_else(|| {
            unavailable(format!(
                "Pumas has no way to ask {} for this",
                model.provider_name
            ))
        })?;
    let Value::Object(body) = body else {
        return Err(invalid("the request must be a JSON object".into()));
    };
    let streamed = match body.get("stream") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(streamed)) => *streamed,
        Some(_) => return Err(invalid("stream must be true or false".into())),
    };
    let requested = body.get("model").cloned().unwrap_or_default();
    let with_usage = remote::wants_usage(&body);
    let writes = matches!(
        endpoint,
        GatewayEndpointKey::Chat | GatewayEndpointKey::Completion
    );
    let no_limit = writes
        && ["max_tokens", "max_completion_tokens"]
            .iter()
            .all(|name| body.get(*name).is_none_or(Value::is_null));
    let mut call = adapter
        .call(Asked {
            manifest,
            model: facts,
            endpoint,
            body,
            is_owner: caller.is_owner(),
        })
        .map_err(invalid)?;

    let mut again: Option<DiscoveredRemoteModel> = None;
    let mut money = None;
    let Prepared {
        mut lifetime,
        ready,
        quote,
        body,
    } = loop {
        let latest = again.as_ref().unwrap_or(model);
        let turn = scheduler.cloud_turn(state, caller, latest, operation, money.take());
        let waited = turn.await?;
        // The owner can turn scheduling off at any time.
        let may_wait = scheduler.schedules_cloud(caller);
        if waited || again.is_some() {
            // What allowed it may have changed: its price, a grant, the provider.
            let fresh = still_allowed(state, caller, &facts.id, operation)?;
            let refusal = unavailable_now(&fresh, caller, may_wait);
            let closed = fresh.unavailable().is_some();
            again = Some(fresh);
            match refusal {
                Some(refusal) => return Err(refusal),
                // The provider asked to wait once more.
                None if closed => continue,
                None => {}
            }
        }
        let model = again.as_ref().unwrap_or(model);
        // From before the attempt, so that no change is missed.
        let spending = state.api.usage_ledger().ok();
        let spending = spending.map(|ledger| {
            let mut changes = ledger.subscribe_spending();
            let count = *changes.borrow_and_update();
            (count, changes)
        });
        let sending = Sending {
            state,
            caller,
            model,
            record: &record,
            most: &call.most,
            path: &call.path,
            price_cap: manifest.remote.price_cap.as_ref(),
            currency: &manifest.remote.currency,
            no_limit,
        };
        // Each try starts from what the client sent. A cap or a control that the
        // last one wrote is not the client's.
        let body = match may_wait {
            true => call.body.clone(),
            false => std::mem::take(&mut call.body),
        };
        match sending.prepare(body, disconnect.clone()).await {
            Ok(prepared) => break prepared,
            Err(NotSent::Refused(refusal)) => return Err(refusal),
            Err(NotSent::MoneyHeld(refusal)) => match spending.filter(|_| may_wait) {
                Some(spending) => money = Some(spending),
                None => return Err(refusal),
            },
        }
    };
    scheduler.sent_to_cloud(&record);

    let body = serde_json::to_vec(&body)
        .map_err(|_| Refusal::new(ErrorCode::InvalidRequest, "the request cannot be written"))?;
    let mut meter = Meter {
        record: record.clone(),
        quote,
        currency: manifest.remote.currency.clone(),
        makes_images: endpoint == GatewayEndpointKey::ImageGeneration,
        named: false,
    };
    // What is not sent is not charged.
    tokio::select! {
        biased;
        () = lifetime.cancelled() => return Err(cancelled(&record)),
        () = std::future::ready(()) => {}
    }
    record.may_be_charged();
    let sent = tokio::select! {
        biased;
        () = lifetime.cancelled() => return Err(cancelled(&record).after_sending()),
        sent = ready.send(body) => sent,
    };
    let mut answer = match sent {
        Ok(answer) => answer,
        Err(error) if error.unsent => {
            record.settle(Settlement::Released { refused_with: None });
            let reason = told(caller, &model.provider_name, error.reason);
            return Err(Refusal::new(ErrorCode::ProviderFailure, reason));
        }
        Err(error) => {
            record.result_unknown();
            let reason = told(caller, &model.provider_name, error.reason);
            return Err(Refusal::new(ErrorCode::TransportLost, reason).after_sending());
        }
    };
    if let Some(id) = answer.request_id() {
        meter.name(id);
    }
    if !answer.is_success() {
        let refusal = tokio::select! {
            biased;
            () = lifetime.cancelled() => return Err(cancelled(&record).after_sending()),
            refusal = answer.refusal() => refusal,
        };
        if refusal.not_run {
            record.settle(Settlement::Released {
                refused_with: refusal.status,
            });
        }
        return Err(refused(refusal, caller));
    }
    if streamed && answer.is_stream() {
        let events = adapter.events(manifest, endpoint, call.most.answers, with_usage);
        return Ok(Reply::Stream(stream(Streaming {
            guard: answer.key_guard(),
            answer,
            provider: model.provider_name.clone(),
            decoder: SseDecoder::within(MAX_EVENT),
            events,
            meter,
            lifetime,
            caller: caller.clone(),
            model: requested,
            only_text,
            kept: Kept::default(),
            read: 0,
            out: VecDeque::new(),
            over: false,
        })));
    }
    let whole = tokio::select! {
        biased;
        () = lifetime.cancelled() => return Err(cancelled(&record).after_sending()),
        whole = read_whole(&mut answer) => whole,
    };
    let broken = |code, reason: &str| {
        answer.broke_off(reason);
        record.result_unknown();
        Refusal::new(code, reason).after_sending()
    };
    let whole = whole.map_err(|(code, reason)| {
        let refusal = broken(code, &reason);
        let reason = match code {
            ErrorCode::TransportLost => told(caller, &model.provider_name, reason),
            _ => reason,
        };
        Refusal {
            message: crate::public_text::public_reason(&reason),
            ..refusal
        }
    })?;
    let mut whole = serde_json::from_slice(&whole).unwrap_or_default();
    if let Some(id) = answer.request_id_in(&whole) {
        meter.name(id);
    }
    answer.key_guard().clean(&mut whole);
    let Value::Object(whole) = whole else {
        return Err(broken(
            ErrorCode::InvalidProviderResult,
            "the provider's answer is not in a form Pumas knows",
        ));
    };
    let read = adapter.answer(manifest, endpoint, whole);
    let Answer {
        mut body,
        usage,
        images,
    } = match read {
        Ok(read) => read,
        Err(Unusable::Error(error)) => {
            let refusal = answer.error_inside(&error);
            answer.broke_off(&refusal.reason);
            return Err(refused(refusal, caller));
        }
        Err(Unusable::Invalid(what)) => {
            return Err(broken(
                ErrorCode::InvalidProviderResult,
                &format!("the provider's answer cannot be used: {what}"),
            ))
        }
    };
    if streamed {
        return Err(broken(
            ErrorCode::InvalidProviderResult,
            "the provider did not stream its answer, as the request asked",
        ));
    }
    meter.settle(usage, images);
    answer.succeeded();
    body.insert("model".into(), requested);
    if only_text {
        let kept = keep_text(&mut body, "message");
        if kept.images && !kept.text {
            return Err(only_images());
        }
    }
    Ok(Reply::Whole(body))
}

/// Why the provider cannot be asked now. That it wants to be left alone for a
/// while is none for a request that may wait.
pub(crate) fn unavailable_now(
    model: &DiscoveredRemoteModel,
    caller: &Caller,
    may_wait: bool,
) -> Option<Refusal> {
    let (code, reason) = remote_models::unavailable(model, caller)?;
    if code != "rate_limited" {
        return Some(Refusal::new(ErrorCode::CapabilityUnavailable, reason));
    }
    let stated = model.status.retry_at.as_deref();
    let retry_at = stated.and_then(|at| Some(DateTime::parse_from_rfc3339(at).ok()?.to_utc()));
    (!may_wait || retry_at.is_none()).then(|| Refusal {
        retry_at,
        ..Refusal::new(ErrorCode::RateLimited, reason)
    })
}

/// The model as it is now, if the caller may still use it.
fn still_allowed(
    state: &AppState,
    caller: &Caller,
    id: &str,
    operation: &[OperationName],
) -> Result<DiscoveredRemoteModel, Refusal> {
    let unavailable = |reason: &str| Refusal::new(ErrorCode::CapabilityUnavailable, reason);
    let model = state.remote_providers.model(id);
    let model = model.ok_or_else(|| unavailable(remote_models::GONE))?;
    let policy = state.api.access_policy();
    let policy = policy.map_err(|_| unavailable("who may use it cannot be read now"))?;
    match remote_models::denied(state, &model, &policy, caller, operation) {
        Some(denial) => {
            let reason = caller.told(denial).reason;
            Err(Refusal::new(ErrorCode::AccessDenied, reason))
        }
        None => Ok(model),
    }
}

/// Everything a request needs before it is sent.
struct Prepared {
    lifetime: GenerationTransport,
    ready: ProviderCall,
    quote: Option<Quote>,
    /// What is sent.
    body: Map<String, Value>,
}

enum NotSent {
    Refused(Refusal),
    /// Running requests hold the money. Nothing is held for this one.
    MoneyHeld(Refusal),
}

impl From<Refusal> for NotSent {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// A request whose turn it is.
struct Sending<'a> {
    state: &'a Arc<AppState>,
    caller: &'a Caller,
    model: &'a DiscoveredRemoteModel,
    record: &'a RequestRecord,
    most: &'a Most,
    path: &'a str,
    price_cap: Option<&'a PriceCap>,
    currency: &'a str,
    /// It says nothing of how long its answer may be.
    no_limit: bool,
}

impl Sending<'_> {
    /// Take a place among the generations, and reserve the most it can cost.
    async fn prepare(
        &self,
        mut body: Map<String, Value>,
        disconnect: Option<RequestDisconnect>,
    ) -> Result<Prepared, NotSent> {
        let Self {
            state,
            caller,
            model,
            record,
            ..
        } = *self;
        let facts = &model.entry.model;
        let unavailable = |reason: String| Refusal::new(ErrorCode::CapabilityUnavailable, reason);
        let invalid = |reason: String| Refusal::new(ErrorCode::InvalidRequest, reason);
        let shares = state.request_scheduler.is_on();
        let permit = gateway_stream::try_admit(gateway_stream::Runs::InCloud, shares);
        let permit = permit.map_err(|()| Refusal {
            retry_at: Some(Utc::now()),
            ..unavailable("too many generations run at once; retry when one completes".into())
        })?;
        let mut lifetime = GenerationTransport {
            disconnect,
            shutdown: state.shutdown_request.clone(),
            session_stop: None,
            engine: None,
            _permit: permit,
        };
        let ready = tokio::select! {
            biased;
            () = lifetime.cancelled() => return Err(cancelled(record).into()),
            // It waits for the keychain, so it comes before the reservation.
            ready = state.remote_providers.call(model, self.path) => ready,
        }
        .map_err(|reason| {
            // It can name the owner's own key setup.
            unavailable(match caller.is_owner() {
                true => format!("{}: {reason}", model.provider_name),
                false => format!("{} cannot be used now", model.provider_name),
            })
        })?;
        for (field, value) in ready.data_controls() {
            *at(&mut body, field).map_err(invalid)? = value.clone();
        }

        let pricing = facts.pricing.as_ref();
        let shape = self.most.shape(facts, remote::text_bytes(&body));
        let quote = Quote::new(pricing, &shape, Utc::now());
        if let (Some(cap), Some(quote)) = (self.price_cap, &quote) {
            cap_prices(&mut body, cap, quote).map_err(invalid)?;
        }
        let bound = upper_bound(
            quote.as_ref(),
            &shape,
            self.currency,
            facts.pricing_reason.as_deref(),
        );
        let free = quote.as_ref().is_some_and(Quote::is_free);
        match record.reserve(bound, free).await {
            Ok(()) => Ok(Prepared {
                lifetime,
                ready,
                quote,
                body,
            }),
            Err(refusal) => {
                let (too_long, only_held) = (refusal.too_long, refusal.only_held);
                let mut refusal = Refusal::from(refusal);
                if self.no_limit && too_long {
                    refusal.message.push_str(
                        ". The request sets no max_tokens, so the longest possible answer was counted",
                    );
                }
                Err(match only_held {
                    true => NotSent::MoneyHeld(refusal),
                    false => NotSent::Refused(refusal),
                })
            }
        }
    }
}

fn cancelled(record: &RequestRecord) -> Refusal {
    record.stopped();
    Refusal::new(ErrorCode::TransportLost, "the request was cancelled")
}

/// What the provider's refusal is to the caller. Its own words can name the
/// owner's account, so only the owner sees them.
fn refused(refusal: ProviderRefusal, caller: &Caller) -> Refusal {
    let code = match refusal.code {
        RequestErrorCode::InvalidRequest => ErrorCode::InvalidRequest,
        RequestErrorCode::UnknownModel => ErrorCode::ModelNotFound,
        RequestErrorCode::RateLimited => ErrorCode::RateLimited,
        RequestErrorCode::MissingCredential | RequestErrorCode::Retired => {
            ErrorCode::CapabilityUnavailable
        }
        _ => ErrorCode::ProviderFailure,
    };
    let message = match refusal.detail.filter(|_| caller.is_owner()) {
        Some(detail) => format!("{}: {detail}", refusal.reason),
        None => refusal.reason,
    };
    Refusal {
        retry_at: refusal.retry_at,
        ..Refusal::new(code, message).after_sending()
    }
}

/// Why the connection failed. It names the address the owner chose, so others
/// are told less.
fn told(caller: &Caller, provider: &str, reason: String) -> String {
    match caller.is_owner() {
        true => reason,
        false => format!("the connection to {provider} failed"),
    }
}

/// The value at a JSON pointer, made when it is not there.
fn at<'a>(body: &'a mut Map<String, Value>, pointer: &str) -> Result<&'a mut Value, String> {
    let mut names = pointer.split('/').skip(1);
    let first = names.next().unwrap_or_default();
    let mut found = body.entry(first).or_insert(Value::Null);
    let mut path = first.to_owned();
    for name in names {
        if found.is_null() {
            *found = json!({});
        }
        found = found
            .as_object_mut()
            .ok_or_else(|| format!("{path} must be an object"))?
            .entry(name)
            .or_insert(Value::Null);
        path = format!("{path}.{name}");
    }
    Ok(found)
}

/// Tell the provider the prices the reservation used, so that it charges no
/// more. A lower one the caller gave stays.
fn cap_prices(body: &mut Map<String, Value>, cap: &PriceCap, quote: &Quote) -> Result<(), String> {
    for unit in &cap.units {
        let price = quote
            .price_for(unit.unit, unit.per)
            .and_then(|price| price.parse::<f64>().ok());
        let Some(price) = price else { continue };
        let field = at(body, &format!("{}/{}", cap.field, unit.field))?;
        let lower = field.as_f64().filter(|given| *given < price);
        *field = json!(lower.unwrap_or(price));
    }
    Ok(())
}

async fn read_whole(answer: &mut ProviderAnswer) -> Result<Vec<u8>, (ErrorCode, String)> {
    let mut bytes = Vec::new();
    loop {
        match answer.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_ANSWER => {
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(_)) => return Err((ErrorCode::ResponseLimit, too_large())),
            Ok(None) => return Ok(bytes),
            Err(reason) => return Err((ErrorCode::TransportLost, reason)),
        }
    }
}

fn too_large() -> String {
    format!(
        "the provider's answer is larger than {} MiB",
        MAX_ANSWER / 1024 / 1024
    )
}

/// Puts what an answer cost on the request's record.
struct Meter {
    record: RequestRecord,
    quote: Option<Quote>,
    currency: String,
    /// Images are what was asked for, not text.
    makes_images: bool,
    /// The provider's id of the request is recorded.
    named: bool,
}

impl Meter {
    fn name(&mut self, id: String) {
        if !std::mem::replace(&mut self.named, true) {
            self.record.set_provider_request_id(id);
        }
    }

    /// The whole answer is here. Without figures that say what it cost, all
    /// that was reserved stays charged.
    fn settle(&self, usage: Option<Usage>, images: u64) {
        if images > 0 {
            self.record.report_images(images as usize);
        }
        if let Some(usage) = &usage {
            self.record.report_answer(&json!({"usage": usage.shown}));
        }
        let reported = usage.as_ref().and_then(|usage| usage.cost);
        let used = usage.map(|usage| usage.used);
        let tokens = used
            .as_ref()
            .and_then(|used| used.input_tokens.checked_add(used.output_tokens));
        let made = Used {
            images,
            ..Used::default()
        };
        let cost = match (&self.quote, reported) {
            (_, Some(amount)) => RequestCost {
                amount: Some(amount),
                unit: self.currency.clone(),
                source: CostSource::ProviderReported,
                prices: None,
            },
            (Some(quote), None) => {
                let by_image = images > 0 && quote.price_for(PriceUnit::OutputImage, 1).is_some();
                // Tokens and images both cost something then, or only one does.
                if by_image && !self.makes_images {
                    return self.record.leave_unsettled();
                }
                let used = match &used {
                    Some(used) => used,
                    None if by_image || quote.is_free() => &made,
                    // Earlier figures of a stream do not count either.
                    None => return self.record.leave_unsettled(),
                };
                match quote.cost(used) {
                    Ok(cost) => cost,
                    Err(reason) => {
                        tracing::warn!(%reason, "A cloud request stays charged as reserved");
                        return self.record.leave_unsettled();
                    }
                }
            }
            (None, None) if used.is_some() => RequestCost {
                amount: None,
                unit: self.currency.clone(),
                source: CostSource::Unknown,
                prices: None,
            },
            (None, None) => return self.record.leave_unsettled(),
        };
        self.record.settle(Settlement::Used {
            cost,
            tokens,
            images: Some(images),
        });
    }
}

fn only_images() -> Refusal {
    let reason = "the model answered with an image and no text. The request was charged";
    Refusal::new(ErrorCode::InvalidProviderResult, reason).after_sending()
}

/// What an answer held before only its text was left.
#[derive(Clone, Copy, Default)]
struct Kept {
    text: bool,
    images: bool,
    finished: bool,
}

/// Leaves only an answer's text in each choice's `field`.
fn keep_text(body: &mut Map<String, Value>, field: &str) -> Kept {
    let mut kept = Kept::default();
    let choices = body.get_mut("choices").and_then(Value::as_array_mut);
    for choice in choices.into_iter().flatten() {
        let Some(message) = choice.get_mut(field).and_then(Value::as_object_mut) else {
            continue;
        };
        let refusal = message.remove("refusal").filter(Value::is_string);
        let images = message.get("images").and_then(Value::as_array);
        kept.images |= images.is_some_and(|images| !images.is_empty());
        message
            .retain(|name, value| matches!(name.as_str(), "role" | "content") && !value.is_null());
        if let Some(refusal) = refusal {
            message.entry("content").or_insert(refusal);
        }
        let text = message.get("content").and_then(Value::as_str);
        kept.text |= text.is_some_and(|text| !text.is_empty());
        if field == "message" {
            message.entry("role").or_insert_with(|| json!("assistant"));
            // An answer can end before its text began.
            message.entry("content").or_insert_with(|| json!(""));
        }
        let reason = choice.get("finish_reason").and_then(Value::as_str);
        kept.finished |= reason.is_some();
        if reason.is_some_and(|reason| !matches!(reason, "stop" | "length" | "content_filter")) {
            choice["finish_reason"] = json!("stop");
        }
    }
    kept
}

/// A streamed answer on its way to the caller.
struct Streaming {
    answer: ProviderAnswer,
    guard: KeyGuard,
    provider: String,
    decoder: SseDecoder,
    events: Box<dyn Events>,
    meter: Meter,
    /// Held until the answer has ended.
    lifetime: GenerationTransport,
    caller: Caller,
    /// The name the caller asked for.
    model: Value,
    only_text: bool,
    /// What the answer held so far, when only its text is wanted.
    kept: Kept,
    read: usize,
    out: VecDeque<Bytes>,
    over: bool,
}

fn stream(streaming: Streaming) -> Response {
    let events = futures::stream::try_unfold(streaming, |mut streaming| async move {
        loop {
            if let Some(event) = streaming.out.pop_front() {
                return Ok(Some((event, streaming)));
            }
            if streaming.over {
                return Ok::<_, io::Error>(None);
            }
            let step = tokio::select! {
                biased;
                () = streaming.lifetime.cancelled() => {
                    streaming.meter.record.stopped();
                    return Err(io::Error::other("the request was cancelled"));
                }
                step = step(
                    &mut streaming.answer,
                    &mut streaming.decoder,
                    &mut streaming.read,
                ) => step,
            };
            streaming.take(step);
        }
    });
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(events),
    )
        .into_response()
}

/// What comes next from the provider.
enum Step {
    Event(String),
    /// Bytes that complete no event, such as a comment that keeps the
    /// connection alive.
    Nothing,
    Closed,
    Broken(ErrorCode, String),
}

/// Nothing is lost when this is dropped while it waits.
async fn step(answer: &mut ProviderAnswer, decoder: &mut SseDecoder, read: &mut usize) -> Step {
    let next = |decoder: &mut SseDecoder| match decoder.frame(false) {
        Ok(Some(event)) => Some(Step::Event(event)),
        Ok(None) => None,
        Err(ErrorCode::ResponseLimit) => Some(Step::Broken(ErrorCode::ResponseLimit, too_large())),
        Err(code) => Some(Step::Broken(
            code,
            "the provider's stream is not in a form Pumas knows".to_owned(),
        )),
    };
    if let Some(step) = next(decoder) {
        return step;
    }
    match answer.chunk().await {
        Err(reason) => Step::Broken(ErrorCode::TransportLost, reason),
        Ok(None) => Step::Closed,
        Ok(Some(chunk)) => {
            *read += chunk.len();
            if *read > MAX_ANSWER {
                return Step::Broken(ErrorCode::ResponseLimit, too_large());
            }
            decoder.feed(&chunk);
            next(decoder).unwrap_or(Step::Nothing)
        }
    }
}

impl Streaming {
    fn take(&mut self, step: Step) {
        match step {
            // Tells the caller's client that the answer is still coming.
            Step::Nothing => self.out.push_back(Bytes::from_static(b": waiting\n\n")),
            Step::Event(data) => self.event(data),
            Step::Closed if self.events.finished() => self.complete(),
            Step::Closed => self.fail(Refusal::new(
                ErrorCode::TransportLost,
                "the provider's answer ended before it was complete",
            )),
            Step::Broken(code, reason) => {
                self.answer.broke_off(&reason);
                let reason = match code {
                    ErrorCode::TransportLost => told(&self.caller, &self.provider, reason),
                    _ => reason,
                };
                self.end(Refusal::new(code, reason));
            }
        }
    }

    fn event(&mut self, data: String) {
        if !self.meter.named {
            let id = serde_json::from_str(&data)
                .ok()
                .and_then(|event| self.answer.request_id_in(&event));
            if let Some(id) = id {
                self.meter.name(id);
            }
        }
        match self.events.read(&data) {
            Ok(chunks) => {
                for chunk in chunks {
                    self.chunk(chunk);
                }
            }
            Err(Unusable::Error(error)) => {
                let refusal = refused(self.answer.error_inside(&error), &self.caller);
                return self.fail(refusal);
            }
            Err(Unusable::Invalid(what)) => {
                return self.fail(Refusal::new(
                    ErrorCode::InvalidProviderResult,
                    format!("the provider's stream cannot be used: {what}"),
                ))
            }
        }
        if self.events.ended() {
            self.complete();
        } else if self.events.finished() {
            // The caller may leave before the stream closes.
            self.meter.settle(self.events.usage(), self.events.images());
        }
    }

    fn chunk(&mut self, mut chunk: Map<String, Value>) {
        chunk.insert("model".into(), self.model.clone());
        if self.only_text {
            let kept = keep_text(&mut chunk, "delta");
            self.kept.text |= kept.text;
            self.kept.images |= kept.images;
            // The end of the answer says so instead.
            if kept.finished && self.no_text() {
                return;
            }
            let choices = chunk.get("choices").and_then(Value::as_array);
            if choices.is_none_or(Vec::is_empty) {
                return;
            }
        }
        let mut chunk = Value::Object(chunk);
        self.guard.clean(&mut chunk);
        self.push(&chunk);
    }

    fn push(&mut self, value: &Value) {
        self.out
            .push_back(Bytes::from(format!("data: {value}\n\n")));
    }

    fn complete(&mut self) {
        self.meter.settle(self.events.usage(), self.events.images());
        self.answer.succeeded();
        self.over = true;
        if self.no_text() {
            return self.push(&json!({"error": only_images().error()}));
        }
        self.out.push_back(Bytes::from_static(b"data: [DONE]\n\n"));
    }

    fn no_text(&self) -> bool {
        self.kept.images && !self.kept.text
    }

    /// The caller is told why. The reservation stays charged.
    fn fail(&mut self, refusal: Refusal) {
        self.answer.broke_off(&refusal.message);
        self.end(refusal);
    }

    fn end(&mut self, refusal: Refusal) {
        // Figures that came before it broke do not say what it cost.
        self.meter.record.leave_unsettled();
        self.meter.record.result_unknown();
        self.push(&json!({"error": refusal.error()}));
        self.over = true;
    }
}

#[cfg(test)]
#[path = "remote_requests_tests.rs"]
mod tests;
