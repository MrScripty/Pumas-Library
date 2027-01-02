//! Network utilities for HTTP operations, retries, and resilience.
//!
//! This module provides:
//! - Retry logic with exponential backoff and jitter
//! - Circuit breaker pattern for network resilience
//! - HTTP client with rate limiting awareness
//! - GitHub API integration
//! - NetworkManager for centralized connectivity management
//! - WebSource traits for extensible web source registration

pub mod activity;
mod circuit_breaker;
pub(crate) mod client;
pub(crate) mod github;
mod manager;
mod public_fetch;
mod retry;
mod ttl_cache;
mod web_source;

pub use activity::{
    ActivityError, ActivityUpdate, CopyableSource, MeasurementBasis, MeasurementCoverage,
    NetworkActivityRegistry, OperationId, TransferActivity, TransferDirection, TransferId,
    TransferState,
};
pub use circuit_breaker::{
    CircuitBreaker, CircuitBreakerConfig, CircuitBreakerStats, CircuitState,
};
pub use client::{HttpClient, RateLimitState};
pub use github::{
    GitHubAsset, GitHubClient, GitHubRelease, ReleaseListing, ReleaseRefreshFailure, ReleasesCache,
};
pub use manager::{ConnectivityConfig, ConnectivityState, NetworkManager, NetworkStatus};
pub use public_fetch::is_public;
pub(crate) use public_fetch::{FetchRefusal, HubAccess, PublicFetcher};
pub use retry::{retry_async, RetryConfig, RetryStats};
pub use web_source::{CacheStrategy, DynWebSource, WebSource, WebSourceId};

#[cfg(test)]
pub(crate) use public_fetch::tests as fixtures;
