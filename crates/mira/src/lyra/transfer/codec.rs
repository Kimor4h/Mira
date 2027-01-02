//! Clipboard protobuf and SDK media framing.
use super::*;
use crate::clipboard_data::valid_text;
use crate::lyra::{
    clipboard::MIME_TEXT,
    wire::{self, Field},
};

pub(super) fn checked_fields(bytes: &[u8]) -> Result<Vec<Field<'_>>> {
    let fields = wire::fields(bytes).context("invalid clipboard protobuf")?;
    let mut seen = [false; 64];
    for entry in &fields {
        let (Field::Bytes(id, _) | Field::Integer(id, _)) = entry;
        let used = seen
            .get_mut(*id as usize)
            .context("ambiguous clipboard field")?;
        ensure!(!*used, "ambiguous clipboard field");
        *used = true;
    }
    Ok(fields)
}

pub(super) fn value(fields: &[Field<'_>], id: u32) -> Result<u64> {
    for f in fields {
        match f {
            Field::Integer(n, v) if *n == id => return Ok(*v),
            Field::Bytes(n, _) if *n == id => bail!("invalid clipboard integer"),
            _ => {}
        }
    }
    Ok(0)
}

fn text_record(q: Query, content: Option<&str>) -> Zeroizing<Vec<u8>> {
    let mut item = Zeroizing::new(Vec::new());
    for (tag, number) in [(1, q.sequence), (2, q.item), (3, MIME_TEXT)] {
        item.extend(integer(tag, number.into()));
    }
    let (kind, tag) = match content {
        None => (0, 2),
        Some(text) => {
            item.extend(integer(4, 0));
            item.extend(message(5, text.as_bytes()));
            (2, 4)
        }
    };
    let mut record = Zeroizing::new(integer(1, kind));
    record.extend(message(tag, &item));
    record
}
pub(super) fn request(q: Query) -> Vec<u8> {
    std::mem::take(&mut *text_record(q, None))
}
pub(super) fn response(q: Query, text: &str) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(valid_text(text), "invalid clipboard text");
    Ok(text_record(q, Some(text)))
}
fn envelope(packet: &[u8], q: Query, kind: u64) -> Result<&[u8]> {
    let header = checked_fields(packet)?;
    ensure!(value(&header, 1)? == kind, "unexpected clipboard message");
    let body = nested(packet, &[kind as u32 + 2])?;
    let item = checked_fields(body)?;
    let mime = value(&item, 3)?;
    // An omitted response MIME inherits the query. An explicit zero never does.
    let default_mime = kind == 2
        && !item
            .iter()
            .any(|field| matches!(field, Field::Integer(3, _)));
    let matches_query = value(&item, 1)? == q.sequence as u64 && value(&item, 2)? == q.item as u64;
    let plain = default_mime || mime == MIME_TEXT as u64;
    ensure!(
        matches_query && plain && value(&item, 4)? == 0,
        "clipboard item mismatch or unavailable"
    );
    Ok(body)
}

pub(super) fn check_request(packet: &[u8], q: Query) -> Result<()> {
    ensure!(packet.len() <= 512, "oversized clipboard request");
    envelope(packet, q, 0)?;
    Ok(())
}

pub(super) fn text(packet: &[u8], q: Query) -> Result<&str> {
    let body = envelope(packet, q, 2)?;
    let text = std::str::from_utf8(nested(body, &[5])?)?;
    ensure!(valid_text(text), "invalid clipboard text");
    Ok(text)
}

/// A phone can confirm our authenticated request with ServiceResponse or
/// LogicalAck. Only ServiceResponse requires us to send a further ACK.
pub(super) fn service_confirmation(plain: &[u8]) -> Result<bool> {
    let reply = checked_fields(plain)?;
    let tag = match value(&reply, 1)? {
        2 => 3,
        3 => 4,
        _ => bail!("unexpected clipboard service reply"),
    };
    for entry in reply {
        if let Field::Bytes(number @ 2..=7, _) = entry {
            ensure!(number == tag, "conflicting service reply");
        }
    }
    let status = checked_fields(nested(plain, &[tag])?)?;
    ensure!(value(&status, 1)? == 0, "clipboard service rejected");
    Ok(tag == 3)
}

pub(super) fn logical(peer: u8, full: u32, inner: &[u8], key: Option<&[u8]>) -> Result<Vec<u8>> {
    let destination = (peer != 0).then_some(u64::from(peer));
    crate::lyra::logical_frame(SLOT.into(), destination, full.into(), inner, key)
}

pub(super) fn control(slot: u8, kind: u8, body: &[u8], key: Option<&[u8]>) -> Result<Vec<u8>> {
    let length = u16::try_from(16 + body.len())?;
    let mut plain = Zeroizing::new(vec![0; usize::from(length)]);
    plain[..4].copy_from_slice(&[16, 0, kind, 16]);
    plain[4..6].copy_from_slice(&length.to_be_bytes());
    plain[16..].copy_from_slice(body);
    let mut envelope = vec![slot, u8::from(key.is_some())];
    match key {
        Some(key) => envelope.extend(seal(key, &plain)?),
        None => envelope.extend_from_slice(&plain),
    }
    frame(0x29, &envelope)
}

pub(super) fn port_message(packet: &[u8], kind: u8) -> Result<&[u8]> {
    let (header, body) = packet
        .split_first_chunk::<16>()
        .context("invalid port control")?;
    let port = u16::from_be_bytes([header[7], header[8]]);
    let valid_hint = matches!((header[6], port), (0, 0) | (0x12, 1..));
    let size = usize::from(u16::from_be_bytes([header[4], header[5]]));
    ensure!(
        header.starts_with(&[16, 0, kind, 16])
            && body.len() <= 512
            && size == packet.len()
            && valid_hint
            && header[9..].iter().all(|&byte| byte == 0),
        "invalid port control"
    );
    checked_fields(body)?;
    Ok(body)
}

// A clear response can only suggest a port at the already authenticated address.
pub(super) fn port_hint(
    packet: &[u8],
    request: u32,
    peer: SocketAddr,
) -> Option<(SocketAddr, u32)> {
    let body = port_message(packet, 3).ok()?;
    let fields = checked_fields(body).ok()?;
    if request == 0
        || !fields.iter().all(|field| match field {
            Field::Integer(1..=3, _) | Field::Integer(5, 1) => true,
            // HyperOS includes this opaque extension on the first reply only.
            // Ignore its contents. The candidate still needs authenticated media.
            Field::Bytes(7, bytes) => bytes.len() == 32,
            _ => false,
        })
        || value(&fields, 1).ok()? != u64::from(request)
    {
        return None;
    }
    let server = u32::try_from(value(&fields, 2).ok()?).ok()?;
    let port = u16::try_from(value(&fields, 3).ok()?).ok()?;
    if server == 0 || port < 1024 || port == peer.port() {
        return None;
    }
    let mut address = peer;
    address.set_port(port);
    Some((address, server))
}

pub(super) fn tlv(kind: u16, tag: u16, data: &[u8]) -> Vec<u8> {
    let prefix = [kind.to_be_bytes(), tag.to_be_bytes()];
    [
        prefix.as_flattened(),
        &(data.len() as u32).to_be_bytes(),
        data,
    ]
    .concat()
}
pub(super) fn media(kind: u16, data: &[u8]) -> Vec<u8> {
    let variant = tlv(0x100, kind, data);
    let body = [kind.to_be_bytes().as_slice(), &variant].concat();
    tlv(0x101, u16::MAX, &body)
}
pub(super) fn node<'a>(data: &mut &'a [u8], kind: u16, tag: u16) -> Result<&'a [u8]> {
    let expected = [kind.to_be_bytes(), tag.to_be_bytes()];
    let (length, tail) = data
        .strip_prefix(expected.as_flattened())
        .and_then(|bytes| bytes.split_first_chunk::<4>())
        .context("unexpected SDK field")?;
    let (value, next) = tail
        .split_at_checked(u32::from_be_bytes(*length) as usize)
        .context("truncated SDK field")?;
    *data = next;
    Ok(value)
}

pub(super) fn branch(mut packet: &[u8], kind: u16) -> Result<&[u8]> {
    let mut root = node(&mut packet, 0x101, 0xffff)?;
    ensure!(
        packet.is_empty() && root.starts_with(&kind.to_be_bytes()),
        "invalid SDK root"
    );
    root = &root[2..];
    let data = node(&mut root, 0x100, kind)?;
    ensure!(root.is_empty(), "extra SDK branch");
    Ok(data)
}

pub(super) fn association(id: u32, server: bool, limit: u32) -> Vec<u8> {
    let fields: &[u32] = if server {
        &[id, limit]
    } else {
        &[id, 1, limit]
    };
    let mut bytes = Vec::with_capacity(12 * fields.len());
    for (index, field) in fields.iter().enumerate() {
        bytes.extend(tlv(3, index as u16, &field.to_be_bytes()));
    }
    media(if server { 4 } else { 0 }, &bytes)
}

pub(super) fn association_limit(packet: &[u8], id: u32, server: bool) -> Result<u32> {
    let (variant, last) = if server { (4, 1) } else { (0, 2) };
    let mut input = branch(packet, variant)?;
    let mut identity = None;
    let mut version = None;
    let mut size = None;
    while !input.is_empty() {
        let (&[_, _, high, low], _) = input.split_first_chunk::<4>().context("short SDK field")?;
        let tag = u16::from_be_bytes([high, low]);
        let destination = match tag {
            0 => &mut identity,
            1 if !server => &mut version,
            _ if tag == last => &mut size,
            _ => bail!("unexpected SDK field"),
        };
        let bytes = node(&mut input, 3, tag)?.try_into()?;
        ensure!(destination.is_none(), "duplicate SDK field");
        *destination = Some(u32::from_be_bytes(bytes));
    }
    ensure!(identity == Some(id) && id != 0, "SDK identity mismatch");
    ensure!(server || version == Some(1), "SDK version mismatch");
    let limit = size.context("missing SDK packet size")?;
    ensure!((32..=0xff00).contains(&limit), "invalid SDK packet size");
    Ok(limit)
}

const MAX_FRAGMENTS: u16 = 64;
const SDK_OVERHEAD: usize = 8 + 12 + 16; // v2 header, nonce, authentication tag

// Split the complete TLV record, not the UTF-8 or protobuf fields. Each
// fragment has its own nonce and tag and must fit the negotiated wire limit.
pub(super) fn application_packets(key: &[u8], payload: &[u8], limit: u32) -> Result<Vec<Vec<u8>>> {
    ensure!(
        (SDK_OVERHEAD + 1..=0xff00).contains(&(limit as usize)),
        "invalid SDK packet limit"
    );
    let plain = Zeroizing::new(media(1, &tlv(5, 0, payload)));
    ensure!(plain.len() <= 0xff00, "oversized SDK record");
    let capacity = limit as usize - SDK_OVERHEAD;
    let count = u16::try_from(plain.len().div_ceil(capacity))?;
    ensure!(count <= MAX_FRAGMENTS, "too many SDK fragments");
    let mut packets = Vec::with_capacity(count.into());
    for (index, part) in (0..count).zip(plain.chunks(capacity)) {
        let size = u16::try_from(SDK_OVERHEAD + part.len())?;
        let header = [0x8258, size, index, count].map(u16::to_be_bytes);
        let mut datagram = Vec::with_capacity(size.into());
        datagram.extend_from_slice(header.as_flattened());
        datagram.extend(seal(key, part)?);
        packets.push(datagram);
    }
    Ok(packets)
}

#[cfg(test)]
pub(super) fn application(key: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    Ok(application_packets(key, payload, 0xff00)?.remove(0))
}

// The two media header versions use the same authenticated record format.
fn fragment(packet: &[u8]) -> Result<(u16, u16, &[u8])> {
    let (&[version, mode, high, low], rest) = packet
        .split_first_chunk::<4>()
        .context("invalid SDK length")?;
    ensure!(
        rest.len() >= 28 && usize::from(u16::from_be_bytes([high, low])) == packet.len(),
        "invalid SDK length"
    );
    match (version, mode) {
        (0x81, 4) => Ok((0, 1, rest)),
        (0x82, 0x18 | 0x58) => {
            let (&[a, b, c, d], body) = rest
                .split_first_chunk::<4>()
                .context("invalid SDK length")?;
            Ok((u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]), body))
        }
        _ => bail!("unsupported SDK fragment"),
    }
}
#[derive(Default)]
pub(super) struct Fragments {
    expected: Option<(u16, u16)>,
    partial: Zeroizing<Vec<u8>>,
}
impl Fragments {
    pub(super) fn push(&mut self, key: &[u8], packet: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let (index, total, body) = fragment(packet)?;
        let expected = self.expected.unwrap_or((0, total));
        ensure!(
            expected == (index, total) && index < total && total <= MAX_FRAGMENTS,
            "inconsistent SDK fragments"
        );
        let bytes = open(key, body)?;
        ensure!(
            (1..=0xff00 - self.partial.len()).contains(&bytes.len()),
            "invalid SDK payload length"
        );
        if total == 1 {
            return Ok(Some(bytes));
        }
        self.partial.extend_from_slice(&bytes);
        let next = index + 1;
        self.expected = (next < total).then_some((next, total));
        Ok(self
            .expected
            .is_none()
            .then(|| std::mem::take(&mut self.partial)))
    }
}

#[cfg(test)]
pub(super) fn decrypt(key: &[u8], packet: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Fragments::default()
        .push(key, packet)?
        .context("incomplete SDK message")
}

pub(super) fn payload(plain: &[u8]) -> Result<&[u8]> {
    let mut data = branch(plain, 1)?;
    let content = node(&mut data, 5, 0)?;
    ensure!(data.is_empty(), "extra SDK payload");
    Ok(content)
}
