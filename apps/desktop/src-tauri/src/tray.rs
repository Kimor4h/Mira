//! Dynamic system tray integration and single wakeable monitor for live status & in-app toast feedback.
use crate::{
    commands,
    dto::{SyncActivityDto, SyncActivityEventDto, TrayFeedbackDto},
    error::{CommandError, CommandResult},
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

pub(crate) const TRAY_ID: &str = "mira-tray";
const MONITOR_INTERVAL: Duration = Duration::from_secs(2);

struct TrayControls {
    status_header: MenuItem<Wry>,
    toggle_daemon: MenuItem<Wry>,
    toggle_clipboard: MenuItem<Wry>,
    open_files_dir: MenuItem<Wry>,
    toggle_notifications: MenuItem<Wry>,
    last_visual: Option<TrayVisualState>,
    intent: TrayIntent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrayVisualState {
    tooltip: String,
    header_text: String,
    config_revision: Option<String>,
    status_known: bool,
    daemon_running: bool,
    clipboard_active: bool,
    files_configured: bool,
    notifications_enabled: bool,
}

#[derive(Clone)]
struct TrayIntent {
    config_revision: Option<String>,
    clipboard_target: bool,
    daemon_target: bool,
    status_known: bool,
}

impl TrayIntent {
    fn from_visual(visual: &TrayVisualState) -> Self {
        Self {
            config_revision: visual.config_revision.clone(),
            clipboard_target: !visual.clipboard_active,
            daemon_target: !visual.daemon_running,
            status_known: visual.status_known,
        }
    }

    fn clipboard_action(&self) -> CommandResult<bool> {
        if self.clipboard_target && !self.status_known {
            return Err(CommandError::new(
                "ipc_unknown",
                "连接状态未知，请恢复控制通道后再开启同步",
            ));
        }
        Ok(self.clipboard_target)
    }
}

fn displayed_intent() -> Option<TrayIntent> {
    let controls = TRAY_CONTROLS
        .get()?
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Some(controls.intent.clone())
}

/// The menu fixes the direction. A fresh IPC probe may only veto or skip it.
pub(crate) fn clipboard_change_needed(
    target: bool,
    known: bool,
    active: bool,
) -> CommandResult<bool> {
    if target && !known {
        return Err(CommandError::new(
            "ipc_unknown",
            "连接状态未知，请恢复控制通道后再开启同步",
        ));
    }
    // Closing always verifies the service lock, including a seemingly inactive scope.
    Ok(!target || !active)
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

pub(crate) fn notify_exit_cancelled(app: &AppHandle, id: u64) {
    show_main_window(app);
    let _ = app.emit(
        TRAY_FEEDBACK_EVENT,
        TrayFeedbackDto {
            tone: "error",
            title: "退出已取消".into(),
            detail: "未能确认断开连接，剪贴板可能仍在共享。".into(),
            sharing_shutdown_unconfirmed: false,
            exit_shutdown_unconfirmed: true,
            exit_failure_id: Some(id),
        },
    );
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
            exit_shutdown_unconfirmed: false,
            exit_failure_id: None,
            sharing_shutdown_unconfirmed,
        },
    );
}

fn phase_summary(status: &Status) -> String {
    if status.pid.is_none() {
        return "未连接".into();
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
        Phase::Starting => "正在启动互联".into(),
        Phase::WaitingCredentials => "等待账号凭据就绪".into(),
        Phase::Retry => "等待自动重试".into(),
        Phase::Stopping => "正在断开连接".into(),
        Phase::Stopped => "未连接".into(),
    }
}

/// Aligns tray clipboard active state with HomePanel: active when either the live daemon
/// reports clipboard sharing enabled OR local config has clipboard enabled & authorized
/// (e.g. while daemon is still starting or waiting for credentials).
pub(crate) fn is_clipboard_active(
    status: Option<&Status>,
    config: &Config,
    sharing_authorized: bool,
) -> bool {
    let live = status.is_some_and(|st| st.pid.is_some() && st.clipboard);
    let authorized = config.clipboard && sharing_authorized;
    live || authorized || (config.name.is_some() && config.clipboard)
}

fn compute_visual_state(
    status: Option<&Status>,
    config: &Config,
    sharing_authorized: bool,
    fingerprint: Option<[u8; 32]>,
    notifications_enabled: bool,
) -> TrayVisualState {
    let (daemon_running, summary) = match status {
        Some(st) => (st.pid.is_some(), phase_summary(st)),
        None => (false, "连接状态未知".into()),
    };
    let clipboard_active = is_clipboard_active(status, config, sharing_authorized);

    let authorized = config.clipboard && sharing_authorized;
    let clip_suffix = match status {
        Some(st) if daemon_running && st.clipboard => " · 剪贴板已开",
        Some(_) if daemon_running && authorized => " · 剪贴板待生效",
        Some(_) if authorized => " · 剪贴板已授权",
        None if authorized => " · 剪贴板状态未知",
        _ => "",
    };
    let header_text = format!("{summary}{clip_suffix}");
    let tooltip = format!("Mira · {header_text}");
    let files_configured = config.files.as_deref().is_some_and(|p| p.is_dir());

    TrayVisualState {
        tooltip,
        header_text,
        config_revision: commands::config::desktop_revision(
            config,
            sharing_authorized,
            fingerprint,
        )
        .ok(),
        status_known: status.is_some(),
        daemon_running,
        clipboard_active,
        files_configured,
        notifications_enabled,
    }
}

fn connection_label(running: bool) -> &'static str {
    if running {
        "断开连接"
    } else {
        "立即连接设备"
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
    let clipboard_label = if visual.clipboard_active {
        "关闭剪贴板同步"
    } else {
        "开启剪贴板同步"
    };
    let daemon_updated = controls
        .toggle_daemon
        .set_text(connection_label(visual.daemon_running))
        .is_ok();
    let clipboard_updated = controls.toggle_clipboard.set_text(clipboard_label).is_ok();
    let intent = TrayIntent::from_visual(&visual);
    if daemon_updated {
        controls.intent.daemon_target = intent.daemon_target;
    }
    if clipboard_updated {
        controls.intent.clipboard_target = intent.clipboard_target;
        controls.intent.config_revision = intent.config_revision;
        controls.intent.status_known = intent.status_known;
    }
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
    controls.last_visual = (daemon_updated && clipboard_updated).then_some(visual);
}

/// Wakes the single tray monitor thread so tooltip and menu items update promptly without
/// spawning concurrent refresh threads that could overwrite state out of order.
pub fn refresh_now(_app: &AppHandle) {
    if let Some(tx) = MONITOR_WAKE.get() {
        let _ = tx.try_send(());
    }
}

fn tray_config() -> std::io::Result<(Config, bool, Option<[u8; 32]>)> {
    let path = control::config_path()?;
    let _read = control::ConfigReadLock::acquire(&path)?;
    let config = crate::startup::read_config(&path)?;
    let fingerprint = mira::account::cert::account_fingerprint()?;
    let authorized = fingerprint.is_some() && control::is_config_authorized(&config)?;
    Ok((config, authorized, fingerprint))
}

/// Starts a single wakeable background monitor thread that keeps the dynamic tray synchronized
/// and forwards new daemon sync events to the frontend for in-app Toast feedback.
pub fn start_monitor(app: AppHandle) -> std::io::Result<()> {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    if MONITOR_WAKE.set(tx).is_err() {
        return Ok(());
    }

    thread::Builder::new()
        .name("mira-tray-monitor".into())
        .spawn(move || {
            let mut monitor = notify::ActivityMonitor::default();
            #[cfg(target_os = "linux")]
            let mut first_probe = true;
            loop {
                #[cfg(target_os = "linux")]
                {
                    let available = host_registered() && app.tray_by_id(TRAY_ID).is_some();
                    update_host(
                        &app.state::<AppState>(),
                        available,
                        first_probe,
                        || {
                            let _ = app.emit(STATE_CHANGED_EVENT, ());
                        },
                        || {
                            let handle = app.clone();
                            let _ = app.run_on_main_thread(move || {
                                if handle
                                    .get_webview_window("main")
                                    .is_some_and(|window| !window.is_visible().unwrap_or(false))
                                {
                                    show_main_window(&handle);
                                }
                            });
                        },
                    );
                    first_probe = false;
                }
                let status = commands::daemon::status(&app.state::<AppState>()).ok();
                let snapshot = tray_config();
                let config_known = snapshot.is_ok();
                let (config, sharing_authorized, fingerprint) = snapshot.unwrap_or_default();
                let notifications_enabled = app.state::<AppState>().notifications_enabled();

                let mut visual = compute_visual_state(
                    status.as_ref(),
                    &config,
                    sharing_authorized,
                    fingerprint,
                    notifications_enabled,
                );
                if !config_known {
                    visual.config_revision = None;
                }
                // Publish labels and their click targets together on the menu event thread.
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || apply_visual_state(&handle, visual));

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
        })?;
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn update_host(
    state: &AppState,
    available: bool,
    first_probe: bool,
    notify: impl FnOnce(),
    restore_if_hidden: impl FnOnce(),
) {
    let changed = state.tray_available() != available;
    if changed {
        state.set_tray_available(available);
        notify();
    }
    if !available && (first_probe || changed) {
        restore_if_hidden();
    }
}

#[cfg(target_os = "linux")]
fn host_registered() -> bool {
    use dbus::blocking::{Connection, stdintf::org_freedesktop_dbus::Properties};
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    Connection::new_session()
        .and_then(|bus| {
            bus.with_proxy(
                WATCHER,
                "/StatusNotifierWatcher",
                Duration::from_millis(500),
            )
            .get::<bool>(WATCHER, "IsStatusNotifierHostRegistered")
        })
        .unwrap_or(false)
}

fn try_create_tray(create: impl FnOnce() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(create)).unwrap_or(false)
}

pub(crate) fn try_setup(app: &App) -> bool {
    try_create_tray(|| setup(app).is_ok() && app.tray_by_id(TRAY_ID).is_some())
}

fn setup(app: &App) -> tauri::Result<()> {
    let status_header = MenuItem::with_id(
        app,
        "status_header",
        "Mira · 读取状态中…",
        false,
        None::<&str>,
    )?;
    let show = MenuItem::with_id(app, "show", "显示 Mira 主窗口", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let toggle_clipboard = MenuItem::with_id(
        app,
        "toggle_clipboard",
        "开启剪贴板同步",
        true,
        None::<&str>,
    )?;
    let toggle_daemon = MenuItem::with_id(
        app,
        "toggle_daemon",
        connection_label(false),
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
    let quit = MenuItem::with_id(app, "quit", "退出 Mira", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &status_header,
            &show,
            &sep1,
            &toggle_clipboard,
            &toggle_daemon,
            &open_files_dir,
            &toggle_notifications,
            &sep2,
            &quit,
        ],
    )?;

    let _ = TRAY_CONTROLS.set(Mutex::new(TrayControls {
        status_header,
        toggle_daemon,
        toggle_clipboard,
        open_files_dir,
        toggle_notifications,
        last_visual: None,
        intent: TrayIntent {
            config_revision: None,
            clipboard_target: true,
            daemon_target: true,
            status_known: false,
        },
    }));

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Mira · 小米跨设备互联")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "toggle_daemon" => {
                let Some(intent) = displayed_intent() else {
                    return;
                };
                // A disconnect must reach the stop generation even during a tray
                // consent change. The lifecycle lock serializes the IPC operation.
                let guard = ActionGuard::try_acquire();
                if guard.is_none() && intent.daemon_target {
                    return;
                }
                let state = app.state::<AppState>();
                let stop_gen = state.stop_generation();
                if intent.daemon_target {
                    state.invalidate_auto_connect();
                } else {
                    state.record_manual_stop();
                }
                let handle = app.clone();
                thread::spawn(move || {
                    let _guard = guard;
                    let state = handle.state::<AppState>();
                    let result = if intent.daemon_target {
                        commands::daemon::launch(&state, stop_gen, false)
                    } else {
                        commands::daemon::stop(&state).map_err(CommandError::from)
                    };
                    if let Err(error) = result {
                        emit_tray_feedback(
                            &handle,
                            "error",
                            if intent.daemon_target {
                                "连接设备失败"
                            } else {
                                "断开连接失败"
                            },
                            error.message,
                            false,
                        );
                    }
                    let _ = handle.emit(STATE_CHANGED_EVENT, ());
                    refresh_now(&handle);
                });
            }
            "toggle_clipboard" => {
                let Some(intent) = displayed_intent() else {
                    return;
                };
                let Some(guard) = ActionGuard::try_acquire() else {
                    return;
                };
                let target = intent.clipboard_target;
                let handle = app.clone();
                thread::spawn(move || {
                    let _guard = guard;
                    // The transaction checks the live target again under both locks.
                    let result = intent.clipboard_action().and_then(|enabled| {
                        commands::config::toggle_clipboard_from_tray(
                            &handle,
                            enabled,
                            intent.config_revision,
                        )
                    });
                    match result {
                        Ok(result) => {
                            if result.sharing_shutdown_unconfirmed {
                                emit_tray_feedback(
                                    &handle,
                                    "error",
                                    "共享关闭尚未确认",
                                    result.warning.unwrap_or_else(|| {
                                        "无法确认旧共享已停止，请重试断开连接。".into()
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
                    if let Err(error) = state.toggle_notifications() {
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
            "quit" => crate::shutdown_and_exit(app.clone()),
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
    fn missing_tray_library_falls_back_to_a_visible_window() {
        assert!(!try_create_tray(|| panic!("missing indicator library")));
        assert!(!try_create_tray(|| false));
        assert!(try_create_tray(|| true));
    }

    #[test]
    fn host_loss_notifies_and_restores_hidden_window_once() {
        let state = AppState::default();
        let mut notifications = 0;
        let mut restores = 0;
        for (first, available, expected) in [
            (true, false, (0, 1)),
            (false, true, (1, 1)),
            (false, false, (2, 2)),
            (false, false, (2, 2)),
            (false, true, (3, 2)),
        ] {
            update_host(
                &state,
                available,
                first,
                || notifications += 1,
                || restores += 1,
            );
            assert_eq!(state.tray_available(), available);
            assert_eq!((notifications, restores), expected);
        }
    }

    #[test]
    fn displayed_targets_do_not_flip_when_live_state_changes() {
        let running = Status {
            pid: Some(9),
            clipboard: true,
            ..Status::stopped()
        };
        let config = Config::default();
        let close = TrayIntent::from_visual(&compute_visual_state(
            Some(&running),
            &config,
            false,
            Some([1; 32]),
            true,
        ));
        assert!(!close.daemon_target);
        let target = close.clipboard_action().unwrap();
        assert!(!target);
        assert!(clipboard_change_needed(target, true, false).unwrap());
        assert!(clipboard_change_needed(target, false, false).unwrap());

        let open = TrayIntent::from_visual(&compute_visual_state(
            Some(&Status::stopped()),
            &config,
            false,
            Some([1; 32]),
            true,
        ));
        assert!(open.daemon_target);
        assert_eq!(
            open.config_revision,
            Some(commands::config::desktop_revision(&config, false, Some([1; 32])).unwrap())
        );
        let target = open.clipboard_action().unwrap();
        assert!(target);
        assert!(!clipboard_change_needed(target, true, true).unwrap());
        assert!(clipboard_change_needed(target, false, false).is_err());
    }

    #[test]
    fn unknown_display_allows_only_revocation_even_if_ipc_recovers_before_click() {
        let config = Config {
            clipboard: true,
            ..Config::default()
        };
        let open = TrayIntent::from_visual(&compute_visual_state(
            None,
            &config,
            false,
            Some([1; 32]),
            true,
        ));
        let close = TrayIntent::from_visual(&compute_visual_state(
            None,
            &config,
            true,
            Some([1; 32]),
            true,
        ));
        assert_eq!(
            close.config_revision,
            Some(commands::config::desktop_revision(&config, true, Some([1; 32])).unwrap())
        );
        assert_ne!(open.config_revision, close.config_revision);
        assert!(open.clipboard_action().is_err());
        assert!(!close.clipboard_action().unwrap());
    }

    #[test]
    fn tray_visual_state_reflects_connected_devices_and_clipboard() {
        let mut status = Status::stopped();
        let config = Config::default();
        let stopped = compute_visual_state(Some(&status), &config, false, Some([1; 32]), true);
        assert!(!stopped.daemon_running);
        assert_eq!(connection_label(stopped.daemon_running), "立即连接设备");
        assert_eq!(stopped.header_text, "未连接");
        assert!(!stopped.clipboard_active);

        status.pid = Some(99);
        status.state = Phase::Connected;
        status.connected_devices = 1;
        status.clipboard = true;
        status.devices.push(Device {
            name: Some("Xiaomi 15 Pro".into()),
            device_type: 1,
        });
        let connected = compute_visual_state(Some(&status), &config, false, Some([1; 32]), false);
        assert!(connected.daemon_running);
        assert_eq!(connection_label(connected.daemon_running), "断开连接");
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
        let waiting = compute_visual_state(Some(&status), &config, true, Some([1; 32]), true);
        assert!(waiting.daemon_running);
        assert!(waiting.clipboard_active);
        assert_eq!(waiting.header_text, "等待账号凭据就绪 · 剪贴板待生效");

        let stopped =
            compute_visual_state(Some(&Status::stopped()), &config, true, Some([1; 32]), true);
        assert!(stopped.clipboard_active);
        assert_eq!(stopped.header_text, "未连接 · 剪贴板已授权");

        let unknown = compute_visual_state(None, &config, true, Some([1; 32]), true);
        assert!(unknown.clipboard_active);
        assert_eq!(unknown.header_text, "连接状态未知 · 剪贴板状态未知");

        let unauthorized = compute_visual_state(Some(&status), &config, false, Some([1; 32]), true);
        assert!(!unauthorized.clipboard_active);
        assert_eq!(unauthorized.header_text, "等待账号凭据就绪");
    }
}
