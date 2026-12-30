//! Reads that can hang, as on a drive that gives no answer. A time limit ends the
//! wait for one, but not the thread it blocks, and Pumas has few of those. So there
//! is never more than one of each model's files, a few of all of them together, and
//! one of the free memory, however often it is asked.

use super::lock;
use pumas_library::PumasError;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// What is read.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Of {
    /// The files of this model.
    Model(String),
    /// Whether the library has it. That is in the index, but the folder of some
    /// is looked for too.
    Entry(String),
    Memory,
}

#[derive(Default)]
struct Turn {
    one: Arc<tokio::sync::Mutex<()>>,
    /// When the read that runs now began.
    began: Mutex<Option<Instant>>,
}

/// How many models' files are read at once. When all of them hang, half of the
/// threads that may block are still there for the rest of Pumas.
const AT_ONCE: usize = 4;

pub(super) struct Reads {
    turns: Mutex<HashMap<Of, Arc<Turn>>>,
    files: Arc<Semaphore>,
    #[cfg(test)]
    pub(super) drives: Arc<super::tests::Drives>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            turns: Mutex::default(),
            files: Arc::new(Semaphore::new(AT_ONCE)),
            #[cfg(test)]
            drives: Arc::default(),
        }
    }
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
        let place = match of {
            Of::Model(_) => self.files.clone().acquire_owned().await.ok(),
            Of::Entry(_) | Of::Memory => None,
        };
        let is_of_files = place.is_some();
        *lock(&turn.began) = Some(Instant::now());
        #[cfg(test)]
        let drives = self.drives.clone();
        let read = async move {
            #[cfg(test)]
            drives.begins(&of);
            let read = read.await;
            #[cfg(test)]
            drives.answers(&of).await;
            *lock(&turn.began) = None;
            drop((one, place));
            read
        };
        let runtime = tokio::runtime::Handle::current();
        // Some of it reads files where it runs, which would block all of Pumas.
        let read = match is_of_files {
            true => tokio::task::spawn_blocking(move || runtime.block_on(read)),
            false => tokio::spawn(read),
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn drives_that_hang_leave_threads_for_the_rest() {
        let reads = Arc::new(Reads::default());
        let of = |model: usize| Of::Model(model.to_string());
        let all: Vec<_> = (0..10).map(of).collect();
        reads.drives.hang(&all);
        let ask = |model| {
            let reads = reads.clone();
            tokio::spawn(async move { reads.read(of(model), async move { Ok(model) }).await })
        };
        let asked: Vec<_> = (0..10).map(ask).collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let began = || all.iter().map(|of| reads.drives.began(of)).sum::<usize>();
        assert_eq!(began(), AT_ONCE);
        // Giving up makes no room, for the threads are still blocked.
        asked.iter().for_each(|asked| asked.abort());
        let again: Vec<_> = (0..10).map(ask).collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(began(), AT_ONCE);
        let memory = reads.read(Of::Memory, async { Ok(7) });
        assert_eq!(memory.await.unwrap(), 7);
        reads.drives.hang(&[]);
        for (model, again) in again.into_iter().enumerate() {
            assert_eq!(again.await.unwrap().unwrap(), model);
        }
    }
}
