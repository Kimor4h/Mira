use super::*;
use crate::lyra::{
    SessionEvent,
    clipboard::MAX_TEXT,
    tests::{recv_frame, test_ca, test_leaf, test_owner},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::{PublicKey, ecdsa::SigningKey};
use sha2::Sha256;
use std::sync::{Arc, Mutex};
use x509_cert::{Certificate, der::Decode};

const WAIT: Duration = Duration::from_secs(3);
const QUERY: Query = Query {
    sequence: 23,
    item: 0,
};
const SESSION: [u8; 32] = [77; 32];

use crate::discovery::PeerKind;

fn devices(kind: PeerKind) -> (Credentials, SigningKey, Vec<u8>) {
    let uid = "1234567";
    let (ca, anchor) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let phone = SigningKey::from_slice(&[4; 32]).unwrap();
    let did = URL_SAFE_NO_PAD.encode([9, 8, 7, 6]);
    let cn = format!("lyra.{}.{did}.{}", test_owner(&did, uid), kind.0);
    let creds = Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&anchor).unwrap(),
    };
    (creds, phone.clone(), test_leaf(&ca, &cn, &phone))
}

fn links() -> Result<(Transport, Transport)> {
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    Ok((Transport::new(a)?, Transport::new(b)?))
}

fn deliver(
    job: &mut Transfer,
    pc: &mut Transport,
    phone: &mut Transport,
    peer: &mut Peer<'_>,
    frame: Vec<u8>,
) -> Result<()> {
    phone.send(&frame)?;
    let packet = recv_frame(pc, WAIT)?;
    job.handle(packet[0], &packet[4..], peer, pc).map(|_| ())
}

// A nonblocking UDP poll immediately after send can precede delivery, even
// on loopback. Drive both reliable transports until the expected frame arrives.
fn media_reply(
    job: &mut Transfer,
    pc: &mut Transport,
    clipboard: &mut ClipboardSync,
    media: &mut Transport,
) -> Result<(Vec<u8>, Option<SessionEvent>)> {
    let deadline = Instant::now() + WAIT;
    let mut event = None;
    while Instant::now() < deadline {
        let (done, next) = job.poll(pc, clipboard)?;
        ensure!(!done, "transfer ended before reply");
        if next.is_some() {
            event = next;
        }
        if let Some(packet) = media.receive(Instant::now() + Duration::from_millis(5))? {
            return Ok((packet, event));
        }
    }
    bail!("missing SDK response")
}

fn from_phone(full: u32, slot: u8, body: &[u8], key: Option<&[u8]>) -> Result<Vec<u8>> {
    from_phone_route(11, full, slot, body, key)
}

fn from_phone_route(
    remote: u8,
    full: u32,
    slot: u8,
    body: &[u8],
    key: Option<&[u8]>,
) -> Result<Vec<u8>> {
    // Simulate the remote endpoint without using the local reply or routing code.
    let mut route = vec![8, remote, 16];
    route.extend(peer_length(slot.into()));
    route.push(24);
    route.extend(peer_length(full as usize));
    let payload = if let Some(key) = key {
        route.extend([32, 1]);
        seal(key, body)?
    } else {
        body.to_vec()
    };
    route.extend(peer_bytes(42, &payload));
    let envelope = peer_bytes(18, &peer_bytes(10, &route));
    let mut packet = vec![17, 4];
    packet.extend(u16::try_from(envelope.len() + 4)?.to_be_bytes());
    packet.extend(envelope);
    Ok(packet)
}
fn peer_length(mut value: usize) -> Vec<u8> {
    let mut encoded = Vec::new();
    loop {
        let digit = (value % 128) as u8;
        value /= 128;
        if value == 0 {
            encoded.push(digit);
            return encoded;
        }
        encoded.push(digit + 128);
    }
}
fn peer_bytes(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut field = vec![tag];
    field.extend(peer_length(body.len()));
    field.extend_from_slice(body);
    field
}

fn auth(kind: u64, tag: u32, body: &[u8]) -> Vec<u8> {
    let pair = inner(kind, tag, body);
    let envelope = [integer(1, 2), integer(2, 4), message(6, &pair)].concat();
    inner(6, 7, &inner(1, 2, &envelope))
}

pub(super) fn png(side: u32, mut seed: u32) -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    let rgba: Vec<u8> = (0..side * side * 4)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&rgba, side, side, ExtendedColorType::Rgba8)
        .unwrap();
    out
}

mod association;
mod fetch;
mod fragments;
mod lifecycle;
mod offers;
mod responses;
mod serve;
