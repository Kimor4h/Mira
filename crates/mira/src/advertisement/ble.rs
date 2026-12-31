//! BLE service and manufacturer data from a single advertisement event.
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    num::NonZeroU16,
};

#[cfg(test)]
mod tests;

pub(crate) const COMPANY: u16 = 0x038f;
pub(crate) const SERVICE: u16 = 0xfcc0;
pub(crate) const UUID: &str = "0000fcc0-0000-1000-8000-00805f9b34fb";
pub(crate) const MAX_PACKET: usize = 1650;

#[derive(Default)]
pub(crate) struct Fragments {
    pub service: Vec<u8>,
    pub manufacturer: Vec<u8>,
}

impl Fragments {
    pub fn add_manufacturer(&mut self, company: u16, data: &[u8]) {
        if company == COMPANY && data.len() <= MAX_PACKET {
            self.manufacturer = data.to_vec();
        }
    }

    pub fn add_service(&mut self, uuid: &str, data: &[u8]) {
        if data.len() <= MAX_PACKET
            && (uuid.eq_ignore_ascii_case(UUID)
                || (uuid.len() == 4 && u16::from_str_radix(uuid, 16) == Ok(SERVICE)))
        {
            self.service = data.to_vec();
        }
    }

    pub fn decode(mut self) -> Option<Advertisement> {
        // Manufacturer data is a continuation, never a standalone header.
        if self.service.is_empty() {
            return None;
        }
        let second = match self.manufacturer.as_slice() {
            [] => &[][..],
            [n, 0x12, rest @ ..] => rest.get(..usize::from(*n).min(rest.len()))?,
            _ => return None,
        };
        if self.service.len().checked_add(second.len())? > MAX_PACKET {
            return None;
        }
        let checksum = !second.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
        self.service.extend_from_slice(second);
        parse(&mut self.service, checksum)
    }
}

#[derive(Default, PartialEq, Eq)]
pub(crate) struct Advertisement {
    pub kind: u8,
    pub id: [u8; 4],
    pub screen_on: bool,
    pub name_hidden: bool,
    pub account_hash: Option<[u8; 2]>,
    pub group_id: Option<u16>,
    pub no_group_id: Option<[u8; 3]>,
    pub state_version: Option<u16>,
    pub name: Option<String>,
    pub address: Option<SocketAddrV4>,
}

// Optional identifiers have fixed filter offsets on air. Move the displaced
// two-byte chunks back behind them, but only when the entire layout is known.
fn normalize(bytes: &mut [u8], flags: u16) -> bool {
    let mut boundary = if flags & 4 != 0 { 14 } else { 11 };
    for (bit, later, start) in [(2, 4, 9), (1, 6, 7)] {
        if flags & bit == 0 && flags & later != 0 {
            if bytes.len() < boundary + 2 {
                return false;
            }
            bytes[start..boundary].rotate_left(2);
            boundary -= 2;
        }
    }
    true
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (chunk, tail) = bytes.split_first_chunk()?;
    *bytes = tail;
    Some(*chunk)
}

fn parse(bytes: &mut [u8], checksum: u8) -> Option<Advertisement> {
    let [hi, lo, kind, a, b, c, d] = *bytes.first_chunk::<7>()?;
    let flags = u16::from_be_bytes([hi, lo]);
    let name_hidden = flags & 8 != 0;
    let mut ad = Advertisement {
        kind,
        id: [a, b, c, d],
        screen_on: flags & 0x40 != 0,
        name_hidden,
        ..Default::default()
    };
    if !normalize(bytes, flags) {
        return Some(ad);
    }
    let mut fields = bytes.get(7..)?;
    if flags & 1 != 0 {
        ad.account_hash = Some(take(&mut fields)?);
    }
    if flags & 2 != 0 {
        ad.group_id = Some(u16::from_be_bytes(take(&mut fields)?));
    }
    if flags & 4 != 0 {
        ad.no_group_id = Some(take(&mut fields)?);
    }
    while let Some((&h, rest)) = fields.split_first() {
        if h < 0xa0 {
            let value;
            (value, fields) = rest.split_at_checked((h & 15).into())?;
            match h >> 4 {
                0 => presence(value, checksum)?,
                1 if value.len() > 4 => return None,
                3 if value.len() > 8 => return None,
                2 if flags & 8 == 0 => {
                    ad.name = Some(super::decode_name(value)?)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                }
                _ => (),
            }
        } else {
            let (&control, rest) = rest.split_first()?;
            let long = flags & 0x100 != 0;
            let len = if long { control } else { control >> 4 };
            let value;
            (value, fields) = rest.split_at_checked(len.into())?;
            if h == 0xa3 {
                let (&info, ext) = if long {
                    value.split_first()?
                } else {
                    (&control, value)
                };
                if ad.state_version.is_some() {
                    return None;
                }
                match info & 15 {
                    0 | 1 => {
                        ad.state_version = Some(u16::from_le_bytes(*ext.first_chunk()?));
                        if info & 15 == 1 {
                            let [_, _, a, b, c, d, hi, lo] = *ext.first_chunk::<8>()?;
                            let ip = Ipv4Addr::new(a, b, c, d);
                            if ip.is_private()
                                && let Some(port) = NonZeroU16::new(u16::from_be_bytes([hi, lo]))
                            {
                                ad.address = Some(SocketAddrV4::new(ip, port.get()));
                            }
                        }
                    }
                    _ => (),
                }
            }
        }
    }
    Some(ad)
}

fn presence(value: &[u8], checksum: u8) -> Option<()> {
    let (&mask, mut rest) = value.split_first()?;
    for (bit, width) in [(1, 1), (2, 1), (4, 1), (8, 2), (16, 1)] {
        if mask & bit != 0 {
            let field;
            (field, rest) = rest.split_at_checked(width)?;
            if bit == 4 && field != [checksum] {
                return None;
            }
        }
    }
    Some(())
}
