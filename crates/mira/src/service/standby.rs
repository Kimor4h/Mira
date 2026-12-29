//! Opt-in foreground diagnostics. No arbitrary strings or payloads cross this boundary.
use crate::lyra::SessionEvent;
use std::{
    io::{self, Write},
    sync::Mutex,
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    SyncEnabled,
    SyncDisabled,
    Candidate,
    CandidateAbsent,
    BleHint,
    NetworkChange,
    DiscoveryRestart,
    DiscoveryError,
    Searching,
    Dial,
    Redial,
    RecoveryDial,
    RecoveryBlocked,
    Connected,
    Inbound,
    Heartbeat,
    KeepAliveProbe,
    KeepAliveAck,
    ClockJump,
    AuthFailed,
    HandshakeFailed,
    HandshakeTimeout,
    IdleTimeout,
    Disconnected,
    Stopped,
    Offered,
    Fetching,
    Sent,
    Received,
    Rejected,
    Failed,
    Cancelled,
    Expired,
    Unsupported,
    InboxFull,
}

pub(crate) struct Recorder {
    start: Instant,
    output: Mutex<Box<dyn Write + Send>>,
}

impl Recorder {
    pub(super) fn enabled() -> Option<Self> {
        (std::env::var_os("MIRA_STANDBY_TRACE").as_deref() == Some("1".as_ref()))
            .then(|| Self::new(io::stderr()))
    }

    pub(super) fn new(output: impl Write + Send + 'static) -> Self {
        Self {
            start: Instant::now(),
            output: Mutex::new(Box::new(output)),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Trace<'a> {
    recorder: Option<&'a Recorder>,
    session: u64,
}

impl<'a> Trace<'a> {
    pub(super) fn new(recorder: Option<&'a Recorder>, session: u64) -> Self {
        Self { recorder, session }
    }

    pub(crate) fn log(self, kind: Kind) {
        if let Some(recorder) = self.recorder
            && let Ok(mut out) = recorder.output.lock()
        {
            let _ = writeln!(
                out,
                "standby +{}ms s{} {kind:?}",
                recorder.start.elapsed().as_millis(),
                self.session
            );
        }
    }

    pub(super) fn event(self, event: &SessionEvent) {
        use SessionEvent::*;
        self.log(match event {
            Connected => Kind::Connected,
            ClipboardInboxFull => Kind::InboxFull,
            ClipboardOffered { .. } | ClipboardFileOffered | ClipboardImageOffered => Kind::Offered,
            ClipboardFetching | ClipboardFileFetching | ClipboardImageFetching => Kind::Fetching,
            ClipboardSent { .. } | ClipboardFileSent { .. } | ClipboardImageSent { .. } => {
                Kind::Sent
            }
            ClipboardReceived { .. }
            | ClipboardFileReceived { .. }
            | ClipboardImageReceived { .. } => Kind::Received,
            ClipboardExpired => Kind::Expired,
            ClipboardUnsupported => Kind::Unsupported,
            ClipboardRequestRejected(_) => Kind::Rejected,
            ClipboardFailed(_) => Kind::Failed,
            ClipboardCancelled(_) => Kind::Cancelled,
        });
    }

    pub(super) fn finish(self, stopped: bool, connected: bool, ok: bool) {
        self.log(if stopped {
            Kind::Stopped
        } else if !connected {
            Kind::HandshakeFailed
        } else if ok {
            Kind::IdleTimeout
        } else {
            Kind::Disconnected
        });
    }
}

use crate::discovery::{Candidates, DeviceId};

// A slot correlates observations, not authenticated identity. Forget it once
// discovery, the active pool and the backoff queue all forget the candidate.
#[derive(Default)]
pub(super) struct Slots {
    next: u64,
    entries: std::collections::BTreeMap<DeviceId, Slot>,
}
struct Slot {
    number: u64,
    visible: bool,
    attempted: bool,
}
impl Slots {
    pub(super) fn observe(
        &mut self,
        recorder: &Recorder,
        candidates: &Candidates,
        retained: impl Fn(&DeviceId) -> bool,
    ) {
        self.entries.retain(|id, slot| {
            if slot.visible && !candidates.contains_key(id) {
                slot.visible = false;
                Trace::new(Some(recorder), slot.number).log(Kind::CandidateAbsent);
            }
            slot.visible || retained(id)
        });
        for id in candidates.keys() {
            let slot = self.entries.entry(*id).or_insert_with(|| {
                self.next += 1;
                Slot {
                    number: self.next,
                    visible: false,
                    attempted: false,
                }
            });
            if !slot.visible {
                slot.visible = true;
                Trace::new(Some(recorder), slot.number).log(Kind::Candidate);
            }
        }
    }

    pub(super) fn dial<'a>(&mut self, recorder: Option<&'a Recorder>, id: &DeviceId) -> Trace<'a> {
        let Some(slot) = self.entries.get_mut(id) else {
            return Trace::default();
        };
        let trace = Trace::new(recorder, slot.number);
        trace.log(if slot.attempted {
            Kind::Redial
        } else {
            Kind::Dial
        });
        slot.attempted = true;
        trace
    }
}

#[cfg(test)]
#[derive(Default, Clone)]
pub(super) struct Capture(pub std::sync::Arc<Mutex<Vec<u8>>>);
#[cfg(test)]
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn only_fixed_categories_leave_the_session() {
    let capture = Capture::default();
    let recorder = Recorder::new(capture.clone());
    let trace = Trace::new(Some(&recorder), 7);
    Trace::default().log(Kind::Dial);
    trace.event(&SessionEvent::ClipboardFailed(
        crate::lyra::ClipboardIssue {
            direction: "secret",
            stage: "peer-name",
            reason: "192.0.2.1",
        },
    ));
    trace.event(&SessionEvent::ClipboardSent { bytes: 987654 });
    trace.log(Kind::KeepAliveProbe);
    trace.log(Kind::KeepAliveAck);
    trace.log(Kind::ClockJump);
    trace.log(Kind::BleHint);
    trace.log(Kind::NetworkChange);
    trace.finish(false, true, false);
    trace.finish(false, true, true);
    trace.finish(false, false, false);
    trace.finish(true, true, true);
    let bytes = capture.0.lock().unwrap();
    let lines = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            assert_eq!(fields.len(), 4);
            assert_eq!(fields[0], "standby");
            fields[1]
                .strip_prefix('+')
                .unwrap()
                .strip_suffix("ms")
                .unwrap()
                .parse::<u128>()
                .unwrap();
            assert_eq!(fields[2], "s7");
            fields[3]
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            "Failed",
            "Sent",
            "KeepAliveProbe",
            "KeepAliveAck",
            "ClockJump",
            "BleHint",
            "NetworkChange",
            "Disconnected",
            "IdleTimeout",
            "HandshakeFailed",
            "Stopped"
        ]
    );
}
