//! Connector plugins at run time (ADR 0017): argv templates, the event
//! decoder, secret pipes, restart backoff, the privacy notice and the
//! persisted settings. The supervisor that drives them lives in `pumas-rpc`
//! beside the connector listener it opens.

pub mod events;
pub mod process;
pub mod settings;
pub mod template;

use sha2::{Digest, Sha256};
use std::time::Duration;

/// The revision of the privacy notice's wording (ADR 0017 section 3). Raise
/// it when the wording changes, so the owner is asked again.
pub const NOTICE_REVISION: u32 = 1;

/// The notice version a connector's owner accepts: the wording's revision
/// and a digest of what the network discloses, so a manifest that discloses
/// more asks again.
pub fn notice_version(discloses: &[String]) -> String {
    let mut hasher = Sha256::new();
    for item in discloses {
        hasher.update(item.as_bytes());
        hasher.update([0]);
    }
    let digest = hex::encode(hasher.finalize());
    format!("{NOTICE_REVISION}-{}", &digest[..12])
}

/// The restart delay after `failures` consecutive unexpected exits:
/// exponential from one second, capped at five minutes, with full jitter in
/// the upper half so restarts of several connectors spread out. `jitter` is
/// a value in `[0, 1)`.
pub fn restart_delay(failures: u32, jitter: f64) -> Duration {
    const BASE_MS: u64 = 1_000;
    const CAP_MS: u64 = 300_000;
    let exponential = BASE_MS.saturating_mul(1u64 << failures.min(20)).min(CAP_MS);
    let jitter = jitter.clamp(0.0, 1.0);
    let half = exponential / 2;
    Duration::from_millis(half + (half as f64 * jitter) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_delay_grows_is_capped_and_jittered() {
        assert_eq!(restart_delay(0, 0.0), Duration::from_millis(500));
        assert_eq!(restart_delay(0, 0.999_999), Duration::from_millis(999));
        assert_eq!(restart_delay(3, 0.0), Duration::from_millis(4_000));
        assert_eq!(restart_delay(40, 0.0), Duration::from_millis(150_000));
    }

    #[test]
    fn the_notice_version_changes_with_what_is_disclosed() {
        let one = notice_version(&["box_name".into()]);
        let two = notice_version(&["box_name".into(), "models".into()]);
        assert_ne!(one, two);
        assert!(one.starts_with("1-"));
    }
}
