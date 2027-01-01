//! What the scheduler knows of one request. It is part of the request's usage
//! record, so it ends when the answer has been delivered or the caller left.

use super::{RequestScheduler, ScheduleRefusal};
use crate::contract::model_operations::ErrorCode;
use crate::http_transport::RequestDisconnect;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use pumas_library::usage::Label;
use pumas_scheduler::{Millis, Priority, RequestId, ServingKey};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most seconds a request waits before it runs.
pub(crate) const MAX_WAIT_HEADER: &str = "x-pumas-max-wait";
/// `never`: use a local model only if it is loaded.
pub(crate) const LOAD_HEADER: &str = "x-pumas-load";
/// `interactive`, `normal` or `background`. On an answer: the one that was used,
/// when the request asked for one.
pub(crate) const PRIORITY_HEADER: &str = "x-pumas-priority";
/// On an answer: how long the request waited, and whether it had its model
/// loaded.
pub(crate) const WAITED_HEADER: &str = "x-pumas-waited-ms";
pub(crate) const LOADED_HEADER: &str = "x-pumas-loaded";

/// A request that came through the network listener carries this.
#[derive(Clone, Copy)]
pub(crate) struct FromNetwork;

/// What a request says about waiting.
#[derive(Clone, Default)]
pub(crate) struct Hints {
    pub(super) max_wait: Option<Millis>,
    /// A local model may be loaded for it.
    pub(super) may_load: bool,
    pub(super) priority: Option<Priority>,
    /// Why what it says cannot be used.
    pub(super) unusable: Option<String>,
    pub(super) app: Option<Label>,
    pub(super) group: Option<Label>,
    pub(super) disconnect: Option<RequestDisconnect>,
    pub(super) from_network: bool,
}

impl Hints {
    /// A request that says nothing.
    pub(crate) fn none(disconnect: Option<RequestDisconnect>) -> Self {
        Self {
            may_load: true,
            disconnect,
            ..Self::default()
        }
    }

    pub(crate) fn read(
        headers: &HeaderMap,
        app: Option<Label>,
        group: Option<Label>,
        disconnect: Option<RequestDisconnect>,
        from_network: bool,
    ) -> Self {
        let mut hints = Self {
            app,
            group,
            from_network,
            ..Self::none(disconnect)
        };
        let text = |name| headers.get(name).map(|value| value.to_str().unwrap_or(""));
        if let Some(seconds) = text(MAX_WAIT_HEADER) {
            match seconds.trim().parse::<u32>() {
                Ok(seconds) => hints.max_wait = Some(u64::from(seconds) * 1000),
                Err(_) => {
                    hints.unusable =
                        Some("X-Pumas-Max-Wait must be a whole number of seconds".into());
                }
            }
        }
        match text(LOAD_HEADER).map(str::trim) {
            None | Some("allow") => {}
            Some("never") => hints.may_load = false,
            Some(_) => {
                hints.unusable = Some("X-Pumas-Load must be allow or never".into());
            }
        }
        match text(PRIORITY_HEADER).map(|name| priority_named(name.trim())) {
            None => {}
            Some(Some(priority)) => hints.priority = Some(priority),
            Some(None) => {
                hints.unusable =
                    Some("X-Pumas-Priority must be interactive, normal or background".into());
            }
        }
        hints
    }
}

const PRIORITIES: [(Priority, &str); 3] = [
    (Priority::Interactive, "interactive"),
    (Priority::Normal, "normal"),
    (Priority::Background, "background"),
];

fn priority_named(name: &str) -> Option<Priority> {
    let mut all = PRIORITIES.into_iter();
    all.find(|(_, its)| *its == name)
        .map(|(priority, _)| priority)
}

/// Here, because the contract is also exported by a build without the rules.
impl From<Priority> for crate::contract::RequestPriority {
    fn from(priority: Priority) -> Self {
        match priority {
            Priority::Interactive => Self::Interactive,
            Priority::Normal => Self::Normal,
            Priority::Background => Self::Background,
        }
    }
}

fn name_of(priority: Priority) -> &'static str {
    let mut all = PRIORITIES.into_iter();
    all.find(|(its, _)| *its == priority)
        .map_or("normal", |(_, name)| name)
}

/// A request the scheduler counts, waiting or running, until this is dropped.
pub(super) struct Turn {
    scheduler: RequestScheduler,
    pub(super) id: RequestId,
    pub(super) key: ServingKey,
}

impl Turn {
    pub(super) fn new(scheduler: RequestScheduler, id: RequestId, key: ServingKey) -> Self {
        Self { scheduler, id, key }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.scheduler.left(self.id);
    }
}

#[derive(Default)]
struct State {
    /// Absent for a request that is never scheduled, such as a connector's.
    hints: Option<Hints>,
    /// The way to end a request without hints.
    ends: Option<RequestDisconnect>,
    turn: Option<Turn>,
    /// How long it waited, and whether a model was loaded for it.
    waited: Option<(Millis, bool)>,
    /// The serving it was admitted to.
    admitted: Option<ServingKey>,
    refusal: Option<ScheduleRefusal>,
    /// Until when it may wait for the end of an unload.
    stays_until: Option<Millis>,
    /// When it first asked to go to its cloud provider.
    arrived: Option<Millis>,
    /// The priority it has, once it was used.
    priority: Option<Priority>,
}

/// One request's place with the scheduler.
#[derive(Default)]
pub(crate) struct Slot(Mutex<State>);

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let turn = self.state().turn.as_ref().map(|turn| turn.id);
        f.debug_struct("Slot").field("turn", &turn).finish()
    }
}

impl Slot {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The request may be scheduled, with these wishes.
    pub(crate) fn set_hints(&self, hints: Hints) {
        self.state().hints = Some(hints);
    }

    /// The request is never scheduled, and ends with this.
    pub(crate) fn set_end(&self, end: RequestDisconnect) {
        self.state().ends = Some(end);
    }

    /// The way to end the request.
    pub(super) fn end(&self) -> Option<RequestDisconnect> {
        let state = self.state();
        let hints = state.hints.as_ref();
        hints
            .and_then(|hints| hints.disconnect.clone())
            .or_else(|| state.ends.clone())
    }

    pub(super) fn hints(&self) -> Option<Hints> {
        self.state().hints.clone()
    }

    /// What the scheduler decided earlier for this request.
    pub(super) fn refusal(&self) -> Option<ScheduleRefusal> {
        self.state().refusal.clone()
    }

    /// Until when the request may wait for the end of an unload, however often the
    /// model is looked up for it.
    pub(super) fn stays_until(&self, at_most: Millis) -> Millis {
        *self.state().stays_until.get_or_insert(at_most)
    }

    /// What the request has, or had, a turn as.
    pub(super) fn turn(&self) -> Option<RequestId> {
        self.state().turn.as_ref().map(|turn| turn.id)
    }

    pub(super) fn has_waited(&self) -> bool {
        self.state().waited.is_some()
    }

    /// The model the request counts for.
    pub(super) fn counts_for(&self, key: &ServingKey) -> bool {
        self.state()
            .turn
            .as_ref()
            .is_some_and(|turn| turn.key == *key)
    }

    pub(super) fn set_turn(&self, turn: Turn) {
        let former = self.state().turn.replace(turn);
        // Its end is told to the scheduler, outside this lock.
        drop(former);
    }

    /// The request does not run on its model after all.
    pub(crate) fn leave(&self) {
        let turn = self.state().turn.take();
        drop(turn);
    }

    pub(super) fn has_priority(&self, priority: Priority) {
        self.state().priority = Some(priority);
    }

    pub(super) fn admitted(&self, waited: Millis, loaded: bool, serving: ServingKey) {
        let mut state = self.state();
        state.waited = Some((waited, loaded));
        if let Some(turn) = &mut state.turn {
            turn.key = serving.clone();
        }
        state.admitted = Some(serving);
    }

    /// When it first arrived, `now` if that is this moment.
    pub(super) fn arrived_at(&self, now: Millis) -> Millis {
        *self.state().arrived.get_or_insert(now)
    }

    /// Its cloud provider can have it, after it waited so long in all.
    pub(super) fn waited_for_cloud(&self, waited: Millis) {
        self.state().waited = Some((waited, false));
    }

    /// The serving the request waited for. It may go by another name than the
    /// one the request used.
    pub(crate) fn admitted_to(&self) -> Option<ServingKey> {
        self.state().admitted.clone()
    }

    pub(super) fn refused(&self, waited: Option<Millis>, refusal: ScheduleRefusal) {
        let turn = {
            let mut state = self.state();
            state.waited = waited.map(|waited| (waited, false));
            state.refusal = Some(refusal);
            state.turn.take()
        };
        drop(turn);
    }

    /// Tell the client what the scheduler did, and whether to ask again.
    pub(crate) fn advise(&self, response: &mut Response) {
        let state = self.state();
        let headers = response.headers_mut();
        if let Some((waited, loaded)) = state.waited {
            headers.insert(
                HeaderName::from_static(WAITED_HEADER),
                HeaderValue::from(waited),
            );
            headers.insert(
                HeaderName::from_static(LOADED_HEADER),
                HeaderValue::from_static(if loaded { "true" } else { "false" }),
            );
        }
        let asked = state.hints.as_ref().and_then(|hints| hints.priority);
        if let Some(priority) = state.priority.filter(|_| asked.is_some()) {
            headers.insert(
                HeaderName::from_static(PRIORITY_HEADER),
                HeaderValue::from_static(name_of(priority)),
            );
        }
        let Some(refusal) = &state.refusal else {
            return;
        };
        match refusal.retry_after {
            Some(wait) => {
                headers.insert(
                    header::RETRY_AFTER,
                    HeaderValue::from(wait.div_ceil(1000).max(1)),
                );
            }
            None if refusal.code != ErrorCode::InvalidRequest => {
                headers.insert(
                    HeaderName::from_static(crate::handlers::NO_RETRY),
                    HeaderValue::from_static("false"),
                );
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(headers: &[(&'static str, &'static str)]) -> Hints {
        let headers = headers
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect();
        Hints::read(&headers, None, None, None, false)
    }

    #[test]
    fn hints_are_read_and_wrong_ones_are_named() {
        let none = read(&[]);
        assert!(none.may_load && none.max_wait.is_none() && none.unusable.is_none());
        let hints = read(&[(MAX_WAIT_HEADER, "30"), (LOAD_HEADER, "never")]);
        assert_eq!((hints.max_wait, hints.may_load), (Some(30_000), false));
        assert!(read(&[(LOAD_HEADER, "allow")]).may_load);
        for (priority, name) in PRIORITIES {
            assert_eq!(read(&[(PRIORITY_HEADER, name)]).priority, Some(priority));
        }
        for (header, name) in [
            ((MAX_WAIT_HEADER, "soon"), "X-Pumas-Max-Wait"),
            ((MAX_WAIT_HEADER, "-1"), "X-Pumas-Max-Wait"),
            ((MAX_WAIT_HEADER, ""), "X-Pumas-Max-Wait"),
            ((LOAD_HEADER, "maybe"), "X-Pumas-Load"),
            ((PRIORITY_HEADER, "urgent"), "X-Pumas-Priority"),
        ] {
            assert!(read(&[header]).unusable.unwrap().contains(name));
        }
    }
}
