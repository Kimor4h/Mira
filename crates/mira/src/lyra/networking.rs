//! Authenticated networking capability probe; currently advertises only clipboard text.
use super::wire::{integer, message};
use crate::{account::cert::Credentials, random};
use anyhow::{Result, ensure};
use p256::ecdsa::{SigningKey, signature::Signer};
use sha2::{Digest, Sha256};

const DEVICE_NAME: &str = "Mira";

fn service(name: &str, package: &str, data: &[u8]) -> Result<Vec<u8>> {
    for identifier in [name, package] {
        ensure!(
            (1..=256).contains(&identifier.len())
                && identifier
                    .bytes()
                    .all(|byte| matches!(byte, b'.' | b'_' | b'-') || byte.is_ascii_alphanumeric()),
            "Invalid service advertisement"
        );
    }
    ensure!(data.len() <= 1024, "Invalid service advertisement");
    let mut descriptor = [message(1, name.as_bytes()), message(2, package.as_bytes())].concat();
    if !data.is_empty() {
        descriptor.extend(message(3, data));
    }
    Ok(descriptor)
}
fn clipboard_service(desktop: bool) -> Result<Vec<u8>> {
    let package = if desktop {
        "pcmanager"
    } else {
        "com.milink.service"
    };
    let mut endpoint = service("universalClipboard", package, &[desktop.into()])?;
    if desktop {
        endpoint.extend(integer(4, 1));
    }
    Ok(message(14, &endpoint))
}
fn credential(leaf: &[u8], signer: &SigningKey) -> Result<Vec<u8>> {
    let nonce = random::<32>()?;
    let proof: p256::ecdsa::Signature = signer.try_sign(&nonce)?;
    let evidence = [
        message(1, &nonce),
        message(2, leaf),
        message(3, proof.to_der().as_bytes()),
    ]
    .concat();
    let certificate = [integer(1, 3), message(4, &evidence)].concat();
    Ok(message(
        15,
        &[integer(1, 1), message(3, &certificate)].concat(),
    ))
}
fn build(
    uid: &str,
    did: [u8; 4],
    leaf: &[u8],
    signer: &SigningKey,
    key: &[u8],
    long_text: bool,
) -> Result<Vec<u8>> {
    let serial = format!("{:08X}", u32::from_be_bytes(did));
    let owner: String = Sha256::digest(uid)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    let name = DEVICE_NAME.as_bytes();
    let profile = [
        message(1, name),
        message(37, name),
        integer(2, 14),
        message(3, serial.as_bytes()),
        message(4, owner.as_bytes()),
        integer(16, 2),
        integer(18, 128 * 1024),
        integer(21, 128),
        message(23, serial.as_bytes()),
        integer(10, 5),
        message(20, name),
        clipboard_service(long_text)?,
        credential(leaf, signer)?,
    ]
    .concat();
    let sync = [integer(1, 1), message(2, &profile)].concat();
    let payload = [vec![0], integer(1, 1), integer(3, 1), message(5, &sync)].concat();
    super::encrypted_payload(key, &payload)
}

pub(super) fn probe(creds: &Credentials, key: &[u8], long_text: bool) -> Result<Vec<u8>> {
    build(
        &creds.uid,
        creds.did,
        &creds.leaf,
        &creds.signer,
        key,
        long_text,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_is_encrypted_and_advertises_clipboard() {
        let signer = SigningKey::from_slice(&[29; 32]).unwrap();
        let session = [86; 32];
        for (advanced, package) in [
            (false, b"com.milink.service".as_slice()),
            (true, b"pcmanager"),
        ] {
            let packet = build(
                "fixture",
                [9, 2, 7, 3],
                b"certificate",
                &signer,
                &session,
                advanced,
            )
            .unwrap();
            assert_eq!(&packet[..2], &[41, 4]);
            assert_eq!(&packet[4..6], &[1, 1]);
            assert!(super::super::open(&[0; 32], &packet[6..]).is_err());
            let payload = super::super::open(&session, &packet[6..]).unwrap();
            assert_eq!(payload[0], 0);
            let service = super::super::nested(&payload[1..], &[5, 2, 14]).unwrap();
            let mut expected = b"\x0a\x12universalClipboard\x12".to_vec();
            expected.push(package.len() as u8);
            expected.extend(package);
            expected.extend([26, 1, u8::from(advanced)]);
            if advanced {
                expected.extend([32, 1]);
            }
            assert_eq!(service, expected);
        }
    }
}
