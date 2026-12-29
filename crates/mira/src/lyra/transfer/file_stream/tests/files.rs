use super::*;

#[test]
fn rejected_chunks_preserve_prefix_for_exact_boundary_retry() -> Result<()> {
    let mut output = b"prefix".to_vec();
    let bytes = vec![0x5a; 16384];
    let good = data(93, 6, &bytes);
    let size = 6 + bytes.len();
    for cut in [0, 1, 8, 17, good.len() - 1] {
        assert!(append(&good[..cut], 93, size, &mut output).is_err());
    }
    assert!(append(&data(93, 6, &vec![0; 16385]), 93, size + 1, &mut output).is_err());
    assert!(append(&good, 93, size - 1, &mut output).is_err());
    assert_eq!(output, b"prefix");
    append(&good, 93, size, &mut output)?;
    assert_eq!(&output[6..], bytes);
    Ok(())
}

#[test]
fn file_changed_while_peer_waits_never_releases_a_chunk() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("a.txt");
    std::fs::write(&source, b"abc")?;
    let current = Arc::new(Mutex::new(source.clone()));
    let sync = ClipboardSync::simulated_files(root.path(), current);
    let digest = FileData {
        name: "a.txt".into(),
        bytes: Zeroizing::new(b"abc".to_vec()),
    }
    .digest();
    let direction = Direction::Offer(digest);
    assert!(sync.read_file(digest)?.is_some());
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    let mut link = Transport::new(a)?;
    let mut stream = Stream {
        seq: 44,
        file: Some("a.txt".into()),
        state: State::Ready { id: 7, size: 3 },
        progressed: false,
    };
    std::fs::write(&source, b"xyz")?;
    let ready = event(7, 2, &[255, 255]);
    assert!(matches!(
        stream.poll(
            &mut link,
            &[13; 32],
            0xff00,
            Some(&ready),
            &sync,
            &direction
        )?,
        Progress::Waiting
    ));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match stream.poll(&mut link, &[13; 32], 0xff00, None, &sync, &direction)? {
            Progress::Done => break,
            Progress::Waiting => ensure!(Instant::now() < deadline, "file task did not finish"),
            other => bail!(
                "unexpected progress: {}",
                matches!(other, Progress::Image(..))
            ),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(link.drained());
    Ok(())
}

#[test]
fn file_offer_must_agree_with_type_name_size_and_header() -> Result<()> {
    use crate::lyra::clipboard::file_payload;
    let name = "报告 A.txt";
    let mut payload = file_payload(23, name).unwrap();
    let Some(ClipboardEvent::File(query, label)) = clipboard_event(&payload) else {
        bail!("missing file topic")
    };
    assert_eq!(query.sequence, 23);
    assert_eq!(label, name);
    let code = payload.iter_mut().find(|b| **b == 189).unwrap();
    *code = 11;
    assert_eq!(clipboard_event(&payload), Some(ClipboardEvent::Unsupported));
    let mut info = Info {
        name: name.as_bytes().to_vec(),
        size: MAX_FILE,
    };
    let response = info.response(23);
    let mut metadata = vec![10, 12];
    metadata.extend(name.as_bytes());
    metadata.extend([16, 128, 128, 128, 2]); // 4 MiB
    let mut expected = vec![8, 3, 42, 27, 8, 23, 26, 23, 8, 0, 18, 19];
    expected.extend(metadata);
    assert_eq!(codec::payload(&response)?, expected);
    let body = parse(&response, 23)?.1;
    assert!(Info::parse(body, Some("other.txt")).is_err());
    assert!(Info::parse(body, None).is_err());
    let checked = Info::parse(body, Some(name))?;
    assert_eq!(checked.mime(), b"text/plain");
    let mut header = info.header(41);
    assert_eq!(checked.check_header(&header)?, 41);
    let i = header.windows(10).position(|s| s == b"text/plain").unwrap();
    header[i] = b'x';
    assert!(checked.check_header(&header).is_err());
    for size in [0, MAX_FILE + 1] {
        info.size = size;
        let packet = info.response(23);
        assert!(Info::parse(parse(&packet, 23)?.1, Some(name)).is_err());
        assert!(checked.check_header(&info.header(41)).is_err());
    }
    Ok(())
}

#[test]
fn file_offer_to_disk_and_clipboard_over_chunked_encrypted_udp() -> Result<()> {
    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let a = UdpSocket::bind(local)?;
    let b = UdpSocket::bind(local)?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    let mut left = Transport::new(a)?;
    let mut right = Transport::new(b)?;
    let source = tempfile::tempdir()?;
    let dest = tempfile::tempdir()?;
    let from = Arc::new(Mutex::new(source.path().join("old.txt")));
    let to = Arc::new(Mutex::new(dest.path().join("last.txt")));
    let mut sender = ClipboardSync::simulated_files(source.path(), from.clone());
    let mut receiver = ClipboardSync::simulated_files(dest.path(), to.clone());
    let original: Vec<_> = (0..(CHUNK * 12 + 37)).map(|i| (i % 251) as u8).collect();
    let label = "手机测试 📦.zip";
    let path = source.path().join(label);
    std::fs::write(&path, &original)?;
    *from.lock().unwrap() = path;
    let mut active = None;
    let key = [13; 32];
    flush_clipboard(&mut sender, &mut active, &mut left, &key, &mut |e| {
        assert!(matches!(e, SessionEvent::ClipboardFileOffered));
        Ok(())
    })?;
    let frame = right
        .receive(Instant::now() + Duration::from_secs(2))?
        .unwrap();
    let notification = open(&key, &frame[6..])?;
    let Some(ClipboardEvent::File(query, name)) = clipboard_event(&notification) else {
        bail!("missing file offer")
    };
    assert_eq!(name, label);
    assert!(notification.len() < 100);
    let mut tx = active.unwrap();
    let mut rx = Transfer::fetch_file(query, name, receiver.snapshot()?, "1234", &mut right)?;
    let (listener, port) = Media::listen(local, local.ip(), Zeroizing::new([4; 32]))?;
    tx.phase = Phase::Media(Box::new(listener));
    rx.phase = Phase::Media(Box::new(Media::connect(
        local,
        SocketAddr::new(local.ip(), port),
        1,
        Zeroizing::new([4; 32]),
    )?));
    let initial_deadline = Instant::now() + Duration::from_millis(40);
    tx.deadline = initial_deadline;
    tx.expires = Instant::now() + Duration::from_secs(30);
    let deadline = Instant::now() + Duration::from_secs(6);
    let (mut sent, mut received) = (false, false);
    while !(sent && received) {
        if !sent {
            let (done, event) = tx.poll(&mut left, &mut sender)?;
            if done {
                assert!(
                    matches!(event,Some(SessionEvent::ClipboardFileSent{bytes}) if bytes==original.len())
                );
                sent = true;
            }
        }
        if !received {
            let (done, event) = rx.poll(&mut right, &mut receiver)?;
            if done {
                assert!(
                    matches!(event,Some(SessionEvent::ClipboardFileReceived{bytes}) if bytes==original.len())
                );
                received = true;
            }
        }
        ensure!(Instant::now() < deadline, "file stream timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        tx.deadline > initial_deadline,
        "file progress did not refresh the idle deadline"
    );
    let saved = to.lock().unwrap().clone();
    assert_eq!(saved.parent().unwrap().parent(), Some(dest.path()));
    assert_eq!(saved.file_name().unwrap(), label);
    assert_eq!(std::fs::read(saved)?, original);
    assert!(receiver.poll_for_send()?.is_none());
    assert!(
        sender
            .stage_file(FileData {
                name: label.into(),
                bytes: Zeroizing::new(original)
            })?
            .is_none()
    );
    Ok(())
}
