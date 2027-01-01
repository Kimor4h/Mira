use super::*;
use serde_json::json;

#[test]
fn transient_poll_then_cancellation_during_redemption_preserves_vault() {
    let store = vault();
    store.set_secret(b"previous session").unwrap();
    let cancel = AtomicBool::new(false);
    let mut requests = 0;
    let result = sign_in(
        &store,
        Duration::from_secs(90),
        CANCELABLE_POLL_SLICE,
        &cancel,
        |_, lifetime| {
            assert_eq!(lifetime, Duration::from_secs(90));
            Ok(())
        },
        &mut |url, signature, limit| {
            requests += 1;
            match requests {
                1 => {
                    assert_eq!(limit, Duration::from_secs(15));
                    Ok(json_reply(json!({"code":0, "timeout":600,
                        "loginUrl":"https://account.xiaomi.com/challenge",
                        "lp":"https://account.xiaomi.com/status"})))
                }
                2 | 3 => {
                    assert_eq!(url, "https://account.xiaomi.com/status");
                    assert_eq!(limit, Duration::from_secs(3));
                    assert!(signature.is_none());
                    if requests == 2 {
                        return Ok(Reply {
                            status: 504,
                            body: vec![],
                            token: None,
                        });
                    }
                    Ok(json_reply(json!({"code":0,"nonce":47,"userId":873,
                        "location":"https://sts-idm.api.io.mi.com/sts",
                        "ssecurity": STANDARD.encode(b"local-only"), "cUserId":"mock-client"})))
                }
                4 => {
                    assert!(signature.is_some());
                    assert_eq!(limit, Duration::from_secs(15));
                    cancel.store(true, Ordering::Relaxed);
                    Ok(Reply {
                        status: 200,
                        body: vec![],
                        token: Some("local-session".into()),
                    })
                }
                _ => panic!("unexpected request after cancellation"),
            }
        },
    );
    assert_eq!(requests, 4);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(store.get_secret().unwrap(), b"previous session");
}

fn vault() -> Entry {
    mock_entry()
}

fn json_reply(value: Value) -> Reply {
    Reply {
        status: 200,
        body: format!("&&&START&&&{value}").into_bytes(),
        token: None,
    }
}

fn start() -> Reply {
    json_reply(json!({"code":0, "timeout":900,
        "loginUrl":"https://account.xiaomi.com/qr?example=1",
        "lp":"https://c.account.xiaomi.com/poll?example=2"}))
}

fn grant() -> Value {
    json!({"code":0,"location":"https://sts-idm.api.io.mi.com/sts?example=3",
        "nonce":123,"ssecurity":STANDARD.encode(b"test"),"userId":"456","cUserId":"example",
        "passToken":"synthetic-pass-token"})
}

fn synthetic_login(store: &Entry) -> io::Result<()> {
    let mut step = 0;
    let cancel = AtomicBool::new(false);
    sign_in(
        store,
        MAX_AGE,
        DEFAULT_POLL_SLICE,
        &cancel,
        |url, duration| {
            assert_eq!(url, "https://account.xiaomi.com/qr?example=1");
            assert_eq!(duration, MAX_AGE);
            Ok(())
        },
        &mut |url, sign, limit| {
            step += 1;
            match step {
                1 => {
                    assert_eq!(url, START);
                    Ok(start())
                }
                2 => {
                    assert_eq!(url, "https://c.account.xiaomi.com/poll?example=2");
                    assert_eq!(limit, Duration::from_secs(50));
                    assert!(sign.is_none());
                    Ok(json_reply(grant()))
                }
                3 => {
                    assert_eq!(url, "https://sts-idm.api.io.mi.com/sts?example=3");
                    assert_eq!(
                        STANDARD.decode(sign.unwrap()).unwrap(),
                        [
                            76, 23, 133, 214, 11, 97, 239, 133, 138, 124, 117, 106, 131, 54, 195,
                            40, 162, 20, 227, 98
                        ]
                    );
                    Ok(Reply {
                        status: 200,
                        body: vec![],
                        token: Some("test-token=".into()),
                    })
                }
                _ => panic!("unexpected repeat exchange"),
            }
        },
    )
}

#[test]
fn complete_login_keeps_only_service_session_and_logout_is_idempotent() {
    let store = vault();
    assert!(load(&store).unwrap().is_none());
    synthetic_login(&store).unwrap();
    let saved = load(&store).unwrap().unwrap();
    assert_eq!(saved.user_id, "456");
    let bytes = store.get_secret().unwrap();
    let raw = String::from_utf8(bytes).unwrap();
    for private in ["discard-me", "example=", "nonce", "passToken"] {
        assert!(!raw.contains(private));
    }
    remove(&store).unwrap();
    remove(&store).unwrap();
    assert!(load(&store).unwrap().is_none());
}

#[test]
fn restricts_login_poll_and_redemption_urls() {
    for bad in [
        "http://account.xiaomi.com/",
        "https://account.xiaomi.com.evil.test/",
        "https://user@sub.account.xiaomi.com/",
        "https://account.xiaomi.com:444/",
        "https://evil.test/#.account.xiaomi.com",
        "https://notaccount.xiaomi.com/",
    ] {
        assert!(checked_url(bad, false).is_err());
    }
    for bad in [
        "https://sts-idm.api.io.mi.com/other",
        "https://account.xiaomi.com/sts",
        "https://sts-idm.api.io.mi.com.evil.test/sts",
        "https://sts-idm.api.io.mi.com:80/sts",
    ] {
        let mut data = grant();
        data["location"] = json!(bad);
        assert!(redeem(&data, &mut |_, _, _| panic!("must reject before request")).is_err());
    }
}

#[test]
fn cancellation_and_expiry_preserve_the_previous_session() {
    let store = vault();
    synthetic_login(&store).unwrap();
    let before = store.get_secret().unwrap();
    let never = AtomicBool::new(false);
    let cancelled = sign_in(
        &store,
        MAX_AGE,
        DEFAULT_POLL_SLICE,
        &never,
        |_, _| Err(io::Error::other("cancel")),
        &mut |url, _, _| {
            assert_eq!(url, START);
            Ok(start())
        },
    );
    assert!(cancelled.is_err());
    let expired = sign_in(
        &store,
        Duration::from_millis(20),
        DEFAULT_POLL_SLICE,
        &never,
        |_, _| Ok(()),
        &mut |url, _, _| {
            if url == START {
                Ok(start())
            } else {
                Ok(json_reply(json!({"code":1})))
            }
        },
    );
    assert_eq!(expired.unwrap_err().to_string(), EXPIRED);
    assert_eq!(store.get_secret().unwrap(), before);
}

#[test]
fn cancel_flag_aborts_before_start_during_poll_and_before_saving() {
    let store = vault();
    synthetic_login(&store).unwrap();
    let before = store.get_secret().unwrap();

    // Cancelled before requesting QR challenge
    let pre = AtomicBool::new(true);
    let err = sign_in(
        &store,
        MAX_AGE,
        CANCELABLE_POLL_SLICE,
        &pre,
        |_, _| panic!("must not show QR when already cancelled"),
        &mut |_, _, _| panic!("must not hit network when already cancelled"),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    // Cancelled during polling uses bounded cancelable poll slice
    let during = AtomicBool::new(false);
    let err = sign_in(
        &store,
        MAX_AGE,
        CANCELABLE_POLL_SLICE,
        &during,
        |_, _| Ok(()),
        &mut |url, _, limit| {
            if url == START {
                Ok(start())
            } else {
                assert_eq!(limit, CANCELABLE_POLL_SLICE);
                during.store(true, Ordering::Relaxed);
                Ok(json_reply(grant()))
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(store.get_secret().unwrap(), before);
}

#[test]
fn cancelable_sign_in_prestarts_long_poll_before_show_and_reuses_it() {
    use std::sync::{Arc, Mutex};

    let store = vault();
    let cancel = AtomicBool::new(false);
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let poll_tx_slot = Arc::new(Mutex::new(None::<mpsc::SyncSender<io::Result<Reply>>>));

    let events_for_show = Arc::clone(&events);
    let poll_tx_for_show = Arc::clone(&poll_tx_slot);
    let events_for_spawn = Arc::clone(&events);
    let poll_tx_for_spawn = Arc::clone(&poll_tx_slot);

    let mut step = 0usize;
    sign_in_cancelable(
        &store,
        MAX_AGE,
        DEFAULT_POLL_SLICE,
        Duration::from_millis(20),
        &cancel,
        |url, duration| {
            assert_eq!(url, "https://account.xiaomi.com/qr?example=1");
            assert!(duration <= MAX_AGE && duration > MAX_AGE - Duration::from_secs(1));
            events_for_show.lock().unwrap().push("show");
            // Complete the already in-flight long-poll right after QR is displayed.
            poll_tx_for_show
                .lock()
                .unwrap()
                .take()
                .expect("initial long-poll must already be started before show")
                .send(Ok(json_reply(grant())))
                .unwrap();
            Ok(())
        },
        &mut |url, sign, limit| {
            step += 1;
            let (tx, rx) = mpsc::sync_channel(1);
            match step {
                1 => {
                    assert_eq!(url, START);
                    assert_eq!(limit, REQUEST_LIMIT);
                    events_for_spawn.lock().unwrap().push("start");
                    tx.send(Ok(start())).unwrap();
                }
                2 => {
                    assert_eq!(url, "https://c.account.xiaomi.com/poll?example=2");
                    assert!(sign.is_none());
                    assert_eq!(limit, DEFAULT_POLL_SLICE);
                    events_for_spawn.lock().unwrap().push("poll");
                    *poll_tx_for_spawn.lock().unwrap() = Some(tx);
                }
                3 => {
                    assert_eq!(url, "https://sts-idm.api.io.mi.com/sts?example=3");
                    assert!(sign.is_some());
                    events_for_spawn.lock().unwrap().push("redeem");
                    tx.send(Ok(Reply {
                        status: 200,
                        body: vec![],
                        token: Some("test-token=".into()),
                    }))
                    .unwrap();
                }
                _ => panic!("unexpected extra request {step}: {url}"),
            }
            Ok(rx)
        },
    )
    .unwrap();

    assert_eq!(
        *events.lock().unwrap(),
        vec!["start", "poll", "show", "redeem"]
    );
    assert_eq!(load(&store).unwrap().unwrap().user_id, "456");
}

#[test]
fn cancelable_sign_in_aborts_promptly_while_long_poll_is_blocking() {
    use std::sync::Arc;

    let store = vault();
    store.set_secret(b"previous session").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel);

    let started = Instant::now();
    let mut step = 0usize;
    let err = sign_in_cancelable(
        &store,
        MAX_AGE,
        DEFAULT_POLL_SLICE,
        Duration::from_millis(20),
        &cancel,
        |_, _| {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                cancel_trigger.store(true, Ordering::Relaxed);
            });
            Ok(())
        },
        &mut |url, _, limit| {
            step += 1;
            let (tx, rx) = mpsc::sync_channel(1);
            match step {
                1 => {
                    assert_eq!(url, START);
                    tx.send(Ok(start())).unwrap();
                }
                2 => {
                    assert_eq!(limit, DEFAULT_POLL_SLICE);
                    // Hold sender open without replying to simulate a 50s hanging long-poll.
                    thread::spawn(move || {
                        thread::sleep(Duration::from_secs(2));
                        drop(tx);
                    });
                }
                _ => panic!("unexpected request after cancellation"),
            }
            Ok(rx)
        },
    )
    .unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "cancelable long-poll took too long to abort: {:?}",
        started.elapsed()
    );
    assert_eq!(store.get_secret().unwrap(), b"previous session");
}

#[test]
fn cancelable_sign_in_fails_fast_if_initial_long_poll_errors_before_show() {
    let store = vault();
    let cancel = AtomicBool::new(false);
    let mut step = 0usize;
    let err = sign_in_cancelable(
        &store,
        MAX_AGE,
        DEFAULT_POLL_SLICE,
        Duration::from_millis(50),
        &cancel,
        |_, _| panic!("must not show QR when initial long-poll fails immediately"),
        &mut |url, _, _| {
            step += 1;
            let (tx, rx) = mpsc::sync_channel(1);
            match step {
                1 => {
                    assert_eq!(url, START);
                    tx.send(Ok(start())).unwrap();
                }
                2 => {
                    tx.send(Err(io::Error::other("network down"))).unwrap();
                }
                _ => panic!("unexpected extra request"),
            }
            Ok(rx)
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "network down");
}

#[test]
fn fast_transient_poll_statuses_back_off_instead_of_spinning() {
    for status in [204u16, 408, 504] {
        let fast_reply = Ok(Reply {
            status,
            body: vec![],
            token: None,
        });
        assert_eq!(
            poll_backoff(&fast_reply, Duration::from_millis(50)),
            Duration::from_secs(1)
        );
        assert_eq!(
            poll_backoff(&fast_reply, Duration::from_secs(2)),
            Duration::ZERO
        );
    }
    let timeout_err: io::Result<Reply> = Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
    assert_eq!(
        poll_backoff(&timeout_err, Duration::from_millis(500)),
        Duration::from_secs(1)
    );
    assert_eq!(
        poll_backoff(&timeout_err, Duration::from_secs(2)),
        Duration::ZERO
    );

    // End-to-end check: fast 504 in sign_in backs off instead of tight-looping.
    let store = vault();
    let cancel = AtomicBool::new(false);
    let mut sync_polls = 0usize;
    let err = sign_in(
        &store,
        Duration::from_millis(120),
        DEFAULT_POLL_SLICE,
        &cancel,
        |_, _| Ok(()),
        &mut |url, _, _| {
            if url == START {
                Ok(start())
            } else {
                sync_polls += 1;
                Ok(Reply {
                    status: 504,
                    body: vec![],
                    token: None,
                })
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), EXPIRED);
    assert_eq!(sync_polls, 1);

    // End-to-end check: fast 408/204 in sign_in_cancelable backs off instead of spawning a storm.
    let mut async_polls = 0usize;
    let err = sign_in_cancelable(
        &store,
        Duration::from_millis(120),
        DEFAULT_POLL_SLICE,
        Duration::from_millis(20),
        &cancel,
        |_, left| {
            assert!(left <= Duration::from_millis(120));
            Ok(())
        },
        &mut |url, _, _| {
            let (tx, rx) = mpsc::sync_channel(1);
            if url == START {
                tx.send(Ok(start())).unwrap();
            } else {
                async_polls += 1;
                tx.send(Ok(Reply {
                    status: if async_polls == 1 { 408 } else { 204 },
                    body: vec![],
                    token: None,
                }))
                .unwrap();
            }
            Ok(rx)
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), EXPIRED);
    assert_eq!(async_polls, 1);
}

#[test]
fn token_exchange_rejects_redirects_missing_tokens_and_injection() {
    for (status, token) in [
        (302, Some("redirect")),
        (200, None),
        (200, Some("a;b")),
        (200, Some("x\ry")),
    ] {
        let result = redeem(&grant(), &mut |_, _, _| {
            Ok(Reply {
                status,
                body: vec![],
                token: token.map(String::from),
            })
        });
        assert!(result.is_err());
    }
    let mut headers = HeaderMap::new();
    headers.append("set-cookie", "unrelated=value; Secure".parse().unwrap());
    headers.append(
        "set-cookie",
        "serviceToken=test==; HttpOnly".parse().unwrap(),
    );
    assert_eq!(service_token(&headers).as_deref(), Some("test=="));
}

#[test]
fn malformed_data_and_vault_failures_do_not_leak_payloads() {
    let store = vault();
    store.set_secret(b"broken-private-data").unwrap();
    let error = load(&store).err().unwrap();
    assert!(!error.to_string().contains("private-data"));
    remove(&store).unwrap();
    let result = challenge(&json_reply(
        json!({"code":42, "description":"private-data"}),
    ));
    assert!(!result.err().unwrap().to_string().contains("private-data"));
    for key in ["nonce", "ssecurity", "cUserId", "userId"] {
        let mut data = grant();
        data[key] = json!("invalid;data");
        assert!(redeem(&data, &mut |_, _, _| panic!("invalid grant")).is_err());
    }
}

#[test]
fn socks5h_proxy_routes_domain_without_leaking_credentials() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for SOCKS5h proxy connection"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        let mut greeting = [0u8; 4];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 2, 2, 0]);
        stream.write_all(&[5, 0]).unwrap();

        let mut head = [0u8; 5];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head[..4], &[5, 1, 0, 3]);
        let mut domain = vec![0u8; usize::from(head[4])];
        stream.read_exact(&mut domain).unwrap();
        let mut port = [0u8; 2];
        stream.read_exact(&mut port).unwrap();
        assert_eq!(domain, b"account.xiaomi.com");
        assert_eq!(u16::from_be_bytes(port), 443);

        stream.write_all(&[5, 5]).unwrap();
    });

    let proxy = ureq::Proxy::new(&format!("socks5h://secret-user:secret-pass@{addr}")).unwrap();
    let client: Agent = agent_builder().proxy(Some(proxy)).build().into();
    let err = request(&client, START, None, Duration::from_secs(5))
        .err()
        .unwrap();
    server.join().unwrap();

    let message = err.to_string();
    assert_eq!(message, "无法连接小米账号服务，请检查网络及系统证书");
    assert!(!message.contains("secret-user"));
    assert!(!message.contains("secret-pass"));
}

#[test]
#[ignore = "opt-in: request an anonymous QR challenge, never display or poll it"]
fn live_challenge() -> io::Result<()> {
    if std::env::var("MIRA_TEST_QR").as_deref() != Ok("1") {
        return Ok(());
    }
    let qr = challenge(&request(&agent(), START, None, REQUEST_LIMIT)?)?;
    assert!(qrcode::QrCode::new(&qr.login).is_ok());
    assert!(qr.lifetime <= MAX_AGE);
    Ok(())
}

#[test]
#[ignore = "opt-in: round-trip a synthetic session under an isolated OS vault entry"]
fn system_vault() -> io::Result<()> {
    if std::env::var("MIRA_TEST_VAULT").as_deref() != Ok("1") {
        return Ok(());
    }
    let service = format!("mira.test.{}", std::process::id());
    let store = vault_entry(&service, "synthetic").map_err(|_| io::Error::other(VAULT))?;
    assert!(load(&store)?.is_none());
    synthetic_login(&store)?;
    let read = load(&store);
    remove(&store)?;
    assert!(read?.is_some());
    assert!(load(&store)?.is_none());
    Ok(())
}
