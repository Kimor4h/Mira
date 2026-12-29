//! Bounded pre-timeout physical keepalive probes and suspend clock-jump detection.
use super::{
    handshake::{frame, nested},
    wire::{self, Field, integer, message},
};
use std::time::{Duration, Instant, SystemTime};

const MAX_PROBES: u8 = 3;
const MAX_PROBE_WINDOW: Duration = Duration::from_secs(30);
const MIN_PROBE_WINDOW: Duration = Duration::from_millis(150);
const MIN_PROBE_INTERVAL: Duration = Duration::from_millis(50);
const CLOCK_JUMP_THRESHOLD: Duration = Duration::from_secs(15);
const CLOCK_JUMP_WINDOW: Duration = Duration::from_secs(10);
const MAX_PHYSICAL_FRAME_LEN: usize = 256;
const MAX_KEEPALIVE_PAYLOAD_LEN: usize = 64;

/// Maximum encoded size of `request_frame` (worst-case u32 + u64 varints = 29 bytes).
pub(super) const MAX_REQUEST_FRAME_LEN: usize = 32;

/// Build a Lyra physical KeepAliveRequest (`frame_type = 4`, `physical.field_6`).
/// The peer echoes request field 1 into response field 3; leaving flag (field 2)
/// unset avoids triggering secondary clock-offset round trips.
pub(super) fn request_frame(connection: u32, token: u64) -> anyhow::Result<Vec<u8>> {
    let req = integer(1, token);
    let physical = [
        integer(1, u64::from(connection)),
        integer(2, 4),
        message(6, &req),
    ]
    .concat();
    frame(9, &message(2, &message(2, &physical)))
}

fn parse_physical_payload(body: &[u8], expected_type: u64, payload_field: u32) -> Option<&[u8]> {
    let physical = nested(body, &[2, 2]).ok()?;
    let fields = wire::fields_with_limit(physical, MAX_PHYSICAL_FRAME_LEN)?;
    let mut saw_type = false;
    let mut payload = None;
    for field in fields {
        match field {
            Field::Integer(1, _) => {}
            Field::Integer(2, kind) if kind == expected_type => saw_type = true,
            Field::Bytes(id, bytes)
                if id == payload_field
                    && !bytes.is_empty()
                    && bytes.len() <= MAX_KEEPALIVE_PAYLOAD_LEN =>
            {
                if payload.is_some() {
                    return None;
                }
                payload = Some(bytes);
            }
            _ => return None,
        }
    }
    saw_type.then_some(payload).flatten()
}

/// Validate and extract the inner payload of a physical KeepAliveRequest
/// (`frame_type = 4`, `physical.field_6`). Rejects missing/unknown frame types,
/// conflicting physical fields, and malformed inner keepalive payloads.
pub(super) fn parse_request(body: &[u8]) -> Option<&[u8]> {
    let beat = parse_physical_payload(body, 4, 6)?;
    let fields = wire::fields_with_limit(beat, MAX_KEEPALIVE_PAYLOAD_LEN)?;
    let mut has_timestamp = false;
    for field in fields {
        match field {
            Field::Integer(1, ts) if ts != 0 => has_timestamp = true,
            Field::Integer(2..=4, _) => {}
            _ => return None,
        }
    }
    has_timestamp.then_some(beat)
}

/// Extract the echoed request token (field 3) from a strictly validated
/// physical KeepAliveResponse (`frame_type = 5`, `physical.field_7`).
pub(super) fn response_token(body: &[u8]) -> Option<u64> {
    let resp = parse_physical_payload(body, 5, 7)?;
    let fields = wire::fields_with_limit(resp, MAX_KEEPALIVE_PAYLOAD_LEN)?;
    let mut token = None;
    for field in fields {
        match field {
            Field::Integer(3, value) if value != 0 => {
                if token.is_some_and(|prev| prev != value) {
                    return None;
                }
                token = Some(value);
            }
            Field::Integer(1 | 2 | 4, _) => {}
            _ => return None,
        }
    }
    token
}

pub(super) struct KeepAlive {
    idle: Duration,
    probe_window: Duration,
    probe_interval: Duration,
    active_interval: Duration,
    token: Option<u64>,
    sent: u8,
    next_probe: Instant,
    last_mono: Instant,
    last_wall: SystemTime,
}

impl KeepAlive {
    pub(super) fn new(idle: Duration, now: Instant, wall: SystemTime) -> Self {
        let probe_window = (idle / 3)
            .min(MAX_PROBE_WINDOW)
            .max(MIN_PROBE_WINDOW)
            .min(idle / 2);
        let probe_interval = (probe_window / u32::from(MAX_PROBES)).max(MIN_PROBE_INTERVAL);
        Self {
            idle,
            probe_window,
            probe_interval,
            active_interval: probe_interval,
            token: None,
            sent: 0,
            next_probe: now + idle.saturating_sub(probe_window),
            last_mono: now,
            last_wall: wall,
        }
    }

    pub(super) fn on_peer_activity(&mut self, now: Instant, wall: SystemTime) {
        self.token = None;
        self.sent = 0;
        self.active_interval = self.probe_interval;
        self.next_probe = now + self.idle.saturating_sub(self.probe_window);
        self.last_mono = now;
        self.last_wall = wall;
    }

    /// Accept a KeepAliveResponse only when its echoed token matches our active
    /// challenge, consuming the token immediately so replays cannot extend liveness.
    pub(super) fn accept_response(&mut self, body: &[u8], now: Instant, wall: SystemTime) -> bool {
        let matched = self
            .token
            .is_some_and(|expected| response_token(body) == Some(expected));
        if matched {
            self.on_peer_activity(now, wall);
        }
        matched
    }

    /// Detect system sleep/suspend where wall time advances significantly beyond
    /// monotonic elapsed time, and shorten the deadline to a bounded recheck window.
    pub(super) fn detect_clock_jump(
        &mut self,
        now: Instant,
        wall: SystemTime,
        deadline: &mut Instant,
    ) -> bool {
        let mono_dt = now.saturating_duration_since(self.last_mono);
        self.last_mono = now;
        let prev_wall = std::mem::replace(&mut self.last_wall, wall);
        if let Ok(wall_dt) = wall.duration_since(prev_wall)
            && wall_dt > mono_dt.saturating_add(CLOCK_JUMP_THRESHOLD)
        {
            let recheck_window = self.probe_window.min(CLOCK_JUMP_WINDOW);
            *deadline = (*deadline).min(now + recheck_window);
            self.active_interval = (recheck_window / u32::from(MAX_PROBES)).max(MIN_PROBE_INTERVAL);
            self.token = None;
            self.sent = 0;
            self.next_probe = now;
            return true;
        }
        false
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        (self.sent < MAX_PROBES).then_some(self.next_probe)
    }

    pub(super) fn poll_probe(
        &mut self,
        now: Instant,
        gen_token: impl FnOnce() -> anyhow::Result<u64>,
    ) -> anyhow::Result<Option<u64>> {
        if self.sent >= MAX_PROBES || now < self.next_probe {
            return Ok(None);
        }
        let token = match self.token {
            Some(existing) => existing,
            None => {
                let fresh = gen_token()? | 1;
                self.token = Some(fresh);
                fresh
            }
        };
        self.sent += 1;
        self.next_probe = now + self.active_interval;
        Ok(Some(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_body(peer_ts: u64, echoed_token: u64) -> Vec<u8> {
        let resp = [integer(1, peer_ts), integer(3, echoed_token)].concat();
        let physical = [integer(2, 5), message(7, &resp)].concat();
        message(2, &message(2, &physical))
    }

    #[test]
    fn request_and_response_wire_roundtrip() {
        use super::super::handshake::number;
        let max_frame = request_frame(u32::MAX, u64::MAX).unwrap();
        assert!(max_frame.len() <= MAX_REQUEST_FRAME_LEN);
        let frame = request_frame(0x1234_5678, 0x0123_4567_89ab_cdef).unwrap();
        assert_eq!(frame[0], 9);
        assert_eq!(frame[1], 4);
        let physical = nested(&frame[4..], &[2, 2]).unwrap();
        assert_eq!(number(physical, 1).unwrap(), 0x1234_5678);
        assert_eq!(number(physical, 2).unwrap(), 4);
        let req = nested(physical, &[6]).unwrap();
        assert_eq!(number(req, 1).unwrap(), 0x0123_4567_89ab_cdef);
        assert_eq!(parse_request(&frame[4..]), Some(req));
        assert_eq!(response_token(&frame[4..]), None);

        // Two-field RTT heartbeat request with optional flag & peer timestamp.
        let rtt_req = [integer(1, 555), integer(2, 2), integer(3, 444)].concat();
        let rtt_body = message(
            2,
            &message(2, &[integer(2, 4), message(6, &rtt_req)].concat()),
        );
        assert_eq!(parse_request(&rtt_body), Some(rtt_req.as_slice()));

        let resp = response_body(42, 0x0123_4567_89ab_cdef);
        assert_eq!(parse_request(&resp), None);
        assert_eq!(response_token(&resp), Some(0x0123_4567_89ab_cdef));
    }

    #[test]
    fn rejects_unknown_conflicting_and_malformed_keepalive_frames() {
        let wrap = |physical: &[u8]| message(2, &message(2, physical));
        let valid_beat = integer(1, 42);
        let valid_resp = [integer(1, 42), integer(3, 99)].concat();

        // Non-heartbeat type, omitted type, conflicting types, conflicting payload,
        // duplicate field 6, and malformed inner payloads must all be rejected.
        for bad_req in [
            wrap(&[integer(2, 99), message(6, &valid_beat)].concat()),
            wrap(&message(6, &valid_beat)),
            wrap(&[integer(2, 4), integer(2, 99), message(6, &valid_beat)].concat()),
            wrap(
                &[
                    integer(2, 4),
                    message(6, &valid_beat),
                    message(7, &valid_resp),
                ]
                .concat(),
            ),
            wrap(
                &[
                    integer(2, 4),
                    message(6, &valid_beat),
                    message(6, &valid_beat),
                ]
                .concat(),
            ),
            wrap(&[integer(2, 4), message(6, &[])].concat()),
            wrap(&[integer(2, 4), message(6, &integer(1, 0))].concat()),
            wrap(&[integer(2, 4), message(6, &integer(2, 1))].concat()),
            wrap(&[integer(2, 4), message(6, &message(1, b"bad"))].concat()),
            wrap(
                &[
                    integer(2, 4),
                    message(6, &[integer(1, 1), integer(5, 1)].concat()),
                ]
                .concat(),
            ),
        ] {
            assert_eq!(parse_request(&bad_req), None);
        }

        for bad_resp in [
            wrap(&[integer(2, 99), message(7, &valid_resp)].concat()),
            wrap(&message(7, &valid_resp)),
            wrap(
                &[
                    integer(2, 5),
                    message(6, &valid_beat),
                    message(7, &valid_resp),
                ]
                .concat(),
            ),
            wrap(&[integer(2, 5), message(7, &integer(1, 42))].concat()),
            wrap(&[integer(2, 5), message(7, &integer(3, 0))].concat()),
            wrap(
                &[
                    integer(2, 5),
                    message(7, &[integer(3, 1), integer(3, 2)].concat()),
                ]
                .concat(),
            ),
            wrap(&[integer(2, 5), message(7, &message(3, b"bad"))].concat()),
        ] {
            assert_eq!(response_token(&bad_resp), None);
        }
    }

    #[test]
    fn bounded_probe_schedule_and_single_use_replay_protection() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let idle = Duration::from_secs(120);
        let mut ka = KeepAlive::new(idle, start, wall);

        // Quiet until 90s (120s - 30s probe window).
        assert_eq!(ka.next_due(), Some(start + Duration::from_secs(90)));
        assert_eq!(
            ka.poll_probe(start + Duration::from_secs(89), || Ok(0xaa))
                .unwrap(),
            None
        );

        // Probe 1 at 90s, Probe 2 at 100s, Probe 3 at 110s, then exhausted.
        let t1 = ka
            .poll_probe(start + Duration::from_secs(90), || Ok(0x100))
            .unwrap()
            .unwrap();
        assert_eq!(t1, 0x101); // non-zero bit guaranteed
        assert_eq!(ka.next_due(), Some(start + Duration::from_secs(100)));
        let t2 = ka
            .poll_probe(start + Duration::from_secs(100), || Ok(0x200))
            .unwrap()
            .unwrap();
        assert_eq!(t2, t1); // same cycle reuses active challenge token
        let t3 = ka
            .poll_probe(start + Duration::from_secs(110), || Ok(0x300))
            .unwrap()
            .unwrap();
        assert_eq!(t3, t1);
        assert_eq!(ka.next_due(), None);
        assert_eq!(
            ka.poll_probe(start + Duration::from_secs(115), || Ok(0x400))
                .unwrap(),
            None
        );

        // Wrong token is rejected.
        let wrong = response_body(1, t1 ^ 2);
        assert!(!ka.accept_response(&wrong, start + Duration::from_secs(111), wall));

        // Matching token succeeds once and immediately invalidates replays.
        let good = response_body(2, t1);
        let ack_at = start + Duration::from_secs(112);
        assert!(ka.accept_response(&good, ack_at, wall + Duration::from_secs(112)));
        assert!(!ka.accept_response(&good, ack_at + Duration::from_millis(10), wall));
        assert_eq!(ka.next_due(), Some(ack_at + Duration::from_secs(90)));
    }

    #[test]
    fn clock_jump_triggers_immediate_bounded_recheck_and_ignores_ntp_backstep() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut ka = KeepAlive::new(Duration::from_secs(120), start, wall);
        let mut deadline = start + Duration::from_secs(120);

        // Small NTP drift (< 15s) does not trigger clock jump.
        assert!(!ka.detect_clock_jump(
            start + Duration::from_secs(1),
            wall + Duration::from_secs(5),
            &mut deadline,
        ));
        assert_eq!(deadline, start + Duration::from_secs(120));

        // Backward NTP step does not trigger clock jump.
        assert!(!ka.detect_clock_jump(
            start + Duration::from_secs(2),
            wall - Duration::from_secs(60),
            &mut deadline,
        ));
        assert_eq!(deadline, start + Duration::from_secs(120));

        // System suspend where monotonic clock paused 1s while wall time jumped +120s.
        let wake = start + Duration::from_secs(3);
        let wake_wall = wall + Duration::from_secs(120);
        assert!(ka.detect_clock_jump(wake, wake_wall, &mut deadline));
        assert_eq!(deadline, wake + CLOCK_JUMP_WINDOW);
        assert_eq!(ka.next_due(), Some(wake));
        // All 3 recheck probes must fit inside the shortened post-wake window.
        let t1 = ka.poll_probe(wake, || Ok(0x42)).unwrap().unwrap();
        let due2 = ka.next_due().unwrap();
        assert!(due2 > wake && due2 < deadline);
        assert_eq!(ka.poll_probe(due2, || Ok(0x99)).unwrap(), Some(t1));
        let due3 = ka.next_due().unwrap();
        assert!(due3 > due2 && due3 < deadline);
        assert_eq!(ka.poll_probe(due3, || Ok(0xaa)).unwrap(), Some(t1));
        assert_eq!(ka.next_due(), None);
        // After a matching ack, normal 30s/10s probe schedule is restored.
        let ack = response_body(99, t1);
        assert!(ka.accept_response(&ack, due3, wake_wall + Duration::from_secs(7)));
        assert_eq!(ka.next_due(), Some(due3 + Duration::from_secs(90)));
    }
}
