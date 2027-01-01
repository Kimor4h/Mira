//! Mira desktop control bridge built on Tauri v2.
mod autostart;
mod commands;
mod daemon_exe;
mod dto;
mod error;
mod notify;
mod startup;
mod state;
mod tray;

use state::AppState;
use std::{fs::File, io, sync::mpsc, thread, time::Duration};
use tauri::{AppHandle, Manager, RunEvent, WindowEvent};

enum ShutdownOutcome {
    Exit,
    Retry(u64),
    Superseded,
}

fn disconnect_for_exit(
    state: &AppState,
    stop: impl Fn() -> io::Result<()>,
    guard: impl Fn() -> io::Result<File>,
) -> ShutdownOutcome {
    state.cancel_and_wait_login_idle(Duration::from_secs(2));
    for attempt in 0..2 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(100));
        }
        // A successful desktop stop already verified daemon.lock. A lost
        // reply still permits exit when the service lock is actually free.
        if let Err(error) = stop() {
            eprintln!("mira-desktop: disconnect attempt failed: {error}");
            if let Err(err) = guard() {
                eprintln!("mira-desktop: cannot confirm service release: {err}");
                continue;
            }
        }
        return if state.finish_shutdown() {
            ShutdownOutcome::Exit
        } else {
            ShutdownOutcome::Superseded
        };
    }
    if let Some(id) = state.abort_shutdown() {
        ShutdownOutcome::Retry(id)
    } else {
        ShutdownOutcome::Superseded
    }
}

#[tauri::command]
async fn force_exit_desktop(app: AppHandle, expected_failure_id: u64) -> Result<(), &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        if !app
            .state::<AppState>()
            .force_exit_after_failure(expected_failure_id)
        {
            return Err("退出状态已变化，请重新确认连接状态");
        }
        app.exit(0);
        Ok(())
    })
    .await
    .map_err(|_| "退出任务中断")?
}

fn shutdown_and_exit(app: AppHandle) {
    if !app.state::<AppState>().begin_shutdown() {
        return;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        match disconnect_for_exit(
            &state,
            || commands::daemon::stop(&state).map(drop),
            mira::service::guard,
        ) {
            ShutdownOutcome::Exit => app.exit(0),
            ShutdownOutcome::Retry(id) => {
                tray::notify_exit_cancelled(&app, id);
            }
            ShutdownOutcome::Superseded => {}
        }
    });
}

// Exit can bypass ExitRequested on Windows. Wait synchronously with a deadline
// even if a different worker holds lifecycle or the IPC peer never responds.
fn final_cleanup(state: &AppState, timeout: Duration, stop: impl FnOnce() + Send + 'static) {
    if !state.begin_final_cleanup() {
        return;
    }
    let (done, wait) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("mira-final-stop".into())
        .spawn(move || {
            stop();
            let _ = done.send(());
        });
    if worker.is_err() || wait.recv_timeout(timeout).is_err() {
        eprintln!("mira-desktop: final disconnect did not complete before exit");
    }
    state.finish_final_cleanup();
}

fn show_on_launch(
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    tray_available: bool,
) -> bool {
    !tray_available || !args.into_iter().any(|arg| arg.as_ref() == "--minimized")
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
        let has_tray =
            app.state::<AppState>().tray_available() && app.tray_by_id(tray::TRAY_ID).is_some();
        if show_on_launch(args, has_tray) {
            tray::show_main_window(app);
        }
    }));

    builder
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            let state = app.state::<AppState>();
            if let Ok(config_dir) = app.path().app_config_dir() {
                state.init_preferences(config_dir.join("desktop-preferences.json"));
            }
            let tray_created = tray::try_setup(app);
            // Linux confirms the host on the monitor thread. Its first probe
            // restores a minimized launch if the indicator has no host.
            state.set_tray_available(tray_created && !cfg!(target_os = "linux"));
            let monitor = tray::start_monitor(app.handle().clone());
            if monitor.is_err() {
                state.set_tray_available(false);
            }
            if show_on_launch(std::env::args_os().skip(1), tray_created && monitor.is_ok()) {
                tray::show_main_window(app.handle());
            }
            let token = state.begin_auto_connect();
            startup::connect_in_background(app.handle().clone(), token);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                api.prevent_close();
                let _ = window.hide();
                let app = window.app_handle();
                let state = app.state::<AppState>();
                if !(state.minimize_to_tray()
                    && state.tray_available()
                    && app.tray_by_id(tray::TRAY_ID).is_some())
                {
                    shutdown_and_exit(app.clone());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            force_exit_desktop,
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
        .build(tauri::generate_context!())
        .expect("failed to build Mira desktop application")
        .run(|app, event| match event {
            RunEvent::ExitRequested { api, .. }
                if !app.state::<AppState>().is_shutdown_finished() =>
            {
                api.prevent_exit();
                shutdown_and_exit(app.clone());
            }
            RunEvent::Exit => {
                let state = app.state::<AppState>();
                let handle = app.clone();
                final_cleanup(&state, Duration::from_secs(2), move || {
                    let state = handle.state::<AppState>();
                    state.cancel_login();
                    if let Err(error) = commands::daemon::stop(&state) {
                        eprintln!("mira-desktop: final disconnect failed: {error}");
                    }
                });
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn busy_service_aborts_exit_and_allows_a_new_request() {
        let state = AppState::default();
        let attempts = Cell::new(0);
        assert!(state.begin_shutdown());
        let result = disconnect_for_exit(
            &state,
            || {
                attempts.set(attempts.get() + 1);
                Err(io::ErrorKind::TimedOut.into())
            },
            || Err(io::ErrorKind::AlreadyExists.into()),
        );
        assert!(matches!(result, ShutdownOutcome::Retry(1)));
        assert_eq!(attempts.get(), 2);
        assert!(!state.is_shutdown_finished());
        assert!(state.can_launch(state.stop_generation()));
        assert!(state.begin_shutdown());
        let result = disconnect_for_exit(
            &state,
            || Err(io::ErrorKind::TimedOut.into()),
            tempfile::tempfile,
        );
        assert!(matches!(result, ShutdownOutcome::Exit));
        assert!(state.is_shutdown_finished());
        assert!(state.abort_shutdown().is_none());
    }

    #[test]
    fn any_unconfirmed_lock_probe_cancels_exit_even_on_the_last_attempt() {
        use io::ErrorKind::{AlreadyExists, Other, PermissionDenied, TimedOut};
        for failures in [
            [PermissionDenied; 2],
            [Other; 2],
            [AlreadyExists, PermissionDenied],
        ] {
            let state = AppState::default();
            assert!(state.begin_shutdown());
            let probes = Cell::new(0);
            let outcome = disconnect_for_exit(
                &state,
                || Err(TimedOut.into()),
                || {
                    let index = probes.get();
                    probes.set(index + 1);
                    Err(failures[index].into())
                },
            );
            assert_eq!(probes.get(), 2);
            assert!(matches!(outcome, ShutdownOutcome::Retry(1)));
            assert!(!state.is_shutdown_finished());
            assert!(state.begin_shutdown());
        }
    }

    #[test]
    fn successful_ipc_still_waits_for_service_release() {
        let state = AppState::default();
        assert!(state.begin_shutdown());
        let busy = Cell::new(true);
        let result = disconnect_for_exit(
            &state,
            || {
                state
                    .verify_disconnect(Ok(()), || {
                        if busy.replace(false) {
                            Err(io::ErrorKind::AlreadyExists.into())
                        } else {
                            tempfile::tempfile()
                        }
                    })
                    .map(drop)
            },
            || Err(io::ErrorKind::AlreadyExists.into()),
        );
        assert!(matches!(result, ShutdownOutcome::Exit));
        assert!(!busy.get());
        assert!(state.is_shutdown_finished());
    }

    #[test]
    fn final_exit_runs_once_and_cannot_be_rolled_back() {
        for pending in [false, true] {
            let state = AppState::default();
            if pending {
                assert!(state.begin_shutdown());
            }
            let (tx, rx) = mpsc::channel();
            final_cleanup(&state, Duration::from_secs(1), move || tx.send(()).unwrap());
            assert!(rx.try_recv().is_ok());
            assert!(state.is_shutdown_finished());
            assert!(state.abort_shutdown().is_none());
            assert!(!state.begin_final_cleanup());
        }
    }

    #[test]
    fn final_exit_does_not_wait_indefinitely_for_a_blocked_stop() {
        let state = AppState::default();
        let (release, blocked) = mpsc::channel();
        final_cleanup(&state, Duration::ZERO, move || {
            let _ = blocked.recv_timeout(Duration::from_secs(2));
        });
        assert!(state.is_shutdown_finished());
        release.send(()).unwrap();
    }

    #[test]
    fn minimized_launch_preserves_window_only_with_a_tray() {
        for tray in [false, true] {
            assert!(show_on_launch(["mira-desktop"], tray));
            assert_eq!(show_on_launch(["mira-desktop", "--minimized"], tray), !tray);
        }
    }
}
