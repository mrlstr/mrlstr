//! Fixed one-second windows for the pre-auth bucket and per-token budgets.

use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(1);

/// A fixed window: `limit` requests per second, then `Retry-After`.
#[derive(Debug)]
pub(crate) struct Window {
    start: Instant,
    used: u32,
    limit: u32,
}

impl Window {
    pub(crate) fn new(limit: u32, now: Instant) -> Self {
        Self {
            start: now,
            used: 0,
            limit,
        }
    }

    /// Take one request, or say how long until the window resets.
    pub(crate) fn take(&mut self, now: Instant) -> Result<(), Duration> {
        if now.saturating_duration_since(self.start) >= WINDOW {
            self.start = now;
            self.used = 0;
        }
        if self.used < self.limit {
            self.used += 1;
            Ok(())
        } else {
            Err(WINDOW.saturating_sub(now.saturating_duration_since(self.start)))
        }
    }

    pub(crate) fn idle_since(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.start)
    }
}

/// The two budgets of one token id.
#[derive(Debug)]
pub(crate) struct TokenBuckets {
    pub(crate) mutating: Window,
    pub(crate) other: Window,
}

impl TokenBuckets {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            mutating: Window::new(super::guard::MUTATING_PER_SECOND, now),
            other: Window::new(super::guard::OTHER_PER_SECOND, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_refills_after_one_second() {
        let start = Instant::now();
        let mut window = Window::new(2, start);
        assert!(window.take(start).is_ok());
        assert!(window.take(start).is_ok());
        let retry = window.take(start).expect_err("third call is over");
        assert!(retry <= WINDOW && retry > Duration::ZERO);
        assert!(window.take(start + WINDOW).is_ok());
    }
}
