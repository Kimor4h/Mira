//! Real-time sync activity cursor for forwarding new daemon events to in-app UI toasts.
use mira::control::{Status, SyncActivity};

#[derive(Debug, Default)]
pub struct ActivityMonitor {
    initialized: bool,
    last_pid: Option<u32>,
    last_seq: u64,
}

impl ActivityMonitor {
    /// Consumes a fresh daemon status snapshot and returns strictly newer sync activities.
    /// Never replays historical activities that already existed before the desktop app started.
    pub fn observe(&mut self, status: &Status) -> Vec<SyncActivity> {
        let max_seq = status.activities.iter().map(|a| a.seq).max().unwrap_or(0);

        if !self.initialized {
            self.initialized = true;
            self.last_pid = status.pid;
            self.last_seq = max_seq;
            return Vec::new();
        }

        // Reset cursor when the background daemon restarts with a new PID.
        if status.pid != self.last_pid {
            self.last_pid = status.pid;
            self.last_seq = 0;
        }

        if status.pid.is_none() {
            return Vec::new();
        }

        let mut fresh = Vec::new();
        for activity in &status.activities {
            if activity.seq > self.last_seq {
                fresh.push(activity.clone());
            }
        }
        if max_seq > self.last_seq {
            self.last_seq = max_seq;
        }
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mira::control::{Phase, SyncActivityKind};

    fn sample_status(pid: Option<u32>, state: Phase) -> Status {
        Status {
            pid,
            state,
            ..Status::stopped()
        }
    }

    #[test]
    fn initial_snapshot_seeds_monitor_without_replaying_stale_activities() {
        let mut monitor = ActivityMonitor::default();
        let mut initial = sample_status(Some(10), Phase::Connected);
        initial.activities.push(SyncActivity {
            seq: 3,
            kind: SyncActivityKind::FileReceived,
            bytes: Some(2048),
            unix_secs: 1_700_000_000,
            direction: None,
            stage: None,
            reason: None,
        });

        assert!(monitor.observe(&initial).is_empty());
        assert!(monitor.observe(&initial).is_empty());
    }

    #[test]
    fn emits_only_strictly_newer_activities_in_order() {
        let mut monitor = ActivityMonitor::default();
        let mut status = sample_status(Some(10), Phase::Searching);
        monitor.observe(&status);

        status.state = Phase::Connected;
        status.activities.push(SyncActivity {
            seq: 1,
            kind: SyncActivityKind::TextSent,
            bytes: Some(42),
            unix_secs: 1_700_000_001,
            direction: None,
            stage: None,
            reason: None,
        });
        status.activities.push(SyncActivity {
            seq: 2,
            kind: SyncActivityKind::ImageReceived,
            bytes: Some(512 * 1024),
            unix_secs: 1_700_000_002,
            direction: None,
            stage: None,
            reason: None,
        });

        let fresh = monitor.observe(&status);
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].seq, 1);
        assert_eq!(fresh[1].seq, 2);
        assert!(monitor.observe(&status).is_empty());
    }

    #[test]
    fn resets_sequence_cursor_when_daemon_restarts_with_new_pid() {
        let mut monitor = ActivityMonitor::default();
        let mut old = sample_status(Some(10), Phase::Connected);
        old.activities.push(SyncActivity {
            seq: 9,
            kind: SyncActivityKind::TextReceived,
            bytes: Some(100),
            unix_secs: 1_700_000_001,
            direction: None,
            stage: None,
            reason: None,
        });
        monitor.observe(&old);

        let mut restarted = sample_status(Some(22), Phase::Connected);
        restarted.activities.push(SyncActivity {
            seq: 1,
            kind: SyncActivityKind::FileReceived,
            bytes: Some(2 * 1024 * 1024),
            unix_secs: 1_700_000_010,
            direction: None,
            stage: None,
            reason: None,
        });

        let fresh = monitor.observe(&restarted);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].seq, 1);
        assert_eq!(fresh[0].kind, SyncActivityKind::FileReceived);
    }
}
