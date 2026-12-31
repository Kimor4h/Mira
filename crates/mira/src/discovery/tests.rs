use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use mdns_sd::{IfKind, ServiceInfo};
use std::collections::HashMap;

fn read_ad(raw: &[u8]) -> Option<advertisement::Advertisement> {
    advertisement::decode(STANDARD.encode(raw).as_bytes())
}

#[test]
fn hidden_names_still_require_complete_optional_sections() {
    for (flags, width) in [0, 2, 2, 4, 3, 5, 5, 7].into_iter().enumerate() {
        let mut record = vec![0, flags as u8 | 8, 3, 9, 8, 7, 6];
        for _ in 0..width {
            assert!(read_ad(&record).is_none());
            record.push(0xff);
        }
        record.extend([2, 1, 0xff, 10, 3, 1, 0xab, 0xcd]);
        let ad = read_ad(&record).unwrap();
        assert_eq!(ad.name, None);
        assert_eq!(ad.port.unwrap().get(), 0xabcd);
    }
}

#[test]
fn presence_length_depends_only_on_defined_bits() {
    for (mask, width) in [
        (0, 0),
        (1, 1),
        (8, 2),
        (9, 3),
        (16, 1),
        (17, 2),
        (24, 3),
        (25, 4),
    ] {
        for len in 0..=5 {
            let mut record = vec![0, 0, 4, 1, 9, 2, 8, 0, len + 1, mask | 0xe6];
            record.extend(vec![0; usize::from(len)]);
            assert_eq!(
                read_ad(&record).is_some(),
                len >= width,
                "mask={mask}, len={len}"
            );
        }
    }
}

#[test]
fn repeated_fields_distinguish_missing_values_from_explicit_clears() {
    let mut raw = vec![0, 0, 7, 6, 5, 4, 3, 2, 1, b'Q', 10, 3, 1, 0, 42];
    raw.extend([2, 3, b' ', b'Z', b' ', 10, 2, 1, 99, 10, 3, 0, 0, 99]);
    let ad = read_ad(&raw).unwrap();
    assert_eq!(ad.name.as_deref(), Some("Z"));
    assert_eq!(ad.port.unwrap().get(), 42);
    raw.extend([2, 1, b' ', 10, 3, 1, 0, 0]);
    let cleared = read_ad(&raw).unwrap();
    assert_eq!((cleared.name, cleared.port), (None, None));
}

#[test]
fn txt_limit_counts_encoded_bytes_even_for_well_formed_unknown_tags() {
    let mut record = vec![0, 0, 3, 8, 6, 4, 2];
    for _ in 0..12 {
        record.extend([77, 253]);
        record.extend([0; 253]);
    }
    record.extend([78, 3, 1, 2, 3]);
    assert_eq!(STANDARD.encode(&record).len(), 4096);
    assert!(read_ad(&record).is_some());
    record.extend([78, 0]);
    assert!(read_ad(&record).is_none());
}

fn broadcast(flags: u16, label: &[u8]) -> Vec<u8> {
    let mut record = flags.to_be_bytes().to_vec();
    record.push(1);
    record.extend(*b"Orca");
    record.extend([2, u8::try_from(label.len()).unwrap()]);
    record.extend_from_slice(label);
    record.extend([10, 3, 1]);
    record.extend(42_731u16.to_be_bytes());
    record
}

fn phone() -> Vec<u8> {
    broadcast(0, b"Mi1")
}

fn service(instance: &str, address: &str, data: &[u8]) -> ServiceInfo {
    let properties = HashMap::from([("appdata".to_owned(), STANDARD.encode(data))]);
    ServiceInfo::new(SERVICE, instance, "test.local.", address, 1234, properties).unwrap()
}

fn resolved(instance: &str, address: &str, data: &[u8]) -> ServiceEvent {
    ServiceEvent::ServiceResolved(Box::new(
        service(instance, address, data).as_resolved_service(),
    ))
}

#[test]
fn decode_optional_fields_unknown_tags_and_unicode() {
    let mut data = vec![
        0, 7, 1, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 99, 1, 0, 10, 3, 1, 1, 2, 2, 6,
    ];
    data.extend_from_slice("手机".as_bytes());
    let ad = advertisement::decode(STANDARD.encode(data).as_bytes()).unwrap();
    assert_eq!(ad.kind, 1);
    assert_eq!(ad.name.as_deref(), Some("手机"));
    assert_eq!(ad.port.unwrap().get(), 258);
}

#[test]
fn opaque_name_is_hidden() {
    let opaque = [0xf5, 0xff, 0x80];
    assert!(read_ad(&broadcast(0, &opaque)).is_none());
    for label in [opaque.as_slice(), b"visible"] {
        let hidden = read_ad(&broadcast(8, label)).unwrap();
        assert_eq!(hidden.name, None);
        assert_eq!(hidden.id, *b"Orca");
        assert_eq!(hidden.port.unwrap().get(), 42_731);
    }
}

#[test]
fn empty_or_truncated_optional_port_fields_are_ignored() {
    for port_field in [&[10u8, 0][..], &[10, 1, 1][..], &[10, 2, 1, 1][..]] {
        let mut data = vec![0, 0, 1, 1, 2, 3, 4];
        data.extend_from_slice(port_field);
        data.extend_from_slice(&[2, 3, b'M', b'i', b'1']);
        let ad = advertisement::decode(STANDARD.encode(data).as_bytes()).unwrap();
        assert_eq!(ad.name.as_deref(), Some("Mi1"), "{port_field:?}");
        assert!(ad.port.is_none(), "{port_field:?}");
    }
}

#[test]
fn malformed_records_and_terminal_controls_are_rejected() {
    assert!(advertisement::decode(b"!not-base64").is_none());
    assert!(advertisement::decode(&[b'A'; 4100]).is_none());
    for slice in [
        &phone()[..6],  // incomplete device ID
        &phone()[..8],  // missing name length
        &phone()[..11], // partial name
        &phone()[..15], // partial port
        &[0, 7, 1, 0, 0, 0, 0][..],
        &[0, 0, 1, 0, 0, 0, 0, 0, 1, 25],
        &[0, 0, 1, 0, 0, 0, 0, 2, 1, 27],
    ] {
        assert!(
            advertisement::decode(STANDARD.encode(slice).as_bytes()).is_none(),
            "{slice:?}"
        );
    }
}

#[test]
fn local_records_are_not_phones() {
    let local = HashSet::from(["192.0.2.1".parse().unwrap()]);
    let mut state = BrowseState::default();
    for (label, ip) in [
        ("pc", "192.0.2.1"),
        ("loop", "127.0.0.1"),
        ("mapped", "::ffff:192.0.2.1"),
    ] {
        state.observe(resolved(label, ip, &phone()), &local);
    }
    let report = state.snapshot(1);
    assert_eq!(report.local, 3);
    assert!(report.devices.is_empty());
}

#[test]
fn distinct_services_merge_and_withdraw_by_instance() {
    let mut state = BrowseState::default();
    let local = HashSet::new();
    let key = format!("one.{SERVICE}");
    state.observe(
        ServiceEvent::ServiceFound(SERVICE.into(), key.clone()),
        &local,
    );
    state.observe(resolved("one", "192.168.1.3", &phone()), &local);
    state.observe(resolved("two", "fd00::1", &phone()), &local);
    state.observe(resolved("other", "192.168.1.5", &phone()), &local);
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), key.to_uppercase()),
        &local,
    );
    assert_eq!(state.mdns.len(), 2);
    let report = state.snapshot(1);
    assert_eq!(report.unresolved, 0);
    assert_eq!(
        serde_json::to_string(&report.devices).unwrap(),
        r#"[{"name":"Mi1","device_type":1}]"#
    );
}

#[test]
fn diagnostics_preserve_different_reasons_for_empty_results() {
    let mut state = BrowseState::default();
    let local = HashSet::new();
    state.observe(
        ServiceEvent::ServiceFound(SERVICE.into(), "pending".into()),
        &local,
    );
    state.observe(resolved("noport", "192.0.2.5", &phone()[..7]), &local);
    state.observe(resolved("bad", "192.0.2.6", &phone()[..4]), &local);
    let report = state.snapshot(1);
    assert_eq!(
        (report.unresolved, report.invalid, report.missing_endpoint),
        (1, 1, 1)
    );
    assert!(report.devices.is_empty());
    assert!(report.hint().contains("格式"));
    assert!(Report::default().hint().contains("非回环"));
    let legacy_ble = Report {
        interfaces: 1,
        mdns_ipv4: 1,
        ble_available: true,
        ble_extended: Some(false),
        ..Report::default()
    };
    assert!(legacy_ble.hint().contains("BLE 5.0 扩展广播"));
}

#[test]
fn full_browser_accepts_updates_and_reuses_removed_slots() {
    let mut state = BrowseState::default();
    let local = HashSet::new();
    for i in 0..64 {
        state.observe(
            ServiceEvent::ServiceFound(SERVICE.into(), format!("item{i}.{SERVICE}")),
            &local,
        );
    }
    state.observe(resolved("extra", "192.168.1.2", &phone()), &local);
    assert_eq!(state.snapshot(1).unresolved, 64);
    assert!(state.snapshot(1).devices.is_empty());
    state.observe(resolved("ITEM0", "192.168.1.2", &phone()), &local);
    assert_eq!(state.snapshot(1).unresolved, 63);
    assert_eq!(state.snapshot(1).devices.len(), 1);
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("item0.{SERVICE}")),
        &local,
    );
    assert!(state.snapshot(1).devices.is_empty());
    state.observe(resolved("extra", "192.168.1.2", &phone()), &local);
    assert_eq!(state.snapshot(1).devices.len(), 1);
}

#[test]
fn failed_watch_callback_does_not_consume_the_change() {
    let mut state = BrowseState::default();
    state.observe(resolved("phone", "192.168.1.2", &phone()), &HashSet::new());
    let mut previous = Vec::new();
    let error = state
        .notify_if_changed(
            &mut previous,
            &mut |_| Err(io::ErrorKind::BrokenPipe.into()),
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(previous.is_empty());
    state
        .notify_if_changed(&mut previous, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(previous, state.snapshot(1).devices);
}

#[test]
fn watch_ignores_duplicates_and_emits_removal() {
    let mut state = BrowseState::default();
    let mut previous = Vec::new();
    let mut lengths = Vec::new();
    let event = resolved("test", "192.168.1.3", &phone());
    for change in [
        event.clone(),
        event,
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("test.{SERVICE}")),
    ] {
        state.observe(change, &HashSet::new());
        state
            .notify_if_changed(&mut previous, &mut |devices| {
                lengths.push(devices.len());
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(lengths, [1, 0]);
}

#[test]
fn same_id_and_name_across_types_do_not_merge_or_select_silently() {
    let mut state = BrowseState::default();
    state.observe(resolved("a", "192.168.1.3", &phone()), &HashSet::new());
    assert!(state.named_peer("Mi1").unwrap().is_some());
    let mut tablet = phone();
    tablet[2] = 2;
    state.observe(resolved("b", "192.168.1.4", &tablet), &HashSet::new());
    assert_eq!(state.snapshot(1).devices.len(), 2);
    assert_eq!(state.candidates().len(), 2);
    assert!(state.named_peer("Mi1").is_err());
}

#[test]
fn all_remote_lyra_types_with_usable_endpoints_are_candidates() {
    let mut state = BrowseState::default();
    for kind in [1, 2, 14, 99] {
        let mut data = phone();
        data[2] = kind;
        state.observe(
            resolved(&format!("peer{kind}"), &format!("192.168.1.{kind}"), &data),
            &HashSet::new(),
        );
    }
    assert_eq!(state.snapshot(1).devices.len(), 4);
    assert_eq!(state.candidates().len(), 4);
    assert!(state.named_peer("Mi1").is_err());
}

#[test]
fn connect_selects_only_unique_named_private_phones() {
    let mut state = BrowseState::default();
    let local = HashSet::new();
    state.observe(resolved("public", "192.0.2.4", &phone()), &local);
    assert!(state.named_peer("Mi1").unwrap().is_none());
    let report = state.snapshot(1);
    assert!(report.devices.is_empty());
    assert_eq!(report.missing_endpoint, 1);
    state.observe(resolved("first", "192.168.1.3", &phone()), &local);
    assert!(state.named_peer("Mi").unwrap().is_none());
    assert_eq!(
        state.named_peer("Mi1").unwrap().unwrap().addr.port(),
        42_731
    );
    let mut another = phone();
    another[3] = 99;
    state.observe(resolved("second", "192.168.1.4", &another), &local);
    assert!(state.named_peer("Mi1").is_err());
    assert_eq!(state.candidates().len(), 2);
    state.observe(resolved("duplicate", "192.168.1.3", &phone()), &local);
    assert_eq!(state.candidates().len(), 2);
    for observation in state.mdns.values_mut() {
        if let Observation::Remote { device, .. } = observation {
            device.name = None;
        }
    }
    assert_eq!(state.candidates().len(), 2);
}

fn network(mask: &str) -> Network {
    let local = "192.168.1.129".parse().unwrap();
    Network {
        local: HashSet::from([IpAddr::V4(local)]),
        up: HashSet::from([(Some(1), "test".into(), IpAddr::V4(local))]),
        subnets: HashSet::from([(local, mask.parse().unwrap())]),
    }
}

fn beacon(addr: Option<&str>) -> advertisement::ble::Advertisement {
    advertisement::ble::Advertisement {
        id: *b"Orca",
        kind: 1,
        name: Some("nearby".into()),
        account_hash: Some([1, 2]),
        state_version: Some(8),
        address: addr.map(|s| s.parse().unwrap()),
        ..Default::default()
    }
}

#[test]
fn masks_and_actual_route_guard_ble_endpoints() {
    let net = network("255.255.255.128");
    let valid = "192.168.1.150:1234".parse().unwrap();
    assert!(net.allows(valid, Some("192.168.1.129".parse().unwrap())));
    assert!(!net.allows(valid, Some("192.168.1.2".parse().unwrap())));
    assert!(!Network::default().allows(valid, None));
    for mask in ["0.0.0.0", "255.0.255.0", "255.255.255.255"] {
        assert!(!network(mask).allows(valid, None));
    }
    for addr in [
        "192.168.1.129:42",
        "192.168.1.128:42",
        "192.168.1.255:42",
        "192.168.1.8:42",
        "192.168.1.150:0",
        "10.0.0.1:42",
        "8.8.8.8:42",
        "127.0.0.1:42",
        "224.0.0.1:42",
        "255.255.255.255:42",
    ] {
        let mut state = BrowseState::default();
        assert!(
            state.observe_ble(beacon(Some(addr)), Instant::now(), &net),
            "{addr}"
        );
        assert!(state.candidates().is_empty());
        let report = state.snapshot(1);
        assert_eq!((report.ble_observed, report.ble_endpoints), (1, 0));
        assert!(report.devices.is_empty());
    }
}

#[test]
fn mdns_wins_even_over_ble_ipv4_and_withdrawal_is_per_source() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    let mut state = BrowseState::default();
    let addr = "192.168.1.150:1234";
    state.observe_ble(beacon(Some(addr)), now, &net);
    state.observe(resolved("one", "fd00::1", &phone()), &net.local);
    let peer = state.named_peer("Mi1").unwrap().unwrap();
    assert_eq!(peer.media.0, 0x06);
    assert!(peer.via_mdns() && peer.addr.is_ipv6());
    assert_eq!(state.snapshot(1).devices.len(), 1);
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &net.local,
    );
    let peer = state.named_peer("nearby").unwrap().unwrap();
    assert_eq!(peer.media.0, 0x02);
    assert_eq!(peer.addr, addr.parse().unwrap());
    state.observe(resolved("again", "192.168.1.8", &phone()), &net.local);
    state.expire(now + Duration::from_secs(30));
    assert_eq!(state.snapshot(1).ble_observed, 0);
    assert_eq!(state.named_peer("Mi1").unwrap().unwrap().media.0, 0x04);
}

#[test]
fn presence_is_bounded_redacted_and_cannot_mask_a_recovery() {
    let mut state = BrowseState::default();
    let net = network("255.255.255.0");
    let now = Instant::now();
    for i in 0u8..65 {
        let mut ad = beacon(None);
        ad.id = [i; 4];
        assert_eq!(state.observe_ble(ad, now, &net), i < 64);
    }
    let report = state.snapshot(1);
    assert_eq!(report.ble_observed, 64);
    assert!(state.candidates().is_empty() && report.devices.is_empty());
    assert!(report.hint().contains("BLE"));
    let json = serde_json::to_string(&report).unwrap();
    for sensitive in ["nearby", "account_hash", "state_version", "192.168."] {
        assert!(!json.contains(sensitive));
    }
    let mut same = beacon(None);
    same.id = [1; 4];
    assert!(!state.observe_ble(same, now + Duration::from_secs(10), &net));
    state.expire(now + Duration::from_secs(30));
    assert_eq!(state.snapshot(1).ble_observed, 1);
    state.expire(now + Duration::from_secs(40));
    assert_eq!(state.snapshot(1).ble_observed, 0);
}

#[test]
fn high_window_cooldown_and_network_change_are_independent() {
    let start = Instant::now();
    let at = |n| start + Duration::from_secs(n);
    let mut scan = Discovery::new(network("255.255.255.0"), start);
    for n in (0..20).step_by(2) {
        scan.schedule.queried(at(n));
        assert_eq!(scan.schedule.wait(at(n)), Duration::from_secs(2));
    }
    assert_eq!(scan.schedule.wait(at(20)), Duration::from_secs(4));
    scan.schedule.queried(at(24));
    assert_eq!(scan.schedule.wait(at(24)), Duration::from_secs(6));
    assert!(scan.schedule.hint(at(27)));
    assert!(scan.schedule.wait(at(27)).is_zero());
    scan.schedule.queried(at(27));
    assert_eq!(scan.schedule.wait(at(27)), Duration::from_secs(2));
    assert!(!scan.schedule.hint(at(31)));
    assert!(scan.schedule.hint(at(32)));
    scan.state.observe(
        resolved("one", "192.168.1.8", &phone()),
        &scan.network.local,
    );
    scan.state
        .observe_ble(beacon(Some("192.168.1.150:42")), at(50), &scan.network);
    assert!(!scan.refresh(network("255.255.255.0"), at(53)));
    assert_eq!(scan.state.candidates().len(), 1);
    assert!(scan.refresh(network("255.255.255.128"), at(54)));
    assert_eq!(scan.network_epoch, 1);
    assert_eq!(scan.schedule.wait(at(54)), Duration::from_secs(2));
    assert!(scan.state.candidates().is_empty());
    assert_eq!(scan.state.snapshot(1).ble_observed, 0);
    assert!(scan.refresh(Network::default(), at(55)));
    assert_eq!(scan.network_epoch, 2);
}

#[test]
fn withdrawal_makes_an_unchanged_beacon_a_hint_but_never_a_dial() {
    let mut state = BrowseState::default();
    let net = network("255.255.255.0");
    let start = Instant::now();
    state.observe(resolved("one", "192.168.1.8", &phone()), &net.local);
    assert!(!state.observe_ble(beacon(None), start, &net));
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &net.local,
    );
    let later = start + Duration::from_secs(1);
    assert!(state.observe_ble(beacon(None), later, &net));
    assert!(!state.observe_ble(beacon(None), later, &net));
    assert!(!state.observe_ble(beacon(Some("192.168.1.20:42")), start, &net));
    assert!(state.candidates().is_empty());
}

#[test]
fn named_selection_checks_ambiguity_across_sources() {
    let mut state = BrowseState::default();
    let net = network("255.255.255.0");
    state.observe(resolved("one", "192.168.1.8", &phone()), &net.local);
    let mut ad = beacon(Some("192.168.1.20:42"));
    ad.id = [7; 4];
    ad.name = Some("Mi1".into());
    state.observe_ble(ad, Instant::now(), &net);
    assert!(state.named_peer("Mi1").is_err());
}

fn broadcast_for(flags: u16, id: [u8; 4], label: Option<&[u8]>) -> Vec<u8> {
    let mut record = flags.to_be_bytes().to_vec();
    record.push(1);
    record.extend(id);
    if let Some(label) = label {
        record.extend([2, u8::try_from(label.len()).unwrap()]);
        record.extend_from_slice(label);
    }
    record.extend([10, 3, 1]);
    record.extend(42_731u16.to_be_bytes());
    record
}

#[test]
fn unnamed_mdns_inherits_ble_name_while_keeping_mdns_endpoint() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    for label in [None, Some(&b""[..]), Some(&b"   "[..])] {
        let mut state = BrowseState::default();
        state.observe(
            resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", label)),
            &net.local,
        );
        assert_eq!(state.candidates().values().next().unwrap().name, None);
        assert!(state.named_peer("").unwrap().is_none());

        state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        let peer = state.named_peer("nearby").unwrap().unwrap();
        assert!(peer.via_mdns());
        assert_eq!(peer.media.0, 0x06);
        assert_eq!(peer.addr, "192.168.1.8:42731".parse().unwrap());
        assert_eq!(peer.name.as_deref(), Some("nearby"));
    }
    // Presence-only BLE beacon (no endpoint) can also supply a missing mDNS name without dialing on its own.
    let mut state = BrowseState::default();
    state.observe_ble(beacon(None), now, &net);
    assert!(state.candidates().is_empty());
    state.observe(
        resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
        &net.local,
    );
    let peer = state.named_peer("nearby").unwrap().unwrap();
    assert!(peer.via_mdns());
    assert_eq!(peer.media.0, 0x06);
    assert_eq!(peer.addr, "192.168.1.8:42731".parse().unwrap());
    // Whitespace-only BLE name never produces an empty name.
    let mut state = BrowseState::default();
    let mut blank = beacon(Some("192.168.1.150:1234"));
    blank.name = Some("   ".into());
    state.observe_ble(blank, now, &net);
    state.observe(
        resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
        &net.local,
    );
    assert_eq!(state.candidates().values().next().unwrap().name, None);
}

#[test]
fn unnamed_mdns_preserves_duplicate_name_conflict_across_ble_peers() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    let mut state = BrowseState::default();
    state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
    let mut second = beacon(Some("192.168.1.151:1234"));
    second.id = *b"Seal";
    state.observe_ble(second, now, &net);
    state.observe(
        resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
        &net.local,
    );
    assert!(state.named_peer("nearby").is_err());
}

#[test]
fn mdns_and_ble_different_names_prefer_mdns_regardless_of_arrival_order() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    let ble_first = {
        let mut state = BrowseState::default();
        state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        state.observe(resolved("one", "192.168.1.8", &phone()), &net.local);
        state.candidates()
    };
    let mdns_first = {
        let mut state = BrowseState::default();
        state.observe(resolved("one", "192.168.1.8", &phone()), &net.local);
        state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        state.candidates()
    };
    assert_eq!(ble_first, mdns_first);
    let peer = ble_first.values().next().unwrap();
    assert_eq!(peer.name.as_deref(), Some("Mi1"));
    assert_eq!(peer.addr, "192.168.1.8:42731".parse().unwrap());
    assert_eq!(peer.media.0, 0x06);

    // Arrival order independence also holds when mDNS is unnamed and BLE supplies the name.
    let unnamed_ble_first = {
        let mut state = BrowseState::default();
        state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        state.observe(
            resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
            &net.local,
        );
        state.candidates()
    };
    let unnamed_mdns_first = {
        let mut state = BrowseState::default();
        state.observe(
            resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
            &net.local,
        );
        state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        state.candidates()
    };
    assert_eq!(unnamed_ble_first, unnamed_mdns_first);
    let peer = unnamed_ble_first.values().next().unwrap();
    assert_eq!(peer.name.as_deref(), Some("nearby"));
    assert_eq!(peer.addr, "192.168.1.8:42731".parse().unwrap());
}

#[test]
fn explicitly_hidden_name_never_leaks_across_media() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    for label in [&b"visible"[..], &[0xf5, 0xff, 0x80][..]] {
        for ble_first in [true, false] {
            let mut state = BrowseState::default();
            if ble_first {
                state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
            }
            state.observe(
                resolved(
                    "one",
                    "192.168.1.8",
                    &broadcast_for(8, *b"Orca", Some(label)),
                ),
                &net.local,
            );
            if !ble_first {
                state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
            }
            let peer = state.candidates().into_values().next().unwrap();
            assert_eq!(peer.name, None);
            assert_eq!(peer.media.0, 0x06);
            assert!(state.named_peer("nearby").unwrap().is_none());
            assert!(state.named_peer("visible").unwrap().is_none());
        }
    }
    // Hidden BLE advertisement never leaks even when mDNS has no name,
    // while an explicit public mDNS name remains visible.
    let mut state = BrowseState::default();
    let mut hidden_ble = beacon(Some("192.168.1.150:1234"));
    hidden_ble.name_hidden = true;
    state.observe_ble(hidden_ble, now, &net);
    assert_eq!(state.candidates().values().next().unwrap().name, None);
    state.observe(
        resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
        &net.local,
    );
    assert_eq!(state.candidates().values().next().unwrap().name, None);
    state.observe(resolved("one", "192.168.1.8", &phone()), &net.local);
    assert_eq!(
        state.candidates().values().next().unwrap().name.as_deref(),
        Some("Mi1")
    );
}

fn hidden_without_port(id: [u8; 4], label: &[u8]) -> Vec<u8> {
    let mut record = 8u16.to_be_bytes().to_vec();
    record.push(1);
    record.extend(id);
    record.extend([2, u8::try_from(label.len()).unwrap()]);
    record.extend_from_slice(label);
    record
}

#[test]
fn mdns_hidden_name_persists_when_port_is_removed() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    // 1. Both arrival orders with portless hidden mDNS keep BLE name hidden while keeping BLE dialable.
    for ble_first in [true, false] {
        let mut state = BrowseState::default();
        let mut watched = Vec::new();
        let mut snapshots = Vec::new();
        if ble_first {
            state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        }
        state.observe(
            resolved(
                "one",
                "192.168.1.8",
                &hidden_without_port(*b"Orca", b"visible"),
            ),
            &net.local,
        );
        if !ble_first {
            state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
        }
        state
            .notify_if_changed(&mut watched, &mut |devices| {
                snapshots.push(devices.to_vec());
                Ok(())
            })
            .unwrap();
        let peer = state.candidates().into_values().next().unwrap();
        assert_eq!(peer.addr, "192.168.1.150:1234".parse().unwrap());
        assert_eq!(peer.name, None);
        assert!(state.named_peer("nearby").unwrap().is_none());
        let report = state.snapshot(1);
        assert_eq!(report.missing_endpoint, 1);
        assert_eq!(
            report.devices,
            [Device {
                name: None,
                device_type: 1
            }]
        );
        assert_eq!(snapshots.last().unwrap(), &report.devices);
    }

    // 2. Same mDNS instance updates from hidden-with-port to hidden-without-port; then withdrawal restores BLE name.
    let mut state = BrowseState::default();
    let mut watched = Vec::new();
    state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
    state.observe(
        resolved(
            "one",
            "192.168.1.8",
            &broadcast_for(8, *b"Orca", Some(b"visible")),
        ),
        &net.local,
    );
    assert_eq!(state.candidates().values().next().unwrap().name, None);
    state
        .notify_if_changed(&mut watched, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(
        watched,
        [Device {
            name: None,
            device_type: 1
        }]
    );

    state.observe(
        resolved(
            "one",
            "192.168.1.8",
            &hidden_without_port(*b"Orca", b"visible"),
        ),
        &net.local,
    );
    let peer = state.candidates().into_values().next().unwrap();
    assert_eq!(peer.addr, "192.168.1.150:1234".parse().unwrap());
    assert_eq!(peer.name, None);
    assert!(state.named_peer("nearby").unwrap().is_none());
    assert_eq!(state.snapshot(1).missing_endpoint, 1);
    let mut changed_on_port_loss = false;
    state
        .notify_if_changed(&mut watched, &mut |_| {
            changed_on_port_loss = true;
            Ok(())
        })
        .unwrap();
    assert!(!changed_on_port_loss);

    // Multiple mDNS instances: adding a second hidden portless instance keeps name hidden until ALL hidden instances withdraw.
    state.observe(
        resolved(
            "two",
            "192.168.1.9",
            &hidden_without_port(*b"Orca", b"visible"),
        ),
        &net.local,
    );
    state.observe(resolved("three", "192.168.1.10", &phone()), &net.local);
    assert_eq!(state.candidates().values().next().unwrap().name, None);
    assert!(state.named_peer("Mi1").unwrap().is_none());
    assert!(state.named_peer("nearby").unwrap().is_none());
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &net.local,
    );
    // "two" still carries the hidden flag.
    assert_eq!(state.candidates().values().next().unwrap().name, None);
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("two.{SERVICE}")),
        &net.local,
    );
    // Last hidden instance withdrawn -> remaining public mDNS name ("Mi1") is restored.
    assert_eq!(
        state.named_peer("Mi1").unwrap().unwrap().name.as_deref(),
        Some("Mi1")
    );
    // Withdrawing "three" as well falls back to BLE public name ("nearby"), and BLE TTL expiry removes it.
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("three.{SERVICE}")),
        &net.local,
    );
    assert_eq!(
        state.named_peer("nearby").unwrap().unwrap().addr,
        "192.168.1.150:1234".parse().unwrap()
    );
    state.expire(now + state::BLE_TTL);
    assert!(state.candidates().is_empty());

    // Network switch clears all hidden/BLE state cleanly.
    let mut scan = Discovery::new(net, now);
    scan.state
        .observe_ble(beacon(Some("192.168.1.150:1234")), now, &scan.network);
    scan.state.observe(
        resolved(
            "one",
            "192.168.1.8",
            &hidden_without_port(*b"Orca", b"visible"),
        ),
        &scan.network.local,
    );
    assert_eq!(scan.state.candidates().values().next().unwrap().name, None);
    assert!(scan.state.hidden_names().contains(&DeviceId {
        device_type: 1,
        id: *b"Orca",
    }));
    assert!(scan.refresh(network("255.255.255.128"), now + Duration::from_secs(1)));
    assert!(scan.state.candidates().is_empty());
    assert!(scan.state.hidden_names().is_empty());
    assert_eq!(scan.state.snapshot(1).missing_endpoint, 0);
}

#[test]
fn ble_ttl_expiry_and_mdns_withdrawal_recompute_name_and_endpoint() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let net = network("255.255.255.0");
    let mut state = BrowseState::default();
    state.observe_ble(beacon(Some("192.168.1.150:1234")), at(0), &net);
    state.observe(
        resolved("one", "192.168.1.8", &broadcast_for(0, *b"Orca", None)),
        &net.local,
    );
    assert_eq!(
        state.named_peer("nearby").unwrap().unwrap().addr,
        "192.168.1.8:42731".parse().unwrap()
    );
    // BLE TTL expires at t=30s -> fallback name disappears, mDNS endpoint remains.
    state.expire(at(30));
    assert!(state.named_peer("nearby").unwrap().is_none());
    let peer = state.candidates().into_values().next().unwrap();
    assert_eq!(peer.name, None);
    assert_eq!(peer.media.0, 0x04);
    assert_eq!(peer.addr, "192.168.1.8:42731".parse().unwrap());
    // Re-observe BLE at t=35s, then withdraw mDNS -> falls back to BLE endpoint and name.
    state.observe_ble(beacon(Some("192.168.1.150:1234")), at(35), &net);
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &net.local,
    );
    let peer = state.named_peer("nearby").unwrap().unwrap();
    assert_eq!(peer.media.0, 0x02);
    assert_eq!(peer.addr, "192.168.1.150:1234".parse().unwrap());
}

#[test]
fn ble_retriggers_probe_after_mdns_resolve_and_withdrawal() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut scan = Discovery::new(network("255.255.255.0"), start);
    assert!(scan.observe_ble(beacon(None), at(0), at(0)));
    scan.schedule.queried(at(0));
    scan.state.observe(
        resolved("one", "192.168.1.8", &phone()),
        &scan.network.local,
    );
    scan.state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &scan.network.local,
    );
    // High window (20s) and cooldown (5s) have both ended; BLE sighting is still within 30s TTL.
    scan.schedule.queried(at(22));
    assert_eq!(scan.schedule.wait(at(24)), Duration::from_secs(4));
    assert!(scan.observe_ble(beacon(None), at(24), at(24)));
    assert!(scan.schedule.wait(at(24)).is_zero());
    assert!(scan.state.candidates().is_empty());
}

#[test]
fn mdns_partial_withdrawal_with_remaining_instance_does_not_retrigger_ble_probe() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut scan = Discovery::new(network("255.255.255.0"), start);
    assert!(scan.observe_ble(beacon(None), at(0), at(0)));
    scan.state.observe(
        resolved("one", "192.168.1.8", &phone()),
        &scan.network.local,
    );
    scan.state.observe(
        resolved("two", "192.168.1.9", &phone()),
        &scan.network.local,
    );
    scan.state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &scan.network.local,
    );
    assert!(!scan.observe_ble(beacon(None), at(24), at(24)));
    assert_eq!(scan.state.candidates().len(), 1);
    scan.state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("two.{SERVICE}")),
        &scan.network.local,
    );
    assert!(scan.observe_ble(beacon(None), at(25), at(25)));
    assert!(scan.state.candidates().is_empty());
}

#[test]
fn ble_probe_cooldown_repeats_and_post_cooldown_retrigger() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut scan = Discovery::new(network("255.255.255.0"), start);
    assert!(scan.observe_ble(beacon(None), at(0), at(0)));
    // Repeated identical packets neither fire during cooldown nor refresh the high window after cooldown.
    assert!(!scan.observe_ble(beacon(None), at(2), at(2)));
    assert!(!scan.observe_ble(beacon(None), at(6), at(6)));
    scan.schedule.queried(at(20));
    assert_eq!(scan.schedule.wait(at(20)), Duration::from_secs(6));
    // Valid withdrawal during cooldown is suppressed until cooldown expires, then succeeds.
    assert!(!scan.observe_ble(beacon(None), at(25), at(25)));
    scan.state.observe(
        resolved("one", "192.168.1.8", &phone()),
        &scan.network.local,
    );
    scan.state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &scan.network.local,
    );
    assert!(scan.observe_ble(beacon(None), at(26), at(26)));
    scan.state.observe(
        resolved("two", "192.168.1.9", &phone()),
        &scan.network.local,
    );
    scan.state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("two.{SERVICE}")),
        &scan.network.local,
    );
    // At t=29s we are inside the 5s cooldown from t=26s.
    assert!(!scan.observe_ble(beacon(None), at(29), at(29)));
    // Once cooldown ends at t=31s, the same BLE beacon retriggers probing.
    assert!(scan.observe_ble(beacon(None), at(31), at(31)));
    assert!(!scan.observe_ble(beacon(None), at(37), at(37)));
}

#[test]
fn ble_ttl_expiry_and_network_change_reset_probe_state() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut scan = Discovery::new(network("255.255.255.0"), start);
    assert!(scan.observe_ble(beacon(None), at(0), at(0)));
    assert!(!scan.observe_ble(beacon(None), at(10), at(10)));
    // After 30s without updates (t=40s), BLE entry expires and rediscovery retriggers probing.
    scan.state.expire(at(40));
    assert_eq!(scan.state.snapshot(1).ble_observed, 0);
    assert!(scan.observe_ble(beacon(None), at(40), at(40)));
    // Network change resets both BLE probe state and schedule cooldown immediately.
    assert!(scan.refresh(network("255.255.255.128"), at(42)));
    assert!(scan.observe_ble(beacon(None), at(42), at(42)));
    assert!(scan.state.candidates().is_empty());
}

// Opt-in: use a private UDP port and only loopback. No phone or credentials required.
#[test]
#[ignore = "requires local multicast on loopback"]
fn loopback_discovery() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let daemon = ServiceDaemon::new_with_port(port).unwrap();
    daemon.disable_interface(IfKind::All).unwrap();
    daemon.enable_interface(IfKind::LoopbackV4).unwrap();
    daemon
        .register(service("MiraTest", "127.0.0.1", &phone()))
        .unwrap();
    let mut discovery = Discovery::new(Network::current().unwrap(), Instant::now());
    // Keep this test confined to the private loopback daemon.
    let result = browse(
        Mdns::start(daemon).unwrap(),
        &mut discovery,
        None,
        Duration::from_secs(3),
        None,
        None,
        &|| false,
    );
    result.unwrap();
    let report = discovery.state.snapshot(1);
    assert_eq!(report.local, 1, "{report:?}");
    assert!(report.devices.is_empty());
}

fn ble_fragments(
    id: [u8; 4],
    name: Option<&str>,
    addr: Option<&str>,
) -> advertisement::ble::Fragments {
    let mut payload = vec![0u8, 0, 1];
    payload.extend(id);
    if let Some(name) = name {
        let bytes = name.as_bytes();
        assert!(bytes.len() <= 15);
        payload.push(0x20 | (bytes.len() as u8));
        payload.extend_from_slice(bytes);
    }
    if let Some(addr) = addr {
        let parsed: std::net::SocketAddrV4 = addr.parse().unwrap();
        payload.extend([0xa3, 0x81, 1, 0]);
        payload.extend(parsed.ip().octets());
        payload.extend(parsed.port().to_be_bytes());
    }
    let mut fragments = advertisement::ble::Fragments::default();
    fragments.add_service(advertisement::ble::UUID, &payload);
    fragments
}

#[derive(Clone)]
struct FakeClock {
    now: std::rc::Rc<std::cell::Cell<Instant>>,
}

impl FakeClock {
    fn new(start: Instant) -> Self {
        Self {
            now: std::rc::Rc::new(std::cell::Cell::new(start)),
        }
    }

    fn get(&self) -> Instant {
        self.now.get()
    }

    fn advance(&self, delta: Duration) {
        self.now.set(self.now.get() + delta);
    }
}

struct MockMdns {
    clock: FakeClock,
    events: std::collections::VecDeque<(Duration, ServiceEvent)>,
    start: Instant,
    multicast: io::Result<(usize, usize)>,
}

impl MdnsSource for MockMdns {
    fn recv_timeout(&mut self, timeout: Duration) -> Result<ServiceEvent, RecvTimeoutError> {
        let now = self.clock.get();
        let target = now + timeout;
        if let Some((at, _)) = self.events.front() {
            let fire_at = self.start + *at;
            if fire_at <= target {
                if fire_at > now {
                    self.clock.now.set(fire_at);
                }
                let (_, event) = self.events.pop_front().unwrap();
                return Ok(event);
            }
        }
        self.clock.advance(timeout.max(Duration::from_millis(1)));
        Err(RecvTimeoutError::Timeout)
    }

    fn rebrowse(&mut self, _state: &mut BrowseState, _local: &HashSet<IpAddr>) -> io::Result<()> {
        Ok(())
    }

    fn multicast_counts(&self) -> io::Result<(usize, usize)> {
        match &self.multicast {
            Ok(counts) => Ok(*counts),
            Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
        }
    }
}

struct MockBle {
    clock: FakeClock,
    start: Instant,
    state: std::cell::Cell<ble::ScannerState>,
    extended: std::cell::Cell<Option<bool>>,
    scan_mode: std::cell::Cell<Option<BleScanMode>>,
    packets:
        std::cell::RefCell<std::collections::VecDeque<(Duration, advertisement::ble::Fragments)>>,
    activate_at: Option<Duration>,
}

impl BleSource for MockBle {
    fn state(&self) -> ble::ScannerState {
        if let Some(at) = self.activate_at
            && self.clock.get().saturating_duration_since(self.start) >= at
        {
            self.state.set(ble::ScannerState::Running);
        }
        self.state.get()
    }

    fn extended(&self) -> Option<bool> {
        self.extended.get()
    }

    fn scan_mode(&self) -> Option<BleScanMode> {
        (self.state() == ble::ScannerState::Running)
            .then(|| self.scan_mode.get())
            .flatten()
    }

    fn pending(&self) -> Vec<(Instant, advertisement::ble::Fragments)> {
        let now = self.clock.get();
        let mut ready = Vec::new();
        let mut queue = self.packets.borrow_mut();
        while let Some((at, _)) = queue.front() {
            let fire_at = self.start + *at;
            if fire_at <= now {
                let (_, fragments) = queue.pop_front().unwrap();
                ready.push((fire_at, fragments));
            } else {
                break;
            }
        }
        ready
    }
}

fn run_named_scenario(
    timeout: Duration,
    mdns_events: Vec<(Duration, ServiceEvent)>,
    ble_packets: Vec<(Duration, advertisement::ble::Fragments)>,
    target_name: &str,
) -> io::Result<(Report, Option<Endpoint>)> {
    let start = Instant::now();
    let clock = FakeClock::new(start);
    let mdns_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut mdns_events = Some(mdns_events);
    let mut ble_packets = Some(ble_packets);
    let mut driver = Driver {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(move || {
            Ok(MockMdns {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&mdns_clock.now),
                },
                events: mdns_events.take().unwrap_or_default().into(),
                start,
                multicast: Ok((1, 0)),
            })
        }),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Running),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Extended)),
                packets: std::cell::RefCell::new(ble_packets.take().unwrap_or_default().into()),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    run_with(
        &mut driver,
        timeout,
        None,
        Some(Target::Named(target_name)),
        &|| false,
    )
}

#[test]
fn named_discovery_is_order_independent_and_resolves_transient_ble_conflicts() {
    let a_id = *b"DevA";
    let b_id = *b"DevB";

    // 1. BLE duplicate names arrive first (A=Mi1, B=Mi1), then mDNS resolves B=Mi2 -> selects A.
    let (_, ble_first) = run_named_scenario(
        Duration::from_secs(2),
        vec![
            (
                Duration::from_millis(300),
                resolved("a", "192.168.1.10", &broadcast_for(0, a_id, Some(b"Mi1"))),
            ),
            (
                Duration::from_millis(400),
                resolved("b", "192.168.1.11", &broadcast_for(0, b_id, Some(b"Mi2"))),
            ),
        ],
        vec![
            (
                Duration::from_millis(10),
                ble_fragments(a_id, Some("Mi1"), Some("192.168.1.50:1234")),
            ),
            (
                Duration::from_millis(10),
                ble_fragments(b_id, Some("Mi1"), Some("192.168.1.51:1234")),
            ),
        ],
        "Mi1",
    )
    .unwrap();
    let peer_ble_first = ble_first.unwrap();
    assert_eq!(peer_ble_first.name.as_deref(), Some("Mi1"));
    assert_eq!(peer_ble_first.addr, "192.168.1.10:42731".parse().unwrap());

    // 2. mDNS arrives first (A=Mi1, B=Mi2), then BLE duplicate names arrive -> identical selection.
    let (_, mdns_first) = run_named_scenario(
        Duration::from_secs(2),
        vec![
            (
                Duration::from_millis(10),
                resolved("a", "192.168.1.10", &broadcast_for(0, a_id, Some(b"Mi1"))),
            ),
            (
                Duration::from_millis(10),
                resolved("b", "192.168.1.11", &broadcast_for(0, b_id, Some(b"Mi2"))),
            ),
        ],
        vec![
            (
                Duration::from_millis(300),
                ble_fragments(a_id, Some("Mi1"), Some("192.168.1.50:1234")),
            ),
            (
                Duration::from_millis(300),
                ble_fragments(b_id, Some("Mi1"), Some("192.168.1.51:1234")),
            ),
        ],
        "Mi1",
    )
    .unwrap();
    assert_eq!(peer_ble_first, mdns_first.unwrap());

    // 3. Genuine conflict remaining at search end is still rejected.
    let err = run_named_scenario(
        Duration::from_secs(1),
        vec![
            (
                Duration::from_millis(10),
                resolved("a", "192.168.1.10", &broadcast_for(0, a_id, Some(b"Mi1"))),
            ),
            (
                Duration::from_millis(10),
                resolved("b", "192.168.1.11", &broadcast_for(0, b_id, Some(b"Mi1"))),
            ),
        ],
        vec![],
        "Mi1",
    )
    .unwrap_err();
    assert!(err.to_string().contains("同名设备"));

    // 4a. Duplicate mDNS peer withdraws before search ends -> selects remaining device.
    let (_, after_withdraw) = run_named_scenario(
        Duration::from_secs(2),
        vec![
            (
                Duration::from_millis(10),
                resolved("a", "192.168.1.10", &broadcast_for(0, a_id, Some(b"Mi1"))),
            ),
            (
                Duration::from_millis(10),
                resolved("b", "192.168.1.11", &broadcast_for(0, b_id, Some(b"Mi1"))),
            ),
            (
                Duration::from_millis(500),
                ServiceEvent::ServiceRemoved(SERVICE.into(), format!("b.{SERVICE}")),
            ),
        ],
        vec![],
        "Mi1",
    )
    .unwrap();
    assert_eq!(
        after_withdraw.unwrap().addr,
        "192.168.1.10:42731".parse().unwrap()
    );

    // 4b. Duplicate BLE peer expires after 30s TTL before search ends -> selects remaining device.
    let (_, after_ttl) = run_named_scenario(
        Duration::from_secs(32),
        vec![(
            Duration::from_millis(10),
            resolved("a", "192.168.1.10", &broadcast_for(0, a_id, Some(b"Mi1"))),
        )],
        vec![(
            Duration::from_millis(10),
            ble_fragments(b_id, Some("Mi1"), Some("192.168.1.51:1234")),
        )],
        "Mi1",
    )
    .unwrap();
    assert_eq!(
        after_ttl.unwrap().addr,
        "192.168.1.10:42731".parse().unwrap()
    );
}

#[test]
fn full_mdns_table_never_leaks_hidden_name_across_ble_or_online_signals() {
    let now = Instant::now();
    let net = network("255.255.255.0");
    let target_id = DeviceId {
        device_type: 1,
        id: *b"Orca",
    };

    for fill_with_resolved in [false, true] {
        for ble_first in [true, false] {
            let mut state = BrowseState::default();
            for i in 0..MAX_SERVICES {
                if fill_with_resolved {
                    let id = [i as u8, 1, 2, 3];
                    state.observe(
                        resolved(
                            &format!("peer{i}"),
                            &format!("192.168.1.{}", 10 + (i % 200)),
                            &broadcast_for(0, id, Some(format!("Other{i}").as_bytes())),
                        ),
                        &net.local,
                    );
                } else {
                    state.observe(
                        ServiceEvent::ServiceFound(SERVICE.into(), format!("pending{i}.{SERVICE}")),
                        &net.local,
                    );
                }
            }
            assert_eq!(state.mdns.len(), MAX_SERVICES);

            if ble_first {
                state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
            }
            state.observe(
                resolved(
                    "hidden-extra",
                    "192.168.1.240",
                    &broadcast_for(8, *b"Orca", Some(b"secret")),
                ),
                &net.local,
            );
            if !ble_first {
                state.observe_ble(beacon(Some("192.168.1.150:1234")), now, &net);
            }

            // Consistent across candidates(), snapshot(), named_peer(), and hidden_names() (Event::Online).
            let candidate = state.candidates().remove(&target_id).unwrap();
            assert_eq!(candidate.name, None);
            assert!(state.named_peer("nearby").unwrap().is_none());
            assert!(state.named_peer("secret").unwrap().is_none());
            assert!(state.hidden_names().contains(&target_id));
            let snapshot = state.snapshot(1);
            assert!(
                !snapshot
                    .devices
                    .iter()
                    .any(|d| d.name.as_deref() == Some("nearby"))
            );
            assert!(
                snapshot
                    .devices
                    .iter()
                    .any(|d| d.name.is_none() && d.device_type == 1)
            );

            // Withdrawing the hidden overflow record recomputes and restores the public BLE name.
            state.observe(
                ServiceEvent::ServiceRemoved(SERVICE.into(), format!("hidden-extra.{SERVICE}")),
                &net.local,
            );
            assert!(!state.hidden_names().contains(&target_id));
            assert_eq!(
                state.named_peer("nearby").unwrap().unwrap().addr,
                "192.168.1.150:1234".parse().unwrap()
            );
        }
    }

    // Network switch clears overflow hidden state completely.
    let mut scan = Discovery::new(network("255.255.255.0"), now);
    for i in 0..MAX_SERVICES {
        scan.state.observe(
            ServiceEvent::ServiceFound(SERVICE.into(), format!("p{i}.{SERVICE}")),
            &scan.network.local,
        );
    }
    scan.state
        .observe_ble(beacon(Some("192.168.1.150:1234")), now, &scan.network);
    scan.state.observe(
        resolved(
            "hidden-extra",
            "192.168.1.240",
            &hidden_without_port(*b"Orca", b"secret"),
        ),
        &scan.network.local,
    );
    assert!(scan.state.hidden_names().contains(&target_id));
    assert!(scan.refresh(network("255.255.255.128"), now + Duration::from_secs(1)));
    assert!(scan.state.hidden_names().is_empty());
    assert!(scan.state.candidates().is_empty());
}

#[test]
fn saturated_hidden_tables_protect_early_and_late_ble_names_until_network_reset() {
    let now = Instant::now();
    for ble_first in [true, false] {
        let mut discovery = Discovery::new(network("255.255.255.0"), now);
        let net = &discovery.network;
        let state = &mut discovery.state;
        for i in 0..MAX_SERVICES {
            state.observe(
                ServiceEvent::ServiceFound(SERVICE.into(), format!("p{i}.{SERVICE}")),
                &net.local,
            );
        }
        for i in 0..MAX_SERVICES {
            state.observe(
                resolved(
                    &format!("hidden{i}"),
                    "192.168.1.8",
                    &hidden_without_port([i as u8; 4], b"hidden"),
                ),
                &net.local,
            );
        }
        assert!(!state.names_incomplete);
        let target = || beacon(Some("192.168.1.150:1234"));
        if ble_first {
            state.observe_ble(target(), now, net);
            assert!(state.named_peer("nearby").unwrap().is_some());
        }
        state.observe(
            resolved(
                "extra",
                "192.168.1.8",
                &hidden_without_port(*b"Orca", b"secret"),
            ),
            &net.local,
        );
        assert!(state.names_incomplete);
        if !ble_first {
            state.observe_ble(target(), now, net);
        }
        // The first overflow instance used to be evicted to make room for an active BLE peer.
        let mut late = beacon(Some("192.168.1.151:1234"));
        late.id = [0; 4];
        late.name = Some("late".into());
        state.observe_ble(late, now, net);
        let peers = state.candidates();
        assert_eq!(peers.len(), 2);
        for (id, peer) in &peers {
            assert!(!peer.via_mdns());
            assert!(peer.name.is_none());
            assert!(state.hidden_names().contains(id));
        }
        assert_eq!(
            state.snapshot(1).devices,
            vec![
                Device {
                    name: None,
                    device_type: 1
                };
                2
            ]
        );
        for name in ["nearby", "late", "secret"] {
            assert!(state.named_peer(name).unwrap().is_none());
        }
        for instance in ["extra", "hidden0", "p0"] {
            state.observe(
                ServiceEvent::ServiceRemoved(SERVICE.into(), format!("{instance}.{SERVICE}")),
                &net.local,
            );
        }
        state.invalidate_mdns();
        assert_eq!(state.candidates(), peers);
        assert!(discovery.refresh(network("255.255.255.128"), now));
        discovery.observe_ble(target(), now, now);
        assert!(discovery.state.hidden_names().is_empty());
        assert_eq!(
            discovery.state.named_peer("nearby").unwrap().unwrap().addr,
            "192.168.1.150:1234".parse().unwrap()
        );
    }
}

#[test]
fn mdns_failures_degrade_to_ble_and_report_when_all_sources_unavailable() {
    let start = Instant::now();

    // 1. mDNS init/subscribe fails while BLE is healthy -> BLE same-subnet endpoint succeeds,
    // out-of-subnet & presence-only BLE beacons are still filtered out, and mdns_error is recorded.
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut packets = Some(vec![
        (
            Duration::from_millis(20),
            ble_fragments(*b"Pres", Some("Ghost"), None),
        ),
        (
            Duration::from_millis(30),
            ble_fragments(*b"OutS", Some("WrongNet"), Some("10.0.0.5:1234")),
        ),
        (
            Duration::from_millis(40),
            ble_fragments(*b"Good", Some("MiBle"), Some("192.168.1.150:1234")),
        ),
    ]);
    let mut driver = Driver::<MockMdns, MockBle> {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(|| Err(io::Error::other("simulated mDNS init failure"))),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Running),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Extended)),
                packets: std::cell::RefCell::new(packets.take().unwrap_or_default().into()),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let (report, endpoint) = run_with(
        &mut driver,
        Duration::from_secs(1),
        None,
        Some(Target::Named("MiBle")),
        &|| false,
    )
    .unwrap();
    assert!(report.mdns_error);
    assert!(report.ble_available);
    assert_eq!((report.ble_observed, report.ble_endpoints), (3, 1));
    assert_eq!(report.devices.len(), 1);
    assert!(report.hint().contains("mDNS"));
    assert!(report.hint().contains("BLE"));
    let peer = endpoint.unwrap();
    assert!(!peer.via_mdns());
    assert_eq!(peer.addr, "192.168.1.150:1234".parse().unwrap());

    // 2. BLE discovers valid endpoint while final mDNS multicast status query times out -> preserved.
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mdns_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut packets = Some(vec![(
        Duration::from_millis(20),
        ble_fragments(*b"Good", Some("MiBle"), Some("192.168.1.150:1234")),
    )]);
    let mut driver = Driver {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(move || {
            Ok(MockMdns {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&mdns_clock.now),
                },
                events: Default::default(),
                start,
                multicast: Err(io::Error::new(io::ErrorKind::TimedOut, "status timeout")),
            })
        }),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Running),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Extended)),
                packets: std::cell::RefCell::new(packets.take().unwrap_or_default().into()),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let (report, endpoint) = run_with(
        &mut driver,
        Duration::from_secs(1),
        None,
        Some(Target::Named("MiBle")),
        &|| false,
    )
    .unwrap();
    assert!(report.mdns_error);
    assert_eq!(
        endpoint.unwrap().addr,
        "192.168.1.150:1234".parse().unwrap()
    );

    // 3. Network switches mid-window and mDNS restart fails -> BLE continues on new network.
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mdns_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let net_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut mdns_starts = 0u8;
    let mut ble_starts = 0u8;
    let mut driver = Driver {
        now: Box::new(move || now_clock.get()),
        network: Box::new(move || {
            if net_clock.get().saturating_duration_since(start) < Duration::from_secs(2) {
                Ok(network("255.255.255.0"))
            } else {
                Ok(network("255.255.255.128"))
            }
        }),
        start_mdns: Box::new(move || {
            mdns_starts += 1;
            if mdns_starts == 1 {
                Ok(MockMdns {
                    clock: FakeClock {
                        now: std::rc::Rc::clone(&mdns_clock.now),
                    },
                    events: Default::default(),
                    start,
                    multicast: Ok((1, 0)),
                })
            } else {
                Err(io::Error::other("mdns restart failed after network switch"))
            }
        }),
        start_ble: Box::new(move || {
            ble_starts += 1;
            let pkts = if ble_starts >= 2 {
                vec![(
                    Duration::from_secs(3),
                    ble_fragments(*b"NewN", Some("NewNet"), Some("192.168.1.160:1234")),
                )]
            } else {
                vec![]
            };
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Running),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Extended)),
                packets: std::cell::RefCell::new(pkts.into()),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let (report, endpoint) = run_with(
        &mut driver,
        Duration::from_secs(4),
        None,
        Some(Target::Named("NewNet")),
        &|| false,
    )
    .unwrap();
    assert!(report.mdns_error);
    assert_eq!(
        endpoint.unwrap().addr,
        "192.168.1.160:1234".parse().unwrap()
    );

    // 3b. mDNS browse stops/fails mid-window (SearchStopped) -> degrades cleanly to BLE.
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mdns_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut packets = Some(vec![(
        Duration::from_millis(300),
        ble_fragments(*b"MidB", Some("BleAfterStop"), Some("192.168.1.165:1234")),
    )]);
    let mut driver = Driver {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(move || {
            Ok(MockMdns {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&mdns_clock.now),
                },
                events: vec![
                    (
                        Duration::from_millis(10),
                        resolved(
                            "old",
                            "192.168.1.8",
                            &broadcast_for(0, *b"MidB", Some(b"Old")),
                        ),
                    ),
                    (
                        Duration::from_millis(50),
                        ServiceEvent::SearchStopped(SERVICE.into()),
                    ),
                ]
                .into(),
                start,
                multicast: Ok((1, 0)),
            })
        }),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Running),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Extended)),
                packets: std::cell::RefCell::new(packets.take().unwrap_or_default().into()),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let (report, endpoint) = run_with(
        &mut driver,
        Duration::from_secs(1),
        None,
        Some(Target::Named("BleAfterStop")),
        &|| false,
    )
    .unwrap();
    assert!(report.mdns_error);
    assert_eq!(report.devices.len(), 1);
    let peer = endpoint.unwrap();
    assert!(!peer.via_mdns());
    assert_eq!(peer.addr, "192.168.1.165:1234".parse().unwrap());

    // 4. Both mDNS and BLE are unavailable -> returns clear error.
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut driver = Driver::<MockMdns, MockBle> {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(|| Err(io::Error::other("udp 5353 unavailable"))),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Exited),
                extended: std::cell::Cell::new(None),
                scan_mode: std::cell::Cell::new(None),
                packets: Default::default(),
                activate_at: None,
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let err = run_with(&mut driver, Duration::from_secs(2), None, None, &|| false).unwrap_err();
    assert!(err.to_string().contains("mDNS 和 BLE 发现均不可用"));
    assert_eq!(clock.get() - start, Duration::from_secs(2));
}

#[test]
fn discovery_loop_picks_up_ble_recovery_without_network_change_and_reports_fallback_hint() {
    let start = Instant::now();
    let clock = FakeClock::new(start);
    let now_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let ble_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let sleep_clock = FakeClock {
        now: std::rc::Rc::clone(&clock.now),
    };
    let mut packets = Some(vec![(
        Duration::from_secs(2),
        ble_fragments(*b"Wake", Some("Recovered"), Some("192.168.1.155:1234")),
    )]);
    let mut driver = Driver::<MockMdns, MockBle> {
        now: Box::new(move || now_clock.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(|| Err(io::Error::other("udp 5353 unavailable"))),
        start_ble: Box::new(move || {
            Some(MockBle {
                clock: FakeClock {
                    now: std::rc::Rc::clone(&ble_clock.now),
                },
                start,
                state: std::cell::Cell::new(ble::ScannerState::Waiting),
                extended: std::cell::Cell::new(Some(true)),
                scan_mode: std::cell::Cell::new(Some(BleScanMode::Legacy)),
                packets: std::cell::RefCell::new(packets.take().unwrap_or_default().into()),
                activate_at: Some(Duration::from_millis(1500)),
            })
        }),
        sleep: Box::new(move |d| sleep_clock.advance(d.max(Duration::from_millis(1)))),
    };
    let (report, endpoint) = run_with(
        &mut driver,
        Duration::from_secs(3),
        None,
        Some(Target::Named("Recovered")),
        &|| false,
    )
    .unwrap();
    assert!(report.mdns_error);
    assert!(report.ble_available);
    assert_eq!(report.ble_extended, Some(true));
    assert_eq!(report.ble_scan_mode, Some(BleScanMode::Legacy));
    assert_eq!(
        endpoint.unwrap().addr,
        "192.168.1.155:1234".parse().unwrap()
    );

    // Hint distinguishes hardware unsupported vs runtime legacy fallback.
    let fallback_report = Report {
        interfaces: 1,
        mdns_ipv4: 1,
        ble_available: true,
        ble_extended: Some(true),
        ble_scan_mode: Some(BleScanMode::Legacy),
        ..Report::default()
    };
    assert!(fallback_report.hint().contains("回退传统扫描"));
    assert!(!fallback_report.hint().contains("当前蓝牙不支持"));
}

#[test]
fn mdns_status_timeout_preserves_pure_mdns_peer_without_claiming_ble() {
    let start = Instant::now();
    let clock = FakeClock::new(start);
    let now = clock.clone();
    let mut driver = Driver::<MockMdns, MockBle> {
        now: Box::new(move || now.get()),
        network: Box::new(|| Ok(network("255.255.255.0"))),
        start_mdns: Box::new(move || {
            Ok(MockMdns {
                clock: clock.clone(),
                start,
                events: [(
                    Duration::from_millis(50),
                    resolved("one", "192.168.1.8", &phone()),
                )]
                .into(),
                multicast: Err(io::ErrorKind::TimedOut.into()),
            })
        }),
        start_ble: Box::new(|| None),
        sleep: Box::new(|_| panic!("live mDNS should still be receiving")),
    };
    let (report, peer) = run_with(
        &mut driver,
        Duration::from_secs(1),
        None,
        Some(Target::Named("Mi1")),
        &|| false,
    )
    .unwrap();
    assert!(peer.unwrap().via_mdns());
    assert_eq!(report.devices.len(), 1);
    assert!(report.mdns_error);
    assert!(!report.ble_available);
    assert_eq!(report.ble_observed, 0);
    assert!(!report.hint().contains("BLE"));
    assert!(report.hint().contains("状态查询失败"));
}

#[test]
fn mdns_restarts_on_stable_network_and_preserves_ble_sightings() {
    for interrupted in [false, true] {
        let start = Instant::now();
        let clock = FakeClock::new(start);
        let now = clock.clone();
        let sleep = clock.clone();
        let mdns_clock = clock.clone();
        let ble_clock = clock.clone();
        let mut first = true;
        let mut driver = Driver {
            now: Box::new(move || now.get()),
            network: Box::new(|| Ok(network("255.255.255.0"))),
            start_mdns: Box::new(move || {
                let event = if first {
                    first = false;
                    if !interrupted {
                        return Err(io::Error::other("startup failed"));
                    }
                    ServiceEvent::SearchStopped(SERVICE.into())
                } else {
                    assert!(mdns_clock.get() - start >= Duration::from_secs(1));
                    resolved(
                        "new",
                        "192.168.1.8",
                        &broadcast_for(0, *b"NewM", Some(b"New")),
                    )
                };
                Ok(MockMdns {
                    clock: mdns_clock.clone(),
                    start: mdns_clock.get(),
                    events: [(Duration::from_millis(20), event)].into(),
                    multicast: Ok((1, 0)),
                })
            }),
            start_ble: Box::new(move || {
                Some(MockBle {
                    clock: ble_clock.clone(),
                    start,
                    state: ble::ScannerState::Running.into(),
                    extended: None.into(),
                    scan_mode: None.into(),
                    packets: std::cell::RefCell::new(
                        [(
                            Duration::from_millis(100),
                            ble_fragments(*b"Good", Some("MiBle"), Some("192.168.1.150:1234")),
                        )]
                        .into(),
                    ),
                    activate_at: None,
                })
            }),
            sleep: Box::new(move |d| sleep.advance(d)),
        };
        let (report, peer) = run_with(
            &mut driver,
            Duration::from_secs(3),
            None,
            Some(Target::Named("New")),
            &|| false,
        )
        .unwrap();
        assert!(peer.unwrap().via_mdns());
        assert!(!report.mdns_error);
        assert_eq!(report.mdns_ipv4, 1);
        assert_eq!(report.devices.len(), 2);
        assert_eq!(report.ble_endpoints, 1);
    }
}

#[test]
fn repeated_mdns_failures_respect_backoff_deadline_and_cancellation() {
    for cancel in [false, true] {
        let start = Instant::now();
        let clock = FakeClock::new(start);
        let now = clock.clone();
        let sleep = clock.clone();
        let mdns_clock = clock.clone();
        let starts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = starts.clone();
        let mut driver = Driver::<MockMdns, MockBle> {
            now: Box::new(move || now.get()),
            network: Box::new(|| Ok(network("255.255.255.0"))),
            start_mdns: Box::new(move || {
                recorded
                    .borrow_mut()
                    .push((mdns_clock.get() - start).as_secs());
                Err(io::Error::other("offline"))
            }),
            start_ble: Box::new(|| None),
            sleep: Box::new(move |d| {
                assert!(d > Duration::ZERO && d <= TICK);
                sleep.advance(d);
            }),
        };
        let result = run_with(&mut driver, Duration::from_secs(91), None, None, &|| {
            cancel && clock.get() - start >= Duration::from_millis(1350)
        });
        if cancel {
            assert!(result.is_ok());
            assert_eq!(clock.get() - start, Duration::from_millis(1400));
            assert_eq!(*starts.borrow(), [0, 1]);
        } else {
            assert!(result.is_err());
            assert_eq!(clock.get() - start, Duration::from_secs(91));
            assert_eq!(*starts.borrow(), [0, 1, 3, 7, 15, 31, 61]);
        }
    }
}

#[test]
fn interrupted_mdns_keeps_only_hidden_identity_until_withdrawal() {
    let net = network("255.255.255.0");
    let mut state = BrowseState::default();
    state.observe(
        resolved(
            "one",
            "192.168.1.8",
            &broadcast_for(8, *b"Orca", Some(b"secret")),
        ),
        &net.local,
    );
    state.invalidate_mdns();
    assert!(state.candidates().is_empty());
    state.observe_ble(beacon(Some("192.168.1.20:42")), Instant::now(), &net);
    let id = DeviceId {
        device_type: 1,
        id: *b"Orca",
    };
    let peer = &state.candidates()[&id];
    assert_eq!(peer.addr, "192.168.1.20:42".parse().unwrap());
    assert!(!peer.via_mdns());
    assert!(peer.name.is_none());
    assert!(state.hidden_names().contains(&id));
    state.observe(
        ServiceEvent::ServiceRemoved(SERVICE.into(), format!("one.{SERVICE}")),
        &net.local,
    );
    assert!(state.named_peer("nearby").unwrap().is_some());
}
