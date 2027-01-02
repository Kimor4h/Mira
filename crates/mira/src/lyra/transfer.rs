//! Opt-in, single-item universalClipboard transfers. The primary Lyra connection
//! remains responsible for heartbeats, metadata and control routing throughout.
mod codec;
mod file_stream;
pub(super) mod gateway;
mod media;
mod offer;
#[cfg(test)]
mod tests;
mod timeout;

use super::{
    Credentials, Pending, SessionEvent, Transport, client_hello, clipboard::Query, frame,
    handshake::uid_feature, integer, message, nested, number, open, random, respond, seal, wire,
};
use crate::{
    clipboard::{ClipboardSync, Pending as ClipboardPending, PendingFile},
    clipboard_data::{Stamp, hash_text},
};
use anyhow::{Context, Result, bail, ensure};
use media::{Media, Progress};
use p256::{
    SecretKey,
    ecdsa::{
        Signature, VerifyingKey,
        signature::{Signer, Verifier},
    },
    elliptic_curve::sec1::ToSec1Point,
};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const SERVICE: &[u8] = b"com.milink.service:universalClipboard";
const SLOT: u8 = 2;
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DURATION: Duration = Duration::from_secs(10 * 60);
type Key = Zeroizing<[u8; 32]>;

// Owned by one authenticated physical connection. A phone may reuse a
// confirmed Fetch context even after the transfer itself has been cancelled.
#[derive(Default)]
pub(super) struct FetchKeys(std::collections::VecDeque<Key>);

impl FetchKeys {
    fn remember(&mut self, key: &Key) {
        const MAX_RECENT: usize = 4;
        self.0.retain(|old| !bool::from(old[..].ct_eq(&key[..])));
        if self.0.len() == MAX_RECENT {
            self.0.pop_back();
        }
        self.0.push_front(key.clone());
    }
}

// Shared by all Offer routes and key contexts on this physical connection.
#[derive(Default)]
pub(super) struct OfferProofs {
    pub(super) sync: std::collections::VecDeque<[u8; 32]>,
    pub(super) bind: std::collections::VecDeque<[u8; 32]>,
}

impl OfferProofs {
    const MAX_RECENT: usize = 64;

    pub(super) fn has_sync(&self, digest: &[u8; 32]) -> bool {
        self.sync.contains(digest)
    }

    pub(super) fn consume_sync(&mut self, proof_digest: [u8; 32]) {
        if self.sync.len() == Self::MAX_RECENT {
            self.sync.pop_front();
        }
        self.sync.push_back(proof_digest);
    }

    fn has_bind(&self, digest: &[u8; 32]) -> bool {
        self.bind.contains(digest)
    }

    fn consume_bind(&mut self, proof_digest: [u8; 32]) {
        if self.bind.len() == Self::MAX_RECENT {
            self.bind.pop_front();
        }
        self.bind.push_back(proof_digest);
    }
}

// Protobuf encodes int32 values with bit 31 set as 64-bit sign-extended varints.
fn matches_full(raw: u64, full: u32) -> bool {
    raw == u64::from(full) || raw == (full as i32 as i64 as u64)
}

pub(super) struct Peer<'a> {
    pub creds: &'a Credentials,
    pub kind: crate::discovery::PeerKind,
    pub key: &'a VerifyingKey,
    pub main_session: &'a [u8; 32],
    pub fetch_keys: &'a mut FetchKeys,
    pub offer_proofs: &'a mut OfferProofs,
    pub address: SocketAddr,
}

enum Direction {
    Fetch(Stamp),
    Offer([u8; 32]),
}

// Pulls negotiate fresh credentials. Phone-initiated transfers instead bind
// their media keys to an encrypted request on the existing authenticated link.
enum Phase {
    Sync,
    Notify(SecretKey, [u8; 32]),
    Finish(Pending),
    Service(Key),
    Port {
        id: u32,
        transfer: Key,
        channel: Key,
        retry: Instant,
        remaining: u8,
        hint: Option<PortHint>,
    },
    Offered,
    Accept {
        service: Vec<u8>,
        channel: Key,
    },
    Bound {
        channel: Key,
        id: u32,
        transfer: Key,
        user: Key,
    },
    Media(Box<Media>),
    Writing(Zeroizing<String>),
    WritingFile(Box<FileWrite>),
    WritingImage {
        image: std::sync::Arc<crate::clipboard::Picture>,
        bytes: usize,
        task: Option<ClipboardPending<bool>>,
    },
}

// Keep the original authenticated port negotiation alive while a single
// candidate is tried. Only a valid encrypted response can commit its result.
enum PortHint {
    Waiting {
        after: Instant,
        address: SocketAddr,
        server: u32,
    },
    Trying {
        address: SocketAddr,
        server: u32,
        media: Box<Media>,
    },
    Failed {
        stage: &'static str,
        reason: &'static str,
    },
}

struct FileWrite {
    file: Option<PendingFile>,
    task: Option<ClipboardPending<(PendingFile, io::Result<bool>)>>,
    bytes: usize,
}

pub(super) struct Transfer {
    stream: Option<file_stream::Stream>,
    query: Query,
    direction: Direction,
    full: u32,
    remote: u8,
    phase: Phase,
    deadline: Instant,
    expires: Instant,
    // A rejected/ignored frame can explain a later timeout. Never store its bytes.
    wait_hint: Option<&'static str>,
}

#[derive(Debug)]
struct Failure(&'static str);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Failure {}

fn inner(kind: u64, field: u32, body: &[u8]) -> Vec<u8> {
    [integer(1, kind), message(field, body)].concat()
}

fn port_request(id: u32, full: u32, transfer: &[u8], channel: &[u8], slot: u8) -> Result<Vec<u8>> {
    let mut request = Zeroizing::new(integer(1, id.into()));
    request.extend(integer(2, 1));
    request.extend(integer(3, full.into()));
    request.extend(message(4, transfer));
    codec::control(slot, 2, &request, Some(channel))
}

impl Phase {
    fn bind_request(service: &[u8], request: &[u8], channel: &Key, full: u32) -> Result<Self> {
        ensure!(
            number(request, 1)? == 1 && nested(request, &[2, 2])? == service,
            "invalid clipboard service"
        );
        let details = nested(request, &[2, 3])?;
        ensure!(
            matches!(number(details, 1)?, 1 | 5),
            "invalid phone platform"
        );
        let binding = nested(details, &[10]).context(Failure("missing_port_binding"))?;
        let binding_fields = codec::checked_fields(binding)?;
        // HyperOS omits field 3 on service bindings, while fixtures and other
        // peers may include it (as uint32 or sign-extended protobuf int32).
        if binding_fields
            .iter()
            .any(|field| matches!(field, wire::Field::Integer(3, _) | wire::Field::Bytes(3, _)))
        {
            let value = number(binding, 3)?;
            ensure!(matches_full(value, full), Failure("binding_full_mismatch"));
        }
        let id = u32::try_from(number(binding, 1)?)?;
        ensure!((1..=i32::MAX as u32).contains(&id), "invalid SDK client");
        let key = |tag| -> Result<Key> { Ok(Zeroizing::new(nested(binding, &[tag])?.try_into()?)) };
        Ok(Self::Bound {
            channel: channel.clone(),
            id,
            transfer: key(4)?,
            user: key(5)?,
        })
    }
}

impl Transfer {
    pub(super) fn offer(sequence: u8, text: &str) -> Self {
        Self::offer_digest(sequence, hash_text(text), None)
    }

    pub(super) fn offer_image(sequence: u8, digest: [u8; 32], name: Vec<u8>) -> Self {
        Self::offer_digest(
            sequence,
            digest,
            Some(file_stream::Stream::offer(sequence, name)),
        )
    }

    pub(super) fn offer_file(sequence: u8, digest: [u8; 32], name: String) -> Self {
        let stream = file_stream::Stream::offer(sequence, name.as_bytes().to_vec()).for_file(name);
        Self::offer_digest(sequence, digest, Some(stream))
    }
    fn offer_digest(sequence: u8, digest: [u8; 32], stream: Option<file_stream::Stream>) -> Self {
        let now = Instant::now();
        Self {
            stream,
            query: Query { sequence, item: 0 },
            direction: Direction::Offer(digest),
            full: 0,
            remote: 0,
            phase: Phase::Offered,
            deadline: now + Duration::from_secs(60),
            expires: now + Duration::from_secs(60) + MAX_DURATION,
            wait_hint: None,
        }
    }

    pub(super) fn fetch_image(
        query: Query,
        stamp: Stamp,
        uid: &str,
        link: &mut Transport,
    ) -> Result<Self> {
        ensure!(query.item == 0, "expected one image");
        let mut job = Self::fetch(query, stamp, uid, link)?;
        job.stream = Some(file_stream::Stream::fetch(query.sequence));
        Ok(job)
    }
    pub(super) fn fetch_file(
        query: Query,
        name: String,
        stamp: Stamp,
        uid: &str,
        link: &mut Transport,
    ) -> Result<Self> {
        ensure!(
            query.item == 0 && crate::clipboard_data::kind(&name).is_some(),
            "invalid file offer"
        );
        let mut job = Self::fetch(query, stamp, uid, link)?;
        job.stream = Some(file_stream::Stream::fetch(query.sequence).for_file(name));
        Ok(job)
    }

    pub(super) fn fetch(
        query: Query,
        stamp: Stamp,
        uid: &str,
        link: &mut Transport,
    ) -> Result<Self> {
        let full = u32::from_be_bytes(random()?).max(1);
        let sync = [
            integer(1, 30000),
            integer(2, 16),
            message(4, SERVICE),
            message(5, &uid_feature(uid, &random()?)),
        ]
        .concat();
        link.send(&codec::logical(0, full, &inner(5, 6, &sync), None)?)?;
        let now = Instant::now();
        Ok(Self {
            query,
            stream: None,
            direction: Direction::Fetch(stamp),
            full,
            remote: 0,
            phase: Phase::Sync,
            deadline: now + TIMEOUT,
            expires: now + MAX_DURATION,
            wait_hint: None,
        })
    }

    pub(super) fn is_pending_text(&self) -> bool {
        self.stream.is_none()
            && !matches!(
                self.phase,
                Phase::WritingFile(_) | Phase::WritingImage { .. }
            )
            && !matches!(&self.phase, Phase::Media(m) if m.sent())
    }

    pub(super) fn issue(&self, reason: &'static str) -> super::ClipboardIssue {
        let direction = match self.direction {
            Direction::Fetch(_) => "receive",
            Direction::Offer(_) => "send",
        };
        let stage = match &self.phase {
            Phase::Offered => "offer",
            Phase::Sync => "sync",
            Phase::Notify(..) => "peer_auth",
            Phase::Finish(_) => "key_confirmation",
            Phase::Service(_) => "service",
            Phase::Accept { .. } => "service_request",
            Phase::Port {
                hint: Some(PortHint::Trying { media, .. }),
                ..
            } => media.stage(self.stream.is_some(), &self.direction),
            Phase::Port {
                hint: Some(PortHint::Failed { stage, .. }),
                ..
            } => stage,
            Phase::Port { .. } | Phase::Bound { .. } => "port",
            Phase::Media(media) => media.stage(self.stream.is_some(), &self.direction),
            Phase::Writing(_) | Phase::WritingFile(_) | Phase::WritingImage { .. } => {
                "clipboard_write"
            }
        };
        super::ClipboardIssue {
            direction,
            stage,
            reason,
        }
    }

    pub(super) fn failure(&self, err: &anyhow::Error) -> SessionEvent {
        // Classify locally; anyhow may contain sensitive filesystem or peer data.
        let reason = if let Some(e) = err.downcast_ref::<io::Error>() {
            match e.kind() {
                io::ErrorKind::PermissionDenied => "permission_denied",
                io::ErrorKind::ConnectionReset => "connection_reset",
                io::ErrorKind::TimedOut => "timeout",
                _ => "io_error",
            }
        } else if let Some(reason) = err.downcast_ref::<offer::Rejected>() {
            reason.label()
        } else if let Some(reason) = err.downcast_ref::<Failure>() {
            reason.0
        } else {
            "unexpected_message"
        };
        SessionEvent::ClipboardFailed(self.issue(reason))
    }

    pub(super) fn media_active(&self) -> bool {
        matches!(
            self.phase,
            Phase::Media(_)
                | Phase::Port {
                    hint: Some(PortHint::Waiting { .. } | PortHint::Trying { .. }),
                    ..
                }
                | Phase::WritingFile(_)
                | Phase::WritingImage { .. }
        )
    }

    pub(super) fn close(&self, link: &mut Transport) {
        if self.remote != 0
            && let Ok(frame) =
                codec::logical(self.remote, self.full, &inner(4, 5, &integer(1, 0)), None)
        {
            let _ = link.send(&frame);
        }
    }

    fn clear_port_hint(&mut self, payload: &[u8], address: SocketAddr) {
        let (id, kind, reason) = match &mut self.phase {
            Phase::Port { id, hint, .. } if matches!(self.direction, Direction::Fetch(_)) => {
                if let Some((target, server)) = codec::port_hint(payload, *id, address) {
                    hint.get_or_insert_with(|| PortHint::Waiting {
                        after: Instant::now() + Duration::from_millis(250),
                        address: target,
                        server,
                    });
                    return;
                }
                (*id, 3, "invalid_port_hint")
            }
            Phase::Port { id, .. } => (*id, 3, "unverified_port_reply"),
            Phase::Bound { id, .. } => (*id, 2, "unverified_port_request"),
            _ => return,
        };
        if let Ok(control) = codec::port_message(payload, kind)
            && number(control, 1).ok() == Some(id.into())
        {
            self.wait_hint = Some(reason);
        }
    }

    fn handle(
        &mut self,
        kind: u8,
        body: &[u8],
        peer: &mut Peer<'_>,
        link: &mut Transport,
    ) -> Result<bool> {
        if self.expired(Instant::now()) {
            return Ok(false);
        }
        if kind == 0x29 {
            let [slot, mode, payload @ ..] = body else {
                return Ok(false);
            };
            if *slot <= 1 || (*slot != SLOT && *slot != self.remote) {
                return Ok(false);
            }
            match mode {
                1 => return self.port(payload, peer, link),
                0 => self.clear_port_hint(payload, peer.address),
                _ => {}
            }
            return Ok(false);
        }
        if kind != 17 {
            return Ok(false);
        }
        let Ok(logical) = nested(body, &[2, 1]) else {
            return Ok(false);
        };
        if logical.len() > 8192 {
            return Ok(false);
        }
        let Ok(full) = number(logical, 3).and_then(|n| Ok(u32::try_from(n)?)) else {
            return Ok(false);
        };
        let Ok(remote) = number(logical, 1).and_then(|n| Ok(u8::try_from(n)?)) else {
            return Ok(false);
        };
        let slot = number(logical, 2).unwrap_or(0);
        let encrypted = number(logical, 4).unwrap_or(0);
        if remote <= 1 || full == 0 {
            return Ok(false);
        }
        if matches!(self.phase, Phase::Offered) {
            if slot == 0
                && encrypted == 0
                && let Ok(inner) = nested(logical, &[5])
                && number(inner, 1).ok() == Some(5)
                && let Ok(sync) = nested(inner, &[6])
            {
                return self.accept_sync(sync, peer, remote, full, link);
            }
            return Ok(false);
        }
        if slot != u64::from(SLOT)
            || full != self.full
            || (self.remote != 0 && self.remote != remote)
        {
            return Ok(false);
        }
        let Ok(data) = nested(logical, &[5]) else {
            return Ok(false);
        };
        let (next, outgoing, authenticated) = match &self.phase {
            Phase::Sync if encrypted == 0 && number(data, 1).ok() == Some(5) => {
                let sync = nested(data, &[6])?;
                if let Some(name) = wire::bytes_field(sync, 4) {
                    ensure!(
                        name.is_empty() || name == SERVICE,
                        "wrong clipboard service"
                    );
                }
                self.remote = remote;
                let key = SecretKey::from_slice(&*Zeroizing::new(random::<32>()?))?;
                let nonce = random()?;
                let hello = client_hello(key.public_key().to_sec1_point(false).as_bytes(), &nonce);
                let auth = inner(6, 7, &inner(1, 2, &hello));
                (
                    Phase::Notify(key, nonce),
                    codec::logical(remote, full, &auth, None)?,
                    false,
                )
            }
            Phase::Notify(local, nonce) if encrypted == 0 && number(data, 1).ok() == Some(6) => {
                let notify = nested(data, &[7, 2, 6, 3])?;
                let (auth, pending, phone) = respond(peer.creds, peer.kind, local, nonce, notify)
                    .context(Failure("peer_proof"))?;
                ensure!(phone == *peer.key, "clipboard peer changed");
                (
                    Phase::Finish(pending),
                    codec::logical(remote, full, &auth, None)?,
                    true,
                )
            }
            Phase::Finish(pending) if encrypted == 0 && number(data, 1).ok() == Some(6) => {
                let key = pending
                    .confirm(nested(data, &[7, 2, 6, 5, 1])?)
                    .context(Failure("confirmation_failed"))?;
                peer.fetch_keys.remember(&key);
                let user = [integer(1, 2), message(2, b"org.mira"), integer(6, 1)].concat();
                let request = [
                    integer(1, 1),
                    message(2, SERVICE),
                    message(3, &user),
                    integer(4, 16),
                    integer(5, 30000),
                    integer(7, 1),
                ]
                .concat();
                let packet = codec::logical(remote, full, &inner(1, 2, &request), Some(&*key))?;
                (Phase::Service(key), packet, true)
            }
            Phase::Service(key) if encrypted == 1 => {
                let plain = open(&**key, data).context(Failure("invalid_service_frame"))?;
                if codec::service_confirmation(&plain).context(Failure("service_not_accepted"))? {
                    link.send(&codec::logical(
                        remote,
                        full,
                        &inner(3, 4, &[]),
                        Some(&**key),
                    )?)?;
                }
                let id = (u32::from_be_bytes(random()?) & 0x7fff_ffff).max(1);
                let transfer = Zeroizing::new(random::<32>()?);
                let packet = port_request(id, full, &*transfer, &**key, remote)?;
                (
                    Phase::Port {
                        id,
                        transfer,
                        channel: key.clone(),
                        retry: Instant::now() + Duration::from_secs(4),
                        remaining: 2,
                        hint: None,
                    },
                    packet,
                    true,
                )
            }
            Phase::Accept { service, channel } if encrypted == 1 => {
                let Ok(request) = open(&**channel, data) else {
                    return Ok(false);
                };
                let digest: [u8; 32] = Sha256::digest(data).into();
                if peer.offer_proofs.has_bind(&digest) {
                    return Ok(false);
                }
                let bound = Phase::bind_request(service, &request, channel, full)?;
                let accepted = inner(2, 3, &integer(3, 1));
                let packet = codec::logical(remote, full, &accepted, Some(&**channel))?;
                peer.offer_proofs.consume_bind(digest);
                (bound, packet, true)
            }
            _ => return Ok(false),
        };
        link.send(&outgoing)?;
        self.phase = next;
        self.note_progress();
        Ok(authenticated)
    }

    fn accept_sync(
        &mut self,
        sync: &[u8],
        peer: &mut Peer<'_>,
        remote: u8,
        full: u32,
        link: &mut Transport,
    ) -> Result<bool> {
        let Some(service) = wire::bytes_field(sync, 4) else {
            return Ok(false);
        };
        if !matches!(
            service,
            SERVICE
                | b"com.xiaomi.hyperConnect:universalClipboard"
                | b"pcmanager:universalClipboard"
        ) {
            return Ok(false);
        }
        // Nothing before this check binds the new channel to the live phone.
        // In particular, do not change the route or sign a reply on rejection.
        let (channel, proof_digest) = offer::verify(sync, peer)?;
        let nonce = random::<32>()?;
        let signed: Signature = peer.creds.signer.try_sign(&nonce)?;
        let mut proof = message(1, &nonce);
        proof.extend(message(2, signed.to_der().as_bytes()));
        let role = inner(2, 3, &proof);
        let sealed = seal(&*channel, &inner(1, 3, &role))?;
        let mut grant = Vec::new();
        for (tag, value) in [(1, 15_000), (2, 48), (3, 1)] {
            grant.extend(integer(tag, value));
        }
        grant.extend(message(4, service));
        let account = uid_feature(&peer.creds.uid, &random()?);
        grant.extend(message(5, &account));
        grant.extend(message(6, &sealed));
        let packet = codec::logical(remote, full, &inner(5, 6, &grant), None)?;
        peer.offer_proofs.consume_sync(proof_digest);
        link.send(&packet)?;
        self.full = full;
        self.remote = remote;
        self.phase = Phase::Accept {
            service: service.to_owned(),
            channel,
        };
        self.note_progress();
        Ok(true)
    }

    fn port(&mut self, data: &[u8], peer: &Peer<'_>, link: &mut Transport) -> Result<bool> {
        // Port frames share a fixed slot. A late reply can belong to a previous
        // channel. Only authenticated frames for this SDK client may fail it.
        let (key, kind, id) = match &self.phase {
            Phase::Port { channel, id, .. } => (&channel[..], 3, *id),
            Phase::Bound { channel, id, .. } => (&channel[..], 2, *id),
            _ => return Ok(false),
        };
        let Ok(plain) = open(key, data) else {
            return Ok(false);
        };
        let Ok(control) = codec::port_message(&plain, kind) else {
            self.wait_hint = Some("unexpected_port_frame");
            return Ok(false);
        };
        if number(control, 1).ok() != Some(id.into()) {
            return Ok(false);
        }
        let mut local = link.local_addr()?;
        local.set_port(0);
        let media = match &mut self.phase {
            Phase::Port { transfer, hint, .. } => {
                let server = u32::try_from(number(control, 2)?)?;
                let port = u16::try_from(number(control, 3)?)?;
                ensure!(server != 0 && port != 0, "missing SDK endpoint");
                let mut address = peer.address;
                address.set_port(port);
                // A later authenticated reply takes precedence. If it agrees,
                // keep the in-flight KCP state rather than sending a second query.
                if let Some(PortHint::Trying {
                    address: target,
                    server: sdk,
                    media,
                }) = hint.take()
                    && target == address
                    && sdk == server
                {
                    self.phase = Phase::Media(media);
                    self.note_progress();
                    return Ok(true);
                }
                Media::connect(local, address, server, transfer.clone())?
            }
            Phase::Bound {
                id,
                transfer,
                user,
                channel,
            } => {
                // Ignore port requests whose field 3 names another logical route
                // (accepting both uint32 and sign-extended protobuf int32 encodings).
                let control_fields = codec::checked_fields(control)?;
                if control_fields.iter().any(|field| {
                    matches!(field, wire::Field::Integer(3, _) | wire::Field::Bytes(3, _))
                }) && !number(control, 3).is_ok_and(|value| matches_full(value, self.full))
                {
                    return Ok(false);
                }
                ensure!(
                    number(control, 2)? == 1
                        && bool::from(
                            transfer[..].ct_eq(nested(control, &[4])?)
                                & user[..].ct_eq(nested(control, &[5])?)
                        ),
                    Failure("binding_mismatch")
                );
                let (mut media, port) = Media::listen(local, peer.address.ip(), transfer.clone())?;
                let reply = [
                    integer(1, (*id).into()),
                    integer(2, 1),
                    integer(3, port.into()),
                    integer(5, 1),
                ]
                .concat();
                let plain = codec::control(self.remote, 3, &reply, None)?;
                match self.stream {
                    Some(_) => link.send(&plain)?,
                    None => {
                        let authenticated =
                            codec::control(self.remote, 3, &reply, Some(&**channel))?;
                        link.send(&authenticated)?;
                        media.schedule_legacy_reply(plain);
                    }
                }
                media
            }
            _ => return Ok(false),
        };
        self.phase = Phase::Media(Box::new(media));
        self.note_progress();
        Ok(true)
    }

    fn poll(
        &mut self,
        link: &mut Transport,
        sync: &mut ClipboardSync,
    ) -> Result<(bool, Option<SessionEvent>)> {
        let now = Instant::now();
        if let Some(event) = self.timeout_event(now) {
            return Ok((true, Some(event)));
        }
        if let Phase::Port {
            transfer,
            hint: candidate,
            ..
        } = &mut self.phase
            && let Some(hint) = candidate.as_mut()
        {
            if let PortHint::Waiting {
                after,
                address,
                server,
            } = *hint
                && now >= after
            {
                let mut local = link.local_addr()?;
                local.set_port(0);
                *hint = match Media::connect(local, address, server, transfer.clone()) {
                    Ok(media) => PortHint::Trying {
                        address,
                        server,
                        media: Box::new(media),
                    },
                    Err(_) => PortHint::Failed {
                        stage: "media_association",
                        reason: "candidate_unreachable",
                    },
                };
            }
            if let PortHint::Trying { media, .. } = hint {
                let stage = media.stage(self.stream.is_some(), &self.direction);
                // No clipboard reader is available on this receive-only path.
                // Neither an unsealed grant nor association extends the timeout.
                let stream = self.stream.as_mut().map(|stream| (stream, &*sync));
                match media.poll(self.query, &self.direction, stream, |_| Ok(None)) {
                    Ok(Progress::Received(text)) => {
                        self.phase = Phase::Writing(text);
                        self.note_progress();
                    }
                    // A valid, authenticated metadata record confirms the route.
                    // The initial association alone cannot select a candidate.
                    Ok(Progress::Waiting)
                        if self
                            .stream
                            .as_ref()
                            .is_some_and(file_stream::Stream::metadata_accepted) =>
                    {
                        let Some(PortHint::Trying { media, .. }) = candidate.take() else {
                            unreachable!()
                        };
                        self.phase = Phase::Media(media);
                        self.note_progress();
                    }
                    Ok(Progress::Waiting) => {}
                    Ok(_) => bail!("unexpected candidate direction"),
                    Err(err) => {
                        let reason = err
                            .downcast_ref::<Failure>()
                            .map_or("candidate_unreachable", |f| f.0);
                        *hint = PortHint::Failed { stage, reason };
                    }
                }
            }
        }
        match &mut self.phase {
            Phase::Port {
                id,
                transfer,
                channel,
                retry,
                remaining,
                ..
            } if *remaining > 0 && now >= *retry => {
                link.send(&port_request(
                    *id,
                    self.full,
                    &**transfer,
                    &**channel,
                    self.remote,
                )?)?;
                *remaining -= 1;
                *retry = now + Duration::from_secs(4);
            }
            Phase::Media(media) => {
                let (progressed, progress) = {
                    let progress = media.poll(
                        self.query,
                        &self.direction,
                        self.stream.as_mut().map(|stream| (stream, &*sync)),
                        |digest| sync.read_offer(digest),
                    )?;
                    media.retry_legacy_reply(link, now)?;
                    (media.took_progress(), progress)
                };
                if progressed {
                    self.note_progress();
                }
                match progress {
                    Progress::File(file) => {
                        self.stream = None;
                        let bytes = file.size;
                        self.phase = Phase::WritingFile(Box::new(FileWrite {
                            file: Some(file),
                            task: None,
                            bytes,
                        }));
                    }
                    Progress::Image(image, bytes) => {
                        self.stream = None;
                        self.phase = Phase::WritingImage {
                            image,
                            bytes,
                            task: None,
                        };
                    }
                    Progress::InboxFull => {
                        self.stream = None;
                        return Ok((true, Some(SessionEvent::ClipboardInboxFull)));
                    }
                    Progress::Received(text) => self.phase = Phase::Writing(text),
                    Progress::Sent(bytes) => {
                        let Direction::Offer(digest) = self.direction else {
                            bail!("unexpected clipboard direction")
                        };
                        sync.sent(digest);
                        if let Some(stream) = &self.stream {
                            if stream.is_file() {
                                return Ok((true, Some(SessionEvent::ClipboardFileSent { bytes })));
                            }
                            return Ok((true, Some(SessionEvent::ClipboardImageSent { bytes })));
                        }
                        return Ok((false, Some(SessionEvent::ClipboardSent { bytes })));
                    }
                    Progress::Done => {
                        let skipped = self.is_pending_text().then(|| {
                            SessionEvent::ClipboardCancelled(self.issue("source_changed"))
                        });
                        return Ok((true, skipped));
                    }
                    Progress::Waiting => {}
                }
            }
            _ => {}
        }
        if let Phase::WritingFile(state) = &mut self.phase {
            let Direction::Fetch(stamp) = self.direction else {
                bail!("unexpected file direction")
            };
            if state.task.is_none() {
                let file = state.file.take().expect("file present before task");
                state.task = Some(sync.start_receive_file(file, stamp)?);
            }
            if let Some(result) = state.task.as_mut().expect("task present").poll() {
                state.task = None;
                let (mut file, result) = result?;
                match result {
                    Ok(written) => {
                        sync.finish_receive_file(&mut file, written);
                        return Ok((
                            true,
                            written.then_some(SessionEvent::ClipboardFileReceived {
                                bytes: state.bytes,
                            }),
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        state.file = Some(file);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if let Phase::WritingImage { image, bytes, task } = &mut self.phase {
            let Direction::Fetch(stamp) = self.direction else {
                bail!("unexpected image direction")
            };
            if task.is_none() {
                *task = Some(sync.start_receive_image(image.clone(), stamp)?);
            }
            if let Some(result) = task.as_mut().expect("task present").poll() {
                *task = None;
                match result {
                    Ok(written) => {
                        sync.finish_receive_image(image.digest(), written);
                        return Ok((
                            true,
                            written
                                .then_some(SessionEvent::ClipboardImageReceived { bytes: *bytes }),
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if let Phase::Writing(text) = &self.phase {
            let Direction::Fetch(stamp) = self.direction else {
                bail!("unexpected clipboard direction")
            };
            if text.len() > sync.text_limit() {
                return Ok((true, Some(SessionEvent::ClipboardUnsupported)));
            }
            // Recheck the original snapshot even after a transient failure.
            match sync.receive_if_current(text, Some(stamp)) {
                Ok(written) => {
                    return Ok((
                        true,
                        Some(if written {
                            SessionEvent::ClipboardReceived { bytes: text.len() }
                        } else {
                            SessionEvent::ClipboardCancelled(self.issue("stale_or_duplicate"))
                        }),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok((false, None))
    }
}

pub(super) enum Dispatch {
    Ignored,
    Accepted,
    Rejected(Option<SessionEvent>),
}

/// A candidate Sync is not yet a member of the transfer. Reject only that
/// frame; a valid request can still arrive during the original offer window.
/// After authentication, channel errors and local failures remain terminal.
pub(super) fn dispatch(
    active: &mut Option<Transfer>,
    kind: u8,
    body: &[u8],
    peer: &mut Peer<'_>,
    link: &mut Transport,
) -> Dispatch {
    let Some(job) = active.as_mut() else {
        return Dispatch::Ignored;
    };
    match job.handle(kind, body, peer, link) {
        Ok(true) => Dispatch::Accepted,
        Ok(false) => Dispatch::Ignored,
        Err(err) => {
            if matches!(job.phase, Phase::Offered)
                && let Some(rejection) = err.downcast_ref::<offer::Rejected>()
            {
                // Keep just the first sanitized reason per offer. A successful Sync
                // clears the hint via note_progress(). Rejections never renew a timer.
                if job.wait_hint.is_some() {
                    return Dispatch::Rejected(None);
                }
                let reason = rejection.label();
                job.wait_hint = Some(reason);
                return Dispatch::Rejected(Some(SessionEvent::ClipboardRequestRejected(
                    job.issue(reason),
                )));
            }
            let failed = job.failure(&err);
            cancel(active, link);
            Dispatch::Rejected(Some(failed))
        }
    }
}

pub(super) fn cancel(active: &mut Option<Transfer>, link: &mut Transport) {
    if let Some(job) = active.take() {
        job.close(link);
    }
}

pub(super) fn tick(
    active: &mut Option<Transfer>,
    link: &mut Transport,
    sync: &mut ClipboardSync,
    emit: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(job) = active {
        let (done, event) = job
            .poll(link, sync)
            .unwrap_or_else(|err| (true, Some(job.failure(&err))));
        if done {
            cancel(active, link);
        }
        if let Some(event) = event {
            emit(event)?;
        }
    }
    Ok(())
}
