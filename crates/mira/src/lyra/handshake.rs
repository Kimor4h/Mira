//! Lyra handshake framing and signed authentication helpers.
use super::wire::{self, integer, message};
use sha2::{Digest, Sha256};

pub(super) fn nested<'a>(input: &'a [u8], path: &[u32]) -> anyhow::Result<&'a [u8]> {
    let mut current = input;
    for &tag in path {
        current = wire::bytes_field(current, tag)
            .ok_or_else(|| anyhow::anyhow!("Missing handshake field"))?;
    }
    Ok(current)
}
pub(super) fn number(input: &[u8], id: u32) -> anyhow::Result<u64> {
    for field in wire::fields(input).unwrap_or_default() {
        if let wire::Field::Integer(tag, value) = field
            && tag == id
        {
            return Ok(value);
        }
    }
    anyhow::bail!("Missing handshake integer")
}
const PARAMETERS: [(u32, u64); 3] = [(1, 1), (3, 16), (4, 8)];
pub(super) fn server_suites(notify: &[u8]) -> anyhow::Result<&[u8]> {
    let selection = nested(notify, &[1])?;
    for (tag, expected) in PARAMETERS {
        anyhow::ensure!(
            number(selection, tag)? == expected,
            "Unsupported server cipher suite"
        );
    }
    let nonce = nested(selection, &[2])?;
    anyhow::ensure!(nonce.len() == 32, "Invalid server random");
    let key = nested(selection, &[5])?;
    let point = nested(key, &[2])?;
    anyhow::ensure!(
        number(key, 1)? == 1 && matches!(point,[4,coordinates @ ..] if coordinates.len()==64),
        "Invalid server ephemeral key format"
    );
    Ok(selection)
}
pub(super) fn frame(kind: u8, body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let [high, low] = u16::try_from(4 + body.len())?.to_be_bytes();
    Ok([&[kind, 4, high, low][..], body].concat())
}
pub(super) fn tagged(kind: u64, tag: u32, data: &[u8]) -> Vec<u8> {
    [integer(1, kind), message(tag, data)].concat()
}
pub(super) fn client_hello(public_key: &[u8], random: &[u8; 32]) -> Vec<u8> {
    let [version, cipher, mode] = PARAMETERS.map(|(tag, value)| integer(tag, value));
    let proposal = [
        version,
        message(2, random),
        cipher,
        mode,
        message(5, &tagged(1, 2, public_key)),
    ]
    .concat();
    let enabled = integer(1, 1);
    let options = [
        message(1, &proposal),
        message(2, &enabled),
        message(3, &enabled),
    ]
    .concat();
    [
        integer(1, 2),
        integer(2, 4),
        message(6, &tagged(1, 2, &options)),
    ]
    .concat()
}
pub(super) fn uid_feature(uid: &str, salt: &[u8; 8]) -> Vec<u8> {
    let digest = Sha256::new()
        .chain_update(salt)
        .chain_update(Sha256::digest(uid))
        .finalize();
    [message(1, salt), message(2, &digest)].concat()
}
pub(super) fn sync_auth(uid: &str, salt: &[u8; 8], connection_nonce: u32, hello: &[u8]) -> Vec<u8> {
    let proof = tagged(6, 7, &tagged(1, 2, hello));
    let profile = [
        integer(1, 10_000),
        integer(2, 16),
        message(4, b"00150323"),
        message(5, &uid_feature(uid, salt)),
        message(8, &proof),
    ]
    .concat();
    let route = [
        integer(1, 1),
        integer(3, connection_nonce.into()),
        message(5, &tagged(5, 6, &profile)),
    ]
    .concat();
    message(2, &message(1, &route))
}
