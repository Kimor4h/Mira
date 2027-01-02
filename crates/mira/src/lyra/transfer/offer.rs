//! Validate an incoming universalClipboard LogicalSync before binding a route.
//! Only the active session and its verified phone key are authoritative.
use super::{Key, Peer, Signature, Verifier, Zeroizing, codec, open, wire::Field};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejected {
    Missing,
    Format,
    CredentialAuth,
    OtherContext,
    CredentialType,
    Challenge,
    SignatureFormat,
    SignatureInvalid,
    Replayed,
}

impl Rejected {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Missing => "missing_sync_proof",
            Self::Format => "sync_credential_format",
            Self::CredentialAuth => "sync_credential_auth",
            Self::OtherContext => "sync_other_key_context",
            Self::CredentialType => "sync_credential_type",
            Self::Challenge => "sync_challenge_format",
            Self::SignatureFormat => "sync_signature_format",
            Self::SignatureInvalid => "sync_signature_invalid",
            Self::Replayed => "sync_proof_replayed",
        }
    }
}
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}
impl std::error::Error for Rejected {}

fn bytes<'a>(fields: &[Field<'a>], tag: u32) -> Option<&'a [u8]> {
    fields.iter().find_map(|field| match field {
        Field::Bytes(id, value) if *id == tag => Some(*value),
        _ => None,
    })
}

fn fields(bytes: &[u8]) -> Result<Vec<Field<'_>>, Rejected> {
    codec::checked_fields(bytes).map_err(|_| Rejected::Format)
}
fn signed_challenge(credential: &[u8]) -> Result<(&[u8; 32], Signature), Rejected> {
    let group = fields(credential)?;
    let role = fields(bytes(&group, 3).ok_or(Rejected::Format)?)?;
    for (record, expected) in [(&group, 1), (&role, 2)] {
        if codec::value(record, 1).ok() != Some(expected) {
            return Err(Rejected::CredentialType);
        }
    }
    let proof = fields(bytes(&role, 3).ok_or(Rejected::Format)?)?;
    let challenge = bytes(&proof, 1)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Rejected::Challenge)?;
    let signature = bytes(&proof, 2)
        .and_then(|der| Signature::from_der(der).ok())
        .ok_or(Rejected::SignatureFormat)?;
    Ok((challenge, signature))
}
pub(super) fn verify(sync: &[u8], peer: &Peer<'_>) -> Result<(Key, [u8; 32]), Rejected> {
    let offer = fields(sync)?;
    let envelope = bytes(&offer, 6).ok_or(Rejected::Missing)?;
    if envelope.len() < 28 || envelope.len() > 2048 {
        return Err(Rejected::Format);
    }
    // Field 3 is only a diagnostic hint. It cannot select a key or bind a route.
    let context = codec::value(&offer, 3).map_err(|_| Rejected::Format)?;
    let reason = if context > 1 {
        Rejected::OtherContext
    } else {
        Rejected::CredentialAuth
    };
    let candidates =
        std::iter::once(peer.main_session).chain(peer.fetch_keys.0.iter().map(|key| &**key));
    for key in candidates {
        let Ok(evidence) = open(key, envelope) else {
            continue;
        };
        let (challenge, signature) = signed_challenge(&evidence)?;
        peer.key
            .verify(challenge, &signature)
            .map_err(|_| Rejected::SignatureInvalid)?;
        // HyperOS reuses the signed challenge but seals it afresh for each
        // request. The authenticated envelope is independent of the outer route.
        let digest = Sha256::digest(envelope).into();
        if peer.offer_proofs.0.contains(&digest) {
            return Err(Rejected::Replayed);
        }
        return Ok((Zeroizing::new(*key), digest));
    }
    Err(reason)
}
