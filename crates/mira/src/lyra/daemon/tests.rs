use super::*;

fn endpoint(address: &str) -> Endpoint {
    Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: Some("test".into()),
        addr: address.parse().unwrap(),
        kind: crate::discovery::PeerKind(1),
    }
}

#[test]
fn image_permission_is_reversible_and_requires_clipboard() {
    assert!(ClipboardMode::Off.with_images(true) == ClipboardMode::Off);
    for mode in [ClipboardMode::Short, ClipboardMode::Long] {
        let enabled = mode.with_images(true);
        assert!(matches!(enabled, ClipboardMode::Images { .. }));
        assert!(enabled.with_images(false) == mode);
    }
}

#[test]
fn clipboard_events_serialize_lengths_without_content() {
    assert_eq!(
        serde_json::to_string(&Event::ClipboardInboxFull).unwrap(),
        r#"{"event":"clipboard_inbox_full"}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardFileSent { bytes: 65 }).unwrap(),
        r#"{"event":"clipboard_file_sent","bytes":65}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardFileReceived { bytes: 65 }).unwrap(),
        r#"{"event":"clipboard_file_received","bytes":65}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardImageSent { bytes: 1024 }).unwrap(),
        r#"{"event":"clipboard_image_sent","bytes":1024}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardImageReceived { bytes: 1024 }).unwrap(),
        r#"{"event":"clipboard_image_received","bytes":1024}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardOffered { bytes: 4096 }).unwrap(),
        r#"{"event":"clipboard_offered","bytes":4096}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardFetching).unwrap(),
        r#"{"event":"clipboard_fetching"}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardExpired).unwrap(),
        r#"{"event":"clipboard_expired"}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardSent { bytes: 12 }).unwrap(),
        r#"{"event":"clipboard_sent","bytes":12}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardReceived { bytes: 8 }).unwrap(),
        r#"{"event":"clipboard_received","bytes":8}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardUnsupported).unwrap(),
        r#"{"event":"clipboard_unsupported"}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardRequestRejected {
            issue: ClipboardIssue {
                direction: "send",
                stage: "offer",
                reason: "sync_credential_auth"
            }
        })
        .unwrap(),
        r#"{"event":"clipboard_request_rejected","direction":"send","stage":"offer","reason":"sync_credential_auth"}"#
    );
    assert_eq!(
        serde_json::to_string(&Event::ClipboardFailed {
            issue: ClipboardIssue {
                direction: "receive",
                stage: "port",
                reason: "timeout"
            }
        })
        .unwrap(),
        r#"{"event":"clipboard_failed","direction":"receive","stage":"port","reason":"timeout"}"#
    );
}

#[test]
fn backoff_is_capped_and_only_stable_sessions_reset_it() {
    let mut backoff = Backoff::default();
    for seconds in [1, 2, 4, 8, 16, 30, 30, 30] {
        assert_eq!(backoff.next(Duration::from_secs(1)).as_secs(), seconds);
    }
    assert_eq!(backoff.next(STABLE).as_secs(), 1);
}

#[test]
fn lock_releases_on_drop_even_when_file_remains() {
    let dir = std::env::temp_dir().join(format!("mira-test-lock-{}", std::process::id()));
    let first = lock(&dir).unwrap();
    assert_eq!(lock(&dir).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    drop(first);
    drop(lock(&dir).unwrap());
    fs::remove_file(dir.join("daemon.lock")).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn idle_clock_refreshes_without_extending_hard_deadline() {
    let start = Instant::now();
    let end = start + Duration::from_secs(30);
    let life = Lifetime::Persistent {
        trace: Default::default(),
        recovery: None,
        named_peer: None,
        stop: &AtomicBool::new(false),
        gate: None,
        until: Some(end),
        idle: Duration::from_secs(10),
    };
    assert_eq!(
        life.connected_deadline(start),
        start + Duration::from_secs(10)
    );
    assert_eq!(
        life.connected_deadline(start + Duration::from_secs(7)),
        start + Duration::from_secs(17)
    );
    assert_eq!(
        life.connected_deadline(start + Duration::from_secs(25)),
        end
    );
    assert_eq!(remaining(Some(start), SEARCH), Duration::ZERO);
}

#[test]
fn unknown_network_requires_fresh_discovery_after_drop() {
    let addr = endpoint("192.0.2.10:1234");
    let mut searches = 0;
    let mut attempts = Vec::new();
    let mut events = Vec::new();
    let until = Instant::now() + Duration::from_millis(2000);
    let mut clipboard = None;
    let limits = Limits {
        stop: &AtomicBool::new(false),
        target: ConnectionTarget::Named("test phone"),
        until: Some(until),
        idle: Duration::from_secs(10),
    };
    supervise::<(), _, _, _>(
        &limits,
        &mut clipboard,
        || Ok(()),
        |_, _| {
            searches += 1;
            Ok(Some(addr.clone()))
        },
        |_, candidate, _, _, on_event| {
            attempts.push(candidate);
            if attempts.len() == 1 {
                on_event(SessionEvent::Connected).unwrap();
            }
            anyhow::bail!("simulated disconnect")
        },
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(searches, 2);
    assert_eq!(attempts, [addr.clone(), addr]);
    assert!(events.contains(&Event::Connected));
    assert!(events.contains(&Event::Retry {
        reason: Reason::Disconnected,
        delay_secs: 1,
    }));
    assert_eq!(events.last(), Some(&Event::Stopped));
}

#[test]
fn stop_during_discovery_prevents_handshake_and_retry() {
    let stop = AtomicBool::new(false);
    let limits = Limits {
        stop: &stop,
        target: ConnectionTarget::Named("test"),
        idle: SEARCH,
        until: None,
    };
    let mut events = Vec::new();
    supervise(
        &limits,
        &mut None,
        || Ok(()),
        |_, _| {
            stop.store(true, Ordering::Relaxed);
            Ok(Some(endpoint("127.0.0.1:1234")))
        },
        |_, _, _, _, _| panic!("unexpected handshake"),
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(events, [Event::Searching, Event::Stopped]);
}

#[test]
fn dropped_session_prefers_new_advertisement() {
    let stop = AtomicBool::new(false);
    let limits = Limits {
        stop: &stop,
        target: ConnectionTarget::Named("mock"),
        until: None,
        idle: SEARCH,
    };
    let first: Endpoint = endpoint("127.0.0.1:1001");
    let second: Endpoint = endpoint("127.0.0.1:1002");
    let mut addresses = [first.clone(), second.clone()].into_iter();
    let mut attempts = Vec::new();
    let mut retries = Vec::new();
    supervise(
        &limits,
        &mut None,
        || Ok(()),
        |_, _| Ok(Some(addresses.next().expect("unexpected search"))),
        |_, addr, _, _, emit| {
            attempts.push(addr);
            match attempts.len() {
                1 => emit(SessionEvent::Connected)?,
                2 => stop.store(true, Ordering::Relaxed),
                _ => panic!("unexpected connection"),
            }
            anyhow::bail!("mock wire data")
        },
        &mut |event| {
            if let Event::Retry { reason, delay_secs } = event {
                retries.push((reason, delay_secs));
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(attempts, [first, second]);
    assert_eq!(retries, [(Reason::Disconnected, 1)]);
}

#[test]
fn initial_credential_failure_is_fatal() {
    let mut clipboard = None;
    let limits = Limits {
        stop: &AtomicBool::new(false),
        target: ConnectionTarget::Named("test phone"),
        until: None,
        idle: Duration::from_secs(10),
    };
    let error = supervise::<(), _, _, _>(
        &limits,
        &mut clipboard,
        || Err(io::Error::other("vault unavailable")),
        |_, _| -> io::Result<Option<Endpoint>> { panic!("unexpected search") },
        |_, _, _, _, _| -> anyhow::Result<ConnectionReport> { panic!("unexpected connect") },
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "vault unavailable");
}

#[test]
fn transient_credential_failure_after_start_retries() {
    let addr = endpoint("192.168.1.10:1234");
    let mut loads = 0;
    let mut events = Vec::new();
    let until = Instant::now() + Duration::from_millis(1600);
    let mut clipboard = None;
    let limits = Limits {
        stop: &AtomicBool::new(false),
        target: ConnectionTarget::Named("test phone"),
        until: Some(until),
        idle: Duration::from_secs(10),
    };
    supervise::<(), _, _, _>(
        &limits,
        &mut clipboard,
        || {
            loads += 1;
            if loads == 1 {
                Ok(())
            } else {
                Err(io::Error::other("vault unavailable"))
            }
        },
        |_, _| Ok(Some(addr.clone())),
        |_, _, _, _, _| anyhow::bail!("simulated failure"),
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap();
    assert!(loads >= 2);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Retry {
            reason: Reason::Credentials,
            ..
        }
    )));
    assert_eq!(events.last(), Some(&Event::Stopped));
}

#[test]
fn permission_denied_after_start_exits_named_supervisor() {
    let addr = endpoint("192.168.1.10:1234");
    let mut loads = 0;
    let mut events = Vec::new();
    let mut clipboard = None;
    let limits = Limits {
        stop: &AtomicBool::new(false),
        target: ConnectionTarget::Named("test phone"),
        until: Some(Instant::now() + Duration::from_secs(5)),
        idle: Duration::from_secs(10),
    };
    let error = supervise::<(), _, _, _>(
        &limits,
        &mut clipboard,
        || {
            loads += 1;
            if loads == 1 {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "账号或授权已变化，请重新启动服务",
                ))
            }
        },
        |_, _| Ok(Some(addr.clone())),
        |_, _, _, _, _| anyhow::bail!("simulated disconnect"),
        &mut |event| {
            events.push(event);
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(loads, 2);
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(!events.iter().any(|event| matches!(
        event,
        Event::Retry {
            reason: Reason::Credentials,
            ..
        }
    )));
}

#[test]
fn retry_propagates_sink_errors_and_observes_stop_before_waiting() {
    let stop = AtomicBool::new(false);
    let limits = Limits {
        stop: &stop,
        target: ConnectionTarget::Named("mock"),
        until: None,
        idle: Duration::from_secs(120),
    };
    let delay = Duration::from_millis(1001);
    let error = retry(&limits, delay, Reason::IdleTimeout, &mut |_| {
        Err(io::Error::other("sink failed"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "sink failed");
    assert!(
        !retry(&limits, delay, Reason::IdleTimeout, &mut |event| {
            assert_eq!(
                event,
                Event::Retry {
                    reason: Reason::IdleTimeout,
                    delay_secs: 2
                }
            );
            stop.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap()
    );
    assert!(
        !retry(&limits, delay, Reason::IdleTimeout, &mut |_| panic!(
            "retried after stop"
        ))
        .unwrap()
    );
}
