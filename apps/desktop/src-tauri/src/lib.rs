//! Mira desktop control bridge built on Tauri v2.
mod commands;
mod daemon_exe;
mod dto;
mod error;
mod notify;
mod startup;
mod state;
mod tray;

use state::AppState;
use tauri::{Manager, WindowEvent};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        tray::show_main_window(app);
    }));

    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            let state = app.state::<AppState>();
            if let Ok(config_dir) = app.path().app_config_dir() {
                state.init_preferences(config_dir.join("desktop-preferences.json"));
            }
            // Do not crash on minimal Linux compositors without a StatusNotifierItem host.
            let tray_available = tray::setup(app).is_ok();
            state.set_tray_available(tray_available);
            tray::start_monitor(app.handle().clone());
            let token = state.begin_auto_connect();
            startup::connect_in_background(app.handle().clone(), token);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                let should_minimize = window
                    .app_handle()
                    .try_state::<AppState>()
                    .is_some_and(|state| state.tray_available() && state.minimize_to_tray());
                if should_minimize && window.app_handle().tray_by_id("mira-tray").is_some() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::daemon::daemon_status,
            commands::daemon::daemon_start,
            commands::daemon::daemon_stop,
            commands::daemon::daemon_restart,
            commands::discovery::discover_devices,
            commands::account::account_overview,
            commands::account::cert_check,
            commands::account::cert_enroll,
            commands::account::qr_login_start,
            commands::account::qr_login_cancel,
            commands::account::account_logout,
            commands::config::settings_load,
            commands::config::settings_save,
            commands::config::autostart_set,
            commands::config::window_tray_behavior_set,
            commands::config::notifications_enabled_set,
            commands::config::open_files_folder,
            commands::doctor::doctor_run,
        ])
        .run(tauri::generate_context!())
        .expect("failed to launch Mira desktop application");
}
