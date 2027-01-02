//! The caller of a request, and the access policy applied to it (ADR 0018
//! section 6).
//!
//! [`authenticate`] establishes the [`Caller`] at the connection: an endpoint
//! key on `/v1`, a connector's listener, or the owner. Handlers take the
//! `Caller` as an extractor, which fails closed: a route no middleware
//! identified a caller for answers an error, never as the owner. Every
//! route then asks [`Caller::decide`], which is the policy's one decision.

use crate::contract::model_operations::{Capability, ErrorCode};
use crate::request_record::RequestRecord;
use crate::server::AppState;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pumas_library::access::{
    AccessPolicy, AccessQuery, Decision, Denial, DenialCode, KeyRefusalCode, ModelRef,
    OperationName, Principal,
};
use serde_json::json;
use std::sync::Arc;

/// Who a request belongs to, and its record in the usage ledger when it runs
/// a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Caller {
    principal: Principal,
    record: Option<RequestRecord>,
}

impl From<Principal> for Caller {
    fn from(principal: Principal) -> Self {
        Self {
            principal,
            record: None,
        }
    }
}

impl Caller {
    /// The desktop, and `/v1` requests without an endpoint key.
    pub(crate) fn owner() -> Self {
        Principal::Owner.into()
    }

    /// The callers of a connector's listener.
    pub(crate) fn connector(id: &str) -> Self {
        Principal::Plugin(id.to_owned()).into()
    }

    /// This caller, making the request that `record` is of.
    pub(crate) fn with_record(self, record: RequestRecord) -> Self {
        Self {
            record: Some(record),
            ..self
        }
    }

    /// Tell the request's record something, when it has one.
    pub(crate) fn record(&self, tell: impl FnOnce(&RequestRecord)) {
        if let Some(record) = &self.record {
            tell(record);
        }
    }

    /// The request's record, which a cloud request cannot do without.
    pub(crate) fn open_record(&self) -> Option<RequestRecord> {
        self.record.clone()
    }

    pub(crate) fn principal(&self) -> &Principal {
        &self.principal
    }

    pub(crate) fn is_owner(&self) -> bool {
        self.principal == Principal::Owner
    }

    /// Whether this caller may use a served library model for the operation
    /// that goes by `operation`; no name asks whether it may use it at all.
    pub(crate) fn decide(
        &self,
        policy: &AccessPolicy,
        model_id: &str,
        operation: &[OperationName],
    ) -> Decision {
        // A served model is the library's, whatever its id looks like.
        let model = ModelRef::Local(model_id.to_owned());
        self.decide_model(policy, &model, true, operation)
    }

    /// The same for any model, local or remote.
    pub(crate) fn decide_model(
        &self,
        policy: &AccessPolicy,
        model: &ModelRef,
        model_exists: bool,
        operation: &[OperationName],
    ) -> Decision {
        policy.decide(&AccessQuery {
            principal: &self.principal,
            model,
            model_exists,
            operation,
        })
    }

    /// What this caller is told of a denial. A model it has not been granted
    /// and one that is not served read the same, so names cannot be tried out
    /// to find what the owner has.
    pub(crate) fn told(&self, denial: Denial) -> Denial {
        let hidden = matches!(
            denial.code,
            DenialCode::UnknownModel | DenialCode::ModelNotGranted
        );
        if self.is_owner() || !hidden {
            return denial;
        }
        Denial {
            code: DenialCode::ModelNotGranted,
            reason: "this caller has not been granted a model of this name".to_owned(),
        }
    }

    /// The denial for a name no served model has.
    pub(crate) fn unknown_model(&self, policy: &AccessPolicy) -> Option<Denial> {
        policy
            .decide(&AccessQuery {
                principal: &self.principal,
                model: &ModelRef::Local(String::new()),
                model_exists: false,
                operation: &[],
            })
            .denied()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Response> {
        parts.extensions.get::<Self>().cloned().ok_or_else(|| {
            tracing::error!(path = %parts.uri.path(), "a request reached its route without a caller");
            refusal(
                parts.uri.path(),
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Unauthenticated,
                "Pumas did not establish who this request is from, so it was refused",
            )
        })
    }
}

/// The names a capability can be granted by: its own, and the OpenAI
/// endpoint that runs it.
pub(crate) fn capability_names(capability: Capability) -> Vec<OperationName> {
    let own = crate::handlers::capability_name(capability);
    [
        Some(own.as_str()),
        crate::handlers::openai_endpoint_name(capability),
    ]
    .into_iter()
    .flatten()
    .filter_map(|name| OperationName::parse(name).ok())
    .collect()
}

/// The names a capability is granted by at the OpenAI route that runs it. A
/// route asks for the main capability of its endpoint, whatever the request
/// holds, so a grant of another one that shares the endpoint does not open
/// it.
pub(crate) fn route_names(capability: Capability) -> Vec<OperationName> {
    crate::handlers::openai_endpoint_name(capability)
        .and_then(|endpoint| OperationName::parse(endpoint).ok())
        .map_or_else(|| capability_names(capability), equivalent_names)
}

/// The names of the operation that goes by `name`: itself and, for the main
/// capability of an OpenAI endpoint, that endpoint; or the reverse.
pub(crate) fn equivalent_names(name: OperationName) -> Vec<OperationName> {
    let by_name = |capability: &Capability| {
        crate::handlers::openai_endpoint_name(*capability) == Some(name.as_str())
            || crate::handlers::capability_name(*capability) == name.as_str()
    };
    // The first capability of an endpoint is the one its route runs.
    match Capability::ALL
        .iter()
        .find(|capability| by_name(capability))
    {
        Some(capability) => capability_names(*capability),
        None => vec![name],
    }
}

/// Every name a grant's `operations` may use.
pub(crate) fn operation_names() -> std::collections::BTreeSet<OperationName> {
    Capability::ALL
        .into_iter()
        .flat_map(capability_names)
        .collect()
}

/// What `Authorization` presents as an endpoint key, when the request
/// carries one. A credential that does not start as a key is not one: many
/// OpenAI clients send a placeholder, and `/v1` ignores it, as it always has.
/// One that does, but is quoted, has no `Bearer` or is garbled, is a key that
/// is not valid, never no key.
fn endpoint_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .find(|value| AccessPolicy::claims_endpoint_key(&String::from_utf8_lossy(value.as_bytes())))
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|text| text.trim().split_once(' '))
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                // Empty text is no key's value.
                .map_or("", |(_, token)| token.trim())
        })
}

/// Gateway middleware: establish the caller, or refuse with the reason. A
/// key that is refused is never the owner.
pub(crate) async fn authenticate(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let policy = match state.api.access_policy() {
        Ok(policy) => policy,
        Err(error) => {
            return refusal(
                &path,
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::CapabilityUnavailable,
                &format!("the access policy is not available: {error}"),
            )
        }
    };
    let caller = match endpoint_key(request.headers()) {
        Some(key) => policy.authenticate(key).await,
        None if names_one_artifact(&request) => Ok(Principal::Owner),
        None => policy.authenticate_without_key(),
    };
    let caller = match caller {
        Ok(principal) => Caller::from(principal),
        Err(refused) if refused.code == KeyRefusalCode::Unverifiable => {
            return refusal(
                &path,
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::CapabilityUnavailable,
                &refused.reason,
            )
        }
        Err(refused) => return unauthenticated(&path, &refused.reason),
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

/// Middleware for the desktop's routes: an endpoint key is for `/v1`, and is
/// not taken for the owner here.
pub(crate) async fn refuse_endpoint_keys(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if (path == "/rpc" || path.starts_with("/events/")) && endpoint_key(request.headers()).is_some()
    {
        return denied(
            path,
            "an endpoint key is for the /v1 routes; this route is Pumas's own window's",
        );
    }
    next.run(request).await
}

/// Reading one artifact by its id. The id is 128 random bits that only its
/// maker was told, and Pumas's own window reads artifacts this way without a
/// key.
fn names_one_artifact(request: &Request) -> bool {
    request.method() == axum::http::Method::GET
        && request
            .uri()
            .path()
            .strip_prefix("/v1/artifacts/")
            .is_some_and(crate::artifacts::valid_id)
}

fn unauthenticated(path: &str, reason: &str) -> Response {
    let mut response = refusal(
        path,
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
        reason,
    );
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// `access_denied`, in the error shape of the route at `path`.
pub(crate) fn denied(path: &str, reason: &str) -> Response {
    refusal(path, StatusCode::FORBIDDEN, ErrorCode::AccessDenied, reason)
}

/// A refusal in the error shape of the route at `path`: the model-operations
/// contract's on its three routes, the OpenAI one elsewhere.
pub(crate) fn refusal(path: &str, status: StatusCode, code: ErrorCode, reason: &str) -> Response {
    let typed = matches!(
        path,
        "/v1/served-models" | "/v1/capabilities" | "/v1/model-operations"
    );
    let body = if typed {
        json!({
            "contract_version": crate::contract::model_operations::CONTRACT_VERSION,
            "request_id": null,
            "error": {"code": code, "outcome": "not_admitted", "message": reason},
        })
    } else {
        json!({"error": {"message": reason, "type": "pumas_error", "code": code}})
    };
    (status, Json(body)).into_response()
}

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
pub(crate) mod unkeyed_tests;
