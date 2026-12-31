//! Bounded message transport for the Lyra negotiation handshake.
use super::wire;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    net::UdpSocket,
    time::{Duration, Instant},
};

const CHUNK: usize = 1200 - 24;
const LIMIT: usize = 128 * 1024;
const WINDOW: usize = 128;
const POLL: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_millis(350);
struct Outbound {
    sent: Option<Instant>,
    remaining: u8,
    payload: Vec<u8>,
}
#[derive(Default)]
struct Receiver {
    next: u32,
    pending: BTreeMap<u32, (u8, Vec<u8>)>,
    buffered: usize,
    expected: Option<u8>,
    message: Vec<u8>,
}
impl Receiver {
    fn accept(
        &mut self,
        part: &wire::Segment<'_>,
        ready: &mut VecDeque<Vec<u8>>,
    ) -> anyhow::Result<bool> {
        if let Some(distance) = part.sequence.checked_sub(self.next) {
            if distance >= WINDOW as u32 {
                return Ok(false);
            }
            anyhow::ensure!(
                part.fragment < WINDOW as u8 && part.body.len() <= 4096,
                "Peer segment exceeds negotiation window"
            );
            // Admission precedes deduplication, including when near the byte limit.
            anyhow::ensure!(
                part.body.len() <= LIMIT - self.buffered,
                "Peer receive buffer exceeds negotiation limit"
            );
            self.pending.entry(part.sequence).or_insert_with(|| {
                self.buffered += part.body.len();
                (part.fragment, part.body.to_vec())
            });
        }
        while let Some((left, bytes)) = self.pending.remove(&self.next) {
            self.buffered -= bytes.len();
            if self.expected.is_some_and(|count| count != left) {
                anyhow::bail!("Invalid negotiation fragment sequence");
            }
            anyhow::ensure!(
                bytes.len() <= LIMIT - self.message.len(),
                "Peer message exceeds negotiation limit"
            );
            self.message.extend_from_slice(&bytes);
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("Peer sequence exhausted"))?;
            self.expected = left.checked_sub(1);
            if self.expected.is_none() {
                anyhow::ensure!(ready.len() < 32, "Peer message queue full");
                ready.push_back(std::mem::take(&mut self.message));
            }
        }
        Ok(true)
    }
}
pub struct Transport {
    socket: UdpSocket,
    receiver: Receiver,
    ready: VecDeque<Vec<u8>>,
    outbound: BTreeMap<u32, Outbound>,
    sequence: u32,
    epoch: Instant,
}
impl Transport {
    pub fn new(socket: UdpSocket) -> anyhow::Result<Self> {
        socket.set_read_timeout(Some(POLL))?;
        Ok(Self {
            socket,
            receiver: Receiver::default(),
            ready: VecDeque::new(),
            outbound: BTreeMap::new(),
            sequence: 0,
            epoch: Instant::now(),
        })
    }
    pub(super) fn can_send(&self, body_len: usize) -> bool {
        (1..=LIMIT).contains(&body_len) && body_len <= (WINDOW - self.outbound.len()) * CHUNK
    }
    pub fn send(&mut self, body: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=LIMIT).contains(&body.len()),
            "Negotiation message exceeds limit"
        );
        anyhow::ensure!(self.can_send(body.len()), "Negotiation send window full");
        let parts = body.chunks(CHUNK);
        let end = self
            .sequence
            .checked_add(parts.len() as u32)
            .ok_or_else(|| anyhow::anyhow!("Negotiation sequence exhausted"))?;
        for (number, payload) in (self.sequence..end).zip(parts) {
            self.outbound.insert(
                number,
                Outbound {
                    sent: None,
                    remaining: (end - number - 1) as u8,
                    payload: payload.to_vec(),
                },
            );
        }
        self.sequence = end;
        self.flush()
    }
    pub(super) fn flush(&mut self) -> anyhow::Result<()> {
        for (&number, part) in self.outbound.iter_mut() {
            if part.sent.is_some_and(|last| last.elapsed() < RETRY) {
                continue;
            }
            let stamp = self.epoch.elapsed().as_millis() as u32;
            let mut bytes = wire::packet(81, stamp, number, self.receiver.next, &part.payload);
            bytes[5] = part.remaining;
            self.socket.send(&bytes)?;
            part.sent = Some(Instant::now());
        }
        Ok(())
    }
    pub(super) fn ingest_with(
        &mut self,
        input: &[u8],
        mut send_reply: impl FnMut(&UdpSocket, &[u8]) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        for part in wire::segments(input).unwrap_or_default() {
            let (command, time, number) = match part.command {
                81 if self.receiver.accept(&part, &mut self.ready)? => {
                    (82, part.timestamp, part.sequence)
                }
                82 => {
                    self.outbound.remove(&part.sequence);
                    continue;
                }
                83 => (84, 0, 0),
                _ => continue,
            };
            let reply = wire::packet(command, time, number, self.receiver.next, &[]);
            if !send_reply(&self.socket, &reply)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn ingest(&mut self, input: &[u8]) -> anyhow::Result<()> {
        let _ = self.ingest_with(input, |socket, reply| {
            socket.send(reply)?;
            Ok(true)
        })?;
        Ok(())
    }
    pub(super) fn drained(&self) -> bool {
        self.outbound.is_empty()
    }

    pub(super) fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.socket.local_addr()
    }

    /// Pump a nonblocking secondary socket without starving the main connection.
    pub(super) fn poll(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        self.flush()?;
        let mut datagram = [0; u16::MAX as usize];
        let mut budget = 64;
        while self.ready.is_empty() && budget > 0 {
            let size = match self.socket.recv(&mut datagram) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            self.ingest(&datagram[..size])?;
            budget -= 1;
        }
        Ok(self.ready.pop_front())
    }

    #[cfg(test)]
    pub fn receive(&mut self, deadline: Instant) -> anyhow::Result<Option<Vec<u8>>> {
        self.receive_with(
            deadline,
            |link| {
                link.flush()?;
                Ok(true)
            },
            |socket, reply| {
                socket.send(reply)?;
                Ok(true)
            },
        )
    }

    pub(super) fn receive_with(
        &mut self,
        deadline: Instant,
        mut flush: impl FnMut(&mut Self) -> anyhow::Result<bool>,
        mut send_reply: impl FnMut(&UdpSocket, &[u8]) -> anyhow::Result<bool>,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let mut datagram = [0; u16::MAX as usize];
        while self.ready.is_empty() {
            let budget = deadline.saturating_duration_since(Instant::now());
            if budget.is_zero() {
                break;
            }
            if !flush(self)? {
                return Ok(None);
            }
            self.socket.set_read_timeout(Some(POLL.min(budget)))?;
            let size = match self.socket.recv(&mut datagram) {
                Ok(size) => size,
                Err(error) => match error.kind() {
                    io::ErrorKind::Interrupted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock => continue,
                    _ => return Err(error.into()),
                },
            };
            if !self.ingest_with(&datagram[..size], &mut send_reply)? {
                return Ok(None);
            }
        }
        Ok(self.ready.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair() -> (Transport, UdpSocket) {
        let bind = || UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (local, peer) = (bind(), bind());
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        local.connect(peer.local_addr().unwrap()).unwrap();
        (Transport::new(local).unwrap(), peer)
    }

    fn push(sequence: u32, left: u8, content: &[u8]) -> Vec<u8> {
        let mut packet = vec![120, 86, 52, 18, 81, left, 128, 0];
        for word in [17, sequence, 0, content.len() as u32] {
            packet.extend(word.to_le_bytes());
        }
        packet.extend(content);
        packet
    }

    #[test]
    fn idle_wait_caps_the_socket_timeout_to_the_remaining_budget() {
        let (mut link, _peer) = pair();
        let deadline = Instant::now() + Duration::from_millis(30);
        assert_eq!(link.receive(deadline).unwrap(), None);
        let timeout = link.socket.read_timeout().unwrap().unwrap();
        assert!(timeout <= Duration::from_millis(50));
    }

    #[test]
    fn out_of_order_delivery_keeps_the_first_copy_and_completes_once() {
        let (mut link, _peer) = pair();
        for &suffix in b"AAB" {
            link.ingest(&push(1, 0, &[suffix])).unwrap();
            assert_eq!(link.ready.len(), 0);
        }
        for expected in [Some(b"part-A".to_vec()), None] {
            link.ingest(&push(0, 1, b"part-")).unwrap();
            assert_eq!(link.ready.pop_front(), expected);
            assert_eq!(link.ready.len(), 0);
        }
    }

    #[test]
    fn pending_datagram_is_resent_until_matching_ack() {
        let (mut link, peer) = pair();
        let payload = b"retry check";
        link.send(payload).unwrap();
        for attempt in 0..2 {
            if attempt == 1 {
                link.outbound.get_mut(&0).unwrap().sent =
                    Instant::now().checked_sub(Duration::from_secs(1));
                link.flush().unwrap();
            }
            let mut bytes = [0; 128];
            let size = peer.recv(&mut bytes).unwrap();
            assert_eq!(&bytes[24..size], payload);
            assert_eq!(wire::segments(&bytes[..size]).unwrap()[0].body, payload);
            assert_eq!(link.outbound.len(), 1);
        }
        let mut ack = push(0, 0, &[]);
        ack[4] = 82;
        ack[16] = 1;
        link.ingest(&ack).unwrap();
        assert!(link.drained());
    }

    #[test]
    fn countdown_may_neither_skip_nor_repeat() {
        for invalid in [0, 2, 3] {
            let (mut link, _peer) = pair();
            link.ingest(&push(0, 2, b"one")).unwrap();
            assert!(link.ingest(&push(1, invalid, b"two")).is_err());
            assert!(link.ready.is_empty());
        }
    }

    #[test]
    fn cancelled_handshake_never_sends_transport_ack_or_probe_reply_for_delayed_datagram() {
        use crate::lyra::HandshakeGate;
        use std::sync::{Arc, Barrier};

        for (name, delayed_packet) in [
            ("data-81", push(0, 0, b"late-handshake")),
            ("probe-83", wire::packet(83, 0, 0, 0, &[])),
        ] {
            let (mut link, peer) = pair();
            let client_addr = link.local_addr().unwrap();
            peer.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();

            let gate = Arc::new(HandshakeGate::new());
            let flushed = Arc::new(Barrier::new(2));
            let cancelled = Arc::new(Barrier::new(2));

            let worker_gate = Arc::clone(&gate);
            let b_flushed = Arc::clone(&flushed);
            let b_cancelled = Arc::clone(&cancelled);
            let handle = std::thread::spawn(move || {
                let mut synced = false;
                link.receive_with(
                    Instant::now() + Duration::from_secs(2),
                    |transport| {
                        let flushed_ok =
                            match worker_gate.send_if_active(|| false, || transport.flush()) {
                                Some(result) => {
                                    result?;
                                    true
                                }
                                None => false,
                            };
                        if flushed_ok && !synced {
                            synced = true;
                            // flush() has released send_lock and the thread is about to block in recv().
                            b_flushed.wait();
                            b_cancelled.wait();
                        }
                        Ok(flushed_ok)
                    },
                    |socket, reply| match worker_gate
                        .send_if_active(|| false, || socket.send(reply))
                    {
                        Some(result) => {
                            result?;
                            Ok(true)
                        }
                        None => Ok(false),
                    },
                )
            });

            // Wait until old handshake finished flush() and released send_lock.
            flushed.wait();
            // Replacement handshake cancels the old gate before delivering delayed datagram.
            assert!(gate.try_cancel_handshake(), "{name}: cancel failed");
            peer.send_to(&delayed_packet, client_addr).unwrap();
            cancelled.wait();

            assert_eq!(
                handle.join().unwrap().unwrap(),
                None,
                "{name}: cancelled receive_with should stop without delivering packet"
            );
            let mut buf = [0u8; 64];
            assert!(
                peer.recv(&mut buf).is_err(),
                "{name}: cancelled handshake must not emit 82/84 transport reply"
            );
        }

        // Control: an uncancelled / authenticated session still emits 82 and 84 replies normally.
        let (mut link, peer) = pair();
        let client_addr = link.local_addr().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        peer.send_to(&wire::packet(83, 0, 0, 0, &[]), client_addr)
            .unwrap();
        peer.send_to(&push(0, 0, b"ok"), client_addr).unwrap();
        let received = link
            .receive(Instant::now() + Duration::from_secs(1))
            .unwrap();
        assert_eq!(received.as_deref(), Some(b"ok".as_slice()));
        let mut first = [0u8; 64];
        let mut second = [0u8; 64];
        let n1 = peer.recv(&mut first).unwrap();
        let n2 = peer.recv(&mut second).unwrap();
        assert_eq!((n1, first[4]), (24, 84));
        assert_eq!((n2, second[4]), (24, 82));
    }
}
