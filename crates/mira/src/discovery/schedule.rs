use std::time::{Duration, Instant};

const HIGH: Duration = Duration::from_secs(2);
const WINDOW: Duration = Duration::from_secs(20);
const STEADY: Duration = Duration::from_secs(6);
const COOLDOWN: Duration = Duration::from_secs(5);

pub(super) struct Schedule {
    high_since: Instant,
    last_query: Instant,
    last_hint: Option<Instant>,
}

impl Schedule {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            high_since: now,
            last_query: now,
            last_hint: None,
        }
    }
    pub(super) fn hint(&mut self, now: Instant) -> bool {
        if self
            .last_hint
            .is_some_and(|t| now.saturating_duration_since(t) < COOLDOWN)
        {
            return false;
        }
        self.last_hint = Some(now);
        self.high_since = now;
        true
    }
    pub(super) fn wait(&self, now: Instant) -> Duration {
        let interval = if now.saturating_duration_since(self.high_since) < WINDOW {
            HIGH
        } else {
            STEADY
        };
        interval.saturating_sub(now.saturating_duration_since(self.last_query))
    }
    pub(super) fn queried(&mut self, now: Instant) {
        self.last_query = now;
    }
}
