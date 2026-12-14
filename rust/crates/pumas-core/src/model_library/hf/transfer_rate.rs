//! Live download speed: bytes received per second over a short moving window.
//!
//! Only bytes that arrive from the source count. Bytes a body resumes after
//! (retained from an earlier attempt or a restored download) and files found
//! already complete on disk are not received now, so they never inflate the
//! figure. Before the window has a meaningful span the speed is zero, which
//! the projection reports as "not measured yet", never an invented number.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The span the speed averages over: long enough to smooth chunk bursts,
/// short enough to follow a real change within seconds.
pub(super) const TRANSFER_RATE_WINDOW: Duration = Duration::from_secs(5);

/// The shortest span a speed is reported for, so the first figure is a
/// measurement rather than one chunk divided by a few milliseconds.
pub(super) const TRANSFER_RATE_MIN_SPAN: Duration = Duration::from_millis(1000);

/// One worker's transfer rate across all of its files and attempts.
#[derive(Debug, Default)]
pub(super) struct TransferRate {
    /// (time, bytes received so far), oldest first. The front sample is the
    /// newest one at or before the window's start, so the window is spanned.
    samples: VecDeque<(Instant, u64)>,
    received: u64,
    /// Where the current response body has reached within its file.
    body_position: Option<u64>,
}

impl TransferRate {
    /// A response body starts `position` bytes into its file: after the bytes
    /// it resumes, or at zero. After a pause in bytes of a second or more (a
    /// received file verified, a retry's wait) the measurement starts afresh,
    /// so the next figure is the rate bytes arrive, not dragged down by the
    /// pause. A shorter hand-over between bodies continues it.
    pub(super) fn body_started(&mut self, now: Instant, position: u64) {
        if self
            .samples
            .back()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= TRANSFER_RATE_MIN_SPAN)
        {
            self.samples.clear();
        }
        self.body_position = Some(position);
        self.samples.push_back((now, self.received));
    }

    /// The body has reached `position` within its file. Returns the bytes per
    /// second over the window, or 0.0 while the span is too short to measure.
    pub(super) fn observe(&mut self, now: Instant, position: u64) -> f64 {
        // Without an announced body start the first position is a baseline.
        let arrived = self
            .body_position
            .map_or(0, |previous| position.saturating_sub(previous));
        self.body_position = Some(position);
        self.received = self.received.saturating_add(arrived);
        self.samples.push_back((now, self.received));
        while self.samples.len() > 2
            && now.saturating_duration_since(self.samples[1].0) >= TRANSFER_RATE_WINDOW
        {
            self.samples.pop_front();
        }
        let Some(&(since, received_then)) = self.samples.front() else {
            return 0.0;
        };
        let span = now.saturating_duration_since(since);
        if span < TRANSFER_RATE_MIN_SPAN {
            return 0.0;
        }
        (self.received - received_then) as f64 / span.as_secs_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// Feed `seconds` of steady transfer at `rate` bytes/s in 100 ms steps.
    fn transfer(rate: &mut TransferRate, start: Instant, from: u64, per_second: u64, seconds: u64) {
        for step in 1..=seconds * 10 {
            rate.observe(
                start + Duration::from_millis(step * 100),
                from + per_second * step / 10,
            );
        }
    }

    #[test]
    fn a_steady_transfer_reports_its_speed_after_the_first_second() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        // One chunk in a few milliseconds is not a measurement.
        assert_eq!(rate.observe(start + Duration::from_millis(5), MIB), 0.0);
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        transfer(&mut rate, start, 0, 20 * MIB, 3);
        let speed = rate.observe(start + Duration::from_millis(3100), 62 * MIB);
        assert!((speed - (20 * MIB) as f64).abs() < MIB as f64, "{speed}");
    }

    #[test]
    fn resumed_bytes_never_count_as_received() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        // 40 GiB retained from before a restart; 10 MiB/s arriving now.
        let retained = 40 * 1024 * MIB;
        rate.body_started(start, retained);
        transfer(&mut rate, start, retained, 10 * MIB, 2);
        let speed = rate.observe(start + Duration::from_millis(2100), retained + 21 * MIB);
        assert!((speed - (10 * MIB) as f64).abs() < MIB as f64, "{speed}");
    }

    #[test]
    fn the_window_follows_a_change_of_speed() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        transfer(&mut rate, start, 0, 50 * MIB, 10);
        let later = start + Duration::from_secs(10);
        let mut slow = TransferRate {
            samples: rate.samples.clone(),
            received: rate.received,
            body_position: rate.body_position,
        };
        transfer(&mut slow, later, 500 * MIB, 5 * MIB, 6);
        let speed = slow.observe(
            later + Duration::from_millis(6100),
            500 * MIB + 30 * MIB + MIB / 2,
        );
        assert!((speed - (5 * MIB) as f64).abs() < MIB as f64, "{speed}");
    }

    #[test]
    fn the_next_file_continues_the_measurement() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        transfer(&mut rate, start, 0, 20 * MIB, 2);
        // The next file starts at zero within itself; its bytes still count.
        let next = start + Duration::from_millis(2050);
        rate.body_started(next, 0);
        let speed = rate.observe(next + Duration::from_millis(100), 2 * MIB);
        assert!(speed > (15 * MIB) as f64, "{speed}");
    }

    #[test]
    fn a_pause_to_verify_a_file_does_not_drag_the_next_figure_down() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        transfer(&mut rate, start, 0, 20 * MIB, 2);
        // Three seconds with no bytes while the received file is verified.
        let next = start + Duration::from_secs(5);
        rate.body_started(next, 0);
        assert_eq!(
            rate.observe(next + Duration::from_millis(100), 2 * MIB),
            0.0
        );
        transfer(&mut rate, next, 0, 20 * MIB, 2);
        let speed = rate.observe(next + Duration::from_millis(2100), 42 * MIB);
        assert!((speed - (20 * MIB) as f64).abs() < MIB as f64, "{speed}");
    }

    #[test]
    fn a_long_gap_starts_a_fresh_measurement() {
        let start = Instant::now();
        let mut rate = TransferRate::default();
        rate.body_started(start, 0);
        transfer(&mut rate, start, 0, 20 * MIB, 2);
        let resumed = start + Duration::from_secs(60);
        rate.body_started(resumed, 40 * MIB);
        assert_eq!(
            rate.observe(resumed + Duration::from_millis(100), 41 * MIB),
            0.0
        );
        transfer(&mut rate, resumed, 40 * MIB, 20 * MIB, 2);
        let speed = rate.observe(resumed + Duration::from_millis(2100), 40 * MIB + 42 * MIB);
        assert!((speed - (20 * MIB) as f64).abs() < MIB as f64, "{speed}");
    }
}
