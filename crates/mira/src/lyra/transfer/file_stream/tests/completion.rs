use super::*;

#[test]
fn completion_survives_a_lost_ack_and_accepts_an_optional_empty_chunk() -> Result<()> {
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    b.set_read_timeout(Some(Duration::from_secs(2)))?;
    a.set_nonblocking(true)?;
    let mut link = Transport::new(a)?;
    let sync = ClipboardSync::simulated_images(Arc::new(Mutex::new(png(1, 1))), true);
    let direction = Direction::Fetch(sync.snapshot()?);
    let image = png(4, 2);
    let mut stream = Stream {
        file: None,
        seq: 7,
        state: State::Receiving {
            id: 9,
            size: image.len(),
            bytes: Zeroizing::new(Vec::new()),
        },
        progressed: false,
    };
    let key = [33; 32];
    let mut step = |link: &mut Transport, packet: Option<&[u8]>| {
        stream.poll(link, &key, 0xff00, packet, &sync, &direction)
    };
    assert!(matches!(
        step(&mut link, Some(&data(9, 0, &image)))?,
        Progress::Waiting
    ));
    assert!(matches!(
        step(&mut link, Some(&data(9, image.len(), &[])))?,
        Progress::Waiting
    ));
    let mut buf = [0; 1200];
    let deadline = Instant::now() + Duration::from_secs(2);
    b.set_read_timeout(Some(Duration::from_millis(10)))?;
    let n = loop {
        step(&mut link, None)?;
        link.poll()?;
        match b.recv(&mut buf) {
            Ok(n) => break n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.into()),
        }
        ensure!(
            Instant::now() < deadline,
            "missing completion ACK after decode task"
        );
    };
    let first = buf[..n].to_vec(); // simulate a dropped datagram
    std::thread::sleep(Duration::from_millis(370));
    link.poll()?;
    b.set_read_timeout(Some(Duration::from_secs(2)))?;
    let n = b.recv(&mut buf)?;
    assert_eq!(&first[24..], &buf[24..n]);
    let mut remote = Transport::new(b)?;
    remote.ingest(&buf[..n])?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match step(&mut link, None)? {
            Progress::Image(_, size) => {
                assert_eq!(size, image.len());
                break;
            }
            Progress::Waiting => {}
            _ => bail!("unexpected progress while waiting for completion"),
        }
        link.poll()?;
        ensure!(Instant::now() < deadline, "missing completion ACK");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(link.drained());
    Ok(())
}
