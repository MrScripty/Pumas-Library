//! Shows what unfinished S3 imports left on the disk, and discards it. Core owns
//! the files and their records; this adds what the import worker holds.
use super::*;
use pumas_library::{
    PumasApi, S3DiscardOutcome, S3DiscardRefusal, S3DiscardRefusalReason, S3ImportLeftover,
    S3LeftoverState,
};

/// A reply has to stay within the desktop's limit for S3 replies (64 KiB).
const LIST_BYTES: usize = 56 * 1024;

impl S3Imports {
    pub(crate) async fn leftovers(&self, api: &PumasApi) -> Result<S3LeftoversOutcome> {
        let leftovers = match api.s3_import_leftovers().await {
            Ok(leftovers) => leftovers,
            Err(error) => {
                return Ok(S3LeftoversOutcome::Failed {
                    error: PublicError::from_pumas(&error),
                })
            }
        };
        // The worker still settles an import after core has finished it.
        let running = self
            .0
            .lock()
            .map_err(|_| unavailable())?
            .current
            .as_ref()
            .filter(|current| current.result.is_none())
            .map(|current| current.id.clone());
        Ok(S3LeftoversOutcome::listed(
            leftovers
                .into_iter()
                .filter(|leftover| {
                    running.is_none() || leftover.operation_id.map(|id| id.to_string()) != running
                })
                .collect(),
        ))
    }

    /// Discard the files of one import. The removal runs to its end even when
    /// the caller stops waiting for it.
    pub(crate) async fn discard(
        &self,
        api: &Arc<PumasApi>,
        request: S3DiscardParams,
    ) -> Result<S3DiscardOutcomeWire> {
        let operation_id = request.operation_id;
        let operation = operation_id.parse().map_err(|_| unavailable())?;
        let held = match self.begin_discard(&operation_id)? {
            Ok(held) => held,
            Err(outcome) => return Ok(outcome),
        };
        let client = self.clone();
        let api = api.clone();
        tokio::spawn(async move {
            let (attempt, retained) = match held {
                Some(Held { attempt, retained }) => (Some(attempt), retained),
                None => (None, None),
            };
            let retained = Arc::new(Mutex::new(retained));
            let release = {
                let retained = retained.clone();
                move || drop(retained.lock().map(|mut retained| retained.take()))
            };
            let outcome = api.discard_s3_import_releasing(operation, release).await;
            if let Some(attempt) = attempt {
                let gone = matches!(
                    outcome,
                    Ok(S3DiscardOutcome::Discarded { .. } | S3DiscardOutcome::NotFound)
                );
                let retained = retained.lock().ok().and_then(|mut kept| kept.take());
                client.finish_discard(&operation_id, &attempt, gone, retained);
            }
            match outcome {
                Ok(S3DiscardOutcome::Discarded { freed_bytes }) => {
                    S3DiscardOutcomeWire::Discarded {
                        operation_id,
                        freed_bytes: freed_bytes.to_string(),
                    }
                }
                Ok(S3DiscardOutcome::Refused(refusal)) => S3DiscardOutcomeWire::Refused {
                    operation_id,
                    refusal: refusal.into(),
                },
                Ok(S3DiscardOutcome::NotFound) => S3DiscardOutcomeWire::NotFound { operation_id },
                Err(error) => S3DiscardOutcomeWire::Failed {
                    operation_id,
                    error: PublicError::from_pumas(&error),
                },
            }
        })
        .await
        .map_err(|_| unavailable())
    }

    /// Take what the worker holds of a finished import, so no retry starts
    /// meanwhile. `None` when the worker does not know the import.
    fn begin_discard(
        &self,
        id: &str,
    ) -> Result<std::result::Result<Option<Held>, S3DiscardOutcomeWire>> {
        let mut state = self.0.lock().map_err(|_| unavailable())?;
        if state.sender.as_ref().is_none_or(mpsc::Sender::is_closed) {
            return Ok(Err(S3DiscardOutcomeWire::Unavailable));
        }
        let Some(current) = state.current.as_mut().filter(|current| current.id == id) else {
            return Ok(Ok(None));
        };
        if current.result.is_none() {
            let publishing = current.progress.borrow().phase == S3ModelImportPhase::Finalizing;
            let reason = if publishing {
                S3DiscardRefusalReason::Publishing
            } else {
                S3DiscardRefusalReason::Running
            };
            return Ok(Err(S3DiscardOutcomeWire::Refused {
                operation_id: id.to_owned(),
                refusal: reason.refusal().into(),
            }));
        }
        Ok(Ok(Some(Held {
            attempt: current.attempt.clone(),
            retained: current.retained.take(),
        })))
    }

    /// When its files are gone, the import keeps its result but no work, and
    /// another one can start. When nothing was removed, it can be retried as
    /// before.
    fn finish_discard(
        &self,
        id: &str,
        attempt: &Arc<()>,
        gone: bool,
        retained: Option<RetainedTransfer>,
    ) {
        if let Ok(mut state) = self.0.lock() {
            if let Some(current) = state
                .current
                .as_mut()
                .filter(|current| current.id == id && Arc::ptr_eq(&current.attempt, attempt))
            {
                if gone {
                    current.result = current.result.take().map(without_retained_work);
                } else {
                    current.retained = retained;
                }
            }
        }
    }
}

/// What the worker holds of an import while its files are being discarded.
struct Held {
    attempt: Arc<()>,
    /// Keeps the folder open, which on some platforms keeps it from being
    /// removed: it has to be let go of right before that.
    retained: Option<RetainedTransfer>,
}

impl S3LeftoversOutcome {
    /// As many leftovers as fit, in the order given (largest first).
    fn listed(leftovers: Vec<S3ImportLeftover>) -> Self {
        let total = leftovers.len();
        let mut size = 0;
        let leftovers: Vec<_> = leftovers
            .into_iter()
            .map(S3LeftoverWire::from)
            .take_while(|leftover| {
                size += serde_json::to_vec(leftover).map_or(LIST_BYTES, |json| json.len() + 1);
                size <= LIST_BYTES
            })
            .collect();
        Self::Listed {
            omitted: u32::try_from(total - leftovers.len()).unwrap_or(u32::MAX),
            leftovers,
        }
    }
}

impl From<S3ImportLeftover> for S3LeftoverWire {
    fn from(leftover: S3ImportLeftover) -> Self {
        Self {
            operation_id: leftover.operation_id.map(|id| id.to_string()),
            state: match leftover.state {
                S3LeftoverState::Incomplete => S3LeftoverStateWire::Incomplete,
                S3LeftoverState::NotPublished => S3LeftoverStateWire::NotPublished,
                S3LeftoverState::Published => S3LeftoverStateWire::Published,
                S3LeftoverState::Unknown => S3LeftoverStateWire::Unknown,
            },
            path: leftover.path.to_string_lossy().into_owned(),
            file_count: u32::try_from(leftover.file_count).unwrap_or(u32::MAX),
            bytes: leftover.bytes.to_string(),
            largest_file: leftover.largest_file,
            model_id: leftover.model_id,
            refusal: leftover.refusal.map(Into::into),
        }
    }
}

impl From<S3DiscardRefusal> for S3DiscardRefusalWire {
    fn from(refusal: S3DiscardRefusal) -> Self {
        Self {
            reason: match refusal.reason {
                S3DiscardRefusalReason::Running => S3DiscardRefusalReasonWire::Running,
                S3DiscardRefusalReason::Publishing => S3DiscardRefusalReasonWire::Publishing,
                S3DiscardRefusalReason::Discarding => S3DiscardRefusalReasonWire::Discarding,
                S3DiscardRefusalReason::NoRecord => S3DiscardRefusalReasonWire::NoRecord,
                S3DiscardRefusalReason::RecordMismatch => {
                    S3DiscardRefusalReasonWire::RecordMismatch
                }
                S3DiscardRefusalReason::Unreadable => S3DiscardRefusalReasonWire::Unreadable,
            },
            message: refusal.message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_keeps_the_largest_and_says_how_many_it_left_out() {
        let leftover = |bytes| S3ImportLeftover {
            operation_id: None,
            state: S3LeftoverState::Unknown,
            path: PathBuf::from("x".repeat(500)),
            file_count: 1,
            bytes,
            largest_file: None,
            model_id: None,
            refusal: Some(S3DiscardRefusalReason::NoRecord.refusal()),
        };
        let outcome = S3LeftoversOutcome::listed((0..1000).rev().map(leftover).collect());
        assert!(serde_json::to_vec(&outcome).unwrap().len() < 64 * 1024);
        let S3LeftoversOutcome::Listed { leftovers, omitted } = outcome else {
            panic!("the list was refused");
        };
        assert_eq!(leftovers[0].bytes, "999");
        assert_eq!(leftovers.len() + omitted as usize, 1000);
        assert!(omitted > 0);
    }
}
