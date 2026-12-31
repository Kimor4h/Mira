//! Dynamic system tray integration and single wakeable monitor for live status & in-app toast feedback.
use crate::{
    commands, daemon_exe,
    dto::{SyncActivityDto, SyncActivityEventDto, TrayFeedbackDto},
    notify,
    state::AppState,
};
use mira::control::{self, Config, Phase, Status};
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tauri::{
    App, AppHandle, Emitter, Manager, Wry,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

pub const STATE_CHANGED_EVENT: &str = "mira://state-changed";
pub const SYNC_ACTIVITY_EVENT: &str = "mira://sync-activity";
pub const TRAY_FEEDBACK_EVENT: &str = "mira://tray-feedback";

const TRAY_ID: &str = "mira-tray";
const MONITOR_INTERVAL: Duration = Duration::from_secs(2);

struct TrayControls {
    status_header: MenuItem<Wry>,
    toggle_daemon: MenuItem<Wry>,
    toggle_clipboard: MenuItem<Wry>,
    open_files_dir: MenuItem<Wry>,
    toggle_notifications: MenuItem<Wry>,
    last_visual: Option<TrayVisualState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrayVisualState {
    tooltip: String,
    header_text: String,
    daemon_running: bool,
    clipboard_active: bool,
    files_configured: bool,
    notifications_enabled: bool,
}

static TRAY_CONTROLS: OnceLock<Mutex<TrayControls>> = OnceLock::new();
static MONITOR_WAKE: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
static TRAY_ACTION_BUSY: AtomicBool = AtomicBool::new(false);

struct ActionGuard;

impl ActionGuard {
    fn try_acquire() -> Option<Self> {
        TRAY_ACTION_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        TRAY_ACTION_BUSY.store(false, Ordering::Release);
    }
}

pub(crate) fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn emit_tray_feedback(
    app: &AppHandle,
    tone: &'static str,
    title: impl Into<String>,
    detail: impl Into<String>,
    sharing_shutdown_unconfirmed: bool,
) {
    if sharing_shutdown_unconfirmed {
        show_main_window(app);
    }
    let _ = app.emit(
        TRAY_FEEDBACK_EVENT,
        TrayFeedbackDto {
            tone,
            title: title.into(),
            detail: detail.into(),
            sharing_shutdown_unconfirmed,
        },
    );
}

fn phase_summary(status: &Status) -> String {
    if status.pid.is_none() {
        return "后台未运行".into();
    }
    match status.state {
        Phase::Connected => {
            if status.connected_devices == 1
                && let Some(name) = status
                    .devices
                    .first()
                    .and_then(|d| d.name.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return format!("已连接 · {name}");
            }
            format!("已连接 {} 台设备", status.connected_devices)
        }
        Phase::Searching => "正在搜索设备".into(),
        Phase::Connecting => "正在认证设备".into(),
        Phase::Starting => "后台正在启动".into(),
        Phase::WaitingCredentials => "等待账号凭据就绪".into(),
        Phase::Retry => "等待自动重试".into(),
        Phase::Stopping => "后台正在停止".into(),
        Phase::Stopped => "后台未运行".into(),
    }
}

/// Aligns tray clipboard active state with HomePanel: active when either the live daemon
/// reports clipboard sharing enabled OR local config has clipboard enabled & authorized
/// (e.g. while daemon is still starting or waiting for credentials).
fn is_clipboard_active(status: Option<&Status>, config: &Config, sharing_authorized: bool) -> bool {
    let live = status.is_some_and(|st| st.pid.is_some() && st.clipboard);
    let authorized = config.clipboard && sharing_authorized;
    live || authorized
}

fn compute_visual_state(
    status: Option<&Status>,
    config: &Config,
    sharing_authorized: bool,
    notifications_enabled: bool,
) -> TrayVisualState {
    let (daemon_running, summary) = match status {
        Some(st) => (st.pid.is_some(), phase_summary(st)),
        None => (false, "后台状态未知".into()),
    };
    let clipboard_active = is_clipboard_active(status, config, sharing_authorized);

    let clip_suffix = if clipboard_active {
        " · 剪贴板已开"
    } else {
        ""
    };
    let header_text = format!("{summary}{clip_suffix}");
    let tooltip = format!("Mira · {header_text}");
    let files_configured = config.files.as_deref().is_some_and(|p| p.is_dir());

    TrayVisualState {
        tooltip,
        header_text,
        daemon_running,
        clipboard_active,
        files_configured,
        notifications_enabled,
    }
}

fn apply_visual_state(app: &AppHandle, visual: TrayVisualState) {
    let Some(lock) = TRAY_CONTROLS.get() else {
        return;
    };
    let mut controls = lock.lock().unwrap_or_else(|e| e.into_inner());
    if controls.last_visual.as_ref() == Some(&visual) {
        return;
    }

    let _ = controls.status_header.set_text(&visual.header_text);
    let _ = controls.toggle_daemon.set_text(if visual.daemon_running {
        "停止后台服务"
    } else {
        "启动后台服务"
    });
    let _ = controls
        .toggle_clipboard
        .set_text(if visual.clipboard_active {
            "关闭剪贴板同步"
        } else {
            "开启剪贴板同步"
        });
    let _ = controls.open_files_dir.set_enabled(visual.files_configured);
    let _ = controls
        .toggle_notifications
        .set_text(if visual.notifications_enabled {
            "关闭同步提示"
        } else {
            "开启同步提示"
        });

    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(&visual.tooltip));
    }
    controls.last_visual = Some(visual);
}

/// Wakes the single tray monitor thread so tooltip and menu items update promptly without
/// spawning concurrent refresh threads that could overwrite state out of order.
pub fn refresh_now(_app: &AppHandle) {
    if let Some(tx) = MONITOR_WAKE.get() {
        let _ = tx.try_send(());
    }
}

/// Starts a single wakeable background monitor thread that keeps the dynamic tray synchronized
/// and forwards new daemon sync events to the frontend for in-app Toast feedback.
pub fn start_monitor(app: AppHandle) {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    if MONITOR_WAKE.set(tx).is_err() {
        return;
    }

    let _ = thread::Builder::new()
        .name("mira-tray-monitor".into())
        .spawn(move || {
            let mut monitor = notify::ActivityMonitor::default();
            loop {
                let status = control::status().ok();
                let config = Config::load_default().unwrap_or_default();
                let sharing_authorized = control::is_config_authorized(&config).unwrap_or(false);
                let notifications_enabled = app.state::<AppState>().notifications_enabled();

                let visual = compute_visual_state(
                    status.as_ref(),
                    &config,
                    sharing_authorized,
                    notifications_enabled,
                );
                apply_visual_state(&app, visual);

                if let Some(st) = status.as_ref() {
                    for activity in monitor.observe(st) {
                        let _ = app.emit(
                            SYNC_ACTIVITY_EVENT,
                            SyncActivityEventDto {
                                pid: st.pid,
                                activity: SyncActivityDto::from(activity),
                            },
                        );
                    }
                }

                match rx.recv_timeout(MONITOR_INTERVAL) {
                    Ok(()) => while rx.try_recv().is_ok() {},
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
}

pub fn setup(app: &App) -> tauri::Result<()> {
    let status_header = MenuItem::with_id(
        app,
        "status_header",
        "Mira · 读取状态中…",
        false,
        None::<&str>,
    )?;
    let show = MenuItem::with_id(app, "show", "显示 Mira 主窗口", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let toggle_daemon =
        MenuItem::with_id(app, "toggle_daemon", "启动后台服务", true, None::<&str>)?;
    let toggle_clipboard = MenuItem::with_id(
        app,
        "toggle_clipboard",
        "开启剪贴板同步",
        true,
        None::<&str>,
    )?;
    let open_files_dir = MenuItem::with_id(
        app,
        "open_files_dir",
        "打开文件接收目录",
        false,
        None::<&str>,
    )?;
    let toggle_notifications = MenuItem::with_id(
        app,
        "toggle_notifications",
        "关闭同步提示",
        true,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_ui = MenuItem::with_id(
        app,
        "quit_ui",
        "仅退出控制窗口（后台继续运行）",
        true,
        None::<&str>,
    )?;
    let quit_all = MenuItem::with_id(app, "quit_all", "停止后台并退出", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &status_header,
            &show,
            &sep1,
            &toggle_daemon,
            &toggle_clipboard,
            &open_files_dir,
            &toggle_notifications,
            &sep2,
            &quit_ui,
            &quit_all,
        ],
    )?;

    let _ = TRAY_CONTROLS.set(Mutex::new(TrayControls {
        status_header,
        toggle_daemon,
        toggle_clipboard,
        open_files_dir,
        toggle_notifications,
        last_visual: None,
    }));

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Mira · 小米跨设备互联")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "toggle_daemon" => {
                let Some(guard) = ActionGuard::try_acquire() else {
                    return;
                };
                let handle = app.clone();
                thread::spawn(move || {
                    let _guard = guard;
                    let running = control::status().map(|s| s.pid.is_some()).unwrap_or(false);
                    if running {
                        if let Err(error) = control::stop() {
                            eprintln!("mira-desktop: tray stop_daemon failed: {error}");
                            emit_tray_feedback(
                                &handle,
                                "error",
                                "停止后台服务失败",
                                error.to_string(),
                                false,
                            );
                        }
                    } else if !handle
                        .state::<AppState>()
                        .cancel_and_wait_login_idle(Duration::from_secs(6))
                    {
                        emit_tray_feedback(
                            &handle,
                            "info",
                            "正在退出扫码登录",
                            "扫码登录正在取消并释放网络请求，请稍后再试。",
                            false,
                        );
                    } else {
                        match daemon_exe::resolve().and_then(|exe| control::start_with(&exe)) {
                            Ok(_) => {}
                            Err(error) => {
                                eprintln!("mira-desktop: tray start_daemon failed: {error}");
                                emit_tray_feedback(
                                    &handle,
                                    "error",
                                    "启动后台服务失败",
                                    error.to_string(),
                                    false,
                                );
                            }
                        }
                    }
                    let _ = handle.emit(STATE_CHANGED_EVENT, ());
                    refresh_now(&handle);
                });
            }
            "toggle_clipboard" => {
                let Some(guard) = ActionGuard::try_acquire() else {
                    return;
                };
                let handle = app.clone();
                thread::spawn(move || {
                    let _guard = guard;
                    let status = control::status().ok();
                    let config = Config::load_default().unwrap_or_default();
                    let sharing_authorized =
                        control::is_config_authorized(&config).unwrap_or(false);
                    let current_active =
                        is_clipboard_active(status.as_ref(), &config, sharing_authorized);
                    let target = !current_active;

                    match commands::config::toggle_clipboard_from_tray(&handle, target) {
                        Ok(result) => {
                            if result.sharing_shutdown_unconfirmed {
                                emit_tray_feedback(
                                    &handle,
                                    "error",
                                    "共享关闭尚未确认",
                                    result.warning.unwrap_or_else(|| {
                                        "无法确认旧后台已停止共享，请手动检查后台进程。".into()
                                    }),
                                    true,
                                );
                            } else if let Some(warning) = result.warning {
                                emit_tray_feedback(
                                    &handle,
                                    "info",
                                    "共享配置已更新",
                                    warning,
                                    false,
                                );
                            }
                        }
                        Err(error) => {
                            eprintln!(
                                "mira-desktop: tray toggle_clipboard failed: {}",
                                error.message
                            );
                            emit_tray_feedback(
                                &handle,
                                "error",
                                if target {
                                    "开启剪贴板同步失败"
                                } else {
                                    "关闭剪贴板同步失败"
                                },
                                error.message,
                                false,
                            );
                        }
                    }
                    let _ = handle.emit(STATE_CHANGED_EVENT, ());
                    refresh_now(&handle);
                });
            }
            "open_files_dir" => {
                let handle = app.clone();
                thread::spawn(move || {
                    if let Err(error) = commands::config::open_configured_files_folder() {
                        eprintln!(
                            "mira-desktop: tray open_files_dir failed: {}",
                            error.message
                        );
                        emit_tray_feedback(
                            &handle,
                            "error",
                            "无法打开接收目录",
                            error.message,
                            false,
                        );
                    }
                });
            }
            "toggle_notifications" => {
                let Some(guard) = ActionGuard::try_acquire() else {
                    return;
                };
                let handle = app.clone();
                thread::spawn(move || {
                    let _guard = guard;
                    let state = handle.state::<AppState>();
                    let next = !state.notifications_enabled();
                    if let Err(error) = state.set_notifications_enabled(next) {
                        eprintln!("mira-desktop: tray toggle_notifications failed: {error}");
                        emit_tray_feedback(
                            &handle,
                            "error",
                            "更新同步提示设置失败",
                            error.to_string(),
                            false,
                        );
                    }
                    let _ = handle.emit(STATE_CHANGED_EVENT, ());
                    refresh_now(&handle);
                });
            }
            "quit_ui" => {
                app.exit(0);
            }
            "quit_all" => {
                let handle = app.clone();
                thread::spawn(move || {
                    let _ = handle
                        .state::<AppState>()
                        .cancel_and_wait_login_idle(Duration::from_secs(2));
                    if let Err(error) = control::stop() {
                        eprintln!("mira-desktop: failed to stop daemon during quit_all: {error}");
                    }
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mira::Device;

    #[test]
    fn tray_visual_state_reflects_connected_devices_and_clipboard() {
        let mut status = Status::stopped();
        let config = Config::default();
        let stopped = compute_visual_state(Some(&status), &config, false, true);
        assert!(!stopped.daemon_running);
        assert_eq!(stopped.header_text, "后台未运行");
        assert!(!stopped.clipboard_active);

        status.pid = Some(99);
        status.state = Phase::Connected;
        status.connected_devices = 1;
        status.clipboard = true;
        status.devices.push(Device {
            name: Some("Xiaomi 15 Pro".into()),
            device_type: 1,
        });
        let connected = compute_visual_state(Some(&status), &config, false, false);
        assert!(connected.daemon_running);
        assert!(connected.clipboard_active);
        assert!(!connected.notifications_enabled);
        assert_eq!(connected.header_text, "已连接 · Xiaomi 15 Pro · 剪贴板已开");
        assert_eq!(
            connected.tooltip,
            "Mira · 已连接 · Xiaomi 15 Pro · 剪贴板已开"
        );
    }

    #[test]
    fn tray_treats_authorized_clipboard_as_active_while_waiting_credentials() {
        let status = Status {
            pid: Some(42),
            state: Phase::WaitingCredentials,
            clipboard: false,
            ..Status::stopped()
        };
        let config = Config {
            clipboard: true,
            ..Config::default()
        };
        let waiting = compute_visual_state(Some(&status), &config, true, true);
        assert!(waiting.daemon_running);
        assert!(waiting.clipboard_active);
        assert_eq!(waiting.header_text, "等待账号凭据就绪 · 剪贴板已开");

        let unauthorized = compute_visual_state(Some(&status), &config, false, true);
        assert!(!unauthorized.clipboard_active);
    }
}
