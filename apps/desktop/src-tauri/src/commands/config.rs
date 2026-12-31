//! Configuration editing, explicit sharing consent, concurrency checks, and rollback recovery.
use crate::{
    daemon_exe,
    dto::{
        ConfigDto, DaemonRuntimeState, SaveConfigInput, SaveConfigResultDto, SaveMode,
        SettingsSnapshotDto,
    },
    error::{CommandError, CommandResult},
    state::AppState,
    tray,
};
use mira::{
    account::cert,
    control::{self, Config, ConfigLock, ConfigReadLock, Status, autostart, config_path},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use tauri::{AppHandle, Manager, State};

#[derive(Debug, Clone, Copy, Default)]
struct UiPrefs {
    minimize_to_tray: bool,
    notifications_enabled: bool,
    tray_available: bool,
}

/// Pure dependency boundary so concurrency, IPC failures, missing binaries, and vault rollbacks
/// are unit-tested deterministically without touching real user credentials or daemons.
trait ConfigOps {
    fn app_state(&self) -> &AppState;
    fn config_path(&self) -> io::Result<PathBuf>;
    fn is_authorized(&self, config: &Config) -> io::Result<bool>;
    fn precheck_authorization(&self) -> io::Result<()>;
    fn authorize_sharing(&self, scope: [u8; 32]) -> io::Result<()>;
    fn daemon_status(&self) -> Option<Status>;
    fn stop_daemon(&self) -> io::Result<()>;
    fn start_daemon(&self) -> io::Result<()>;
    fn autostart_state(&self) -> (bool, bool);
}

impl ConfigOps for AppState {
    fn app_state(&self) -> &AppState {
        self
    }

    fn config_path(&self) -> io::Result<PathBuf> {
        config_path()
    }

    fn is_authorized(&self, config: &Config) -> io::Result<bool> {
        control::is_config_authorized(config)
    }

    fn precheck_authorization(&self) -> io::Result<()> {
        cert::can_authorize_sharing()
    }

    fn authorize_sharing(&self, scope: [u8; 32]) -> io::Result<()> {
        cert::authorize_sharing(scope)
    }

    fn daemon_status(&self) -> Option<Status> {
        control::status().ok()
    }

    fn stop_daemon(&self) -> io::Result<()> {
        control::stop().map(|_| ())
    }

    fn start_daemon(&self) -> io::Result<()> {
        let exe = daemon_exe::resolve()?;
        control::start_with(&exe).map(|_| ())
    }

    fn autostart_state(&self) -> (bool, bool) {
        match daemon_exe::resolve() {
            Ok(exe) => (true, autostart::status_for(&exe).unwrap_or(false)),
            Err(_) => (false, false),
        }
    }
}

/// Returns `true` iff every sharing capability enabled in `next` was already enabled in `current`
/// under the exact same target scope (narrowing or equal permissions only).
fn is_sharing_subset(next: &Config, current: &Config) -> bool {
    if !next.clipboard {
        return true;
    }
    current.clipboard
        && next.name == current.name
        && (!next.long_text || current.long_text)
        && (!next.images || current.images)
        && (next.files.is_none() || next.files == current.files)
}

/// Returns `true` iff `next` disables clipboard or reduces/changes any active sharing permission
/// compared to `current`.
fn reduces_or_disables_sharing(current: &Config, next: &Config) -> bool {
    if !current.clipboard {
        return false;
    }
    !next.clipboard
        || (current.long_text && !next.long_text)
        || (current.images && !next.images)
        || (current.files.is_some() && next.files != current.files)
        || (current.name != next.name)
}

fn build_snapshot_unlocked(
    ops: &dyn ConfigOps,
    path: &Path,
    prefs: UiPrefs,
) -> CommandResult<SettingsSnapshotDto> {
    let config = Config::load(path).map_err(CommandError::from)?;
    let sharing_authorized = ops.is_authorized(&config).unwrap_or(false);
    let config_revision = config
        .revision(sharing_authorized)
        .map_err(CommandError::from)?;
    let (autostart_supported, autostart_enabled) = ops.autostart_state();
    let daemon_state = match ops.daemon_status() {
        Some(status) if status.pid.is_some() => DaemonRuntimeState::Running,
        Some(_) => DaemonRuntimeState::Stopped,
        None => DaemonRuntimeState::Unknown,
    };
    Ok(SettingsSnapshotDto {
        config: ConfigDto::from(&config),
        config_revision,
        config_path: path.to_string_lossy().into_owned(),
        sharing_authorized,
        autostart_enabled,
        autostart_supported,
        daemon_running: daemon_state == DaemonRuntimeState::Running,
        daemon_state,
        minimize_to_tray: prefs.minimize_to_tray,
        notifications_enabled: prefs.notifications_enabled,
        tray_available: prefs.tray_available,
    })
}

fn build_snapshot_with(ops: &dyn ConfigOps, prefs: UiPrefs) -> CommandResult<SettingsSnapshotDto> {
    let path = ops.config_path().map_err(CommandError::from)?;
    let _read_lock = ConfigReadLock::acquire(&path).map_err(CommandError::from)?;
    build_snapshot_unlocked(ops, &path, prefs)
}

fn daemon_has_stale_sharing(status: &Status, next: &Config) -> bool {
    status.pid.is_some()
        && ((status.clipboard && !next.clipboard)
            || (status.long_text && !next.long_text)
            || (status.images && !next.images)
            || (status.files && next.files.is_none()))
}

enum ConfigUpdate {
    Settings(SaveConfigInput),
    TrayClipboard {
        target: bool,
        expected_revision: Option<String>,
    },
}

impl From<SaveConfigInput> for ConfigUpdate {
    fn from(input: SaveConfigInput) -> Self {
        Self::Settings(input)
    }
}

fn save_with_ops(
    ops: &dyn ConfigOps,
    update: impl Into<ConfigUpdate>,
    prefs: UiPrefs,
) -> CommandResult<SaveConfigResultDto> {
    let path = ops.config_path().map_err(CommandError::from)?;
    // Serialize the entire read -> validate -> stop -> write -> authorize -> rollback/restart
    // transaction across threads and processes (including CLI `config init/authorize`).
    let lock = ConfigLock::acquire(&path)?;
    let state = ops.app_state();
    let stop_gen = state.stop_generation();
    let _lifecycle = state.lock_lifecycle();
    let can_restart = || state.stop_generation() == stop_gen && !state.is_login_active();

    let previous_raw = match fs::read_to_string(&path) {
        Ok(raw) => Some(raw),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(CommandError::from(error)),
    };
    let current = Config::load(&path).map_err(CommandError::from)?;
    let update = update.into();
    let current_authorized_result = ops.is_authorized(&current);
    // An unreadable grant cannot justify enabling or skipping a requested revocation.
    let revoke_unknown = matches!(update, ConfigUpdate::TrayClipboard { target: false, .. })
        && current_authorized_result.is_err()
        && (current.clipboard || current.long_text || current.images || current.files.is_some());
    let current_authorized = match &update {
        ConfigUpdate::TrayClipboard { target: true, .. } => current_authorized_result?,
        _ => current_authorized_result.unwrap_or(false),
    };
    let actual_revision = current
        .revision(current_authorized)
        .map_err(CommandError::from)?;

    // Revocation always applies to the latest scope. A grant must match the
    // config and account authorization the user saw when choosing to enable it.
    let revision_matches = match &update {
        ConfigUpdate::Settings(input) => input.expected_revision == actual_revision,
        ConfigUpdate::TrayClipboard {
            target: true,
            expected_revision,
        } => expected_revision.as_ref() == Some(&actual_revision),
        ConfigUpdate::TrayClipboard { target: false, .. } => true,
    };
    if !revision_matches {
        return Err(CommandError::new(
            "stale_config",
            "配置已在其他窗口或命令行中被修改，请刷新后重新确认",
        ));
    }

    // One IPC sample for idempotence, privacy checks and restart policy.
    let status = ops.daemon_status();
    let was_running = status.as_ref().is_some_and(|s| s.pid.is_some());
    let daemon_unknown = status.is_none();
    let (next, mode, restart_daemon) = match update {
        ConfigUpdate::Settings(input) => {
            if input
                .config
                .name
                .as_deref()
                .is_some_and(|raw| raw.trim().is_empty())
            {
                return Err(CommandError::new(
                    "invalid_input",
                    "指定设备模式下请输入设备广播全名",
                ));
            }
            (input.config.into_config(), input.mode, input.restart_daemon)
        }
        ConfigUpdate::TrayClipboard { target, .. } => {
            let active = tray::is_clipboard_active(status.as_ref(), &current, current_authorized);
            if !revoke_unknown && !tray::clipboard_change_needed(target, !daemon_unknown, active)? {
                return Ok(SaveConfigResultDto {
                    settings: build_snapshot_unlocked(ops, &path, prefs)?,
                    daemon_restarted: false,
                    sharing_shutdown_unconfirmed: false,
                    warning: None,
                });
            }
            // An inactive saved scope may belong to a previous account.
            let mut config = current.clone();
            config.clipboard = target;
            if !target || !current_authorized {
                config.long_text = false;
                config.images = false;
                config.files = None;
            }
            let mode = if target {
                SaveMode::ExplicitConsent
            } else {
                SaveMode::SaveOnly
            };
            (config, mode, true)
        }
    };
    next.validate()?;

    let stops_old_sharing = revoke_unknown
        || reduces_or_disables_sharing(&current, &next)
        || status
            .as_ref()
            .is_some_and(|st| daemon_has_stale_sharing(st, &next))
        || (daemon_unknown && !next.clipboard);
    if stops_old_sharing || mode != SaveMode::SaveOnly {
        state.invalidate_auto_connect();
    }

    match mode {
        SaveMode::ExplicitConsent => {
            if daemon_unknown {
                return Err(CommandError::new(
                    "ipc_unknown",
                    "连接状态未知，请恢复控制通道后再开启共享",
                ));
            }
            if !next.clipboard {
                return Err(CommandError::new(
                    "invalid_input",
                    "未启用剪贴板共享时无需执行共享授权",
                ));
            }
            ops.precheck_authorization().map_err(CommandError::from)?;
        }
        SaveMode::ShrinkConsent => {
            if !next.clipboard {
                return Err(CommandError::new(
                    "invalid_input",
                    "关闭剪贴板共享无需重新授权，请直接保存配置",
                ));
            }
            if !current_authorized || !is_sharing_subset(&next, &current) {
                return Err(CommandError::new(
                    "consent_required",
                    "目标配置扩大或变更了当前已授权共享范围，请重新核对并确认授权",
                ));
            }
            ops.precheck_authorization().map_err(CommandError::from)?;
        }
        SaveMode::SaveOnly => {}
    }

    // True ONLY when genuinely disabling or narrowing sharing to a subset of the old scope
    // (never when expanding `name: Some("PhoneA") -> None` or switching to another device/folder).
    let is_privacy_shrink =
        stops_old_sharing && (!next.clipboard || is_sharing_subset(&next, &current));
    // Publish a failed shrink before unlocking, so queued launches cannot
    // reconnect using the old grant even when the disk write itself failed.
    let save_next = || {
        lock.save(&next).inspect_err(|_| {
            if is_privacy_shrink {
                state.record_manual_stop();
            }
        })
    };
    let mut daemon_restarted = false;
    let mut sharing_shutdown_unconfirmed = false;
    let mut warning = None;

    match mode {
        SaveMode::ExplicitConsent | SaveMode::ShrinkConsent => {
            // Stop the daemon before mutating config and writing account consent.
            if was_running || daemon_unknown {
                ops.stop_daemon().map_err(|error| {
                    if is_privacy_shrink {
                        // The daemon may have stopped before the IPC reply was lost.
                        state.record_manual_stop();
                    }
                    CommandError::new(
                        "daemon_stop_failed",
                        format!("未能确认后台停止，未修改配置与授权：{error}"),
                    )
                })?;
            }

            if let Err(error) = save_next() {
                if was_running && !is_privacy_shrink && can_restart() {
                    let _ = ops.start_daemon();
                }
                return Err(CommandError::from(error));
            }

            let scope = next.scope().map_err(CommandError::from)?;
            if let Err(error) = ops.authorize_sharing(scope) {
                if is_privacy_shrink {
                    state.record_manual_stop();
                    // Honor the user's privacy intent: never restore the broader sharing config
                    // or restart the daemon with the old broader permissions.
                    return Err(CommandError::new(
                        "authorize_failed",
                        format!("已按要求收紧本地配置并停止后台，但更新账号共享授权失败：{error}"),
                    ));
                }
                // Rollback happens while still holding `ConfigLock`, so it cannot clobber any
                // concurrent writer.
                let restored_file = lock.restore_raw(previous_raw.as_deref()).is_ok();
                let restored_daemon = if was_running && restored_file && can_restart() {
                    ops.start_daemon().is_ok()
                } else {
                    !was_running
                };
                let suffix = match (restored_file, restored_daemon) {
                    (true, true) => "已自动恢复原配置与后台运行状态",
                    (true, false) => "已恢复原配置，但后台未能自动恢复启动",
                    (false, _) => "且恢复原配置文件失败，请手动检查 config.toml",
                };
                return Err(CommandError::new(
                    "authorize_failed",
                    format!("写入账号共享授权失败（{error}）；{suffix}"),
                ));
            }

            // Only restart a daemon that was already running; never unexpectedly start a
            // stopped daemon while saving or shrinking sharing settings.
            if was_running && restart_daemon && can_restart() {
                match ops.start_daemon() {
                    Ok(()) => daemon_restarted = true,
                    Err(error) => {
                        warning = Some(format!(
                            "配置已保存并完成共享授权，但后台未能自动重启：{error}"
                        ));
                    }
                }
            }
        }
        SaveMode::SaveOnly => {
            save_next()?;

            if stops_old_sharing {
                // Privacy first: when disabling or narrowing sharing, ALWAYS attempt to stop the
                // old daemon before checking for companion binaries or attempting restart.
                if was_running || daemon_unknown {
                    match ops.stop_daemon() {
                        Ok(()) => {
                            if was_running && restart_daemon && can_restart() {
                                match ops.start_daemon() {
                                    Ok(()) => daemon_restarted = true,
                                    Err(error) => {
                                        warning = Some(format!(
                                            "已停止旧后台并关闭共享，但未能自动重启后台：{error}"
                                        ));
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            if is_privacy_shrink {
                                state.record_manual_stop();
                            }
                            sharing_shutdown_unconfirmed = true;
                            warning = Some(format!(
                                "配置已保存，但无法确认旧后台已停止共享（{error}），请手动检查或停止后台进程"
                            ));
                        }
                    }
                }
            } else if restart_daemon {
                if was_running {
                    match ops.stop_daemon().and_then(|()| {
                        if !can_restart() {
                            return Ok(false);
                        }
                        ops.start_daemon().map(|()| true)
                    }) {
                        Ok(restarted) => daemon_restarted = restarted,
                        Err(error) => {
                            warning = Some(format!("配置已保存，但重启后台失败：{error}"));
                        }
                    }
                } else if daemon_unknown {
                    warning = Some(
                        "配置已保存，但当前无法查询后台运行状态，请确认是否需要手动重启后台".into(),
                    );
                }
            }
        }
    }

    let settings = build_snapshot_unlocked(ops, &path, prefs)?;
    Ok(SaveConfigResultDto {
        settings,
        daemon_restarted,
        sharing_shutdown_unconfirmed,
        warning,
    })
}

#[tauri::command]
pub async fn settings_load(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<SettingsSnapshotDto> {
    let prefs = UiPrefs {
        minimize_to_tray: state.minimize_to_tray(),
        notifications_enabled: state.notifications_enabled(),
        tray_available: state.tray_available(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        build_snapshot_with(app.state::<AppState>().inner(), prefs)
    })
    .await
    .map_err(|_| CommandError::new("internal", "读取配置任务中断"))?
}

#[tauri::command]
pub async fn settings_save(
    app: AppHandle,
    state: State<'_, AppState>,
    input: SaveConfigInput,
) -> CommandResult<SaveConfigResultDto> {
    let prefs = UiPrefs {
        minimize_to_tray: state.minimize_to_tray(),
        notifications_enabled: state.notifications_enabled(),
        tray_available: state.tray_available(),
    };
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        save_with_ops(handle.state::<AppState>().inner(), input, prefs)
    })
    .await
    .map_err(|_| CommandError::new("internal", "保存配置任务中断"))?;
    if result.is_ok() {
        tray::refresh_now(&app);
    }
    result
}

pub(crate) fn toggle_clipboard_from_tray(
    app: &AppHandle,
    enabled: bool,
    expected_revision: Option<String>,
) -> CommandResult<SaveConfigResultDto> {
    let state = app.state::<AppState>();
    let prefs = UiPrefs {
        minimize_to_tray: state.minimize_to_tray(),
        notifications_enabled: state.notifications_enabled(),
        tray_available: state.tray_available(),
    };
    save_with_ops(
        state.inner(),
        ConfigUpdate::TrayClipboard {
            target: enabled,
            expected_revision,
        },
        prefs,
    )
}

pub(crate) fn open_configured_files_folder() -> CommandResult<()> {
    let config = Config::load_default().map_err(CommandError::from)?;
    let folder = config
        .files
        .ok_or_else(|| CommandError::new("not_configured", "尚未配置共享文件目录"))?;
    let meta = fs::symlink_metadata(&folder).map_err(CommandError::from)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(CommandError::new(
            "invalid_folder",
            "共享文件目录不存在或为无效链接，请重新选择目录",
        ));
    }
    #[cfg(windows)]
    let status = Command::new("explorer").arg(&folder).spawn();
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&folder).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = Command::new("xdg-open").arg(&folder).spawn();

    status.map_err(|error| CommandError::new("open_failed", format!("无法打开目录：{error}")))?;
    Ok(())
}

#[tauri::command]
pub async fn notifications_enabled_set(app: AppHandle, enabled: bool) -> CommandResult<bool> {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        handle
            .state::<AppState>()
            .set_notifications_enabled(enabled)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|_| CommandError::new("internal", "更新通知设置任务中断"))?;
    if result.is_ok() {
        tray::refresh_now(&app);
    }
    result
}

#[tauri::command]
pub async fn open_files_folder() -> CommandResult<()> {
    tauri::async_runtime::spawn_blocking(open_configured_files_folder)
        .await
        .map_err(|_| CommandError::new("internal", "打开目录任务中断"))?
}

#[tauri::command]
pub async fn autostart_set(app: AppHandle, enabled: bool) -> CommandResult<bool> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _lifecycle = state.lock_lifecycle();
        if enabled {
            let exe = daemon_exe::resolve().map_err(CommandError::from)?;
            autostart::configure_for(&exe, true).map_err(CommandError::from)?;
            autostart::status_for(&exe).map_err(CommandError::from)
        } else {
            autostart::disable().map_err(CommandError::from)?;
            Ok(false)
        }
    })
    .await
    .map_err(|_| CommandError::new("internal", "更新自启设置任务中断"))?
}

#[tauri::command]
pub async fn window_tray_behavior_set(app: AppHandle, enabled: bool) -> CommandResult<bool> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>()
            .set_minimize_to_tray(enabled)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|_| CommandError::new("internal", "更新托盘行为任务中断"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier, Mutex, mpsc},
        thread,
        time::Duration,
    };

    struct MockState {
        authorized_scope: Option<[u8; 32]>,
        authorization_unavailable: bool,
        precheck_err: Option<String>,
        authorize_err: Option<String>,
        daemon_state: DaemonRuntimeState,
        live_clipboard: bool,
        stop_err: Option<String>,
        start_err: Option<String>,
        stop_calls: usize,
        start_calls: usize,
    }

    #[derive(Clone)]
    struct MockConfigOps {
        path: PathBuf,
        state: Arc<Mutex<MockState>>,
        app: Arc<AppState>,
        on_stop: Option<Arc<dyn Fn() + Send + Sync>>,
        on_authorize: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl MockConfigOps {
        fn new(path: PathBuf) -> Self {
            Self {
                path,
                app: Arc::new(AppState::default()),
                state: Arc::new(Mutex::new(MockState {
                    live_clipboard: false,
                    authorized_scope: None,
                    authorization_unavailable: false,
                    precheck_err: None,
                    authorize_err: None,
                    daemon_state: DaemonRuntimeState::Stopped,
                    stop_err: None,
                    start_err: None,
                    stop_calls: 0,
                    start_calls: 0,
                })),
                on_stop: None,
                on_authorize: None,
            }
        }

        fn set_authorized_scope(&self, scope: Option<[u8; 32]>) {
            self.state.lock().unwrap().authorized_scope = scope;
        }

        fn authorized_scope(&self) -> Option<[u8; 32]> {
            self.state.lock().unwrap().authorized_scope
        }

        fn set_daemon_state(&self, state: DaemonRuntimeState) {
            self.state.lock().unwrap().daemon_state = state;
        }

        fn daemon_state(&self) -> DaemonRuntimeState {
            self.state.lock().unwrap().daemon_state
        }

        fn stop_calls(&self) -> usize {
            self.state.lock().unwrap().stop_calls
        }

        fn start_calls(&self) -> usize {
            self.state.lock().unwrap().start_calls
        }

        fn set_precheck_err(&self, err: Option<&str>) {
            self.state.lock().unwrap().precheck_err = err.map(ToOwned::to_owned);
        }

        fn set_authorize_err(&self, err: Option<&str>) {
            self.state.lock().unwrap().authorize_err = err.map(ToOwned::to_owned);
        }

        fn set_stop_err(&self, err: Option<&str>) {
            self.state.lock().unwrap().stop_err = err.map(ToOwned::to_owned);
        }

        fn set_start_err(&self, err: Option<&str>) {
            self.state.lock().unwrap().start_err = err.map(ToOwned::to_owned);
        }
    }

    impl ConfigOps for MockConfigOps {
        fn app_state(&self) -> &AppState {
            &self.app
        }

        fn config_path(&self) -> io::Result<PathBuf> {
            Ok(self.path.clone())
        }

        fn is_authorized(&self, config: &Config) -> io::Result<bool> {
            let state = self.state.lock().unwrap();
            if state.authorization_unavailable {
                return Err(io::Error::other("authorization unavailable"));
            }
            if !config.clipboard {
                return Ok(false);
            }
            let scope = config.scope()?;
            Ok(state.authorized_scope == Some(scope))
        }

        fn precheck_authorization(&self) -> io::Result<()> {
            if let Some(msg) = self.state.lock().unwrap().precheck_err.clone() {
                return Err(io::Error::other(msg));
            }
            Ok(())
        }

        fn authorize_sharing(&self, scope: [u8; 32]) -> io::Result<()> {
            if let Some(hook) = &self.on_authorize {
                hook();
            }
            let mut state = self.state.lock().unwrap();
            if let Some(msg) = state.authorize_err.clone() {
                return Err(io::Error::other(msg));
            }
            state.authorized_scope = Some(scope);
            Ok(())
        }

        fn daemon_status(&self) -> Option<Status> {
            let state = self.state.lock().unwrap();
            match state.daemon_state {
                DaemonRuntimeState::Unknown => None,
                DaemonRuntimeState::Stopped => Some(Status::stopped()),
                DaemonRuntimeState::Running => Some(Status {
                    pid: Some(42),
                    clipboard: state.live_clipboard,
                    ..Status::stopped()
                }),
            }
        }

        fn stop_daemon(&self) -> io::Result<()> {
            if let Some(hook) = &self.on_stop {
                hook();
            }
            let mut state = self.state.lock().unwrap();
            state.stop_calls += 1;
            if let Some(msg) = state.stop_err.clone() {
                return Err(io::Error::other(msg));
            }
            state.daemon_state = DaemonRuntimeState::Stopped;
            Ok(())
        }

        fn start_daemon(&self) -> io::Result<()> {
            let mut state = self.state.lock().unwrap();
            state.start_calls += 1;
            if let Some(msg) = state.start_err.clone() {
                return Err(io::Error::other(msg));
            }
            state.daemon_state = DaemonRuntimeState::Running;
            Ok(())
        }

        fn autostart_state(&self) -> (bool, bool) {
            (true, false)
        }
    }

    #[test]
    fn failed_privacy_shrink_supersedes_queued_auto_and_manual_launches() {
        for failure in ["write", "authorize", "stop_reply"] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("config.toml");
            let current = Config {
                clipboard: true,
                images: true,
                ..Config::default()
            };
            current.save(&path).unwrap();
            let mut ops = MockConfigOps::new(path.clone());
            ops.set_authorized_scope(Some(current.scope().unwrap()));
            ops.set_daemon_state(DaemonRuntimeState::Running);
            if failure == "authorize" {
                ops.set_authorize_err(Some("vault unavailable"));
            } else if failure == "stop_reply" {
                ops.set_stop_err(Some("IPC timeout"));
            }
            let app = ops.app.clone();
            crate::startup::tests::assert_cancelled_while_waiting(&app, &path, |ready| {
                let destination = path.clone();
                let server = ops.state.clone();
                let queued = Arc::new(Barrier::new(2));
                let writer = queued.clone();
                ops.on_stop = Some(Arc::new(move || {
                    // The real ConfigLock is held; release the prechecked reader now.
                    ready.wait();
                    writer.wait(); // Let a manual request capture the generation mid-transaction.
                    writer.wait(); // Wait for it to reach ConfigReadLock acquisition.
                    if failure == "stop_reply" {
                        server.lock().unwrap().daemon_state = DaemonRuntimeState::Stopped;
                    } else if failure == "write" {
                        fs::rename(&destination, destination.with_extension("backup")).unwrap();
                        fs::create_dir(&destination).unwrap();
                    }
                }));
                thread::scope(|scope| {
                    let launch = scope.spawn(|| {
                        queued.wait();
                        crate::commands::daemon::launch_with(
                            &app,
                            app.stop_generation(),
                            || {
                                queued.wait();
                                Ok(path.clone())
                            },
                            || panic!("queued launch reached daemon"),
                        )
                    });
                    let err = save_with_ops(
                        &ops,
                        SaveConfigInput {
                            config: ConfigDto {
                                images: false,
                                ..ConfigDto::from(&current)
                            },
                            expected_revision: current.revision(true).unwrap(),
                            mode: SaveMode::ShrinkConsent,
                            restart_daemon: true,
                        },
                        UiPrefs::default(),
                    )
                    .unwrap_err();
                    if failure == "stop_reply" {
                        assert_eq!(err.code, "daemon_stop_failed");
                        assert_eq!(
                            err.message,
                            "未能确认后台停止，未修改配置与授权：IPC timeout"
                        );
                        assert_eq!(Config::load(&path).unwrap(), current);
                        assert_eq!(ops.authorized_scope(), Some(current.scope().unwrap()));
                    } else {
                        assert_eq!(err.code == "authorize_failed", failure == "authorize");
                    }
                    assert_eq!(launch.join().unwrap().unwrap_err().code, "superseded");
                });
                assert_eq!(ops.stop_calls(), 1);
                assert_eq!(ops.start_calls(), 0);
                assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);
            });
        }
    }

    #[test]
    fn manual_stop_during_authorization_supersedes_restart_and_rollback_restart() {
        for fail_auth in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut ops = MockConfigOps::new(root.path().join("config.toml"));
            ops.set_daemon_state(DaemonRuntimeState::Running);
            if fail_auth {
                ops.set_authorize_err(Some("denied"));
            }
            let pause = Arc::new(Barrier::new(2));
            let worker = pause.clone();
            ops.on_authorize = Some(Arc::new(move || {
                worker.wait();
                worker.wait();
            }));
            thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    save_with_ops(
                        &ops,
                        ConfigUpdate::TrayClipboard {
                            target: true,
                            expected_revision: Config::default().revision(false).ok(),
                        },
                        UiPrefs::default(),
                    )
                });
                pause.wait();
                ops.app.record_manual_stop();
                pause.wait();
                let result = writer.join().unwrap();
                if fail_auth {
                    assert_eq!(result.unwrap_err().code, "authorize_failed");
                } else {
                    assert!(!result.unwrap().daemon_restarted);
                }
            });
            assert_eq!(ops.stop_calls(), 1);
            assert_eq!(ops.start_calls(), 0);
            assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);
        }
    }

    #[test]
    fn repeated_disable_reports_unconfirmed_when_disk_is_off_but_live_sharing_persists() {
        let root = tempfile::tempdir().unwrap();
        let ops = MockConfigOps::new(root.path().join("config.toml"));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        ops.state.lock().unwrap().live_clipboard = true;
        ops.set_stop_err(Some("IPC timeout"));
        let off = Config::default();
        let stop_gen = ops.app.stop_generation();
        let result = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto::from(&off),
                expected_revision: off.revision(false).unwrap(),
                mode: SaveMode::SaveOnly,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert!(result.sharing_shutdown_unconfirmed);
        assert!(ops.app.stop_generation() > stop_gen);
        assert_eq!(ops.stop_calls(), 1);
        assert_eq!(ops.start_calls(), 0);
    }

    #[test]
    fn blank_named_device_never_becomes_discovery_or_a_grant() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let current = Config {
            name: Some("Phone A".into()),
            ..Config::default()
        };
        current.save(&path).unwrap();
        let ops = MockConfigOps::new(path.clone());
        ops.set_daemon_state(DaemonRuntimeState::Running);
        for name in ["", "  \t　"] {
            for mode in [SaveMode::SaveOnly, SaveMode::ExplicitConsent] {
                let input = SaveConfigInput {
                    config: ConfigDto {
                        name: Some(name.into()),
                        clipboard: mode == SaveMode::ExplicitConsent,
                        ..ConfigDto::from(&current)
                    },
                    expected_revision: current.revision(false).unwrap(),
                    mode,
                    restart_daemon: true,
                };
                let err = save_with_ops(&ops, input, UiPrefs::default()).unwrap_err();
                assert_eq!(err.code, "invalid_input");
                assert_eq!(err.message, "指定设备模式下请输入设备广播全名");
            }
        }
        assert_eq!(Config::load(&path).unwrap(), current);
        assert_eq!(ops.authorized_scope(), None);
        assert_eq!(ops.stop_calls(), 0);
    }

    #[test]
    fn queued_tray_grant_requires_the_displayed_device_and_authorization_revision() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let named = Config {
            name: Some("Phone A".into()),
            ..Config::default()
        };
        named.save(&path).unwrap();
        let ops = MockConfigOps::new(path.clone());
        let enable = |expected_revision| {
            save_with_ops(
                &ops,
                ConfigUpdate::TrayClipboard {
                    target: true,
                    expected_revision,
                },
                UiPrefs::default(),
            )
        };
        let displayed = named.revision(false).unwrap();
        let writer = ConfigLock::acquire(&path).unwrap();
        let ready = Barrier::new(2);
        thread::scope(|scope| {
            let click = scope.spawn(|| {
                ready.wait();
                enable(Some(displayed))
            });
            ready.wait();
            writer.save(&Config::default()).unwrap();
            drop(writer);
            assert_eq!(click.join().unwrap().unwrap_err().code, "stale_config");
        });
        assert_eq!(enable(None).unwrap_err().code, "stale_config");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        assert_eq!(ops.authorized_scope(), None);
        let off = Config::default().revision(false).unwrap();
        enable(Some(off.clone())).unwrap();
        assert_eq!(enable(Some(off.clone())).unwrap_err().code, "stale_config");
        save_with_ops(
            &ops,
            ConfigUpdate::TrayClipboard {
                target: false,
                expected_revision: Some(off),
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert!(!Config::load(&path).unwrap().clipboard);
    }

    #[test]
    fn tray_revokes_saved_sharing_but_refuses_grants_when_authorization_is_unreadable() {
        for runtime in [DaemonRuntimeState::Stopped, DaemonRuntimeState::Running] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("config.toml");
            let current = Config {
                clipboard: true,
                long_text: true,
                images: true,
                files: Some(root.path().to_owned()),
                ..Config::default()
            };
            current.save(&path).unwrap();
            let ops = MockConfigOps::new(path.clone());
            ops.set_daemon_state(runtime);
            ops.state.lock().unwrap().authorization_unavailable = true;
            assert!(!ops.daemon_status().unwrap().clipboard);
            let apply = |target| {
                save_with_ops(
                    &ops,
                    ConfigUpdate::TrayClipboard {
                        target,
                        expected_revision: Some(current.revision(false).unwrap()),
                    },
                    UiPrefs::default(),
                )
            };
            assert_eq!(
                apply(true).unwrap_err().message,
                "authorization unavailable"
            );
            assert_eq!(Config::load(&path).unwrap(), current);
            assert_eq!(ops.stop_calls(), 0);
            assert_eq!(ops.authorized_scope(), None);

            apply(false).unwrap();
            assert_eq!(Config::load(&path).unwrap(), Config::default());
            assert_eq!(
                ops.stop_calls(),
                usize::from(runtime == DaemonRuntimeState::Running)
            );
        }
    }

    #[test]
    fn tray_rechecks_direction_and_never_reauthorizes_residual_scopes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let stale = Config {
            clipboard: true,
            long_text: true,
            images: true,
            files: Some(root.path().to_owned()),
            ..Config::default()
        };
        stale.save(&path).unwrap();
        let ops = MockConfigOps::new(path.clone());
        let apply = |target| {
            save_with_ops(
                &ops,
                ConfigUpdate::TrayClipboard {
                    target,
                    expected_revision: Some(
                        build_snapshot_with(&ops, UiPrefs::default())
                            .unwrap()
                            .config_revision,
                    ),
                },
                UiPrefs::default(),
            )
        };
        // A stale "close" click against an already inactive scope must never grant it.
        apply(false).unwrap();
        assert_eq!(ops.authorized_scope(), None);
        assert_eq!(Config::load(&path).unwrap(), stale);
        let basic = Config {
            clipboard: true,
            ..Config::default()
        };
        apply(true).unwrap();
        assert_eq!(Config::load(&path).unwrap(), basic);
        assert_eq!(ops.authorized_scope(), Some(basic.scope().unwrap()));
        ops.set_precheck_err(Some("must not authorize twice"));
        apply(true).unwrap();
        ops.set_daemon_state(DaemonRuntimeState::Unknown);
        assert_eq!(apply(true).unwrap_err().code, "ipc_unknown");
        ops.set_stop_err(Some("offline"));
        assert!(apply(false).unwrap().sharing_shutdown_unconfirmed);
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[test]
    fn config_dto_preserves_non_empty_paths_verbatim_and_rejects_dependent_sharing() {
        let dto = ConfigDto {
            name: Some("   ".into()),
            idle_timeout: 120,
            clipboard: false,
            long_text: false,
            images: false,
            files: Some(String::new()),
        };
        let config = dto.into_config();
        assert!(config.name.is_none());
        assert!(config.files.is_none());
        config.validate().unwrap();

        let bad = ConfigDto {
            name: Some("Redmi".into()),
            idle_timeout: 120,
            clipboard: false,
            long_text: true,
            images: false,
            files: None,
        };
        assert!(bad.into_config().validate().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn p2_1_trailing_space_files_directory_is_preserved_verbatim() {
        let root = tempfile::tempdir().unwrap();
        let plain = root.path().join("shared");
        let trailing = root.path().join("shared ");
        fs::create_dir(&plain).unwrap();
        fs::create_dir(&trailing).unwrap();

        let config_path = root.path().join("config.toml");
        let ops = MockConfigOps::new(config_path.clone());
        let initial = build_snapshot_with(&ops, UiPrefs::default()).unwrap();

        let saved = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    name: None,
                    idle_timeout: 120,
                    clipboard: true,
                    long_text: false,
                    images: false,
                    files: Some(trailing.to_string_lossy().into_owned()),
                },
                expected_revision: initial.config_revision,
                mode: SaveMode::ExplicitConsent,
                restart_daemon: false,
            },
            UiPrefs::default(),
        )
        .unwrap();

        let loaded = Config::load(&config_path).unwrap();
        assert_eq!(loaded.files.as_deref(), Some(trailing.as_path()));
        assert_ne!(loaded.files.as_deref(), Some(plain.as_path()));
        assert_eq!(
            saved.settings.config.files.as_deref(),
            Some(trailing.to_string_lossy().as_ref())
        );
        assert!(saved.settings.sharing_authorized);

        let plain_cfg = Config {
            files: Some(plain),
            ..loaded.clone()
        };
        assert_ne!(loaded.scope().unwrap(), plain_cfg.scope().unwrap());
    }

    #[test]
    fn p1_1_stale_window_snapshot_cannot_reauthorize_disabled_images() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let ops = MockConfigOps::new(path.clone());
        ops.set_daemon_state(DaemonRuntimeState::Running);

        // Initial config: clipboard + long_text + images authorized.
        let initial_cfg = Config {
            name: None,
            idle_timeout: 120,
            clipboard: true,
            long_text: true,
            images: true,
            files: None,
        };
        initial_cfg.save(&path).unwrap();
        ops.set_authorized_scope(Some(initial_cfg.scope().unwrap()));

        // Both Window A and Window B load the same snapshot.
        let snap_a = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let snap_b = build_snapshot_with(&ops, UiPrefs::default()).unwrap();

        // Window A turns off images using ShrinkConsent.
        let mut cfg_a = snap_a.config.clone();
        cfg_a.images = false;
        let res_a = save_with_ops(
            &ops,
            SaveConfigInput {
                config: cfg_a,
                expected_revision: snap_a.config_revision,
                mode: SaveMode::ShrinkConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert!(!res_a.settings.config.images);
        assert!(res_a.settings.sharing_authorized);

        // Window B still holds stale snapshot (images=true) and turns off long_text.
        let mut cfg_b = snap_b.config.clone();
        cfg_b.long_text = false;
        let err = save_with_ops(
            &ops,
            SaveConfigInput {
                config: cfg_b.clone(),
                expected_revision: snap_b.config_revision,
                mode: SaveMode::ShrinkConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "stale_config");
        assert!(!Config::load(&path).unwrap().images);

        // Even with the latest revision, ShrinkConsent must reject re-enabling images.
        let err_expand = save_with_ops(
            &ops,
            SaveConfigInput {
                config: cfg_b,
                expected_revision: res_a.settings.config_revision,
                mode: SaveMode::ShrinkConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err_expand.code, "consent_required");
        assert!(!Config::load(&path).unwrap().images);
    }

    #[test]
    fn p1_concurrent_same_revision_shrinks_never_reauthorize_disabled_sharing() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let mut ops = MockConfigOps::new(path.clone());
        ops.set_daemon_state(DaemonRuntimeState::Running);

        let initial_cfg = Config {
            name: None,
            idle_timeout: 120,
            clipboard: true,
            long_text: true,
            images: true,
            files: None,
        };
        initial_cfg.save(&path).unwrap();
        ops.set_authorized_scope(Some(initial_cfg.scope().unwrap()));

        let snap = build_snapshot_with(&ops, UiPrefs::default()).unwrap();

        // Pause inside stop_daemon so the competing thread genuinely contends on ConfigLock
        // while the winning transaction is mid-flight.
        ops.on_stop = Some(Arc::new(|| {
            thread::sleep(Duration::from_millis(80));
        }));

        let start_barrier = Arc::new(Barrier::new(2));

        // Thread A disables images (leaving long_text=true).
        let ops_a = ops.clone();
        let barrier_a = start_barrier.clone();
        let mut cfg_a = snap.config.clone();
        cfg_a.images = false;
        let rev_a = snap.config_revision.clone();
        let thread_a = thread::spawn(move || {
            barrier_a.wait();
            save_with_ops(
                &ops_a,
                SaveConfigInput {
                    config: cfg_a,
                    expected_revision: rev_a,
                    mode: SaveMode::ShrinkConsent,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            )
        });

        // Thread B disables long_text (leaving images=true) from the exact same revision.
        let ops_b = ops.clone();
        let barrier_b = start_barrier;
        let mut cfg_b = snap.config;
        cfg_b.long_text = false;
        let rev_b = snap.config_revision;
        let thread_b = thread::spawn(move || {
            barrier_b.wait();
            save_with_ops(
                &ops_b,
                SaveConfigInput {
                    config: cfg_b,
                    expected_revision: rev_b,
                    mode: SaveMode::ShrinkConsent,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            )
        });

        let res_a = thread_a.join().unwrap();
        let res_b = thread_b.join().unwrap();

        let disk = Config::load(&path).unwrap();
        match (res_a, res_b) {
            (Ok(ok_a), Err(err_b)) => {
                assert_eq!(err_b.code, "stale_config");
                assert!(!ok_a.settings.config.images && ok_a.settings.config.long_text);
                assert!(!disk.images && disk.long_text);
            }
            (Err(err_a), Ok(ok_b)) => {
                assert_eq!(err_a.code, "stale_config");
                assert!(ok_b.settings.config.images && !ok_b.settings.config.long_text);
                assert!(disk.images && !disk.long_text);
            }
            (Ok(_), Ok(_)) => panic!("both concurrent same-revision saves succeeded"),
            (Err(a), Err(b)) => panic!("both concurrent saves failed: {a:?} / {b:?}"),
        }

        assert_eq!(ops.authorized_scope(), Some(disk.scope().unwrap()));
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Running);
    }

    #[test]
    fn p1_concurrent_rollback_completes_under_lock_without_clobbering_other_writer() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let base = Config {
            name: None,
            idle_timeout: 120,
            clipboard: false,
            long_text: false,
            images: false,
            files: None,
        };
        base.save(&path).unwrap();

        let mut ops_a = MockConfigOps::new(path.clone());
        ops_a.set_daemon_state(DaemonRuntimeState::Running);
        ops_a.set_authorize_err(Some("凭据库被锁定"));

        let snap = build_snapshot_with(&ops_a, UiPrefs::default()).unwrap();
        let (entered_auth_tx, entered_auth_rx) = mpsc::channel();
        let (allow_fail_tx, allow_fail_rx) = mpsc::channel();
        let allow_fail_rx = Arc::new(Mutex::new(allow_fail_rx));

        ops_a.on_authorize = Some(Arc::new(move || {
            let _ = entered_auth_tx.send(());
            let _ = allow_fail_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
        }));

        // Thread B shares the exact same underlying mock state, without the auth pause hook.
        let ops_b = MockConfigOps {
            path: path.clone(),
            state: ops_a.state.clone(),
            app: ops_a.app.clone(),
            on_stop: None,
            on_authorize: None,
        };

        let snap_a = snap.clone();
        let thread_a = thread::spawn(move || {
            save_with_ops(
                &ops_a,
                SaveConfigInput {
                    config: ConfigDto {
                        clipboard: true,
                        ..snap_a.config
                    },
                    expected_revision: snap_a.config_revision,
                    mode: SaveMode::ExplicitConsent,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            )
        });

        // Wait until Thread A has written the new config and entered authorize_sharing while
        // holding ConfigLock.
        entered_auth_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap();

        // Thread B starts concurrently to update idle_timeout using the initial revision.
        let (b_done_tx, b_done_rx) = mpsc::channel();
        let thread_b = thread::spawn(move || {
            let res = save_with_ops(
                &ops_b,
                SaveConfigInput {
                    config: ConfigDto {
                        idle_timeout: 180,
                        ..snap.config
                    },
                    expected_revision: snap.config_revision,
                    mode: SaveMode::SaveOnly,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            );
            let _ = b_done_tx.send(());
            res
        });

        // Thread B MUST stay blocked while Thread A holds ConfigLock prior to rollback.
        assert!(b_done_rx.recv_timeout(Duration::from_millis(80)).is_err());

        // Let Thread A fail authorization and roll back config.toml under ConfigLock.
        allow_fail_tx.send(()).unwrap();

        let err_a = thread_a.join().unwrap().unwrap_err();
        assert_eq!(err_a.code, "authorize_failed");

        // Now Thread B unblocks, observes the cleanly restored revision, and commits idle_timeout=180.
        let res_b = thread_b.join().unwrap().unwrap();
        assert_eq!(res_b.settings.config.idle_timeout, 180);
        let final_disk = Config::load(&path).unwrap();
        assert_eq!(final_disk.idle_timeout, 180);
        assert!(!final_disk.clipboard);
    }

    #[test]
    fn p1_2_disabling_clipboard_stops_old_daemon_even_on_ipc_unknown_or_missing_binary() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");

        // Case 1: Daemon running, companion binary missing -> old daemon MUST be stopped first.
        let ops = MockConfigOps::new(path.clone());
        let active = Config {
            name: None,
            idle_timeout: 120,
            clipboard: true,
            long_text: false,
            images: false,
            files: None,
        };
        active.save(&path).unwrap();
        ops.set_authorized_scope(Some(active.scope().unwrap()));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        ops.set_start_err(Some("未找到 mira 后台程序"));

        let snap = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let res = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    clipboard: false,
                    ..snap.config
                },
                expected_revision: snap.config_revision,
                mode: SaveMode::SaveOnly,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert_eq!(ops.stop_calls(), 1);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);
        assert!(!res.sharing_shutdown_unconfirmed);
        assert!(res.warning.is_some());

        // Case 2: IPC probe fails (Unknown) AND stop fails -> MUST surface unconfirmed shutdown.
        let ops2 = MockConfigOps::new(path.clone());
        active.save(&path).unwrap();
        ops2.set_authorized_scope(Some(active.scope().unwrap()));
        ops2.set_daemon_state(DaemonRuntimeState::Unknown);
        ops2.set_stop_err(Some("IPC 超时"));

        let snap2 = build_snapshot_with(&ops2, UiPrefs::default()).unwrap();
        assert_eq!(snap2.daemon_state, DaemonRuntimeState::Unknown);
        let res2 = save_with_ops(
            &ops2,
            SaveConfigInput {
                config: ConfigDto {
                    clipboard: false,
                    ..snap2.config
                },
                expected_revision: snap2.config_revision,
                mode: SaveMode::SaveOnly,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert_eq!(ops2.stop_calls(), 1);
        assert!(res2.sharing_shutdown_unconfirmed);
        assert!(
            res2.warning
                .as_deref()
                .unwrap()
                .contains("无法确认旧后台已停止共享")
        );
    }

    #[test]
    fn p2_3_authorization_failure_recovers_expansion_and_preserves_privacy_on_shrink() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");

        // Subcase A: Precheck failure leaves config and running daemon completely untouched.
        let ops = MockConfigOps::new(path.clone());
        let base = Config {
            name: None,
            idle_timeout: 120,
            clipboard: false,
            long_text: false,
            images: false,
            files: None,
        };
        base.save(&path).unwrap();
        ops.set_daemon_state(DaemonRuntimeState::Running);
        ops.set_precheck_err(Some("请先运行 mira cert enroll"));

        let snap = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let err = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    clipboard: true,
                    ..snap.config.clone()
                },
                expected_revision: snap.config_revision.clone(),
                mode: SaveMode::ExplicitConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert!(err.message.contains("cert enroll"));
        assert_eq!(ops.stop_calls(), 0);
        assert_eq!(Config::load(&path).unwrap(), base);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Running);

        // Subcase B: Vault write fails while expanding sharing -> rolls back config AND restarts daemon.
        ops.set_precheck_err(None);
        ops.set_authorize_err(Some("凭据库被锁定"));
        let err = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    clipboard: true,
                    ..snap.config
                },
                expected_revision: snap.config_revision,
                mode: SaveMode::ExplicitConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed");
        assert_eq!(Config::load(&path).unwrap(), base);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Running);

        // Subcase C: Vault write fails while SHRINKING sharing (images true -> false) ->
        // MUST NOT restore images=true or restart with broader sharing!
        let broader = Config {
            clipboard: true,
            images: true,
            ..base
        };
        broader.save(&path).unwrap();
        ops.set_authorized_scope(Some(broader.scope().unwrap()));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        let snap_broad = build_snapshot_with(&ops, UiPrefs::default()).unwrap();

        let err = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    images: false,
                    ..snap_broad.config
                },
                expected_revision: snap_broad.config_revision,
                mode: SaveMode::ShrinkConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed");
        assert!(!Config::load(&path).unwrap().images);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);
    }

    #[test]
    fn shrink_and_explicit_consent_never_start_already_stopped_daemon() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let ops = MockConfigOps::new(path.clone());
        ops.set_daemon_state(DaemonRuntimeState::Stopped);

        let initial = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let enabled = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    clipboard: true,
                    long_text: true,
                    images: true,
                    ..initial.config
                },
                expected_revision: initial.config_revision,
                mode: SaveMode::ExplicitConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert!(!enabled.daemon_restarted);
        assert_eq!(ops.start_calls(), 0);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);

        let shrunk = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    images: false,
                    ..enabled.settings.config
                },
                expected_revision: enabled.settings.config_revision,
                mode: SaveMode::ShrinkConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap();
        assert!(!shrunk.daemon_restarted);
        assert!(!shrunk.settings.config.images);
        assert!(shrunk.settings.sharing_authorized);
        assert_eq!(ops.start_calls(), 0);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Stopped);
    }

    #[test]
    fn expanding_scope_by_clearing_name_or_changing_files_rolls_back_on_authorize_failure() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let dir_a = root.path().join("dir-a");
        let dir_b = root.path().join("dir-b");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_b).unwrap();

        let scoped = Config {
            name: Some("PhoneA".into()),
            idle_timeout: 120,
            clipboard: true,
            long_text: false,
            images: false,
            files: Some(dir_a.clone()),
        };
        scoped.save(&path).unwrap();

        let ops = MockConfigOps::new(path.clone());
        ops.set_authorized_scope(Some(scoped.scope().unwrap()));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        ops.set_authorize_err(Some("凭据库不可用"));

        // Expanding `name: Some("PhoneA") -> None` is NOT a privacy shrink: authorization failure
        // must roll back config.toml to `Some("PhoneA")` and restore the running daemon.
        let snap = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let err = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    name: None,
                    ..snap.config.clone()
                },
                expected_revision: snap.config_revision.clone(),
                mode: SaveMode::ExplicitConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed");
        assert!(err.message.contains("已自动恢复原配置与后台运行状态"));
        assert_eq!(Config::load(&path).unwrap(), scoped);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Running);

        // Switching `files: Some(dir_a) -> Some(dir_b)` is also NOT a privacy shrink: must roll back.
        let snap2 = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let err2 = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto {
                    files: Some(dir_b.to_string_lossy().into_owned()),
                    ..snap2.config
                },
                expected_revision: snap2.config_revision,
                mode: SaveMode::ExplicitConsent,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err2.code, "authorize_failed");
        assert!(err2.message.contains("已自动恢复原配置与后台运行状态"));
        assert_eq!(Config::load(&path).unwrap(), scoped);
        assert_eq!(ops.daemon_state(), DaemonRuntimeState::Running);
    }
}
