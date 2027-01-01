//! Shared legacy configuration migration and one automatic connection per launch.
use crate::{daemon_exe, state::AppState, tray};
use mira::{
    account::cert::{self, Action},
    control::{self, Config, ConfigLock, ConfigReadLock},
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    thread,
};
use tauri::{AppHandle, Emitter, Manager};

pub(crate) trait StartupOps {
    fn config_path(&self) -> io::Result<PathBuf>;
    fn session_saved(&self) -> io::Result<bool>;
    fn daemon_running(&self) -> io::Result<bool>;
    fn stop(&self) -> io::Result<()>;
    fn service_guard(&self) -> io::Result<File>;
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

    fn stop(&self) -> io::Result<()> {
        control::stop().map(|_| ())
    }

    fn service_guard(&self) -> io::Result<File> {
        mira::service::guard()
    }

    fn resolve(&self) -> io::Result<PathBuf> {
        daemon_exe::resolve()
    }

    fn start(&self, exe: &Path) -> io::Result<()> {
        control::start_with(exe).map(|_| ())
    }
}

// Config already derives Deserialize with deny_unknown_fields and the CLI defaults.
// Defer only the legacy folder check so a missing mount cannot prevent revocation.
pub(crate) fn read_config(path: &Path) -> io::Result<Config> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(err) => return Err(err),
    };
    let mut config: Config = toml::from_str(&raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "config.toml 格式或字段错误"))?;
    if config.name.is_some() && config.clipboard {
        let files = config.files.take();
        config.validate()?;
        config.files = files;
    } else {
        config.validate()?;
    }
    Ok(config)
}

pub(crate) fn ensure_legacy_migrated(state: &AppState, ops: &impl StartupOps) -> io::Result<()> {
    let path = ops.config_path()?;
    if read_config(&path)?.name.is_none() {
        return Ok(());
    }
    let lock = ConfigLock::acquire(&path)?;
    // Another connection may have completed migration and started a new service.
    let mut config = read_config(&path)?;
    if config.name.is_none() {
        return Ok(());
    }

    let _lifecycle = state.lock_lifecycle();
    if let Err(error) = ops.stop() {
        if config.clipboard {
            return Err(error);
        }
        eprintln!("mira-desktop: could not stop previous connection: {error}");
    }
    // An unreachable socket can look stopped. Keep daemon.lock until replacement.
    let _service = state.confirm_disconnected(Ok(()), || ops.service_guard())?;
    config.name = None;
    if config.clipboard {
        config.clipboard = false;
        config.long_text = false;
        config.images = false;
        config.files = None;
    }
    lock.save(&config)
}

// Close the gap between migration and the read lock if a CLI writer intervenes.
fn check_discovery_config(path: &Path) -> io::Result<()> {
    if read_config(path)?.name.is_some() {
        return Err(io::Error::other("连接配置已更改，请重试连接以迁移旧配置"));
    }
    Ok(())
}

pub(crate) fn connection_lock(
    state: &AppState,
    ops: &impl StartupOps,
) -> io::Result<ConfigReadLock> {
    ensure_legacy_migrated(state, ops)?;
    let path = ops.config_path()?;
    let read = ConfigReadLock::acquire(&path)?;
    check_discovery_config(&path)?;
    Ok(read)
}

fn connect_on_startup(state: &AppState, token: u64, ops: &impl StartupOps) -> io::Result<()> {
    ensure_legacy_migrated(state, ops)?;
    // Drop the writer and lifecycle guards before auto_connect takes a read lock.
    auto_connect(state, token, ops)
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
    let path = ops.config_path()?;
    let _read = ConfigReadLock::acquire(&path)?;
    let _lifecycle = state.lock_lifecycle();
    // The first probe can race a logout, login, manual stop or consent transaction.
    if eligible()? && state.is_auto_connect_valid(token) {
        check_discovery_config(&path)?;
        ops.start(&exe)?;
        state.clear_exit_failure();
    }
    Ok(())
}

pub fn connect_in_background(app: AppHandle, token: u64) {
    let result = thread::Builder::new()
        .name("mira-auto-connect".into())
        .spawn(move || {
            let state = app.state::<AppState>();
            {
                let _lifecycle = state.lock_lifecycle();
                match crate::autostart::upgrade_legacy() {
                    Ok(true) => {
                        state.record_autostart_change();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        state.record_autostart_change();
                        eprintln!("mira-desktop: could not upgrade legacy autostart: {error}")
                    }
                }
            }
            if let Err(error) = connect_on_startup(&state, token, state.inner()) {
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
        stops: AtomicUsize,
        stop_result: Result<(), io::ErrorKind>,
        guard_error: Option<io::ErrorKind>,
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
                stops: AtomicUsize::new(0),
                stop_result: Ok(()),
                guard_error: None,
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

        fn stop(&self) -> io::Result<()> {
            assert!(read_config(&self.path)?.name.is_some());
            self.stops.fetch_add(1, Ordering::Relaxed);
            self.stop_result.map_err(Into::into)
        }

        fn service_guard(&self) -> io::Result<File> {
            assert_eq!(self.stops.load(Ordering::Relaxed), 1);
            if let Some(kind) = self.guard_error {
                return Err(kind.into());
            }
            let file = File::create(self.path.with_extension("service"))?;
            file.try_lock().map_err(io::Error::from)?;
            Ok(file)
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
    fn migration_preserves_timeout_and_clears_device_scoped_grants_before_connecting() {
        for clipboard in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let state = AppState::default();
            let ops = Fake::new(root.path().join("config.toml"));
            Config {
                name: Some("Phone A".into()),
                idle_timeout: 300,
                clipboard,
                images: clipboard,
                long_text: clipboard,
                files: clipboard.then(|| root.path().to_owned()),
            }
            .save(&ops.path)
            .unwrap();

            connect_on_startup(&state, state.begin_auto_connect(), &ops).unwrap();
            assert_eq!(
                Config::load(&ops.path).unwrap(),
                Config {
                    idle_timeout: 300,
                    ..Config::default()
                }
            );
            assert_eq!(ops.starts(), 1);
            ensure_legacy_migrated(&state, &ops).unwrap();
            assert_eq!(ops.stops.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn unconfirmed_stop_keeps_scoped_sharing_intact_and_skips_launch() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let mut ops = Fake::new(root.path().join("config.toml"));
        ops.stop_result = Err(io::ErrorKind::TimedOut);
        let legacy = Config {
            name: Some("Phone A".into()),
            clipboard: true,
            images: true,
            ..Config::default()
        };
        legacy.save(&ops.path).unwrap();
        let error = connect_on_startup(&state, state.begin_auto_connect(), &ops).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(Config::load(&ops.path).unwrap(), legacy);
        assert_eq!(ops.stops.load(Ordering::Relaxed), 1);
        assert_eq!(ops.session_checks.load(Ordering::Relaxed), 0);
        assert_eq!(ops.starts(), 0);
    }

    #[test]
    fn a_missing_socket_does_not_prove_the_service_lock_is_free() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let mut ops = Fake::new(root.path().join("config.toml"));
        ops.guard_error = Some(io::ErrorKind::AlreadyExists);
        let legacy = Config {
            name: Some("Phone A".into()),
            clipboard: true,
            ..Config::default()
        };
        legacy.save(&ops.path).unwrap();
        let error = connect_on_startup(&state, state.begin_auto_connect(), &ops).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(Config::load(&ops.path).unwrap(), legacy);
        assert_eq!(ops.starts(), 0);
        assert_eq!(ops.session_checks.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn migration_invalidates_exit_permission_even_when_the_next_launch_fails() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        assert!(state.begin_shutdown());
        let id = state.abort_shutdown().unwrap();
        let mut ops = Fake::new(root.path().join("config.toml"));
        ops.start_result = Err(io::ErrorKind::PermissionDenied);
        Config {
            name: Some("Phone A".into()),
            clipboard: true,
            ..Config::default()
        }
        .save(&ops.path)
        .unwrap();
        let error = connect_on_startup(&state, state.begin_auto_connect(), &ops).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(ops.starts(), 1);
        assert_eq!(Config::load(&ops.path).unwrap(), Config::default());
        assert_eq!(state.exit_failure_id(), None);
        assert!(!state.force_exit_after_failure(id));
    }

    #[test]
    fn manual_launch_migrates_first_and_late_startup_does_not_disconnect_it() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let ops = Fake::new(root.path().join("config.toml"));
        let token = state.begin_auto_connect();
        Config {
            name: Some("Phone A".into()),
            clipboard: true,
            ..Config::default()
        }
        .save(&ops.path)
        .unwrap();
        state.invalidate_auto_connect();
        crate::commands::daemon::launch_with(
            &state,
            state.stop_generation(),
            || connection_lock(&state, &ops),
            || {
                assert_eq!(Config::load(&ops.path)?, Config::default());
                ops.start(Path::new("test-mira"))?;
                Ok(control::Status::stopped())
            },
        )
        .unwrap();
        connect_on_startup(&state, token, &ops).unwrap();
        assert_eq!(ops.stops.load(Ordering::Relaxed), 1);
        assert_eq!(ops.starts(), 1);
    }

    #[test]
    fn qr_launch_releases_its_guard_for_migration_and_refuses_a_busy_service() {
        for busy in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let state = AppState::default();
            let mut ops = Fake::new(root.path().join("config.toml"));
            let legacy = Config {
                name: Some("Phone A".into()),
                clipboard: true,
                ..Config::default()
            };
            legacy.save(&ops.path).unwrap();
            let lease = state
                .begin_login(state.reserve_login_request(), || {
                    let file = File::create(ops.path.with_extension("service"))?;
                    file.lock()?;
                    Ok(file)
                })
                .unwrap();
            if busy {
                ops.guard_error = Some(io::ErrorKind::AlreadyExists);
            }
            let result = crate::commands::account::connect_after_login(
                &state,
                lease.attempt_id,
                &lease.cancel,
                state.stop_generation(),
                &ops,
                || ops.start(Path::new("test-mira")),
            );
            assert_eq!(result.is_err(), busy);
            assert_eq!(ops.starts(), usize::from(!busy));
            assert_eq!(
                Config::load(&ops.path).unwrap(),
                if busy { legacy } else { Config::default() }
            );
            state.finish_login(lease.attempt_id);
        }
    }

    #[test]
    fn missing_legacy_folder_can_be_removed_but_invalid_toml_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let ops = Fake::new(root.path().join("config.toml"));
        let folder = root.path().join("removed");
        fs::create_dir(&folder).unwrap();
        Config {
            name: Some("Phone A".into()),
            clipboard: true,
            files: Some(folder.clone()),
            ..Config::default()
        }
        .save(&ops.path)
        .unwrap();
        fs::remove_dir(folder).unwrap();
        assert!(Config::load(&ops.path).is_err());
        ensure_legacy_migrated(&state, &ops).unwrap();
        assert_eq!(Config::load(&ops.path).unwrap(), Config::default());

        for raw in [
            "name = ",
            "name = 'A'\nunknown = 1",
            "name = 'A'\nclipboard = 1",
            "name = 'A'\nidle_timeout = 1",
        ] {
            fs::write(&ops.path, raw).unwrap();
            assert!(ensure_legacy_migrated(&state, &ops).is_err());
            assert_eq!(fs::read_to_string(&ops.path).unwrap(), raw);
        }
        assert_eq!(ops.stops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn migration_skips_existing_discovery_grants_and_missing_configs() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::default();
        let ops = Fake::new(root.path().join("config.toml"));
        ensure_legacy_migrated(&state, &ops).unwrap();
        assert!(!ops.path.exists());
        let current = Config {
            clipboard: true,
            images: true,
            ..Config::default()
        };
        current.save(&ops.path).unwrap();
        ensure_legacy_migrated(&state, &ops).unwrap();
        assert_eq!(Config::load(&ops.path).unwrap(), current);
        assert_eq!(ops.stops.load(Ordering::Relaxed), 0);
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
