//! Managed desktop application state: serialized login guard, attempt tracking, and preferences.
use crate::dto::PreferenceUpdateDto;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

fn default_notifications_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesktopPreferences {
    minimize_to_tray: bool,
    #[serde(default = "default_notifications_enabled")]
    notifications_enabled: bool,
}

#[derive(Default)]
pub struct UiPrefs {
    pub minimize_to_tray: bool,
    pub notifications_enabled: bool,
    pub version: u64,
}

#[derive(Default)]
struct LoginSlot {
    next_attempt_id: u64,
    active_attempt_id: Option<u64>,
    active_cancel: Option<Arc<AtomicBool>>,
    live_workers: usize,
    guard: Option<File>,
}

pub struct LoginLease {
    pub attempt_id: u64,
    pub cancel: Arc<AtomicBool>,
}

const RUNNING: u8 = 0;
const SHUTTING_DOWN: u8 = 1;
const FINAL_CLEANUP: u8 = 2;
const SHUTDOWN_FINISHED: u8 = 3;
// Runs normally, but permits an explicit exit despite an unconfirmed disconnect.
const EXIT_CANCELLED: u8 = 4;

pub struct AppState {
    shutdown: AtomicU8,
    exit_failure_id: AtomicU64,
    disconnect_unconfirmed: AtomicBool,
    auto_connect_generation: AtomicU64,
    login_request_generation: AtomicU64,
    stop_generation: AtomicU64,
    lifecycle_lock: Mutex<()>,
    login: Mutex<LoginSlot>,
    login_idle: Condvar,
    minimize_to_tray: AtomicBool,
    notifications_enabled: AtomicBool,
    tray_available: AtomicBool,
    preferences_path: Mutex<Option<PathBuf>>,
    preferences_version: AtomicU64,
    autostart_version: AtomicU64,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            shutdown: AtomicU8::new(RUNNING),
            exit_failure_id: AtomicU64::new(0),
            disconnect_unconfirmed: AtomicBool::new(false),
            auto_connect_generation: AtomicU64::new(0),
            login_request_generation: AtomicU64::new(0),
            stop_generation: AtomicU64::new(0),
            lifecycle_lock: Mutex::new(()),
            login: Mutex::new(LoginSlot::default()),
            login_idle: Condvar::new(),
            // On Windows, minimize to tray by default; on Linux/Wayland (e.g. Niri),
            // close the app and disconnect unless the user opts in.
            minimize_to_tray: AtomicBool::new(cfg!(windows)),
            notifications_enabled: AtomicBool::new(true),
            tray_available: AtomicBool::new(false),
            preferences_path: Mutex::new(None),
            preferences_version: AtomicU64::new(0),
            autostart_version: AtomicU64::new(0),
        }
    }
}

fn load_preferences(path: &Path) -> Option<DesktopPreferences> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_preferences(path: &Path, prefs: &DesktopPreferences) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("偏好设置路径缺少父目录"))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, prefs)?;
    temp.as_file().sync_all()?;
    // Windows may briefly deny replacement just after the previous save.
    // Retry the same file on access denied, sharing or lock violations.
    #[cfg(windows)]
    for delay_ms in [2, 5, 10, 20] {
        match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(err) if matches!(err.error.raw_os_error(), Some(5 | 32 | 33)) => {
                temp = err.file;
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err.error),
        }
    }
    temp.persist(path)?;
    Ok(())
}

impl AppState {
    // A missing IPC endpoint can report "stopped" while daemon.lock is still held.
    // Only probe on disconnect and during recovery, never on ordinary idle polls.
    pub fn confirm_disconnected<G>(
        &self,
        stop_result: io::Result<()>,
        guard: impl FnOnce() -> io::Result<G>,
    ) -> io::Result<G> {
        let guard = self.verify_disconnect(stop_result, guard)?;
        self.clear_exit_failure();
        Ok(guard)
    }

    pub fn verify_disconnect<G>(
        &self,
        stop_result: io::Result<()>,
        guard: impl FnOnce() -> io::Result<G>,
    ) -> io::Result<G> {
        let result = stop_result.and_then(|()| guard());
        self.disconnect_unconfirmed
            .store(result.is_err(), Ordering::Release);
        result
    }

    pub fn verify_stopped_status(
        &self,
        guard: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<()> {
        if self.disconnect_unconfirmed.load(Ordering::Acquire) {
            self.verify_disconnect(Ok(()), guard)?;
        }
        Ok(())
    }

    #[allow(deprecated, reason = "try_update is newer than the Rust 1.89 MSRV")]
    pub fn begin_shutdown(&self) -> bool {
        let started = self
            .shutdown
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |phase| {
                matches!(phase, RUNNING | EXIT_CANCELLED).then_some(SHUTTING_DOWN)
            })
            .is_ok();
        if started {
            self.record_manual_stop();
        }
        started
    }

    pub fn force_exit_after_failure(&self, expected_failure_id: u64) -> bool {
        // Serialize with launches and publication of a subsequent failure ID.
        let _lifecycle = self.lock_lifecycle();
        if self.exit_failure_id.load(Ordering::Acquire) != expected_failure_id
            || self
                .shutdown
                .compare_exchange(
                    EXIT_CANCELLED,
                    SHUTDOWN_FINISHED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
        {
            return false;
        }
        self.record_manual_stop();
        true
    }

    pub fn exit_failure_id(&self) -> Option<u64> {
        (self.shutdown.load(Ordering::Acquire) == EXIT_CANCELLED)
            .then(|| self.exit_failure_id.load(Ordering::Acquire))
    }

    pub fn clear_exit_failure(&self) {
        let _ = self.shutdown.compare_exchange(
            EXIT_CANCELLED,
            RUNNING,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    pub fn abort_shutdown(&self) -> Option<u64> {
        let _lifecycle = self.lock_lifecycle();
        if self.shutdown.load(Ordering::Acquire) != SHUTTING_DOWN {
            return None;
        }
        let id = self.exit_failure_id.fetch_add(1, Ordering::AcqRel) + 1;
        self.shutdown
            .compare_exchange(
                SHUTTING_DOWN,
                EXIT_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| id)
    }

    pub fn finish_shutdown(&self) -> bool {
        self.shutdown
            .compare_exchange(
                SHUTTING_DOWN,
                SHUTDOWN_FINISHED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    // An unconditional OS exit takes precedence over an in-flight interactive
    // shutdown. The latter must neither reopen a window nor request exit again.
    pub fn begin_final_cleanup(&self) -> bool {
        loop {
            let phase = self.shutdown.load(Ordering::Acquire);
            if !matches!(phase, RUNNING | EXIT_CANCELLED | SHUTTING_DOWN) {
                return false;
            }
            if self
                .shutdown
                .compare_exchange(phase, FINAL_CLEANUP, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                if phase != SHUTTING_DOWN {
                    self.record_manual_stop();
                }
                return true;
            }
        }
    }

    pub fn finish_final_cleanup(&self) {
        self.shutdown.store(SHUTDOWN_FINISHED, Ordering::Release);
    }

    pub fn is_shutdown_finished(&self) -> bool {
        self.shutdown.load(Ordering::Acquire) == SHUTDOWN_FINISHED
    }

    fn is_running(&self) -> bool {
        matches!(
            self.shutdown.load(Ordering::Acquire),
            RUNNING | EXIT_CANCELLED
        )
    }

    pub fn can_launch(&self, stop_gen: u64) -> bool {
        self.is_running() && self.stop_generation() == stop_gen
    }

    pub fn begin_auto_connect(&self) -> u64 {
        self.auto_connect_generation.load(Ordering::Acquire)
    }

    pub fn is_auto_connect_valid(&self, token: u64) -> bool {
        self.is_running() && self.auto_connect_generation.load(Ordering::Acquire) == token
    }

    pub fn invalidate_auto_connect(&self) {
        self.auto_connect_generation.fetch_add(1, Ordering::AcqRel);
    }

    // Publish the intent before waiting for a running transaction to finish.
    pub fn record_manual_stop(&self) -> u64 {
        self.invalidate_auto_connect();
        self.login_request_generation.fetch_add(1, Ordering::AcqRel);
        self.stop_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn stop_generation(&self) -> u64 {
        self.stop_generation.load(Ordering::Acquire)
    }

    /// Lock order: config (when needed), lifecycle, then login slot.
    /// Never wait for login workers or acquire a config lock while holding this guard.
    pub fn lock_lifecycle(&self) -> MutexGuard<'_, ()> {
        self.lifecycle_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Initializes persistent desktop preferences storage and loads saved values if present.
    pub fn init_preferences(&self, path: PathBuf) {
        let mut preferences_path = self.preferences_path.lock().unwrap();
        if let Some(prefs) = load_preferences(&path) {
            self.minimize_to_tray
                .store(prefs.minimize_to_tray, Ordering::Relaxed);
            self.notifications_enabled
                .store(prefs.notifications_enabled, Ordering::Relaxed);
        }
        *preferences_path = Some(path);
    }

    pub fn tray_available(&self) -> bool {
        self.tray_available.load(Ordering::Relaxed)
    }

    pub fn set_tray_available(&self, available: bool) {
        self.tray_available.store(available, Ordering::Relaxed);
    }

    pub fn minimize_to_tray(&self) -> bool {
        self.minimize_to_tray.load(Ordering::Relaxed)
    }

    pub fn notifications_enabled(&self) -> bool {
        self.notifications_enabled.load(Ordering::Relaxed)
    }

    pub fn preferences(&self) -> UiPrefs {
        let _lock = self.preferences_path.lock().unwrap();
        UiPrefs {
            minimize_to_tray: self.minimize_to_tray(),
            notifications_enabled: self.notifications_enabled(),
            version: self.preferences_version.load(Ordering::Relaxed),
        }
    }

    fn update_preferences(
        &self,
        update: impl FnOnce(&mut DesktopPreferences) -> bool,
    ) -> io::Result<PreferenceUpdateDto> {
        let path = self.preferences_path.lock().unwrap();
        let mut prefs = DesktopPreferences {
            minimize_to_tray: self.minimize_to_tray(),
            notifications_enabled: self.notifications_enabled(),
        };
        let enabled = update(&mut prefs);
        if let Some(path) = path.as_deref() {
            save_preferences(path, &prefs)?;
        }
        self.minimize_to_tray
            .store(prefs.minimize_to_tray, Ordering::Relaxed);
        self.notifications_enabled
            .store(prefs.notifications_enabled, Ordering::Relaxed);
        let version = self.preferences_version.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(PreferenceUpdateDto { enabled, version })
    }

    pub fn set_minimize_to_tray(&self, enabled: bool) -> io::Result<PreferenceUpdateDto> {
        self.update_preferences(|prefs| {
            prefs.minimize_to_tray = enabled;
            enabled
        })
    }

    pub fn set_notifications_enabled(&self, enabled: bool) -> io::Result<PreferenceUpdateDto> {
        self.update_preferences(|prefs| {
            prefs.notifications_enabled = enabled;
            enabled
        })
    }

    pub fn toggle_notifications(&self) -> io::Result<PreferenceUpdateDto> {
        self.update_preferences(|prefs| {
            prefs.notifications_enabled = !prefs.notifications_enabled;
            prefs.notifications_enabled
        })
    }

    // Autostart reads and writes are serialized separately by lifecycle_lock.
    pub fn autostart_version(&self) -> u64 {
        self.autostart_version.load(Ordering::Relaxed)
    }

    pub fn record_autostart_change(&self) -> u64 {
        self.autostart_version.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Reserve before dispatching work so cancellation also covers queued requests.
    pub fn reserve_login_request(&self) -> u64 {
        self.clear_exit_failure();
        self.invalidate_auto_connect();
        self.login_request_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Starts a new QR login attempt, canceling any previous attempt and safely reusing
    /// the single held service lock across rapid refreshes or cancel->retry transitions.
    pub fn begin_login(
        &self,
        request: u64,
        acquire_guard: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<LoginLease> {
        let _lifecycle = self.lock_lifecycle();
        let mut slot = self.login.lock().unwrap();
        let check_request = || {
            if self.is_running() && self.login_request_generation.load(Ordering::Acquire) == request
            {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "扫码登录请求已取消",
                ))
            }
        };
        check_request()?;
        self.clear_exit_failure();
        if slot.guard.is_none() {
            let guard = acquire_guard()?;
            check_request()?;
            slot.guard = Some(guard);
        }
        if let Some(previous) = slot.active_cancel.take() {
            previous.store(true, Ordering::Relaxed);
        }
        slot.next_attempt_id += 1;
        let attempt_id = slot.next_attempt_id;
        let cancel = Arc::new(AtomicBool::new(false));
        slot.active_attempt_id = Some(attempt_id);
        slot.active_cancel = Some(cancel.clone());
        slot.live_workers += 1;
        Ok(LoginLease { attempt_id, cancel })
    }

    /// Cancelled workers can still hold the shared service guard until cleanup.
    pub fn is_login_active(&self) -> bool {
        self.login.lock().unwrap().live_workers > 0
    }

    /// Returns `true` iff `attempt_id` is still the latest active login attempt.
    pub fn is_current_login(&self, attempt_id: u64) -> bool {
        self.login.lock().unwrap().active_attempt_id == Some(attempt_id)
    }

    /// Signals the active login attempt (if any) to cancel.
    pub fn cancel_login(&self) -> bool {
        self.login_request_generation.fetch_add(1, Ordering::AcqRel);
        let mut slot = self.login.lock().unwrap();
        if let Some(active) = slot.active_cancel.take() {
            active.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Drops the shared login lock right before starting the daemon, only if `attempt_id`
    /// is still the current attempt.
    pub fn release_login_guard_for_daemon(&self, attempt_id: u64) -> bool {
        let mut slot = self.login.lock().unwrap();
        if slot.active_attempt_id != Some(attempt_id) {
            return false;
        }
        slot.guard.take();
        true
    }

    /// Releases worker bookkeeping and drops the service lock once no login workers remain.
    pub fn finish_login(&self, attempt_id: u64) {
        let mut slot = self.login.lock().unwrap();
        slot.live_workers = slot.live_workers.saturating_sub(1);
        if slot.active_attempt_id == Some(attempt_id) {
            slot.active_attempt_id = None;
            slot.active_cancel = None;
        }
        if slot.live_workers == 0 {
            slot.guard.take();
            self.login_idle.notify_all();
        }
    }

    /// Cancels any active login and waits up to `timeout` for all login workers to release
    /// the service lock before starting the daemon or logging out.
    /// Returns `true` if all login workers have finished, or `false` if the timeout elapsed.
    pub fn cancel_and_wait_login_idle(&self, timeout: Duration) -> bool {
        self.cancel_login();
        let deadline = Instant::now() + timeout;
        let mut slot = self.login.lock().unwrap();
        while slot.live_workers > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = self.login_idle.wait_timeout(slot, remaining).unwrap();
            slot = next;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn dummy_guard() -> io::Result<File> {
        tempfile::tempfile()
    }

    #[test]
    fn missing_socket_after_disconnect_requires_service_lock_confirmation() {
        let state = AppState::default();
        let busy = || Err(io::ErrorKind::AlreadyExists.into());
        assert!(state.verify_disconnect(Ok(()), busy).is_err());
        assert!(state.verify_stopped_status(busy).is_err());
        assert!(state.verify_stopped_status(dummy_guard).is_ok());
        assert!(
            state
                .verify_stopped_status(|| panic!("idle poll probed service lock"))
                .is_ok()
        );
    }

    #[test]
    fn force_exit_is_bound_to_the_latest_unresolved_failure() {
        let state = AppState::default();
        assert!(!state.force_exit_after_failure(0));
        assert!(state.begin_shutdown());
        assert!(!state.force_exit_after_failure(1));
        let first = state.abort_shutdown().unwrap();
        assert_eq!(state.exit_failure_id(), Some(first));
        state.clear_exit_failure();
        assert!(!state.force_exit_after_failure(first));
        assert!(state.begin_shutdown());
        let second = state.abort_shutdown().unwrap();
        assert!(second > first);
        assert!(!state.force_exit_after_failure(first));
        assert!(state.force_exit_after_failure(second));
        assert!(state.is_shutdown_finished());
        assert!(!state.force_exit_after_failure(second));
        assert!(!state.begin_final_cleanup());
    }

    #[test]
    fn only_verified_disconnect_revokes_force_exit_permission() {
        let state = AppState::default();
        assert!(state.begin_shutdown());
        let id = state.abort_shutdown().unwrap();
        let _lifecycle = state.lock_lifecycle();
        assert!(
            state
                .confirm_disconnected(Ok(()), || Err::<(), _>(io::ErrorKind::AlreadyExists.into()))
                .is_err()
        );
        assert_eq!(state.exit_failure_id(), Some(id));
        state.confirm_disconnected(Ok(()), dummy_guard).unwrap();
        drop(_lifecycle);
        assert!(!state.force_exit_after_failure(id));
    }

    #[test]
    fn login_reservation_revokes_force_exit_permission() {
        let state = AppState::default();
        assert!(state.begin_shutdown());
        let id = state.abort_shutdown().unwrap();
        let request = state.reserve_login_request();
        assert!(!state.force_exit_after_failure(id));
        let lease = state.begin_login(request, dummy_guard).unwrap();
        state.finish_login(lease.attempt_id);
    }

    #[test]
    fn disconnect_confirmation_cannot_swallow_a_new_shutdown() {
        let state = AppState::default();
        for _ in 0..64 {
            assert!(state.begin_shutdown());
            state.abort_shutdown().unwrap();
            let generation = state.stop_generation();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    state.confirm_disconnected(Ok(()), || Ok(())).unwrap();
                });
                barrier.wait();
                assert!(state.begin_shutdown());
            });
            assert_eq!(state.stop_generation(), generation + 1);
            assert!(!state.begin_shutdown());
            state.abort_shutdown().unwrap();
        }
    }

    #[test]
    fn concurrent_exit_requests_start_exactly_one_shutdown() {
        let state = AppState::default();
        let token = state.begin_auto_connect();
        let generation = state.stop_generation();
        let request = state.reserve_login_request();
        let winners = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    if state.begin_shutdown() {
                        winners.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert_eq!(state.stop_generation(), generation + 1);
        assert!(!state.is_shutdown_finished());
        assert!(!state.can_launch(generation));
        assert!(!state.can_launch(state.stop_generation()));
        assert!(!state.is_auto_connect_valid(token));
        assert!(!state.is_auto_connect_valid(state.begin_auto_connect()));
        for login in [request, state.reserve_login_request()] {
            assert!(
                state
                    .begin_login(login, || panic!("acquired guard during exit"))
                    .is_err()
            );
        }

        state.finish_shutdown();
        assert!(state.is_shutdown_finished());
        assert!(!state.begin_shutdown());
        assert!(!state.can_launch(state.stop_generation()));
    }

    #[test]
    fn shutdown_signals_active_login_even_if_the_wait_times_out() {
        let state = AppState::default();
        let lease = state
            .begin_login(state.reserve_login_request(), dummy_guard)
            .unwrap();
        assert!(state.begin_shutdown());
        assert!(!state.cancel_and_wait_login_idle(Duration::ZERO));
        assert!(lease.cancel.load(Ordering::Relaxed));
        state.finish_login(lease.attempt_id);
        assert!(state.cancel_and_wait_login_idle(Duration::ZERO));
    }

    #[test]
    fn queued_login_is_cancelled_before_guard_acquisition() {
        use std::{sync::Barrier, thread};

        for interrupt in ["cancel", "stop", "new request"] {
            let state = AppState::default();
            let token = state.begin_auto_connect();
            let request = state.reserve_login_request();
            assert!(!state.is_auto_connect_valid(token));
            let lifecycle = state.lock_lifecycle();
            let ready = Barrier::new(2);
            thread::scope(|scope| {
                let registration = scope.spawn(|| {
                    ready.wait();
                    state.begin_login(request, || {
                        panic!("obsolete request acquired service guard")
                    })
                });
                ready.wait();
                match interrupt {
                    "cancel" => {
                        state.cancel_login();
                    }
                    "stop" => {
                        state.record_manual_stop();
                    }
                    _ => {
                        state.reserve_login_request();
                    }
                }
                drop(lifecycle);
                let error = registration.join().unwrap().err().unwrap();
                assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            });
            assert!(!state.is_login_active());
            assert_eq!(state.login.lock().unwrap().next_attempt_id, 0);
        }
    }

    #[test]
    fn rapid_refresh_and_cancel_retry_reuse_lock_and_suppress_stale_attempts() {
        let state = AppState::default();
        let acquisitions = AtomicUsize::new(0);
        let acquire = || {
            acquisitions.fetch_add(1, Ordering::Relaxed);
            dummy_guard()
        };

        // Attempt 1 acquires the guard once.
        let first = state
            .begin_login(state.reserve_login_request(), acquire)
            .unwrap();
        assert_eq!(first.attempt_id, 1);
        assert_eq!(acquisitions.load(Ordering::Relaxed), 1);
        assert!(state.is_current_login(1));

        // Consecutive refresh before Attempt 1 finishes: cancels 1, reuses guard (0 lock conflict).
        let second = state
            .begin_login(state.reserve_login_request(), acquire)
            .unwrap();
        assert_eq!(second.attempt_id, 2);
        assert_eq!(acquisitions.load(Ordering::Relaxed), 1);
        assert!(first.cancel.load(Ordering::Relaxed));
        assert!(!state.is_current_login(1));
        assert!(state.is_current_login(2));

        // Attempt 1 finishing late MUST NOT clear Attempt 2 or drop the guard.
        state.finish_login(1);
        assert!(state.is_current_login(2));
        assert!(state.login.lock().unwrap().guard.is_some());

        // Cancel Attempt 2 and immediately retry before Attempt 2 finishes.
        assert!(state.cancel_login());
        assert!(second.cancel.load(Ordering::Relaxed));
        let third = state
            .begin_login(state.reserve_login_request(), acquire)
            .unwrap();
        assert_eq!(third.attempt_id, 3);
        assert_eq!(acquisitions.load(Ordering::Relaxed), 1);
        assert!(!state.is_current_login(2));
        assert!(state.is_current_login(3));

        // Finish both remaining workers -> guard is finally released.
        state.finish_login(2);
        assert!(state.login.lock().unwrap().guard.is_some());
        state.finish_login(3);
        assert!(state.login.lock().unwrap().guard.is_none());
        assert!(!state.is_current_login(3));
    }

    #[test]
    fn external_lock_conflict_returns_error_without_corrupting_state() {
        let state = AppState::default();
        let err = state
            .begin_login(state.reserve_login_request(), || {
                Err(io::Error::new(io::ErrorKind::AlreadyExists, "busy"))
            })
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(state.login.lock().unwrap().live_workers, 0);
        assert!(state.login.lock().unwrap().guard.is_none());
    }

    #[test]
    fn minimize_to_tray_persists_across_restarts_and_defaults_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let prefs_path = dir.path().join("desktop-preferences.json");

        let state1 = AppState::default();
        state1.init_preferences(prefs_path.clone());
        assert_eq!(state1.minimize_to_tray(), cfg!(windows));

        let toggled = !cfg!(windows);
        assert_eq!(
            state1.set_minimize_to_tray(toggled).unwrap().enabled,
            toggled
        );
        assert_eq!(state1.minimize_to_tray(), toggled);

        let state2 = AppState::default();
        state2.init_preferences(prefs_path);
        assert_eq!(state2.minimize_to_tray(), toggled);
    }

    #[test]
    fn tray_and_window_share_commit_order_independent_of_autostart() {
        let state = AppState::default();
        let window = state.set_notifications_enabled(false).unwrap();
        let tray = state.toggle_notifications().unwrap();
        let close = state.set_minimize_to_tray(true).unwrap();
        assert_eq!((window.version, tray.version, close.version), (1, 2, 3));
        let prefs = state.preferences();
        assert!(prefs.minimize_to_tray && prefs.notifications_enabled);
        assert_eq!(prefs.version, 3);
        let _lifecycle = state.lock_lifecycle();
        assert_eq!(state.record_autostart_change(), 1);
        assert_eq!(state.autostart_version(), 1);
        assert_eq!(state.preferences().version, 3);
    }

    #[test]
    fn concurrent_tray_saves_keep_disk_and_memory_in_sync() {
        use std::{sync::Barrier, thread};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop-preferences.json");
        let state = AppState::default();
        state.init_preferences(path.clone());
        state.set_minimize_to_tray(false).unwrap();
        let start = Barrier::new(2);
        for round in 1..=250 {
            let save = |enabled| {
                start.wait();
                state.set_minimize_to_tray(enabled)
            };
            let (on, off) = thread::scope(|scope| {
                let on = scope.spawn(|| save(true));
                let off = save(false);
                (on.join().unwrap(), off)
            });
            let disk = load_preferences(&path).map(|prefs| prefs.minimize_to_tray);
            let memory = state.minimize_to_tray();
            assert!(
                on.as_ref().is_ok_and(|v| v.enabled)
                    && off.as_ref().is_ok_and(|v| !v.enabled)
                    && disk == Some(memory),
                "round {round}: on={on:?}, off={off:?}, disk={disk:?}, memory={memory}"
            );
        }
    }

    #[test]
    fn tray_save_failure_before_replacement_keeps_the_previous_value() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("preferences");
        fs::write(&parent, b"occupied").unwrap();
        let state = AppState::default();
        state.init_preferences(parent.join("desktop-preferences.json"));
        let original = state.minimize_to_tray();
        assert!(state.set_minimize_to_tray(!original).is_err());
        assert_eq!(state.preferences().version, 0);
        assert_eq!(state.minimize_to_tray(), original);
        assert_eq!(fs::read(parent).unwrap(), b"occupied");
    }

    #[test]
    fn tray_save_does_not_reuse_another_writers_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop-preferences.json");
        let other = path.with_extension("json.tmp");
        fs::write(&other, b"in progress").unwrap();
        let state = AppState::default();
        state.init_preferences(path.clone());
        let enabled = !state.minimize_to_tray();
        assert_eq!(
            state.set_minimize_to_tray(enabled).unwrap().enabled,
            enabled
        );
        let untouched = fs::read(other).expect("save consumed another writer's temporary file");
        assert_eq!(untouched, b"in progress");

        let restarted = AppState::default();
        restarted.init_preferences(path);
        assert_eq!(restarted.minimize_to_tray(), enabled);
    }

    #[cfg(windows)]
    #[test]
    fn blocked_tray_replacement_preserves_original_file_and_memory() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop-preferences.json");
        let state = AppState::default();
        state.init_preferences(path.clone());
        state.set_minimize_to_tray(false).unwrap();
        let original = fs::read(&path).unwrap();
        // Deny delete sharing so Windows rejects replacing the destination.
        let guard = File::options()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(state.set_minimize_to_tray(true).is_err());
        drop(guard);
        assert!(!state.minimize_to_tray());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let restarted = AppState::default();
        restarted.init_preferences(path);
        assert!(!restarted.minimize_to_tray());
        assert!(state.set_minimize_to_tray(true).unwrap().enabled);
    }

    #[test]
    fn cancel_and_wait_login_idle_reports_timeout_and_completion() {
        let state = AppState::default();
        assert!(!state.is_login_active());
        let lease = state
            .begin_login(state.reserve_login_request(), dummy_guard)
            .unwrap();
        assert!(state.is_login_active());

        assert!(!state.cancel_and_wait_login_idle(Duration::from_millis(20)));
        assert!(lease.cancel.load(Ordering::Relaxed));
        assert!(state.is_login_active());

        state.finish_login(lease.attempt_id);
        assert!(!state.is_login_active());
        assert!(state.cancel_and_wait_login_idle(Duration::from_millis(20)));
    }
}
