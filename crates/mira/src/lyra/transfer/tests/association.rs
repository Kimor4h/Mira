use super::*;

#[test]
fn candidate_cannot_write_unauthenticated_text_or_suppress_a_later_grant() -> Result<()> {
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
    let current = Arc::new(Mutex::new("unchanged".to_string()));
    let mut clipboard = ClipboardSync::simulated(current.clone());
    let mut job = Transfer::fetch(QUERY, clipboard.snapshot()?, &creds.uid, &mut pc)?;
    recv_frame(&mut remote, WAIT)?;
    job.remote = 11;
    let key = [31; 32];
    let transfer = [33; 32];
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_read_timeout(Some(WAIT))?;
    let address = socket.local_addr()?;
    job.phase = Phase::Port {
        id: 14,
        transfer: Zeroizing::new(transfer),
        channel: Zeroizing::new(key),
        retry: Instant::now() + WAIT,
        remaining: 0,
        hint: Some(PortHint::Waiting {
            after: Instant::now(),
            address,
            server: 37,
        }),
    };
    let deadline = job.deadline;
    job.poll(&mut pc, &mut clipboard)?;
    let mut buf = [0; 2048];
    let (n, from) = socket.recv_from(&mut buf)?;
    socket.connect(from)?;
    let mut media = Transport::new(socket)?;
    media.ingest(&buf[..n])?;
    recv_frame(&mut media, WAIT)?;
    media.send(&codec::association(37, true, 0xff00))?;
    let (query, _) = media_reply(&mut job, &mut pc, &mut clipboard, &mut media)?;
    assert_eq!(
        codec::payload(&codec::decrypt(&transfer, &query)?)?,
        codec::request(QUERY)
    );
    media.send(&codec::application(
        &[1; 32],
        &codec::response(QUERY, "wrong")?,
    )?)?;
    let until = Instant::now() + WAIT;
    loop {
        assert!(matches!(job.poll(&mut pc, &mut clipboard)?, (false, None)));
        if matches!(
            job.phase,
            Phase::Port {
                hint: Some(PortHint::Failed {
                    stage: "text_response",
                    reason: "invalid_media_frame"
                }),
                ..
            }
        ) {
            break;
        }
        ensure!(
            Instant::now() < until,
            "candidate did not reject invalid ciphertext"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(job.deadline, deadline);
    assert_eq!(*current.lock().unwrap(), "unchanged");
    let valid = UdpSocket::bind("127.0.0.1:0")?;
    valid.set_read_timeout(Some(WAIT))?;
    let grant = [
        integer(1, 14),
        integer(2, 38),
        integer(3, valid.local_addr()?.port().into()),
        integer(5, 1),
    ]
    .concat();
    deliver(
        &mut job,
        &mut pc,
        &mut remote,
        &mut peer,
        codec::control(SLOT, 3, &grant, Some(&key))?,
    )?;
    assert!(matches!(job.phase, Phase::Media(_)));
    let (n, _) = valid.recv_from(&mut buf)?;
    assert_eq!(
        codec::association_limit(wire::segments(&buf[..n]).unwrap()[0].body, 38, false)?,
        0xff00
    );
    Ok(())
}

#[test]
fn sender_reports_association_failures_without_reading_clipboard_or_extending_time() -> Result<()> {
    let (mut pc, _remote) = links()?;
    let local = pc.local_addr()?;
    let (listener, port) = Media::listen(
        SocketAddr::new(local.ip(), 0),
        local.ip(),
        Zeroizing::new([31; 32]),
    )?;
    let mut job = Transfer::offer(42, "synthetic");
    job.phase = Phase::Media(Box::new(listener));
    let original = job.deadline;
    let mut sync = ClipboardSync::simulated(Arc::new(Mutex::new("before".into())));
    let source = UdpSocket::bind("127.0.0.1:0")?;
    for (packet, expected) in [
        (vec![1, 2, 3], "unexpected_datagram"),
        (
            wire::packet(81, 0, 0, 0, &codec::association(9, false, 4096)),
            "client_info_mismatch",
        ),
    ] {
        source.send_to(&packet, SocketAddr::new(local.ip(), port))?;
        let until = Instant::now() + WAIT;
        loop {
            assert!(matches!(job.poll(&mut pc, &mut sync)?, (false, None)));
            let Phase::Media(channel) = &job.phase else {
                bail!("lost listener")
            };
            if channel.timeout_reason() == expected {
                break;
            }
            ensure!(Instant::now() < until, "missing association diagnostic");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(job.deadline, original);
    }
    job.deadline = Instant::now();
    assert!(matches!(
        job.poll(&mut pc, &mut sync)?,
        (
            true,
            Some(SessionEvent::ClipboardFailed(
                crate::lyra::daemon::ClipboardIssue {
                    direction: "send",
                    stage: "media_association",
                    reason: "client_info_mismatch"
                }
            ))
        )
    ));
    Ok(())
}

#[test]
fn association_requires_exact_tag_set_and_matching_identity() -> Result<()> {
    let value = |tag, n: u32| codec::tlv(3, tag, &n.to_be_bytes());
    let packet = |tags: Vec<Vec<u8>>| codec::media(0, &tags.concat());
    let client = packet(vec![value(2, 1024), value(1, 1), value(0, 35)]);
    assert_eq!(codec::association_limit(&client, 35, false)?, 1024);
    assert!(codec::association_limit(&client, 36, false).is_err());
    for bad in [
        packet(vec![
            value(0, 35),
            value(1, 1),
            value(2, 4096),
            value(2, 1024),
        ]),
        packet(vec![value(0, 35), value(1, 1), value(3, 4096)]),
        packet(vec![value(0, 35), value(1, 2), value(2, 4096)]),
        packet(vec![value(0, 35), value(1, 1)]),
        packet(vec![value(0, 35), value(1, 1), value(2, 65536)]),
    ] {
        assert!(codec::association_limit(&bad, 35, false).is_err());
    }
    Ok(())
}

#[test]
fn port_hints_are_strictly_scoped_and_never_supply_an_address_or_key() -> Result<()> {
    let peer: SocketAddr = "127.0.0.1:42000".parse()?;
    let hint = |id, server, port, extra: &[u8]| -> Result<_> {
        let control = [
            integer(1, id),
            integer(2, server),
            integer(3, port),
            extra.to_vec(),
        ]
        .concat();
        let packet = codec::control(SLOT, 3, &control, None)?;
        Ok(codec::port_hint(&packet[6..], 123, peer))
    };
    assert_eq!(
        hint(123, 44, 43000, &integer(5, 1))?,
        Some(("127.0.0.1:43000".parse()?, 44))
    );
    let extension = message(7, &[42; 32]);
    assert_eq!(
        hint(123, 44, 43000, &[integer(5, 1), extension.clone()].concat())?,
        Some(("127.0.0.1:43000".parse()?, 44))
    );
    for bad in [
        hint(123, 44, 43000, &message(7, &[42; 31]))?,
        hint(123, 44, 43000, &message(7, &[42; 33]))?,
        hint(123, 44, 43000, &integer(7, 1))?,
        hint(123, 44, 43000, &[extension.clone(), extension].concat())?,
        hint(124, 44, 43000, &[])?,
        hint(123, 0, 43000, &[])?,
        hint(123, 1 << 32, 43000, &[])?,
        hint(123, 44, 42000, &[])?,
        hint(123, 44, 53, &[])?,
        hint(123, 44, 65536, &[])?,
        hint(123, 44, 43000, &integer(3, 43001))?,
        hint(123, 44, 43000, &integer(5, 2))?,
        hint(123, 44, 43000, &message(4, &[7; 32]))?,
    ] {
        assert!(bad.is_none());
    }
    Ok(())
}
