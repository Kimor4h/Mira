//! One short-lived SDK socket per clipboard transfer. KCP is pumped by the main loop.
use super::*;
use std::net::IpAddr;

const PACKET_LIMIT: u32 = 0xff00;

pub(super) struct Media {
    socket: Socket,
    id: u32,
    key: Key,
    limit: Option<u32>,
    fragments: codec::Fragments,
    reply: Reply,
    progressed: bool,
    legacy_reply: Option<(Instant, Vec<u8>)>,
    association_hint: Option<&'static str>,
}

enum Reply {
    Idle,
    Requested,
    Sent,
}

enum Socket {
    Listening(UdpSocket, IpAddr, Option<IpAddr>),
    Connected(Transport),
}

pub(super) enum Progress {
    File(crate::clipboard::PendingFile),
    InboxFull,
    Waiting,
    Sent(usize),
    Image(std::sync::Arc<crate::clipboard::Picture>, usize),
    Received(Zeroizing<String>),
    Done,
}

// Association negotiates framing only. Some SDKs seal this first record
// as well. Never treat clear application data as an association or a body.
fn association_limit(packet: &[u8], id: u32, server: bool, key: &Key) -> Result<u32> {
    ensure!(packet.len() <= 512, "oversized association");
    if packet.starts_with(&[1, 1, 255, 255]) {
        return codec::association_limit(packet, id, server);
    }
    let record = codec::Fragments::default()
        .push(&**key, packet)?
        .context("fragmented association")?;
    codec::association_limit(&record, id, server)
}

fn send_record(link: &mut Transport, key: &[u8], payload: &[u8], limit: u32) -> Result<()> {
    for packet in codec::application_packets(key, payload, limit)? {
        link.send(&packet)?;
    }
    Ok(())
}

impl Media {
    pub(super) fn connect(local: SocketAddr, peer: SocketAddr, id: u32, key: Key) -> Result<Self> {
        let socket = UdpSocket::bind(local)?;
        socket.connect(peer)?;
        socket.set_nonblocking(true)?;
        let mut link = Transport::new(socket)?;
        link.send(&codec::association(id, false, PACKET_LIMIT))?;
        Ok(Self {
            socket: Socket::Connected(link),
            fragments: codec::Fragments::default(),
            id,
            key,
            limit: None,
            reply: Reply::Idle,
            progressed: false,
            legacy_reply: None,
            association_hint: None,
        })
    }

    pub(super) fn listen(local: SocketAddr, peer: IpAddr, key: Key) -> Result<(Self, u16)> {
        let socket = UdpSocket::bind(local)?;
        socket.set_nonblocking(true)?;
        let port = socket.local_addr()?.port();
        Ok((
            Self {
                socket: Socket::Listening(socket, peer, gateway::for_peer(local.ip(), peer)),
                fragments: codec::Fragments::default(),
                id: 1,
                key,
                limit: None,
                reply: Reply::Idle,
                progressed: false,
                legacy_reply: None,
                association_hint: None,
            },
            port,
        ))
    }

    pub(super) fn schedule_legacy_reply(&mut self, packet: Vec<u8>) {
        self.legacy_reply = Some((Instant::now() + Duration::from_secs(1), packet));
    }

    pub(super) fn retry_legacy_reply(&mut self, main: &mut Transport, now: Instant) -> Result<()> {
        match (self.limit, &self.legacy_reply) {
            (Some(_), _) => self.legacy_reply = None,
            (None, Some((due, _))) if *due <= now => {
                if let Some((_, frame)) = self.legacy_reply.take() {
                    main.send(&frame)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn timeout_reason(&self) -> &'static str {
        if self.limit.is_some() {
            return "timeout";
        }
        match self.socket {
            Socket::Listening(..) => self.association_hint.unwrap_or("no_peer_datagram"),
            Socket::Connected(_) => "no_server_info",
        }
    }

    pub(super) fn sent(&self) -> bool {
        matches!(self.reply, Reply::Sent)
    }

    pub(super) fn stage(&self, stream: bool, direction: &Direction) -> &'static str {
        if self.limit.is_none() {
            return "media_association";
        }
        if stream {
            return "media_stream";
        }
        match self.reply {
            Reply::Idle if matches!(direction, Direction::Fetch(_)) => "text_response",
            Reply::Idle => "text_request",
            Reply::Requested => "text_send",
            Reply::Sent => "text_drain",
        }
    }

    pub(super) fn took_progress(&mut self) -> bool {
        std::mem::take(&mut self.progressed)
    }

    fn accept_association(&mut self) -> Result<()> {
        let Socket::Listening(socket, peer, gateway) = &self.socket else {
            return Ok(());
        };
        let mut buffer = [0; u16::MAX as usize];
        let (size, from) = match socket.recv_from(&mut buffer) {
            Ok(packet) => packet,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let datagram = &buffer[..size];
        if from.ip() != *peer && Some(from.ip()) != *gateway {
            self.association_hint
                .get_or_insert("unexpected_peer_address");
            return Ok(());
        }
        let Some(parts) = wire::segments(datagram) else {
            self.association_hint = Some("unexpected_datagram");
            return Ok(());
        };
        match parts
            .into_iter()
            .find(|part| (part.command, part.sequence) == (81, 0))
        {
            None => {
                self.association_hint.get_or_insert("no_client_info");
            }
            Some(first)
                if first.fragment == 0
                    && association_limit(first.body, self.id, false, &self.key).is_ok() =>
            {
                socket.connect(from)?;
                let mut session = Transport::new(socket.try_clone()?)?;
                session.ingest(datagram)?;
                self.socket = Socket::Connected(session);
            }
            Some(_) => self.association_hint = Some("client_info_mismatch"),
        }
        Ok(())
    }

    pub(super) fn poll(
        &mut self,
        query: Query,
        direction: &Direction,
        file_stream: Option<(&mut file_stream::Stream, &ClipboardSync)>,
        read: impl FnOnce([u8; 32]) -> io::Result<Option<String>>,
    ) -> Result<Progress> {
        self.progressed = false;
        self.accept_association()?;
        let Socket::Connected(link) = &mut self.socket else {
            return Ok(Progress::Waiting);
        };
        let packet = link.poll()?;
        if matches!(self.reply, Reply::Sent) {
            return Ok(if link.drained() {
                Progress::Done
            } else {
                Progress::Waiting
            });
        }
        let Some(limit) = self.limit else {
            let Some(packet) = packet else {
                return Ok(Progress::Waiting);
            };
            let fetching = matches!(direction, Direction::Fetch(_));
            let limit = association_limit(&packet, self.id, fetching, &self.key)
                .context(Failure("association_mismatch"))?;
            if fetching {
                if let Some((stream, _)) = file_stream {
                    stream.request(link, &*self.key, limit)?;
                } else {
                    send_record(link, &*self.key, &codec::request(query), limit)?;
                }
            } else {
                link.send(&codec::association(self.id, true, limit))?;
            }
            self.limit = Some(limit);
            self.progressed = true;
            return Ok(Progress::Waiting);
        };
        if let Some((stream, sync)) = file_stream {
            let plain = if let Some(packet) = packet {
                ensure!(packet.len() <= limit as usize, "oversized stream frame");
                self.fragments.push(&*self.key, &packet)?
            } else {
                None
            };
            let result = stream.poll(
                link,
                &*self.key,
                limit,
                plain.as_ref().map(|v| v.as_slice()),
                sync,
                direction,
            )?;
            self.progressed = stream.took_progress();
            return Ok(result);
        }
        if matches!(self.reply, Reply::Idle) {
            let Some(packet) = packet else {
                return Ok(Progress::Waiting);
            };
            let Some(plain) = self
                .fragments
                .push(&*self.key, &packet)
                .context(Failure("invalid_media_frame"))?
            else {
                self.progressed = true;
                return Ok(Progress::Waiting);
            };
            let payload = codec::payload(&plain).context(Failure("invalid_media_record"))?;
            if matches!(direction, Direction::Fetch(_)) {
                self.progressed = true;
                return Ok(Progress::Received(Zeroizing::new(
                    codec::text(payload, query)
                        .context(Failure("invalid_text_response"))?
                        .to_owned(),
                )));
            }
            codec::check_request(payload, query).context(Failure("invalid_text_request"))?;
            self.progressed = true;
            self.reply = Reply::Requested;
        }
        // A busy desktop does not require the phone to repeat its request.
        // Re-read and verify the current text before each attempt.
        let Direction::Offer(digest) = direction else {
            bail!("unexpected SDK request")
        };
        let text = match read(*digest) {
            Ok(Some(text)) => Zeroizing::new(text),
            Ok(None) => return Ok(Progress::Done),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Progress::Waiting),
            Err(e) => return Err(e.into()),
        };
        let response = codec::response(query, &text)?;
        send_record(link, &*self.key, &response, limit)?;
        self.reply = Reply::Sent;
        self.progressed = true;
        Ok(Progress::Sent(text.len()))
    }
}
