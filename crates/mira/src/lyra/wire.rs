//! Bounded protobuf-like field coding and KCP framing used during Lyra negotiation.
#[derive(Debug, PartialEq, Eq)]
pub enum Field<'a> {
    Integer(u32, u64),
    Bytes(u32, &'a [u8]),
}
// Width-delimited reads leave the unconsumed suffix available for nested records.
fn take<'a>(rest: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(count)?;
    *rest = tail;
    Some(head)
}
fn unsigned(rest: &mut &[u8]) -> Option<u64> {
    let width = rest.iter().take(10).position(|byte| byte & 128 == 0)? + 1;
    let encoded = take(rest, width)?;
    if width == 10 && encoded[9] > 1 {
        return None;
    }
    Some(
        encoded
            .iter()
            .rev()
            .fold(0, |value, byte| value << 7 | u64::from(byte & 127)),
    )
}
fn append_number(bytes: &mut Vec<u8>, value: u64) {
    let bits = (64 - value.leading_zeros()).max(1);
    let groups = bits.div_ceil(7);
    for index in 0..groups {
        let digit = ((value >> (7 * index)) & 127) as u8;
        bytes.push(if index + 1 == groups {
            digit
        } else {
            digit | 128
        });
    }
}
fn prefix(id: u32, wire_type: u64, value: u64) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(15);
    append_number(&mut encoded, u64::from(id) * 8 + wire_type);
    append_number(&mut encoded, value);
    encoded
}
pub(crate) fn integer(id: u32, value: u64) -> Vec<u8> {
    prefix(id, 0, value)
}
pub(crate) fn message(id: u32, value: &[u8]) -> Vec<u8> {
    let mut bytes = prefix(id, 2, value.len() as u64);
    bytes.extend_from_slice(value);
    bytes
}
fn read_field<'a>(rest: &mut &'a [u8]) -> Option<Field<'a>> {
    let tag = u32::try_from(unsigned(rest)?).ok()?;
    let id = tag >> 3;
    if id == 0 {
        return None;
    }
    let width = match tag & 7 {
        0 => return Some(Field::Integer(id, unsigned(rest)?)),
        1 => 8,
        2 => usize::try_from(unsigned(rest)?).ok()?,
        5 => 4,
        _ => return None,
    };
    Some(Field::Bytes(id, take(rest, width)?))
}
pub fn fields(input: &[u8]) -> Option<Vec<Field<'_>>> {
    fields_with_limit(input, 128 * 1024)
}
pub(crate) fn fields_with_limit(mut input: &[u8], maximum: usize) -> Option<Vec<Field<'_>>> {
    if input.len() > maximum {
        return None;
    }
    let mut records = Vec::new();
    while !input.is_empty() && records.len() < 1024 {
        records.push(read_field(&mut input)?);
    }
    input.is_empty().then_some(records)
}
pub(crate) fn bytes_field(input: &[u8], id: u32) -> Option<&[u8]> {
    let mut found = None;
    for field in fields(input)? {
        if let Field::Bytes(number, data) = field
            && number == id
        {
            found = Some(data);
        }
    }
    found
}
pub(crate) fn sync_request_with_auth(
    device_id: u32,
    connection: u32,
    now_ms: u64,
    auth: Option<&[u8]>,
) -> Vec<u8> {
    let identity = [
        message(2, format!("{device_id:08X}").as_bytes()),
        integer(3, 1),
        message(4, &device_id.to_be_bytes()),
        integer(5, 14),
        message(6, b"Mira"),
        message(11, std::env::consts::OS.as_bytes()),
        message(12, &integer(1, 1)),
    ]
    .concat();
    let request = [
        integer(1, now_ms),
        message(2, &identity),
        integer(3, 256),
        auth.map(|data| message(4, data)).unwrap_or_default(),
    ]
    .concat();
    let link = [
        integer(1, connection.into()),
        integer(2, 1),
        message(3, &request),
    ]
    .concat();
    let payload = message(2, &message(2, &link));
    let size = ((4 + payload.len()) as u16).to_be_bytes();
    [&[9, 4][..], &size, &payload].concat()
}
pub fn device_info(input: &[u8]) -> Option<Vec<Field<'_>>> {
    let [9, 4, hi, lo, payload @ ..] = input else {
        return None;
    };
    if usize::from(u16::from_be_bytes([*hi, *lo])) != input.len() {
        return None;
    }
    let link = [2, 2].into_iter().try_fold(payload, bytes_field)?;
    if fields(link)?.contains(&Field::Integer(2, 2)) {
        let device = [4, 2].into_iter().try_fold(link, bytes_field)?;
        fields(device)
    } else {
        None
    }
}
pub struct Segment<'a> {
    pub command: u8,
    pub fragment: u8,
    pub timestamp: u32,
    pub sequence: u32,
    pub body: &'a [u8],
}
const CONVERSATION: u32 = 0x1234_5678;
fn word(input: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(take(input, 4)?.try_into().ok()?))
}
fn read_segment<'a>(input: &mut &'a [u8]) -> Option<Segment<'a>> {
    if word(input)? != CONVERSATION {
        return None;
    }
    let [command @ 81..=84, fragment, _, _] = take(input, 4)? else {
        return None;
    };
    let timestamp = word(input)?;
    let sequence = word(input)?;
    let _next = word(input)?;
    let size = word(input)? as usize;
    Some(Segment {
        command: *command,
        fragment: *fragment,
        timestamp,
        sequence,
        body: take(input, size)?,
    })
}
pub fn segments(mut input: &[u8]) -> Option<Vec<Segment<'_>>> {
    if !(1..=u16::MAX as usize).contains(&input.len()) {
        return None;
    }
    std::iter::from_fn(|| (!input.is_empty()).then(|| read_segment(&mut input))).collect()
}
pub fn packet(command: u8, timestamp: u32, sequence: u32, next: u32, body: &[u8]) -> Vec<u8> {
    let header = [
        CONVERSATION,
        u32::from_le_bytes([command, 0, 128, 0]),
        timestamp,
        sequence,
        next,
        body.len() as u32,
    ]
    .map(u32::to_le_bytes);
    [header.as_flattened(), body].concat()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn integer_width_and_length_delimiters_are_checked() {
        let max = [vec![8], vec![255; 9], vec![1]].concat();
        assert_eq!(fields(&max), Some(vec![Field::Integer(1, u64::MAX)]));
        for last in 2..=255 {
            let mut overflow = max.clone();
            overflow[10] = last;
            assert_eq!(fields(&overflow), None);
        }
        assert_eq!(fields(&[0]), None);
        let mut impossible = max;
        impossible[0] = 10;
        assert_eq!(fields(&impossible), None);
        for available in 0..3 {
            let short = [10, 3, 1, 2, 3];
            assert_eq!(fields(&short[..2 + available]), None);
        }
    }

    #[test]
    fn datagram_matches_little_endian_layout_and_requires_complete_suffix() {
        let body = b"mira!";
        let mut bytes = vec![
            0x78, 0x56, 0x34, 0x12, 81, 0, 128, 0, 4, 3, 2, 1, 9, 0, 0, 0, 7, 0, 0, 0, 5, 0, 0, 0,
        ];
        bytes.extend(body);
        assert_eq!(packet(81, 0x01020304, 9, 7, body), bytes);
        let size = bytes.len();
        let single = segments(&bytes).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(
            (single[0].body, single[0].timestamp),
            (body.as_slice(), 0x01020304)
        );
        bytes.extend(packet(82, 19, 9, 10, &[]));
        for end in 0..bytes.len() {
            assert_eq!(segments(&bytes[..end]).is_some(), end == size);
        }
        let batch = segments(&bytes).unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[1].command, 82);
    }

    #[test]
    fn decoders_tolerate_arbitrary_inputs_at_every_small_size() {
        use sha2::{Digest, Sha256};
        let mut sample = Vec::new();
        for length in 0_u32..2048 {
            sample.extend(Sha256::digest(length.to_le_bytes()));
            let bytes = &sample[sample.len() - length as usize..];
            if let Some(records) = fields(bytes) {
                assert!(records.len() <= 1024);
            }
            if let Some(parts) = segments(bytes) {
                assert_eq!(
                    parts.iter().map(|part| 24 + part.body.len()).sum::<usize>(),
                    bytes.len()
                );
            }
            if device_info(bytes).is_some() {
                assert!(bytes.starts_with(&[9, 4]));
            }
        }
    }
}
