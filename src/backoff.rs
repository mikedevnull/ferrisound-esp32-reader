//! Retry delays after temporary errors: 1, 2, 4, 8, 16 seconds, then 30
//! seconds for all further attempts (see "Retries" in the protocol).

use embassy_time::Duration;

const DELAYS_SECS: [u64; 6] = [1, 2, 4, 8, 16, 30];

#[derive(Default)]
pub struct Backoff {
    attempt: usize,
}

impl Backoff {
    pub const fn new() -> Self {
        Self { attempt: 0 }
    }

    /// Delay before the next attempt. Each call moves one step further.
    pub fn next_delay(&mut self) -> Duration {
        let secs = DELAYS_SECS[self.attempt.min(DELAYS_SECS.len() - 1)];
        self.attempt = self.attempt.saturating_add(1);
        Duration::from_secs(secs)
    }

    /// Starts again at 1 second, after a successful report.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}
