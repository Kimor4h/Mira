//! Configuration editing, explicit sharing consent, concurrency checks, and rollback recovery.
use crate::{
    autostart, daemon_exe,
    dto::{
        ConfigDto, DaemonRuntimeState, PreferenceUpdateDto, SaveConfigInput, SaveConfigResultDto,
        SaveMode, SettingsSnapshotDto,
    },
    error::{CommandError, CommandResult},
    state::{AppState, UiPrefs},
    tray,
};
use mira::{
    account::cert,
    control::{self, Config, ConfigLock, ConfigReadLock, Status, config_path},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use tauri::{AppHandle, Manager};

/// Pure dependency boundary so concurrency, IPC failures, missing binaries, and vault rollbacks
/// are unit-tested deterministically without touching real user credentials or daemons.
trait ConfigOps {
    type Guard;

    fn app_state(&self) -> &AppState;
    fn config_path(&self) -> io::Result<PathBuf>;
    fn account_fingerprint(&self) -> io::Result<Option<[u8; 32]>>;
    fn is_authorized(&self, config: &Config) -> io::Result<bool>;
    fn precheck_authorization(&self) -> io::Result<()>;
    fn authorize_sharing(&self, scope: [u8; 32], guard: &Self::Guard) -> io::Result<()>;
    fn daemon_status(&self) -> Option<Status>;
    fn stop_daemon(&self) -> io::Result<Self::Guard>;
    fn start_daemon(&self) -> io::Result<()>;
    fn autostart_state(&self) -> (bool, bool);
}

impl ConfigOps for AppState {
    type Guard = mira::service::ServiceGuard;

    fn app_state(&self) -> &AppState {
        self
    }

    fn config_path(&self) -> io::Result<PathBuf> {
        config_path()
    }

    fn account_fingerprint(&self) -> io::Result<Option<[u8; 32]>> {
        cert::account_fingerprint()
    }

    fn is_authorized(&self, config: &Config) -> io::Result<bool> {
        control::is_config_authorized(config)
    }

    fn precheck_authorization(&self) -> io::Result<()> {
        cert::can_authorize_sharing()
    }

    fn authorize_sharing(&self, scope: [u8; 32], guard: &Self::Guard) -> io::Result<()> {
        cert::authorize_sharing_with_guard(scope, guard)
    }

    fn daemon_status(&self) -> Option<Status> {
        super::daemon::status(self).ok()
    }

    fn stop_daemon(&self) -> io::Result<Self::Guard> {
        super::daemon::stop_under_lifecycle(self)
    }

    fn start_daemon(&self) -> io::Result<()> {
        let exe = daemon_exe::resolve()?;
        control::start_with(&exe).map(|_| ())
    }

    fn autostart_state(&self) -> (bool, bool) {
        autostart::state()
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

// Only the combined revision crosses the WebView boundary. The CLI's revision
// stays independent of the account currently signed in on this desktop.
pub(crate) fn desktop_revision(
    config: &Config,
    authorized: bool,
    fingerprint: Option<[u8; 32]>,
) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    let mut digest = Sha256::new()
        .chain_update(b"mira-desktop-revision:v1\0")
        .chain_update(config.revision(authorized)?);
    if let Some(account) = fingerprint {
        digest.update(account);
    }
    let mut revision = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(revision, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(revision)
}

fn stale_config() -> CommandError {
    CommandError::new(
        "stale_config",
        "配置、账号或共享授权已变化，请刷新后重新确认",
    )
}

fn build_snapshot_unlocked(
    ops: &impl ConfigOps,
    path: &Path,
    prefs: UiPrefs,
) -> CommandResult<SettingsSnapshotDto> {
    let config = crate::startup::read_config(path)?;
    // Keep revocation accessible when the credential store is unavailable.
    let fingerprint = ops.account_fingerprint().unwrap_or(None);
    let sharing_authorized = fingerprint.is_some() && ops.is_authorized(&config).unwrap_or(false);
    let config_revision = desktop_revision(&config, sharing_authorized, fingerprint)?;
    let (autostart_supported, autostart_enabled) = ops.autostart_state();
    let daemon_state = match ops.daemon_status() {
        Some(status) if status.pid.is_some() => DaemonRuntimeState::Running,
        Some(_) => DaemonRuntimeState::Stopped,
        None => DaemonRuntimeState::Unknown,
    };
    Ok(SettingsSnapshotDto {
        legacy_migration_pending: config.name.is_some(),
        config: ConfigDto::from(&config),
        config_revision,
        config_path: path.to_string_lossy().into_owned(),
        // A legacy grant belongs in the disk revision, but the UI must request
        // new consent instead of carrying its extensions over to all devices.
        sharing_authorized: sharing_authorized && config.name.is_none(),
        autostart_enabled,
        autostart_supported,
        daemon_running: daemon_state == DaemonRuntimeState::Running,
        daemon_state,
        minimize_to_tray: prefs.minimize_to_tray,
        notifications_enabled: prefs.notifications_enabled,
        tray_available: ops.app_state().tray_available(),
        preferences_version: prefs.version,
        autostart_version: ops.app_state().autostart_version(),
    })
}

fn build_snapshot_with(ops: &impl ConfigOps, prefs: UiPrefs) -> CommandResult<SettingsSnapshotDto> {
    let path = ops.config_path().map_err(CommandError::from)?;
    let _read_lock = ConfigReadLock::acquire(&path).map_err(CommandError::from)?;
    let _lifecycle = ops.app_state().lock_lifecycle();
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
    ops: &impl ConfigOps,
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
    let can_restart = || state.can_launch(stop_gen) && !state.is_login_active();

    let previous_raw = match fs::read_to_string(&path) {
        Ok(raw) => Some(raw),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(CommandError::from(error)),
    };
    let current = crate::startup::read_config(&path)?;
    let update = update.into();
    let fingerprint = ops.account_fingerprint().unwrap_or(None);
    let current_authorized_result = ops.is_authorized(&current);
    // A missing endpoint can look stopped even when an older daemon is still sharing.
    let revoke_requested = match &update {
        ConfigUpdate::Settings(input) => input.revoke_sharing,
        ConfigUpdate::TrayClipboard { target, .. } => !target,
    };
    let current_authorized = fingerprint.is_some()
        && match &update {
            ConfigUpdate::TrayClipboard { target: true, .. } => current_authorized_result?,
            _ => current_authorized_result.unwrap_or(false),
        };
    let actual_revision = desktop_revision(&current, current_authorized, fingerprint)?;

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
        return Err(stale_config());
    }

    // One IPC sample for idempotence, privacy checks and restart policy.
    let status = ops.daemon_status();
    let was_running = status.as_ref().is_some_and(|s| s.pid.is_some());
    let daemon_unknown = status.is_none();
    let (next, mode, restart_daemon) = match update {
        ConfigUpdate::Settings(input) => {
            (input.config.into_config(), input.mode, input.restart_daemon)
        }
        ConfigUpdate::TrayClipboard { target, .. } => {
            let active = tray::is_clipboard_active(status.as_ref(), &current, current_authorized);
            if !tray::clipboard_change_needed(target, !daemon_unknown, active)? {
                return Ok(SaveConfigResultDto {
                    settings: build_snapshot_unlocked(ops, &path, prefs)?,
                    daemon_restarted: false,
                    sharing_shutdown_unconfirmed: false,
                    warning: None,
                });
            }
            // An inactive saved scope may belong to a previous account.
            let mut config = current.clone();
            config.name = None;
            config.clipboard = target;
            if !target || !current_authorized || current.name.is_some() {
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
    // Clearing a device restriction can match a historical all-device grant.
    if current.name.is_some() && mode == SaveMode::SaveOnly && next.clipboard {
        return Err(CommandError::new(
            "consent_required",
            "旧配置仍限制共享设备，请先关闭剪贴板同步，再保存或重新授权",
        ));
    }
    next.validate()?;

    let stops_old_sharing = (revoke_requested && is_sharing_subset(&next, &current))
        || reduces_or_disables_sharing(&current, &next)
        || status
            .as_ref()
            .is_some_and(|st| daemon_has_stale_sharing(st, &next))
        || (daemon_unknown && !next.clipboard);
    if stops_old_sharing || mode != SaveMode::SaveOnly {
        state.invalidate_auto_connect();
    }

    let check_pending_scope = || {
        if !current_authorized && next.clipboard && !matches!(ops.is_authorized(&next), Ok(false)) {
            return Err(CommandError::new(
                "consent_required",
                "无法排除历史共享授权，请先关闭全部共享或重新确认授权",
            ));
        }
        Ok(())
    };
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
        SaveMode::SaveOnly => check_pending_scope()?,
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
            // Keep daemon.lock across both writes and any rollback, even if
            // the IPC endpoint initially reported that the daemon was offline.
            let scope = next.scope()?;
            let guard = ops.stop_daemon().map_err(|error| {
                if is_privacy_shrink {
                    state.record_manual_stop();
                }
                CommandError::new(
                    "daemon_stop_failed",
                    format!("未能确认后台停止，未修改配置与授权：{error}"),
                )
            })?;

            // CLI login/logout can run until stop_daemon acquires daemon.lock.
            // Revalidate consent while the same guard protects both writes.
            if fingerprint.is_none()
                || !matches!(ops.account_fingerprint(), Ok(actual) if actual == fingerprint)
                || (mode == SaveMode::ShrinkConsent
                    && !matches!(ops.is_authorized(&current), Ok(true)))
            {
                state.record_manual_stop();
                return Err(stale_config());
            }

            if let Err(error) = save_next() {
                drop(guard);
                if was_running && !is_privacy_shrink && can_restart() {
                    let _ = ops.start_daemon();
                }
                return Err(CommandError::from(error));
            }

            if let Err(error) = ops.authorize_sharing(scope, &guard) {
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
                drop(guard);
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

            drop(guard);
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
            // Persist a revocation even when the old process is unreachable.
            // In that case report it as unconfirmed and never restart.
            let stopped = stops_old_sharing.then(|| ops.stop_daemon());
            // An account switch during stop can also change which pending
            // scopes would become active on the next launch.
            if stops_old_sharing && next.clipboard {
                if let Some(Err(error)) = stopped {
                    state.record_manual_stop();
                    return Err(CommandError::new(
                        "daemon_stop_failed",
                        format!("无法核验旧共享状态，请重试断开连接：{error}"),
                    ));
                }
                if !matches!(ops.account_fingerprint(), Ok(actual) if actual == fingerprint) {
                    state.record_manual_stop();
                    return Err(stale_config());
                }
                check_pending_scope().inspect_err(|_| {
                    state.record_manual_stop();
                })?;
            }
            if next != current || !revoke_requested {
                save_next()?;
            }
            if let Some(result) = stopped {
                match result {
                    Ok(guard) => {
                        drop(guard);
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
                            "配置已保存，但无法确认旧共享已停止（{error}），请重试断开连接"
                        ));
                    }
                }
            } else if restart_daemon {
                if was_running {
                    match ops.stop_daemon().and_then(|guard| {
                        drop(guard);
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
pub async fn settings_load(app: AppHandle) -> CommandResult<SettingsSnapshotDto> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        build_snapshot_with(state.inner(), state.preferences())
    })
    .await
    .map_err(|_| CommandError::new("internal", "读取配置任务中断"))?
}

#[tauri::command]
pub async fn settings_save(
    app: AppHandle,
    input: SaveConfigInput,
) -> CommandResult<SaveConfigResultDto> {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        save_with_ops(state.inner(), input, state.preferences())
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
    save_with_ops(
        state.inner(),
        ConfigUpdate::TrayClipboard {
            target: enabled,
            expected_revision,
        },
        state.preferences(),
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
pub async fn notifications_enabled_set(
    app: AppHandle,
    enabled: bool,
) -> CommandResult<PreferenceUpdateDto> {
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

fn set_autostart_with(
    state: &AppState,
    change: impl FnOnce() -> io::Result<bool>,
) -> CommandResult<PreferenceUpdateDto> {
    let _lifecycle = state.lock_lifecycle();
    let result = change();
    // Removing one of the two registrations can succeed before the other fails.
    let version = state.record_autostart_change();
    Ok(PreferenceUpdateDto {
        enabled: result?,
        version,
    })
}

#[tauri::command]
pub async fn autostart_set(app: AppHandle, enabled: bool) -> CommandResult<PreferenceUpdateDto> {
    tauri::async_runtime::spawn_blocking(move || {
        set_autostart_with(&app.state::<AppState>(), || autostart::set_enabled(enabled))
    })
    .await
    .map_err(|_| CommandError::new("internal", "更新自启设置任务中断"))?
}

#[tauri::command]
pub async fn window_tray_behavior_set(
    app: AppHandle,
    enabled: bool,
) -> CommandResult<PreferenceUpdateDto> {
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

    const ACCOUNT: Option<[u8; 32]> = Some([1; 32]);

    struct MockState {
        fingerprint: Result<Option<[u8; 32]>, io::ErrorKind>,
        authorize_calls: usize,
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
        on_release: Option<Arc<dyn Fn() + Send + Sync>>,
        on_authorize: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl MockConfigOps {
        fn new(path: PathBuf) -> Self {
            Self {
                path,
                app: Arc::new(AppState::default()),
                state: Arc::new(Mutex::new(MockState {
                    live_clipboard: false,
                    fingerprint: Ok(ACCOUNT),
                    authorize_calls: 0,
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
                on_release: None,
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

    struct MockServiceGuard {
        file: fs::File,
        on_release: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl Drop for MockServiceGuard {
        fn drop(&mut self) {
            if !thread::panicking()
                && let Some(hook) = &self.on_release
            {
                hook();
            }
        }
    }

    impl ConfigOps for MockConfigOps {
        type Guard = MockServiceGuard;

        fn app_state(&self) -> &AppState {
            &self.app
        }

        fn config_path(&self) -> io::Result<PathBuf> {
            Ok(self.path.clone())
        }

        fn account_fingerprint(&self) -> io::Result<Option<[u8; 32]>> {
            self.state.lock().unwrap().fingerprint.map_err(Into::into)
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

        fn authorize_sharing(&self, scope: [u8; 32], guard: &Self::Guard) -> io::Result<()> {
            self.state.lock().unwrap().authorize_calls += 1;
            assert!(guard.file.metadata()?.is_file());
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

        fn stop_daemon(&self) -> io::Result<Self::Guard> {
            let guard = fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.path.with_file_name("daemon.lock"))?;
            guard.try_lock()?;
            if let Some(hook) = &self.on_stop {
                hook();
            }
            let mut state = self.state.lock().unwrap();
            state.stop_calls += 1;
            if let Some(msg) = state.stop_err.clone() {
                return Err(io::Error::other(msg));
            }
            state.daemon_state = DaemonRuntimeState::Stopped;
            Ok(MockServiceGuard {
                file: guard,
                on_release: self.on_release.clone(),
            })
        }

        fn start_daemon(&self) -> io::Result<()> {
            let service = fs::File::open(self.path.with_file_name("daemon.lock"))?;
            service.try_lock()?;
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
    fn partial_autostart_removal_still_advances_the_snapshot_version() {
        let state = AppState::default();
        let mut desktop = true;
        let previous = set_autostart_with(&state, || Ok(desktop)).unwrap();
        let result = set_autostart_with(&state, || {
            desktop = false;
            Err(io::Error::other("legacy removal failed"))
        });
        assert!(!desktop);
        assert_eq!(result.unwrap_err().message, "legacy removal failed");
        assert_eq!(state.autostart_version(), previous.version + 1);
    }

    #[test]
    fn queued_grants_are_bound_to_the_account_even_with_identical_settings() {
        let root = tempfile::tempdir().unwrap();
        let ops = MockConfigOps::new(root.path().join("config.toml"));
        let old = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        ops.state.lock().unwrap().fingerprint = Ok(Some([2; 32]));
        let new = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        assert_ne!(old.config_revision, new.config_revision);
        for update in [
            ConfigUpdate::TrayClipboard {
                target: true,
                expected_revision: Some(old.config_revision.clone()),
            },
            ConfigUpdate::Settings(SaveConfigInput {
                config: ConfigDto {
                    clipboard: true,
                    ..old.config
                },
                expected_revision: old.config_revision,
                mode: SaveMode::ExplicitConsent,
                revoke_sharing: false,
                restart_daemon: true,
            }),
        ] {
            let error = save_with_ops(&ops, update, UiPrefs::default()).unwrap_err();
            assert_eq!(error.code, "stale_config");
        }
        assert_eq!(ops.stop_calls(), 0);
        assert_eq!(ops.state.lock().unwrap().authorize_calls, 0);
    }

    #[test]
    fn consent_rechecks_identity_and_existing_grant_after_stopping() {
        for (mode, change) in [
            (SaveMode::ExplicitConsent, "switch"),
            (SaveMode::ExplicitConsent, "logout"),
            (SaveMode::ExplicitConsent, "unreadable"),
            (SaveMode::ShrinkConsent, "switch"),
            (SaveMode::ShrinkConsent, "logout"),
            (SaveMode::ShrinkConsent, "unreadable"),
            (SaveMode::ShrinkConsent, "revoked"),
            (SaveMode::ShrinkConsent, "vault_error"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("config.toml");
            let mut ops = MockConfigOps::new(path.clone());
            let current = Config {
                clipboard: true,
                images: true,
                ..Config::default()
            };
            current.save(&path).unwrap();
            let original = fs::read(&path).unwrap();
            ops.set_daemon_state(DaemonRuntimeState::Running);
            let grant = Some(current.scope().unwrap());
            ops.set_authorized_scope(grant);
            let snapshot = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
            let vault = ops.state.clone();
            ops.on_stop = Some(Arc::new(move || {
                let mut state = vault.lock().unwrap();
                match change {
                    "switch" => {
                        state.fingerprint = Ok(Some([2; 32]));
                        state.authorized_scope = None;
                    }
                    "logout" => state.fingerprint = Ok(None),
                    "unreadable" => state.fingerprint = Err(io::ErrorKind::PermissionDenied),
                    "revoked" => state.authorized_scope = None,
                    "vault_error" => state.authorization_unavailable = true,
                    _ => unreachable!(),
                }
            }));
            let mut config = snapshot.config;
            if mode == SaveMode::ShrinkConsent {
                config.images = false;
            } else {
                config.long_text = true;
            }
            let error = save_with_ops(
                &ops,
                SaveConfigInput {
                    config,
                    expected_revision: snapshot.config_revision,
                    mode,
                    revoke_sharing: mode == SaveMode::ShrinkConsent,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            )
            .unwrap_err();
            assert_eq!(error.code, "stale_config");
            assert_eq!((ops.stop_calls(), ops.start_calls()), (1, 0));
            assert_eq!(ops.state.lock().unwrap().authorize_calls, 0);
            let expected = if matches!(change, "switch" | "revoked") {
                None
            } else {
                grant
            };
            assert_eq!(ops.authorized_scope(), expected);
            assert_eq!(fs::read(&path).unwrap(), original);
            fs::File::open(path.with_file_name("daemon.lock"))
                .unwrap()
                .try_lock()
                .unwrap();
        }
    }

    #[test]
    fn service_lock_covers_config_consent_and_rollback_until_restart() {
        for (mode, fail) in [
            (SaveMode::SaveOnly, false),
            (SaveMode::ShrinkConsent, false),
            (SaveMode::ShrinkConsent, true),
            (SaveMode::ExplicitConsent, false),
            (SaveMode::ExplicitConsent, true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("config.toml");
            let mut ops = MockConfigOps::new(path.clone());
            let current = Config {
                clipboard: true,
                images: true,
                ..Config::default()
            };
            let next = Config {
                clipboard: mode != SaveMode::SaveOnly,
                long_text: mode == SaveMode::ExplicitConsent,
                ..Config::default()
            };
            current.save(&path).unwrap();
            ops.set_daemon_state(DaemonRuntimeState::Running);
            ops.set_authorized_scope(Some(current.scope().unwrap()));
            if fail {
                ops.set_authorize_err(Some("vault unavailable"));
            }
            let probe = |expected: Config| {
                let path = path.clone();
                move || {
                    assert_eq!(Config::load(&path).unwrap(), expected);
                    thread::scope(|scope| {
                        scope
                            .spawn(|| {
                                let competing =
                                    fs::File::open(path.with_file_name("daemon.lock")).unwrap();
                                assert!(matches!(
                                    competing.try_lock(),
                                    Err(fs::TryLockError::WouldBlock)
                                ));
                            })
                            .join()
                            .unwrap();
                    });
                }
            };
            ops.on_stop = Some(Arc::new(probe(current.clone())));
            ops.on_authorize = Some(Arc::new(probe(next.clone())));
            let expected_config = if fail && mode == SaveMode::ExplicitConsent {
                &current
            } else {
                &next
            };
            let expected_scope = if fail || mode == SaveMode::SaveOnly {
                current.scope()
            } else {
                next.scope()
            }
            .unwrap();
            let check_disk = probe(expected_config.clone());
            let vault = ops.state.clone();
            ops.on_release = Some(Arc::new(move || {
                check_disk();
                assert_eq!(vault.lock().unwrap().authorized_scope, Some(expected_scope));
            }));
            let result = save_with_ops(
                &ops,
                SaveConfigInput {
                    config: ConfigDto::from(&next),
                    expected_revision: desktop_revision(&current, true, ACCOUNT).unwrap(),
                    mode,
                    revoke_sharing: false,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            );
            if fail {
                assert_eq!(result.unwrap_err().code, "authorize_failed");
            } else {
                assert!(result.unwrap().daemon_restarted);
            }
            assert_eq!(
                ops.start_calls(),
                usize::from(!(fail && mode == SaveMode::ShrinkConsent))
            );
            fs::File::open(path.with_file_name("daemon.lock"))
                .unwrap()
                .try_lock()
                .unwrap();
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
                                ConfigReadLock::acquire(&path)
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
                            expected_revision: desktop_revision(&current, true, ACCOUNT).unwrap(),
                            mode: SaveMode::ShrinkConsent,
                            revoke_sharing: false,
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
                            expected_revision: desktop_revision(&Config::default(), false, ACCOUNT)
                                .ok(),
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
                expected_revision: desktop_revision(&off, false, ACCOUNT).unwrap(),
                mode: SaveMode::SaveOnly,
                revoke_sharing: false,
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
    fn explicit_revocations_probe_even_if_disk_and_socket_both_report_off() {
        for tray in [false, true] {
            for busy in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join("config.toml");
                let ops = MockConfigOps::new(path.clone());
                let current = Config::default();
                current.save(&path).unwrap();
                ops.set_daemon_state(DaemonRuntimeState::Stopped);
                if busy {
                    ops.set_stop_err(Some("daemon.lock busy"));
                }
                let update = if tray {
                    ConfigUpdate::TrayClipboard {
                        target: false,
                        expected_revision: None,
                    }
                } else {
                    ConfigUpdate::Settings(SaveConfigInput {
                        config: ConfigDto::from(&current),
                        expected_revision: desktop_revision(&current, false, ACCOUNT).unwrap(),
                        mode: SaveMode::SaveOnly,
                        restart_daemon: true,
                        revoke_sharing: true,
                    })
                };
                let saved = save_with_ops(&ops, update, UiPrefs::default()).unwrap();
                assert_eq!(saved.sharing_shutdown_unconfirmed, busy);
                assert_eq!(saved.warning.is_some(), busy);
                assert_eq!((ops.stop_calls(), ops.start_calls()), (1, 0));
                assert_eq!(Config::load(&path).unwrap(), current);
            }
        }
    }

    #[test]
    fn old_save_input_defaults_to_an_ordinary_save() {
        let input: SaveConfigInput = serde_json::from_value(serde_json::json!({
            "config": ConfigDto::from(&Config::default()),
            "expected_revision": "old",
            "restart_daemon": false
        }))
        .unwrap();
        assert!(!input.revoke_sharing);
    }

    #[test]
    fn false_offline_status_cannot_bypass_stop_when_revoking_or_shrinking() {
        for mode in [SaveMode::SaveOnly, SaveMode::ShrinkConsent] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("config.toml");
            let ops = MockConfigOps::new(path.clone());
            let current = Config {
                clipboard: true,
                images: true,
                ..Config::default()
            };
            current.save(&path).unwrap();
            ops.set_authorized_scope(Some(current.scope().unwrap()));
            ops.set_daemon_state(DaemonRuntimeState::Stopped);
            ops.set_stop_err(Some("daemon.lock busy"));
            let next = Config {
                clipboard: mode == SaveMode::ShrinkConsent,
                ..Config::default()
            };
            let result = save_with_ops(
                &ops,
                SaveConfigInput {
                    config: ConfigDto::from(&next),
                    expected_revision: desktop_revision(&current, true, ACCOUNT).unwrap(),
                    mode,
                    revoke_sharing: false,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            );
            if mode == SaveMode::SaveOnly {
                let result = result.unwrap();
                assert!(result.sharing_shutdown_unconfirmed);
                assert!(!result.daemon_restarted);
                assert_eq!(Config::load(&path).unwrap(), next);
            } else {
                assert_eq!(result.unwrap_err().code, "daemon_stop_failed");
                assert_eq!(Config::load(&path).unwrap(), current);
            }
            assert_eq!(ops.authorized_scope(), Some(current.scope().unwrap()));
            assert_eq!((ops.stop_calls(), ops.start_calls()), (1, 0));
        }
    }

    #[test]
    fn clearing_pending_files_cannot_restore_a_previous_clipboard_and_images_grant() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let ops = MockConfigOps::new(path.clone());
        let old = Config {
            clipboard: true,
            images: true,
            ..Config::default()
        };
        let pending = Config {
            files: Some(root.path().to_owned()),
            ..old.clone()
        };
        pending.save(&path).unwrap();
        ops.set_authorized_scope(Some(old.scope().unwrap()));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        let snapshot = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        assert!(!snapshot.sharing_authorized);
        let save = |config: &Config| {
            save_with_ops(
                &ops,
                SaveConfigInput {
                    config: ConfigDto::from(config),
                    expected_revision: snapshot.config_revision.clone(),
                    mode: SaveMode::SaveOnly,
                    revoke_sharing: true,
                    restart_daemon: true,
                },
                UiPrefs::default(),
            )
        };
        for unavailable in [false, true] {
            ops.state.lock().unwrap().authorization_unavailable = unavailable;
            assert_eq!(save(&old).unwrap_err().code, "consent_required");
            assert_eq!(Config::load(&path).unwrap(), pending);
            assert_eq!((ops.stop_calls(), ops.start_calls()), (0, 0));
        }
        ops.state.lock().unwrap().authorization_unavailable = false;
        let result = save(&Config::default()).unwrap();
        assert!(result.daemon_restarted);
        assert!(!result.settings.sharing_authorized);
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        assert_eq!(ops.state.lock().unwrap().authorize_calls, 0);
    }

    #[test]
    fn pending_scope_is_rechecked_if_consent_changes_during_stop() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let mut ops = MockConfigOps::new(path.clone());
        let pending = Config {
            clipboard: true,
            images: true,
            ..Config::default()
        };
        pending.save(&path).unwrap();
        let next = Config {
            images: false,
            ..pending.clone()
        };
        let vault = ops.state.clone();
        let scope = next.scope().unwrap();
        ops.on_stop = Some(Arc::new(move || {
            vault.lock().unwrap().authorized_scope = Some(scope)
        }));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        let snapshot = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        let error = save_with_ops(
            &ops,
            SaveConfigInput {
                config: ConfigDto::from(&next),
                expected_revision: snapshot.config_revision,
                mode: SaveMode::SaveOnly,
                revoke_sharing: true,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "consent_required");
        assert_eq!(Config::load(&path).unwrap(), pending);
        assert_eq!((ops.stop_calls(), ops.start_calls()), (1, 0));
    }

    #[test]
    fn timeout_only_save_cannot_reactivate_an_old_all_device_grant() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let ops = MockConfigOps::new(path.clone());
        let all = Config {
            clipboard: true,
            ..Config::default()
        };
        ops.set_authorized_scope(Some(all.scope().unwrap()));
        let scoped = Config {
            name: Some("Phone A".into()),
            ..all.clone()
        };
        scoped.save(&path).unwrap();
        ops.set_daemon_state(DaemonRuntimeState::Running);
        let snapshot = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        assert!(snapshot.legacy_migration_pending);
        assert!(!snapshot.sharing_authorized);
        let mut input = SaveConfigInput {
            config: ConfigDto {
                idle_timeout: 300,
                ..snapshot.config
            },
            expected_revision: snapshot.config_revision,
            mode: SaveMode::SaveOnly,
            revoke_sharing: false,
            restart_daemon: true,
        };
        let err = save_with_ops(&ops, input.clone(), UiPrefs::default()).unwrap_err();
        assert_eq!(err.code, "consent_required");
        assert_eq!(Config::load(&path).unwrap(), scoped);
        assert!(!ops.is_authorized(&scoped).unwrap());
        assert_eq!(ops.authorized_scope(), Some(all.scope().unwrap()));
        assert_eq!((ops.stop_calls(), ops.start_calls()), (0, 0));

        input.config.clipboard = false;
        ops.set_daemon_state(DaemonRuntimeState::Unknown);
        let result = save_with_ops(&ops, input, UiPrefs::default()).unwrap();
        assert!(!result.settings.legacy_migration_pending);
        assert!(!result.settings.sharing_authorized);
        assert_eq!(
            Config::load(&path).unwrap(),
            Config {
                idle_timeout: 300,
                ..Config::default()
            }
        );
        assert_eq!((ops.stop_calls(), ops.start_calls()), (1, 0));
    }

    #[test]
    fn removing_a_legacy_device_requires_fresh_consent_even_when_disabling_images() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let current = Config {
            name: Some("Phone A".into()),
            clipboard: true,
            images: true,
            ..Config::default()
        };
        current.save(&path).unwrap();
        let ops = MockConfigOps::new(path.clone());
        ops.set_authorized_scope(Some(current.scope().unwrap()));
        ops.set_daemon_state(DaemonRuntimeState::Running);
        let snapshot = build_snapshot_with(&ops, UiPrefs::default()).unwrap();
        assert!(!snapshot.sharing_authorized);
        assert_eq!(
            snapshot.config_revision,
            desktop_revision(&current, true, ACCOUNT).unwrap()
        );
        let mut config = snapshot.config;
        let next = config.clone().into_config();
        assert!(next.name.is_none());
        assert!(reduces_or_disables_sharing(&current, &next));
        config.images = false;
        let input = SaveConfigInput {
            config,
            expected_revision: snapshot.config_revision,
            mode: SaveMode::ShrinkConsent,
            revoke_sharing: false,
            restart_daemon: true,
        };
        let err = save_with_ops(&ops, input, UiPrefs::default()).unwrap_err();
        assert_eq!(err.code, "consent_required");
        assert_eq!(Config::load(&path).unwrap(), current);
        assert_eq!(ops.authorized_scope(), Some(current.scope().unwrap()));
        assert_eq!(ops.stop_calls(), 0);
    }

    #[test]
    fn tray_offers_only_revocation_for_pending_legacy_sharing() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let current = Config {
            name: Some("Phone A".into()),
            clipboard: true,
            images: true,
            ..Config::default()
        };
        current.save(&path).unwrap();
        let ops = MockConfigOps::new(path.clone());
        let apply = |target| {
            save_with_ops(
                &ops,
                ConfigUpdate::TrayClipboard {
                    target,
                    expected_revision: Some(desktop_revision(&current, false, ACCOUNT).unwrap()),
                },
                UiPrefs::default(),
            )
            .unwrap()
        };
        apply(true);
        assert_eq!(Config::load(&path).unwrap(), current);
        assert_eq!(ops.authorized_scope(), None);
        apply(false);
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        assert_eq!(ops.stop_calls(), 1);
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
        let displayed = desktop_revision(&named, false, ACCOUNT).unwrap();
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
        let off = desktop_revision(&Config::default(), false, ACCOUNT).unwrap();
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
                        expected_revision: Some(
                            desktop_revision(&current, false, ACCOUNT).unwrap(),
                        ),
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
            assert_eq!(ops.stop_calls(), 1);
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
        // A stale "close" click still revokes the saved scope and verifies shutdown.
        apply(false).unwrap();
        assert_eq!(ops.authorized_scope(), None);
        assert_eq!(ops.stop_calls(), 1);
        assert_eq!(Config::load(&path).unwrap(), Config::default());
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
                    idle_timeout: 120,
                    clipboard: true,
                    long_text: false,
                    images: false,
                    files: Some(trailing.to_string_lossy().into_owned()),
                },
                expected_revision: initial.config_revision,
                mode: SaveMode::ExplicitConsent,
                revoke_sharing: false,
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
                revoke_sharing: false,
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
                revoke_sharing: false,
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
                revoke_sharing: false,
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
                    revoke_sharing: false,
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
                    revoke_sharing: false,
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
            on_release: None,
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
                    revoke_sharing: false,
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
                    revoke_sharing: false,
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
                revoke_sharing: false,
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
                revoke_sharing: false,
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
                .contains("无法确认旧共享已停止")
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
                revoke_sharing: false,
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
                revoke_sharing: false,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed", "{err:?}");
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
                revoke_sharing: false,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed", "{err:?}");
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
                revoke_sharing: false,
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
                revoke_sharing: false,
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
                config: snap.config.clone(),
                expected_revision: snap.config_revision.clone(),
                mode: SaveMode::ExplicitConsent,
                revoke_sharing: false,
                restart_daemon: true,
            },
            UiPrefs::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "authorize_failed", "{err:?}");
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
                revoke_sharing: false,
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
