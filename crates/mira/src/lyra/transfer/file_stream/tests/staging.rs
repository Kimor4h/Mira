use super::*;

#[test]
fn clearing_clipboard_mid_file_transfer_cancels_active_job() -> Result<()> {
    let local: SocketAddr = "127.0.0.1:0".parse()?;
    let a = UdpSocket::bind(local)?;
    let b = UdpSocket::bind(local)?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    let mut left = Transport::new(a)?;
    let mut right = Transport::new(b)?;
    let source = tempfile::tempdir()?;
    let dest = tempfile::tempdir()?;
    let old = source.path().join("old.txt");
    std::fs::write(&old, b"old")?;
    let from = Arc::new(Mutex::new(old));
    let to = Arc::new(Mutex::new(dest.path().join("before.txt")));
    let mut sender = ClipboardSync::simulated_files(source.path(), from.clone());
    let mut receiver = ClipboardSync::simulated_files(dest.path(), to);
    let original: Vec<_> = (0..(CHUNK * 4 + 31)).map(|i| (i % 251) as u8).collect();
    let path = source.path().join("large.zip");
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
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        ensure!(Instant::now() < deadline, "sender never started chunks");
        let (done, _) = tx.poll(&mut left, &mut sender)?;
        assert!(!done);
        let (done, _) = rx.poll(&mut right, &mut receiver)?;
        assert!(!done);
        if matches!(
            tx.stream.as_ref().map(|stream| &stream.state),
            Some(State::Sending { offset, .. }) if *offset >= CHUNK
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    *from.lock().unwrap() = std::path::PathBuf::new();
    active = Some(tx);
    flush_clipboard(&mut sender, &mut active, &mut left, &key, &mut |_| Ok(()))?;
    assert!(
        active.is_none(),
        "clearing the clipboard did not cancel the active file"
    );
    // The canceled media socket is closed, so the peer cannot deliver a
    // completed file after this point.
    assert_eq!(std::fs::read_dir(dest.path())?.count(), 0);
    Ok(())
}

#[test]
fn full_inbox_during_staging_reports_without_completion_ack() -> Result<()> {
    let root = tempfile::tempdir()?;
    let sync =
        ClipboardSync::simulated_files(root.path(), Arc::new(Mutex::new(Default::default())));
    let (sender, pending) =
        crate::clipboard::pending_pair::<Option<crate::clipboard::PendingFile>>();
    let mut stream = Stream {
        seq: 12,
        file: Some("meeting.txt".into()),
        state: State::Staging {
            id: 7,
            size: 64,
            task: pending,
        },
        progressed: false,
    };
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    let mut link = Transport::new(a)?;
    sender
        .send(Err(io::Error::other(crate::clipboard::files::InboxFull)))
        .map_err(|_| anyhow::anyhow!("task receiver dropped"))?;
    let result = stream.poll(
        &mut link,
        &[1; 32],
        0xff00,
        None,
        &sync,
        &Direction::Fetch(Stamp::Digest([0; 32])),
    )?;
    assert!(matches!(result, Progress::InboxFull));
    assert!(link.drained());
    Ok(())
}

#[test]
fn pending_file_preparation_poll_returns_without_waiting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let old = root.path().join("old.txt");
    std::fs::write(&old, b"old")?;
    let sync = ClipboardSync::simulated_files(root.path(), Arc::new(Mutex::new(old)));
    let digest = FileData {
        name: "a.txt".into(),
        bytes: Zeroizing::new(b"abc".to_vec()),
    }
    .digest();
    let (sender, pending) = crate::clipboard::pending_pair::<Option<Zeroizing<Vec<u8>>>>();
    let mut stream = Stream {
        seq: 11,
        file: Some("a.txt".into()),
        state: State::Preparing {
            name: b"a.txt".to_vec(),
            size: None,
            request: 1,
            task: Some(pending),
        },
        progressed: false,
    };
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    let mut link = Transport::new(a)?;
    let started = Instant::now();
    let progress = stream.poll(
        &mut link,
        &[1; 32],
        0xff00,
        None,
        &sync,
        &Direction::Offer(digest),
    )?;
    assert!(matches!(progress, Progress::Waiting));
    assert!(started.elapsed() < Duration::from_millis(200));
    assert!(matches!(stream.state, State::Preparing { .. }));
    sender
        .send(Ok(Some(Zeroizing::new(b"abc".to_vec()))))
        .map_err(|_| anyhow::anyhow!("task receiver dropped"))?;
    let _ = stream.poll(
        &mut link,
        &[1; 32],
        0xff00,
        None,
        &sync,
        &Direction::Offer(digest),
    )?;
    assert!(!matches!(stream.state, State::Preparing { .. }));
    Ok(())
}
