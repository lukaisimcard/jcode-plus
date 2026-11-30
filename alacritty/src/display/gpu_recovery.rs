//! GPU reset / context loss recovery policy.
//!
//! A TDR (Windows GPU timeout detection and recovery), a driver update or a virtual display
//! (Parsec, RDP) can take the OpenGL context away. Instead of panicking, the display rebuilds
//! its GL context, surface, renderer and glyph cache. This module is the pure state machine
//! deciding *when* to try: the first loss is retried immediately, repeated losses back off
//! exponentially, and after [`GIVE_UP_AFTER`] consecutive losses a notice is raised so the
//! user sees a message bar error. Retries continue at the capped interval so the terminals
//! (whose PTYs never depend on GL) come back as soon as the driver does.

use std::time::{Duration, Instant};

/// Log a GPU recovery step to the normal log and (on Windows) the persistent crash log.
pub fn log_step(msg: &str) {
    log::warn!("[gpu] {msg}");
    #[cfg(windows)]
    crate::panic::note(&format!("[gpu] {msg}"));
}

/// Message bar target for GPU errors, so recovery can remove them again.
pub const MESSAGE_TARGET: &str = "gpu-recovery";

/// Consecutive failed `swap_buffers` calls treated as a lost context, even when the driver
/// does not report a reset (no robustness extension).
pub const SWAP_ERRORS_AS_LOSS: u32 = 3;

/// Delay after the second consecutive failure; doubled for every further one.
const BASE_BACKOFF: Duration = Duration::from_millis(50);

/// Longest delay between rebuild attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Consecutive losses before the user is told rendering is broken.
pub const GIVE_UP_AFTER: u32 = 6;

/// A loss streak ends after the GL context worked for this long.
const STABLE_AFTER: Duration = Duration::from_secs(5);

/// User-visible state changes produced by the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuNotice {
    /// Recovery kept failing; rendering is unavailable but retries continue.
    GaveUp { failures: u32, error: String },
    /// Rendering works again after a [`GpuNotice::GaveUp`].
    Recovered { failures: u32 },
}

#[derive(Debug, Default)]
pub struct GpuRecovery {
    /// Consecutive context losses in the current streak.
    failures: u32,
    /// Last loss of the current streak.
    last_failure: Option<Instant>,
    /// Earliest time for the next rebuild attempt.
    next_attempt: Option<Instant>,
    /// A [`GpuNotice::GaveUp`] was raised for the current streak.
    gave_up: bool,
    notice: Option<GpuNotice>,
}

impl GpuRecovery {
    /// Delay after the `failures`-th consecutive loss before the next rebuild attempt.
    ///
    /// The first loss of a streak is rebuilt right away (a single TDR is the common case).
    pub fn backoff(failures: u32) -> Duration {
        if failures <= 1 {
            return Duration::ZERO;
        }
        let shift = (failures - 2).min(16);
        BASE_BACKOFF.saturating_mul(1 << shift).min(MAX_BACKOFF)
    }

    /// Whether a rebuild may be attempted now.
    pub fn can_attempt(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|at| now >= at)
    }

    /// Time until the next attempt is allowed, `None` if one is allowed now.
    pub fn retry_in(&self, now: Instant) -> Option<Duration> {
        self.next_attempt.filter(|&at| at > now).map(|at| at - now)
    }

    /// Consecutive losses in the current streak.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Record a context loss or failed rebuild. Returns the delay before the next attempt.
    pub fn record_failure(&mut self, now: Instant, error: &str) -> Duration {
        self.failures = self.failures.saturating_add(1);
        self.last_failure = Some(now);
        let delay = Self::backoff(self.failures);
        self.next_attempt = Some(now + delay);
        if self.failures >= GIVE_UP_AFTER && !self.gave_up {
            self.gave_up = true;
            self.notice = Some(GpuNotice::GaveUp { failures: self.failures, error: error.into() });
        }
        delay
    }

    /// Record a frame where the GL context was usable.
    pub fn record_healthy(&mut self, now: Instant) {
        if self.failures == 0 {
            return;
        }
        if self.last_failure.is_some_and(|at| now.duration_since(at) < STABLE_AFTER) {
            return;
        }
        if self.gave_up {
            self.notice = Some(GpuNotice::Recovered { failures: self.failures });
        }
        *self = Self { notice: self.notice.take(), ..Self::default() };
    }

    /// Take the pending user-visible notice.
    pub fn take_notice(&mut self) -> Option<GpuNotice> {
        self.notice.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(GpuRecovery::backoff(0), Duration::ZERO);
        assert_eq!(GpuRecovery::backoff(1), Duration::ZERO);
        assert_eq!(GpuRecovery::backoff(2), Duration::from_millis(50));
        assert_eq!(GpuRecovery::backoff(3), Duration::from_millis(100));
        assert_eq!(GpuRecovery::backoff(5), Duration::from_millis(400));
        assert_eq!(GpuRecovery::backoff(9), MAX_BACKOFF);
        assert_eq!(GpuRecovery::backoff(u32::MAX), MAX_BACKOFF);
    }

    #[test]
    fn first_loss_is_retried_immediately_then_backs_off() {
        let mut gpu = GpuRecovery::default();
        let t0 = Instant::now();
        assert!(gpu.can_attempt(t0));
        assert_eq!(gpu.retry_in(t0), None);

        assert_eq!(gpu.record_failure(t0, "lost"), Duration::ZERO);
        assert!(gpu.can_attempt(t0));

        // The rebuild failed too: now it is gated.
        assert_eq!(gpu.record_failure(t0, "rebuild failed"), Duration::from_millis(50));
        assert!(!gpu.can_attempt(t0 + Duration::from_millis(49)));
        assert_eq!(gpu.retry_in(t0 + Duration::from_millis(10)), Some(Duration::from_millis(40)));
        assert!(gpu.can_attempt(t0 + Duration::from_millis(50)));
    }

    #[test]
    fn gives_up_once_then_recovers_after_stable_period() {
        let mut gpu = GpuRecovery::default();
        let mut now = Instant::now();
        for i in 1..GIVE_UP_AFTER {
            gpu.record_failure(now, "lost");
            assert_eq!(gpu.take_notice(), None, "no notice after {i} failures");
            now += GpuRecovery::backoff(i);
        }
        gpu.record_failure(now, "driver gone");
        assert_eq!(
            gpu.take_notice(),
            Some(GpuNotice::GaveUp { failures: GIVE_UP_AFTER, error: "driver gone".into() })
        );

        // Further failures keep retrying at the cap without re-notifying.
        gpu.record_failure(now, "lost");
        assert_eq!(gpu.take_notice(), None);

        // Healthy frames right after a failure don't end the streak.
        gpu.record_healthy(now + Duration::from_secs(1));
        assert_eq!(gpu.failures(), GIVE_UP_AFTER + 1);
        assert_eq!(gpu.take_notice(), None);

        gpu.record_healthy(now + STABLE_AFTER);
        assert_eq!(gpu.take_notice(), Some(GpuNotice::Recovered { failures: GIVE_UP_AFTER + 1 }));
        assert_eq!(gpu.failures(), 0);
        assert!(gpu.can_attempt(now + STABLE_AFTER));
    }

    #[test]
    fn isolated_resets_stay_silent() {
        let mut gpu = GpuRecovery::default();
        let now = Instant::now();
        gpu.record_failure(now, "lost");
        gpu.record_healthy(now + STABLE_AFTER);
        assert_eq!(gpu.take_notice(), None);
        assert_eq!(gpu.failures(), 0);

        // A later reset starts over at the shortest backoff.
        let later = now + Duration::from_secs(60);
        assert_eq!(gpu.record_failure(later, "lost"), Duration::ZERO);
        assert_eq!(gpu.failures(), 1);
    }
}
