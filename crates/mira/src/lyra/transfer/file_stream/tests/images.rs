use super::*;

#[test]
fn disabled_images_are_never_read_and_reconnect_does_not_publish_old_pixels() -> Result<()> {
    for enabled in [false, true] {
        let data = Arc::new(Mutex::new(png(2, 1)));
        let mut sync = ClipboardSync::simulated_images(data.clone(), enabled);
        assert!(sync.poll_for_send()?.is_none());
        *data.lock().unwrap() = png(2, 2);
        sync.begin_session()?;
        assert!(sync.poll_for_send()?.is_none());
        *data.lock().unwrap() = png(2, 3);
        assert_eq!(sync.poll_for_send()?.is_some(), enabled);
        assert!(sync.poll_for_send()?.is_none());
        assert!(!sync.long_text());
    }
    Ok(())
}

#[test]
fn png_envelopes_reject_files_wrong_types_and_out_of_order_payloads() -> Result<()> {
    assert_eq!(
        codec::payload(&envelope(1, 23, &[]))?,
        &[8, 1, 26, 2, 8, 23]
    );
    assert_eq!(
        codec::payload(&envelope(4, 23, &integer(2, 0)))?,
        &[8, 4, 50, 4, 8, 23, 16, 0]
    );
    assert!(parse(&envelope(1, 9, &[]), 23).is_err());
    assert!(parse(&envelope(4, 23, &integer(2, 1)), 23).is_err());
    assert!(parse(&envelope(5, 23, &integer(3, 1)), 23).is_err());
    for (name, size) in [
        ("../a.png", 1),
        ("C:\\a.png", 1),
        ("a.jpg", 1),
        ("a.png", 0),
        ("a.png", MAX_PNG + 1),
    ] {
        let info = Info {
            name: name.as_bytes().to_vec(),
            size,
        };
        let response = info.response(23);
        assert!(Info::parse(parse(&response, 23)?.1, None).is_err());
    }
    let info = Info {
        name: b"a.png".to_vec(),
        size: 20,
    };
    let mut header = info.header(7);
    assert_eq!(info.check_header(&header)?, 7);
    let index = header.windows(MIME.len()).position(|s| s == MIME).unwrap();
    header[index] = b'x';
    assert!(info.check_header(&header).is_err());
    let mut buf = Vec::new();
    for bad in [
        data(8, 0, b"x"),
        data(7, 2, b"x"),
        data(7, 0, b""),
        data(7, 0, &[0; 21]),
    ] {
        assert!(append(&bad, 7, 20, &mut buf).is_err());
        assert!(buf.is_empty());
    }
    let mut raw = vec![1, 1, 255, 255, 0, 0, 0, 62, 0, 3, 1, 0, 0, 3, 0, 0, 0, 52];
    raw.extend([0, 3, 0, 0, 0, 0, 0, 4, 0, 0, 0, 7]);
    raw.extend([0, 4, 0, 1, 0, 0, 0, 8]);
    raw.extend(0u64.to_be_bytes());
    raw.extend([0, 3, 0, 2, 0, 0, 0, 4, 0, 0, 0, 4, 0, 5, 0, 3, 0, 0, 0, 4]);
    raw.extend(b"part");
    assert_eq!(data(7, 0, b"part"), raw);
    append(&raw, 7, 20, &mut buf)?;
    assert!(append(&data(7, 0, b"part"), 7, 20, &mut buf).is_err());
    Ok(())
}

#[test]
fn hyperos_header_can_acknowledge_stream_zero_but_must_match_metadata() -> Result<()> {
    let udp = UdpSocket::bind("127.0.0.1:0")?;
    let peer = UdpSocket::bind("127.0.0.1:0")?;
    udp.connect(peer.local_addr()?)?;
    let mut link = Transport::new(udp)?;
    let sync = ClipboardSync::simulated_images(Arc::new(Mutex::new(png(1, 2))), true);
    let direction = Direction::Fetch(sync.snapshot()?);
    let info = Info {
        name: b"gallery.png".to_vec(),
        size: 512,
    };
    let mut stream = Stream::fetch(8);
    let mut step =
        |packet: &[u8]| stream.poll(&mut link, &[1; 32], 0xff00, Some(packet), &sync, &direction);
    step(&info.response(8))?;
    let mut bad = info.header(0);
    *bad.last_mut().unwrap() = 1;
    assert!(step(&bad).is_err());
    step(&info.header(0))?;
    assert!(step(&data(1, 0, &[1])).is_err());
    step(&data(0, 0, &[1]))?;
    assert!(matches!(stream.state, State::Receiving { id: 0, .. }));
    Ok(())
}

#[test]
fn stale_image_requests_and_late_writes_preserve_newer_clipboard() -> Result<()> {
    let original = png(3, 1);
    let current = Arc::new(Mutex::new(original.clone()));
    let mut sync = ClipboardSync::simulated_images(current.clone(), true);
    let stamp = sync.snapshot()?;
    let digest = Picture::decode(&original).unwrap().digest();
    assert!(sync.read_image(digest)?.is_some());
    let newer = png(3, 2);
    *current.lock().unwrap() = newer.clone();
    assert!(sync.read_image(digest)?.is_none());
    assert!(!sync.receive_image(&Arc::new(Picture::decode(&png(3, 3)).unwrap()), stamp)?);
    assert_eq!(*current.lock().unwrap(), newer);
    Ok(())
}

#[test]
fn image_offer_to_clipboard_over_chunked_encrypted_udp() -> Result<()> {
    for hint in [false, true] {
        transfer_png(hint)?;
    }
    Ok(())
}

fn transfer_png(hint: bool) -> Result<()> {
    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let a = UdpSocket::bind(local)?;
    let b = UdpSocket::bind(local)?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    let mut left = Transport::new(a)?;
    let mut right = Transport::new(b)?;
    let source = Arc::new(Mutex::new(png(1, 1)));
    let dest = Arc::new(Mutex::new(png(2, 2)));
    let mut sender = ClipboardSync::simulated_images(source.clone(), true);
    let mut receiver = ClipboardSync::simulated_images(dest.clone(), true);
    let original = png(192, 31);
    assert!(original.len() > 131072);
    *source.lock().unwrap() = original.clone();
    let mut active = None;
    let session = [13; 32];
    flush_clipboard(&mut sender, &mut active, &mut left, &session, &mut |e| {
        assert!(matches!(e, SessionEvent::ClipboardImageOffered));
        Ok(())
    })?;
    let frame = right
        .receive(Instant::now() + Duration::from_secs(2))?
        .unwrap();
    let notification = open(&session, &frame[6..])?;
    let topic = nested(&notification[1..], &[8, 1])?;
    assert_eq!(&topic[..5], &[0, 2, 0x22, 5, 157]);
    assert!(topic.ends_with(b".png") && topic.len() < 64);
    let Some(ClipboardEvent::Image(query)) = clipboard_event(&notification) else {
        bail!("missing PNG topic")
    };
    let mut tx = active.unwrap();
    let mut rx = Transfer::fetch_image(query, receiver.snapshot()?, "1234", &mut right)?;
    // Session proof and port binding are exercised separately by the shared
    // channel tests. Use two real loopback sockets for the entire SDK stream.
    let (listener, port) = Media::listen(local, local.ip(), Zeroizing::new([4; 32]))?;
    tx.phase = Phase::Media(Box::new(listener));
    let address = SocketAddr::new(local.ip(), port);
    rx.phase = if hint {
        Phase::Port {
            id: 23,
            transfer: Zeroizing::new([4; 32]),
            channel: Zeroizing::new([7; 32]),
            retry: Instant::now(),
            remaining: 0,
            hint: Some(PortHint::Waiting {
                after: Instant::now(),
                address,
                server: 1,
            }),
        }
    } else {
        Phase::Media(Box::new(Media::connect(
            local,
            address,
            1,
            Zeroizing::new([4; 32]),
        )?))
    };
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut received = false;
    let mut sent = false;
    while !sent || !received {
        if !sent {
            let (done, event) = tx.poll(&mut left, &mut sender)?;
            if done {
                assert!(
                    matches!(event, Some(SessionEvent::ClipboardImageSent { bytes }) if bytes == original.len())
                );
                sent = true;
            }
        }
        if !received {
            let (done, event) = rx.poll(&mut right, &mut receiver)?;
            if done {
                assert!(
                    matches!(event,Some(SessionEvent::ClipboardImageReceived{bytes}) if bytes==original.len())
                );
                received = true;
            }
        }
        ensure!(Instant::now() < deadline, "image transfer timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        Picture::decode(&dest.lock().unwrap()).unwrap().digest(),
        Picture::decode(&original).unwrap().digest()
    );
    assert!(receiver.poll_for_send()?.is_none());
    Ok(())
}
