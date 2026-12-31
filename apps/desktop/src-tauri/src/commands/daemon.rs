//! Background daemon lifecycle commands.
use crate::{
    daemon_exe,
    dto::DaemonSnapshot,
    error::{CommandError, CommandResult},
    state::AppState,
    tray,
};
use mira::control::{self, Config, ConfigReadLock, Status};
use std::time::Duration;
use tauri::{AppHandle, Manager};

fn snapshot_from(status: Status, daemon_exe_found: bool) -> DaemonSnapshot {
    let config = Config::load_default().unwrap_or_default();
    DaemonSnapshot::from_parts(status, daemon_exe_found, &config)
}

#[tauri::command]
pub async fn daemon_status() -> CommandResult<DaemonSnapshot> {
    tauri::async_runtime::spawn_blocking(|| {
        let status = control::status().map_err(CommandError::from)?;
        let daemon_exe_found = daemon_exe::is_available_cached();
        Ok(snapshot_from(status, daemon_exe_found))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台状态查询任务中断"))?
}

/// Used by both the window and the tray. A newer stop supersedes a queued launch.
pub(crate) fn launch(state: &AppState, stop_gen: u64, restart: bool) -> CommandResult<Status> {
    launch_with(state, stop_gen, control::config_path, || {
        if !restart {
            let status = control::status()?;
            if status.pid.is_some() {
                return Ok(status);
            }
        }
        let exe = daemon_exe::resolve()?;
        if restart {
            Ok(control::restart_with(&exe)?)
        } else {
            Ok(control::start_with(&exe)?)
        }
    })
}

pub(crate) fn launch_with(
    state: &AppState,
    stop_gen: u64,
    config_path: impl FnOnce() -> std::io::Result<std::path::PathBuf>,
    connect: impl FnOnce() -> CommandResult<Status>,
) -> CommandResult<Status> {
    if state.stop_generation() != stop_gen {
        return Err(CommandError::new(
            "superseded",
            "新的断开或登录操作已取消本次连接",
        ));
    }
    if !state.cancel_and_wait_login_idle(Duration::from_secs(6)) {
        return Err(CommandError::new(
            "login_busy",
            "扫码登录正在取消并释放网络请求，请稍后再试",
        ));
    }
    let _read = ConfigReadLock::acquire(&config_path()?)?;
    let _lifecycle = state.lock_lifecycle();
    if state.stop_generation() != stop_gen || state.is_login_active() {
        return Err(CommandError::new(
            "superseded",
            "新的断开或登录操作已取消本次连接",
        ));
    }
    connect()
}

pub(crate) fn stop(state: &AppState) -> std::io::Result<Status> {
    let _lifecycle = state.lock_lifecycle();
    control::stop()
}

async fn launch_command(app: AppHandle, restart: bool) -> CommandResult<DaemonSnapshot> {
    let state = app.state::<AppState>();
    let stop_gen = state.stop_generation();
    state.invalidate_auto_connect();
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let status = launch(&handle.state::<AppState>(), stop_gen, restart)?;
        Ok(snapshot_from(status, daemon_exe::is_available_cached()))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台连接任务中断"))?;
    tray::refresh_now(&app);
    result
}

#[tauri::command]
pub async fn daemon_start(app: AppHandle) -> CommandResult<DaemonSnapshot> {
    launch_command(app, false).await
}

#[tauri::command]
pub async fn daemon_stop(app: AppHandle) -> CommandResult<DaemonSnapshot> {
    app.state::<AppState>().record_manual_stop();
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let status = stop(&handle.state::<AppState>())?;
        let daemon_exe_found = daemon_exe::is_available_cached();
        Ok(snapshot_from(status, daemon_exe_found))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台停止任务中断"))?;
    if result.is_ok() {
        tray::refresh_now(&app);
    }
    result
}

#[tauri::command]
pub async fn daemon_restart(app: AppHandle) -> CommandResult<DaemonSnapshot> {
    launch_command(app, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superseded_launch_leaves_newer_login_request_valid() {
        let state = AppState::default();
        let old_gen = state.stop_generation();
        state.record_manual_stop();
        let request = state.reserve_login_request();
        let err = launch_with(
            &state,
            old_gen,
            || panic!("obsolete launch reached config lock"),
            || panic!("obsolete launch reached daemon"),
        )
        .unwrap_err();
        assert_eq!(err.code, "superseded");
        let lease = state.begin_login(request, tempfile::tempfile).unwrap();
        state.finish_login(lease.attempt_id);
    }
}
