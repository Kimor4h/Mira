//! Background daemon lifecycle commands.
use crate::{
    daemon_exe,
    dto::DaemonSnapshot,
    error::{CommandError, CommandResult},
    state::AppState,
};
use mira::control::{self, Config, Status};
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

#[tauri::command]
pub async fn daemon_start(app: AppHandle) -> CommandResult<DaemonSnapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        if !app
            .state::<AppState>()
            .cancel_and_wait_login_idle(Duration::from_secs(6))
        {
            return Err(CommandError::new(
                "login_busy",
                "扫码登录正在取消并释放网络请求，请稍后再试",
            ));
        }
        let exe = daemon_exe::resolve().map_err(CommandError::from)?;
        let status = control::start_with(&exe).map_err(CommandError::from)?;
        Ok(snapshot_from(status, true))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台启动任务中断"))?
}

#[tauri::command]
pub async fn daemon_stop() -> CommandResult<DaemonSnapshot> {
    tauri::async_runtime::spawn_blocking(|| {
        let status = control::stop().map_err(CommandError::from)?;
        let daemon_exe_found = daemon_exe::is_available_cached();
        Ok(snapshot_from(status, daemon_exe_found))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台停止任务中断"))?
}

#[tauri::command]
pub async fn daemon_restart() -> CommandResult<DaemonSnapshot> {
    tauri::async_runtime::spawn_blocking(|| {
        let exe = daemon_exe::resolve().map_err(CommandError::from)?;
        let status = control::restart_with(&exe).map_err(CommandError::from)?;
        Ok(snapshot_from(status, true))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台重启任务中断"))?
}
