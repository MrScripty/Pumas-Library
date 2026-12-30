//! Reads that can hang, as on a drive that gives no answer. A time limit ends the
//! wait for one, but not the thread it blocks. So there is never more than one of
//! each model's files, and one of the free memory, however often it is asked. They
//! have threads of their own, since Pumas has few that may block.

use super::lock;
use pumas_library::PumasError;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::{Handle, Runtime};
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

/// How many threads there may be. They are made when they are needed.
const THREADS: usize = 512;
/// How many reads there may be at once. One can need a second thread, which must
/// not have to wait for it.
const AT_ONCE: usize = THREADS / 2 - 1;

pub(super) struct Reads {
    turns: Mutex<HashMap<Of, Arc<Turn>>>,
    places: Arc<Semaphore>,
    /// Made for the first read.
    threads: Mutex<Option<Runtime>>,
    #[cfg(test)]
    pub(super) drives: Arc<super::tests::Drives>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            turns: Mutex::default(),
            places: Arc::new(Semaphore::new(AT_ONCE)),
            threads: Mutex::default(),
            #[cfg(test)]
            drives: Arc::default(),
        }
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        // One that hangs is not waited for.
        if let Some(threads) = lock(&self.threads).take() {
            threads.shutdown_background();
        }
    }
}

impl Reads {
    fn threads(&self) -> std::io::Result<Handle> {
        let mut threads = lock(&self.threads);
        if threads.is_none() {
            let mut made = tokio::runtime::Builder::new_multi_thread();
            made.worker_threads(1).max_blocking_threads(THREADS);
            *threads = Some(made.thread_name("pumas-reads").enable_all().build()?);
        }
        let threads = threads.as_ref().map(|threads| threads.handle().clone());
        threads.ok_or_else(|| std::io::Error::other("there are no threads for it"))
    }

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
            Of::Model(_) | Of::Entry(_) => self.places.clone().acquire_owned().await.ok(),
            // No drive keeps it waiting.
            Of::Memory => None,
        };
        let threads = self.threads()?;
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
        // Some of it reads files where it runs, so each has a thread for itself.
        let runs_on = threads.clone();
        let read = threads.spawn_blocking(move || runs_on.block_on(read));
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

    /// Reads that block threads, more than all of Pumas has, keep neither another
    /// model nor anything else that blocks waiting.
    #[test]
    fn drives_that_hang_leave_threads_for_the_rest() {
        let mut pumas = tokio::runtime::Builder::new_multi_thread();
        pumas.worker_threads(2).max_blocking_threads(2).enable_all();
        let pumas = pumas.build().unwrap();
        let drive = Arc::new(std::sync::RwLock::new(()));
        let away = drive.write().unwrap();
        let reads = Arc::new(Reads::default());
        let ask = |of: Of| {
            let (reads, drive) = (reads.clone(), drive.clone());
            let blocks = move || drop(drive.read().unwrap());
            pumas.spawn(async move {
                let read = async move {
                    tokio::task::spawn_blocking(blocks).await.unwrap();
                    Ok(())
                };
                reads.read(of, read).await
            })
        };
        let of = |model: usize| [Of::Model(model.to_string()), Of::Entry(model.to_string())];
        let asked: Vec<_> = (0..40).flat_map(of).map(ask).collect();
        pumas.block_on(async {
            let soon = async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let healthy = async { Ok(tokio::task::spawn_blocking(|| 7).await.unwrap()) };
                let healthy = reads.read(Of::Model("healthy".into()), healthy).await;
                assert_eq!(healthy.unwrap(), 7);
                assert_eq!(reads.read(Of::Memory, async { Ok(8) }).await.unwrap(), 8);
                assert_eq!(tokio::task::spawn_blocking(|| 9).await.unwrap(), 9);
            };
            tokio::time::timeout(Duration::from_secs(20), soon)
                .await
                .expect("in time");
            assert!(asked.iter().all(|asked| !asked.is_finished()));
            drop(away);
            for asked in asked {
                asked.await.unwrap().unwrap();
            }
        });
    }

    /// Pumas ends although a read never does.
    #[tokio::test]
    async fn a_read_that_hangs_is_not_waited_for_at_the_end() {
        let (comes_back, drive) = std::sync::mpsc::channel::<()>();
        let reads = Reads::default();
        let blocks = async move { Ok(drive.recv().is_ok()) };
        let read = reads.read(Of::Model("hangs".into()), blocks);
        let read = tokio::time::timeout(Duration::from_millis(100), read).await;
        assert!(read.is_err());
        drop(reads);
        drop(comes_back);
    }
}
