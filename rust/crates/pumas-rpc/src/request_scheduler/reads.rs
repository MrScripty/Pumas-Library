//! Reads that can hang, as on a drive that gives no answer. A time limit ends the
//! wait for one, but not the thread it blocks. So there is never more than one of
//! each model's files, and one of the free memory, however often it is asked.

use super::lock;
use pumas_library::PumasError;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// What is read.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Of {
    /// The files of this model, or its place in the library.
    Model(String),
    Memory,
}

#[derive(Default)]
struct Turn {
    one: Arc<tokio::sync::Mutex<()>>,
    /// When the read that runs now began.
    began: Mutex<Option<Instant>>,
}

#[derive(Default)]
pub(super) struct Reads {
    turns: Mutex<HashMap<Of, Arc<Turn>>>,
    #[cfg(test)]
    pub(super) drives: Arc<super::tests::Drives>,
}

impl Reads {
    /// Read once the former read has returned, and go on with it when nobody
    /// waits for it any more: only its end frees the turn.
    pub(super) async fn read<T: Send + 'static>(
        &self,
        of: Of,
        read: impl Future<Output = pumas_library::Result<T>> + Send + 'static,
    ) -> pumas_library::Result<T> {
        let turn = {
            let mut turns = lock(&self.turns);
            turns.retain(|_, turn| Arc::strong_count(turn) > 1);
            turns.entry(of.clone()).or_default().clone()
        };
        let one = turn.one.clone().lock_owned().await;
        *lock(&turn.began) = Some(Instant::now());
        #[cfg(test)]
        let drives = self.drives.clone();
        let read = tokio::spawn(async move {
            #[cfg(test)]
            drives.begins(&of);
            let read = read.await;
            #[cfg(test)]
            drives.answers(&of).await;
            *lock(&turn.began) = None;
            drop(one);
            read
        });
        read.await
            .map_err(|error| PumasError::Other(format!("a read broke off: {error}")))?
    }

    /// Whether the read that runs now has given no answer for this long.
    pub(super) fn hangs(&self, of: &Of, long: Duration) -> bool {
        let turns = lock(&self.turns);
        let began = turns.get(of).and_then(|turn| *lock(&turn.began));
        began.is_some_and(|began| began.elapsed() >= long)
    }
}
