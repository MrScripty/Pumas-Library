//! How tests read what the process logs. Compiled for tests only.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use tracing::subscriber::{DefaultGuard, NoSubscriber};
use tracing::{Dispatch, Level, Subscriber};

/// Let a subscriber set for one thread see events that another thread reached
/// first. Call it before setting such a subscriber.
///
/// `tracing` remembers for the whole process whether anyone wants an event.
/// While only one subscriber exists, it asks the thread that reaches the event
/// first. A parallel test without a subscriber answers "no", and the event
/// stays off for the test that captures. With more subscribers alive,
/// `tracing` asks all of them.
pub fn watch_every_event() {
    static OTHERS: OnceLock<[Dispatch; 2]> = OnceLock::new();
    OTHERS.get_or_init(|| [(); 2].map(|()| Dispatch::new(NoSubscriber::new())));
}

/// Everything logged to its subscriber, as text.
#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    /// Capture what this thread logs until the guard is dropped.
    pub fn of_this_thread(level: Level) -> (Self, DefaultGuard) {
        let logs = Self::default();
        let guard = tracing::subscriber::set_default(logs.subscriber(level));
        (logs, guard)
    }

    /// A subscriber that writes here, for one future or the whole process.
    pub fn subscriber(&self, level: Level) -> impl Subscriber + Send + Sync {
        watch_every_event();
        let logs = self.clone();
        tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .without_time()
            .with_writer(move || logs.clone())
            .finish()
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_first_reached_by_a_thread_without_logging_is_captured() {
        fn event() {
            tracing::trace!("reached by both threads");
        }
        let (logs, _logging) = CapturedLogs::of_this_thread(Level::TRACE);
        std::thread::spawn(event).join().unwrap();
        assert_eq!(logs.text(), "");
        event();
        assert!(logs.text().contains("reached by both threads"));
    }
}
