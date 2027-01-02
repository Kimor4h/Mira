use super::{
    config::Config,
    ipc::{
        ControlRequest, Phase, Status, SyncActivity, SyncActivityKind, create_token, listen,
        read_line, write_all_nonblocking,
    },
};
use crate::service::{self, Event};
use interprocess::local_socket::{Stream, prelude::*};
use std::{
    io::{self, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

const MAX_ACTIVITIES: usize = 8;

pub(super) fn activity_from_event(event: &Event, seq: u64, unix_secs: u64) -> Option<SyncActivity> {
    let mut issue = None;
    let (kind, bytes) = match event {
        Event::ClipboardSent { bytes } => (SyncActivityKind::TextSent, Some(*bytes)),
        Event::ClipboardReceived { bytes } => (SyncActivityKind::TextReceived, Some(*bytes)),
        Event::ClipboardImageSent { bytes } => (SyncActivityKind::ImageSent, Some(*bytes)),
        Event::ClipboardImageReceived { bytes } => (SyncActivityKind::ImageReceived, Some(*bytes)),
        Event::ClipboardFileSent { bytes } => (SyncActivityKind::FileSent, Some(*bytes)),
        Event::ClipboardFileReceived { bytes } => (SyncActivityKind::FileReceived, Some(*bytes)),
        Event::ClipboardInboxFull => (SyncActivityKind::InboxFull, None),
        Event::ClipboardUnsupported => (SyncActivityKind::Unsupported, None),
        Event::ClipboardFailed { issue: labels }
        | Event::ClipboardRequestRejected { issue: labels } => {
            issue = Some(labels);
            (SyncActivityKind::Failed, None)
        }
        _ => return None,
    };
    // ClipboardIssue contains only locally defined &'static str labels.
    Some(SyncActivity {
        seq,
        kind,
        bytes,
        unix_secs,
        direction: issue.map(|i| i.direction.to_owned()),
        stage: issue.map(|i| i.stage.to_owned()),
        reason: issue.map(|i| i.reason.to_owned()),
    })
}

pub(super) fn record_activity(status: &mut Status, activity: SyncActivity) {
    status.activities.push(activity);
    if status.activities.len() > MAX_ACTIVITIES {
        let excess = status.activities.len() - MAX_ACTIVITIES;
        status.activities.drain(..excess);
    }
}

pub(super) fn respond(
    mut stream: Stream,
    status: &Mutex<Status>,
    stop: &AtomicBool,
    token: &str,
) -> io::Result<()> {
    let command = read_line::<256>(&mut stream)?;
    let request: ControlRequest =
        serde_json::from_slice(&command).map_err(|_| io::Error::other("后台控制消息无效"))?;
    if !bool::from(request.token.as_bytes().ct_eq(token.as_bytes())) {
        return Err(io::Error::other("后台控制令牌不匹配"));
    }
    let stopping = match request.command.as_str() {
        "status" => false,
        "stop" => true,
        _ => return Err(io::Error::other("未知控制命令")),
    };
    let reply = if stopping {
        let mut status = status.lock().unwrap();
        status.state = Phase::Stopping;
        status.clone()
    } else {
        status.lock().unwrap().clone()
    };
    let result = send_reply(&mut stream, &reply, stopping);
    // Attempt the reply before shutdown. A failed reply still commits the stop.
    if stopping {
        stop.store(true, Ordering::Relaxed);
    }
    result
}

fn send_reply(stream: &mut Stream, reply: &Status, stopping: bool) -> io::Result<()> {
    let payload = format!("{}\n", serde_json::to_string(reply)?);
    write_all_nonblocking(stream, payload.as_bytes())?;
    if stopping {
        stream.flush()?;
    }
    Ok(())
}

pub(super) fn serve_control(
    listener: LocalSocketListener,
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    token: Arc<String>,
) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match listener.accept() {
            Ok(stream) => {
                if active.load(Ordering::Relaxed) >= 8 {
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let status = status.clone();
                let stop = stop.clone();
                let token = token.clone();
                let counter = active.clone();
                let spawned = thread::Builder::new()
                    .name("mira-control-client".into())
                    .spawn(move || {
                        let _ = respond(stream, &status, &stop, token.as_str());
                        counter.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(io::Error::other("后台控制服务停止")),
        }
    }
}

// Called with daemon.lock held. The launcher can still own config.lock while
// waiting for the control endpoint, so only read the atomically replaced file.
fn ready_with_config(
    path: &Path,
    expected: &Config,
    bind: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if Config::load(path)? != *expected {
        return Err(io::Error::other("启动期间配置已变更，请重试"));
    }
    bind()
}

pub(super) fn serve(config: Config, dir: &Path) -> io::Result<()> {
    let path = super::config_path()?;
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(Mutex::new(Status {
        pid: Some(std::process::id()),
        state: Phase::Starting,
        connected_devices: 0,
        devices: Vec::new(),
        sharing_pending: false,
        clipboard: false,
        long_text: false,
        images: false,
        files: false,
        activities: Vec::new(),
    }));
    let mut next_activity_seq: u64 = 0;
    let options = config.clipboard_options()?;
    let files = config.files.is_some();
    let ready_dir = dir.to_path_buf();
    let ready_status = status.clone();
    let ready_stop = stop.clone();
    service::run_controlled_ready(
        config.name.as_deref(),
        None,
        Duration::from_secs(config.idle_timeout),
        options,
        &stop,
        || {
            ready_with_config(&path, &config, move || {
                let token = Arc::new(create_token(&ready_dir)?);
                let listener = listen(&ready_dir)?;
                thread::Builder::new()
                    .name("mira-control".into())
                    .spawn(move || {
                        if serve_control(listener, ready_status, ready_stop.clone(), token).is_err()
                        {
                            ready_stop.store(true, Ordering::Relaxed);
                        }
                    })?;
                Ok(())
            })
        },
        |event| {
            if let Event::Online { devices } = event {
                let mut current = status.lock().unwrap();
                current.connected_devices = devices.len();
                current.devices = devices;
                if !current.devices.is_empty() {
                    current.state = Phase::Connected;
                }
                return Ok(());
            }
            if let Event::Sharing { enabled } = event {
                let mut current = status.lock().unwrap();
                current.sharing_pending = !enabled;
                current.clipboard = enabled;
                current.long_text = enabled && config.long_text;
                current.images = enabled && config.images;
                current.files = enabled && files;
                return Ok(());
            }
            let unix_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            if let Some(activity) =
                activity_from_event(&event, next_activity_seq.saturating_add(1), unix_secs)
            {
                next_activity_seq = activity.seq;
                record_activity(&mut status.lock().unwrap(), activity);
                return Ok(());
            }
            let state = match event {
                Event::Searching => Phase::Searching,
                Event::Connecting => Phase::Connecting,
                Event::Connected | Event::Connections { .. } => Phase::Connected,
                Event::PreparingCredentials
                | Event::Retry {
                    reason: service::Reason::Credentials,
                    ..
                } => Phase::WaitingCredentials,
                Event::Retry { .. } => Phase::Retry,
                Event::Stopped => Phase::Stopped,
                _ => return Ok(()),
            };
            let mut current = status.lock().unwrap();
            current.connected_devices = match event {
                Event::Connected => 1,
                Event::Connections { count } => count,
                _ => 0,
            };
            if current.connected_devices == 0 {
                current.devices.clear();
            }
            current.state = state;
            Ok(())
        },
    )
}

#[test]
fn migration_between_initial_read_and_service_lock_prevents_binding() {
    use std::{fs::File, sync::Barrier};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let service_path = root.path().join("daemon.lock");
    Config {
        name: Some("Phone A".into()),
        clipboard: true,
        ..Config::default()
    }
    .save(&path)
    .unwrap();
    let preloaded = Barrier::new(2);
    let lock = super::ConfigLock::acquire(&path).unwrap();
    let service = File::create(&service_path).unwrap();
    service.lock().unwrap();
    thread::scope(|scope| {
        let child = scope.spawn(|| {
            let initial = Config::load(&path).unwrap();
            preloaded.wait();
            let guard = File::open(&service_path).unwrap();
            guard.lock().unwrap();
            ready_with_config(&path, &initial, || {
                panic!("bound endpoint for stale config")
            })
        });
        preloaded.wait();
        lock.save(&Config::default()).unwrap();
        drop(service);
        let error = child.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "启动期间配置已变更，请重试");
    });
    ready_with_config(&path, &Config::default(), || Ok(())).unwrap();
}
