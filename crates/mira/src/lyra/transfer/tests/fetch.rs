use super::*;

#[test]
fn pairing_parameters_match_external_hkdf_vector() {
    // Node crypto.hkdfSync with synthetic input and client/server randoms.
    // This pins the configured value and ordering, not its historical origin.
    use sha2::Digest;
    let mut key = [0; 32];
    hkdf::Hkdf::<Sha256>::new(Some(&crate::lyra::SALT), &[17; 32])
        .expand_multi_info(&[&[25; 32], &[89; 32]], &mut key)
        .unwrap();
    let digest: [u8; 32] = Sha256::digest(key).into();
    assert_eq!(
        digest,
        [
            132, 129, 223, 184, 217, 161, 94, 160, 122, 35, 56, 32, 113, 10, 73, 172, 216, 149, 90,
            91, 105, 147, 116, 170, 204, 16, 193, 80, 241, 111, 198, 133
        ]
    );
}

#[test]
fn fetch_reauthenticates_then_receives_fragmented_unicode_over_udp() -> Result<()> {
    let text = "📋多行\n".repeat(3900);
    fetch_text(PeerKind(1), false, false, &text, true)?;
    fetch_text(PeerKind(1), true, false, &text, true)?;
    fetch_text(PeerKind(1), true, true, &text, true)
}

#[test]
fn short_mode_fetches_combined_plain_text_over_udp() -> Result<()> {
    fetch_text(PeerKind(1), false, false, "888888", false)
}

fn combined_fetch(sync: &mut ClipboardSync, uid: &str, pc: &mut Transport) -> Result<Transfer> {
    // A combined topic can carry a preview. Never paste the preview as the body.
    let packet = [0, 2, 0x20, QUERY.sequence << 1, 239, 1, b'p'];
    let payload = [vec![1], integer(1, 4), message(8, &message(1, &packet))].concat();
    let event = crate::lyra::clipboard::clipboard_event(&payload).unwrap();
    let mut active = None;
    let mut events = Vec::new();
    crate::lyra::apply_incoming(event, sync, uid, &mut active, &mut None, pc, &mut |event| {
        events.push(event);
        Ok(())
    })?;
    assert!(matches!(
        events.as_slice(),
        [SessionEvent::ClipboardFetching]
    ));
    Ok(active.expect("combined notification must trigger a text request"))
}

#[test]
fn short_fetch_checks_utf8_bytes_without_truncating_or_overwriting() -> Result<()> {
    let boundary = "汉".repeat(1024);
    for (body, accepted) in [(boundary.clone(), true), (format!("{boundary}x"), false)] {
        let current = Arc::new(Mutex::new("before".to_owned()));
        let mut sync = ClipboardSync::simulated_short(current.clone());
        let (mut pc, _phone) = links()?;
        let mut job = combined_fetch(&mut sync, "1234", &mut pc)?;
        assert_eq!(*current.lock().unwrap(), "before");
        job.phase = Phase::Writing(Zeroizing::new(body));
        let (done, event) = job.poll(&mut pc, &mut sync)?;
        assert!(done);
        if accepted {
            assert!(matches!(
                event,
                Some(SessionEvent::ClipboardReceived { bytes: 3072 })
            ));
            assert_eq!(*current.lock().unwrap(), boundary);
        } else {
            assert!(matches!(event, Some(SessionEvent::ClipboardUnsupported)));
            assert_eq!(*current.lock().unwrap(), "before");
        }
        assert!(sync.poll_for_send()?.is_none());
    }
    Ok(())
}

#[test]
fn short_mode_keeps_image_and_file_pulls_disabled() -> Result<()> {
    use crate::lyra::clipboard::ClipboardEvent;
    let mut sync = ClipboardSync::simulated_short(Default::default());
    let (mut pc, _phone) = links()?;
    for event in [
        ClipboardEvent::Image(QUERY),
        ClipboardEvent::File(QUERY, "test.txt".into()),
    ] {
        let mut active = None;
        let mut pending = None;
        let mut events = Vec::new();
        crate::lyra::apply_incoming(
            event,
            &mut sync,
            "1234",
            &mut active,
            &mut pending,
            &mut pc,
            &mut |event| {
                events.push(event);
                Ok(())
            },
        )?;
        assert!(matches!(
            events.as_slice(),
            [SessionEvent::ClipboardUnsupported]
        ));
        assert!(active.is_none() && pending.is_none());
    }
    Ok(())
}

// Both grant modes use the same reauthenticated control channel and
// session-specific media key. No legacy peer gets a clear text query.
#[test]
fn tablet_fetch_reauthenticates_short_and_fragmented_text() -> Result<()> {
    fetch_text(PeerKind(2), false, false, "来自平板", false)?;
    fetch_text(PeerKind(2), true, false, &"平板📋".repeat(3500), true)
}

fn fetch_text(
    kind: PeerKind,
    ack_only: bool,
    legacy: bool,
    text: &str,
    long_text: bool,
) -> Result<()> {
    let (creds, phone, leaf) = devices(kind);
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind,
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    let current = Arc::new(Mutex::new("before".to_owned()));
    let mut clipboard = if long_text {
        ClipboardSync::simulated(current.clone())
    } else {
        ClipboardSync::simulated_short(current.clone())
    };
    let mut job = combined_fetch(&mut clipboard, &creds.uid, &mut pc)?;
    let initial = recv_frame(&mut remote, WAIT)?;
    let full = number(nested(&initial[4..], &[2, 1])?, 3)? as u32;
    assert_eq!(nested(&initial[4..], &[2, 1, 5, 6, 4])?, SERVICE);
    let sync = from_phone(full, SLOT, &inner(5, 6, &message(4, SERVICE)), None)?;
    deliver(&mut job, &mut pc, &mut remote, &mut peer, sync)?;
    let hello = recv_frame(&mut remote, WAIT)?;
    let suite = nested(&hello[4..], &[2, 1, 5, 7, 2, 6, 2, 1])?;
    let client = nested(suite, &[5, 2])?;
    let nonce = nested(suite, &[2])?;
    let secret = SecretKey::from_slice(&[9; 32])?;
    let point = secret.public_key().to_sec1_point(false);
    let public = point.as_bytes();
    let shared = p256::ecdh::diffie_hellman(
        secret.to_nonzero_scalar(),
        PublicKey::from_sec1_bytes(client)?.as_affine(),
    );
    let raw = shared.raw_secret_bytes().as_slice();
    let sig: Signature = phone.try_sign(&[public, client].concat())?;
    let proof = [message(1, &leaf), message(2, sig.to_der().as_bytes())].concat();
    let server_hello = client_hello(public, &[8; 32]);
    let notify = [
        message(1, nested(&server_hello, &[6, 2, 1])?),
        message(2, &seal(raw, &proof)?),
    ]
    .concat();
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        from_phone(full, SLOT, &auth(2, 3, &notify), None)?,
    )?;
    let client_proof = recv_frame(&mut remote, WAIT)?;
    let proof = open(raw, nested(&client_proof[4..], &[2, 1, 5, 7, 2, 6, 4, 1])?)?;
    creds.signer.verifying_key().verify(
        &[client, public].concat(),
        &Signature::from_der(nested(&proof, &[2])?)?,
    )?;
    let mut key = [0; 32];
    hkdf::Hkdf::<Sha256>::new(Some(&crate::lyra::SALT), raw)
        .expand_multi_info(&[nonce, &[8; 32]], &mut key)
        .unwrap();
    let finish = message(1, &seal(&key, &[raw, public].concat())?);
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        from_phone(full, SLOT, &auth(4, 5, &finish), None)?,
    )?;
    assert!(
        peer.fetch_keys
            .0
            .front()
            .is_some_and(|confirmed| **confirmed == key)
    );
    let service = recv_frame(&mut remote, WAIT)?;
    let request = open(&key, nested(&service[4..], &[2, 1, 5])?)?;
    assert_eq!(nested(&request, &[2, 2])?, SERVICE);
    let accepted = if ack_only {
        [8, 3, 34, 0]
    } else {
        [8, 2, 26, 0]
    };
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        from_phone(full, SLOT, &accepted, None)?,
    )?;
    assert!(matches!(job.phase, Phase::Service(_)));
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        from_phone(full, SLOT, &accepted, Some(&key))?,
    )?;
    if !ack_only {
        assert_eq!(recv_frame(&mut remote, WAIT)?[0], 17);
    }
    let port = recv_frame(&mut remote, WAIT)?;
    assert_eq!(&port[4..6], &[11, 1]);
    let plain = open(&key, &port[6..])?;
    let port = codec::port_message(&plain, 2)?;
    let transfer = nested(port, &[4])?;
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_read_timeout(Some(WAIT))?;
    let grant = [
        integer(1, number(port, 1)?),
        integer(2, 37),
        integer(3, socket.local_addr()?.port().into()),
        integer(5, 1),
    ]
    .concat();
    // A late grant may have either the previous channel key or a stale ID.
    // Neither should prevent the genuine grant from completing this transfer.
    let stale = [integer(1, 0), integer(2, 37), integer(3, 42)].concat();
    for packet in [
        codec::control(SLOT, 3, &stale, None)?,
        codec::control(12, 3, &grant, None)?,
        codec::control(12, 3, &grant, Some(&key))?,
        codec::control(SLOT, 3, &grant, Some(&[9; 32]))?,
        codec::control(SLOT, 3, &stale, Some(&key))?,
    ] {
        deliver(&mut job, &mut pc, &mut remote, &mut peer, packet)?;
        assert!(matches!(job.phase, Phase::Port { hint: None, .. }));
    }
    let deadline = job.deadline;
    let candidate = if legacy {
        [grant.clone(), message(7, &[42; 32])].concat()
    } else {
        // A sealed grant must win over an earlier conflicting hint.
        [
            integer(1, number(port, 1)?),
            integer(2, 38),
            integer(3, socket.local_addr()?.port().into()),
            integer(5, 1),
        ]
        .concat()
    };
    let slot = if ack_only { 11 } else { SLOT };
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(slot, 3, &candidate, None)?,
    )?;
    assert_eq!(job.deadline, deadline);
    let Phase::Port {
        hint: Some(PortHint::Waiting { after, address, .. }),
        ..
    } = &mut job.phase
    else {
        bail!("missing legacy hint")
    };
    assert_eq!(*address, socket.local_addr()?);
    if legacy {
        *after = Instant::now();
        assert!(matches!(job.poll(&mut pc, &mut clipboard)?, (false, None)));
        assert_eq!(job.deadline, deadline);
    } else {
        deliver(
            &mut job,
            &mut pc,
            &mut remote,
            &mut peer,
            codec::control(slot, 3, &grant, Some(&key))?,
        )?;
    }
    if legacy {
        assert!(matches!(
            job.phase,
            Phase::Port {
                hint: Some(PortHint::Trying { .. }),
                ..
            }
        ));
    } else {
        assert!(matches!(job.phase, Phase::Media(_)));
    }
    let mut buf = [0; 2048];
    let (n, addr) = socket.recv_from(&mut buf)?;
    socket.connect(addr)?;
    let mut media = Transport::new(socket)?;
    media.ingest(&buf[..n])?;
    assert_eq!(
        codec::association_limit(&recv_frame(&mut media, WAIT)?, 37, false)?,
        0xff00
    );
    media.send(&codec::association(37, true, 0xff00))?;
    let (request, _) = media_reply(&mut job, &mut pc, &mut clipboard, &mut media)?;
    let request = codec::decrypt(transfer, &request)?;
    assert_eq!(
        codec::payload(&request)?,
        &[8, 0, 18, 7, 8, 23, 16, 0, 24, 236, 1]
    );
    let mut item = vec![8, 23, 16, 0];
    if !ack_only {
        item.extend([24, 236, 1, 32, 0]);
    }
    item.extend(peer_bytes(42, text.as_bytes()));
    let response = Zeroizing::new([vec![8, 2], peer_bytes(34, &item)].concat());
    media.send(&codec::application(transfer, &response)?)?;
    let deadline = Instant::now() + WAIT;
    loop {
        let (done, event) = job.poll(&mut pc, &mut clipboard)?;
        if done {
            assert!(
                matches!(event, Some(SessionEvent::ClipboardReceived { bytes }) if bytes == text.len())
            );
            break;
        }
        media.receive(Instant::now() + Duration::from_millis(5))?;
        ensure!(Instant::now() < deadline, "missing response");
    }
    assert_eq!(*current.lock().unwrap(), text);
    assert!(clipboard.poll_for_send()?.is_none());
    Ok(())
}
