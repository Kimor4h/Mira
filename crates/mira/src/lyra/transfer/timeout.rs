//! Deadlines and diagnostic precedence. Only the caller closes a transfer.
use super::{Phase, PortHint, SessionEvent, TIMEOUT, Transfer};
use std::time::Instant;

impl Transfer {
    pub(super) fn note_progress(&mut self) {
        self.progress_at(Instant::now());
    }

    fn progress_at(&mut self, now: Instant) {
        self.wait_hint = None;
        self.deadline = (now + TIMEOUT).min(self.expires);
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(super) fn timeout_event(&self, now: Instant) -> Option<SessionEvent> {
        if !self.expired(now) {
            return None;
        }
        let event = if matches!(self.phase, Phase::Offered) {
            match self.wait_hint {
                Some(reason) => SessionEvent::ClipboardFailed(self.issue(reason)),
                None => SessionEvent::ClipboardExpired,
            }
        } else {
            let reason = match &self.phase {
                Phase::Media(media) => media.timeout_reason(),
                Phase::Port {
                    hint: Some(PortHint::Trying { media, .. }),
                    ..
                } => media.timeout_reason(),
                Phase::Port {
                    hint: Some(PortHint::Failed { reason, .. }),
                    ..
                } => reason,
                _ => self.wait_hint.unwrap_or("timeout"),
            };
            SessionEvent::ClipboardFailed(self.issue(reason))
        };

        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn deadline_is_inclusive_and_rejection_does_not_extend_it() {
        let mut job = Transfer::offer(1, "mock");
        let end = job.deadline;
        assert!(job.timeout_event(end - Duration::from_nanos(1)).is_none());
        assert!(matches!(
            job.timeout_event(end),
            Some(SessionEvent::ClipboardExpired)
        ));
        job.wait_hint = Some("rejected");
        assert!(
            matches!(job.timeout_event(end), Some(SessionEvent::ClipboardFailed(issue)) if issue.reason=="rejected" && issue.stage=="offer")
        );
        assert_eq!(job.deadline, end);
    }

    #[test]
    fn progress_resets_idle_and_hint_but_never_moves_total_limit() {
        let mut job = Transfer::offer(1, "mock");
        let start = job.deadline;
        let end = job.expires;
        job.wait_hint = Some("rejected");
        job.progress_at(start);
        assert_eq!(job.deadline, start + Duration::from_secs(30));
        assert!(job.wait_hint.is_none());
        job.progress_at(end - Duration::from_secs(1));
        assert_eq!(job.deadline, end);
        assert!(job.expired(end));
        assert_eq!(job.expires, end);
    }
}
