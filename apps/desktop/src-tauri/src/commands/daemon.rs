//! Background daemon lifecycle commands.
use crate::{
    daemon_exe,
    dto::DaemonSnapshot,
    error::{CommandError, CommandResult},
    state::AppState,
    tray,
};
use mira::control::{self, ConfigReadLock, Status};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

pub(crate) fn status(state: &AppState) -> std::io::Result<Status> {
    let status = control::status()?;
    if status.pid.is_none() {
        state.verify_stopped_status(mira::service::guard)?;
    }
    Ok(status)
}

#[tauri::command]
pub async fn daemon_status(app: AppHandle) -> CommandResult<DaemonSnapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let failure = state.exit_failure_id();
        let status = status(&state)?;
        if status.pid.is_none() && failure.is_some() {
            let _lifecycle = state.lock_lifecycle();
            if state.exit_failure_id() == failure {
                // A missing socket alone cannot resolve an exit warning.
                let _guard = mira::service::guard()?;
                state.clear_exit_failure();
            }
        }
        Ok(DaemonSnapshot::from_parts(
            status,
            daemon_exe::is_available_cached(),
            state.exit_failure_id(),
        ))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台状态查询任务中断"))?
}

/// Used by both the window and the tray. A newer stop supersedes a queued launch.
pub(crate) fn launch(state: &AppState, stop_gen: u64, restart: bool) -> CommandResult<Status> {
    launch_with(
        state,
        stop_gen,
        || crate::startup::connection_lock(state, state),
        || {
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
        },
    )
}

pub(crate) fn launch_with(
    state: &AppState,
    stop_gen: u64,
    prepare: impl FnOnce() -> std::io::Result<ConfigReadLock>,
    connect: impl FnOnce() -> CommandResult<Status>,
) -> CommandResult<Status> {
    if !state.can_launch(stop_gen) {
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
    let _read = prepare()?;
    let _lifecycle = state.lock_lifecycle();
    if !state.can_launch(stop_gen) || state.is_login_active() {
        return Err(CommandError::new(
            "superseded",
            "新的断开或登录操作已取消本次连接",
        ));
    }
    let status = connect()?;
    state.clear_exit_failure();
    Ok(status)
}

pub(crate) fn stop(state: &AppState) -> std::io::Result<Status> {
    let _lifecycle = state.lock_lifecycle();
    drop(stop_under_lifecycle(state)?);
    Ok(Status::stopped())
}

pub(super) fn stop_under_lifecycle(
    state: &AppState,
) -> std::io::Result<mira::service::ServiceGuard> {
    state.confirm_disconnected(control::stop().map(drop), mira::service::acquire_guard)
}

async fn launch_command(app: AppHandle, restart: bool) -> CommandResult<DaemonSnapshot> {
    let state = app.state::<AppState>();
    let stop_gen = state.stop_generation();
    state.invalidate_auto_connect();
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let status = launch(&handle.state::<AppState>(), stop_gen, restart)?;
        Ok(DaemonSnapshot::from_parts(
            status,
            daemon_exe::is_available_cached(),
            handle.state::<AppState>().exit_failure_id(),
        ))
    })
    .await
    .map_err(|_| CommandError::new("internal", "后台连接任务中断"))?;
    // Migration can succeed even if launching the companion then fails.
    let _ = app.emit(tray::STATE_CHANGED_EVENT, ());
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
        Ok(DaemonSnapshot::from_parts(
            status,
            daemon_exe_found,
            handle.state::<AppState>().exit_failure_id(),
        ))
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
    fn successful_reconnect_invalidates_force_exit_while_holding_lifecycle() {
        let state = AppState::default();
        let dir = tempfile::tempdir().unwrap();
        assert!(state.begin_shutdown());
        let id = state.abort_shutdown().unwrap();
        let connecting = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let force = scope.spawn(|| {
                connecting.wait();
                state.force_exit_after_failure(id)
            });
            launch_with(
                &state,
                state.stop_generation(),
                || ConfigReadLock::acquire(&dir.path().join("config.toml")),
                || {
                    connecting.wait();
                    Ok(Status {
                        pid: Some(42),
                        ..Status::stopped()
                    })
                },
            )
            .unwrap();
            assert!(!force.join().unwrap());
        });
        assert_eq!(state.exit_failure_id(), None);
        assert!(!state.force_exit_after_failure(id));
        assert!(state.can_launch(state.stop_generation()));
    }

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
