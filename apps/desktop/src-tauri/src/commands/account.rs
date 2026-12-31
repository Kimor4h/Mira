//! Account session, certificate status, serialized cancelable QR login, and logout commands.
use crate::{
    daemon_exe,
    dto::{AccountOverviewDto, LoginProgressEvent, LoginProgressPayload, QrMatrixDto},
    error::{CommandError, CommandResult},
    state::AppState,
    tray,
};
use mira::{
    account::{
        self,
        cert::{self, Action},
    },
    control, service,
};
use qrcode::{Color, QrCode};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};

pub const LOGIN_PROGRESS_EVENT: &str = "mira://login-progress";

fn build_qr_matrix(url: &str, lifetime: Duration) -> io::Result<QrMatrixDto> {
    let code = QrCode::new(url).map_err(|_| io::Error::other("无法生成登录二维码"))?;
    let width = code.width();
    let modules = code
        .into_colors()
        .into_iter()
        .map(|color| u8::from(matches!(color, Color::Dark)))
        .collect();
    Ok(QrMatrixDto {
        width,
        modules,
        expires_in_secs: lifetime.as_secs(),
    })
}

fn emit_if_current(app: &AppHandle, attempt_id: u64, event: LoginProgressEvent) {
    let still_current = app
        .try_state::<AppState>()
        .is_some_and(|state| state.is_current_login(attempt_id));
    if still_current {
        let _ = app.emit(
            LOGIN_PROGRESS_EVENT,
            LoginProgressPayload { attempt_id, event },
        );
    }
}

struct LoginAttemptCleanup {
    app: AppHandle,
    attempt_id: u64,
}

impl Drop for LoginAttemptCleanup {
    fn drop(&mut self) {
        if let Some(state) = self.app.try_state::<AppState>() {
            state.finish_login(self.attempt_id);
        }
    }
}

#[tauri::command]
pub async fn account_overview() -> CommandResult<AccountOverviewDto> {
    tauri::async_runtime::spawn_blocking(|| {
        let status = cert::certificates(Action::Status).map_err(CommandError::from)?;
        Ok(AccountOverviewDto::from(status))
    })
    .await
    .map_err(|_| CommandError::new("internal", "账号状态查询中断"))?
}

#[tauri::command]
pub async fn cert_check() -> CommandResult<AccountOverviewDto> {
    tauri::async_runtime::spawn_blocking(|| {
        let status = cert::certificates(Action::Check).map_err(CommandError::from)?;
        Ok(AccountOverviewDto::from(status))
    })
    .await
    .map_err(|_| CommandError::new("internal", "账号证书核验中断"))?
}

#[tauri::command]
pub async fn cert_enroll(app: AppHandle) -> CommandResult<AccountOverviewDto> {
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
        let state = app.state::<AppState>();
        let _lifecycle = state.lock_lifecycle();
        let _guard = service::guard().map_err(CommandError::from)?;
        let status = cert::certificates(Action::Enroll).map_err(CommandError::from)?;
        Ok(AccountOverviewDto::from(status))
    })
    .await
    .map_err(|_| CommandError::new("internal", "设备证书申请中断"))?
}

#[tauri::command]
pub async fn qr_login_start(app: AppHandle, auto_start_daemon: Option<bool>) -> CommandResult<u64> {
    let state = app.state::<AppState>();
    let request = state.reserve_login_request();
    let stop_gen = state.stop_generation();
    let handle = app.clone();
    let lease = tauri::async_runtime::spawn_blocking(move || {
        handle
            .state::<AppState>()
            .begin_login(request, service::guard)
    })
    .await
    .map_err(|_| CommandError::new("internal", "扫码登录任务中断"))??;
    let attempt_id = lease.attempt_id;
    let cancel = lease.cancel;
    let auto_start = auto_start_daemon.unwrap_or(true);

    emit_if_current(&app, attempt_id, LoginProgressEvent::Requesting);

    let worker_app = app.clone();
    if let Err(error) = thread::Builder::new()
        .name(format!("mira-qr-login-{attempt_id}"))
        .spawn(move || {
            let _cleanup = LoginAttemptCleanup {
                app: worker_app.clone(),
                attempt_id,
            };
            run_login_flow(&worker_app, attempt_id, &cancel, auto_start, stop_gen);
        })
    {
        state.finish_login(attempt_id);
        return Err(CommandError::new(
            "spawn_failed",
            format!("无法启动扫码登录任务：{error}"),
        ));
    }

    Ok(attempt_id)
}

fn run_login_flow(
    app: &AppHandle,
    attempt_id: u64,
    cancel: &AtomicBool,
    auto_start: bool,
    stop_gen: u64,
) {
    let login_result = account::login_cancelable(None, cancel, |url, lifetime| {
        let qr = build_qr_matrix(url, lifetime)?;
        emit_if_current(app, attempt_id, LoginProgressEvent::QrReady { qr });
        Ok(())
    });

    if let Err(error) = login_result {
        if error.kind() == io::ErrorKind::Interrupted || cancel.load(Ordering::Relaxed) {
            emit_if_current(app, attempt_id, LoginProgressEvent::Cancelled);
        } else {
            emit_if_current(
                app,
                attempt_id,
                LoginProgressEvent::Failed {
                    message: error.to_string(),
                },
            );
        }
        return;
    }

    if cancel.load(Ordering::Relaxed) {
        emit_if_current(app, attempt_id, LoginProgressEvent::Cancelled);
        return;
    }

    emit_if_current(app, attempt_id, LoginProgressEvent::Enrolling);
    if let Err(error) = cert::certificates(Action::Enroll) {
        emit_if_current(
            app,
            attempt_id,
            LoginProgressEvent::Failed {
                message: format!("已保存登录会话，但证书申请失败：{error}"),
            },
        );
        return;
    }

    if !auto_start {
        emit_if_current(
            app,
            attempt_id,
            LoginProgressEvent::Completed {
                daemon_started: false,
                warning: None,
            },
        );
        return;
    }

    emit_if_current(app, attempt_id, LoginProgressEvent::StartingDaemon);
    let state = app.state::<AppState>();
    let start = || -> io::Result<()> {
        let _read = control::ConfigReadLock::acquire(&control::config_path()?)?;
        let _lifecycle = state.lock_lifecycle();
        if cancel.load(Ordering::Relaxed)
            || state.stop_generation() != stop_gen
            || !state.release_login_guard_for_daemon(attempt_id)
        {
            return Err(io::Error::other("已取消自动连接"));
        }
        control::start_with(&daemon_exe::resolve()?).map(|_| ())
    };
    match start() {
        Ok(_) => {
            tray::refresh_now(app);
            emit_if_current(
                app,
                attempt_id,
                LoginProgressEvent::Completed {
                    daemon_started: true,
                    warning: None,
                },
            );
        }
        Err(error) => {
            tray::refresh_now(app);
            emit_if_current(
                app,
                attempt_id,
                LoginProgressEvent::Completed {
                    daemon_started: false,
                    warning: Some(format!("账号与证书已就绪，但后台自动启动未成功：{error}")),
                },
            );
        }
    }
}

#[tauri::command]
pub fn qr_login_cancel(state: State<'_, AppState>) -> CommandResult<bool> {
    Ok(state.cancel_login())
}

#[tauri::command]
pub async fn account_logout(app: AppHandle) -> CommandResult<()> {
    app.state::<AppState>().record_manual_stop();
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if !handle
            .state::<AppState>()
            .cancel_and_wait_login_idle(Duration::from_secs(6))
        {
            return Err(CommandError::new(
                "login_busy",
                "扫码登录正在取消并释放网络请求，请稍后再试",
            ));
        }
        let state = handle.state::<AppState>();
        let _lifecycle = state.lock_lifecycle();
        let _ = control::stop();
        let _guard = service::guard().map_err(CommandError::from)?;
        account::logout().map_err(CommandError::from)?;
        control::autostart::disable().map_err(CommandError::from)?;
        Ok(())
    })
    .await
    .map_err(|_| CommandError::new("internal", "退出登录任务中断"))?;
    tray::refresh_now(&app);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_matrix_builds_square_binary_grid_without_exposing_url() {
        let dto = build_qr_matrix(
            "https://account.xiaomi.com/qr?example=1",
            Duration::from_secs(180),
        )
        .unwrap();
        assert!(dto.width >= 21);
        assert_eq!(dto.modules.len(), dto.width * dto.width);
        assert!(dto.modules.iter().all(|&m| m <= 1));
        assert_eq!(dto.expires_in_secs, 180);
    }

    #[test]
    fn login_progress_payload_includes_attempt_id_and_stage() {
        let payload = LoginProgressPayload {
            attempt_id: 7,
            event: LoginProgressEvent::Cancelled,
        };
        let value = serde_json::to_value(payload).unwrap();
        assert_eq!(value["attempt_id"], 7);
        assert_eq!(value["stage"], "cancelled");
    }
}
