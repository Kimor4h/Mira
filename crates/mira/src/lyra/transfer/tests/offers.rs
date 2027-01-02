use super::*;

#[test]
fn offer_proof_rejections_are_typed_and_bound_to_the_active_phone() -> Result<()> {
    use offer::Rejected;
    use sha2::Digest;
    let (creds, phone, _) = devices(PeerKind(2));
    let peer = Peer {
        creds: &creds,
        kind: PeerKind(2),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: "127.0.0.1:1234".parse()?,
    };
    let challenge = [11; 32];
    let sig: Signature = phone.try_sign(&challenge)?;
    let wrong: Signature = creds.signer.try_sign(&challenge)?;
    let signed = |nonce: &[u8], signature: &[u8]| {
        inner(
            1,
            3,
            &inner(2, 3, &[message(1, nonce), message(2, signature)].concat()),
        )
    };
    let proof = signed(&challenge, sig.to_der().as_bytes());
    let envelope = |key: &[u8], index, body: &[u8]| -> Result<_> {
        Ok([
            integer(3, index),
            message(4, SERVICE),
            message(6, &seal(key, body)?),
        ]
        .concat())
    };
    let good = envelope(&SESSION, 1, &proof)?;
    let (_, digest) = offer::verify(&good, &peer)?;
    let expected: [u8; 32] = Sha256::digest(nested(&good, &[6])?).into();
    assert_eq!(digest, expected);
    let mut damaged = good.clone();
    *damaged.last_mut().unwrap() ^= 1;
    for (sync, reason) in [
        (message(4, SERVICE), Rejected::Missing),
        (message(6, &[0; 27]), Rejected::Format),
        (message(6, &[0; 2049]), Rejected::Format),
        (
            [good.clone(), message(6, b"duplicate")].concat(),
            Rejected::Format,
        ),
        (damaged, Rejected::CredentialAuth),
        (envelope(&[1; 32], 2, &proof)?, Rejected::OtherContext),
        (
            envelope(&SESSION, 1, &inner(1, 3, &inner(3, 3, &[])))?,
            Rejected::CredentialType,
        ),
        (
            envelope(
                &SESSION,
                1,
                &signed(&challenge[..31], sig.to_der().as_bytes()),
            )?,
            Rejected::Challenge,
        ),
        (
            envelope(&SESSION, 1, &signed(&challenge, b"not a DER signature"))?,
            Rejected::SignatureFormat,
        ),
        (
            envelope(&SESSION, 1, &signed(&challenge, wrong.to_der().as_bytes()))?,
            Rejected::SignatureInvalid,
        ),
    ] {
        assert_eq!(offer::verify(&sync, &peer).map(|_| ()), Err(reason));
    }
    // Verification alone is side-effect free. Only grants consume slots.
    assert!(peer.offer_proofs.sync.is_empty());
    peer.offer_proofs.consume_sync(digest);
    for seed in 12..=74 {
        peer.offer_proofs.consume_sync([seed; 32]);
    }
    assert_eq!(offer::verify(&good, &peer).err(), Some(Rejected::Replayed));
    peer.offer_proofs.consume_sync([75; 32]);
    assert_eq!(peer.offer_proofs.sync.len(), 64);
    assert!(offer::verify(&good, &peer).is_ok());
    Ok(())
}

#[test]
fn rejected_offer_expires_on_original_deadline_without_any_reply() -> Result<()> {
    let (creds, phone, _) = devices(PeerKind(2));
    let (mut pc, mut remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(2),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    let mut active = Some(Transfer::offer(1, "private synthetic text"));
    let deadline = active.as_ref().unwrap().deadline;
    let unrelated = from_phone(8, 0, &inner(5, 6, &message(4, b"other")), None)?;
    assert!(matches!(
        dispatch(&mut active, 17, &unrelated[4..], &mut peer, &mut pc),
        Dispatch::Ignored
    ));
    assert!(active.as_ref().unwrap().wait_hint.is_none());
    let full_zero = from_phone(0, SLOT, &inner(5, 6, &message(4, SERVICE)), Some(&SESSION))?;
    assert!(matches!(
        dispatch(&mut active, 17, &full_zero[4..], &mut peer, &mut pc),
        Dispatch::Ignored
    ));
    let request = from_phone(8, 0, &inner(5, 6, &message(4, SERVICE)), None)?;
    assert!(matches!(
        dispatch(&mut active, 17, &request[4..], &mut peer, &mut pc),
        Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(_)))
    ));
    assert_eq!(active.as_ref().unwrap().deadline, deadline);
    active.as_mut().unwrap().deadline = Instant::now();
    let mut sync = ClipboardSync::simulated(Default::default());
    let mut failed = false;
    tick(&mut active, &mut pc, &mut sync, &mut |event| {
        failed = matches!(
            event,
            SessionEvent::ClipboardFailed(crate::lyra::daemon::ClipboardIssue {
                direction: "send",
                stage: "offer",
                reason: "missing_sync_proof"
            })
        );
        Ok(())
    })?;
    assert!(failed && active.is_none());
    assert!(
        remote
            .receive(Instant::now() + Duration::from_millis(20))?
            .is_none()
    );
    Ok(())
}

#[test]
fn dispatch_ignores_wrong_channel_and_wrong_phase_but_accepts_authenticated_progress() -> Result<()>
{
    let (creds, phone, _) = devices(PeerKind(1));
    let (mut pc, remote) = links()?;
    let mut peer = Peer {
        creds: &creds,
        kind: PeerKind(1),
        key: phone.verifying_key(),
        main_session: &SESSION,
        offer_proofs: &mut OfferProofs::default(),
        fetch_keys: &mut FetchKeys::default(),
        address: remote.local_addr()?,
    };
    let mut active = Some(Transfer::offer(1, "private synthetic text"));
    // Valid authenticated sync moves Offered -> Accept and returns Accepted.
    let challenge = [9; 32];
    let sig: Signature = phone.try_sign(&challenge)?;
    let proof = [message(1, &challenge), message(2, sig.to_der().as_bytes())].concat();
    let sync = [
        integer(3, 1),
        message(4, SERVICE),
        message(6, &seal(&SESSION, &inner(1, 3, &inner(2, 3, &proof)))?),
    ]
    .concat();
    let good_sync = from_phone(42, 0, &inner(5, 6, &sync), None)?;
    assert!(matches!(
        dispatch(&mut active, 17, &good_sync[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    // Now in Phase::Accept (expecting encrypted logical on SLOT, full=42).
    // Full=0, wrong slot, wrong full ID, and unencrypted frames must all be Ignored.
    let dummy = [integer(1, 1), message(2, SERVICE)].concat();
    for ignored in [
        from_phone(0, SLOT, &dummy, Some(&SESSION))?,
        from_phone(42, 99, &dummy, Some(&SESSION))?,
        from_phone(999, SLOT, &dummy, Some(&SESSION))?,
        from_phone(42, SLOT, &dummy, None)?,
    ] {
        assert!(matches!(
            dispatch(&mut active, 17, &ignored[4..], &mut peer, &mut pc),
            Dispatch::Ignored
        ));
    }
    // Valid encrypted binding request advances Accept -> Bound and returns Accepted.
    let keys = [
        integer(1, 12),
        integer(2, 1),
        integer(3, 42),
        message(4, &[5; 32]),
        message(5, &[6; 32]),
    ]
    .concat();
    let user = inner(1, 10, &keys);
    let request = [message(2, SERVICE), message(3, &user)].concat();
    let bind = from_phone(42, SLOT, &inner(1, 2, &request), Some(&SESSION))?;
    assert!(matches!(
        dispatch(&mut active, 17, &bind[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    // Now in Phase::Bound: a duplicate logical bind frame is wrong-phase -> Ignored,
    // an unauthenticated mode-0 port frame -> Ignored, and an authenticated port request -> Accepted.
    assert!(matches!(
        dispatch(&mut active, 17, &bind[4..], &mut peer, &mut pc),
        Dispatch::Ignored
    ));
    let mode0_port = codec::control(SLOT, 2, &keys, None)?;
    assert!(matches!(
        dispatch(&mut active, 0x29, &mode0_port[4..], &mut peer, &mut pc),
        Dispatch::Ignored
    ));
    let auth_port = codec::control(SLOT, 2, &keys, Some(&SESSION))?;
    assert!(matches!(
        dispatch(&mut active, 0x29, &auth_port[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    Ok(())
}

#[test]
fn malformed_logical_payloads_are_ignored_in_accept_and_bound() -> Result<()> {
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
    let mut active = Some(Transfer::offer(1, "text"));
    let challenge = [8; 32];
    let sig: Signature = phone.try_sign(&challenge)?;
    let proof = [message(1, &challenge), message(2, sig.to_der().as_bytes())].concat();
    let sync = [
        integer(3, 1),
        message(4, SERVICE),
        message(6, &seal(&SESSION, &inner(1, 3, &inner(2, 3, &proof)))?),
    ]
    .concat();
    let good = from_phone(42, 0, &inner(5, 6, &sync), None)?;
    assert!(matches!(
        dispatch(&mut active, 17, &good[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    let _grant = recv_frame(&mut remote, WAIT)?;
    let raw_logical = |extra: &[u8]| -> Result<Vec<u8>> {
        let mut logical = [
            integer(1, 11),
            integer(2, SLOT.into()),
            integer(3, 42),
            integer(4, 1),
        ]
        .concat();
        logical.extend_from_slice(extra);
        frame(17, &message(2, &message(1, &logical)))
    };
    let malformed = [raw_logical(&[])?, raw_logical(&integer(5, 3))?];

    // Phase::Accept: missing or non-bytes field 5 must be ignored without cancelling.
    let accept_deadline = active.as_ref().unwrap().deadline;
    for bad in &malformed {
        assert!(matches!(
            dispatch(&mut active, 17, &bad[4..], &mut peer, &mut pc),
            Dispatch::Ignored
        ));
        let job = active.as_ref().unwrap();
        assert!(matches!(job.phase, Phase::Accept { .. }));
        assert_eq!(job.deadline, accept_deadline);
        assert!(
            remote
                .receive(Instant::now() + Duration::from_millis(20))?
                .is_none()
        );
    }

    // Valid encrypted binding request still advances Accept -> Bound.
    let keys = [
        integer(1, 12),
        integer(2, 1),
        integer(3, 42),
        message(4, &[5; 32]),
        message(5, &[6; 32]),
    ]
    .concat();
    let user = inner(1, 10, &keys);
    let request = [message(2, SERVICE), message(3, &user)].concat();
    let bind = from_phone(42, SLOT, &inner(1, 2, &request), Some(&SESSION))?;
    assert!(matches!(
        dispatch(&mut active, 17, &bind[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    let _accepted = recv_frame(&mut remote, WAIT)?;

    // Phase::Bound: missing or non-bytes field 5 must also be ignored cleanly.
    let bound_deadline = active.as_ref().unwrap().deadline;
    for bad in &malformed {
        assert!(matches!(
            dispatch(&mut active, 17, &bad[4..], &mut peer, &mut pc),
            Dispatch::Ignored
        ));
        let job = active.as_ref().unwrap();
        assert!(matches!(job.phase, Phase::Bound { .. }));
        assert_eq!(job.deadline, bound_deadline);
        assert!(
            remote
                .receive(Instant::now() + Duration::from_millis(20))?
                .is_none()
        );
    }
    let auth_port = codec::control(SLOT, 2, &keys, Some(&SESSION))?;
    assert!(matches!(
        dispatch(&mut active, 0x29, &auth_port[4..], &mut peer, &mut pc),
        Dispatch::Accepted
    ));
    assert!(matches!(active.as_ref().unwrap().phase, Phase::Media(_)));
    Ok(())
}
