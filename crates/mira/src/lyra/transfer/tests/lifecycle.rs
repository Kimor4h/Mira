use super::*;

#[test]
fn timeout_and_local_supersession_leave_the_main_channel_usable() -> Result<()> {
    let (mut pc, mut remote) = links()?;
    let current = Arc::new(Mutex::new("initial".to_owned()));
    let mut clipboard = ClipboardSync::simulated(current.clone());
    let mut expired = Transfer::offer(42, "unrequested");
    expired.deadline = Instant::now();
    assert!(matches!(
        expired.poll(&mut pc, &mut clipboard)?,
        (true, Some(SessionEvent::ClipboardExpired))
    ));
    let mut job = Transfer::fetch(QUERY, clipboard.snapshot()?, "1234", &mut pc)?;
    let _sync = recv_frame(&mut remote, WAIT)?;
    job.deadline = Instant::now();
    let mut active = Some(job);
    let mut failed = 0;
    tick(&mut active, &mut pc, &mut clipboard, &mut |event| {
        assert!(matches!(
            event,
            SessionEvent::ClipboardFailed(crate::lyra::daemon::ClipboardIssue {
                direction: "receive",
                stage: "sync",
                reason: "timeout"
            })
        ));
        failed += 1;
        Ok(())
    })?;
    assert!(active.is_none());
    assert_eq!(failed, 1);
    active = Some(Transfer::fetch(
        QUERY,
        clipboard.snapshot()?,
        "1234",
        &mut pc,
    )?);
    let _sync = recv_frame(&mut remote, WAIT)?;
    *current.lock().unwrap() = "new".into();
    let mut cancelled = false;
    crate::lyra::flush_clipboard(
        &mut clipboard,
        &mut active,
        &mut pc,
        &SESSION,
        &mut |event| {
            cancelled |= matches!(event, SessionEvent::ClipboardCancelled(_));
            assert!(matches!(
                event,
                SessionEvent::ClipboardSent { bytes: 3 }
                    | SessionEvent::ClipboardCancelled(crate::lyra::daemon::ClipboardIssue {
                        direction: "receive",
                        stage: "sync",
                        reason: "local_change"
                    })
            ));
            Ok(())
        },
    )?;
    assert!(active.is_none());
    assert!(cancelled);
    let packet = recv_frame(&mut remote, WAIT)?;
    let plain = open(&SESSION, &packet[6..])?;
    assert_eq!(
        crate::lyra::clipboard::clipboard_event(&plain),
        Some(crate::lyra::clipboard::ClipboardEvent::Text("new".into()))
    );
    Ok(())
}

#[test]
fn progress_extends_idle_timeout_but_respects_total_transfer_budget() -> Result<()> {
    let (mut pc, _remote) = links()?;
    let current = Arc::new(Mutex::new(String::new()));
    let sync = ClipboardSync::simulated(current);
    let mut job = Transfer::fetch(QUERY, sync.snapshot()?, "1234", &mut pc)?;
    let expires = Instant::now() + Duration::from_secs(5);
    job.expires = expires;
    job.deadline = Instant::now();
    job.note_progress();
    assert!(job.deadline > Instant::now());
    assert!(job.deadline <= expires);
    job.deadline = expires;
    job.note_progress();
    assert_eq!(job.deadline, expires);
    Ok(())
}

#[test]
fn async_flush_reports_new_text_through_the_daemon_path() -> Result<()> {
    let (mut pc, mut remote) = links()?;
    let current = Arc::new(Mutex::new(String::new()));
    let mut sync = ClipboardSync::simulated(current.clone());
    let mut active = None;
    *current.lock().unwrap() = "online".into();
    let deadline = Instant::now() + WAIT;
    let mut sent = false;
    while !sent {
        crate::lyra::flush_clipboard_async(
            &mut sync,
            &mut active,
            &mut None,
            &mut pc,
            &SESSION,
            &mut |event| {
                assert!(matches!(event, SessionEvent::ClipboardSent { bytes: 6 }));
                sent = true;
                Ok(())
            },
        )?;
        ensure!(Instant::now() < deadline, "async clipboard flush timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    let packet = recv_frame(&mut remote, WAIT)?;
    let plain = open(&SESSION, &packet[6..])?;
    assert_eq!(
        crate::lyra::clipboard::clipboard_event(&plain),
        Some(crate::lyra::clipboard::ClipboardEvent::Text(
            "online".into()
        ))
    );
    Ok(())
}

#[test]
fn expired_offers_allow_recopy_and_do_not_suppress_remote_text() -> Result<()> {
    let (mut pc, mut remote) = links()?;
    let current = Arc::new(Mutex::new(String::new()));
    let mut sync = ClipboardSync::simulated(current.clone());
    let text = "文".repeat(2048);
    let mut active = None;
    for _ in 0..2 {
        *current.lock().unwrap() = text.clone();
        crate::lyra::flush_clipboard(&mut sync, &mut active, &mut pc, &SESSION, &mut |event| {
            assert!(matches!(event, SessionEvent::ClipboardOffered { .. }));
            Ok(())
        })?;
        let _notice = recv_frame(&mut remote, WAIT)?;
        active.as_mut().unwrap().deadline = Instant::now();
        tick(&mut active, &mut pc, &mut sync, &mut |event| {
            assert!(matches!(event, SessionEvent::ClipboardExpired));
            Ok(())
        })?;
        assert!(active.is_none());
        assert!(sync.poll_for_send()?.is_none()); // no automatic retries
        current.lock().unwrap().clear();
        assert_eq!(
            sync.poll_for_send()?,
            Some(crate::clipboard::Outgoing::Cleared)
        );
    }
    *current.lock().unwrap() = "other".into();
    crate::lyra::flush_clipboard(&mut sync, &mut active, &mut pc, &SESSION, &mut |_| Ok(()))?;
    assert!(sync.receive_if_current(&text, Some(sync.snapshot()?))?);
    assert_eq!(*current.lock().unwrap(), text);
    assert!(!sync.receive_remote("other")?);
    Ok(())
}

#[test]
fn temporarily_busy_clipboard_keeps_the_active_fetch() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut pc, _remote) = links()?;
    let current = Arc::new(Mutex::new("unchanged".into()));
    let busy = Arc::new(AtomicBool::new(false));
    let mut sync = ClipboardSync::simulated_with_busy(current.clone(), busy.clone());
    let stamp = sync.snapshot()?;
    let mut active = Some(Transfer::fetch(QUERY, stamp, "1234", &mut pc)?);
    let mut errors = 0;
    for unavailable in [true, true, false] {
        busy.store(unavailable, Ordering::Relaxed);
        crate::lyra::flush_clipboard(&mut sync, &mut active, &mut pc, &SESSION, &mut |event| {
            assert!(matches!(
                event,
                SessionEvent::ClipboardFailed(crate::lyra::daemon::ClipboardIssue {
                    direction: "local",
                    stage: "clipboard_read",
                    reason: "unavailable"
                })
            ));
            errors += 1;
            Ok(())
        })?;
        assert!(active.is_some());
    }
    assert_eq!(errors, 1);
    assert!(sync.snapshot()? == stamp);
    for changed in [true, false] {
        *current.lock().unwrap() = "unchanged".into();
        let mut job = Transfer::fetch(QUERY, stamp, "1234", &mut pc)?;
        job.phase = Phase::Writing(Zeroizing::new("remote".into()));
        busy.store(true, Ordering::Relaxed);
        assert!(matches!(job.poll(&mut pc, &mut sync)?, (false, None)));
        if changed {
            *current.lock().unwrap() = "late local copy".into();
        }
        busy.store(false, Ordering::Relaxed);
        let (done, event) = job.poll(&mut pc, &mut sync)?;
        assert!(done);
        if changed {
            assert!(matches!(
                event,
                Some(SessionEvent::ClipboardCancelled(
                    crate::lyra::daemon::ClipboardIssue {
                        direction: "receive",
                        stage: "clipboard_write",
                        reason: "stale_or_duplicate"
                    }
                ))
            ));
            assert_eq!(*current.lock().unwrap(), "late local copy");
        } else {
            assert!(matches!(
                event,
                Some(SessionEvent::ClipboardReceived { bytes: 6 })
            ));
            assert_eq!(*current.lock().unwrap(), "remote");
        }
    }
    Ok(())
}

#[test]
fn diagnostics_exclude_raw_errors_and_distinguish_delivery_stages() -> Result<()> {
    let (mut pc, _remote) = links()?;
    let mut clipboard = ClipboardSync::simulated(Arc::new(Mutex::new("before".into())));
    let mut job = Transfer::fetch(QUERY, clipboard.snapshot()?, "1234", &mut pc)?;
    let err = anyhow::Error::new(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private path or clipboard body",
    ));
    let SessionEvent::ClipboardFailed(issue) = job.failure(&err) else {
        bail!("missing failure")
    };
    assert_eq!(
        serde_json::to_string(&issue)?,
        r#"{"direction":"receive","stage":"sync","reason":"permission_denied"}"#
    );
    job.phase = Phase::Service(Zeroizing::new([3; 32]));
    assert_eq!(job.issue("timeout").stage, "service");
    job.phase = Phase::Port {
        id: 1,
        transfer: Zeroizing::new([4; 32]),
        channel: Zeroizing::new([3; 32]),
        retry: Instant::now(),
        remaining: 0,
        hint: None,
    };
    job.wait_hint = Some("unverified_port_reply");
    job.deadline = Instant::now();
    assert!(matches!(
        job.poll(&mut pc, &mut clipboard)?,
        (
            true,
            Some(SessionEvent::ClipboardFailed(
                crate::lyra::daemon::ClipboardIssue {
                    direction: "receive",
                    stage: "port",
                    reason: "unverified_port_reply"
                }
            ))
        )
    ));
    Ok(())
}

#[test]
fn expired_write_is_removed_before_callback_error_and_never_replayed() -> Result<()> {
    let (mut pc, mut remote) = links()?;
    let current = Arc::new(Mutex::new("before".to_owned()));
    let mut sync = ClipboardSync::simulated(current.clone());
    let mut job = Transfer::fetch(QUERY, sync.snapshot()?, "1234", &mut pc)?;
    recv_frame(&mut remote, WAIT)?;
    job.phase = Phase::Writing(Zeroizing::new("after".into()));
    job.deadline = Instant::now();
    let mut active = Some(job);
    let error = tick(&mut active, &mut pc, &mut sync, &mut |event| {
        assert!(matches!(
            event,
            SessionEvent::ClipboardFailed(crate::lyra::daemon::ClipboardIssue {
                direction: "receive",
                stage: "clipboard_write",
                reason: "timeout"
            })
        ));
        Err(io::Error::other("sink failed"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "sink failed");
    assert!(active.is_none());
    tick(&mut active, &mut pc, &mut sync, &mut |_| {
        panic!("duplicate event")
    })?;
    assert_eq!(*current.lock().unwrap(), "before");
    Ok(())
}

#[test]
fn failed_port_candidate_takes_precedence_over_retry_and_generic_hint() -> Result<()> {
    let (mut pc, mut remote) = links()?;
    let mut sync = ClipboardSync::simulated(Arc::new(Mutex::new(String::new())));
    let mut job = Transfer::fetch(QUERY, sync.snapshot()?, "1234", &mut pc)?;
    recv_frame(&mut remote, WAIT)?;
    job.phase = Phase::Port {
        id: 1,
        transfer: Zeroizing::new([4; 32]),
        channel: Zeroizing::new([3; 32]),
        retry: Instant::now(),
        remaining: 1,
        hint: Some(PortHint::Failed {
            stage: "media",
            reason: "connection_reset",
        }),
    };
    job.wait_hint = Some("unverified_port_reply");
    job.deadline = Instant::now();
    assert!(matches!(
        job.poll(&mut pc, &mut sync)?,
        (
            true,
            Some(SessionEvent::ClipboardFailed(
                crate::lyra::daemon::ClipboardIssue {
                    direction: "receive",
                    stage: "media",
                    reason: "connection_reset"
                }
            ))
        )
    ));
    assert!(matches!(job.phase, Phase::Port { remaining: 1, .. }));
    Ok(())
}
