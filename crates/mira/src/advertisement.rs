//! Xiaomi Lyra DNS-SD TXT format.
pub(crate) mod ble;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::num::NonZeroU16;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Advertisement {
    pub id: [u8; 4],
    pub kind: u8,
    pub name: Option<String>,
    pub name_hidden: bool,
    pub port: Option<NonZeroU16>,
}

pub(crate) fn decode(txt: &[u8]) -> Option<Advertisement> {
    // Bound the payload before allocating the Base64 output buffer.
    if txt.len() > 4096 {
        return None;
    }
    parse(&STANDARD.decode(txt).ok()?)
}

fn parse(data: &[u8]) -> Option<Advertisement> {
    let (header, payload) = data.split_first_chunk::<7>()?;
    let flags = header[1]; // All defined options occupy the low byte.
    let name_hidden = flags & 8 != 0;
    let prefix = 2 * (flags & 3).count_ones() as usize + if flags & 4 != 0 { 3 } else { 0 };
    let mut fields = payload.get(prefix..)?;
    let mut label = None;
    let mut port = 0;
    while !fields.is_empty() {
        let (&[tag, width], tail) = fields.split_first_chunk::<2>()?;
        let (value, remaining) = tail.split_at_checked(width.into())?;
        fields = remaining;
        match (tag, value) {
            (0, _) => validate_presence_fields(value)?,
            (2, _) if !name_hidden => label = Some(decode_name(value)?),
            (10, [mask, high, low, ..]) if mask & 1 == 1 => {
                port = u16::from_be_bytes([*high, *low])
            }
            _ => continue,
        }
    }
    Some(Advertisement {
        kind: header[2],
        id: header[3..].try_into().ok()?,
        name: label.filter(|name| !name.is_empty()).map(str::to_owned),
        name_hidden,
        port: NonZeroU16::new(port),
    })
}

fn validate_presence_fields(value: &[u8]) -> Option<()> {
    let (&mask, mut remaining) = value.split_first()?;
    // Only known fields consume bytes. Allow future extensions after them.
    for (flag, width) in [(0x01, 1), (0x08, 2), (0x10, 1)] {
        if mask & flag != 0 {
            remaining = remaining.get(width..)?;
        }
    }
    Some(())
}

fn decode_name(value: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(value).ok()?;
    if name
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    Some(name.trim())
}
