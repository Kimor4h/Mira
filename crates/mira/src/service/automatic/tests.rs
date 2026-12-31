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
    let ble = pool.admit(id(1), &endpoint, now).unwrap();
    assert_eq!(pool.connected(), 0);
    assert!(pool.authenticated(id(1), ble.generation, *key.verifying_key(), network, now));
    assert!(pool.recent.is_empty());
    let second = pool
        .admit(
            id(2),
            &phone(SocketAddr::from(([192, 168, 1, 2], 1234))),
            now,
        )
        .unwrap();
    let third = pool
        .admit(
            id(3),
            &phone(SocketAddr::from(([192, 168, 1, 3], 1234))),
            now,
        )
        .unwrap();
    assert!(pool.authenticated(id(2), second.generation, *key.verifying_key(), network, now));
    assert_eq!(pool.recent.len(), 1);
    pool.network_changed();
    assert_eq!(pool.connected(), 2);
    assert!(third.gate.is_stopped());
    assert!(!pool.authenticated(id(3), third.generation, *key.verifying_key(), network, now));
    assert!(pool.recent.is_empty());
}

#[test]
fn mdns_loss_replaces_pending_dial_with_ble_but_keeps_authenticated_sessions() {
    let now = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let mut pool = Pool::default();
    let old = phone("192.168.1.20:1234".parse().unwrap());
    let pending = pool.admit(id(1), &old, now).unwrap();
    let other = phone("192.168.1.21:1234".parse().unwrap());
    let connected = pool.admit(id(2), &other, now).unwrap();
    assert!(pool.authenticated(
        id(2),
        connected.generation,
        *key.verifying_key(),
        network,
        now
    ));

    pool.mdns_unavailable();
    assert!(pending.gate.is_stopped());
    assert!(!connected.gate.is_stopped());
    assert!(pool.is_connected(id(2), connected.generation));
    let new = ble_phone("192.168.1.22:1234".parse().unwrap());
    let launches = pool.schedule(Candidates::from([(id(1), new.clone())]), now);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].endpoint, new);
    assert!(!launches[0].endpoint.via_mdns());
    assert!(pool.authenticated(
        id(1),
        launches[0].generation,
        *key.verifying_key(),
        network,
        now
    ));
    assert!(!pool.recent.contains_key(&id(1)));
}

#[test]
fn reconnect_is_independent_and_deduplicated() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let first = phone("127.0.0.1:1000".parse().unwrap());
    let second = phone("127.0.0.1:1001".parse().unwrap());
    let one = pool.admit(id(1), &first, now).unwrap();
    assert!(pool.admit(id(2), &first, now).is_none());
    assert!(pool.admit(id(1), &second, now).is_none());
    assert!(pool.admit(id(2), &second, now).is_some());
    for session in pool.active.values_mut() {
        session.connected = Some(now);
    }
    assert_eq!(pool.connected(), 2);
    assert!(pool.finish(id(1), one.generation, false, now).is_some());
    assert_eq!(pool.connected(), 1);
    assert!(pool.admit(id(1), &first, now).is_none());
    assert!(
        pool.admit(id(1), &first, Instant::now() + Duration::from_secs(2))
            .is_some()
    );
}

#[test]
fn withdrawn_candidate_does_not_close_or_reschedule_a_session() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let mut visible = Candidates::from([
        (id(1), phone("127.0.0.1:1000".parse().unwrap())),
        (id(2), phone("127.0.0.1:1001".parse().unwrap())),
    ]);
    let initial = pool.schedule(visible.clone(), now);
    assert_eq!(initial.len(), 2);
    let gen1 = initial.iter().find(|l| l.id == id(1)).unwrap().generation;
    for attempt in pool.active.values_mut() {
        attempt.connected = Some(now);
    }
    let missing = visible.remove(&id(1)).unwrap();
    assert!(pool.schedule(visible.clone(), now).is_empty());
    assert_eq!(pool.connected(), 2);
    assert!(matches!(
        pool.finish(id(1), gen1, true, now),
        Some(Event::Retry {
            reason: Reason::IdleTimeout,
            ..
        })
    ));
    let later = Instant::now() + Duration::from_secs(600);
    assert!(pool.schedule(visible.clone(), later).is_empty());
    assert_eq!(pool.connected(), 1);
    visible.insert(id(1), missing);
    let scheduled = pool.schedule(visible, later);
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].id, id(1));
    assert_eq!(pool.connected(), 1);
}

#[test]
fn authenticated_uptime_uses_scheduler_clock_for_backoff() {
    let mut pool = Pool::default();
    let now = Instant::now();
    let peer = phone("127.0.0.1:1000".parse().unwrap());
    let first = pool.admit(id(1), &peer, now).unwrap();
    assert!(pool.finish(id(1), first.generation, false, now).is_some());
    let start = now + Duration::from_secs(2);
    let second = pool.admit(id(1), &peer, start).unwrap();
    pool.active.get_mut(&id(1)).unwrap().connected = Some(start);
    assert!(matches!(
        pool.finish(id(1), second.generation, true, start + STABLE),
        Some(Event::Retry { delay_secs: 1, .. })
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
        let first = pool.admit(id(1), &address, now).unwrap();
        assert!(pool.authenticated(id(1), first.generation, *key.verifying_key(), network, now));
        assert!(
            pool.finish(
                id(1),
                first.generation,
                true,
                now + Duration::from_secs(120)
            )
            .is_some()
        );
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
    let (launch, hint) = pool
        .after_discovery(Browse::Observing { first: now }, &empty, due, |_| network)
        .unwrap();
    assert_eq!(hint.endpoint, address);
    assert_eq!(&hint.peer, key.verifying_key());
    assert_eq!(pool.connected(), 0);
    assert!(pool.authenticated(id(1), launch.generation, hint.peer, network, due));
    assert!(pool.finish(id(1), launch.generation, false, due).is_some());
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
        let first = pool.admit(id(1), &address, start).unwrap();
        assert!(pool.authenticated(id(1), first.generation, peer, network, start));
        assert!(matches!(
            pool.finish(
                id(1),
                first.generation,
                true,
                start + Duration::from_secs(120)
            ),
            Some(Event::Retry {
                reason: Reason::IdleTimeout,
                delay_secs: 1,
            })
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

    fn no_fresh_dial(&mut self, millis: u64, candidates: Candidates) -> Option<(Launch, Recent)> {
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
fn mdns_gap_restarts_observation_before_reusing_a_lease() {
    let mut retry = IdleRetry::new();
    let unavailable = Signals {
        mdns_unavailable: true,
        ..Signals::default()
    };
    let mut browse = Browse::Observing { first: retry.start };
    let empty = Candidates::new();
    for (millis, offline) in [
        (121_000, true),
        (125_000, true),
        (126_000, false),
        (127_999, false),
        (128_000, false),
    ] {
        let now = retry.start + Duration::from_millis(millis);
        let signals = if offline {
            unavailable.clone()
        } else {
            Signals::default()
        };
        browse = browse.snapshot(&signals, now);
        assert_eq!(matches!(browse, Browse::Gap), offline);
        let dial = retry
            .pool
            .after_discovery(browse, &empty, now, |_| retry.network);
        assert_eq!(dial.is_some(), millis == 128_000);
    }
}

#[test]
fn new_ble_address_during_mdns_gap_invalidates_the_old_lease() {
    let mut retry = IdleRetry::new();
    let now = retry.start + Duration::from_secs(121);
    let moved = ble_phone("127.0.0.1:1001".parse().unwrap());
    let visible = Candidates::from([(id(1), moved.clone())]);
    let launches = retry.pool.schedule(visible.clone(), now);
    assert_eq!(launches[0].endpoint, moved);
    assert!(
        retry
            .pool
            .after_discovery(Browse::Gap, &visible, now, |_| retry.network)
            .is_none()
    );
    assert!(retry.pool.recent.is_empty());
}

#[test]
fn idle_retry_withdrawal_during_backoff_dials_original_peer_once() {
    let mut retry = IdleRetry::new();
    assert!(retry.no_fresh_dial(120_500, Candidates::new()).is_none());
    let (launch, hint) = retry
        .no_fresh_dial(121_000, Candidates::new())
        .expect("withdrawal during backoff should allow one pinned retry at t=121s");
    assert_eq!(launch.id, id(1));
    assert_eq!(hint.endpoint, retry.address);
    assert_eq!(hint.peer, retry.peer);
    assert!(retry.pool.active[&launch.id].fallback);
    assert!(
        retry
            .pool
            .finish(
                launch.id,
                launch.generation,
                false,
                retry.start + Duration::from_secs(121),
            )
            .is_some()
    );
    assert!(retry.no_fresh_dial(130_000, Candidates::new()).is_none());
}

#[test]
fn idle_retry_visible_at_deadline_only_dials_fresh_candidate() {
    let mut retry = IdleRetry::new();
    let visible = Candidates::from([(id(1), retry.address.clone())]);
    let due = retry.start + Duration::from_secs(121);
    let fresh = retry.pool.schedule(visible.clone(), due);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].id, id(1));
    assert_eq!(fresh[0].endpoint, retry.address);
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
    let (launch, hint) = retry
        .no_fresh_dial(121_000, Candidates::new())
        .expect("expected a historical retry at t=121s");
    let connected = retry.start + Duration::from_secs(121);
    assert!(retry.pool.authenticated(
        launch.id,
        launch.generation,
        hint.peer,
        retry.network,
        connected
    ));
    assert!(matches!(
        retry.pool.finish(
            launch.id,
            launch.generation,
            true,
            connected + Duration::from_secs(120)
        ),
        Some(Event::Retry { delay_secs: 1, .. })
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
        let launch = pool.admit(id(1), &address, at(240)).unwrap();
        assert!(pool.authenticated(
            id(1),
            launch.generation,
            *key.verifying_key(),
            network,
            at(240),
        ));
        (pool, launch.generation)
    };
    let empty = Candidates::new();
    let observing = Browse::Observing { first: at(301) };
    let (mut pool, gen1) = online();
    assert!(
        pool.after_discovery(Browse::Gap, &empty, at(300), |_| network)
            .is_none()
    );
    assert!(
        pool.after_discovery(observing, &empty, at(301), |_| network)
            .is_none()
    );
    assert_eq!(pool.connected(), 1);
    assert!(pool.finish(id(1), gen1, true, at(360)).is_some());
    let (_, hint) = pool
        .after_discovery(observing, &empty, at(361), |_| network)
        .unwrap();
    assert_eq!(hint.peer, *key.verifying_key());
    assert!(pool.recent.is_empty());
    for late in [true, false] {
        let (mut pool, gen1) = online();
        assert!(pool.finish(id(1), gen1, false, at(300)).is_some());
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
        let (mut pool, _) = online();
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
        for launch in admitted {
            seen.insert(launch.id);
            assert!(
                pool.finish(
                    launch.id,
                    launch.generation,
                    false,
                    Instant::now() + Duration::from_secs(round * 20),
                )
                .is_some()
            );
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
            while !stopped() && !tick(phones.clone(), Signals::default())? {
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

fn ble_phone(addr: SocketAddr) -> Endpoint {
    Endpoint {
        media: crate::discovery::Medium::Ble.into(),
        name: None,
        addr,
        kind: PeerKind(1),
    }
}

#[test]
fn mdns_endpoint_supersedes_unauthenticated_ble_handshake() {
    let start = Instant::now();
    let mut pool = Pool::default();
    let ble_ep = ble_phone("192.168.1.12:1234".parse().unwrap());
    let mdns_ep = phone("192.168.1.14:1234".parse().unwrap());
    let first = pool.schedule(Candidates::from([(id(1), ble_ep)]), start);
    assert_eq!(first.len(), 1);
    assert!(!first[0].gate.is_stopped());

    let second = pool.schedule(
        Candidates::from([(id(1), mdns_ep.clone())]),
        start + Duration::from_millis(200),
    );
    assert_eq!(second.len(), 1);
    assert!(first[0].gate.is_stopped());
    assert!(!second[0].gate.is_stopped());
    assert!(second[0].generation > first[0].generation);
    assert_eq!(second[0].endpoint, mdns_ep);
}

#[test]
fn same_address_reannouncement_does_not_restart_handshake() {
    let start = Instant::now();
    let mut pool = Pool::default();
    let addr: SocketAddr = "192.168.1.12:1234".parse().unwrap();
    let first = pool.schedule(Candidates::from([(id(1), ble_phone(addr))]), start);
    assert_eq!(first.len(), 1);
    // Repeated BLE or mDNS with the exact same address does not restart the handshake.
    assert!(
        pool.schedule(
            Candidates::from([(id(1), ble_phone(addr))]),
            start + Duration::from_millis(100),
        )
        .is_empty()
    );
    assert!(
        pool.schedule(
            Candidates::from([(id(1), phone(addr))]),
            start + Duration::from_millis(200),
        )
        .is_empty()
    );
    // Another BLE-only address does not churn the existing BLE handshake either.
    assert!(
        pool.schedule(
            Candidates::from([(id(1), ble_phone("192.168.1.13:1234".parse().unwrap()))]),
            start + Duration::from_millis(300),
        )
        .is_empty()
    );
    assert!(!first[0].gate.is_stopped());

    // Once replaced by mDNS on a new address, repeated mDNS announcements do not restart it.
    let mdns_addr: SocketAddr = "192.168.1.14:1234".parse().unwrap();
    let second = pool.schedule(
        Candidates::from([(id(1), phone(mdns_addr))]),
        start + Duration::from_millis(400),
    );
    assert_eq!(second.len(), 1);
    assert!(
        pool.schedule(
            Candidates::from([(id(1), phone(mdns_addr))]),
            start + Duration::from_millis(500),
        )
        .is_empty()
    );
    assert!(!second[0].gate.is_stopped());
}

#[test]
fn authenticated_session_stays_stable_when_new_mdns_endpoint_arrives() {
    let start = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let mut pool = Pool::default();
    let ble_ep = ble_phone("192.168.1.12:1234".parse().unwrap());
    let launch = pool.admit(id(1), &ble_ep, start).unwrap();
    assert!(pool.authenticated(
        id(1),
        launch.generation,
        *key.verifying_key(),
        network,
        start + Duration::from_millis(100),
    ));
    assert_eq!(pool.connected(), 1);
    assert!(pool.recent.is_empty());
    // A new mDNS address must not disconnect or re-dial an already authenticated session.
    assert!(
        pool.schedule(
            Candidates::from([(id(1), phone("192.168.1.14:1234".parse().unwrap()))]),
            start + Duration::from_millis(200),
        )
        .is_empty()
    );
    assert!(!launch.gate.is_stopped());
    assert_eq!(pool.active[&id(1)].generation, launch.generation);
    assert_eq!(pool.active[&id(1)].endpoint, ble_ep);
}

#[test]
fn stale_events_from_superseded_or_cancelled_attempt_do_not_pollute_pool() {
    let start = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let mut pool = Pool::default();
    let ble_ep = ble_phone("192.168.1.12:1234".parse().unwrap());
    let mdns_ep = phone("192.168.1.14:1234".parse().unwrap());
    let first = pool.admit(id(1), &ble_ep, start).unwrap();
    let second = pool
        .admit(id(1), &mdns_ep, start + Duration::from_millis(200))
        .unwrap();
    assert!(first.gate.is_stopped());
    // Late events from the superseded BLE thread are ignored completely.
    assert!(!pool.is_current(id(1), first.generation));
    assert!(!pool.is_connected(id(1), first.generation));
    assert!(!pool.authenticated(
        id(1),
        first.generation,
        *key.verifying_key(),
        network,
        start + Duration::from_millis(250),
    ));
    assert_eq!(pool.connected(), 0);
    assert!(pool.recent.is_empty());
    assert!(
        pool.finish(
            id(1),
            first.generation,
            false,
            start + Duration::from_millis(300),
        )
        .is_none()
    );
    assert!(pool.cooldown.is_empty());
    assert!(pool.is_current(id(1), second.generation));
    assert!(!pool.is_connected(id(1), second.generation));
    // The replacement mDNS attempt authenticates cleanly and starts with clean backoff.
    assert!(pool.authenticated(
        id(1),
        second.generation,
        *key.verifying_key(),
        network,
        start + Duration::from_millis(350),
    ));
    assert!(pool.is_connected(id(1), second.generation));
    assert!(!pool.is_connected(id(1), first.generation));
    assert_eq!(pool.connected(), 1);
    assert_eq!(pool.recent.len(), 1);
    assert!(matches!(
        pool.finish(
            id(1),
            second.generation,
            false,
            start + Duration::from_millis(400),
        ),
        Some(Event::Retry {
            reason: Reason::Disconnected,
            delay_secs: 1,
        })
    ));
}

#[test]
fn network_changed_frees_unauthenticated_handshake_slots() {
    let start = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let network = Some(Network::simulated(1));
    let mut pool = Pool::default();
    let connected = pool
        .admit(id(1), &phone("192.168.1.11:1234".parse().unwrap()), start)
        .unwrap();
    assert!(pool.authenticated(
        id(1),
        connected.generation,
        *key.verifying_key(),
        network,
        start
    ));
    let ble_pending = pool
        .admit(
            id(2),
            &ble_phone("192.168.1.12:1234".parse().unwrap()),
            start,
        )
        .unwrap();
    let mdns_pending = pool
        .admit(id(3), &phone("192.168.1.13:1234".parse().unwrap()), start)
        .unwrap();

    pool.network_changed();
    assert!(!connected.gate.is_stopped());
    assert!(ble_pending.gate.is_stopped());
    assert!(mdns_pending.gate.is_stopped());
    assert_eq!(pool.connected(), 1);
    assert!(pool.recent.is_empty());

    let new_ep2 = phone("192.168.2.12:1234".parse().unwrap());
    let new_ep3 = phone("192.168.2.13:1234".parse().unwrap());
    let resumed = pool.schedule(
        Candidates::from([
            (id(1), phone("192.168.2.11:1234".parse().unwrap())),
            (id(2), new_ep2.clone()),
            (id(3), new_ep3.clone()),
        ]),
        start + Duration::from_millis(100),
    );
    assert_eq!(resumed.len(), 2);
    assert_eq!(
        resumed.iter().find(|l| l.id == id(2)).unwrap().endpoint,
        new_ep2
    );
    assert_eq!(
        resumed.iter().find(|l| l.id == id(3)).unwrap().endpoint,
        new_ep3
    );
    // Late events from pre-change cancelled handshakes do not affect the new attempts.
    assert!(
        pool.finish(
            id(2),
            ble_pending.generation,
            false,
            start + Duration::from_millis(150),
        )
        .is_none()
    );
    assert!(pool.cooldown.is_empty());
}

#[test]
fn replacing_one_device_handshake_preserves_other_devices_and_limits() {
    let start = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let mut pool = Pool::default();
    let online = pool
        .admit(id(10), &phone("192.168.1.10:1234".parse().unwrap()), start)
        .unwrap();
    assert!(pool.authenticated(
        id(10),
        online.generation,
        *key.verifying_key(),
        Some(Network::simulated(1)),
        start,
    ));
    let ble1 = pool
        .admit(
            id(1),
            &ble_phone("192.168.1.11:1234".parse().unwrap()),
            start,
        )
        .unwrap();
    let mdns2 = pool
        .admit(id(2), &phone("192.168.1.12:1234".parse().unwrap()), start)
        .unwrap();
    let ble3 = pool
        .admit(
            id(3),
            &ble_phone("192.168.1.13:1234".parse().unwrap()),
            start,
        )
        .unwrap();
    let mdns4 = pool
        .admit(id(4), &phone("192.168.1.14:1234".parse().unwrap()), start)
        .unwrap();
    // MAX_HANDSHAKES (4) is full: a 5th new device is rejected.
    assert!(
        pool.admit(id(5), &phone("192.168.1.15:1234".parse().unwrap()), start)
            .is_none()
    );
    // Address deduplication still blocks replacing id(1) with an address owned by id(2).
    assert!(
        pool.admit(
            id(1),
            &phone("192.168.1.12:1234".parse().unwrap()),
            start + Duration::from_millis(100),
        )
        .is_none()
    );
    assert!(!ble1.gate.is_stopped());

    // Replacing id(1) with a fresh mDNS address succeeds even at MAX_HANDSHAKES without disturbing others.
    let upgraded = pool
        .admit(
            id(1),
            &phone("192.168.1.21:1234".parse().unwrap()),
            start + Duration::from_millis(200),
        )
        .unwrap();
    assert!(ble1.gate.is_stopped());
    assert!(!upgraded.gate.is_stopped());
    assert!(!online.gate.is_stopped());
    assert!(!mdns2.gate.is_stopped());
    assert!(!ble3.gate.is_stopped());
    assert!(!mdns4.gate.is_stopped());
    assert_eq!(pool.active.len(), 5);
    assert_eq!(pool.connected(), 1);
}

#[test]
fn probe_cancels_stale_handshake_on_network_change_and_connects_new_endpoint() {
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
    let live = UdpSocket::bind("127.0.0.1:0").unwrap();
    live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let initial = Candidates::from([(id(5), phone(silent.local_addr().unwrap()))]);
    let updated = Candidates::from([(id(5), phone(live.local_addr().unwrap()))]);
    let (tx, rx) = mpsc::channel();
    let handle =
        thread::spawn(move || run_fake_device(PeerKind(1), live, key, leaf, verifying, rx));
    let mut step = 0;
    let report = probe_with(
        &creds,
        Duration::from_secs(3),
        Duration::from_millis(150),
        |stopped, tick| {
            while !stopped() {
                let done = match step {
                    0 => {
                        step = 1;
                        tick(initial.clone(), Signals::default())?
                    }
                    1 => {
                        step = 2;
                        tick(
                            updated.clone(),
                            Signals {
                                network_changed: true,
                                ..Signals::default()
                            },
                        )?
                    }
                    _ => tick(updated.clone(), Signals::default())?,
                };
                if done {
                    break;
                }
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
fn run_with_network_change_cancels_silent_handshake_while_keeping_connected_peer() {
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
    let spawn_peer = |n: u8, name: &str| {
        let key = SigningKey::from_slice(&[n; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([n; 4]);
        let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
        let leaf = test_leaf(&ca, &cn, &key);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let endpoint = Endpoint {
            media: crate::discovery::Medium::Mdns.into(),
            name: Some(name.into()),
            addr: socket.local_addr().unwrap(),
            kind: PeerKind(1),
        };
        let (tx, rx) = mpsc::channel();
        let handle =
            thread::spawn(move || run_fake_device(PeerKind(1), socket, key, leaf, verifying, rx));
        (endpoint, tx, handle)
    };
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (steady_ep, steady_tx, steady_handle) = spawn_peer(6, "steady");
    let (live_ep, live_tx, live_handle) = spawn_peer(5, "recovered");
    let initial = Candidates::from([
        (id(6), steady_ep.clone()),
        (id(5), phone(silent.local_addr().unwrap())),
    ]);
    let switched = Candidates::from([(id(6), steady_ep), (id(5), live_ep)]);
    let stage = Cell::new(0u8);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(5)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            if let Event::Online { devices } = &event {
                match (stage.get(), devices.len()) {
                    (0, 1) => {
                        assert_eq!(devices[0].name.as_deref(), Some("steady"));
                        stage.set(1);
                    }
                    (2, 2) => {
                        assert!(devices.iter().any(|d| d.name.as_deref() == Some("steady")));
                        assert!(
                            devices
                                .iter()
                                .any(|d| d.name.as_deref() == Some("recovered"))
                        );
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
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = match stage.get() {
                    0 => tick(initial.clone(), Signals::default())?,
                    1 => {
                        stage.set(2);
                        tick(
                            switched.clone(),
                            Signals {
                                network_changed: true,
                                ..Signals::default()
                            },
                        )?
                    }
                    _ => tick(switched.clone(), Signals::default())?,
                };
                if done {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(steady_tx);
    drop(live_tx);
    steady_handle.join().unwrap().unwrap();
    live_handle.join().unwrap().unwrap();
    assert_eq!(stage.get(), 3);
    assert!(!events.iter().any(|e| matches!(e, Event::Retry { .. })));
    assert_eq!(events.last(), Some(&Event::Stopped));
}

#[test]
fn failed_ble_backoff_allows_immediate_dial_for_new_mdns_endpoint() {
    let start = Instant::now();
    let mut pool = Pool::default();
    let ble_a = ble_phone("192.168.1.12:1234".parse().unwrap());
    let ble_a2 = ble_phone("192.168.1.13:1234".parse().unwrap());
    let mdns_a = phone("192.168.1.12:1234".parse().unwrap());
    let mdns_b = phone("192.168.1.14:1234".parse().unwrap());
    let mdns_c = phone("192.168.1.15:1234".parse().unwrap());

    let first = pool.schedule(Candidates::from([(id(1), ble_a.clone())]), start);
    assert_eq!(first.len(), 1);
    assert!(
        pool.finish(id(1), first[0].generation, false, start)
            .is_some()
    );

    // Original BLE address, another BLE address, and mDNS with the same address remain blocked.
    assert!(
        pool.schedule(
            Candidates::from([(id(1), ble_a.clone())]),
            start + Duration::from_millis(50),
        )
        .is_empty()
    );
    assert!(
        pool.schedule(
            Candidates::from([(id(1), ble_a2)]),
            start + Duration::from_millis(60),
        )
        .is_empty()
    );
    assert!(
        pool.schedule(
            Candidates::from([(id(1), mdns_a)]),
            start + Duration::from_millis(70),
        )
        .is_empty()
    );

    // Different-address mDNS B gets one immediate dial opportunity during BLE backoff.
    let second = pool.schedule(
        Candidates::from([(id(1), mdns_b.clone())]),
        start + Duration::from_millis(100),
    );
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].endpoint, mdns_b);

    // Repeated mDNS B while active does not re-dial.
    assert!(
        pool.schedule(
            Candidates::from([(id(1), mdns_b.clone())]),
            start + Duration::from_millis(150),
        )
        .is_empty()
    );

    // Once mDNS B fails, backoff applies normally to B, C, and A without bypass.
    assert!(matches!(
        pool.finish(
            id(1),
            second[0].generation,
            false,
            start + Duration::from_millis(200),
        ),
        Some(Event::Retry { delay_secs: 2, .. })
    ));
    for candidate in [&mdns_b, &mdns_c, &ble_a] {
        assert!(
            pool.schedule(
                Candidates::from([(id(1), candidate.clone())]),
                start + Duration::from_millis(500),
            )
            .is_empty()
        );
    }
    // After the 2s backoff expires, mDNS B is schedulable again.
    let after_backoff = pool.schedule(
        Candidates::from([(id(1), mdns_b.clone())]),
        start + Duration::from_millis(2200),
    );
    assert_eq!(after_backoff.len(), 1);

    // Same-tick failure then immediate mDNS B discovery in a fresh pool.
    let mut same_tick = Pool::default();
    let ble_launch = same_tick.admit(id(2), &ble_a, start).unwrap();
    assert!(
        same_tick
            .finish(id(2), ble_launch.generation, false, start)
            .is_some()
    );
    let immediate = same_tick.schedule(Candidates::from([(id(2), mdns_b.clone())]), start);
    assert_eq!(immediate.len(), 1);
    assert_eq!(immediate[0].endpoint, mdns_b);

    // Authenticated BLE disconnect does NOT bypass post-session cooldown for mDNS B.
    let mut authed = Pool::default();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let authed_ble = authed.admit(id(3), &ble_a, start).unwrap();
    assert!(authed.authenticated(
        id(3),
        authed_ble.generation,
        *key.verifying_key(),
        None,
        start
    ));
    assert!(
        authed
            .finish(
                id(3),
                authed_ble.generation,
                false,
                start + Duration::from_millis(10)
            )
            .is_some()
    );
    assert!(
        authed
            .schedule(
                Candidates::from([(id(3), mdns_b)]),
                start + Duration::from_millis(100),
            )
            .is_empty()
    );
}

#[test]
fn probe_and_run_with_bypass_failed_ble_backoff_for_new_mdns_endpoint() {
    use std::cell::Cell;
    let uid = "1234567";
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let verifying = *signer.verifying_key();
    let make_creds = || Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer: signer.clone(),
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let spawn_live = || {
        let key = SigningKey::from_slice(&[5; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([5; 4]);
        let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
        let leaf = test_leaf(&ca, &cn, &key);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let handle =
            thread::spawn(move || run_fake_device(PeerKind(1), socket, key, leaf, verifying, rx));
        (addr, tx, handle)
    };

    // 1. probe_with: BLE loopback endpoint fails route validation before auth (setting BLE backoff),
    //    then mDNS endpoint on a different address connects immediately without waiting for backoff.
    let failed_ble = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (live_addr, tx1, handle1) = spawn_live();
    let ble_candidates = Candidates::from([(id(5), ble_phone(failed_ble.local_addr().unwrap()))]);
    let mdns_candidates = Candidates::from([(id(5), phone(live_addr))]);
    let mut probe_step = 0u8;
    let start = Instant::now();
    let report = probe_with(
        &make_creds(),
        Duration::from_secs(3),
        Duration::from_millis(80),
        |stopped, tick| {
            while !stopped() {
                let done = if probe_step == 0 {
                    probe_step = 1;
                    tick(ble_candidates.clone(), Signals::default())?
                } else {
                    tick(mdns_candidates.clone(), Signals::default())?
                };
                if done {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(tx1);
    handle1.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(start.elapsed() < Duration::from_millis(900));

    // 2. run_with: same flow — BLE fails before auth (emits Retry), then mDNS B connects immediately.
    let (live_addr2, tx2, handle2) = spawn_live();
    let mdns_candidates2 = Candidates::from([(id(5), phone(live_addr2))]);
    let saw_retry = Cell::new(false);
    let saw_connected = Cell::new(false);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(3)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let start_run = Instant::now();
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            match event {
                Event::Retry {
                    reason: Reason::Handshake,
                    ..
                } => saw_retry.set(true),
                Event::Connected => {
                    saw_connected.set(true);
                    stop.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
            Ok(())
        },
        credentials::Cache::simulated(make_creds()),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let current = if saw_retry.get() {
                    mdns_candidates2.clone()
                } else {
                    ble_candidates.clone()
                };
                if tick(current, Signals::default())? {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(tx2);
    handle2.join().unwrap().unwrap();
    assert!(saw_retry.get());
    assert!(saw_connected.get());
    assert!(start_run.elapsed() < Duration::from_millis(900));
}

#[test]
fn network_change_after_authenticated_commit_preserves_session_without_lease() {
    use std::sync::Barrier;
    let start = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let verifying = *key.verifying_key();
    let network = Some(Network::simulated(1));

    // 1. Worker commits auth and queues Update::Authenticated BEFORE scheduler runs network_changed().
    let mut pool = Pool::default();
    let launch1 = pool
        .admit(id(1), &phone("192.168.1.11:1234".parse().unwrap()), start)
        .unwrap();
    let launch2 = pool
        .admit(id(2), &phone("192.168.1.12:1234".parse().unwrap()), start)
        .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let (tx, rx) = mpsc::channel();
    let worker_state = Arc::clone(&launch1.gate);
    let worker_barrier = Arc::clone(&barrier);
    let worker = thread::spawn(move || {
        assert!(worker_state.try_authenticate());
        tx.send((
            id(1),
            launch1.generation,
            Update::Authenticated(verifying, network, start + Duration::from_millis(50)),
        ))
        .unwrap();
        worker_barrier.wait();
    });
    barrier.wait();
    worker.join().unwrap();

    // Scheduler invokes network_changed() BEFORE draining rx.
    pool.network_changed();
    assert!(!launch1.gate.is_stopped());
    assert!(launch2.gate.is_stopped());
    assert!(pool.is_current(id(1), launch1.generation));
    assert!(!pool.is_current(id(2), launch2.generation));
    assert!(pool.recent.is_empty());

    // Now scheduler consumes Update::Authenticated: device 1 connects ONCE and mints NO recovery lease.
    let (uid, generation, Update::Authenticated(peer, net, at)) = rx.recv().unwrap() else {
        panic!("expected authenticated update");
    };
    assert!(pool.authenticated(uid, generation, peer, net, at));
    assert!(!pool.authenticated(uid, generation, peer, net, at));
    assert_eq!(pool.connected(), 1);
    assert!(pool.recent.is_empty());

    // Device 2 (unauthenticated during network_changed) is freed immediately for new network candidates.
    assert!(!launch2.gate.try_authenticate());
    let resumed = pool.schedule(
        Candidates::from([(id(2), phone("192.168.2.12:1234".parse().unwrap()))]),
        start + Duration::from_millis(100),
    );
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].id, id(2));

    // 2. Reverse order: network_changed() runs BEFORE worker commits auth -> worker is cancelled cleanly.
    let mut pool = Pool::default();
    let launch = pool
        .admit(id(3), &phone("192.168.1.13:1234".parse().unwrap()), start)
        .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let worker_state = Arc::clone(&launch.gate);
    let worker_barrier = Arc::clone(&barrier);
    let worker = thread::spawn(move || {
        worker_barrier.wait();
        worker_state.try_authenticate()
    });
    pool.network_changed();
    barrier.wait();
    assert!(!worker.join().unwrap());
    assert!(launch.gate.is_stopped());
    assert_eq!(pool.connected(), 0);
}

#[test]
fn probe_claim_prevents_cancelled_attempt_from_stealing_winner() {
    use std::sync::Barrier;
    let start = Instant::now();

    // 1. Replace completes BEFORE old BLE attempt commits winner -> only new mDNS gen can win.
    let mut pool = Pool::default();
    let claim = Arc::new(ProbeClaim::default());
    let ble = pool
        .admit(
            id(1),
            &ble_phone("192.168.1.12:1234".parse().unwrap()),
            start,
        )
        .unwrap();
    let before_replace = Arc::new(Barrier::new(2));
    let after_replace = Arc::new(Barrier::new(2));
    let old_claim = Arc::clone(&claim);
    let old_state = Arc::clone(&ble.gate);
    let b1 = Arc::clone(&before_replace);
    let b2 = Arc::clone(&after_replace);
    let old_worker = thread::spawn(move || {
        // Simulate old thread already observing cancel == false before replacement happens.
        assert!(!old_state.is_stopped());
        b1.wait();
        b2.wait();
        old_claim.try_claim(ble.generation, &old_state)
    });
    before_replace.wait();
    let mdns = pool
        .admit(
            id(1),
            &phone("192.168.1.14:1234".parse().unwrap()),
            start + Duration::from_millis(100),
        )
        .unwrap();
    after_replace.wait();
    assert!(!old_worker.join().unwrap());
    assert!(!claim.is_claimed());
    assert_eq!(claim.winner(), None);
    assert!(claim.try_claim(mdns.generation, &mdns.gate));
    assert!(claim.is_claimed());
    assert_eq!(claim.winner(), Some(mdns.generation));

    // 2. Old BLE attempt commits winner BEFORE scheduler tries to replace -> replacement is rejected and winner stays alive.
    let mut pool = Pool::default();
    let claim = Arc::new(ProbeClaim::default());
    let ble = pool
        .admit(
            id(1),
            &ble_phone("192.168.1.12:1234".parse().unwrap()),
            start,
        )
        .unwrap();
    let committed = Arc::new(Barrier::new(2));
    let old_claim = Arc::clone(&claim);
    let old_state = Arc::clone(&ble.gate);
    let c1 = Arc::clone(&committed);
    let winner_worker = thread::spawn(move || {
        let won = old_claim.try_claim(ble.generation, &old_state);
        c1.wait();
        won
    });
    committed.wait();
    assert!(winner_worker.join().unwrap());
    assert!(
        pool.admit(
            id(1),
            &phone("192.168.1.14:1234".parse().unwrap()),
            start + Duration::from_millis(100),
        )
        .is_none()
    );
    assert!(!ble.gate.is_stopped());
    assert_eq!(claim.winner(), Some(ble.generation));

    // 3. Multiple devices racing concurrently -> strictly one winner.
    let mut pool = Pool::default();
    let claim = Arc::new(ProbeClaim::default());
    let race = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (1u8..=4)
        .map(|n| {
            let launch = pool
                .admit(
                    id(n),
                    &phone(SocketAddr::from(([192, 168, 1, 20 + n], 1234))),
                    start,
                )
                .unwrap();
            let c = Arc::clone(&claim);
            let b = Arc::clone(&race);
            thread::spawn(move || {
                b.wait();
                c.try_claim(launch.generation, &launch.gate)
            })
        })
        .collect();
    let wins = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|&won| won)
        .count();
    assert_eq!(wins, 1);
    assert!(claim.is_claimed());
    assert!(claim.winner().is_some());
}

#[test]
fn network_change_cancelling_last_handshake_restores_searching_event() {
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let make_creds = || Credentials {
        uid: "1234567".into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer: signer.clone(),
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let silent1 = UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent2 = UdpSocket::bind("127.0.0.1:0").unwrap();
    let initial = Candidates::from([(id(5), phone(silent1.local_addr().unwrap()))]);
    let immediate_new = Candidates::from([(id(6), phone(silent2.local_addr().unwrap()))]);

    // 1. Unique handshake cancelled by network change + repeated empty snapshots -> restores Searching once.
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(3)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    let mut step = 0u8;
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(make_creds()),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = match step {
                    0 => {
                        step = 1;
                        tick(initial.clone(), Signals::default())?
                    }
                    1 => {
                        step = 2;
                        tick(
                            Candidates::new(),
                            Signals {
                                network_changed: true,
                                ..Signals::default()
                            },
                        )?
                    }
                    2 => {
                        step = 3;
                        tick(Candidates::new(), Signals::default())?
                    }
                    _ => {
                        stop.store(true, Ordering::Relaxed);
                        tick(Candidates::new(), Signals::default())?
                    }
                };
                if done {
                    break;
                }
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        events,
        [
            Event::Searching,
            Event::Connecting,
            Event::Searching,
            Event::Stopped,
        ]
    );

    // 2. Network change with an immediate candidate on the new network stays Connecting without Searching flicker.
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(3)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    let mut step = 0u8;
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(make_creds()),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = match step {
                    0 => {
                        step = 1;
                        tick(initial.clone(), Signals::default())?
                    }
                    1 => {
                        step = 2;
                        tick(
                            immediate_new.clone(),
                            Signals {
                                network_changed: true,
                                ..Signals::default()
                            },
                        )?
                    }
                    _ => {
                        stop.store(true, Ordering::Relaxed);
                        tick(immediate_new.clone(), Signals::default())?
                    }
                };
                if done {
                    break;
                }
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        events,
        [Event::Searching, Event::Connecting, Event::Stopped]
    );

    // 3. Expired credentials keep PreparingCredentials across empty snapshots without flickering back to Searching.
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(3)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    let mut step = 0u8;
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated_expired(make_creds()),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = match step {
                    0 => {
                        step = 1;
                        tick(Candidates::new(), Signals::default())?
                    }
                    1 => {
                        step = 2;
                        tick(
                            Candidates::new(),
                            Signals {
                                network_changed: true,
                                ..Signals::default()
                            },
                        )?
                    }
                    _ => {
                        stop.store(true, Ordering::Relaxed);
                        tick(Candidates::new(), Signals::default())?
                    }
                };
                if done {
                    break;
                }
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        events,
        [
            Event::Searching,
            Event::PreparingCredentials,
            Event::Stopped
        ]
    );

    // 4. With an online peer already connected, cancelling another handshake + empty snapshot stays Connected.
    let uid = "1234567";
    let verifying = *signer.verifying_key();
    let key = SigningKey::from_slice(&[8; 32]).unwrap();
    let did = URL_SAFE_NO_PAD.encode([8; 4]);
    let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
    let leaf = test_leaf(&ca, &cn, &key);
    let live = UdpSocket::bind("127.0.0.1:0").unwrap();
    live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let live_ep = Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: Some("online".into()),
        addr: live.local_addr().unwrap(),
        kind: PeerKind(1),
    };
    let (live_tx, live_rx) = mpsc::channel();
    let live_handle =
        thread::spawn(move || run_fake_device(PeerKind(1), live, key, leaf, verifying, live_rx));
    let both = Candidates::from([
        (id(8), live_ep),
        (id(5), phone(silent1.local_addr().unwrap())),
    ]);
    let connected_flag = std::cell::Cell::new(false);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(4)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    let mut step = 0u8;
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            if matches!(event, Event::Connected) {
                connected_flag.set(true);
            }
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(make_creds()),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = if !connected_flag.get() {
                    tick(both.clone(), Signals::default())?
                } else {
                    match step {
                        0 => {
                            step = 1;
                            tick(
                                Candidates::new(),
                                Signals {
                                    network_changed: true,
                                    ..Signals::default()
                                },
                            )?
                        }
                        1 => {
                            step = 2;
                            tick(Candidates::new(), Signals::default())?
                        }
                        _ => {
                            stop.store(true, Ordering::Relaxed);
                            tick(Candidates::new(), Signals::default())?
                        }
                    }
                };
                if done {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(live_tx);
    live_handle.join().unwrap().unwrap();
    let connected_pos = events
        .iter()
        .position(|e| matches!(e, Event::Connected))
        .unwrap();
    assert!(!events[connected_pos + 1..].iter().any(|e| matches!(
        e,
        Event::Searching | Event::Connecting | Event::Retry { .. }
    )));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Connected))
            .count(),
        1
    );
}

#[test]
fn upgraded_mdns_candidate_is_not_starved_under_handshake_saturation() {
    let start = Instant::now();
    let mut pool = Pool::default();
    let ble_ep = ble_phone("192.168.1.1:1234".parse().unwrap());
    let upgraded_mdns = phone("192.168.1.101:1234".parse().unwrap());

    // Device 1 fails BLE handshake at t=0.
    let initial = pool.schedule(Candidates::from([(id(1), ble_ep)]), start);
    assert_eq!(initial.len(), 1);
    assert!(
        pool.finish(id(1), initial[0].generation, false, start)
            .is_some()
    );

    // 12 silent mDNS peers plus upgraded Device 1 compete for 4 handshake slots.
    let mut candidates: Candidates = (2u8..=13)
        .map(|n| (id(n), phone(SocketAddr::from(([192, 168, 1, n], 1234)))))
        .collect();
    // Fill all 4 handshake slots before Device 1 upgrades to mDNS at t=100ms.
    let mut in_flight = pool.schedule(candidates.clone(), start);
    assert_eq!(in_flight.len(), MAX_HANDSHAKES);
    candidates.insert(id(1), upgraded_mdns);
    assert!(
        pool.schedule(candidates.clone(), start + Duration::from_millis(100))
            .is_empty()
    );

    let mut counts = BTreeMap::new();
    for launch in &in_flight {
        *counts.entry(launch.id).or_insert(0usize) += 1;
    }
    for round in 1..=15u64 {
        let now = start + Duration::from_secs(round * 20);
        for launch in in_flight.drain(..) {
            assert!(
                pool.finish(launch.id, launch.generation, false, now)
                    .is_some()
            );
        }
        in_flight = pool.schedule(candidates.clone(), now);
        assert_eq!(in_flight.len(), MAX_HANDSHAKES);
        for launch in &in_flight {
            *counts.entry(launch.id).or_insert(0usize) += 1;
        }
    }
    assert!(
        counts.get(&id(1)).copied().unwrap_or(0) > 0,
        "upgraded mDNS candidate was starved: {counts:?}"
    );
    for n in 1u8..=13 {
        assert!(
            counts.get(&id(n)).copied().unwrap_or(0) > 0,
            "device {n} was starved: {counts:?}"
        );
    }
}

#[test]
fn hidden_mdns_hides_name_on_inflight_ble_handshake_online_event() {
    let now = Instant::now();
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let mut pool = Pool::default();
    let mut ble_ep = ble_phone("192.168.1.150:1234".parse().unwrap());
    ble_ep.name = Some("nearby".into());

    let launches = pool.schedule(Candidates::from([(id(1), ble_ep.clone())]), now);
    assert_eq!(launches.len(), 1);
    // Discovery now reports name=None (from portless hidden mDNS) on the same BLE endpoint.
    let mut hidden_ep = ble_ep;
    hidden_ep.name = None;
    assert!(
        pool.schedule(
            Candidates::from([(id(1), hidden_ep)]),
            now + Duration::from_millis(100),
        )
        .is_empty()
    );
    assert!(pool.authenticated(
        id(1),
        launches[0].generation,
        *key.verifying_key(),
        None,
        now + Duration::from_millis(200),
    ));
    let Event::Online { devices } = pool.online() else {
        panic!("expected online event");
    };
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, None);

    // Connected session receiving portless hidden mDNS (absent from candidates, present in hidden_names)
    // clears its displayed name without dropping the session, and withdrawal of hidden flag restores public name.
    let mut pool = Pool::default();
    let mut mdns_ep = phone("192.168.1.10:1234".parse().unwrap());
    mdns_ep.name = Some("Mi1".into());
    let net = Some(Network::simulated(1));
    let launch = pool.admit(id(2), &mdns_ep, now).unwrap();
    assert!(pool.authenticated(id(2), launch.generation, *key.verifying_key(), net, now));
    assert_eq!(
        pool.online(),
        Event::Online {
            devices: vec![crate::Device {
                name: Some("Mi1".into()),
                device_type: 1,
            }],
        }
    );
    // Broadcast simply withdraws (neither in candidates nor in hidden_names) -> preserves name.
    assert!(!pool.sync_display_names(&Candidates::new(), &BTreeSet::new()));
    assert_eq!(
        pool.online(),
        Event::Online {
            devices: vec![crate::Device {
                name: Some("Mi1".into()),
                device_type: 1,
            }],
        }
    );
    // Portless hidden mDNS arrives (not in candidates, present in hidden_names) -> clears name on both active and recent.
    assert!(pool.sync_display_names(&Candidates::new(), &BTreeSet::from([id(2)])));
    assert_eq!(pool.connected(), 1);
    assert!(!launch.gate.is_stopped());
    assert_eq!(
        pool.online(),
        Event::Online {
            devices: vec![crate::Device {
                name: None,
                device_type: 1,
            }],
        }
    );
    assert_eq!(pool.recent[&id(2)].display_name, None);
    // Even if hidden broadcast subsequently withdraws with no public source, name stays hidden (never resurrects).
    assert!(!pool.sync_display_names(&Candidates::new(), &BTreeSet::new()));
    assert_eq!(pool.recent[&id(2)].display_name, None);
    // Historical recovery dial from recent must NOT re-expose previously hidden name.
    assert!(
        pool.finish(
            id(2),
            launch.generation,
            true,
            now + Duration::from_secs(120)
        )
        .is_some()
    );
    let (recovered, _) = pool
        .after_discovery(
            Browse::Observing { first: now },
            &Candidates::new(),
            now + Duration::from_secs(121),
            |_| net,
        )
        .unwrap();
    assert!(pool.authenticated(
        recovered.id,
        recovered.generation,
        *key.verifying_key(),
        net,
        now + Duration::from_secs(121),
    ));
    assert_eq!(
        pool.online(),
        Event::Online {
            devices: vec![crate::Device {
                name: None,
                device_type: 1,
            }],
        }
    );
    // Once a public advertisement returns without hidden flag, displayed name restores cleanly.
    assert!(pool.sync_display_names(&Candidates::from([(id(2), mdns_ep)]), &BTreeSet::new()));
    assert_eq!(
        pool.online(),
        Event::Online {
            devices: vec![crate::Device {
                name: Some("Mi1".into()),
                device_type: 1,
            }],
        }
    );
}

#[test]
fn run_with_syncs_hidden_name_to_online_events_without_reconnecting() {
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
    let key = SigningKey::from_slice(&[5; 32]).unwrap();
    let did = URL_SAFE_NO_PAD.encode([5; 4]);
    let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
    let leaf = test_leaf(&ca, &cn, &key);
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let named_ep = Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: Some("nearby".into()),
        addr: socket.local_addr().unwrap(),
        kind: PeerKind(1),
    };
    let restored_ep = Endpoint {
        name: Some("Mi1".into()),
        ..named_ep.clone()
    };
    let (tx, rx) = mpsc::channel();
    let handle =
        thread::spawn(move || run_fake_device(PeerKind(1), socket, key, leaf, verifying, rx));
    let stage = Cell::new(0u8);
    let stop = AtomicBool::new(false);
    let limits = Limits {
        target: ConnectionTarget::Auto,
        until: Some(Instant::now() + Duration::from_secs(5)),
        idle: Duration::from_secs(5),
        stop: &stop,
    };
    let mut events = Vec::new();
    run_with(
        &limits,
        false.into(),
        &mut |event| {
            if let Event::Online { devices } = &event {
                match (stage.get(), devices.first().and_then(|d| d.name.as_deref())) {
                    (0, Some("nearby")) => stage.set(1),
                    (2, None) => stage.set(3),
                    (4, Some("Mi1")) => stage.set(5),
                    (5, None) => {
                        stage.set(6);
                        stop.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            events.push(event);
            Ok(())
        },
        credentials::Cache::simulated(creds),
        None,
        |_, stopped, tick| {
            while !stopped() {
                let done = match stage.get() {
                    0 => tick(
                        Candidates::from([(id(5), named_ep.clone())]),
                        Signals::default(),
                    )?,
                    1 => {
                        stage.set(2);
                        // Portless hidden mDNS: absent from candidates, present in hidden_names.
                        tick(
                            Candidates::new(),
                            Signals {
                                hidden_names: BTreeSet::from([id(5)]),
                                ..Signals::default()
                            },
                        )?
                    }
                    2 => tick(
                        Candidates::new(),
                        Signals {
                            hidden_names: BTreeSet::from([id(5)]),
                            ..Signals::default()
                        },
                    )?,
                    3 => {
                        stage.set(4);
                        tick(
                            Candidates::from([(id(5), restored_ep.clone())]),
                            Signals::default(),
                        )?
                    }
                    5 => tick(
                        Candidates::new(),
                        Signals {
                            names_incomplete: true,
                            ..Signals::default()
                        },
                    )?,
                    _ => tick(
                        Candidates::from([(id(5), restored_ep.clone())]),
                        Signals::default(),
                    )?,
                };
                if done {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();
    drop(tx);
    handle.join().unwrap().unwrap();
    assert_eq!(stage.get(), 6);
    // Stayed connected throughout: exactly 1 Connected event and zero Retry events.
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Connected))
            .count(),
        1
    );
    assert!(!events.iter().any(|e| matches!(e, Event::Retry { .. })));
    let online_names: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Online { devices } => Some(devices.first().and_then(|d| d.name.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        online_names,
        [Some("nearby".into()), None, Some("Mi1".into()), None]
    );
}

#[test]
fn mdns_replacement_cancels_ble_gate_before_initial_send() {
    use std::sync::Barrier;
    let start = Instant::now();
    let old_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    old_sock
        .set_read_timeout(Some(Duration::from_millis(120)))
        .unwrap();
    let new_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    new_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut pool = Pool::default();
    let ble_launch = pool
        .admit(id(1), &ble_phone(old_sock.local_addr().unwrap()), start)
        .unwrap();

    let before_replace = Arc::new(Barrier::new(2));
    let after_replace = Arc::new(Barrier::new(2));
    let old_gate = Arc::clone(&ble_launch.gate);
    let old_addr = old_sock.local_addr().unwrap();
    let b1 = Arc::clone(&before_replace);
    let b2 = Arc::clone(&after_replace);
    let ble_worker = thread::spawn(move || {
        // Simulate BLE worker having already passed a pre-check before mDNS supersedes it.
        assert!(!old_gate.is_stopped());
        b1.wait();
        b2.wait();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(old_addr).unwrap();
        old_gate.send_if_active(|| false, || sock.send(b"ble-initial"))
    });

    before_replace.wait();
    let mdns_launch = pool
        .admit(
            id(1),
            &phone(new_sock.local_addr().unwrap()),
            start + Duration::from_millis(100),
        )
        .unwrap();
    after_replace.wait();

    assert!(ble_worker.join().unwrap().is_none());
    let mut buf = [0u8; 64];
    assert!(old_sock.recv_from(&mut buf).is_err());

    // Replacement mDNS attempt sends normally on its new endpoint.
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.connect(new_sock.local_addr().unwrap()).unwrap();
    assert!(
        mdns_launch
            .gate
            .send_if_active(|| false, || sock.send(b"mdns-initial"))
            .unwrap()
            .is_ok()
    );
    let (len, _) = new_sock.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..len], b"mdns-initial");
}

#[test]
fn autoprobe_missing_logical_channel_does_not_claim_winner_and_allows_second_device() {
    use crate::lyra::tests::run_fake_device_missing_channel;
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

    let make_peer = |seed: u8| {
        let key = SigningKey::from_slice(&[seed; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([seed; 4]);
        let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
        let leaf = test_leaf(&ca, &cn, &key);
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let addr = sock.local_addr().unwrap();
        (key, leaf, sock, addr)
    };

    let (key_a, leaf_a, sock_a, addr_a) = make_peer(11);
    let (key_b, leaf_b, sock_b, addr_b) = make_peer(12);
    let (stop_a, rx_a) = mpsc::channel();
    let (stop_b, rx_b) = mpsc::channel();
    let (a_done_tx, a_done_rx) = mpsc::channel();

    let handle_a = thread::spawn(move || {
        let res =
            run_fake_device_missing_channel(PeerKind(1), sock_a, key_a, leaf_a, verifying, rx_a);
        let _ = a_done_tx.send(());
        res
    });
    let handle_b = thread::spawn(move || {
        // Wait until device A has already sent its bad accept response before device B accepts.
        let _ = a_done_rx.recv_timeout(Duration::from_secs(2));
        run_fake_device(PeerKind(1), sock_b, key_b, leaf_b, verifying, rx_b)
    });

    let candidates = Candidates::from([(id(11), phone(addr_a)), (id(12), phone(addr_b))]);
    let report = probe_with(
        &creds,
        Duration::from_secs(5),
        Duration::from_millis(200),
        |stopped, tick| {
            while !stopped() && !tick(candidates.clone(), Signals::default())? {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
    )
    .unwrap();

    drop(stop_a);
    drop(stop_b);
    handle_a.join().unwrap().unwrap();
    handle_b.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
}

#[test]
fn autoprobe_final_ack_send_failure_allows_second_device_to_win() {
    use crate::lyra::exchange_with_final_ack;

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

    let make_peer = |seed: u8| {
        let key = SigningKey::from_slice(&[seed; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([seed; 4]);
        let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
        let leaf = test_leaf(&ca, &cn, &key);
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let addr = sock.local_addr().unwrap();
        (key, leaf, sock, addr)
    };

    let (key_a, leaf_a, sock_a, addr_a) = make_peer(21);
    let (key_b, leaf_b, sock_b, addr_b) = make_peer(22);
    let (stop_a, rx_a) = mpsc::channel();
    let (stop_b, rx_b) = mpsc::channel();
    let (a_failed_tx, a_failed_rx) = mpsc::channel();
    let a_failed_tx = std::sync::Mutex::new(Some(a_failed_tx));
    let handle_a =
        thread::spawn(move || run_fake_device(PeerKind(1), sock_a, key_a, leaf_a, verifying, rx_a));
    let handle_b = thread::spawn(move || {
        let _ = a_failed_rx.recv_timeout(Duration::from_secs(2));
        run_fake_device(PeerKind(1), sock_b, key_b, leaf_b, verifying, rx_b)
    });

    let candidates = Candidates::from([(id(21), phone(addr_a)), (id(22), phone(addr_b))]);
    let report = probe_with_exchange(
        &creds,
        Duration::from_secs(5),
        Duration::from_millis(200),
        |stopped, tick| {
            while !stopped() && !tick(candidates.clone(), Signals::default())? {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
        |creds, endpoint, lifetime| {
            let addr = endpoint.addr;
            exchange_with_final_ack(creds, endpoint, lifetime, |transport, packet| {
                if addr == addr_a {
                    if let Some(tx) = a_failed_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    Err(anyhow::anyhow!("simulated final ack send failure"))
                } else {
                    transport.send(packet)
                }
            })
        },
    )
    .unwrap();

    drop(stop_a);
    drop(stop_b);
    handle_a.join().unwrap().unwrap();
    handle_b.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
}

#[test]
fn autoprobe_simultaneous_authentications_elect_exactly_one_winner() {
    use crate::lyra::exchange_with_final_ack;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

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

    const COUNT: usize = 4;
    let mut candidates = Candidates::new();
    let mut peers = Vec::new();
    for i in 0..COUNT {
        let seed = 31u8 + i as u8;
        let key = SigningKey::from_slice(&[seed; 32]).unwrap();
        let did = URL_SAFE_NO_PAD.encode([seed; 4]);
        let cn = format!("lyra.{}.{did}.1", test_owner(&did, uid));
        let leaf = test_leaf(&ca, &cn, &key);
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let addr = sock.local_addr().unwrap();
        let (stop, rx) = mpsc::channel();
        let handle =
            thread::spawn(move || run_fake_device(PeerKind(1), sock, key, leaf, verifying, rx));
        candidates.insert(id(seed), phone(addr));
        peers.push((stop, handle));
    }

    let ack_sends = Arc::new(AtomicUsize::new(0));
    let report = probe_with_exchange(
        &creds,
        Duration::from_secs(5),
        Duration::from_millis(200),
        |stopped, tick| {
            while !stopped() && !tick(candidates.clone(), Signals::default())? {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        },
        |creds, endpoint, lifetime| {
            let ack_sends = Arc::clone(&ack_sends);
            exchange_with_final_ack(creds, endpoint, lifetime, move |transport, packet| {
                ack_sends.fetch_add(1, Ordering::SeqCst);
                transport.send(packet)
            })
        },
    )
    .unwrap();

    for (stop, handle) in peers {
        drop(stop);
        let _ = handle.join().unwrap();
    }
    assert!(report.authenticated && report.logical_accepted);
    assert_eq!(
        ack_sends.load(Ordering::SeqCst),
        1,
        "exactly one winner may commit and send final ACK"
    );

    // Deterministic barrier contention: N threads race try_claim_with simultaneously.
    let claim = Arc::new(ProbeClaim::default());
    let start_race = Arc::new(Barrier::new(COUNT));
    let committed_sends = Arc::new(AtomicUsize::new(0));
    let mut racers = Vec::new();
    for generation in 1..=COUNT as u64 {
        let claim = Arc::clone(&claim);
        let barrier = Arc::clone(&start_race);
        let sends = Arc::clone(&committed_sends);
        racers.push(thread::spawn(move || {
            let gate = HandshakeGate::new();
            barrier.wait();
            claim
                .try_claim_with(
                    generation,
                    &gate,
                    || false,
                    || {
                        sends.fetch_add(1, Ordering::SeqCst);
                        Ok::<(), ()>(())
                    },
                )
                .unwrap()
        }));
    }
    let winners: usize = racers
        .into_iter()
        .map(|h| usize::from(h.join().unwrap()))
        .sum();
    assert_eq!(winners, 1);
    assert_eq!(committed_sends.load(Ordering::SeqCst), 1);
    assert!(claim.winner().is_some());
}

#[test]
fn winner_commit_races_cleanly_with_network_change_and_cancel() {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    for round in 0..32u64 {
        let start = Instant::now();
        let mut pool = Pool::default();
        let launch = pool
            .admit(id(1), &phone("192.168.1.50:1234".parse().unwrap()), start)
            .unwrap();
        let claim = Arc::new(ProbeClaim::default());
        let sent = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));

        let worker_claim = Arc::clone(&claim);
        let worker_gate = Arc::clone(&launch.gate);
        let worker_sent = Arc::clone(&sent);
        let worker_barrier = Arc::clone(&barrier);
        let generation = launch.generation;

        let commit = thread::spawn(move || {
            worker_barrier.wait();
            worker_claim
                .try_claim_with(
                    generation,
                    &worker_gate,
                    || false,
                    || {
                        worker_sent.fetch_add(1, Ordering::SeqCst);
                        Ok::<(), ()>(())
                    },
                )
                .unwrap()
        });

        barrier.wait();
        if round % 2 == 0 {
            pool.network_changed();
        } else {
            pool.cancel_attempt(launch.id, launch.generation);
        }
        let won = commit.join().unwrap();
        let sent_count = sent.load(Ordering::SeqCst);
        if won {
            assert_eq!(sent_count, 1);
            assert_eq!(claim.winner(), Some(generation));
            assert!(!launch.gate.try_cancel_handshake());
            assert!(pool.is_current(launch.id, generation));
        } else {
            assert_eq!(sent_count, 0);
            assert_eq!(claim.winner(), None);
            assert!(!claim.is_claimed());
            assert!(launch.gate.is_stopped());
            assert!(!pool.is_current(launch.id, generation));
        }
    }
}
