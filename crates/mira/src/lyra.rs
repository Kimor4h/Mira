//! Authenticated Lyra connection with optional inline and on-demand clipboard sync.
pub(crate) mod clipboard;
pub mod daemon;
mod handshake;
mod keepalive;
mod networking;
#[cfg(test)]
pub(crate) mod tests;
mod transfer;
pub(crate) use transfer::gateway::lan_gateway;
mod transport;
mod wire;

use crate::{
    account::cert::Credentials,
    clipboard::{ClipboardSync, Outgoing},
    random,
};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use anyhow::{Context, Result, bail, ensure};
use handshake::{client_hello, frame, nested, number, server_suites, sync_auth};
use p256::{
    PublicKey, SecretKey,
    ecdsa::{
        Signature, VerifyingKey,
        signature::{Signer, Verifier},
    },
    elliptic_curve::sec1::ToSec1Point,
};
use serde::Serialize;
use sha2::Sha256;
use std::{
    io,
    net::UdpSocket,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use transport::Transport;
use wire::{integer, message};
use zeroize::Zeroizing;

const SALT: [u8; 32] = [
    0x32, 0x9b, 0xfc, 0x53, 0x39, 0x36, 0x55, 0xd7, 0x5a, 0xb0, 0x83, 0x98, 0xca, 0x91, 0x91, 0xef,
    0xfa, 0xa3, 0x37, 0xf2, 0xe0, 0xbe, 0xb5, 0x73, 0xb1, 0xf9, 0xa3, 0xd0, 0x15, 0x57, 0x64, 0x80,
];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn seal(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let cipher = session_cipher(key)?;
    let nonce = random::<12>()?;
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), data)
        .map_err(|_| anyhow::anyhow!("消息加密失败"))?;
    Ok([nonce.as_slice(), &encrypted].concat())
}
fn session_cipher(key: &[u8]) -> Result<Aes256Gcm> {
    Aes256Gcm::new_from_slice(key).map_err(|_| anyhow::anyhow!("会话密钥长度异常"))
}
fn open(key: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, authenticated) = data
        .split_first_chunk::<12>()
        .filter(|(_, tail)| tail.len() >= 16)
        .context("加密消息不完整")?;
    let plain = session_cipher(key)?
        .decrypt(Nonce::from_slice(nonce), authenticated)
        .map_err(|_| anyhow::anyhow!("消息认证失败"))?;
    Ok(Zeroizing::new(plain))
}

fn logical_frame(
    source: u64,
    destination: Option<u64>,
    connection: u64,
    payload: &[u8],
    key: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let mut route = integer(1, source);
    if let Some(destination) = destination {
        route.extend(integer(2, destination));
    }
    route.extend(integer(3, connection));
    let encrypted;
    let content = match key {
        None => payload,
        Some(secret) => {
            encrypted = seal(secret, payload)?;
            route.extend(integer(4, 1));
            encrypted.as_slice()
        }
    };
    route.extend(message(5, content));
    let envelope = message(1, &route);
    frame(17, &message(2, &envelope))
}
fn reply(logical: &[u8], inner: &[u8], key: Option<&[u8]>) -> Result<Vec<u8>> {
    logical_frame(
        number(logical, 2)?,
        Some(number(logical, 1)?),
        number(logical, 3)?,
        inner,
        key,
    )
}

struct Pending {
    key: Zeroizing<[u8; 32]>,
    proof: Zeroizing<Vec<u8>>,
}
impl Pending {
    fn confirm(&self, data: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        let received = open(&*self.key, data)?;
        ensure!(
            bool::from(received.as_slice().ct_eq(&self.proof)),
            "设备会话密钥确认失败"
        );
        Ok(self.key.clone())
    }
}

fn verify_peer_proof(
    creds: &Credentials,
    kind: crate::discovery::PeerKind,
    proof: &[u8],
    remote: &[u8],
    local: &[u8],
) -> Result<VerifyingKey> {
    let signer = creds.peer_key(nested(proof, &[1])?, kind)?;
    let signed = Signature::from_der(nested(proof, &[2])?)?;
    signer
        .verify(&[remote, local].concat(), &signed)
        .map_err(|_| anyhow::anyhow!("设备临时公钥签名无效"))?;
    Ok(signer)
}
fn local_proof(creds: &Credentials, local: &[u8], remote: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
    let signature: Signature = creds.signer.try_sign(&[local, remote].concat())?;
    let evidence = [
        message(1, &creds.leaf),
        message(2, signature.to_der().as_bytes()),
    ]
    .concat();
    let sealed = message(1, &seal(secret, &evidence)?);
    let proof = handshake::tagged(3, 4, &sealed);
    let exchange = [integer(1, 2), integer(2, 4), message(6, &proof)].concat();
    Ok(handshake::tagged(6, 7, &handshake::tagged(1, 2, &exchange)))
}
fn respond(
    creds: &Credentials,
    kind: crate::discovery::PeerKind,
    local: &SecretKey,
    client_random: &[u8; 32],
    notify: &[u8],
) -> Result<(Vec<u8>, Pending, VerifyingKey)> {
    let suite = server_suites(notify)?;
    let server = nested(suite, &[5, 2])?;
    let client = local.public_key().to_sec1_point(false);
    let peer =
        PublicKey::from_sec1_bytes(server).map_err(|_| anyhow::anyhow!("设备临时公钥无效"))?;
    let shared = p256::ecdh::diffie_hellman(local.to_nonzero_scalar(), peer.as_affine());
    let secret = shared.raw_secret_bytes().as_slice();
    let proof = open(secret, nested(notify, &[2])?)?;
    let verified = verify_peer_proof(creds, kind, &proof, server, client.as_bytes())?;
    let response = local_proof(creds, client.as_bytes(), server, secret)?;
    let mut pending = Pending {
        key: Zeroizing::new([0; 32]),
        proof: Zeroizing::new([secret, server].concat()),
    };
    let transcript = [client_random.as_slice(), nested(suite, &[2])?].concat();
    let derivation = hkdf::Hkdf::<Sha256>::new(Some(&SALT), secret);
    derivation
        .expand(&transcript, pending.key.as_mut())
        .map_err(|_| anyhow::anyhow!("无法生成会话密钥"))?;
    Ok((response, pending, verified))
}

pub(super) fn encrypted_payload(key: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    let mut body = vec![1, 1];
    body.extend(seal(key, payload)?);
    frame(0x29, &body)
}

fn connection_request() -> Vec<u8> {
    let body = [
        message(2, b"00150323"),
        integer(4, 16),
        integer(5, 10000),
        integer(6, 256),
        integer(7, 1),
    ]
    .concat();
    [integer(1, 1), message(2, &body)].concat()
}

#[derive(Serialize)]
pub struct ConnectionReport {
    /// Both device certificates and the peer's ephemeral-key signature were verified.
    pub authenticated: bool,
    /// The device accepted the encrypted logical connection.
    pub logical_accepted: bool,
    /// Heartbeats acknowledged after the logical connection was accepted.
    pub heartbeats: u32,
}

const HANDSHAKING: u8 = 0;
const AUTHENTICATED: u8 = 1;
const CANCELLED: u8 = 2;
const STOPPED: u8 = 3;

pub(crate) struct HandshakeGate {
    phase: std::sync::atomic::AtomicU8,
    stop: std::sync::atomic::AtomicBool,
    send_lock: std::sync::Mutex<()>,
}

impl Default for HandshakeGate {
    fn default() -> Self {
        Self::new()
    }
}

impl HandshakeGate {
    pub(crate) fn new() -> Self {
        Self {
            phase: std::sync::atomic::AtomicU8::new(HANDSHAKING),
            stop: std::sync::atomic::AtomicBool::new(false),
            send_lock: std::sync::Mutex::new(()),
        }
    }

    pub(crate) fn stop_flag(&self) -> &std::sync::atomic::AtomicBool {
        &self.stop
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn try_authenticate(&self) -> bool {
        self.try_authenticate_with(|| false, || Ok::<(), ()>(()))
            .unwrap_or(false)
    }

    pub(crate) fn try_authenticate_with<E>(
        &self,
        stopped: impl FnOnce() -> bool,
        send: impl FnOnce() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.phase.load(std::sync::atomic::Ordering::Acquire) != HANDSHAKING || stopped() {
            return Ok(false);
        }
        send()?;
        self.phase
            .store(AUTHENTICATED, std::sync::atomic::Ordering::Release);
        Ok(true)
    }

    pub(crate) fn try_cancel_handshake(&self) -> bool {
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self
            .phase
            .compare_exchange(
                HANDSHAKING,
                CANCELLED,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            true
        } else {
            false
        }
    }

    pub(crate) fn stop(&self) {
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.phase
            .store(STOPPED, std::sync::atomic::Ordering::Release);
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn send_if_active<T>(
        &self,
        stopped: impl FnOnce() -> bool,
        send: impl FnOnce() -> T,
    ) -> Option<T> {
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.phase.load(std::sync::atomic::Ordering::Acquire) != HANDSHAKING || stopped() {
            return None;
        }
        Some(send())
    }
}

#[derive(Default)]
pub(crate) struct ProbeClaim {
    claimed: std::sync::atomic::AtomicBool,
    decision: std::sync::Mutex<ProbeDecision>,
}

#[derive(Default)]
struct ProbeDecision {
    winner: Option<u64>,
    aborted: bool,
}

impl ProbeClaim {
    pub(crate) fn is_claimed(&self) -> bool {
        self.claimed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn is_winner(&self, generation: u64) -> bool {
        self.decision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .winner
            == Some(generation)
    }

    #[cfg(test)]
    pub(crate) fn try_claim(&self, generation: u64, gate: &HandshakeGate) -> bool {
        self.try_claim_with(generation, gate, || false, || Ok::<(), ()>(()))
            .unwrap_or(false)
    }

    pub(crate) fn try_claim_with<E>(
        &self,
        generation: u64,
        gate: &HandshakeGate,
        stopped: impl FnOnce() -> bool,
        send: impl FnOnce() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        let mut decision = self.decision.lock().unwrap_or_else(|e| e.into_inner());
        if decision.winner.is_some() || decision.aborted {
            return Ok(false);
        }
        if !gate.try_authenticate_with(stopped, send)? {
            return Ok(false);
        }
        decision.winner = Some(generation);
        self.claimed
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(true)
    }

    pub(crate) fn abort(&self) {
        let mut decision = self.decision.lock().unwrap_or_else(|e| e.into_inner());
        decision.aborted = true;
        self.claimed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn winner(&self) -> Option<u64> {
        self.decision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .winner
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Lifetime<'a> {
    Probe(Duration),
    AutoProbe {
        claim: &'a ProbeClaim,
        gate: &'a HandshakeGate,
        generation: u64,
        until: Instant,
        hold: Duration,
    },
    Persistent {
        recovery: Option<crate::service::recovery::Lease>,
        named_peer: Option<&'a std::sync::OnceLock<VerifyingKey>>,
        trace: crate::service::standby::Trace<'a>,
        stop: &'a std::sync::atomic::AtomicBool,
        gate: Option<&'a HandshakeGate>,
        until: Option<Instant>,
        idle: Duration,
    },
}

impl Lifetime<'_> {
    fn bind_named_peer(&self, verified: &VerifyingKey) -> Result<()> {
        if let Self::Persistent {
            named_peer: Some(pin),
            ..
        } = self
        {
            ensure!(
                pin.get_or_init(|| *verified) == verified,
                "同名设备身份已变化，请核对后重启连接"
            );
        }
        Ok(())
    }

    fn stopped(&self, connected: bool, now: Instant) -> bool {
        match self {
            Self::Probe(_) => false,
            Self::AutoProbe {
                claim, gate, until, ..
            } => gate.is_stopped() || (!connected && (now >= *until || claim.is_claimed())),
            Self::Persistent { stop, until, .. } => {
                stop.load(std::sync::atomic::Ordering::Acquire)
                    || until.is_some_and(|end| now >= end)
            }
        }
    }

    fn send_handshake<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        match self {
            Self::AutoProbe { gate, .. }
            | Self::Persistent {
                gate: Some(gate), ..
            } => gate.send_if_active(|| self.stopped(false, Instant::now()), send),
            Self::Probe(_) | Self::Persistent { gate: None, .. } => {
                (!self.stopped(false, Instant::now())).then(send)
            }
        }
    }

    fn commit_connected_with<E>(
        &self,
        send: impl FnOnce() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        match self {
            Self::Probe(_) => {
                send()?;
                Ok(true)
            }
            Self::AutoProbe {
                claim,
                gate,
                generation,
                ..
            } => claim.try_claim_with(
                *generation,
                gate,
                || self.stopped(false, Instant::now()),
                send,
            ),
            Self::Persistent {
                gate: Some(gate), ..
            } => gate.try_authenticate_with(|| self.stopped(false, Instant::now()), send),
            Self::Persistent { gate: None, .. } => {
                if self.stopped(false, Instant::now()) {
                    return Ok(false);
                }
                send()?;
                Ok(true)
            }
        }
    }

    fn limit(&self, deadline: Instant) -> Instant {
        match self {
            Self::Persistent {
                until: Some(end), ..
            }
            | Self::AutoProbe { until: end, .. } => deadline.min(*end),
            _ => deadline,
        }
    }

    pub(crate) fn connected_deadline(&self, now: Instant) -> Instant {
        match self {
            Self::Probe(hold) | Self::AutoProbe { hold, .. } => now + *hold,
            Self::Persistent { idle, .. } => self.limit(now + *idle),
        }
    }
}

/// Only locally defined labels may reach logs. Never include raw errors,
/// channel IDs, addresses, filenames, clipboard bytes or peer-supplied strings.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardIssue {
    pub direction: &'static str,
    pub stage: &'static str,
    pub reason: &'static str,
}

pub(crate) enum SessionEvent {
    Connected,
    ClipboardInboxFull,
    ClipboardFileOffered,
    ClipboardFileFetching,
    ClipboardFileSent { bytes: usize },
    ClipboardFileReceived { bytes: usize },
    ClipboardImageOffered,
    ClipboardImageFetching,
    ClipboardImageSent { bytes: usize },
    ClipboardImageReceived { bytes: usize },
    ClipboardOffered { bytes: usize },
    ClipboardFetching,
    ClipboardExpired,
    ClipboardSent { bytes: usize },
    ClipboardReceived { bytes: usize },
    ClipboardUnsupported,
    ClipboardRequestRejected(ClipboardIssue),
    ClipboardFailed(ClipboardIssue),
    ClipboardCancelled(ClipboardIssue),
}

fn local_failure(stage: &'static str) -> SessionEvent {
    SessionEvent::ClipboardFailed(ClipboardIssue {
        direction: "local",
        stage,
        reason: "unavailable",
    })
}

// Malformed or unsupported networking messages are ignored rather than
// disconnecting the authenticated session; UDP source addresses are spoofable.
fn decode_networking(kind: u8, body: &[u8], key: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    match (kind, body) {
        (0x29, [1, 1, ciphertext @ ..]) | (0x21, [1, ciphertext @ ..]) => {
            open(key, ciphertext).ok()
        }
        _ => None,
    }
}

fn apply_outgoing(
    sync: &mut ClipboardSync,
    outgoing: Option<Outgoing>,
    transfer: &mut Option<transfer::Transfer>,
    pending_file: &mut Option<FileCheck>,
    transport: &mut Transport,
    key: &[u8],
    on_event: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> Result<()> {
    if matches!(
        outgoing,
        Some(
            Outgoing::Cleared
                | Outgoing::File { .. }
                | Outgoing::Image { .. }
                | Outgoing::Send { .. }
                | Outgoing::Unsupported
        )
    ) {
        *pending_file = None;
        if let Some(job) = transfer.as_ref()
            && job.is_pending_text()
        {
            on_event(SessionEvent::ClipboardCancelled(job.issue("local_change")))?;
        }
        transfer::cancel(transfer, transport);
    }
    match outgoing {
        Some(Outgoing::File {
            name,
            digest,
            sequence,
        }) => {
            let Some(payload) = clipboard::file_payload(sequence, &name) else {
                return Ok(());
            };
            transport.send(&encrypted_payload(key, &payload)?)?;
            *transfer = Some(transfer::Transfer::offer_file(sequence, digest, name));
            on_event(SessionEvent::ClipboardFileOffered)?;
        }
        Some(Outgoing::Image { digest, sequence }) => {
            let name = format!("Clipboard-{:016x}.png", u64::from_be_bytes(random()?)).into_bytes();
            let payload = clipboard::image_payload(sequence, &name);
            transport.send(&encrypted_payload(key, &payload)?)?;
            *transfer = Some(transfer::Transfer::offer_image(sequence, digest, name));
            on_event(SessionEvent::ClipboardImageOffered)?;
        }
        Some(Outgoing::Send { text, sequence }) => {
            if sync.long_text() && text.len() > crate::clipboard_data::MAX_INLINE_TEXT {
                let payload = clipboard::offer_payload(sequence, text.len());
                transport.send(&encrypted_payload(key, &payload)?)?;
                *transfer = Some(transfer::Transfer::offer(sequence, &text));
                on_event(SessionEvent::ClipboardOffered { bytes: text.len() })?;
            } else if let Some(payload) = clipboard::text_payload(&text, sequence) {
                transport.send(&encrypted_payload(key, &payload)?)?;
                sync.sent(crate::clipboard_data::hash_text(&text));
                on_event(SessionEvent::ClipboardSent { bytes: text.len() })?;
            } else {
                on_event(SessionEvent::ClipboardUnsupported)?;
            }
        }
        Some(Outgoing::Cleared) => {}
        Some(Outgoing::Unsupported) => on_event(SessionEvent::ClipboardUnsupported)?,
        Some(Outgoing::Unavailable) => on_event(local_failure("clipboard_read"))?,
        None => {}
    }
    Ok(())
}

#[cfg(test)]
fn flush_clipboard(
    sync: &mut ClipboardSync,
    transfer: &mut Option<transfer::Transfer>,
    transport: &mut Transport,
    key: &[u8],
    on_event: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> Result<()> {
    let outgoing = sync.poll_for_send()?;
    apply_outgoing(
        sync, outgoing, transfer, &mut None, transport, key, on_event,
    )
}

fn flush_clipboard_async(
    sync: &mut ClipboardSync,
    transfer: &mut Option<transfer::Transfer>,
    pending_file: &mut Option<FileCheck>,
    transport: &mut Transport,
    key: &[u8],
    on_event: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> Result<()> {
    let Some(outgoing) = sync.poll_for_send_async()? else {
        return Ok(());
    };
    apply_outgoing(
        sync,
        outgoing,
        transfer,
        pending_file,
        transport,
        key,
        on_event,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LogicalChannel {
    remote: u64,
    local: u64,
    full: u64,
}

impl LogicalChannel {
    fn from_logical(logical: &[u8]) -> Result<Self> {
        Ok(Self {
            remote: number(logical, 1)?,
            local: number(logical, 2)?,
            full: number(logical, 3)?,
        })
    }

    fn matches(self, logical: &[u8]) -> bool {
        number(logical, 1).ok() == Some(self.remote)
            && number(logical, 2).ok() == Some(self.local)
            && number(logical, 3).ok() == Some(self.full)
    }
}

struct FileCheck {
    query: clipboard::Query,
    name: String,
    stamp: crate::clipboard::Stamp,
    pending: crate::clipboard::Pending<()>,
    deadline: Instant,
}

fn poll_pending_file(
    pending_file: &mut Option<FileCheck>,
    transfer: &mut Option<transfer::Transfer>,
    has_clipboard: bool,
    uid: &str,
    transport: &mut Transport,
    on_event: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> io::Result<()> {
    let Some(check) = pending_file.as_mut() else {
        return Ok(());
    };
    if Instant::now() >= check.deadline {
        *pending_file = None;
        return on_event(local_failure("inbox_preflight"));
    }
    let Some(result) = check.pending.poll() else {
        return Ok(());
    };
    let check = pending_file.take().expect("checked above");
    match result {
        Ok(()) => {
            if transfer.is_none() && has_clipboard {
                match transfer::Transfer::fetch_file(
                    check.query,
                    check.name,
                    check.stamp,
                    uid,
                    transport,
                ) {
                    Ok(job) => {
                        *transfer = Some(job);
                        on_event(SessionEvent::ClipboardFileFetching)?;
                    }
                    Err(_) => on_event(local_failure("file_start"))?,
                }
            }
        }
        Err(error) if crate::clipboard::is_inbox_full(&error) => {
            on_event(SessionEvent::ClipboardInboxFull)?;
        }
        Err(_) => on_event(local_failure("inbox_preflight"))?,
    }
    Ok(())
}

fn apply_incoming(
    event: clipboard::ClipboardEvent,
    sync: &mut ClipboardSync,
    uid: &str,
    transfer: &mut Option<transfer::Transfer>,
    pending_file: &mut Option<FileCheck>,
    transport: &mut Transport,
    on_event: &mut impl FnMut(SessionEvent) -> io::Result<()>,
) -> io::Result<()> {
    let image = matches!(event, clipboard::ClipboardEvent::Image(_));
    if (image && !sync.images())
        || (matches!(event, clipboard::ClipboardEvent::File(..)) && !sync.files())
    {
        on_event(SessionEvent::ClipboardUnsupported)?;
        return Ok(());
    }
    *pending_file = None;
    if let Some(job) = transfer.as_ref()
        && job.is_pending_text()
    {
        on_event(SessionEvent::ClipboardCancelled(job.issue("remote_change")))?;
    }
    transfer::cancel(transfer, transport);
    match event {
        clipboard::ClipboardEvent::File(query, name) => {
            let Ok(stamp) = sync.snapshot() else {
                on_event(local_failure("clipboard_snapshot"))?;
                return Ok(());
            };
            match sync.start_preflight_file() {
                Ok(pending) => {
                    *pending_file = Some(FileCheck {
                        query,
                        name,
                        stamp,
                        pending,
                        deadline: Instant::now() + Duration::from_secs(10),
                    });
                }
                Err(_) => on_event(local_failure("inbox_preflight"))?,
            }
        }
        // A combined offer can represent even a few bytes of plain text.
        // Apply the local byte limit once the requested body is available.
        clipboard::ClipboardEvent::Image(query) | clipboard::ClipboardEvent::Fetch(query) => {
            let Ok(stamp) = sync.snapshot() else {
                on_event(local_failure("clipboard_snapshot"))?;
                return Ok(());
            };
            let job = if image {
                transfer::Transfer::fetch_image(query, stamp, uid, transport)
            } else {
                transfer::Transfer::fetch(query, stamp, uid, transport)
            };
            match job {
                Ok(job) => {
                    *transfer = Some(job);
                    on_event(if image {
                        SessionEvent::ClipboardImageFetching
                    } else {
                        SessionEvent::ClipboardFetching
                    })?;
                }
                Err(_) => on_event(SessionEvent::ClipboardFailed(ClipboardIssue {
                    direction: "receive",
                    stage: "sync",
                    reason: "start_failed",
                }))?,
            }
        }
        clipboard::ClipboardEvent::Text(text) => match sync.receive_remote(&text) {
            Ok(true) => on_event(SessionEvent::ClipboardReceived { bytes: text.len() })?,
            Ok(false) => {}
            Err(_) => on_event(local_failure("clipboard_write"))?,
        },
        clipboard::ClipboardEvent::Unsupported => {
            on_event(SessionEvent::ClipboardUnsupported)?;
        }
    }
    Ok(())
}

pub(crate) fn exchange(
    creds: &Credentials,
    endpoint: crate::discovery::Endpoint,
    lifetime: Lifetime,
    clipboard: Option<&mut ClipboardSync>,
    on_event: impl FnMut(SessionEvent) -> io::Result<()>,
) -> Result<ConnectionReport> {
    exchange_with_checks(
        creds,
        endpoint,
        lifetime,
        clipboard,
        on_event,
        |grant| creds.still_authorized(grant),
        crate::service::recovery::Network::for_peer,
    )
}

fn exchange_with_checks(
    creds: &Credentials,
    endpoint: crate::discovery::Endpoint,
    lifetime: Lifetime,
    clipboard: Option<&mut ClipboardSync>,
    on_event: impl FnMut(SessionEvent) -> io::Result<()>,
    authorized: impl Fn(Option<[u8; 32]>) -> io::Result<bool>,
    network: impl Fn(std::net::SocketAddr) -> Option<crate::service::recovery::Network>,
) -> Result<ConnectionReport> {
    exchange_with_hooks(
        creds,
        endpoint,
        lifetime,
        clipboard,
        on_event,
        authorized,
        network,
        || {},
        |transport, packet| transport.send(packet),
    )
}

#[cfg(test)]
pub(crate) fn exchange_with_final_ack(
    creds: &Credentials,
    endpoint: crate::discovery::Endpoint,
    lifetime: Lifetime,
    send_final_ack: impl FnMut(&mut Transport, &[u8]) -> Result<()>,
) -> Result<ConnectionReport> {
    exchange_with_hooks(
        creds,
        endpoint,
        lifetime,
        None,
        |_| Ok(()),
        |grant| creds.still_authorized(grant),
        crate::service::recovery::Network::for_peer,
        || {},
        send_final_ack,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn exchange_with_hook(
    creds: &Credentials,
    endpoint: crate::discovery::Endpoint,
    lifetime: Lifetime,
    clipboard: Option<&mut ClipboardSync>,
    on_event: impl FnMut(SessionEvent) -> io::Result<()>,
    authorized: impl Fn(Option<[u8; 32]>) -> io::Result<bool>,
    network: impl Fn(std::net::SocketAddr) -> Option<crate::service::recovery::Network>,
    before_initial_send: impl FnMut(),
) -> Result<ConnectionReport> {
    exchange_with_hooks(
        creds,
        endpoint,
        lifetime,
        clipboard,
        on_event,
        authorized,
        network,
        before_initial_send,
        |transport, packet| transport.send(packet),
    )
}

#[allow(clippy::too_many_arguments)]
fn exchange_with_hooks(
    creds: &Credentials,
    endpoint: crate::discovery::Endpoint,
    lifetime: Lifetime,
    mut clipboard: Option<&mut ClipboardSync>,
    mut on_event: impl FnMut(SessionEvent) -> io::Result<()>,
    authorized: impl Fn(Option<[u8; 32]>) -> io::Result<bool>,
    network: impl Fn(std::net::SocketAddr) -> Option<crate::service::recovery::Network>,
    mut before_initial_send: impl FnMut(),
    mut send_final_ack: impl FnMut(&mut Transport, &[u8]) -> Result<()>,
) -> Result<ConnectionReport> {
    use crate::service::standby::Kind;
    let trace = match lifetime {
        Lifetime::Persistent { trace, .. } => trace,
        _ => Default::default(),
    };
    if lifetime.stopped(false, Instant::now()) {
        if matches!(
            lifetime,
            Lifetime::Persistent {
                recovery: Some(_),
                ..
            }
        ) {
            trace.log(Kind::RecoveryBlocked);
        }
        bail!("连接已取消");
    }
    let crate::discovery::Endpoint { addr, kind, .. } = endpoint;
    let socket = UdpSocket::bind(if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })?;
    socket.connect(addr)?;
    let check_recovery = |local| -> Result<()> {
        endpoint.validate_route(local)?;
        if let Lifetime::Persistent {
            recovery: Some(lease),
            named_peer,
            stop,
            until,
            ..
        } = lifetime
        {
            ensure!(
                named_peer.is_some_and(|pin| pin.get().is_some()),
                "重连缺少原身份证明"
            );
            ensure!(authorized(lease.sharing)?, "重连授权已变化");
            ensure!(
                !stop.load(std::sync::atomic::Ordering::Acquire)
                    && until.is_none_or(|end| Instant::now() < end),
                "重连已停止"
            );
            ensure!(
                lease.valid(network(addr), local),
                "重连网络已变化或地址已过期"
            );
        }
        Ok(())
    };
    check_recovery(socket.local_addr()?.ip()).inspect_err(|_| trace.log(Kind::RecoveryBlocked))?;
    if matches!(
        lifetime,
        Lifetime::Persistent {
            recovery: Some(_),
            ..
        }
    ) {
        trace.log(Kind::RecoveryDial);
    }
    let mut transport = Transport::new(socket)?;
    let local = SecretKey::from_slice(&*Zeroizing::new(random::<32>()?))?;
    let client_random = random()?;
    let hello = client_hello(
        local.public_key().to_sec1_point(false).as_bytes(),
        &client_random,
    );
    let nonce = u32::from_be_bytes(random()?);
    let auth = sync_auth(&creds.uid, &random()?, nonce, &hello);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let initial =
        wire::sync_request_with_auth(u32::from_be_bytes(creds.did), nonce, now, Some(&auth));
    if lifetime.stopped(false, Instant::now()) {
        bail!("连接已取消");
    }
    before_initial_send();
    let Some(sent) = lifetime.send_handshake(|| transport.send(&initial)) else {
        bail!("连接已取消");
    };
    sent?;
    let mut deadline = lifetime.limit(Instant::now() + HANDSHAKE_TIMEOUT);
    let mut identified = false;
    let mut peer_key = None;
    let mut transfer = None;
    let mut pending_file: Option<FileCheck> = None;
    let mut pending = None;
    let mut main_session: Option<Zeroizing<[u8; 32]>> = None;
    let mut fetch_keys = transfer::FetchKeys::default();
    let mut offer_proofs = transfer::OfferProofs::default();
    let mut main_channel: Option<LogicalChannel> = None;
    let mut connected = false;
    let mut keepalive: Option<keepalive::KeepAlive> = None;
    let mut heartbeats = 0u32;
    let mut last_poll = Instant::now();
    const POLL_INTERVAL: Duration = Duration::from_millis(250);
    while Instant::now() < deadline {
        if lifetime.stopped(connected, Instant::now()) {
            break;
        }
        if connected && let Some(ka) = &mut keepalive {
            let now = Instant::now();
            if ka.detect_clock_jump(now, SystemTime::now(), &mut deadline) {
                trace.log(Kind::ClockJump);
            }
            if now >= deadline {
                break;
            }
            if transport.can_send(keepalive::MAX_REQUEST_FRAME_LEN)
                && let Some(token) = ka.poll_probe(now, || Ok(u64::from_be_bytes(random()?)))?
            {
                transport.send(&keepalive::request_frame(nonce, token)?)?;
                trace.log(Kind::KeepAliveProbe);
            }
        }
        poll_pending_file(
            &mut pending_file,
            &mut transfer,
            clipboard.is_some(),
            &creds.uid,
            &mut transport,
            &mut on_event,
        )?;
        if connected
            && clipboard.is_some()
            && (last_poll.elapsed() >= POLL_INTERVAL
                || clipboard.as_ref().is_some_and(|sync| sync.poll_in_flight()))
            && let Some(key) = &main_session
        {
            flush_clipboard_async(
                clipboard.as_deref_mut().expect("checked above"),
                &mut transfer,
                &mut pending_file,
                &mut transport,
                &key[..],
                &mut on_event,
            )?;
            last_poll = Instant::now();
        }
        if transfer.is_some()
            && let Some(sync) = clipboard.as_deref_mut()
        {
            transfer::tick(&mut transfer, &mut transport, sync, &mut on_event)?;
        }
        let mut wait_until = if connected && clipboard.is_some() {
            deadline.min(last_poll + POLL_INTERVAL)
        } else {
            deadline
        };
        if transport.can_send(keepalive::MAX_REQUEST_FRAME_LEN)
            && let Some(due) = keepalive.as_ref().and_then(keepalive::KeepAlive::next_due)
        {
            wait_until = wait_until.min(due);
        }
        let tick_ms = if transfer
            .as_ref()
            .is_some_and(transfer::Transfer::media_active)
            || pending_file.is_some()
        {
            15
        } else {
            250
        };
        let wait_until = wait_until.min(Instant::now() + Duration::from_millis(tick_ms));
        let Some(packet) = transport.receive_with(
            wait_until,
            |link| {
                if connected {
                    link.flush()?;
                    Ok(true)
                } else {
                    match lifetime.send_handshake(|| link.flush()) {
                        Some(result) => {
                            result?;
                            Ok(true)
                        }
                        None => Ok(false),
                    }
                }
            },
            |socket, reply| {
                if connected {
                    socket.send(reply)?;
                    Ok(true)
                } else {
                    match lifetime.send_handshake(|| socket.send(reply)) {
                        Some(result) => {
                            result?;
                            Ok(true)
                        }
                        None => Ok(false),
                    }
                }
            },
        )?
        else {
            if Instant::now() >= deadline || lifetime.stopped(connected, Instant::now()) {
                break;
            }
            continue;
        };
        if packet.len() < 4
            || packet[1] != 4
            || usize::from(u16::from_be_bytes([packet[2], packet[3]])) != packet.len()
        {
            continue;
        }
        let body = &packet[4..];
        if !matches!(packet[0], 9 | 17 | 0x21 | 0x29) {
            continue;
        }
        if !connected && let Some(info) = wire::device_info(&packet) {
            ensure!(
                info.contains(&wire::Field::Integer(5, u64::from(kind.0)))
                    && info.iter().all(|f| match f {
                        wire::Field::Integer(5, value) => *value == u64::from(kind.0),
                        wire::Field::Bytes(5, _) => false,
                        _ => true,
                    }),
                "握手设备类型与广播不一致"
            );
            identified = true;
        }
        if connected
            && let Some(ka) = &mut keepalive
            && ka.detect_clock_jump(Instant::now(), SystemTime::now(), &mut deadline)
        {
            trace.log(Kind::ClockJump);
        }
        let mut peer_alive = false;
        let mut keepalive_acked = false;
        let mut incoming_clipboard = None;
        let mut route_transfer = false;
        if packet[0] == 9 {
            if let Some(beat) = keepalive::parse_request(body) {
                let physical = [integer(2, 5), message(7, beat)].concat();
                let reply_packet = frame(9, &message(2, &message(2, &physical)))?;
                if connected {
                    transport.send(&reply_packet)?;
                } else {
                    match lifetime.send_handshake(|| transport.send(&reply_packet)) {
                        Some(result) => result?,
                        None => break,
                    }
                }
                if connected {
                    heartbeats = heartbeats.saturating_add(1);
                    trace.log(Kind::Heartbeat);
                    peer_alive = true;
                }
            } else if connected
                && keepalive
                    .as_mut()
                    .is_some_and(|ka| ka.accept_response(body, Instant::now(), SystemTime::now()))
            {
                trace.log(Kind::KeepAliveAck);
                peer_alive = true;
                keepalive_acked = true;
            }
        } else if connected && packet[0] == 17 {
            if let Ok(logical) = nested(body, &[2, 1]) {
                if main_channel.is_some_and(|ch| ch.matches(logical)) {
                    if let Some(key) = &main_session
                        && number(logical, 4).ok() == Some(1)
                        && let Ok(ct) = nested(logical, &[5])
                        && let Ok(plain) = open(&**key, ct)
                        && wire::fields(&plain).is_some()
                        && number(&plain, 1).is_ok()
                    {
                        peer_alive = true;
                    }
                } else {
                    route_transfer = true;
                }
            }
        } else if connected && matches!(packet[0], 0x21 | 0x29) {
            if packet[0] == 0x29 && body.first().is_some_and(|&slot| slot > 1) {
                route_transfer = true;
            } else if let Some(key) = &main_session
                && let Some(plain) = decode_networking(packet[0], body, &key[..])
            {
                peer_alive = true;
                incoming_clipboard = clipboard::clipboard_event(&plain);
            }
        }
        let mut transfer_event = None;
        if route_transfer
            && transfer.is_some()
            && let (Some(verified_key), Some(key)) = (&peer_key, &main_session)
        {
            let mut peer = transfer::Peer {
                creds,
                kind,
                key: verified_key,
                main_session: key,
                fetch_keys: &mut fetch_keys,
                offer_proofs: &mut offer_proofs,
                address: addr,
            };
            match transfer::dispatch(&mut transfer, packet[0], body, &mut peer, &mut transport) {
                transfer::Dispatch::Accepted => peer_alive = true,
                transfer::Dispatch::Ignored => {}
                transfer::Dispatch::Rejected(event) => transfer_event = event,
            }
        }
        if connected && peer_alive && matches!(lifetime, Lifetime::Persistent { .. }) {
            let now = Instant::now();
            deadline = lifetime.connected_deadline(now);
            if !keepalive_acked && let Some(ka) = &mut keepalive {
                ka.on_peer_activity(now, SystemTime::now());
            }
            trace.log(Kind::Inbound);
        }
        if let Some(event) = transfer_event {
            on_event(event)?;
        }
        if connected && matches!(packet[0], 0x21 | 0x29) {
            if let (Some(sync), Some(event)) = (clipboard.as_deref_mut(), incoming_clipboard) {
                apply_incoming(
                    event,
                    sync,
                    &creds.uid,
                    &mut transfer,
                    &mut pending_file,
                    &mut transport,
                    &mut on_event,
                )?;
            }
            continue;
        }
        if connected || packet[0] != 17 {
            continue;
        }
        let Ok(logical) = nested(body, &[2, 1]) else {
            continue;
        };
        if let Some(key) = &main_session {
            if number(logical, 4).ok() != Some(1) {
                continue;
            }
            let plain = open(&**key, nested(logical, &[5])?)?;
            if number(&plain, 1)? != 2 {
                continue;
            }
            let status = nested(&plain, &[3])?;
            let fields = wire::fields(status).context("设备连接响应格式错误")?;
            ensure!(
                fields.iter().all(|f| match f {
                    wire::Field::Integer(1, v) => *v == 0,
                    wire::Field::Bytes(1, _) => false,
                    _ => true,
                }),
                "设备拒绝逻辑连接"
            );
            // Check again after the handshake, before accepting or opening sharing.
            check_recovery(transport.local_addr()?.ip())
                .inspect_err(|_| trace.log(Kind::RecoveryBlocked))?;
            lifetime
                .bind_named_peer(peer_key.as_ref().context("缺少设备身份证明")?)
                .inspect_err(|_| trace.log(Kind::AuthFailed))?;
            let channel = LogicalChannel::from_logical(logical)?;
            let ack = [integer(1, 3), message(4, &[])].concat();
            let ack_packet = reply(logical, &ack, Some(&**key))?;
            if !lifetime.commit_connected_with(|| send_final_ack(&mut transport, &ack_packet))? {
                break;
            }
            main_channel = (channel.full != 0).then_some(channel);
            if let Some(sync) = clipboard.as_deref_mut() {
                sync.begin_session()?;
                transport.send(&networking::probe(creds, &key[..], sync.long_text())?)?;
            }
            connected = true;
            let now = Instant::now();
            deadline = lifetime.connected_deadline(now);
            if let Lifetime::Persistent { idle, .. } = lifetime {
                keepalive = Some(keepalive::KeepAlive::new(idle, now, SystemTime::now()));
            }
            last_poll = now;
            on_event(SessionEvent::Connected)?;
        } else if let Ok(notify) = nested(logical, &[5, 7, 2, 6, 3]) {
            ensure!(
                identified && pending.is_none(),
                "设备信息缺失或握手顺序异常"
            );
            let (inner, proof, verified) = respond(creds, kind, &local, &client_random, notify)
                .inspect_err(|_| trace.log(Kind::AuthFailed))?;
            peer_key = Some(verified);
            let reply_packet = reply(logical, &inner, None)?;
            match lifetime.send_handshake(|| transport.send(&reply_packet)) {
                Some(result) => result?,
                None => break,
            }
            pending = Some(proof);
        } else if let Ok(finish) = nested(logical, &[5, 7, 2, 6, 5, 1]) {
            let key = pending
                .take()
                .context("缺少设备身份证明")?
                .confirm(finish)
                .inspect_err(|_| trace.log(Kind::AuthFailed))?;
            let request_packet = reply(logical, &connection_request(), Some(&*key))?;
            match lifetime.send_handshake(|| transport.send(&request_packet)) {
                Some(result) => result?,
                None => break,
            }
            main_session = Some(key);
        }
    }
    if !connected {
        if let Lifetime::Persistent { stop, until, .. } = lifetime
            && !stop.load(std::sync::atomic::Ordering::Acquire)
            && until.is_none_or(|end| Instant::now() < end)
        {
            trace.log(Kind::HandshakeTimeout);
        }
        if main_session.is_some() {
            bail!("双向认证成功，等待加密连接确认超时");
        }
        if pending.is_some() {
            bail!("设备证书已验证，等待设备确认会话密钥超时");
        }
        if identified {
            bail!("已收到设备信息，等待设备证书超时");
        }
        bail!("设备未响应 Lyra 握手");
    }
    Ok(ConnectionReport {
        authenticated: true,
        logical_accepted: true,
        heartbeats,
    })
}

/// Authenticate one named LAN device. For automatic selection use
/// `connect_target` with `ConnectionTarget::Auto`.
pub fn connect(name: &str, search: Duration, hold: Duration) -> io::Result<ConnectionReport> {
    connect_target(name.into(), search, hold)
}

pub fn connect_target(
    target: crate::service::ConnectionTarget<'_>,
    search: Duration,
    hold: Duration,
) -> io::Result<ConnectionReport> {
    if matches!(target, crate::service::ConnectionTarget::Named(name) if name.trim().is_empty()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "设备广播名称不能为空",
        ));
    }
    let creds = Credentials::ensure()?;
    let crate::service::ConnectionTarget::Named(name) = target else {
        return crate::service::probe(&creds, search, hold);
    };
    let addr = crate::find_peer(name, search)?.ok_or_else(|| {
        io::Error::other("未发现指定的局域网设备，请解锁后打开设备互联并核对广播名称")
    })?;
    exchange(&creds, addr, Lifetime::Probe(hold), None, |_| Ok(()))
        .inspect_err(|_| crate::diagnostics::Fault::Exchange.error())
        .map_err(io::Error::other)
}
