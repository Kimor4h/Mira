//! Only fragments reported together may be combined. Never retain a radio
//! address, or join a later scan response to a potentially unrelated device.
use crate::advertisement::ble::Fragments;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(windows)]
#[path = "ble/windows.rs"]
mod backend;
#[cfg(target_os = "linux")]
#[path = "ble/linux.rs"]
mod backend;

type Packet = (Instant, Fragments);
const QUEUE: usize = 64;
#[cfg(any(windows, target_os = "linux", test))]
const STABLE_SCAN: Duration = Duration::from_secs(2);

const STATE_STARTING: u8 = 0;
const STATE_RUNNING: u8 = 1;
const STATE_EXITED: u8 = 2;
const STATE_WAITING: u8 = 3;

const EXTENDED_UNKNOWN: u8 = 0;
const EXTENDED_UNSUPPORTED: u8 = 1;
const EXTENDED_SUPPORTED: u8 = 2;

const MODE_NONE: u8 = 0;
const MODE_EXTENDED: u8 = 1;
const MODE_LEGACY: u8 = 2;

/// Active runtime BLE scan mode, tracked separately from hardware capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BleScanMode {
    Extended,
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScannerState {
    Starting,
    Running,
    Waiting,
    Exited,
}

#[cfg(any(windows, target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanOutcome {
    StoppedByCaller,
    #[cfg(any(target_os = "linux", test))]
    RetryNow,
    Exited {
        reset_backoff: bool,
    },
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModeAttemptOutcome {
    StoppedByCaller,
    Ended(Duration),
    Failed,
}

pub(super) struct StopSignal {
    stopped: Arc<AtomicBool>,
    rx: mpsc::Receiver<()>,
}

impl StopSignal {
    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
            || !matches!(self.rx.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn wait_timeout(&self, timeout: Duration) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return true;
        }
        !matches!(
            self.rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }
}

#[derive(Clone)]
pub(super) struct ScanHandles {
    state: Arc<AtomicU8>,
    extended: Arc<AtomicU8>,
    scan_mode: Arc<AtomicU8>,
}

impl ScanHandles {
    fn new(initial_state: u8) -> Self {
        Self {
            state: Arc::new(AtomicU8::new(initial_state)),
            extended: Arc::new(AtomicU8::new(EXTENDED_UNKNOWN)),
            scan_mode: Arc::new(AtomicU8::new(MODE_NONE)),
        }
    }

    fn state(&self) -> ScannerState {
        match self.state.load(Ordering::Acquire) {
            STATE_STARTING => ScannerState::Starting,
            STATE_RUNNING => ScannerState::Running,
            STATE_WAITING => ScannerState::Waiting,
            _ => ScannerState::Exited,
        }
    }

    fn extended(&self) -> Option<bool> {
        match self.extended.load(Ordering::Acquire) {
            EXTENDED_SUPPORTED => Some(true),
            EXTENDED_UNSUPPORTED => Some(false),
            _ => None,
        }
    }

    fn scan_mode(&self) -> Option<BleScanMode> {
        match self.scan_mode.load(Ordering::Acquire) {
            MODE_EXTENDED => Some(BleScanMode::Extended),
            MODE_LEGACY => Some(BleScanMode::Legacy),
            _ => None,
        }
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn set_state(&self, state: ScannerState) {
        if state != ScannerState::Running {
            self.scan_mode.store(MODE_NONE, Ordering::Release);
        }
        let encoded = match state {
            ScannerState::Starting => STATE_STARTING,
            ScannerState::Running => STATE_RUNNING,
            ScannerState::Waiting => STATE_WAITING,
            ScannerState::Exited => STATE_EXITED,
        };
        self.state.store(encoded, Ordering::Release);
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn set_extended_capability(&self, supported: Option<bool>) {
        let encoded = match supported {
            Some(true) => EXTENDED_SUPPORTED,
            Some(false) => EXTENDED_UNSUPPORTED,
            None => EXTENDED_UNKNOWN,
        };
        self.extended.store(encoded, Ordering::Release);
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn mark_running(&self, mode: Option<BleScanMode>) {
        let encoded_mode = match mode {
            Some(BleScanMode::Extended) => MODE_EXTENDED,
            Some(BleScanMode::Legacy) => MODE_LEGACY,
            None => MODE_NONE,
        };
        self.scan_mode.store(encoded_mode, Ordering::Release);
        self.state.store(STATE_RUNNING, Ordering::Release);
    }
}

pub(super) struct BleScanner {
    packets: mpsc::Receiver<Packet>,
    handles: ScanHandles,
    stopped: Arc<AtomicBool>,
    stop: mpsc::Sender<()>,
}

impl BleScanner {
    pub(super) fn start() -> Self {
        #[cfg(any(windows, target_os = "linux"))]
        {
            #[cfg(windows)]
            let scan = backend::scanner();
            #[cfg(target_os = "linux")]
            let scan = backend::scan;
            Self::start_with_supervisor(scan, |delay, stop| !stop.wait_timeout(delay))
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let (_sender, packets) = mpsc::sync_channel(QUEUE);
            let (stop, _shutdown) = mpsc::channel();
            Self {
                packets,
                handles: ScanHandles::new(STATE_EXITED),
                stopped: Arc::new(AtomicBool::new(false)),
                stop,
            }
        }
    }

    #[cfg(any(windows, target_os = "linux", test))]
    pub(super) fn start_with_supervisor<F, W>(scan_once: F, wait_retry: W) -> Self
    where
        F: FnMut(&mpsc::SyncSender<Packet>, &ScanHandles, &StopSignal) -> ScanOutcome
            + Send
            + 'static,
        W: FnMut(Duration, &StopSignal) -> bool + Send + 'static,
    {
        let (sender, packets) = mpsc::sync_channel(QUEUE);
        let (stop, rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let handles = ScanHandles::new(STATE_STARTING);
        let worker_handles = handles.clone();
        let signal = StopSignal {
            stopped: Arc::clone(&stopped),
            rx,
        };
        // Bluetooth activation and system bus calls must not extend a CLI deadline.
        if std::thread::Builder::new()
            .name("ble-discovery".into())
            .spawn(move || {
                supervise(sender, worker_handles, signal, scan_once, wait_retry);
            })
            .is_err()
        {
            handles.set_state(ScannerState::Exited);
        }
        Self {
            packets,
            handles,
            stopped,
            stop,
        }
    }

    pub(super) fn state(&self) -> ScannerState {
        self.handles.state()
    }

    pub(super) fn available(&self) -> bool {
        self.state() == ScannerState::Running
    }

    pub(super) fn extended(&self) -> Option<bool> {
        self.handles.extended()
    }

    pub(super) fn scan_mode(&self) -> Option<BleScanMode> {
        self.available().then(|| self.handles.scan_mode()).flatten()
    }

    pub(super) fn pending(&self) -> impl Iterator<Item = Packet> + '_ {
        self.packets.try_iter().take(QUEUE)
    }
}

impl Drop for BleScanner {
    fn drop(&mut self) {
        // The worker owns the OS handles and unregisters its callbacks. Late
        // packets can only reach this scanner's disconnected channel.
        self.stopped.store(true, Ordering::Release);
        let _ = self.stop.send(());
    }
}

#[cfg(any(windows, target_os = "linux", test))]
fn supervise<F, W>(
    sender: mpsc::SyncSender<Packet>,
    handles: ScanHandles,
    stop: StopSignal,
    mut scan_once: F,
    mut wait_retry: W,
) where
    F: FnMut(&mpsc::SyncSender<Packet>, &ScanHandles, &StopSignal) -> ScanOutcome,
    W: FnMut(Duration, &StopSignal) -> bool,
{
    let mut consecutive_failures = 0u32;
    while !stop.is_stopped() {
        handles.set_state(ScannerState::Starting);
        let outcome = scan_once(&sender, &handles, &stop);
        handles.set_state(ScannerState::Waiting);
        match outcome {
            ScanOutcome::StoppedByCaller => break,
            #[cfg(any(target_os = "linux", test))]
            ScanOutcome::RetryNow => {
                consecutive_failures = 0;
            }
            ScanOutcome::Exited { reset_backoff } => {
                if reset_backoff {
                    consecutive_failures = 0;
                }
                let delay = super::retry_delay(consecutive_failures);
                consecutive_failures = consecutive_failures.saturating_add(1).min(6);
                if !wait_retry(delay, &stop) {
                    break;
                }
            }
        }
    }
    handles.set_state(ScannerState::Exited);
}

#[cfg(any(windows, test))]
pub(super) fn run_extended_with_fallback(
    short_runs: &mut u8,
    ext_support: Option<bool>,
    handles: &ScanHandles,
    is_stopped: impl Fn() -> bool,
    mut run_mode: impl FnMut(BleScanMode) -> ModeAttemptOutcome,
) -> ScanOutcome {
    // Hardware capability comes exclusively from the adapter capability query
    // and is never overwritten by transient runtime watcher failures.
    handles.set_extended_capability(ext_support);
    if is_stopped() {
        return ScanOutcome::StoppedByCaller;
    }
    if ext_support != Some(false) {
        match run_mode(BleScanMode::Extended) {
            ModeAttemptOutcome::StoppedByCaller => return ScanOutcome::StoppedByCaller,
            ModeAttemptOutcome::Ended(runtime) if runtime >= STABLE_SCAN => {
                *short_runs = 0;
                return ScanOutcome::Exited {
                    reset_backoff: true,
                };
            }
            ModeAttemptOutcome::Ended(_) => {
                // Retry a single interruption. Repeated brief starts are not recovery.
                *short_runs += 1;
                if *short_runs < 2 {
                    return ScanOutcome::Exited {
                        reset_backoff: false,
                    };
                }
            }
            ModeAttemptOutcome::Failed => {}
        }
    }
    *short_runs = 0;
    if is_stopped() {
        return ScanOutcome::StoppedByCaller;
    }
    match run_mode(BleScanMode::Legacy) {
        ModeAttemptOutcome::StoppedByCaller => ScanOutcome::StoppedByCaller,
        ModeAttemptOutcome::Ended(runtime) => ScanOutcome::Exited {
            reset_backoff: runtime >= STABLE_SCAN,
        },
        ModeAttemptOutcome::Failed => ScanOutcome::Exited {
            reset_backoff: false,
        },
    }
}

#[cfg(any(windows, target_os = "linux", test))]
pub(super) fn submit(tx: &mpsc::SyncSender<Packet>, data: Fragments) {
    if !data.service.is_empty() {
        let _ = tx.try_send((Instant::now(), data));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advertisement::ble::{COMPANY, UUID};
    use std::sync::{Barrier, Mutex};

    fn sample_fragments() -> Fragments {
        let mut f = Fragments::default();
        f.add_service(UUID, &[0, 0, 1, 1]);
        f.add_manufacturer(COMPANY, &[3, 0x12, 2, 3, 4]);
        f
    }

    #[test]
    fn isolated_continuations_do_not_fill_the_scan_queue() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut isolated = Fragments::default();
        isolated.add_manufacturer(COMPANY, &[7, 0x12, 0x12, 192, 168, 1, 8, 0x12, 0x34]);
        submit(&tx, isolated);
        submit(&tx, sample_fragments());
        assert_eq!(rx.try_recv().unwrap().1.decode().unwrap().id, [1, 2, 3, 4]);
    }

    #[test]
    fn extended_fallback_preserves_hardware_capability_across_all_scenarios() {
        // 1. Hardware explicitly supports extended, extended watcher transiently fails -> falls back
        // to legacy runtime mode while preserving Some(true) hardware capability.
        let handles = ScanHandles::new(STATE_STARTING);
        let mut modes = Vec::new();
        let mut legacy_seen_cap = None;
        let mut legacy_seen_mode = None;
        let outcome = run_extended_with_fallback(
            &mut 0,
            Some(true),
            &handles,
            || false,
            |mode| {
                modes.push(mode);
                match mode {
                    BleScanMode::Extended => ModeAttemptOutcome::Failed,
                    BleScanMode::Legacy => {
                        handles.mark_running(Some(BleScanMode::Legacy));
                        legacy_seen_cap = handles.extended();
                        legacy_seen_mode = handles.scan_mode();
                        ModeAttemptOutcome::Ended(Duration::from_secs(10))
                    }
                }
            },
        );
        assert_eq!(modes, [BleScanMode::Extended, BleScanMode::Legacy]);
        assert_eq!(legacy_seen_cap, Some(true));
        assert_eq!(legacy_seen_mode, Some(BleScanMode::Legacy));
        assert_eq!(handles.extended(), Some(true));
        assert_eq!(
            outcome,
            ScanOutcome::Exited {
                reset_backoff: true
            }
        );

        // 2. Hardware explicitly does NOT support extended -> runs legacy directly, capability Some(false).
        let handles = ScanHandles::new(STATE_STARTING);
        let mut modes = Vec::new();
        let outcome = run_extended_with_fallback(
            &mut 0,
            Some(false),
            &handles,
            || false,
            |mode| {
                modes.push(mode);
                handles.mark_running(Some(mode));
                ModeAttemptOutcome::StoppedByCaller
            },
        );
        assert_eq!(modes, [BleScanMode::Legacy]);
        assert_eq!(handles.extended(), Some(false));
        assert_eq!(handles.scan_mode(), Some(BleScanMode::Legacy));
        assert_eq!(outcome, ScanOutcome::StoppedByCaller);

        // 3. Hardware capability unknown -> extended fails to start, falls back to legacy,
        // hardware capability remains None (never falsely Some(false)).
        let handles = ScanHandles::new(STATE_STARTING);
        let mut modes = Vec::new();
        let mut legacy_cap = Some(false);
        let outcome = run_extended_with_fallback(
            &mut 0,
            None,
            &handles,
            || false,
            |mode| {
                modes.push(mode);
                match mode {
                    BleScanMode::Extended => ModeAttemptOutcome::Failed,
                    BleScanMode::Legacy => {
                        handles.mark_running(Some(BleScanMode::Legacy));
                        legacy_cap = handles.extended();
                        ModeAttemptOutcome::StoppedByCaller
                    }
                }
            },
        );
        assert_eq!(modes, [BleScanMode::Extended, BleScanMode::Legacy]);
        assert_eq!(legacy_cap, None);
        assert_eq!(handles.extended(), None);
        assert_eq!(handles.scan_mode(), Some(BleScanMode::Legacy));
        assert_eq!(outcome, ScanOutcome::StoppedByCaller);

        // 4. Extended scanning started normally, then unexpectedly interrupted -> does NOT downgrade
        // or overwrite capability; returns Exited { reset_backoff: true } for recovery retry.
        let handles = ScanHandles::new(STATE_STARTING);
        let mut modes = Vec::new();
        let outcome = run_extended_with_fallback(
            &mut 0,
            Some(true),
            &handles,
            || false,
            |mode| {
                modes.push(mode);
                handles.mark_running(Some(mode));
                ModeAttemptOutcome::Ended(Duration::from_secs(10))
            },
        );
        assert_eq!(modes, [BleScanMode::Extended]);
        assert_eq!(handles.extended(), Some(true));
        assert_eq!(
            outcome,
            ScanOutcome::Exited {
                reset_backoff: true
            }
        );

        // 5. Caller actively stops during extended scan -> returns StoppedByCaller without legacy fallback.
        let handles = ScanHandles::new(STATE_STARTING);
        let mut modes = Vec::new();
        let outcome = run_extended_with_fallback(
            &mut 0,
            Some(true),
            &handles,
            || false,
            |mode| {
                modes.push(mode);
                ModeAttemptOutcome::StoppedByCaller
            },
        );
        assert_eq!(modes, [BleScanMode::Extended]);
        assert_eq!(handles.extended(), Some(true));
        assert_eq!(outcome, ScanOutcome::StoppedByCaller);
    }

    #[test]
    fn short_extended_runs_fall_back_only_when_consecutive_and_stop_without_retry() {
        let handles = ScanHandles::new(STATE_STARTING);
        let mut short_runs = 0;
        let mut modes = Vec::new();
        for (index, millis) in [100, 2000, 100, 100].into_iter().enumerate() {
            let outcome = run_extended_with_fallback(
                &mut short_runs,
                Some(true),
                &handles,
                || false,
                |mode| {
                    modes.push(mode);
                    handles.mark_running(Some(mode));
                    match mode {
                        BleScanMode::Extended => {
                            ModeAttemptOutcome::Ended(Duration::from_millis(millis))
                        }
                        BleScanMode::Legacy => ModeAttemptOutcome::StoppedByCaller,
                    }
                },
            );
            if index < 3 {
                assert_eq!(
                    outcome,
                    ScanOutcome::Exited {
                        reset_backoff: millis >= 2000
                    }
                );
            } else {
                assert_eq!(outcome, ScanOutcome::StoppedByCaller);
            }
        }
        assert_eq!(
            modes,
            [
                BleScanMode::Extended,
                BleScanMode::Extended,
                BleScanMode::Extended,
                BleScanMode::Extended,
                BleScanMode::Legacy
            ]
        );
        assert_eq!(handles.extended(), Some(true));
        assert_eq!(handles.scan_mode(), Some(BleScanMode::Legacy));
        assert_eq!(
            run_extended_with_fallback(
                &mut short_runs,
                Some(true),
                &handles,
                || true,
                |_| panic!("unexpected restart after cancellation"),
            ),
            ScanOutcome::StoppedByCaller
        );
    }

    #[test]
    fn scanner_recovers_when_bluetooth_starts_off_then_turns_on() {
        let bt_on = Arc::new(AtomicBool::new(false));
        let bt_on_worker = Arc::clone(&bt_on);
        let entered_retry = Arc::new(Barrier::new(2));
        let entered_retry_worker = Arc::clone(&entered_retry);
        let release_retry = Arc::new(Barrier::new(2));
        let release_retry_worker = Arc::clone(&release_retry);
        let running_gate = Arc::new(Barrier::new(2));
        let running_gate_worker = Arc::clone(&running_gate);
        let attempts = Arc::new(AtomicU8::new(0));
        let attempts_worker = Arc::clone(&attempts);
        let delays = Arc::new(Mutex::new(Vec::new()));
        let delays_worker = Arc::clone(&delays);

        let scanner = BleScanner::start_with_supervisor(
            move |tx, handles, stop| {
                attempts_worker.fetch_add(1, Ordering::SeqCst);
                if !bt_on_worker.load(Ordering::Acquire) {
                    return ScanOutcome::Exited {
                        reset_backoff: false,
                    };
                }
                handles.set_extended_capability(Some(true));
                handles.mark_running(Some(BleScanMode::Extended));
                submit(tx, sample_fragments());
                running_gate_worker.wait();
                while !stop.wait_timeout(Duration::from_millis(50)) {}
                ScanOutcome::StoppedByCaller
            },
            move |delay, stop| {
                delays_worker.lock().unwrap().push(delay);
                entered_retry_worker.wait();
                release_retry_worker.wait();
                !stop.is_stopped()
            },
        );

        // The worker is still alive during backoff.
        entered_retry.wait();
        assert_eq!(scanner.state(), ScannerState::Waiting);
        assert!(!scanner.available());
        bt_on.store(true, Ordering::Release);
        release_retry.wait();
        running_gate.wait();

        assert_eq!(scanner.state(), ScannerState::Running);
        assert!(scanner.available());
        assert_eq!(scanner.extended(), Some(true));
        assert_eq!(scanner.scan_mode(), Some(BleScanMode::Extended));
        assert_eq!(scanner.pending().count(), 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(*delays.lock().unwrap(), [Duration::from_secs(1)]);
    }

    #[test]
    fn scanner_recovers_after_mid_scan_disable_and_transient_error() {
        let phase = Arc::new(AtomicU8::new(0));
        let phase_worker = Arc::clone(&phase);
        let (phase_tx, phase_rx) = mpsc::channel();
        let delays = Arc::new(Mutex::new(Vec::new()));
        let delays_worker = Arc::clone(&delays);

        let scanner = BleScanner::start_with_supervisor(
            move |tx, handles, stop| match phase_worker.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    // Running normally, then BT turns off.
                    handles.mark_running(Some(BleScanMode::Extended));
                    let _ = phase_tx.send(ScannerState::Running);
                    ScanOutcome::Exited {
                        reset_backoff: true,
                    }
                }
                1 => {
                    // Transient backend error before recovery.
                    let _ = phase_tx.send(ScannerState::Waiting);
                    ScanOutcome::Exited {
                        reset_backoff: false,
                    }
                }
                2 => {
                    // Adapter power-on notification triggers immediate retry without extra backoff.
                    ScanOutcome::RetryNow
                }
                _ => {
                    // Recovered and scanning again.
                    handles.mark_running(Some(BleScanMode::Extended));
                    submit(tx, sample_fragments());
                    let _ = phase_tx.send(ScannerState::Running);
                    while !stop.wait_timeout(Duration::from_millis(50)) {}
                    ScanOutcome::StoppedByCaller
                }
            },
            move |delay, stop| {
                delays_worker.lock().unwrap().push(delay);
                !stop.is_stopped()
            },
        );

        assert_eq!(
            phase_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ScannerState::Running
        );
        assert_eq!(
            phase_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ScannerState::Waiting
        );
        assert_eq!(
            phase_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ScannerState::Running
        );
        assert!(scanner.available());
        assert_eq!(scanner.pending().count(), 1);
        // A stable scan resets backoff to 1s. The next transient failure waits 2s.
        assert_eq!(
            *delays.lock().unwrap(),
            [Duration::from_secs(1), Duration::from_secs(2)]
        );
    }

    #[test]
    fn scanner_applies_bounded_backoff_when_bluetooth_stays_unavailable() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_worker = Arc::clone(&recorded);

        let scanner = BleScanner::start_with_supervisor(
            move |_, _, _| ScanOutcome::Exited {
                reset_backoff: false,
            },
            move |delay, stop| {
                let mut list = recorded_worker.lock().unwrap();
                list.push(delay);
                if list.len() >= 7 {
                    return false;
                }
                !stop.is_stopped()
            },
        );

        assert!(matches!(
            scanner.packets.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert_eq!(scanner.state(), ScannerState::Exited);
        assert!(!scanner.available());
        assert_eq!(
            *recorded.lock().unwrap(),
            [
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(16),
                Duration::from_secs(30),
                Duration::from_secs(30),
            ]
        );
    }

    #[test]
    fn dropping_scanner_during_retry_wait_stops_promptly_and_isolates_late_packets() {
        let in_wait = Arc::new(Barrier::new(2));
        let in_wait_worker = Arc::clone(&in_wait);
        let (exited_tx, exited_rx) = mpsc::channel();
        let late_sender: Arc<Mutex<Option<mpsc::SyncSender<Packet>>>> = Arc::new(Mutex::new(None));
        let late_sender_worker = Arc::clone(&late_sender);

        let scanner = BleScanner::start_with_supervisor(
            move |tx, _, _| {
                *late_sender_worker.lock().unwrap() = Some(tx.clone());
                ScanOutcome::Exited {
                    reset_backoff: false,
                }
            },
            move |delay, stop| {
                in_wait_worker.wait();
                // Real wait_timeout must wake up immediately on Drop rather than waiting 1s..30s.
                let keep_going = !stop.wait_timeout(delay.max(Duration::from_secs(30)));
                if !keep_going {
                    let _ = exited_tx.send(());
                }
                keep_going
            },
        );

        in_wait.wait();
        assert_eq!(scanner.state(), ScannerState::Waiting);
        let start = Instant::now();
        drop(scanner);
        exited_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "dropping scanner blocked on backoff wait: {:?}",
            start.elapsed()
        );
        // Late callback on old scanner's sender is silently dropped against disconnected channel.
        let old_tx = late_sender.lock().unwrap().take().unwrap();
        assert!(
            old_tx
                .try_send((Instant::now(), sample_fragments()))
                .is_err()
        );
    }
}
