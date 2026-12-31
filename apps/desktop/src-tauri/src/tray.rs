//! System tray integration for quick access without interrupting background connectivity.
use crate::{daemon_exe, state::AppState};
use mira::control;
use std::{thread, time::Duration};
use tauri::{
    App, AppHandle, Manager,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

pub(crate) fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn setup(app: &App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示 Mira 主窗口", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let start_daemon = MenuItem::with_id(app, "start_daemon", "启动后台服务", true, None::<&str>)?;
    let stop_daemon = MenuItem::with_id(app, "stop_daemon", "停止后台服务", true, None::<&str>)?;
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
            &show,
            &sep1,
            &start_daemon,
            &stop_daemon,
            &sep2,
            &quit_ui,
            &quit_all,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("mira-tray")
        .menu(&menu)
        .tooltip("Mira · 小米跨设备互联")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "start_daemon" => {
                let handle = app.clone();
                thread::spawn(move || {
                    if !handle
                        .state::<AppState>()
                        .cancel_and_wait_login_idle(Duration::from_secs(6))
                    {
                        eprintln!(
                            "mira-desktop: skipped tray start_daemon while QR login is still winding down"
                        );
                        return;
                    }
                    if let Ok(exe) = daemon_exe::resolve()
                        && let Err(error) = control::start_with(&exe)
                    {
                        eprintln!("mira-desktop: tray start_daemon failed: {error}");
                    }
                });
            }
            "stop_daemon" => {
                thread::spawn(|| {
                    if let Err(error) = control::stop() {
                        eprintln!("mira-desktop: tray stop_daemon failed: {error}");
                    }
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
