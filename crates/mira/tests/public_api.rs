use mira::clipboard::{ClipboardSync, Outgoing, validate_folder};
use mira::lyra::daemon::{self, ClipboardMode, ClipboardOptions, Event, Reason};
use mira::lyra::{ConnectionReport, connect};
use mira::{Device, Report, account, discover, watch};
use std::{fs::File, io, path::Path, sync::atomic::AtomicBool, time::Duration};

#[test]
fn automatic_selection_requires_explicit_opt_in() {
    use mira::service::ConnectionTarget;
    assert!(matches!(
        ConnectionTarget::from(None),
        ConnectionTarget::Auto
    ));
    for name in ["", "   ", "\t"] {
        let owned = name.to_owned();
        for target in [
            name.into(),
            (&owned).into(),
            Some(name).into(),
            ConnectionTarget::Named(name),
        ] {
            assert!(matches!(target, ConnectionTarget::Named(value) if value == name));
            daemon::run_controlled_ready(
                target,
                None,
                Duration::from_secs(10),
                true,
                &AtomicBool::new(false),
                || panic!("invalid target acquired the daemon lock"),
                |_| panic!("invalid target started sharing"),
            )
            .unwrap_err();
        }
        let error = connect(name, Duration::ZERO, Duration::ZERO).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[test]
fn public_entry_points_compile_for_downstream_callers() {
    let _: fn() -> io::Result<bool> = account::has_session;
    let _: fn([u8; 32]) -> io::Result<bool> = account::cert::sharing_authorized;
    let _: fn() -> io::Result<()> = account::cert::can_authorize_sharing;
    let _: fn(Duration) -> io::Result<Report> = discover;
    let _: fn(&str, Duration, Duration) -> io::Result<ConnectionReport> = connect;
    let _: fn(&Path) -> io::Result<()> = validate_folder;
    let _: fn() -> io::Result<ClipboardSync> = ClipboardSync::start;
    let _: fn(&mut ClipboardSync) -> io::Result<Option<Outgoing>> = ClipboardSync::poll_for_send;
    let _: fn(&mut ClipboardSync, &str) -> io::Result<bool> = ClipboardSync::receive_remote;
    let _: fn() -> io::Result<File> = daemon::guard;
    let _: fn() -> io::Result<mira::control::Status> = mira::control::status;
    let _: fn(&Path) -> io::Result<mira::control::Status> = mira::control::start_with;
    let _: fn(&Path) -> io::Result<mira::control::Status> = mira::control::restart_with;
    let _: fn() -> io::Result<mira::control::Status> = mira::control::stop;
    let _: fn(&Path) -> io::Result<std::path::PathBuf> = mira::control::resolve_daemon_exe;
    let _: fn(&Path) -> io::Result<bool> = mira::control::autostart::status_for;
    let _: fn(&Path, bool) -> io::Result<()> = mira::control::autostart::configure_for;
    let _: fn(&mira::control::Config) -> io::Result<bool> = mira::control::is_config_authorized;
    let _login_cancelable = |stop: &AtomicBool| -> io::Result<()> {
        account::login_cancelable(None, stop, |_, _| Ok(()))
    };

    // Type-check generic calls without starting discovery, a clipboard worker or a daemon.
    let _calls = |idle: Duration, stop: &AtomicBool| -> io::Result<()> {
        let _: Report = watch(idle, |_: &[Device]| Ok(()))?;
        let emit = |_: Event| Ok(());
        daemon::run("phone", None, idle, false, emit)?;
        daemon::run_controlled("phone", None, idle, ClipboardMode::Long, stop, emit)?;
        let options: ClipboardOptions = ClipboardMode::Short.with_files(None);
        daemon::run_controlled_ready("phone", None, idle, options, stop, || Ok(()), emit)
    };
    let _outgoing = |event: Outgoing| match event {
        Outgoing::Cleared | Outgoing::Unsupported | Outgoing::Unavailable => (),
        Outgoing::Send { text, sequence } => {
            let _: (String, u8) = (text, sequence);
        }
        Outgoing::Image { digest, sequence } => {
            let _: ([u8; 32], u8) = (digest, sequence);
        }
        Outgoing::File {
            name,
            digest,
            sequence,
        } => {
            let _: (String, [u8; 32], u8) = (name, digest, sequence);
        }
    };
}

#[test]
fn image_toggle_preserves_clipboard_permission_and_long_text_mode() {
    for long_text in [false, true] {
        assert!(ClipboardMode::new(false, long_text).with_images(true) == ClipboardMode::Off);
        let text = ClipboardMode::new(true, long_text);
        let images = text.with_images(true);
        assert!(images == ClipboardMode::Images { long_text });
        assert!(images.with_images(false) == text);
    }
}

#[test]
fn retry_json_preserves_reason_and_delay() {
    let event = Event::Retry {
        reason: Reason::IdleTimeout,
        delay_secs: 3,
    };
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        serde_json::json!({
            "event": "retry", "reason": "idle_timeout", "delay_secs": 3
        })
    );
}

#[test]
fn legacy_diagnostic_fields_are_flattened() {
    let issue = daemon::ClipboardIssue {
        direction: "receive",
        stage: "sync",
        reason: "timeout",
    };
    let event = Event::ClipboardFailed { issue };
    assert!(matches!(
        event,
        Event::ClipboardFailed {
            issue: daemon::ClipboardIssue { stage: "sync", .. }
        }
    ));
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        serde_json::json!({
            "event":"clipboard_failed","direction":"receive","stage":"sync","reason":"timeout"
        })
    );
}

#[test]
fn ready_runs_under_lock_and_failure_releases_it() {
    // Change home only in a child process, never in the parallel test runner.
    const CHILD: &str = "MIRA_TEST_ISOLATED_HOME";
    let Some(root) = std::env::var_os(CHILD) else {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ready_runs_under_lock_and_failure_releases_it"])
            .env(CHILD, root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(root.path().join(".mira/daemon.lock").is_file());
        return;
    };
    assert_eq!(std::env::home_dir().unwrap(), Path::new(&root));
    let run = |name: &str, idle| {
        daemon::run_controlled_ready(
            name,
            None,
            idle,
            false,
            &AtomicBool::new(false),
            || {
                assert_eq!(
                    daemon::guard().unwrap_err().kind(),
                    io::ErrorKind::AlreadyExists
                );
                Err(io::Error::other("ready failed"))
            },
            |_| panic!("unexpected event"),
        )
        .unwrap_err()
    };
    for (name, idle) in [
        ("", Duration::from_secs(10)),
        (" ", Duration::from_secs(10)),
        ("mock", Duration::from_millis(9999)),
        ("mock", Duration::from_secs(600) + Duration::from_nanos(1)),
    ] {
        assert_eq!(
            run(name, idle).to_string(),
            "请指定设备广播名称和 10–600 秒的空闲超时"
        );
    }
    assert!(!Path::new(&root).join(".mira").exists());
    for name in ["a\tb".to_owned(), "文".repeat(86)] {
        assert_eq!(
            run(&name, Duration::from_secs(600)).to_string(),
            "ready failed"
        );
        drop(daemon::guard().unwrap());
    }
}
