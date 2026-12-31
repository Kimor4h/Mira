//! Managed desktop application state: serialized login guard, attempt tracking, and preferences.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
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

pub struct AppState {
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
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            auto_connect_generation: AtomicU64::new(0),
            login_request_generation: AtomicU64::new(0),
            stop_generation: AtomicU64::new(0),
            lifecycle_lock: Mutex::new(()),
            login: Mutex::new(LoginSlot::default()),
            login_idle: Condvar::new(),
            // On Windows, minimize to tray by default; on Linux/Wayland (e.g. Niri),
            // let window close exit the UI cleanly unless the user opts in.
            minimize_to_tray: AtomicBool::new(cfg!(windows)),
            notifications_enabled: AtomicBool::new(true),
            tray_available: AtomicBool::new(false),
            preferences_path: Mutex::new(None),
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
    pub fn begin_auto_connect(&self) -> u64 {
        self.auto_connect_generation.load(Ordering::Acquire)
    }

    pub fn is_auto_connect_valid(&self, token: u64) -> bool {
        self.auto_connect_generation.load(Ordering::Acquire) == token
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

    pub fn set_minimize_to_tray(&self, enabled: bool) -> io::Result<bool> {
        // Serialize the disk replacement and publication to the tray together.
        let preferences_path = self.preferences_path.lock().unwrap();
        if let Some(path) = preferences_path.as_deref() {
            save_preferences(
                path,
                &DesktopPreferences {
                    minimize_to_tray: enabled,
                    notifications_enabled: self.notifications_enabled.load(Ordering::Relaxed),
                },
            )?;
        }
        self.minimize_to_tray.store(enabled, Ordering::Relaxed);
        Ok(enabled)
    }

    pub fn notifications_enabled(&self) -> bool {
        self.notifications_enabled.load(Ordering::Relaxed)
    }

    pub fn set_notifications_enabled(&self, enabled: bool) -> io::Result<bool> {
        let preferences_path = self.preferences_path.lock().unwrap();
        if let Some(path) = preferences_path.as_deref() {
            save_preferences(
                path,
                &DesktopPreferences {
                    minimize_to_tray: self.minimize_to_tray.load(Ordering::Relaxed),
                    notifications_enabled: enabled,
                },
            )?;
        }
        self.notifications_enabled.store(enabled, Ordering::Relaxed);
        Ok(enabled)
    }

    /// Reserve before dispatching work so cancellation also covers queued requests.
    pub fn reserve_login_request(&self) -> u64 {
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
            if self.login_request_generation.load(Ordering::Acquire) == request {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "扫码登录请求已取消",
                ))
            }
        };
        check_request()?;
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
        assert_eq!(state1.set_minimize_to_tray(toggled).unwrap(), toggled);
        assert_eq!(state1.minimize_to_tray(), toggled);

        let state2 = AppState::default();
        state2.init_preferences(prefs_path);
        assert_eq!(state2.minimize_to_tray(), toggled);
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
                matches!(on, Ok(true)) && matches!(off, Ok(false)) && disk == Some(memory),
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
        assert_eq!(state.set_minimize_to_tray(enabled).unwrap(), enabled);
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
        assert!(state.set_minimize_to_tray(true).unwrap());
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
