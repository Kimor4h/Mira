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

fn dispatch_frame(
    active: &mut Option<Transfer>,
    peer: &mut Peer<'_>,
    pc: &mut Transport,
    remote: &mut Transport,
    frame: &[u8],
) -> Result<Dispatch> {
    remote.send(frame)?;
    let frame = recv_frame(pc, WAIT)?;
    Ok(dispatch(active, frame[0], &frame[4..], peer, pc))
}

fn pending_fetch(
    peer: &Peer<'_>,
    pc: &mut Transport,
    remote: &mut Transport,
    channel: [u8; 32],
) -> Result<Transfer> {
    let mut job = Transfer::fetch(QUERY, Stamp::Empty, &peer.creds.uid, pc)?;
    recv_frame(remote, WAIT)?;
    job.remote = 11;
    job.phase = Phase::Finish(Pending {
        key: Zeroizing::new(channel),
        proof: Zeroizing::new(vec![42; 32]),
    });
    Ok(job)
}

fn finish(full: u32, channel: &[u8], proof: u8) -> Result<Vec<u8>> {
    let confirmation = message(1, &seal(channel, &[proof; 32])?);
    from_phone(full, SLOT, &auth(4, 5, &confirmation), None)
}

#[test]
fn dispatch_fetch_keys_deduplicate_and_evict_in_order() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    let order = |keys: &FetchKeys| keys.0.iter().map(|key| **key).collect::<Vec<_>>();
    let steps: &[(u8, &[u8])] = &[
        (1, &[1]),
        (2, &[2, 1]),
        (3, &[3, 2, 1]),
        (4, &[4, 3, 2, 1]),
        (2, &[2, 4, 3, 1]),
        (2, &[2, 4, 3, 1]),
        (5, &[5, 2, 4, 3]),
    ];
    for (index, &(seed, expected)) in steps.iter().enumerate() {
        cancel_confirmed_fetch(&mut peer, &mut pc, &mut remote, seed, index % 2 == 1)?;
        let expected: Vec<[u8; 32]> = expected.iter().map(|&n| [n; 32]).collect();
        assert_eq!(order(peer.fetch_keys), expected);
    }
    // Evicted key 1 is rejected; retained keys 2 and 5 are accepted.
    let mut evicted = Some(Transfer::offer(1, "evicted"));
    let bad = signed_sync(&phone, &[1; 32], SERVICE, 134, &[10; 32])?;
    assert!(matches!(
        dispatch_frame(&mut evicted, &mut peer, &mut pc, &mut remote, &bad)?,
        Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(issue)))
            if issue.reason == "sync_other_key_context"
    ));
    for (seq, seed) in [(2, 2u8), (3, 5u8)] {
        let mut active = Some(Transfer::offer(seq, "retained"));
        let good = signed_sync(&phone, &[seed; 32], SERVICE, 134, &[20 + seq; 32])?;
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &good)?,
            Dispatch::Accepted
        ));
        recv_frame(&mut remote, WAIT)?;
        cancel(&mut active, &mut pc);
        recv_frame(&mut remote, WAIT)?;
    }
    Ok(())
}

#[test]
fn binding_and_port_enforce_route_consistency_including_sign_extended_int32() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    cancel_confirmed_fetch(&mut peer, &mut pc, &mut remote, 21, false)?;
    let channel = [21; 32];
    let high_full: u32 = 0xF08E_A343;
    let sign_extended: u64 = high_full as i32 as i64 as u64;
    let wrong_high: u64 = (high_full - 1) as i32 as i64 as u64;
    let bogus_upper: u64 = (1u64 << 32) | u64::from(high_full);
    let transfer = [5; 32];

    let sync_for = |full: u32, nonce: u8| -> Result<Vec<u8>> {
        let cred = signed_credential(&phone, &[nonce; 32])?;
        let mut sync = integer(3, 134);
        sync.extend(peer_bytes(34, SERVICE));
        sync.extend(peer_bytes(50, &seal(&channel, &cred)?));
        from_phone(full, 0, &[vec![8, 5], peer_bytes(50, &sync)].concat(), None)
    };
    let bind_frame = |full: u32, field3: Option<u64>, key: &[u8]| -> Result<Vec<u8>> {
        let mut fields = [integer(1, 12), integer(2, 1)].concat();
        if let Some(value) = field3 {
            fields.extend(integer(3, value));
        }
        fields.extend(message(4, &transfer));
        fields.extend(message(5, &[6; 32]));
        let user = inner(1, 10, &fields);
        let request = [message(2, SERVICE), message(3, &user)].concat();
        from_phone(full, SLOT, &inner(1, 2, &request), Some(key))
    };

    // 1) Offer #1 accepts a real-HyperOS-style service binding (omitting field 3),
    //    then cancels before media. Save its exact encrypted ServiceRequest payload.
    let mut first = Some(Transfer::offer(1, "first"));
    assert!(matches!(
        dispatch_frame(
            &mut first,
            &mut peer,
            &mut pc,
            &mut remote,
            &sync_for(100, 1)?
        )?,
        Dispatch::Accepted
    ));
    recv_frame(&mut remote, WAIT)?;
    let first_bind = bind_frame(100, None, &channel)?;
    assert!(matches!(
        dispatch_frame(&mut first, &mut peer, &mut pc, &mut remote, &first_bind)?,
        Dispatch::Accepted
    ));
    recv_frame(&mut remote, WAIT)?;
    cancel(&mut first, &mut pc);
    recv_frame(&mut remote, WAIT)?;

    // 2) Offer #2 on high-bit full rejects mismatched binding field 3 (including non-matching
    //    64-bit values), ignores replayed ServiceRequest ciphertext rewritten to the new full,
    //    and accepts sign-extended int32 field 3 on both binding and PortRequest.
    for bad_field3 in [42, wrong_high, bogus_upper] {
        let mut active = Some(Transfer::offer(2, "bad-bind"));
        assert!(matches!(
            dispatch_frame(
                &mut active,
                &mut peer,
                &mut pc,
                &mut remote,
                &sync_for(high_full, 2)?
            )?,
            Dispatch::Accepted
        ));
        recv_frame(&mut remote, WAIT)?;
        let bad = bind_frame(high_full, Some(bad_field3), &channel)?;
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &bad)?,
            Dispatch::Rejected(Some(SessionEvent::ClipboardFailed(issue)))
                if (issue.stage, issue.reason) == ("service_request", "binding_full_mismatch")
        ));
        assert!(active.is_none());
        recv_frame(&mut remote, WAIT)?;
    }

    let mut active = Some(Transfer::offer(3, "good-high-full"));
    assert!(matches!(
        dispatch_frame(
            &mut active,
            &mut peer,
            &mut pc,
            &mut remote,
            &sync_for(high_full, 3)?
        )?,
        Dispatch::Accepted
    ));
    recv_frame(&mut remote, WAIT)?;
    let accept_deadline = active.as_ref().unwrap().deadline;
    // Replay the exact encrypted ServiceRequest from Offer #1 under the new outer full.
    let replayed_logical = [
        integer(1, 11),
        integer(2, SLOT.into()),
        integer(3, high_full.into()),
        integer(4, 1),
        message(5, nested(&first_bind[4..], &[2, 1, 5])?),
    ]
    .concat();
    let replayed_frame = frame(17, &message(2, &message(1, &replayed_logical)))?;
    assert!(matches!(
        dispatch_frame(
            &mut active,
            &mut peer,
            &mut pc,
            &mut remote,
            &replayed_frame
        )?,
        Dispatch::Ignored
    ));
    assert!(matches!(
        active.as_ref().unwrap().phase,
        Phase::Accept { .. }
    ));
    assert_eq!(active.as_ref().unwrap().deadline, accept_deadline);

    // Fresh ServiceRequest with sign-extended int32 field 3 succeeds.
    let good_bind = bind_frame(high_full, Some(sign_extended), &channel)?;
    assert!(matches!(
        dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &good_bind)?,
        Dispatch::Accepted
    ));
    recv_frame(&mut remote, WAIT)?;
    let bound_deadline = active.as_ref().unwrap().deadline;

    // Phase::Bound ignores authenticated PortRequest whose field 3 names another route.
    let port_body = |field3: u64| {
        [
            integer(1, 12),
            integer(2, 1),
            integer(3, field3),
            message(4, &transfer),
            message(5, &[6; 32]),
        ]
        .concat()
    };
    for bad_port_full in [100, wrong_high, bogus_upper] {
        let stale = codec::control(SLOT, 2, &port_body(bad_port_full), Some(&channel))?;
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &stale)?,
            Dispatch::Ignored
        ));
        assert!(matches!(
            active.as_ref().unwrap().phase,
            Phase::Bound { .. }
        ));
        assert_eq!(active.as_ref().unwrap().deadline, bound_deadline);
    }
    // Authenticated PortRequest with sign-extended int32 field 3 matches high_full and proceeds.
    let good_port = codec::control(SLOT, 2, &port_body(sign_extended), Some(&channel))?;
    assert!(matches!(
        dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &good_port)?,
        Dispatch::Accepted
    ));
    assert!(matches!(active.as_ref().unwrap().phase, Phase::Media(_)));
    recv_frame(&mut remote, WAIT)?;
    Ok(())
}

#[test]
fn fetch_keys_move_duplicates_to_front_before_eviction() {
    let mut keys = FetchKeys::default();
    for seed in [1, 2, 3, 4, 2, 2] {
        keys.remember(&Zeroizing::new([seed; 32]));
    }
    let order = |keys: &FetchKeys| keys.0.iter().map(|key| **key).collect::<Vec<_>>();
    assert_eq!(order(&keys), [[2; 32], [4; 32], [3; 32], [1; 32]]);
    keys.remember(&Zeroizing::new([5; 32]));
    assert_eq!(order(&keys), [[5; 32], [2; 32], [4; 32], [3; 32]]);
}

#[test]
fn failed_and_cancelled_fetch_ignore_late_confirmation_without_changing_keys() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    for seed in 1..=4 {
        peer.fetch_keys.remember(&Zeroizing::new([seed; 32]));
    }
    let previous = peer.fetch_keys.0.clone();
    for fail in [true, false] {
        let channel = [21; 32];
        let job = pending_fetch(&peer, &mut pc, &mut remote, channel)?;
        let full = job.full;
        let mut active = Some(job);
        if fail {
            let invalid = finish(full, &channel, 43)?;
            assert!(matches!(
                dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &invalid)?,
                Dispatch::Rejected(Some(SessionEvent::ClipboardFailed(issue)))
                    if issue.reason == "confirmation_failed"
            ));
        } else {
            cancel(&mut active, &mut pc);
        }
        assert!(active.is_none());
        assert_eq!(peer.fetch_keys.0, previous);
        recv_frame(&mut remote, WAIT)?;
        let late = finish(full, &channel, 42)?;
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &late)?,
            Dispatch::Ignored
        ));
        assert!(active.is_none());
        assert_eq!(peer.fetch_keys.0, previous);
    }
    Ok(())
}

fn cancel_confirmed_fetch(
    peer: &mut Peer<'_>,
    pc: &mut Transport,
    remote: &mut Transport,
    seed: u8,
    reach_port: bool,
) -> Result<()> {
    let channel = [seed; 32];
    let job = pending_fetch(peer, pc, remote, channel)?;
    let full = job.full;
    let mut active = Some(job);
    let valid = finish(full, &channel, 42)?;
    assert!(matches!(
        dispatch_frame(&mut active, peer, pc, remote, &valid)?,
        Dispatch::Accepted
    ));
    assert!(matches!(active.as_ref().unwrap().phase, Phase::Service(_)));
    assert_eq!(*peer.fetch_keys.0[0], channel);
    recv_frame(remote, WAIT)?;
    if reach_port {
        let service = from_phone(full, SLOT, &[8, 3, 34, 0], Some(&channel))?;
        assert!(matches!(
            dispatch_frame(&mut active, peer, pc, remote, &service)?,
            Dispatch::Accepted
        ));
        assert!(matches!(active.as_ref().unwrap().phase, Phase::Port { .. }));
        recv_frame(remote, WAIT)?;
    }
    cancel(&mut active, pc);
    assert!(active.is_none());
    assert_eq!(*peer.fetch_keys.0[0], channel);
    recv_frame(remote, WAIT)?;
    Ok(())
}

fn signed_sync(
    phone: &SigningKey,
    channel: &[u8],
    service: &[u8],
    context: u64,
    challenge: &[u8],
) -> Result<Vec<u8>> {
    let credential = signed_credential(phone, challenge)?;
    sync_frame(channel, service, context, &credential)
}

fn signed_credential(phone: &SigningKey, challenge: &[u8]) -> Result<Vec<u8>> {
    let sig: Signature = phone.try_sign(challenge)?;
    let mut proof = peer_bytes(10, challenge);
    proof.extend(peer_bytes(18, sig.to_der().as_bytes()));
    let role = [vec![8, 2], peer_bytes(26, &proof)].concat();
    Ok([vec![8, 1], peer_bytes(26, &role)].concat())
}

fn sync_frame(channel: &[u8], service: &[u8], context: u64, credential: &[u8]) -> Result<Vec<u8>> {
    let mut sync = integer(3, context);
    sync.extend(peer_bytes(34, service));
    sync.extend(peer_bytes(50, &seal(channel, credential)?));
    let payload = [vec![8, 5], peer_bytes(50, &sync)].concat();
    from_phone(42, 0, &payload, None)
}

fn binding(transfer: &[u8]) -> Vec<u8> {
    [
        integer(1, 12),
        integer(2, 1),
        integer(3, 42),
        message(4, transfer),
        message(5, &[6; 32]),
    ]
    .concat()
}

fn service_request(service: &[u8], channel: &[u8]) -> Result<Vec<u8>> {
    let user = inner(1, 10, &binding(&[5; 32]));
    let request = [message(2, service), message(3, &user)].concat();
    from_phone(42, SLOT, &inner(1, 2, &request), Some(channel))
}

#[test]
fn authenticated_invalid_service_and_port_are_terminal() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    for sequence in [1, 2] {
        let mut active = Some(Transfer::offer(sequence, "mock"));
        let sync = signed_sync(&phone, &SESSION, SERVICE, 1, &[sequence; 32])?;
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &sync)?,
            Dispatch::Accepted
        ));
        recv_frame(&mut remote, WAIT)?;
        let (bad, stage, reason) = if sequence == 1 {
            (
                service_request(b"wrong", &SESSION)?,
                "service_request",
                "unexpected_message",
            )
        } else {
            let bind = service_request(SERVICE, &SESSION)?;
            assert!(matches!(
                dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &bind)?,
                Dispatch::Accepted
            ));
            recv_frame(&mut remote, WAIT)?;
            (
                codec::control(SLOT, 2, &binding(&[9; 32]), Some(&SESSION))?,
                "port",
                "binding_mismatch",
            )
        };
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &bad)?,
            Dispatch::Rejected(Some(SessionEvent::ClipboardFailed(issue))) if (issue.stage, issue.reason) == (stage, reason)
        ));
        assert!(active.is_none());
        recv_frame(&mut remote, WAIT)?;
    }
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
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    for (index, &seed) in fetches.iter().enumerate() {
        cancel_confirmed_fetch(&mut peer, &mut pc, &mut remote, seed, index % 2 == 1)?;
    }
    assert_eq!(peer.fetch_keys.0.len(), fetches.len().min(4));
    let service: &[u8] = if peer_slot {
        b"pcmanager:universalClipboard"
    } else {
        SERVICE
    };
    // First offer grants this proof, then ends before media. Replay the
    // identical frame on the next offer, including on older Fetch contexts.
    let context = if peer_slot { 134 } else { 1 };
    let credential = signed_credential(&phone, &[3; 32])?;
    let replay = sync_frame(&channel, service, context, &credential)?;
    let mut first = Some(Transfer::offer(1, "first"));
    assert!(matches!(
        dispatch_frame(&mut first, &mut peer, &mut pc, &mut remote, &replay)?,
        Dispatch::Accepted
    ));
    recv_frame(&mut remote, WAIT)?;
    cancel(&mut first, &mut pc);
    recv_frame(&mut remote, WAIT)?;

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
    // Exercise actual session dispatch, not just handle(): the old exchange
    // discarded the entire offer after any proof error.
    let deadline = active.as_ref().unwrap().deadline;
    let invalid = signed_sync(&creds.signer, &channel, service, context, &[4; 32])?;
    let rerouted = from_phone_route(13, 83, 0, nested(&replay[4..], &[2, 1, 5])?, None)?;
    // Each case is the first rejection in at least one run, so dispatch
    // must report the replay reason for both unchanged and altered routes.
    let attempts = if peer_slot {
        [&rerouted, &replay, &invalid]
    } else {
        [&replay, &rerouted, &invalid]
    };
    for (attempt, bad) in attempts.into_iter().enumerate() {
        let outcome = dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, bad)?;
        if attempt == 0 {
            let Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(issue))) = outcome
            else {
                bail!("missing offer rejection")
            };
            assert_eq!(
                (issue.direction, issue.stage, issue.reason),
                ("send", "offer", "sync_proof_replayed")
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
    assert_eq!(peer.offer_proofs.sync.len(), 1);
    // Reuse the exact same signed credential, as HyperOS does. Only the
    // nonce and ciphertext change between these two valid requests.
    let fresh = sync_frame(&channel, service, context, &credential)?;
    assert_ne!(
        nested(&replay[4..], &[2, 1, 5, 6, 6])?,
        nested(&fresh[4..], &[2, 1, 5, 6, 6])?
    );
    assert!(matches!(
        dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &fresh)?,
        Dispatch::Accepted
    ));
    let job = active.as_ref().unwrap();
    assert!(matches!(job.phase, Phase::Accept { .. }));
    assert!(job.wait_hint.is_none());
    let route = (job.full, job.remote, job.deadline);
    let answer = recv_frame(&mut remote, WAIT)?;
    let proof = open(&channel, nested(&answer[4..], &[2, 1, 5, 6, 6])?)?;
    creds.signer.verifying_key().verify(
        nested(&proof, &[3, 3, 1])?,
        &Signature::from_der(nested(&proof, &[3, 3, 2])?)?,
    )?;
    let transfer = [5; 32];
    if channel != SESSION && fetches.len() >= 2 {
        let other = peer
            .fetch_keys
            .0
            .iter()
            .find(|key| key[..] != channel)
            .unwrap();
        for wrong in [SESSION, **other] {
            let frame = service_request(service, &wrong)?;
            assert!(matches!(
                dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &frame)?,
                Dispatch::Ignored
            ));
            let pending = active.as_ref().unwrap();
            assert!(
                matches!(&pending.phase, Phase::Accept { channel: key, .. } if **key == channel)
            );
            assert_eq!((pending.full, pending.remote, pending.deadline), route);
            assert!(
                remote
                    .receive(Instant::now() + Duration::from_millis(20))?
                    .is_none()
            );
        }
    }
    let bind = service_request(service, &channel)?;
    assert!(matches!(
        dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &bind)?,
        Dispatch::Accepted
    ));
    let accept = recv_frame(&mut remote, WAIT)?;
    let accepted = open(&channel, nested(&accept[4..], &[2, 1, 5])?)?;
    assert_eq!(number(&accepted, 1)?, 2);
    let stale_nonce = [
        integer(1, 12),
        integer(2, 1),
        integer(3, 41),
        message(4, &transfer),
        message(5, &[6; 32]),
    ]
    .concat();
    let stale_request = [
        integer(1, 13),
        integer(2, 1),
        message(4, &[8; 32]),
        message(5, &[6; 32]),
    ]
    .concat();
    let mut ignored = Vec::new();
    if channel != SESSION {
        ignored.push(codec::control(
            SLOT,
            2,
            &binding(&transfer),
            Some(&SESSION),
        )?);
    }
    ignored.extend([
        codec::control(SLOT, 2, &binding(&transfer), None)?,
        codec::control(SLOT, 2, &stale_nonce, None)?,
        codec::control(SLOT, 2, &stale_request, Some(&channel))?,
    ]);
    for frame in ignored {
        assert!(matches!(
            dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &frame)?,
            Dispatch::Ignored
        ));
        assert!(matches!(
            active.as_ref().unwrap().phase,
            Phase::Bound { .. }
        ));
    }
    assert_eq!(
        active.as_ref().unwrap().wait_hint,
        Some("unverified_port_request")
    );
    let request = codec::control(
        if peer_slot { 11 } else { SLOT },
        2,
        &binding(&transfer),
        Some(&channel),
    )?;
    assert!(matches!(
        dispatch_frame(&mut active, &mut peer, &mut pc, &mut remote, &request)?,
        Dispatch::Accepted
    ));
    let mut job = active.unwrap();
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
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut keys,
        address: remote.local_addr()?,
    };
    let request = |seed: u8, signer: &SigningKey, context: u64| -> Result<_> {
        signed_sync(signer, &[seed; 32], SERVICE, context, &[17; 32])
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

#[test]
fn reverse_png_offer_uses_cancelled_fetch_and_plain_stream_port() -> Result<()> {
    use crate::clipboard::Picture;
    use crate::lyra::clipboard::{ClipboardEvent, clipboard_event};

    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    cancel_confirmed_fetch(&mut peer, &mut pc, &mut remote, 21, true)?;
    let channel = [21; 32];
    let transfer = [5; 32];
    let source = Arc::new(Mutex::new(png(1, 1)));
    let dest = Arc::new(Mutex::new(png(2, 2)));
    let mut sender = ClipboardSync::simulated_images(source.clone(), true);
    let mut receiver = ClipboardSync::simulated_images(dest.clone(), true);
    let original = png(192, 31);
    assert!(original.len() > 131072);
    *source.lock().unwrap() = original.clone();
    let mut tx = None;
    crate::lyra::flush_clipboard(&mut sender, &mut tx, &mut pc, &SESSION, &mut |e| {
        assert!(matches!(e, SessionEvent::ClipboardImageOffered));
        Ok(())
    })?;
    let frame = recv_frame(&mut remote, WAIT)?;
    let notification = open(&SESSION, &frame[6..])?;
    let topic = nested(&notification[1..], &[8, 1])?;
    assert_eq!(&topic[..5], &[0, 2, 0x22, 5, 157]);
    assert!(topic.ends_with(b".png") && topic.len() < 64);
    let Some(ClipboardEvent::Image(query)) = clipboard_event(&notification) else {
        bail!("missing PNG topic")
    };

    let sync = signed_sync(&phone, &channel, SERVICE, 1, &[9; 32])?;
    assert!(matches!(
        dispatch_frame(&mut tx, &mut peer, &mut pc, &mut remote, &sync)?,
        Dispatch::Accepted
    ));
    let grant = recv_frame(&mut remote, WAIT)?;
    open(&channel, nested(&grant[4..], &[2, 1, 5, 6, 6])?)?;
    let service = service_request(SERVICE, &channel)?;
    assert!(matches!(
        dispatch_frame(&mut tx, &mut peer, &mut pc, &mut remote, &service)?,
        Dispatch::Accepted
    ));
    let accept = recv_frame(&mut remote, WAIT)?;
    let accepted = open(&channel, nested(&accept[4..], &[2, 1, 5])?)?;
    assert_eq!(number(&accepted, 1)?, 2);
    let request = codec::control(SLOT, 2, &binding(&transfer), Some(&channel))?;
    assert!(matches!(
        dispatch_frame(&mut tx, &mut peer, &mut pc, &mut remote, &request)?,
        Dispatch::Accepted
    ));
    let reply = recv_frame(&mut remote, WAIT)?;
    assert_eq!(&reply[4..6], &[11, 0]);
    let port = codec::port_message(&reply[6..], 3)?;
    assert_eq!(number(port, 1)?, 12);
    assert_ne!(number(port, 3)?, 0);

    // The simulated phone has requested the port above. Feed the actual
    // plaintext reply through its delayed, authenticated media association.
    let mut phone_job = Transfer::fetch_image(query, receiver.snapshot()?, "1234", &mut remote)?;
    recv_frame(&mut pc, WAIT)?;
    phone_job.remote = 11;
    phone_job.phase = Phase::Port {
        id: 12,
        transfer: Zeroizing::new(transfer),
        channel: Zeroizing::new(channel),
        retry: Instant::now(),
        remaining: 0,
        hint: None,
    };
    let mut rx = Some(phone_job);
    assert!(matches!(
        dispatch(&mut rx, reply[0], &reply[4..], &mut peer, &mut remote),
        Dispatch::Ignored
    ));
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut received = false;
    let mut sent = false;
    while tx.is_some() || rx.is_some() {
        tick(&mut tx, &mut pc, &mut sender, &mut |event| {
            assert!(
                matches!(event, SessionEvent::ClipboardImageSent { bytes } if bytes == original.len())
            );
            sent = true;
            Ok(())
        })?;
        tick(&mut rx, &mut remote, &mut receiver, &mut |event| {
            assert!(
                matches!(event, SessionEvent::ClipboardImageReceived { bytes } if bytes == original.len())
            );
            received = true;
            Ok(())
        })?;
        ensure!(Instant::now() < deadline, "image transfer timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(sent && received);
    assert_eq!(*dest.lock().unwrap(), original);
    assert_eq!(
        Picture::decode(&dest.lock().unwrap()).unwrap().digest(),
        Picture::decode(&original).unwrap().digest()
    );
    assert!(receiver.poll_for_send()?.is_none());
    Ok(())
}
