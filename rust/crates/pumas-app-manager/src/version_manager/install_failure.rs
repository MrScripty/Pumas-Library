//! The last failed installation attempt a version manager keeps, so a client
//! that was not watching (another view, a reload) can still show why it
//! failed.
//!
//! One failure is kept per manager. A new attempt replaces it and the user
//! can dismiss it; a cancelled attempt is not a failure. It lives in memory:
//! a restarted backend has no failed attempt to report.

use pumas_library::models::InstallationProgress;
use pumas_library::PumasError;

/// An installation or repair attempt that ended in failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    /// The version the attempt installed or repaired.
    pub tag: String,
    /// When the attempt started, as its progress reports it (RFC 3339). With
    /// the app it identifies the attempt, so a dismissal cannot clear a
    /// later one.
    pub started_at: String,
    /// Why it failed.
    pub error: String,
}

impl InstallFailure {
    /// The failure of the attempt at `tag` that ended with `error`, taking
    /// its start from the attempt's settled `progress`, or `None` when the
    /// attempt was cancelled (by the user, or by shutdown).
    pub(crate) fn of_attempt(
        tag: &str,
        progress: Option<&InstallationProgress>,
        error: &PumasError,
        cancelled: bool,
    ) -> Option<Self> {
        if cancelled
            || matches!(
                error,
                PumasError::InstallationCancelled | PumasError::DownloadCancelled
            )
        {
            return None;
        }
        // The progress is this attempt's: the failure path started tracking
        // it when nothing had. Its start is the attempt's identity.
        let started_at = progress
            .filter(|progress| progress.tag.as_deref() == Some(tag))
            .and_then(|progress| progress.started_at.clone())
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        Some(Self {
            tag: tag.to_owned(),
            started_at,
            error: error.to_string(),
        })
    }
}

/// What a version manager reports about installation, read at one instant:
/// a reader sees an attempt either running or ended, never neither.
#[derive(Debug, Clone)]
pub struct InstallStatus {
    /// The version being installed or repaired, if one is.
    pub installing_tag: Option<String>,
    /// The installation progress, as `get_installation_progress` reports it.
    pub progress: Option<InstallationProgress>,
    /// The last failed attempt, until a new attempt starts or it is dismissed.
    pub last_failure: Option<InstallFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(tag: &str, started_at: &str) -> InstallationProgress {
        InstallationProgress {
            tag: Some(tag.into()),
            started_at: Some(started_at.into()),
            ..InstallationProgress::default()
        }
    }

    #[test]
    fn a_failure_takes_its_start_from_the_attempts_progress() {
        let progress = progress("b2", "2026-12-22T10:00:00+00:00");
        let error = PumasError::InstallationFailed {
            message: "no asset for this host".into(),
        };
        let failure = InstallFailure::of_attempt("b2", Some(&progress), &error, false).unwrap();
        assert_eq!(failure.tag, "b2");
        assert_eq!(failure.started_at, "2026-12-22T10:00:00+00:00");
        assert!(failure.error.contains("no asset for this host"));
    }

    #[test]
    fn cancellations_are_not_failures() {
        let error = PumasError::InstallationFailed {
            message: "stopped".into(),
        };
        assert!(InstallFailure::of_attempt("b2", None, &error, true).is_none());
        for error in [
            PumasError::InstallationCancelled,
            PumasError::DownloadCancelled,
        ] {
            assert!(InstallFailure::of_attempt("b2", None, &error, false).is_none());
        }
    }

    #[test]
    fn another_attempts_progress_does_not_name_the_start() {
        let other = progress("b1", "2026-01-01T00:00:00+00:00");
        let error = PumasError::InstallationFailed {
            message: "x".into(),
        };
        let failure = InstallFailure::of_attempt("b2", Some(&other), &error, false).unwrap();
        assert_ne!(failure.started_at, "2026-01-01T00:00:00+00:00");
    }
}
