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
    assert_eq!(state.0.len(), 2);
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
    for observation in state.0.values_mut() {
        if let Observation::Remote(_, device, _) = observation {
            device.name = None;
        }
    }
    assert_eq!(state.candidates().len(), 2);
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
    let result = browse(
        &daemon,
        &HashSet::new(),
        Duration::from_secs(3),
        None,
        None,
        &|| false,
    );
    daemon
        .shutdown()
        .unwrap()
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    let report = result.unwrap().snapshot(1);
    assert_eq!(report.local, 1, "{report:?}");
    assert!(report.devices.is_empty());
}
