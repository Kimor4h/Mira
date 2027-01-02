use super::*;

#[test]
fn serve_requires_signed_phone_and_bound_keys_then_answers_one_request() -> Result<()> {
    serve_text(PeerKind(2), false, &[], SESSION)?;
    serve_text(PeerKind(2), true, &[], SESSION)?;
    serve_text(PeerKind(1), false, &[], SESSION)?;
    serve_text(PeerKind(1), true, &[], SESSION)
}

#[test]
fn reverse_offer_uses_the_confirmed_context_even_after_fetch_cancellation() -> Result<()> {
    // Cancel before any media exists, in Service and Port respectively.
    serve_text(PeerKind(1), true, &[21], [21; 32])?;
    serve_text(PeerKind(1), false, &[21, 22], [22; 32])?;
    // A retained older context and the main channel must both remain usable.
    serve_text(PeerKind(1), true, &[21, 22, 23, 24, 25], [22; 32])?;
    serve_text(PeerKind(1), false, &[21, 22], SESSION)
}

fn cancel_confirmed_fetch(
    peer: &mut Peer<'_>,
    pc: &mut Transport,
    remote: &mut Transport,
    seed: u8,
    reach_port: bool,
) -> Result<()> {
    let mut job = Transfer::fetch(QUERY, Stamp::Empty, &peer.creds.uid, pc)?;
    recv_frame(remote, WAIT)?;
    let full = job.full;
    let channel = [seed; 32];
    job.remote = 11;
    job.phase = Phase::Finish(Pending {
        key: Zeroizing::new(channel),
        proof: Zeroizing::new(vec![42; 32]),
    });
    let invalid = message(1, &seal(&channel, &[43; 32])?);
    let previous = peer.fetch_keys.0.len();
    assert!(
        deliver(
            &mut job,
            pc,
            remote,
            peer,
            from_phone(full, SLOT, &auth(4, 5, &invalid), None)?,
        )
        .is_err()
    );
    assert_eq!(peer.fetch_keys.0.len(), previous);
    assert!(!peer.fetch_keys.0.iter().any(|key| **key == channel));

    let finish = message(1, &seal(&channel, &[42; 32])?);
    deliver(
        &mut job,
        pc,
        remote,
        peer,
        from_phone(full, SLOT, &auth(4, 5, &finish), None)?,
    )?;
    assert!(matches!(job.phase, Phase::Service(_)));
    recv_frame(remote, WAIT)?;
    if reach_port {
        deliver(
            &mut job,
            pc,
            remote,
            peer,
            from_phone(full, SLOT, &[8, 3, 34, 0], Some(&channel))?,
        )?;
        assert!(matches!(job.phase, Phase::Port { .. }));
        recv_frame(remote, WAIT)?;
    }
    cancel(&mut Some(job), pc);
    recv_frame(remote, WAIT)?;
    Ok(())
}

fn serve_text(kind: PeerKind, peer_slot: bool, fetches: &[u8], channel: [u8; 32]) -> Result<()> {
    let (creds, phone, _) = devices(kind);
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind,
        key: phone.verifying_key(),
        main_session: &SESSION,
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    for (index, &seed) in fetches.iter().enumerate() {
        cancel_confirmed_fetch(&mut peer, &mut pc, &mut remote, seed, index % 2 == 1)?;
    }
    assert_eq!(peer.fetch_keys.0.len(), fetches.len().min(4));
    let text = if peer_slot {
        // The reported send/offer failure was for 9,177 UTF-8 bytes.
        "汉".repeat(9177 / 3)
    } else {
        "汉".repeat(MAX_TEXT / 3)
    };
    let current = Arc::new(Mutex::new(String::new()));
    let mut clipboard = ClipboardSync::simulated(current.clone());
    *current.lock().unwrap() = text.clone();
    let mut active = None;
    crate::lyra::flush_clipboard(
        &mut clipboard,
        &mut active,
        &mut pc,
        &SESSION,
        &mut |event| {
            assert!(matches!(
                event,
                SessionEvent::ClipboardOffered { bytes } if bytes == text.len()
            ));
            Ok(())
        },
    )?;
    let announcement = recv_frame(&mut remote, WAIT)?;
    let topic = open(&SESSION, &announcement[6..])?;
    assert_eq!(
        nested(&topic[1..], &[8, 1])?,
        &[0, 2, 0x22, if peer_slot { 4 } else { 5 }, 236, 0]
    );
    let service: &[u8] = if peer_slot {
        b"pcmanager:universalClipboard"
    } else {
        SERVICE
    };
    let challenge = [4; 32];
    let sig: Signature = phone.try_sign(&challenge)?;
    let sync = |challenge: &[u8]| -> Result<Vec<u8>> {
        let mut proof = peer_bytes(10, challenge);
        proof.extend(peer_bytes(18, sig.to_der().as_bytes()));
        let role = [vec![8, 2], peer_bytes(26, &proof)].concat();
        let group = [vec![8, 1], peer_bytes(26, &role)].concat();
        // A hint above 1 can still name the main session, and vice versa.
        let mut sync = integer(3, if peer_slot { 134 } else { 1 });
        sync.extend(peer_bytes(34, service));
        sync.extend(peer_bytes(50, &seal(&channel, &group)?));
        let payload = [vec![8, 5], peer_bytes(50, &sync)].concat();
        from_phone(42, 0, &payload, None)
    };
    // Exercise actual session dispatch, not just handle(): the old exchange
    // discarded the entire offer after any proof error.
    let deadline = active.as_ref().unwrap().deadline;
    let bad = if peer_slot {
        let body = [
            integer(3, 1),
            message(4, service),
            message(6, &seal(&[8; 32], b"old context")?),
        ]
        .concat();
        from_phone(83, 0, &inner(5, 6, &body), None)?
    } else {
        sync(&[7; 32])?
    };
    let expected = if peer_slot {
        "sync_credential_auth"
    } else {
        "sync_signature_invalid"
    };
    for attempt in 0..2 {
        remote.send(&bad)?;
        let frame = recv_frame(&mut pc, WAIT)?;
        let outcome = dispatch(&mut active, frame[0], &frame[4..], &mut peer, &mut pc);
        if attempt == 0 {
            let Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(issue))) = outcome
            else {
                bail!("missing offer rejection")
            };
            assert_eq!(
                (issue.direction, issue.stage, issue.reason),
                ("send", "offer", expected)
            );
        } else {
            assert!(matches!(outcome, Dispatch::Rejected(None)));
        }
        let pending = active.as_ref().unwrap();
        assert!(matches!(pending.phase, Phase::Offered));
        assert_eq!(
            (pending.full, pending.remote, pending.deadline),
            (0, 0, deadline)
        );
    }
    assert!(
        remote
            .receive(Instant::now() + Duration::from_millis(20))?
            .is_none()
    );
    remote.send(&sync(&challenge)?)?;
    let frame = recv_frame(&mut pc, WAIT)?;
    assert!(matches!(
        dispatch(&mut active, frame[0], &frame[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    let mut job = active.unwrap();
    assert!(matches!(job.phase, Phase::Accept { .. }));
    assert!(job.wait_hint.is_none());
    let answer = recv_frame(&mut remote, WAIT)?;
    let proof = open(&channel, nested(&answer[4..], &[2, 1, 5, 6, 6])?)?;
    creds.signer.verifying_key().verify(
        nested(&proof, &[3, 3, 1])?,
        &Signature::from_der(nested(&proof, &[3, 3, 2])?)?,
    )?;
    let transfer = [5; 32];
    let keys = |key: &[u8]| {
        [
            integer(1, 12),
            integer(2, 1),
            integer(3, 42),
            message(4, key),
            message(5, &[6; 32]),
        ]
        .concat()
    };
    let user = inner(1, 10, &keys(&transfer));
    let request = [message(2, service), message(3, &user)].concat();
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        from_phone(42, SLOT, &inner(1, 2, &request), Some(&channel))?,
    )?;
    let accept = recv_frame(&mut remote, WAIT)?;
    let accepted = open(&channel, nested(&accept[4..], &[2, 1, 5])?)?;
    assert_eq!(number(&accepted, 1)?, 2);
    if channel != SESSION {
        deliver(
            &mut job,
            &mut pc,
            &mut remote,
            &mut peer,
            codec::control(SLOT, 2, &keys(&transfer), Some(&SESSION))?,
        )?;
        assert!(matches!(job.phase, Phase::Bound { .. }));
    }
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(SLOT, 2, &keys(&transfer), None)?,
    )?;
    assert_eq!(job.wait_hint, Some("unverified_port_request"));
    assert!(matches!(job.phase, Phase::Bound { .. }));
    let stale_nonce = [
        integer(1, 12),
        integer(2, 1),
        integer(3, 41),
        message(4, &transfer),
        message(5, &[6; 32]),
    ]
    .concat();
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(SLOT, 2, &stale_nonce, None)?,
    )?;
    let stale_request = [
        integer(1, 13),
        integer(2, 1),
        message(4, &[8; 32]),
        message(5, &[6; 32]),
    ]
    .concat();
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(SLOT, 2, &stale_request, Some(&channel))?,
    )?;
    assert!(matches!(job.phase, Phase::Bound { .. }));
    assert!(
        deliver(
            &mut job,
            &mut pc,
            &mut remote,
            &mut peer,
            codec::control(SLOT, 2, &keys(&[9; 32]), Some(&channel))?
        )
        .is_err()
    );
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(
            if peer_slot { 11 } else { SLOT },
            2,
            &keys(&transfer),
            Some(&channel),
        )?,
    )?;
    let response = recv_frame(&mut remote, WAIT)?;
    assert_eq!(&response[4..6], &[11, 1]);
    let control = open(&channel, &response[6..])?;
    let reply = codec::port_message(&control, 3)?;
    assert_eq!(number(reply, 1)?, 12);
    let port = number(reply, 3)?;
    let Phase::Media(channel) = &mut job.phase else {
        bail!("missing listener")
    };
    assert_eq!(channel.timeout_reason(), "no_peer_datagram");
    if !peer_slot {
        channel.retry_legacy_reply(&mut pc, Instant::now() + Duration::from_secs(2))?;
        let legacy = recv_frame(&mut remote, WAIT)?;
        assert_eq!(&legacy[4..6], &[11, 0]);
        assert_eq!(&legacy[6..], control.as_slice());
    }
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.connect(("127.0.0.1", u16::try_from(port)?))?;
    let mut media = Transport::new(socket)?;
    const LIMIT: u32 = 16 * 1024;
    let mut association = vec![1, 1, 255, 255, 0, 0, 0, 46, 0, 0, 1, 0, 0, 0, 0, 0, 0, 36];
    for (tag, field) in [(0, 1u32), (1, 1), (2, LIMIT)] {
        association.extend([0, 3, 0, tag, 0, 0, 0, 4]);
        association.extend(field.to_be_bytes());
    }
    assert_eq!(association, codec::association(1, false, LIMIT));
    if peer_slot {
        // Some SDK peers send the tagged fields out of order and seal client-info.
        association[18..].rotate_left(12);
        let mut packet = vec![0x81, 4];
        packet.extend(u16::try_from(association.len() + 32)?.to_be_bytes());
        packet.extend(seal(&transfer, &association)?);
        association = packet;
    }
    media.send(&association)?;
    let (answer, _) = media_reply(&mut job, &mut pc, &mut clipboard, &mut media)?;
    assert_eq!(codec::association_limit(&answer, 1, true)?, LIMIT);
    let query = Query {
        sequence: 2,
        item: 0,
    };
    let request = [8, 0, 18, 7, 8, 2, 16, 0, 24, 236, 1];
    assert_eq!(codec::request(query), request);
    media.send(&codec::application(&transfer, &request)?)?;
    // Consume the request while the clipboard is busy. Recovery must not
    // require a duplicate request, nor count the failed read as a send.
    let Phase::Media(channel) = &mut job.phase else {
        bail!("missing media channel")
    };
    let mut read_attempted = false;
    let deadline = Instant::now() + WAIT;
    while !read_attempted {
        let step = channel.poll(query, &job.direction, None, |_| {
            read_attempted = true;
            Err(io::ErrorKind::WouldBlock.into())
        })?;
        assert!(matches!(step, Progress::Waiting));
        assert!(
            media
                .receive(Instant::now() + Duration::from_millis(5))?
                .is_none()
        );
        ensure!(Instant::now() < deadline, "missing text request");
    }
    let (response, event) = media_reply(&mut job, &mut pc, &mut clipboard, &mut media)?;
    assert!(matches!(
        event,
        Some(SessionEvent::ClipboardSent { bytes }) if bytes == text.len()
    ));
    let mut fragments = codec::Fragments::default();
    assert!(response.len() <= LIMIT as usize);
    let count = if peer_slot { 1 } else { 4 };
    assert_eq!(&response[4..8], &[0, 0, 0, count]);
    let mut record = fragments.push(&transfer, &response)?;
    for index in 1..count {
        assert!(record.is_none());
        let (packet, event) = media_reply(&mut job, &mut pc, &mut clipboard, &mut media)?;
        assert!(event.is_none());
        assert!(packet.len() <= LIMIT as usize);
        assert_eq!(&packet[4..8], &[0, index, 0, count]);
        record = fragments.push(&transfer, &packet)?;
    }
    assert_eq!(codec::text(codec::payload(&record.unwrap())?, query)?, text);
    *current.lock().unwrap() = "new".into();
    assert!(clipboard.poll_for_send()?.is_some());
    assert!(!clipboard.receive_remote(&text)?);
    assert_eq!(*current.lock().unwrap(), "new");
    Ok(())
}

#[test]
fn reject_evicted_foreign_and_reconnected_contexts_without_binding_or_replying() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut keys = FetchKeys::default();
    for seed in 1..=5 {
        keys.remember(&Zeroizing::new([seed; 32]));
    }
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        fetch_keys: &mut keys,
        address: remote.local_addr()?,
    };
    let request = |seed: u8, signer: &SigningKey, context: u64| -> Result<_> {
        let challenge = [17; 32];
        let signature: Signature = signer.try_sign(&challenge)?;
        let proof = [
            message(1, &challenge),
            message(2, signature.to_der().as_bytes()),
        ]
        .concat();
        let credential = inner(1, 3, &inner(2, 3, &proof));
        let sync = [
            integer(3, context),
            message(4, SERVICE),
            message(6, &seal(&[seed; 32], &credential)?),
        ]
        .concat();
        from_phone(42, 0, &inner(5, 6, &sync), None)
    };
    let mut reject = |peer: &mut Peer<'_>, frame: Vec<u8>, reason| -> Result<()> {
        let mut active = Some(Transfer::offer(1, "fixture"));
        let deadline = active.as_ref().unwrap().deadline;
        let outcome = dispatch(&mut active, 17, &frame[4..], peer, &mut pc);
        let Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(issue))) = outcome
        else {
            bail!("expected an isolated rejection")
        };
        assert_eq!(issue.reason, reason);
        let job = active.unwrap();
        assert!(matches!(job.phase, Phase::Offered));
        assert_eq!((job.full, job.remote, job.deadline), (0, 0, deadline));
        Ok(())
    };
    reject(
        &mut peer,
        request(1, &phone, 134)?,
        "sync_other_key_context",
    )?;
    reject(&mut peer, request(9, &phone, 1)?, "sync_credential_auth")?;
    reject(
        &mut peer,
        request(5, &creds.signer, u32::MAX.into())?,
        "sync_signature_invalid",
    )?;
    let mut fresh = FetchKeys::default();
    peer.fetch_keys = &mut fresh;
    reject(
        &mut peer,
        request(5, &phone, 134)?,
        "sync_other_key_context",
    )?;
    assert!(
        remote
            .receive(Instant::now() + Duration::from_millis(20))?
            .is_none()
    );
    Ok(())
}
