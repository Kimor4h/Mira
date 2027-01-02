use super::{
    client::request,
    config::{Config, ConfigLock, ConfigReadLock},
    ipc::{
        Phase, Status, SyncActivityKind, create_token, endpoint, listen, write_all_with_timeout,
    },
    process::resolve_daemon_exe_in,
    server::{activity_from_event, record_activity, respond, serve_control},
};
use interprocess::local_socket::prelude::*;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use super::ipc::token_path;

#[test]
fn missing_config_and_unnamed_config_default_to_private_auto_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = Config::load(&path).unwrap();
    assert!(config.name.is_none() && !config.clipboard && config.files.is_none());
    assert!(!path.exists());
    config.create(&path).unwrap();
    assert!(Config::load(&path).unwrap().name.is_none());
}

#[test]
fn sharing_scope_tracks_permissions_and_target_but_not_idle_timeout() {
    let mut config: Config = toml::from_str("name='phone'\nclipboard=true").unwrap();
    let before = config.scope().unwrap();
    use sha2::{Digest, Sha256};
    let legacy = serde_json::to_vec(&(
        &config.name,
        config.clipboard,
        config.long_text,
        config.images,
        &config.files,
    ))
    .unwrap();
    let previous: [u8; 32] = Sha256::digest(legacy).into();
    assert_ne!(before, previous);
    config.idle_timeout = 30;
    assert_eq!(before, config.scope().unwrap());
    config.images = true;
    assert_ne!(before, config.scope().unwrap());
    config.images = false;
    config.name = None;
    assert_ne!(before, config.scope().unwrap());

    let rev_a = config.revision(false).unwrap();
    let rev_b = config.revision(true).unwrap();
    assert_ne!(rev_a, rev_b);
    let mut with_plain = config.clone();
    with_plain.files = Some(PathBuf::from("/tmp/shared"));
    let mut with_trailing = config;
    with_trailing.files = Some(PathBuf::from("/tmp/shared "));
    assert_ne!(
        with_plain.revision(true).unwrap(),
        with_trailing.revision(true).unwrap()
    );
}

#[test]
fn config_source_is_preserved_but_not_displayed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "name = 'synthetic-private'\nunknown = true").unwrap();
    let err = Config::load(&path).err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert_eq!(err.to_string(), "config.toml 格式或字段错误");
    assert!(!format!("{err:?}").contains("synthetic-private"));
    assert!(
        std::error::Error::source(&err)
            .unwrap()
            .is::<toml::de::Error>()
    );
}

#[test]
fn legacy_status_defaults_and_current_wire_keys() {
    let legacy = serde_json::json!({"pid": 42, "state": "connected", "clipboard": true});
    let mut status: Status = serde_json::from_value(legacy).unwrap();
    assert!(!status.long_text && !status.images && !status.files);
    status.long_text = true;
    assert_eq!(
        serde_json::to_value(status).unwrap(),
        serde_json::json!({
            "pid": 42, "state": "connected", "clipboard": true,
            "long_text": true, "images": false, "files": false, "connected_devices": 0
        })
    );
}

#[test]
fn sync_activity_ring_buffer_bounds_history_and_maps_events() {
    use crate::service::Event;

    let summary = |event| activity_from_event(event, 1, 0).map(|a| (a.kind, a.bytes));
    assert_eq!(
        summary(&Event::ClipboardReceived { bytes: 512 }),
        Some((SyncActivityKind::TextReceived, Some(512)))
    );
    assert_eq!(
        summary(&Event::ClipboardImageReceived { bytes: 4096 }),
        Some((SyncActivityKind::ImageReceived, Some(4096)))
    );
    assert_eq!(
        summary(&Event::ClipboardFileReceived { bytes: 8192 }),
        Some((SyncActivityKind::FileReceived, Some(8192)))
    );
    assert_eq!(
        summary(&Event::ClipboardInboxFull),
        Some((SyncActivityKind::InboxFull, None))
    );
    assert_eq!(summary(&Event::Searching), None);

    let mut status = Status::stopped();
    for i in 0..12 {
        let event = Event::ClipboardReceived { bytes: i * 10 };
        let activity = activity_from_event(&event, i as u64 + 1, 1_700_000_000 + i as u64).unwrap();
        record_activity(&mut status, activity);
    }
    assert_eq!(status.activities.len(), 8);
    assert_eq!(status.activities.first().unwrap().seq, 5);
    assert_eq!(status.activities.last().unwrap().seq, 12);
}

#[test]
fn only_terminal_offer_failures_publish_sanitized_activity() {
    use crate::service::{ClipboardIssue, Event};
    let issue = ClipboardIssue {
        direction: "send",
        stage: "offer",
        reason: "sync_other_key_context",
    };
    let after_rejection = |terminal| {
        [Event::ClipboardRequestRejected { issue }, terminal]
            .iter()
            .filter_map(|event| activity_from_event(event, 8, 42))
            .collect::<Vec<_>>()
    };
    let success = after_rejection(Event::ClipboardSent { bytes: 9177 });
    assert_eq!(success.len(), 1);
    assert_eq!(success[0].kind, SyncActivityKind::TextSent);

    // Offer timeout carries the first rejection reason via wait_hint.
    let timeout = after_rejection(Event::ClipboardFailed { issue });
    assert_eq!(timeout.len(), 1);
    let json = serde_json::to_value(&timeout[0]).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "seq": 8, "kind": "failed", "unix_secs": 42,
            "direction": "send", "stage": "offer", "reason": "sync_other_key_context"
        })
    );
    assert_eq!(
        serde_json::from_value::<super::SyncActivity>(json).unwrap(),
        timeout[0]
    );
}

#[test]
fn legacy_activity_without_issue_labels_round_trips() {
    let legacy = serde_json::json!({"seq": 1, "kind": "text_sent", "bytes": 48, "unix_secs": 20});
    let activity: super::SyncActivity = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(activity).unwrap(), legacy);
}

fn directory(test: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("mira-{test}-{}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(false).create(&path).unwrap();
    path
}

#[test]
fn config_is_private_by_default_and_never_overwritten_by_create() {
    let dir = directory("config");
    let path = dir.join("config.toml");
    let config: Config = toml::from_str("name = '测试手机'").unwrap();
    assert!(!config.clipboard && !config.long_text && !config.images && config.files.is_none());
    assert_eq!(config.idle_timeout, 120);
    config.create(&path).unwrap();
    assert!(
        config
            .create(&path)
            .unwrap_err()
            .to_string()
            .contains("已存在")
    );
    assert_eq!(Config::load(&path).unwrap().name, config.name);
    for raw in [
        "name = ''",
        "name='private'\nlong_text=true",
        "name='private'\nimages=true",
        "name='private'\nfiles='relative'",
        "name='private'\nclipboard=true\nfiles='relative'",
        "name='private'\nidle_timeout=9",
        "name='private'\nclipbord=true",
    ] {
        fs::write(&path, raw).unwrap();
        assert!(
            !Config::load(&path)
                .err()
                .unwrap()
                .to_string()
                .contains("private")
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn config_save_atomically_replaces_and_preserves_previous_on_invalid_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    let first = Config {
        name: Some("测试手机".into()),
        idle_timeout: 90,
        clipboard: true,
        long_text: false,
        images: false,
        files: None,
    };
    first.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), first);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let invalid = Config {
        clipboard: false,
        long_text: true,
        ..first.clone()
    };
    assert!(invalid.save(&path).is_err());
    assert_eq!(Config::load(&path).unwrap(), first);

    let updated = Config {
        name: None,
        idle_timeout: 180,
        clipboard: true,
        long_text: true,
        images: true,
        files: None,
    };
    updated.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), updated);
}

#[test]
fn config_file_sync_requires_permission_and_an_explicit_directory() {
    let root = tempfile::tempdir().unwrap();
    let mut config: Config = toml::from_str("name='test'").unwrap();
    config.files = Some(root.path().to_owned());
    assert!(config.validate().is_err());
    config.clipboard = true;
    let path = root.path().join("config.toml");
    config.create(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap().files, config.files);
    config.files = Some(path);
    assert!(config.validate().is_err());
}

#[test]
fn local_socket_status_and_stop() {
    let dir = directory("ipc");
    assert_eq!(request(&dir, false).unwrap().state, Phase::Stopped);
    let token = Arc::new(create_token(&dir).unwrap());
    let listener = listen(&dir).unwrap();
    let status = Arc::new(Mutex::new(Status {
        state: Phase::Connected,
        pid: Some(42),
        connected_devices: 2,
        devices: vec![
            crate::Device {
                name: Some("a".repeat(255)),
                device_type: 1,
            },
            crate::Device {
                name: Some("我的平板".into()),
                device_type: 2,
            },
        ],
        sharing_pending: false,
        clipboard: true,
        long_text: true,
        images: true,
        files: true,
        activities: Vec::new(),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let status = status.clone();
        let stop = stop.clone();
        thread::spawn(move || serve_control(listener, status, stop, token))
    };
    let result = request(&dir, false).unwrap();
    assert_eq!(result.state, Phase::Connected);
    assert_eq!(result.pid, Some(42));
    assert_eq!(result.connected_devices, 2);
    assert_eq!(result.devices[1].name.as_deref(), Some("我的平板"));
    assert!(result.long_text && result.images && result.files);
    assert_eq!(request(&dir, true).unwrap().state, Phase::Stopping);
    server.join().unwrap().unwrap();
    assert_eq!(status.lock().unwrap().state, Phase::Stopping);
    assert!(stop.load(Ordering::Relaxed));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stalled_control_client_does_not_block_status() {
    let dir = directory("ipc-concurrent");
    let token = Arc::new(create_token(&dir).unwrap());
    let listener = listen(&dir).unwrap();
    let status = Arc::new(Mutex::new(Status {
        state: Phase::Searching,
        pid: Some(7),
        ..Status::stopped()
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let status = status.clone();
        let stop = stop.clone();
        thread::spawn(move || serve_control(listener, status, stop, token))
    };
    let _stalled = interprocess::local_socket::ConnectOptions::new()
        .name(endpoint(&dir).unwrap())
        .nonblocking_stream(true)
        .connect_sync()
        .unwrap();
    let start = Instant::now();
    assert_eq!(request(&dir, false).unwrap().pid, Some(7));
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(request(&dir, true).unwrap().state, Phase::Stopping);
    server.join().unwrap().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn config_idle_timeout_boundaries_and_name_validation() {
    for (seconds, accepted) in [(9, false), (10, true), (600, true), (601, false)] {
        let config: Config =
            toml::from_str(&format!("name='mock'\nidle_timeout={seconds}")).unwrap();
        assert_eq!(config.validate().is_ok(), accepted);
    }
    let mut config: Config =
        toml::from_str("name=' '\nfiles='private'\nimages=true\nlong_text=true").unwrap();
    for field in ["files", "images", "long_text"] {
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            format!("启用 {field} 需要同时设置 clipboard = true")
        );
        match field {
            "files" => config.files = None,
            "images" => config.images = false,
            _ => config.long_text = false,
        }
    }
    for name in [
        " ".to_owned(),
        "a\tb".to_owned(),
        format!("{}x", "文".repeat(85)),
    ] {
        config.name = Some(name);
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "请检查设备广播名和空闲超时（10–600 秒）"
        );
    }
    config.name = Some("文".repeat(85));
    config.validate().unwrap();
}

#[test]
fn authenticated_stop_survives_client_disconnect_before_reply() {
    let root = tempfile::tempdir().unwrap();
    let listener = listen(root.path()).unwrap();
    let mut client = interprocess::local_socket::ConnectOptions::new()
        .name(endpoint(root.path()).unwrap())
        .connect_sync()
        .unwrap();
    let stream = listener.accept().unwrap();
    let status = Mutex::new(Status {
        state: Phase::Connected,
        pid: Some(42),
        ..Status::stopped()
    });
    let stop = AtomicBool::new(false);
    client
        .write_all(b"{\"command\":\"stop\",\"token\":\"mock\"}\n")
        .unwrap();

    // Hold the reply until the request has been delivered and the peer has closed.
    thread::scope(|scope| {
        let guard = status.lock().unwrap();
        let server = scope.spawn(|| respond(stream, &status, &stop, "mock"));
        // A Windows local socket otherwise defers closing a pipe with pending data.
        #[cfg(windows)]
        {
            let interprocess::local_socket::Stream::NamedPipe(pipe) = &client;
            pipe.inner().flush().unwrap();
        }
        drop(client);
        drop(guard);
        let result = server.join().unwrap();
        assert_eq!(status.lock().unwrap().state, Phase::Stopping);
        assert!(stop.load(Ordering::Relaxed), "reply result: {result:?}");
    });
}

#[test]
fn rejected_control_messages_never_signal_stop() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let listener = listen(dir).unwrap();
    let status = Mutex::new(Status::stopped());
    let stop = AtomicBool::new(false);
    for (message, expected) in [
        (
            "{\"command\":\"stop\",\"token\":\"fake\"}\n".to_owned(),
            "后台控制令牌不匹配",
        ),
        (
            "{\"command\":\"other\",\"token\":\"mock\"}\n".to_owned(),
            "未知控制命令",
        ),
        ("{\n".to_owned(), "后台控制消息无效"),
        (format!("{}\n", "x".repeat(256)), "后台控制消息无效或超时"),
        (
            "{\"command\":\"stop\",\"token\":\"mock\"}".to_owned(),
            "后台控制消息无效或超时",
        ),
    ] {
        let mut client = interprocess::local_socket::ConnectOptions::new()
            .name(endpoint(dir).unwrap())
            .connect_sync()
            .unwrap();
        client.write_all(message.as_bytes()).unwrap();
        let stream = listener.accept().unwrap();
        let error = respond(stream, &status, &stop, "mock").unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert!(!stop.load(Ordering::Relaxed));
        assert_eq!(status.lock().unwrap().state, Phase::Stopped);
    }
}

#[test]
fn resolve_daemon_exe_prefers_self_then_sibling_then_path() {
    let exe_name = if cfg!(windows) { "mira.exe" } else { "mira" };
    let gui_name = if cfg!(windows) {
        "mira-desktop.exe"
    } else {
        "mira-desktop"
    };
    let root = tempfile::tempdir().unwrap();
    let app_dir = root.path().join("app");
    let path_dir = root.path().join("bin");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&path_dir).unwrap();

    let gui_exe = app_dir.join(gui_name);
    fs::write(&gui_exe, b"gui").unwrap();

    // Missing everywhere -> NotFound
    assert_eq!(
        resolve_daemon_exe_in(&gui_exe, None).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );

    // Found in PATH when sibling is absent
    let path_mira = path_dir.join(exe_name);
    fs::write(&path_mira, b"path").unwrap();
    let path_env = std::env::join_paths([&path_dir]).unwrap();
    assert_eq!(
        resolve_daemon_exe_in(&gui_exe, Some(path_env.as_os_str())).unwrap(),
        path_mira
    );

    // Sibling takes precedence over PATH
    let sibling_mira = app_dir.join(exe_name);
    fs::write(&sibling_mira, b"sibling").unwrap();
    assert_eq!(
        resolve_daemon_exe_in(&gui_exe, Some(path_env.as_os_str())).unwrap(),
        sibling_mira
    );

    // Current executable itself when it is already mira
    assert_eq!(
        resolve_daemon_exe_in(&sibling_mira, None).unwrap(),
        sibling_mira
    );
}

#[test]
fn autostart_formats_explicit_daemon_executable_path() {
    #[cfg(windows)]
    {
        let cmd = super::autostart::registry_command(Path::new(r"C:\Mira\mira.exe")).unwrap();
        let text = String::from_utf16(&cmd[..cmd.len() - 1]).unwrap();
        assert_eq!(text, "\"C:\\Mira\\mira.exe\" daemon start");
        let too_long = format!("C:\\{}\\mira.exe", "a".repeat(260));
        assert!(super::autostart::registry_command(Path::new(&too_long)).is_err());
    }
    #[cfg(unix)]
    {
        let entry = super::autostart::desktop_entry(Path::new("/opt/mira/mira")).unwrap();
        assert!(entry.contains("Exec=\"/opt/mira/mira\" daemon start\n"));
        assert!(super::autostart::desktop_entry(Path::new("/opt/mira\n/mira")).is_err());
    }
}

#[cfg(unix)]
#[test]
fn private_control_files_and_socket_reject_writable_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = directory("private-modes");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    let path = dir.join("config.toml");
    let config: Config = toml::from_str("name='mock'").unwrap();
    config.create(&path).unwrap();
    create_token(&dir).unwrap();
    let listener = listen(&dir).unwrap();
    for file in [
        path,
        dir.join("config.lock"),
        token_path(&dir),
        dir.join("control.sock"),
    ] {
        assert_eq!(mode(&file), 0o600);
    }
    drop(listener);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o720)).unwrap();
    assert!(listen(&dir).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn config_lock_serializes_concurrent_writers_and_readers() {
    use std::sync::mpsc;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");

    let lock = ConfigLock::acquire(&path).unwrap();
    let (writer_entered_tx, writer_entered_rx) = mpsc::channel();
    let (writer_done_tx, writer_done_rx) = mpsc::channel();
    let writer_path = path.clone();
    let writer = thread::spawn(move || {
        writer_entered_tx.send(()).unwrap();
        let cfg = Config {
            idle_timeout: 180,
            ..Config::default()
        };
        cfg.save(&writer_path).unwrap();
        writer_done_tx.send(()).unwrap();
    });

    let (reader_entered_tx, reader_entered_rx) = mpsc::channel();
    let (reader_done_tx, reader_done_rx) = mpsc::channel();
    let reader_path = path.clone();
    let reader = thread::spawn(move || {
        reader_entered_tx.send(()).unwrap();
        let _read = ConfigReadLock::acquire(&reader_path).unwrap();
        let loaded = Config::load(&reader_path).unwrap();
        reader_done_tx.send(loaded.idle_timeout).unwrap();
    });

    writer_entered_rx.recv().unwrap();
    reader_entered_rx.recv().unwrap();
    // Neither writer nor reader may proceed while exclusive lock is held.
    assert!(
        writer_done_rx
            .recv_timeout(Duration::from_millis(80))
            .is_err()
    );
    assert!(
        reader_done_rx
            .recv_timeout(Duration::from_millis(80))
            .is_err()
    );

    // Commit a config under the first lock before releasing.
    lock.save(&Config {
        idle_timeout: 90,
        ..Config::default()
    })
    .unwrap();
    drop(lock);

    writer_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let observed_timeout = reader_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(observed_timeout == 90 || observed_timeout == 180);
    assert_eq!(Config::load(&path).unwrap().idle_timeout, 180);

    writer.join().unwrap();
    reader.join().unwrap();
}

#[test]
fn nonblocking_write_handles_would_block_interrupted_partial_and_timeout() {
    struct FlakyWriter {
        step: usize,
        out: Vec<u8>,
    }
    impl Write for FlakyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.step += 1;
            match self.step % 4 {
                1 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                2 => Err(io::Error::from(io::ErrorKind::WouldBlock)),
                3 => {
                    let take = buf.len().min(3);
                    self.out.extend_from_slice(&buf[..take]);
                    Ok(take)
                }
                _ => {
                    let take = buf.len().min(7);
                    self.out.extend_from_slice(&buf[..take]);
                    Ok(take)
                }
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let payload = b"0123456789abcdefghijklmnopqrstuvwxyz\n";
    let mut writer = FlakyWriter {
        step: 0,
        out: Vec::new(),
    };
    write_all_with_timeout(&mut writer, payload, Duration::from_secs(1)).unwrap();
    assert_eq!(writer.out, payload);

    struct AlwaysBlocked;
    impl Write for AlwaysBlocked {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let err =
        write_all_with_timeout(&mut AlwaysBlocked, b"abc", Duration::from_millis(40)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn local_socket_handles_large_status_payload() {
    let dir = directory("ipc-large");
    let token = Arc::new(create_token(&dir).unwrap());
    let listener = listen(&dir).unwrap();
    let devices: Vec<_> = (0..16)
        .map(|i| crate::Device {
            name: Some(format!("device-{i:02}-{}", "x".repeat(200))),
            device_type: if i % 2 == 0 { 1 } else { 2 },
        })
        .collect();
    let status = Arc::new(Mutex::new(Status {
        state: Phase::Connected,
        pid: Some(99),
        connected_devices: devices.len(),
        devices,
        sharing_pending: false,
        clipboard: true,
        long_text: true,
        images: true,
        files: true,
        activities: Vec::new(),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let status = status.clone();
        let stop = stop.clone();
        thread::spawn(move || serve_control(listener, status, stop, token))
    };
    let result = request(&dir, false).unwrap();
    assert_eq!(result.connected_devices, 16);
    assert_eq!(result.devices.len(), 16);
    assert_eq!(result.devices[15].name.as_deref().unwrap().len(), 210);
    assert_eq!(request(&dir, true).unwrap().state, Phase::Stopping);
    server.join().unwrap().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_autostart_status_handles_more_data_and_unsupported_type() {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS,
        ERROR_UNSUPPORTED_TYPE,
    };
    let cmd = super::autostart::registry_command(Path::new(r"C:\Mira\mira.exe")).unwrap();
    assert!(!super::autostart::interpret_status(ERROR_FILE_NOT_FOUND, &[], 0, &cmd).unwrap());
    assert!(!super::autostart::interpret_status(ERROR_MORE_DATA, &[], 600, &cmd).unwrap());
    assert!(!super::autostart::interpret_status(ERROR_UNSUPPORTED_TYPE, &[], 4, &cmd).unwrap());
    assert!(
        super::autostart::interpret_status(ERROR_SUCCESS, &cmd, (cmd.len() * 2) as u32, &cmd)
            .unwrap()
    );
    assert!(
        !super::autostart::interpret_status(ERROR_SUCCESS, &cmd, (cmd.len() * 2 - 1) as u32, &cmd)
            .unwrap()
    );
    assert!(super::autostart::interpret_status(ERROR_ACCESS_DENIED, &[], 0, &cmd).is_err());
}
