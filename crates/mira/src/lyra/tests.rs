use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use p256::ecdsa::{SigningKey, VerifyingKey};
use sha2::Digest;
use std::{net::UdpSocket, sync::mpsc, thread};
use x509_cert::{
    Certificate,
    builder::{
        Builder, CertificateBuilder,
        profile::{cabf::Root, devid::DevId},
    },
    der::{Decode, Encode},
    spki::SubjectPublicKeyInfoOwned,
    time::Validity,
};

#[test]
fn finished_requires_both_valid_tag_and_expected_proof() {
    let key = [7; 32];
    let expected = [5; 97];
    let pending = || Pending {
        key: Zeroizing::new(key),
        proof: Zeroizing::new(expected.to_vec()),
    };
    let mut data = seal(&key, &expected).unwrap();
    assert!(pending().confirm(&data).is_ok());
    data[14] ^= 1;
    assert!(pending().confirm(&data).is_err());
    assert!(pending().confirm(&seal(&key, &[4; 97]).unwrap()).is_err());
    for length in 0..28 {
        assert!(pending().confirm(&data[..length]).is_err());
    }
}

#[test]
fn encrypted_reply_reverses_routing_and_keeps_nonce() {
    let logical = [integer(1, 22), integer(2, 1), integer(3, 42)].concat();
    let key = [33; 32];
    let out = reply(&logical, &connection_request(), Some(&key)).unwrap();
    let inner = nested(&out[4..], &[2, 1]).unwrap();
    for (field, value) in [(1, 1), (2, 22), (3, 42), (4, 1)] {
        assert_eq!(number(inner, field).unwrap(), value);
    }
    let bytes = nested(inner, &[5]).unwrap();
    assert_eq!(*open(&key, bytes).unwrap(), connection_request());
    assert!(open(&[34; 32], bytes).is_err());
    assert!(reply(&integer(1, 1), b"", None).is_err());
}

#[test]
fn clipboard_frames_require_authentication_and_valid_topic() {
    let key = [9u8; 32];
    let payload = clipboard::text_payload("合成测试文本", 7).unwrap();
    let frame = encrypted_payload(&key, &payload).unwrap();
    assert_eq!(frame[0], 0x29);
    let body = &frame[4..];
    let plain = decode_networking(0x29, body, &key).unwrap();
    assert_eq!(
        clipboard::clipboard_event(&plain),
        Some(clipboard::ClipboardEvent::Text("合成测试文本".into()))
    );
    let mut tampered = body.to_vec();
    tampered[10] ^= 1;
    assert!(decode_networking(0x29, &tampered, &key).is_none());
    assert!(decode_networking(0x29, body, &[10u8; 32]).is_none());
    let mut local = vec![1, 0];
    local.extend(&payload);
    assert!(decode_networking(0x29, &local, &key).is_none());
    let mut wrong_destination = vec![2, 1];
    wrong_destination.extend(&body[2..]);
    assert!(decode_networking(0x29, &wrong_destination, &key).is_none());
    let mut unknown_mode = vec![1, 2];
    unknown_mode.extend(&body[2..]);
    assert!(decode_networking(0x29, &unknown_mode, &key).is_none());
}

#[test]
fn unsupported_suites_and_truncated_keys_are_rejected() {
    // Small independent protobuf record; all nested lengths fit one octet.
    for (algorithm, size, prefix, valid) in [
        (16, 65, 4, true),
        (15, 65, 4, false),
        (16, 64, 4, false),
        (16, 65, 2, false),
    ] {
        let mut suite = vec![8, 1, 18, 32];
        suite.extend([0; 32]);
        suite.extend([24, algorithm, 32, 8, 42, size + 4, 8, 1, 18, size]);
        suite.extend(std::iter::repeat_n(prefix, size as usize));
        let mut packet = vec![10, suite.len() as u8];
        packet.extend(&suite);
        if valid {
            assert_eq!(server_suites(&packet).unwrap(), suite);
        } else {
            assert!(server_suites(&packet).is_err());
        }
        packet.pop();
        assert!(server_suites(&packet).is_err());
    }
}

pub(crate) fn test_owner(did: &str, uid: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{did}{uid}")))
}

pub(crate) fn test_ca() -> (SigningKey, Vec<u8>) {
    let key = SigningKey::from_slice(&random::<32>().unwrap()).unwrap();
    let name: x509_cert::name::Name = "CN=Mira Test CA,O=Mira,C=CN".parse().unwrap();
    let spki = SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).unwrap();
    let cert = CertificateBuilder::new(
        Root::new(false, name).unwrap(),
        1u32.into(),
        Validity::from_now(Duration::from_secs(3600)).unwrap(),
        spki,
    )
    .unwrap()
    .build::<_, p256::ecdsa::DerSignature>(&key)
    .unwrap();
    (key, cert.to_der().unwrap())
}

pub(crate) fn test_leaf(ca: &SigningKey, cn: &str, key: &SigningKey) -> Vec<u8> {
    let issuer: x509_cert::name::Name = "CN=Mira Test CA,O=Mira,C=CN".parse().unwrap();
    let subject: x509_cert::name::Name = format!("CN={cn}").parse().unwrap();
    let spki = SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).unwrap();
    CertificateBuilder::new(
        DevId::new(issuer, subject, None).unwrap(),
        2u32.into(),
        Validity::from_now(Duration::from_secs(3600)).unwrap(),
        spki,
    )
    .unwrap()
    .build::<_, p256::ecdsa::DerSignature>(ca)
    .unwrap()
    .to_der()
    .unwrap()
}

pub(super) fn recv_frame(transport: &mut Transport, timeout: Duration) -> anyhow::Result<Vec<u8>> {
    transport
        .receive(Instant::now() + timeout)?
        .ok_or_else(|| anyhow::anyhow!("timed out waiting for client frame"))
}

#[derive(Clone, Copy)]
enum PeerMode {
    PeriodicHeartbeats,
    ScreenOffResponder,
    Silent,
    SpoofedKeepAliveAndNoise,
    NonHeartbeatPhysicalField6,
    IgnoredEncryptedLogicalDuringFetch,
    AuthenticatedMainLogical,
    CleartextClipboardDuringFetch,
    PostHandshakeDeviceInfoMismatch,
    MissingLogicalChannel,
}

pub(crate) fn run_fake_device_missing_channel(
    kind: crate::discovery::PeerKind,
    socket: UdpSocket,
    phone_key: SigningKey,
    phone_leaf: Vec<u8>,
    client_verifying: VerifyingKey,
    stop: mpsc::Receiver<()>,
) -> anyhow::Result<()> {
    run_fake_device_mode(
        kind,
        socket,
        phone_key,
        phone_leaf,
        client_verifying,
        stop,
        PeerMode::MissingLogicalChannel,
    )
}

pub(crate) fn run_fake_device(
    kind: crate::discovery::PeerKind,
    socket: UdpSocket,
    phone_key: SigningKey,
    phone_leaf: Vec<u8>,
    client_verifying: VerifyingKey,
    stop: mpsc::Receiver<()>,
) -> anyhow::Result<()> {
    run_fake_device_mode(
        kind,
        socket,
        phone_key,
        phone_leaf,
        client_verifying,
        stop,
        PeerMode::PeriodicHeartbeats,
    )
}

fn run_fake_device_mode(
    kind: crate::discovery::PeerKind,
    socket: UdpSocket,
    phone_key: SigningKey,
    phone_leaf: Vec<u8>,
    client_verifying: VerifyingKey,
    stop: mpsc::Receiver<()>,
    mode: PeerMode,
) -> anyhow::Result<()> {
    let mut buffer = [0u8; 65535];
    let (n, client_addr) = socket.recv_from(&mut buffer)?;
    socket.connect(client_addr)?;
    let mut transport = Transport::new(socket)?;
    transport.ingest(&buffer[..n])?;

    let request = recv_frame(&mut transport, Duration::from_secs(5))?;
    anyhow::ensure!(
        request.len() >= 4 && request[0] == 9 && request[1] == 4,
        "unexpected sync request frame"
    );
    let request_msg = nested(&request[4..], &[2, 2, 3])?;
    let hello = nested(request_msg, &[4, 2, 1, 5, 6, 8, 7, 2])?;
    let client_random: [u8; 32] = nested(hello, &[6, 2, 1, 2])?.try_into()?;
    let client_pub_bytes = nested(hello, &[6, 2, 1, 5, 2])?;
    let client_pub = PublicKey::from_sec1_bytes(client_pub_bytes)?;

    let ephemeral = SecretKey::from_slice(&random::<32>().unwrap())?;
    let server_point = ephemeral.public_key().to_sec1_point(false);
    let server_pub = server_point.as_bytes();
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), client_pub.as_affine());
    let secret = shared.raw_secret_bytes().as_slice();

    let info = integer(5, u64::from(kind.0));
    let physical = [integer(2, 2), message(4, &message(2, &info))].concat();
    transport.send(&frame(9, &message(2, &message(2, &physical)))?)?;

    let signature: Signature = phone_key.try_sign(&[server_pub, client_pub_bytes].concat())?;
    let proof = [
        message(1, &phone_leaf),
        message(2, signature.to_der().as_bytes()),
    ]
    .concat();
    let server_random = random::<32>().unwrap();
    let key_message = [integer(1, 1), message(2, server_pub)].concat();
    let suites = [
        integer(1, 1),
        message(2, &server_random),
        integer(3, 16),
        integer(4, 8),
        message(5, &key_message),
    ]
    .concat();
    let notify = [message(1, &suites), message(2, &seal(secret, &proof)?)].concat();
    let notify_logical = [
        integer(1, 11),
        integer(2, 12),
        integer(3, 13),
        message(
            5,
            &message(7, &message(2, &message(6, &message(3, &notify)))),
        ),
    ]
    .concat();
    transport.send(&frame(17, &message(2, &message(1, &notify_logical)))?)?;

    let response = recv_frame(&mut transport, Duration::from_secs(5))?;
    anyhow::ensure!(response.first() == Some(&17), "unexpected response frame");
    let response_logical = nested(&response[4..], &[2, 1])?;
    let inner = nested(response_logical, &[5])?;
    let own = open(secret, nested(inner, &[7, 2, 6, 4, 1])?)?;
    anyhow::ensure!(
        !nested(&own, &[1])?.is_empty(),
        "missing client certificate"
    );
    let client_signature = Signature::from_der(nested(&own, &[2])?)?;
    client_verifying.verify(&[client_pub_bytes, server_pub].concat(), &client_signature)?;

    let mut session_key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&SALT[..]), secret)
        .expand_multi_info(
            &[client_random.as_slice(), server_random.as_slice()],
            &mut session_key,
        )
        .map_err(|_| anyhow::anyhow!("failed to expand session key"))?;
    let finish_proof = [secret, server_pub].concat();
    let finish_logical = [
        integer(1, 21),
        integer(2, 22),
        integer(3, 23),
        message(
            5,
            &message(
                7,
                &message(
                    2,
                    &message(
                        6,
                        &message(5, &message(1, &seal(&session_key, &finish_proof)?)),
                    ),
                ),
            ),
        ),
    ]
    .concat();
    transport.send(&frame(17, &message(2, &message(1, &finish_logical)))?)?;

    let connection = recv_frame(&mut transport, Duration::from_secs(5))?;
    anyhow::ensure!(
        connection.first() == Some(&17),
        "unexpected connection frame"
    );
    let connection_logical = nested(&connection[4..], &[2, 1])?;
    anyhow::ensure!(
        number(connection_logical, 4)? == 1,
        "unexpected connection envelope"
    );
    let connection_plain = open(&session_key, nested(connection_logical, &[5])?)?;
    anyhow::ensure!(
        number(&connection_plain, 1)? == 1,
        "missing connection request"
    );

    let accept_plain = [integer(1, 2), message(3, &integer(1, 0))].concat();
    let accept_logical = if matches!(mode, PeerMode::MissingLogicalChannel) {
        // Omit field 3 (logical channel ID) so LogicalChannel::from_logical fails.
        [
            integer(1, 101),
            integer(2, 202),
            integer(4, 1),
            message(5, &seal(&session_key, &accept_plain)?),
        ]
        .concat()
    } else {
        [
            integer(1, 101),
            integer(2, 202),
            integer(3, 303),
            integer(4, 1),
            message(5, &seal(&session_key, &accept_plain)?),
        ]
        .concat()
    };
    transport.send(&frame(17, &message(2, &message(1, &accept_logical)))?)?;
    if matches!(mode, PeerMode::MissingLogicalChannel) {
        let _ = stop.recv_timeout(Duration::from_millis(500));
        return Ok(());
    }
    let heartbeat = [integer(2, 4), message(6, &integer(1, 1))].concat();
    match mode {
        PeerMode::PeriodicHeartbeats => {
            transport.send(&frame(9, &message(2, &message(2, &heartbeat)))?)?;

            while matches!(
                stop.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                if transport
                    .send(&frame(9, &message(2, &message(2, &heartbeat)))?)
                    .is_err()
                {
                    break;
                }
            }
        }
        PeerMode::ScreenOffResponder => {
            transport.send(&frame(9, &message(2, &message(2, &heartbeat)))?)?;
            while matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                let Ok(packet) = transport.receive(Instant::now() + Duration::from_millis(40))
                else {
                    break;
                };
                if let Some(packet) = packet
                    && packet.len() >= 4
                    && packet[0] == 9
                    && let Ok(physical) = nested(&packet[4..], &[2, 2])
                    && number(physical, 2).ok() == Some(4)
                    && let Ok(req) = nested(physical, &[6])
                    && let Ok(token) = number(req, 1)
                {
                    // Mirror official SendKeepAliveResponse: field 1 = responder timestamp,
                    // field 3 = echoed request field 1 (field 2 is flag).
                    let resp = [integer(1, 123_456_789), integer(3, token)].concat();
                    let reply_phys = [integer(2, 5), message(7, &resp)].concat();
                    let _ = transport.send(&frame(9, &message(2, &message(2, &reply_phys)))?);
                }
            }
        }
        PeerMode::Silent => {
            let _ = stop.recv_timeout(Duration::from_secs(5));
        }
        PeerMode::SpoofedKeepAliveAndNoise => {
            while matches!(
                stop.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                // Spoofed KeepAliveResponse with wrong token (and even smuggled field 6).
                let bogus_resp = [integer(1, 999), integer(3, 0xdead_beef)].concat();
                let phys_resp = [
                    integer(2, 5),
                    message(6, &integer(1, 1)),
                    message(7, &bogus_resp),
                ]
                .concat();
                let _ = transport.send(&frame(9, &message(2, &message(2, &phys_resp)))?);
                // Arbitrary non-heartbeat physical frame.
                let phys_other = integer(2, 99);
                let _ = transport.send(&frame(9, &message(2, &message(2, &phys_other)))?);
                // Unencrypted logical frame.
                let _ = transport.send(&frame(17, &message(2, &message(1, &integer(1, 1))))?);
                // Malformed encrypted 0x29 and unauthenticated mode-0 clipboard payload.
                let _ = transport.send(&frame(0x29, &[1, 1, 0, 1, 2, 3, 4])?);
                if let Some(payload) = clipboard::text_payload("spoofed", 1) {
                    let mut mode0 = vec![1, 0];
                    mode0.extend(payload);
                    let _ = transport.send(&frame(0x29, &mode0)?);
                }
            }
        }
        PeerMode::NonHeartbeatPhysicalField6 => {
            while matches!(
                stop.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                // Unknown frame_type=99 carrying field 6.
                let bad_type = [integer(2, 99), message(6, &integer(1, 1))].concat();
                let _ = transport.send(&frame(9, &message(2, &message(2, &bad_type)))?);
                // Omitted frame_type carrying field 6.
                let omitted_type = message(6, &integer(1, 1));
                let _ = transport.send(&frame(9, &message(2, &message(2, &omitted_type)))?);
                // frame_type=4 with conflicting field 7.
                let conflict = [
                    integer(2, 4),
                    message(6, &integer(1, 1)),
                    message(7, &integer(1, 1)),
                ]
                .concat();
                let _ = transport.send(&frame(9, &message(2, &message(2, &conflict)))?);
                // frame_type=4 with malformed / zero-timestamp inner payload.
                let malformed = [integer(2, 4), message(6, &message(1, b"bad"))].concat();
                let _ = transport.send(&frame(9, &message(2, &message(2, &malformed)))?);
                let zero_ts = [integer(2, 4), message(6, &integer(1, 0))].concat();
                let _ = transport.send(&frame(9, &message(2, &message(2, &zero_ts)))?);
            }
        }
        PeerMode::IgnoredEncryptedLogicalDuringFetch => {
            // Send an encrypted long-text clipboard announcement so Mira enters ClipboardFetching.
            let offer = clipboard::offer_payload(1, 8192);
            let _ = transport.send(&encrypted_payload(&session_key, &offer)?);
            while matches!(
                stop.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let inner_plain = [integer(1, 9), message(2, &integer(1, 0))].concat();
                // Valid main-session encryption, but full=0 (invalid/ignored by transfer).
                let full_zero = [
                    integer(1, 11),
                    integer(2, 2),
                    integer(3, 0),
                    integer(4, 1),
                    message(5, &seal(&session_key, &inner_plain)?),
                ]
                .concat();
                let _ = transport.send(&frame(17, &message(2, &message(1, &full_zero)))?);
                // Valid main-session encryption, but wrong slot & wrong full ID.
                let wrong_channel = [
                    integer(1, 11),
                    integer(2, 99),
                    integer(3, 777),
                    integer(4, 1),
                    message(5, &seal(&session_key, &inner_plain)?),
                ]
                .concat();
                let _ = transport.send(&frame(17, &message(2, &message(1, &wrong_channel)))?);
            }
        }
        PeerMode::AuthenticatedMainLogical => {
            while matches!(
                stop.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let inner_plain = [integer(1, 9), message(2, &integer(1, 0))].concat();
                let main_logical = [
                    integer(1, 101),
                    integer(2, 202),
                    integer(3, 303),
                    integer(4, 1),
                    message(5, &seal(&session_key, &inner_plain)?),
                ]
                .concat();
                if transport
                    .send(&frame(17, &message(2, &message(1, &main_logical)))?)
                    .is_err()
                {
                    break;
                }
            }
        }
        PeerMode::CleartextClipboardDuringFetch => {
            let offer = clipboard::offer_payload(1, 8192);
            let _ = transport.send(&encrypted_payload(&session_key, &offer)?);
            while matches!(
                stop.recv_timeout(Duration::from_millis(80)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                if let Some(payload) = clipboard::text_payload("spoofed-cleartext", 2) {
                    let mut mode0 = vec![1, 0];
                    mode0.extend(payload);
                    let _ = transport.send(&frame(0x29, &mode0)?);
                }
                if transport
                    .send(&frame(9, &message(2, &message(2, &heartbeat)))?)
                    .is_err()
                {
                    break;
                }
            }
        }
        PeerMode::PostHandshakeDeviceInfoMismatch | PeerMode::MissingLogicalChannel => {
            let wrong_kind: u8 = if kind.0 == 1 { 2 } else { 1 };
            let bad_info = integer(5, u64::from(wrong_kind));
            let bad_phys = [integer(2, 2), message(4, &message(2, &bad_info))].concat();
            let _ = transport.send(&frame(9, &message(2, &message(2, &bad_phys)))?);
            let _ = transport.send(&frame(9, &message(2, &message(2, &heartbeat)))?);
            while matches!(
                stop.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                if transport
                    .send(&frame(9, &message(2, &message(2, &heartbeat)))?)
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn named_session_cannot_switch_authenticated_peer_on_reconnect() {
    let pin = std::sync::OnceLock::new();
    let lifetime = Lifetime::Persistent {
        trace: Default::default(),
        recovery: None,
        named_peer: Some(&pin),
        stop: &std::sync::atomic::AtomicBool::new(false),
        gate: None,
        idle: Duration::from_secs(10),
        until: None,
    };
    let original = SigningKey::from_slice(&[7; 32]).unwrap();
    let other = SigningKey::from_slice(&[8; 32]).unwrap();
    lifetime.bind_named_peer(original.verifying_key()).unwrap();
    assert!(lifetime.bind_named_peer(other.verifying_key()).is_err());
    lifetime.bind_named_peer(original.verifying_key()).unwrap();
}

#[test]
fn exchange_completes_full_handshake_and_heartbeat() {
    exercise_handshake(Handshake::Probe);
}

#[test]
fn same_account_replacement_is_rejected_before_connected() {
    exercise_handshake(Handshake::Replacement);
}

#[test]
fn recovery_rechecks_grant_before_sharing_and_accepts_original_peer() {
    exercise_handshake(Handshake::Revoked);
    exercise_handshake(Handshake::Original);
}

#[derive(Clone, Copy, PartialEq)]
enum Handshake {
    Probe,
    Replacement,
    Revoked,
    Original,
}

fn exercise_handshake(case: Handshake) {
    use crate::service::recovery::{Lease, Network};
    let uid = "1234567";
    let (ca_key, ca_der) = test_ca();
    let anchor = Certificate::from_der(&ca_der).unwrap();
    let client_key = SigningKey::from_slice(&random::<32>().unwrap()).unwrap();
    let client_verifying = *client_key.verifying_key();
    let client_leaf = test_leaf(&ca_key, "client", &client_key);

    let phone_key = SigningKey::from_slice(&random::<32>().unwrap()).unwrap();
    let phone_did = URL_SAFE_NO_PAD.encode([9u8, 8, 7, 6]);
    let phone_owner = test_owner(&phone_did, uid);
    let phone_cn = format!("lyra.{phone_owner}.{phone_did}.1");
    let phone_leaf = test_leaf(&ca_key, &phone_cn, &phone_key);

    let creds = Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        signer: client_key,
        leaf: client_leaf,
        anchor,
    };

    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let (stop_tx, stop_rx) = mpsc::channel();
    let original = *phone_key.verifying_key();
    let phone = thread::spawn(move || {
        run_fake_device(
            crate::discovery::PeerKind(1),
            socket,
            phone_key,
            phone_leaf,
            client_verifying,
            stop_rx,
        )
    });

    let mut connected = 0;
    let pin = std::sync::OnceLock::from(if case == Handshake::Replacement {
        *SigningKey::from_slice(&[11; 32]).unwrap().verifying_key()
    } else {
        original
    });
    let network = Network::simulated(1);
    let mut lease = Lease::new(network, Instant::now());
    lease.sharing = Some([3; 32]);
    let checks = std::cell::Cell::new(0);
    let mut sync = ClipboardSync::simulated(Default::default());
    sync.sent([5; 32]);
    assert!(sync.has_sent_marker(&[5; 32]));
    let stop = std::sync::atomic::AtomicBool::new(false);
    let lifetime = if case != Handshake::Probe {
        Lifetime::Persistent {
            named_peer: Some(&pin),
            recovery: Some(lease),
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(Instant::now() + Duration::from_secs(2)),
            idle: Duration::from_secs(2),
        }
    } else {
        Lifetime::Probe(Duration::from_millis(500))
    };
    let report = exchange_with_checks(
        &creds,
        crate::discovery::Endpoint {
            media: crate::discovery::Medium::Mdns.into(),
            name: None,
            addr,
            kind: crate::discovery::PeerKind(1),
        },
        lifetime,
        (case != Handshake::Probe).then_some(&mut sync),
        |event| {
            if matches!(event, SessionEvent::Connected) {
                connected += 1;
            }
            Ok(())
        },
        |grant| {
            checks.set(checks.get() + 1);
            Ok(grant == Some([3; 32]) && (case != Handshake::Revoked || checks.get() == 1))
        },
        |peer| (peer == addr).then_some(network),
    );
    let _ = stop_tx.send(());
    match phone.join() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!("fake phone failed: {error:?}"),
        Err(_) => panic!("fake phone panicked"),
    }
    assert_eq!(checks.get(), if case == Handshake::Probe { 0 } else { 2 });
    if matches!(case, Handshake::Replacement | Handshake::Revoked) {
        assert_eq!(connected, 0);
        assert!(sync.has_sent_marker(&[5; 32]), "sharing must not begin");
        let expected = if case == Handshake::Replacement {
            "身份已变化"
        } else {
            "授权已变化"
        };
        assert!(report.err().unwrap().to_string().contains(expected));
        return;
    }
    let report = report.unwrap();
    if case == Handshake::Original {
        assert!(!sync.has_sent_marker(&[5; 32]));
    }
    assert_eq!(connected, 1);
    assert!(report.authenticated);
    assert!(report.logical_accepted);
    assert!(report.heartbeats >= 1);
}

fn spawn_peer_for_idle_test(
    mode: PeerMode,
) -> (
    Credentials,
    crate::discovery::Endpoint,
    mpsc::Sender<()>,
    thread::JoinHandle<anyhow::Result<()>>,
) {
    let uid = "1234567";
    let (ca_key, ca_der) = test_ca();
    let anchor = Certificate::from_der(&ca_der).unwrap();
    let client_key = SigningKey::from_slice(&random::<32>().unwrap()).unwrap();
    let client_verifying = *client_key.verifying_key();
    let client_leaf = test_leaf(&ca_key, "client", &client_key);

    let phone_key = SigningKey::from_slice(&random::<32>().unwrap()).unwrap();
    let phone_did = URL_SAFE_NO_PAD.encode([9u8, 8, 7, 6]);
    let phone_owner = test_owner(&phone_did, uid);
    let phone_cn = format!("lyra.{phone_owner}.{phone_did}.1");
    let phone_leaf = test_leaf(&ca_key, &phone_cn, &phone_key);

    let creds = Credentials {
        uid: uid.into(),
        did: [1, 2, 3, 4],
        signer: client_key,
        leaf: client_leaf,
        anchor,
    };
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let (stop_tx, stop_rx) = mpsc::channel();
    let phone = thread::spawn(move || {
        run_fake_device_mode(
            crate::discovery::PeerKind(1),
            socket,
            phone_key,
            phone_leaf,
            client_verifying,
            stop_rx,
            mode,
        )
    });
    let endpoint = crate::discovery::Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: None,
        addr,
        kind: crate::discovery::PeerKind(1),
    };
    (creds, endpoint, stop_tx, phone)
}

#[test]
fn silent_peer_answering_keepalive_stays_connected_past_idle_timeout() {
    let (creds, endpoint, stop_tx, phone) = spawn_peer_for_idle_test(PeerMode::ScreenOffResponder);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_millis(2200)),
            idle: Duration::from_millis(600),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(
        elapsed >= Duration::from_millis(1900),
        "screen-off peer answering KeepAliveRequest timed out prematurely after {elapsed:?}"
    );
}

#[test]
fn unresponsive_peer_still_times_out_within_idle_bound() {
    let (creds, endpoint, stop_tx, phone) = spawn_peer_for_idle_test(PeerMode::Silent);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_secs(3)),
            idle: Duration::from_millis(600),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(
        elapsed < Duration::from_millis(1500),
        "unresponsive peer did not time out within bound: {elapsed:?}"
    );
}

#[test]
fn autoprobe_winner_holds_past_search_deadline_until_explicit_stop() {
    let gate = HandshakeGate::new();
    let claim = ProbeClaim::default();
    let until = Instant::now() + Duration::from_secs(1);
    let lifetime = Lifetime::AutoProbe {
        claim: &claim,
        gate: &gate,
        generation: 1,
        until,
        hold: Duration::from_secs(30),
    };
    assert!(claim.try_claim(1, &gate));
    assert!(!gate.try_cancel_handshake());
    assert!(!lifetime.stopped(true, until));
    claim.abort();
    gate.stop();
    assert!(lifetime.stopped(true, until));
}

#[test]
fn cancelled_handshakes_send_zero_initial_packets() {
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let creds = Credentials {
        uid: "1234567".into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer,
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let endpoint = crate::discovery::Endpoint {
        media: crate::discovery::Medium::Mdns.into(),
        name: None,
        addr: receiver.local_addr().unwrap(),
        kind: crate::discovery::PeerKind(1),
    };
    let mut buf = [0u8; 2048];

    // 1. Pre-cancelled persistent handshake must not send initial auth packet.
    let gate = HandshakeGate::new();
    assert!(gate.try_cancel_handshake());
    let _ = exchange(
        &creds,
        endpoint.clone(),
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: gate.stop_flag(),
            gate: Some(&gate),
            until: Some(Instant::now() + Duration::from_secs(2)),
            idle: Duration::from_secs(2),
        },
        None,
        |_| Ok(()),
    );
    assert!(receiver.recv_from(&mut buf).is_err());

    // 2. Pre-cancelled AutoProbe must not send initial auth packet.
    let claim = ProbeClaim::default();
    let probe_gate = HandshakeGate::new();
    assert!(probe_gate.try_cancel_handshake());
    let _ = exchange(
        &creds,
        endpoint.clone(),
        Lifetime::AutoProbe {
            claim: &claim,
            gate: &probe_gate,
            generation: 1,
            until: Instant::now() + Duration::from_secs(2),
            hold: Duration::from_millis(100),
        },
        None,
        |_| Ok(()),
    );
    assert!(receiver.recv_from(&mut buf).is_err());

    // 3. AutoProbe with winner already claimed must not send initial auth packet.
    let winner_gate = HandshakeGate::new();
    assert!(claim.try_claim(99, &winner_gate));
    let other_gate = HandshakeGate::new();
    let _ = exchange(
        &creds,
        endpoint.clone(),
        Lifetime::AutoProbe {
            claim: &claim,
            gate: &other_gate,
            generation: 2,
            until: Instant::now() + Duration::from_secs(2),
            hold: Duration::from_millis(100),
        },
        None,
        |_| Ok(()),
    );
    assert!(receiver.recv_from(&mut buf).is_err());

    // 4. An active, uncancelled handshake still sends its initial auth packet normally.
    let active_gate = HandshakeGate::new();
    let _ = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: active_gate.stop_flag(),
            gate: Some(&active_gate),
            until: Some(Instant::now() + Duration::from_millis(100)),
            idle: Duration::from_secs(2),
        },
        None,
        |_| Ok(()),
    );
    let (len, _) = receiver.recv_from(&mut buf).unwrap();
    assert!(len > 0);
}

#[test]
fn synchronized_cancel_prevents_initial_packet_send_after_precheck() {
    use std::sync::{Arc, Barrier};
    let (ca, der) = test_ca();
    let signer = SigningKey::from_slice(&[3; 32]).unwrap();
    let make_creds = || Credentials {
        uid: "1234567".into(),
        did: [1, 2, 3, 4],
        leaf: test_leaf(&ca, "client", &signer),
        signer: signer.clone(),
        anchor: Certificate::from_der(&der).unwrap(),
    };
    let make_receiver = || {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(120)))
            .unwrap();
        let endpoint = crate::discovery::Endpoint {
            media: crate::discovery::Medium::Mdns.into(),
            name: None,
            addr: sock.local_addr().unwrap(),
            kind: crate::discovery::PeerKind(1),
        };
        (sock, endpoint)
    };
    let mut buf = [0u8; 2048];

    // 0. Control: normal uncancelled exchange_with_hook delivers initial packet over loopback UDP.
    let (ctrl_sock, ctrl_ep) = make_receiver();
    let ctrl_gate = HandshakeGate::new();
    let _ = exchange_with_hook(
        &make_creds(),
        ctrl_ep,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: ctrl_gate.stop_flag(),
            gate: Some(&ctrl_gate),
            until: Some(Instant::now() + Duration::from_millis(80)),
            idle: Duration::from_secs(2),
        },
        None,
        |_| Ok(()),
        |_| Ok(true),
        |_| None,
        || {},
    );
    let (ctrl_len, _) = ctrl_sock.recv_from(&mut buf).unwrap();
    assert!(ctrl_len > 0);

    // 1. Persistent: cancel commits AFTER pre-send stopped() check and BEFORE send_handshake -> 0 packets.
    let (rx_sock, ep) = make_receiver();
    let gate = Arc::new(HandshakeGate::new());
    let before_cancel = Arc::new(Barrier::new(2));
    let after_cancel = Arc::new(Barrier::new(2));
    let worker_gate = Arc::clone(&gate);
    let b1 = Arc::clone(&before_cancel);
    let b2 = Arc::clone(&after_cancel);
    let creds = make_creds();
    let worker = thread::spawn(move || {
        exchange_with_hook(
            &creds,
            ep,
            Lifetime::Persistent {
                recovery: None,
                named_peer: None,
                trace: Default::default(),
                stop: worker_gate.stop_flag(),
                gate: Some(&worker_gate),
                until: Some(Instant::now() + Duration::from_secs(2)),
                idle: Duration::from_secs(2),
            },
            None,
            |_| Ok(()),
            |_| Ok(true),
            |_| None,
            move || {
                b1.wait();
                b2.wait();
            },
        )
    });
    before_cancel.wait();
    assert!(gate.try_cancel_handshake());
    after_cancel.wait();
    assert!(worker.join().unwrap().is_err());
    assert!(
        rx_sock.recv_from(&mut buf).is_err(),
        "Persistent handshake sent packet after cancel committed"
    );

    // 2. AutoProbe: cancel commits AFTER pre-send stopped() check and BEFORE send_handshake -> 0 packets.
    let (rx_sock, ep) = make_receiver();
    let claim = Arc::new(ProbeClaim::default());
    let gate = Arc::new(HandshakeGate::new());
    let before_cancel = Arc::new(Barrier::new(2));
    let after_cancel = Arc::new(Barrier::new(2));
    let worker_claim = Arc::clone(&claim);
    let worker_gate = Arc::clone(&gate);
    let b1 = Arc::clone(&before_cancel);
    let b2 = Arc::clone(&after_cancel);
    let creds = make_creds();
    let worker = thread::spawn(move || {
        exchange_with_hook(
            &creds,
            ep,
            Lifetime::AutoProbe {
                claim: &worker_claim,
                gate: &worker_gate,
                generation: 1,
                until: Instant::now() + Duration::from_secs(2),
                hold: Duration::from_millis(100),
            },
            None,
            |_| Ok(()),
            |_| Ok(true),
            |_| None,
            move || {
                b1.wait();
                b2.wait();
            },
        )
    });
    before_cancel.wait();
    assert!(gate.try_cancel_handshake());
    after_cancel.wait();
    assert!(worker.join().unwrap().is_err());
    assert!(
        rx_sock.recv_from(&mut buf).is_err(),
        "AutoProbe handshake sent packet after cancel committed"
    );

    // 3. AutoProbe: another winner claims AFTER pre-send stopped() check and BEFORE send_handshake -> 0 packets.
    let (rx_sock, ep) = make_receiver();
    let claim = Arc::new(ProbeClaim::default());
    let gate = Arc::new(HandshakeGate::new());
    let other_gate = HandshakeGate::new();
    let before_claim = Arc::new(Barrier::new(2));
    let after_claim = Arc::new(Barrier::new(2));
    let worker_claim = Arc::clone(&claim);
    let worker_gate = Arc::clone(&gate);
    let b1 = Arc::clone(&before_claim);
    let b2 = Arc::clone(&after_claim);
    let creds = make_creds();
    let worker = thread::spawn(move || {
        exchange_with_hook(
            &creds,
            ep,
            Lifetime::AutoProbe {
                claim: &worker_claim,
                gate: &worker_gate,
                generation: 2,
                until: Instant::now() + Duration::from_secs(2),
                hold: Duration::from_millis(100),
            },
            None,
            |_| Ok(()),
            |_| Ok(true),
            |_| None,
            move || {
                b1.wait();
                b2.wait();
            },
        )
    });
    before_claim.wait();
    assert!(claim.try_claim(99, &other_gate));
    after_claim.wait();
    assert!(worker.join().unwrap().is_err());
    assert!(
        rx_sock.recv_from(&mut buf).is_err(),
        "AutoProbe handshake sent packet after another winner claimed"
    );

    // 4. Send commits BEFORE cancel: initial packet arrives, then cancel cleanly aborts the handshake.
    let (rx_sock, ep) = make_receiver();
    rx_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let gate = Arc::new(HandshakeGate::new());
    let worker_gate = Arc::clone(&gate);
    let creds = make_creds();
    let worker = thread::spawn(move || {
        exchange_with_hook(
            &creds,
            ep,
            Lifetime::Persistent {
                recovery: None,
                named_peer: None,
                trace: Default::default(),
                stop: worker_gate.stop_flag(),
                gate: Some(&worker_gate),
                until: Some(Instant::now() + Duration::from_secs(5)),
                idle: Duration::from_secs(5),
            },
            None,
            |_| Ok(()),
            |_| Ok(true),
            |_| None,
            || {},
        )
    });
    let (len, _) = rx_sock.recv_from(&mut buf).unwrap();
    assert!(len > 0);
    assert!(gate.try_cancel_handshake());
    assert!(worker.join().unwrap().is_err());
    assert!(!gate.try_authenticate());
    // No retransmit packet should be sent after cancel commits.
    rx_sock
        .set_read_timeout(Some(Duration::from_millis(350)))
        .unwrap();
    assert!(rx_sock.recv_from(&mut buf).is_err());
}

#[test]
fn spoofed_keepalive_response_and_malformed_networking_do_not_refresh_liveness() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::SpoofedKeepAliveAndNoise);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_millis(2500)),
            idle: Duration::from_millis(600),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(
        elapsed < Duration::from_millis(1500),
        "spoofed keepalive/malformed frames kept a dead session alive for {elapsed:?}"
    );
}

#[test]
fn local_clipboard_send_does_not_refresh_peer_liveness() {
    let (creds, endpoint, stop_tx, phone) = spawn_peer_for_idle_test(PeerMode::Silent);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let mut sync = ClipboardSync::simulated(text.clone());
    let writer_text = text.clone();
    let writer_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer_flag = writer_stop.clone();
    let writer = thread::spawn(move || {
        for n in 1..=10 {
            if writer_flag.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            *writer_text.lock().unwrap() = format!("local-change-{n}");
            thread::sleep(Duration::from_millis(200));
        }
    });
    let mut sent = 0;
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_secs(3)),
            idle: Duration::from_millis(800),
        },
        Some(&mut sync),
        |event| {
            if matches!(event, SessionEvent::ClipboardSent { .. }) {
                sent += 1;
            }
            Ok(())
        },
    )
    .unwrap();
    let elapsed = start.elapsed();
    writer_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(sent >= 1, "expected at least one local clipboard send");
    assert!(
        elapsed < Duration::from_millis(1800),
        "local clipboard sends refreshed peer liveness for {elapsed:?}"
    );
}

#[test]
fn non_heartbeat_physical_frame_with_field6_does_not_refresh_liveness() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::NonHeartbeatPhysicalField6);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_millis(2500)),
            idle: Duration::from_millis(600),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert_eq!(
        report.heartbeats, 0,
        "non-heartbeat physical frames were counted as heartbeats"
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "non-heartbeat physical frames kept session alive for {elapsed:?}"
    );
}

#[test]
fn ignored_encrypted_logical_frame_during_transfer_does_not_refresh_liveness() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::IgnoredEncryptedLogicalDuringFetch);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut sync = ClipboardSync::simulated(Default::default());
    let mut fetching = false;
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_millis(2500)),
            idle: Duration::from_millis(600),
        },
        Some(&mut sync),
        |event| {
            if matches!(event, SessionEvent::ClipboardFetching) {
                fetching = true;
            }
            Ok(())
        },
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(fetching, "expected transfer to enter ClipboardFetching");
    assert_eq!(report.heartbeats, 0);
    assert!(
        elapsed < Duration::from_millis(1500),
        "ignored encrypted logical frames kept session alive for {elapsed:?}"
    );
}

#[test]
fn authenticated_main_logical_frame_refreshes_liveness() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::AuthenticatedMainLogical);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(start + Duration::from_millis(1800)),
            idle: Duration::from_millis(600),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let elapsed = start.elapsed();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted);
    assert!(
        elapsed >= Duration::from_millis(1500),
        "valid main logical frames failed to keep session alive ({elapsed:?})"
    );
}

#[test]
fn raw_datagrams_are_atomic_and_acknowledge_only_contiguous_progress() -> anyhow::Result<()> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    let peer = UdpSocket::bind("127.0.0.1:0")?;
    socket.connect(peer.local_addr()?)?;
    peer.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut link = Transport::new(socket)?;
    let segment = |sequence: u32, remaining: u8, byte: u8| {
        let mut packet = [0u8; 25];
        packet[..6].copy_from_slice(&[0x78, 0x56, 0x34, 0x12, 81, remaining]);
        packet[8..12].copy_from_slice(&901u32.to_le_bytes());
        packet[12..16].copy_from_slice(&sequence.to_le_bytes());
        packet[20] = 1;
        packet[24] = byte;
        packet
    };
    // A truncated second segment invalidates the entire datagram.
    let mut broken = segment(0, 0, b'!').to_vec();
    broken.extend([0x78, 0x56]);
    link.ingest(&broken)?;
    link.ingest(&segment(128, 0, b'?'))?;
    assert!(link.ingest(&segment(0, 128, 0)).is_err());
    for (seq, remaining, byte, next) in [(1, 0, b'B', 0u32), (1, 0, b'X', 0), (0, 1, b'A', 2)] {
        link.ingest(&segment(seq, remaining, byte))?;
        let mut ack = [0; 64];
        assert_eq!(peer.recv(&mut ack)?, 24);
        assert_eq!(ack[4], 82);
        assert_eq!(&ack[8..12], &901u32.to_le_bytes());
        assert_eq!(&ack[12..16], &seq.to_le_bytes());
        assert_eq!(&ack[16..20], &next.to_le_bytes());
    }
    assert_eq!(link.poll()?.as_deref(), Some(b"AB".as_slice()));
    assert!(link.can_send(131072));
    assert!(link.send(&vec![0; 131073]).is_err());
    assert!(link.send(&[]).is_err());
    assert!(link.drained());
    Ok(())
}

#[test]
fn cleartext_mode0_clipboard_cannot_overwrite_or_cancel_transfer() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::CleartextClipboardDuringFetch);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let text = std::sync::Arc::new(std::sync::Mutex::new("untouched".to_owned()));
    let mut sync = ClipboardSync::simulated(text.clone());
    let mut fetching = false;
    let mut received = 0;
    let mut cancelled = 0;
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(Instant::now() + Duration::from_millis(700)),
            idle: Duration::from_secs(2),
        },
        Some(&mut sync),
        |event| {
            match event {
                SessionEvent::ClipboardFetching => fetching = true,
                SessionEvent::ClipboardReceived { .. } => received += 1,
                SessionEvent::ClipboardCancelled(_) => cancelled += 1,
                _ => {}
            }
            Ok(())
        },
    )
    .unwrap();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted && report.heartbeats >= 1);
    assert!(fetching, "expected authenticated long-text fetch to start");
    assert_eq!(received, 0, "cleartext mode-0 must not write clipboard");
    assert_eq!(cancelled, 0, "cleartext mode-0 must not cancel transfer");
    assert_eq!(*text.lock().unwrap(), "untouched");
}

#[test]
fn spoofed_post_handshake_device_info_does_not_kill_session() {
    let (creds, endpoint, stop_tx, phone) =
        spawn_peer_for_idle_test(PeerMode::PostHandshakeDeviceInfoMismatch);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let report = exchange(
        &creds,
        endpoint,
        Lifetime::Persistent {
            recovery: None,
            named_peer: None,
            trace: Default::default(),
            stop: &stop,
            gate: None,
            until: Some(Instant::now() + Duration::from_millis(500)),
            idle: Duration::from_secs(2),
        },
        None,
        |_| Ok(()),
    )
    .unwrap();
    let _ = stop_tx.send(());
    phone.join().unwrap().unwrap();
    assert!(report.authenticated && report.logical_accepted && report.heartbeats >= 1);
}

#[test]
fn local_change_cancels_pending_file_preflight_and_preserves_stamp() -> Result<()> {
    let local = UdpSocket::bind("127.0.0.1:0")?;
    let peer = UdpSocket::bind("127.0.0.1:0")?;
    local.connect(peer.local_addr()?)?;
    let mut transport = Transport::new(local)?;
    let key = [19u8; 32];
    let query = clipboard::Query {
        sequence: 1,
        item: 0,
    };

    let dir = tempfile::tempdir()?;
    let before = dir.path().join("before.txt");
    let local_copy = dir.path().join("local.txt");
    std::fs::write(&before, b"before")?;
    std::fs::write(&local_copy, b"local")?;
    let current = std::sync::Arc::new(std::sync::Mutex::new(before.clone()));
    let mut sync = ClipboardSync::simulated_files(dir.path(), current.clone());
    let before_stamp = sync.snapshot()?;

    // 1. Remote file offer captures the pre-copy stamp up front.
    let mut transfer = None;
    let mut pending_file = None;
    let mut events = Vec::new();
    apply_incoming(
        clipboard::ClipboardEvent::File(query, "remote.txt".into()),
        &mut sync,
        "1234",
        &mut transfer,
        &mut pending_file,
        &mut transport,
        &mut |e| {
            events.push(e);
            Ok(())
        },
    )?;
    assert_eq!(pending_file.as_ref().unwrap().stamp, before_stamp);

    // 2. Local outgoing clipboard change clears pending_file and starts outgoing offer.
    apply_outgoing(
        &mut sync,
        Some(Outgoing::File {
            name: "local.txt".into(),
            digest: [4u8; 32],
            sequence: 2,
        }),
        &mut transfer,
        &mut pending_file,
        &mut transport,
        &key,
        &mut |e| {
            events.push(e);
            Ok(())
        },
    )?;
    assert!(pending_file.is_none());
    assert!(transfer.is_some());

    // 3. Even if a stale FileCheck finishes while an outgoing transfer is active,
    // poll_pending_file must not clobber the active transfer.
    let (tx, pending) = crate::clipboard::pending_pair();
    tx.send(Ok(())).unwrap();
    pending_file = Some(FileCheck {
        query,
        name: "remote.txt".into(),
        stamp: before_stamp,
        pending,
        deadline: Instant::now() + Duration::from_secs(5),
    });
    let mut fetching_started = false;
    poll_pending_file(
        &mut pending_file,
        &mut transfer,
        true,
        "1234",
        &mut transport,
        &mut |e| {
            if matches!(e, SessionEvent::ClipboardFileFetching) {
                fetching_started = true;
            }
            Ok(())
        },
    )?;
    assert!(pending_file.is_none());
    assert!(!fetching_started);
    assert!(transfer.is_some());

    // 4. When transfer is None, poll_pending_file uses the pre-copy stamp captured
    // at offer arrival even if the local clipboard changed before preflight completed.
    *current.lock().unwrap() = local_copy.clone();
    let (tx, pending) = crate::clipboard::pending_pair();
    tx.send(Ok(())).unwrap();
    transfer = None;
    pending_file = Some(FileCheck {
        query,
        name: "remote.txt".into(),
        stamp: before_stamp,
        pending,
        deadline: Instant::now() + Duration::from_secs(5),
    });
    poll_pending_file(
        &mut pending_file,
        &mut transfer,
        true,
        "1234",
        &mut transport,
        &mut |e| {
            if matches!(e, SessionEvent::ClipboardFileFetching) {
                fetching_started = true;
            }
            Ok(())
        },
    )?;
    assert!(pending_file.is_none());
    assert!(fetching_started);
    assert!(transfer.is_some());
    // Staging and attempting to write with the pre-copy stamp must treat the
    // changed local clipboard as stale and preserve local_copy.
    let mut staged = sync
        .stage_file(crate::clipboard::files::FileData {
            name: "remote.txt".into(),
            bytes: Zeroizing::new(b"remote".to_vec()),
        })?
        .unwrap();
    assert!(!sync.receive_file(&mut staged, before_stamp)?);
    assert_eq!(*current.lock().unwrap(), local_copy);

    // 5. Snapshot failure during apply_incoming reports clipboard_snapshot immediately.
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut busy_sync = ClipboardSync::simulated_with_busy(Default::default(), busy);
    let mut snap_failed = false;
    apply_incoming(
        clipboard::ClipboardEvent::Fetch(query),
        &mut busy_sync,
        "1234",
        &mut None,
        &mut None,
        &mut transport,
        &mut |e| {
            if matches!(
                e,
                SessionEvent::ClipboardFailed(ClipboardIssue {
                    direction: "local",
                    stage: "clipboard_snapshot",
                    reason: "unavailable",
                })
            ) {
                snap_failed = true;
            }
            Ok(())
        },
    )?;
    assert!(snap_failed);
    Ok(())
}
