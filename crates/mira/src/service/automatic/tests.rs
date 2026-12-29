use super::*;
use crate::discovery::PeerKind;
use crate::lyra::tests::{run_fake_device, test_ca, test_leaf, test_owner};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::ecdsa::SigningKey;
use std::net::{SocketAddr, UdpSocket};

fn id(n: u8) -> Id {
    Id {
        device_type: 1,
        id: [n; 4],
    }
}

fn phone(addr: SocketAddr) -> Endpoint {
    Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: None,
        addr,
        kind: PeerKind(1),
    }
}
use x509_cert::{Certificate, der::Decode};

#[test]
fn ble_and_pre_change_attempts_cannot_mint_recovery_leases() {
    let now = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let mut pool = Pool::default();
    let mut endpoint = phone("192.168.1.20:1234".parse().unwrap());
    endpoint.media = crate::discovery::Medium::Ble.into();
    assert!(pool.admit(id(1), &endpoint, now));
    assert_eq!(pool.connected(), 0);
    pool.authenticated(id(1), *key.verifying_key(), network, now);
    assert!(pool.recent.is_empty());
    for i in [2, 3] {
        assert!(pool.admit(
            id(i),
            &phone(SocketAddr::from(([192, 168, 1, i], 1234))),
            now
        ));
    }
    pool.authenticated(id(2), *key.verifying_key(), network, now);
    assert_eq!(pool.recent.len(), 1);
    pool.network_changed();
    assert_eq!(pool.connected(), 2);
    pool.authenticated(id(3), *key.verifying_key(), network, now);
    assert!(pool.recent.is_empty());
}

#[test]
fn reconnect_is_independent_and_deduplicated() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let first = phone("127.0.0.1:1000".parse().unwrap());
    let second = phone("127.0.0.1:1001".parse().unwrap());
    assert!(pool.admit(id(1), &first, now));
    assert!(!pool.admit(id(2), &first, now));
    assert!(!pool.admit(id(1), &second, now));
    assert!(pool.admit(id(2), &second, now));
    for session in pool.active.values_mut() {
        session.connected = Some(now);
    }
    assert_eq!(pool.connected(), 2);
    pool.finish(id(1), false, now);
    assert_eq!(pool.connected(), 1);
    assert!(!pool.admit(id(1), &first, now));
    assert!(pool.admit(id(1), &first, Instant::now() + Duration::from_secs(2)));
}

#[test]
fn withdrawn_candidate_does_not_close_or_reschedule_a_session() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let mut visible = Candidates::from([
        (id(1), phone("127.0.0.1:1000".parse().unwrap())),
        (id(2), phone("127.0.0.1:1001".parse().unwrap())),
    ]);
    assert_eq!(pool.schedule(visible.clone(), now).len(), 2);
    for attempt in pool.active.values_mut() {
        attempt.connected = Some(now);
    }
    let missing = visible.remove(&id(1)).unwrap();
    assert!(pool.schedule(visible.clone(), now).is_empty());
    assert_eq!(pool.connected(), 2);
    assert!(matches!(
        pool.finish(id(1), true, now),
        Event::Retry {
            reason: Reason::IdleTimeout,
            ..
        }
    ));
    let later = Instant::now() + Duration::from_secs(600);
    assert!(pool.schedule(visible.clone(), later).is_empty());
    assert_eq!(pool.connected(), 1);
    visible.insert(id(1), missing);
    let scheduled = pool.schedule(visible, later);
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].0, id(1));
    assert_eq!(pool.connected(), 1);
}

#[test]
fn authenticated_uptime_uses_scheduler_clock_for_backoff() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let peer = phone("127.0.0.1:1000".parse().unwrap());
    assert!(pool.admit(id(1), &peer, now));
    pool.finish(id(1), false, now);
    let start = now + Duration::from_secs(2);
    assert!(pool.admit(id(1), &peer, start));
    pool.active.get_mut(&id(1)).unwrap().connected = Some(start);
    assert!(matches!(
        pool.finish(id(1), true, start + STABLE),
        Event::Retry { delay_secs: 1, .. }
    ));
}

#[test]
fn missing_candidate_gets_one_pinned_attempt_only_on_the_original_network() {
    let now = Instant::now();
    let address = phone("127.0.0.1:1000".parse().unwrap());
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let disconnected = || {
        let mut pool = Pool::default();
        assert!(pool.admit(id(1), &address, now));
        pool.authenticated(id(1), *key.verifying_key(), network, now);
        pool.finish(id(1), true, now + Duration::from_secs(120));
        assert_eq!(pool.connected(), 0);
        pool
    };
    let due = now + Duration::from_secs(121);
    let empty = Candidates::new();
    let mut pool = disconnected();
    assert!(
        pool.after_discovery(
            Browse::Observing { first: now },
            &empty,
            due - Duration::from_millis(1),
            |_| network
        )
        .is_none()
    );
    let (_, hint) = pool
        .after_discovery(Browse::Observing { first: now }, &empty, due, |_| network)
        .unwrap();
    assert_eq!(hint.endpoint, address);
    assert_eq!(&hint.peer, key.verifying_key());
    assert_eq!(pool.connected(), 0);
    pool.authenticated(id(1), hint.peer, network, due);
    pool.finish(id(1), false, due);
    assert!(
        pool.after_discovery(
            Browse::Observing { first: now },
            &empty,
            due + Duration::from_secs(5),
            |_| network
        )
        .is_none()
    );
    for changed in [None, Some(Network::simulated(2))] {
        let mut pool = disconnected();
        assert!(
            pool.after_discovery(Browse::Observing { first: now }, &empty, due, |_| changed)
                .is_none()
        );
        assert!(
            pool.after_discovery(Browse::Observing { first: now }, &empty, due, |_| network)
                .is_none()
        );
    }
    assert!(
        disconnected()
            .after_discovery(
                Browse::Observing { first: now },
                &empty,
                now + Duration::from_secs(180),
                |_| network
            )
            .is_none()
    );
    for fresh in [
        Candidates::from([(id(2), address.clone())]),
        Candidates::from([(id(1), phone("127.0.0.1:1001".parse().unwrap()))]),
    ] {
        let mut pool = disconnected();
        assert_eq!(pool.schedule(fresh.clone(), due).len(), 1);
        assert!(
            pool.after_discovery(Browse::Observing { first: now }, &fresh, due, |_| network)
                .is_none()
        );
        assert!(pool.recent.is_empty());
    }
}

struct IdleRetry {
    pool: Pool,
    start: Instant,
    network: Option<Network>,
    address: Endpoint,
    peer: VerifyingKey,
}

impl IdleRetry {
    fn new() -> Self {
        let start = Instant::now();
        let network = Some(Network::simulated(1));
        let address = phone("127.0.0.1:1000".parse().unwrap());
        let peer = *SigningKey::from_slice(&[7; 32]).unwrap().verifying_key();
        let mut pool = Pool::default();
        assert!(pool.admit(id(1), &address, start));
        pool.authenticated(id(1), peer, network, start);
        assert!(matches!(
            pool.finish(id(1), true, start + Duration::from_secs(120)),
            Event::Retry {
                reason: Reason::IdleTimeout,
                delay_secs: 1,
            }
        ));
        let mut retry = Self {
            pool,
            start,
            network,
            address,
            peer,
        };
        let visible = Candidates::from([(id(1), retry.address.clone())]);
        assert!(retry.no_fresh_dial(120_000, visible).is_none());
        retry
    }

    fn no_fresh_dial(&mut self, millis: u64, candidates: Candidates) -> Option<(Id, Recent)> {
        let now = self.start + Duration::from_millis(millis);
        assert!(self.pool.schedule(candidates.clone(), now).is_empty());
        self.pool.after_discovery(
            Browse::Observing { first: self.start },
            &candidates,
            now,
            |_| self.network,
        )
    }
}

#[test]
fn idle_retry_withdrawal_during_backoff_dials_original_peer_once() {
    let mut retry = IdleRetry::new();
    assert!(retry.no_fresh_dial(120_500, Candidates::new()).is_none());
    let (device, hint) = retry
        .no_fresh_dial(121_000, Candidates::new())
        .expect("withdrawal during backoff should allow one pinned retry at t=121s");
    assert_eq!(device, id(1));
    assert_eq!(hint.endpoint, retry.address);
    assert_eq!(hint.peer, retry.peer);
    assert!(retry.pool.active[&device].fallback);
    retry
        .pool
        .finish(device, false, retry.start + Duration::from_secs(121));
    assert!(retry.no_fresh_dial(130_000, Candidates::new()).is_none());
}

#[test]
fn idle_retry_visible_at_deadline_only_dials_fresh_candidate() {
    let mut retry = IdleRetry::new();
    let visible = Candidates::from([(id(1), retry.address.clone())]);
    let due = retry.start + Duration::from_secs(121);
    let fresh = retry.pool.schedule(visible.clone(), due);
    assert_eq!(fresh, [(id(1), retry.address)]);
    assert!(!retry.pool.active[&id(1)].fallback);
    assert!(
        retry
            .pool
            .after_discovery(
                Browse::Observing { first: retry.start },
                &visible,
                due,
                |_| retry.network,
            )
            .is_none()
    );
}

#[test]
fn idle_retry_move_then_withdrawal_invalidates_old_address() {
    let mut retry = IdleRetry::new();
    let moved = Candidates::from([(id(1), phone("127.0.0.1:1001".parse().unwrap()))]);
    assert!(retry.no_fresh_dial(120_500, moved).is_none());
    assert!(retry.no_fresh_dial(120_750, Candidates::new()).is_none());
    assert!(retry.no_fresh_dial(121_000, Candidates::new()).is_none());
}

#[test]
fn idle_retry_success_without_rediscovery_does_not_rearm_fallback() {
    let mut retry = IdleRetry::new();
    let (device, hint) = retry
        .no_fresh_dial(121_000, Candidates::new())
        .expect("expected a historical retry at t=121s");
    let connected = retry.start + Duration::from_secs(121);
    retry
        .pool
        .authenticated(device, hint.peer, retry.network, connected);
    assert!(matches!(
        retry
            .pool
            .finish(device, true, connected + Duration::from_secs(120)),
        Event::Retry { delay_secs: 1, .. }
    ));
    assert!(retry.no_fresh_dial(242_000, Candidates::new()).is_none());
}

#[test]
fn rotation_preserves_only_valid_hints_and_waits_for_new_snapshots() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let address = phone("127.0.0.1:1000".parse().unwrap());
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let online = || {
        let mut pool = Pool::default();
        assert!(pool.admit(id(1), &address, at(240)));
        pool.authenticated(id(1), *key.verifying_key(), network, at(240));
        pool
    };
    let empty = Candidates::new();
    let observing = Browse::Observing { first: at(301) };
    let mut pool = online();
    assert!(
        pool.after_discovery(Browse::Gap, &empty, at(300), |_| network)
            .is_none()
    );
    assert!(
        pool.after_discovery(observing, &empty, at(301), |_| network)
            .is_none()
    );
    assert_eq!(pool.connected(), 1);
    pool.finish(id(1), true, at(360));
    let (_, hint) = pool
        .after_discovery(observing, &empty, at(361), |_| network)
        .unwrap();
    assert_eq!(hint.peer, *key.verifying_key());
    assert!(pool.recent.is_empty());
    for late in [true, false] {
        let mut pool = online();
        pool.finish(id(1), false, at(300));
        assert!(
            pool.after_discovery(Browse::Gap, &empty, at(301), |_| network)
                .is_none()
        );
        assert!(
            pool.after_discovery(observing, &empty, at(301), |_| network)
                .is_none()
        );
        let mut candidates = Candidates::new();
        if late {
            candidates.insert(id(1), phone("127.0.0.1:1001".parse().unwrap()));
        }
        assert_eq!(
            pool.schedule(candidates.clone(), at(302)).len(),
            usize::from(late)
        );
        assert!(
            pool.after_discovery(observing, &candidates, at(302), |_| network)
                .is_none()
        );
        assert_eq!(
            pool.after_discovery(observing, &candidates, at(303), |_| network)
                .is_some(),
            !late
        );
    }
    for (phase, time, evidence) in [
        (Browse::Failed, 300, network),
        (Browse::Gap, 300, None),
        (Browse::Gap, 300, Some(Network::simulated(2))),
        (Browse::Gap, 420, network),
    ] {
        let mut pool = online();
        assert!(
            pool.after_discovery(phase, &empty, at(time), |_| evidence)
                .is_none()
        );
        assert!(pool.recent.is_empty());
        assert_eq!(pool.connected(), 1);
    }
}

#[test]
fn stop_on_first_snapshot_prevents_dial_and_restart() {
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let creds = Credentials {
        uid: "1234567".into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let stop = AtomicBool::new(false);
    let limits = Limits {
        stop: &stop,
        until: None,
        target: ConnectionTarget::Auto,
        idle: STABLE,
    };
    let mut events = Vec::new();
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(creds),
        None,
        |_, _, tick| {
            assert!(!stop.swap(true, Ordering::Relaxed));
            assert!(tick(
                Candidates::from([(id(1), phone("127.0.0.1:1000".parse().unwrap()))]),
                Signals::default()
            )?);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(events, [Event::Searching, Event::Stopped]);
}

#[test]
fn fresh_phones_are_not_starved_by_lower_ids() {
    let mut pool = Pool::default();
    let phones: Candidates = (1..=13)
        .map(|i| (id(i), phone(SocketAddr::from(([127, 0, 0, 1], i as u16)))))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..4 {
        let admitted = pool.schedule(
            phones.clone(),
            Instant::now() + Duration::from_secs(round * 20),
        );
        assert_eq!(admitted.len(), MAX_HANDSHAKES);
        for (id, _) in admitted {
            seen.insert(id);
            pool.finish(id, false, Instant::now() + Duration::from_secs(round * 20));
        }
    }
    assert_eq!(seen.len(), phones.len());
}

#[test]
fn probe_skips_a_silent_peer_and_stops_after_first_success() {
    let uid = "1234567";
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let verifying = *signer.verifying_key();
    let creds = Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let key = SigningKey::from_slice(&[5; 32]).unwrap();
    let did = URL_SAFE_NO_PAD.encode([5; 4]);
    let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
    let leaf = test_leaf(&ca, &cn, &key);
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let phones = Candidates::from([
        (id(1), phone(silent.local_addr().unwrap())),
        (id(5), phone(peer.local_addr().unwrap())),
    ]);
    let (tx, rx) = mpsc::channel();
    let handle =
        thread::spawn(move || run_fake_device(PeerKind(1), peer, key, leaf, verifying, rx));
    let report = probe_with(
        &creds,
        Duration::from_secs(5),
        Duration::from_millis(150),
        |stopped, tick| {
            while !stopped() && !tick(phones.clone())? {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(tx);
    handle.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
}

#[test]
fn tablet_moves_to_new_endpoint_while_other_devices_remain_connected() {
    use std::cell::Cell;
    let uid = "1234567";
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let verifying = *signer.verifying_key();
    let creds = Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let mut phones = Candidates::new();
    let mut peers = Vec::new();
    let mut replacement = None;
    let tablet = Id {
        device_type: 2,
        id: [5; 4],
    };
    for (index, n) in [5, 6, 99, 7, 7].into_iter().enumerate() {
        let kind = PeerKind(match n {
            7 => 2,
            99 => 99,
            _ => 1,
        });
        let key = SigningKey::from_slice(&[n; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([n; 4]);
        let cn = format!("lyra.{}.{did}.{}", test_owner(&did, uid), kind.0);
        let leaf = test_leaf(&ca, &cn, &key);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let endpoint = Endpoint {
            media: crate::discovery::Medium::Mdns.into(),
            name: Some(format!("peer-{index}")),
            addr: socket.local_addr().unwrap(),
            kind,
        };
        if index == 4 {
            replacement = Some(endpoint);
        } else {
            let id = if n == 7 {
                tablet
            } else {
                Id {
                    device_type: kind.0,
                    id: [n; 4],
                }
            };
            phones.insert(id, endpoint);
        }
        let (tx, rx) = mpsc::channel();
        peers.push((
            tx,
            thread::spawn(move || run_fake_device(kind, socket, key, leaf, verifying, rx)),
        ));
    }
    let stage = Cell::new(0);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(8)),
        idle: Duration::from_secs(1),
        stop: &stop,
    };
    let mut events = Vec::new();
    let capture = standby::Capture::default();
    let recorder = Recorder::new(capture.clone());
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            if let Event::Online { devices } = &event {
                match (stage.get(), devices.len()) {
                    (0, 4) => {
                        assert!(devices.iter().any(|d| d.device_type == 99));
                        peers[3].0.send(()).unwrap();
                        stage.set(1);
                    }
                    (1, 3) => {
                        assert!(devices.iter().all(|d| d.device_type != 2));
                        stage.set(2);
                    }
                    (2, 4) => {
                        assert!(devices.iter().any(|d| d.name.as_deref() == Some("peer-4")));
                        stage.set(3);
                        stop.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(creds),
        Some(&recorder),
        |_, stopped, tick| {
            while !stopped() && !tick(phones.clone(), Signals::default())? {
                if stage.get() == 1 {
                    phones.remove(&tablet);
                }
                if stage.get() == 2
                    && let Some(peer) = replacement.take()
                {
                    phones.insert(tablet, peer);
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    for (tx, handle) in peers {
        drop(tx);
        handle.join().unwrap().unwrap();
    }
    assert_eq!(stage.get(), 3);
    let bytes = capture.0.lock().unwrap();
    let log = std::str::from_utf8(&bytes).unwrap();
    assert!(!log.contains("peer-") && !log.contains("127.0.0.1"));
    let session = log
        .lines()
        .find(|l| l.ends_with(" CandidateAbsent"))
        .unwrap()
        .split_whitespace()
        .nth(2)
        .unwrap();
    let events_for_peer: Vec<_> = log
        .lines()
        .filter(|l| l.split_whitespace().nth(2) == Some(session))
        .map(|l| l.split_whitespace().last().unwrap())
        .filter(|k| {
            !matches!(
                *k,
                "Inbound" | "Heartbeat" | "KeepAliveProbe" | "KeepAliveAck"
            )
        })
        .collect();
    // Closing the fake UDP peer may surface an ICMP error or just silence.
    let end = events_for_peer[4];
    assert!(matches!(end, "Disconnected" | "IdleTimeout"));
    assert_eq!(
        events_for_peer,
        [
            "Candidate",
            "Dial",
            "Connected",
            "CandidateAbsent",
            end,
            "Candidate",
            "Redial",
            "Connected",
            "Stopped"
        ]
    );
    assert_eq!(
        log.matches(" IdleTimeout").count() + log.matches(" Disconnected").count(),
        1
    );
    assert!(log.contains(" Inbound"));
    assert!(!events.iter().any(|e| matches!(e, Event::Retry { .. })));
    assert!(events.contains(&Event::Connected));
    assert!(events.contains(&Event::Connections { count: 3 }));
    assert_eq!(events.last(), Some(&Event::Stopped));
}

#[test]
fn transiently_missing_files_folder_does_not_crash_automatic_dial() {
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let creds = Credentials {
        uid: "1234567".into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("share");
    std::fs::create_dir(&folder).unwrap();
    let options = ClipboardMode::Short.with_files(Some(folder.clone()));
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let candidates = Candidates::from([(id(1), phone(silent.local_addr().unwrap()))]);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        stop: &stop,
        until: Some(Instant::now() + Duration::from_secs(3)),
        target: ConnectionTarget::Auto,
        idle: Duration::from_secs(10),
    };
    let mut removed = false;
    let mut events = Vec::new();
    run_with(
        &limits,
        options,
        &mut |event| {
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(creds),
        None,
        |_, stopped, tick| {
            if !removed {
                std::fs::remove_dir(&folder).unwrap();
                removed = true;
            }
            if !stopped() {
                let _ = tick(candidates.clone(), Signals::default())?;
                stop.store(true, Ordering::Relaxed);
                let _ = tick(candidates.clone(), Signals::default())?;
            }
            Ok(())
        },
    )
    .unwrap();
    assert!(events.contains(&Event::Connecting));
    assert_eq!(events.last(), Some(&Event::Stopped));
}
