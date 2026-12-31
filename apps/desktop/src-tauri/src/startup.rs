//! One automatic connection attempt per desktop launch.
use crate::{daemon_exe, state::AppState, tray};
use mira::{
    account::cert::{self, Action},
    control::{self, ConfigReadLock},
};
use std::{
    io,
    path::{Path, PathBuf},
    thread,
};
use tauri::{AppHandle, Emitter, Manager};

trait StartupOps {
    fn config_path(&self) -> io::Result<PathBuf>;
    fn session_saved(&self) -> io::Result<bool>;
    fn daemon_running(&self) -> io::Result<bool>;
    fn resolve(&self) -> io::Result<PathBuf>;
    fn start(&self, exe: &Path) -> io::Result<()>;
}

impl StartupOps for AppState {
    fn config_path(&self) -> io::Result<PathBuf> {
        control::config_path()
    }

    fn session_saved(&self) -> io::Result<bool> {
        cert::certificates(Action::Status).map(|status| status.session_saved)
    }

    fn daemon_running(&self) -> io::Result<bool> {
        control::status().map(|status| status.pid.is_some())
    }

    fn resolve(&self) -> io::Result<PathBuf> {
        daemon_exe::resolve()
    }

    fn start(&self, exe: &Path) -> io::Result<()> {
        control::start_with(exe).map(|_| ())
    }
}

fn auto_connect(state: &AppState, token: u64, ops: &impl StartupOps) -> io::Result<()> {
    let eligible = || -> io::Result<bool> {
        Ok(state.is_auto_connect_valid(token)
            && !state.is_login_active()
            && ops.session_saved()?
            && !ops.daemon_running()?)
    };
    if !eligible()? {
        return Ok(());
    }
    let exe = ops.resolve()?;
    let _read = ConfigReadLock::acquire(&ops.config_path()?)?;
    let _lifecycle = state.lock_lifecycle();
    // The first probe can race a logout, login, manual stop or consent transaction.
    if eligible()? && state.is_auto_connect_valid(token) {
        ops.start(&exe)?;
    }
    Ok(())
}

pub fn connect_in_background(app: AppHandle, token: u64) {
    let result = thread::Builder::new()
        .name("mira-auto-connect".into())
        .spawn(move || {
            let state = app.state::<AppState>();
            if let Err(error) = auto_connect(&state, token, state.inner()) {
                eprintln!("mira-desktop: auto-connect failed: {error}");
            }
            let _ = app.emit(tray::STATE_CHANGED_EVENT, ());
            tray::refresh_now(&app);
        });
    if let Err(error) = result {
        eprintln!("mira-desktop: could not spawn auto-connect worker: {error}");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    struct Fake {
        path: PathBuf,
        saved: [Result<bool, io::ErrorKind>; 2],
        running: [Result<bool, io::ErrorKind>; 2],
        missing_exe: bool,
        start_result: Result<(), io::ErrorKind>,
        before_lock: Option<Arc<Barrier>>,
        session_checks: AtomicUsize,
        status_checks: AtomicUsize,
        starts: AtomicUsize,
    }

    impl Fake {
        fn new(path: PathBuf) -> Self {
            Self {
                path,
                saved: [Ok(true); 2],
                running: [Ok(false); 2],
                missing_exe: false,
                start_result: Ok(()),
                before_lock: None,
                session_checks: AtomicUsize::new(0),
                status_checks: AtomicUsize::new(0),
                starts: AtomicUsize::new(0),
            }
        }

        fn starts(&self) -> usize {
            self.starts.load(Ordering::Relaxed)
        }
    }

    impl StartupOps for Fake {
        fn config_path(&self) -> io::Result<PathBuf> {
            if let Some(barrier) = &self.before_lock {
                barrier.wait();
                barrier.wait();
            }
            Ok(self.path.clone())
        }

        fn session_saved(&self) -> io::Result<bool> {
            let check = self.session_checks.fetch_add(1, Ordering::Relaxed);
            self.saved[check].map_err(Into::into)
        }

        fn daemon_running(&self) -> io::Result<bool> {
            let check = self.status_checks.fetch_add(1, Ordering::Relaxed);
            self.running[check].map_err(Into::into)
        }

        fn resolve(&self) -> io::Result<PathBuf> {
            if self.missing_exe {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok("test-mira".into())
        }

        fn start(&self, exe: &Path) -> io::Result<()> {
            assert_eq!(exe, Path::new("test-mira"));
            self.starts.fetch_add(1, Ordering::Relaxed);
            self.start_result.map_err(Into::into)
        }
    }

    #[test]
    fn skips_missing_or_unreadable_session() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        for saved in [Ok(false), Err(io::ErrorKind::PermissionDenied)] {
            let mut ops = Fake::new(root.path().join("config.toml"));
            ops.saved[0] = saved;
            let result = auto_connect(&state, state.begin_auto_connect(), &ops);
            assert_eq!(result.is_err(), saved.is_err());
            assert_eq!(ops.status_checks.load(Ordering::Relaxed), 0);
            assert_eq!(ops.starts(), 0);
        }
    }

    #[test]
    fn skips_running_or_unreachable_daemon() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        for running in [Ok(true), Err(io::ErrorKind::TimedOut)] {
            let mut ops = Fake::new(root.path().join("config.toml"));
            ops.running[0] = running;
            let result = auto_connect(&state, state.begin_auto_connect(), &ops);
            assert_eq!(result.is_err(), running.is_err());
            assert_eq!(ops.starts(), 0);
        }
    }

    #[test]
    fn a_changed_or_unreadable_locked_probe_prevents_launch() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        for (session, running) in [
            (Ok(false), Ok(false)),
            (Err(io::ErrorKind::PermissionDenied), Ok(false)),
            (Ok(true), Ok(true)),
            (Ok(true), Err(io::ErrorKind::TimedOut)),
        ] {
            let mut ops = Fake::new(root.path().join("config.toml"));
            ops.saved[1] = session;
            ops.running[1] = running;
            let result = auto_connect(&state, state.begin_auto_connect(), &ops);
            assert_eq!(result.is_err(), session.is_err() || running.is_err());
            assert_eq!(ops.starts(), 0);
        }
    }

    #[test]
    fn skips_active_login_before_credential_check() {
        let root = tempfile::tempdir().unwrap();
        let ops = Fake::new(root.path().join("config.toml"));
        let state = AppState::default();
        let lease = state
            .begin_login(state.reserve_login_request(), tempfile::tempfile)
            .unwrap();
        auto_connect(&state, state.begin_auto_connect(), &ops).unwrap();
        assert_eq!(ops.session_checks.load(Ordering::Relaxed), 0);
        assert_eq!(ops.starts(), 0);
        state.finish_login(lease.attempt_id);
    }

    #[test]
    fn skips_missing_companion() {
        let root = tempfile::tempdir().unwrap();
        let mut ops = Fake::new(root.path().join("config.toml"));
        ops.missing_exe = true;
        let state = AppState::default();
        let err = auto_connect(&state, state.begin_auto_connect(), &ops).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(ops.starts(), 0);
    }

    #[test]
    fn rechecks_session_and_status_under_lock_then_starts_once_even_on_error() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        for result in [Ok(()), Err(io::ErrorKind::PermissionDenied)] {
            let mut ops = Fake::new(root.path().join("config.toml"));
            ops.start_result = result;
            let actual = auto_connect(&state, state.begin_auto_connect(), &ops);
            assert_eq!(actual.map_err(|e| e.kind()), result);
            assert_eq!(ops.starts(), 1);
            assert_eq!(ops.status_checks.load(Ordering::Relaxed), 2);
            assert_eq!(ops.session_checks.load(Ordering::Relaxed), 2);
        }
    }

    // The caller holds a real writer lock across the precheck, or starts a writer
    // before releasing the worker from the barrier.
    pub(crate) fn assert_cancelled_while_waiting(
        state: &AppState,
        path: &Path,
        intervene: impl FnOnce(Arc<Barrier>),
    ) {
        let mut ops = Fake::new(path.to_owned());
        let barrier = Arc::new(Barrier::new(2));
        ops.before_lock = Some(barrier.clone());
        let token = state.begin_auto_connect();
        thread::scope(|scope| {
            let worker = scope.spawn(|| auto_connect(state, token, &ops));
            barrier.wait();
            intervene(barrier);
            worker.join().unwrap().unwrap();
        });
        assert!(!state.is_auto_connect_valid(token));
        assert_eq!(ops.starts(), 0);
    }

    #[test]
    fn logout_stop_and_new_login_cancel_a_waiting_start_even_after_login_finishes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let state = AppState::default();
        for action in ["logout", "stop", "login"] {
            let writer = control::ConfigLock::acquire(&path).unwrap();
            assert_cancelled_while_waiting(&state, &path, |ready| {
                ready.wait();
                if action == "login" {
                    let lease = state
                        .begin_login(state.reserve_login_request(), tempfile::tempfile)
                        .unwrap();
                    state.finish_login(lease.attempt_id);
                } else {
                    state.record_manual_stop();
                    let _lifecycle = state.lock_lifecycle();
                }
                drop(writer);
            });
        }
    }
}
