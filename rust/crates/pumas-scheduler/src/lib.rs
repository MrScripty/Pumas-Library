//! When a request to the gateway runs, and which local model is loaded for it
//! (ADR 0021).
//!
//! The [`Scheduler`] is told facts, each with a time, and answers with
//! [`Decision`]s. It does no I/O, reads no clock, starts nothing and keeps
//! nothing on disk; its owner observes the runtimes and carries out what it
//! decides. The order of calls is therefore the whole behaviour, and the tests
//! run it with simulated time.
//!
//! The owner's loop:
//!
//! 1. Tell it what happened: [`Scheduler::arrive`], [`Scheduler::leave`],
//!    [`Scheduler::observe`], [`Scheduler::load_ended`],
//!    [`Scheduler::unload_ended`].
//! 2. Call [`Scheduler::decide`] and carry out the answers. When it asks for
//!    [`Decision::SampleMemory`], sample, call [`Scheduler::memory_sampled`] and
//!    decide again.
//!    Looks at what is served are told in the order they were made, by nobody
//!    else. Who only wants to show something uses a clone.
//! 3. Decide again at [`Scheduler::wake_at`] if nothing happened before.
//!
//! A cloud request takes no local memory, so it has its own, shorter way:
//! [`Scheduler::arrive_for_cloud`], [`Scheduler::decide_cloud`] and
//! [`Scheduler::cloud_wakes_at`].

mod cloud;
#[cfg(test)]
mod cloud_tests;
mod order;
mod outlook;
mod request;
mod scheduler;
mod status;
#[cfg(test)]
mod tests;
mod unload;

pub use cloud::{CloudRequest, CloudTurn, ProviderStatus};
pub use request::{
    Caller, LoadPlan, Memory, Millis, Needs, Priority, Refusal, RefusalCode, Request, RequestId,
    ServingKey, Who, Why,
};
pub use scheduler::{Decision, LoadOutcome, LoadedModel, Observation, Scheduler, Settings};
pub use status::{ActivityStatus, LoadedStatus, QueueStatus, WaitingFor, WaitingStatus};
pub use unload::{Lease, LeaseId, Preview, Protection, UnloadOutcome, UnloadReason};
