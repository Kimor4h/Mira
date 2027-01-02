//! Bounded universalClipboard topics and text offers for Lyra messages.
use super::wire::{self, Field, integer, message};

#[cfg(test)]
pub(crate) use crate::clipboard_data::MAX_TEXT;
#[cfg(test)]
use crate::clipboard_data::valid_text;
use crate::clipboard_data::{MAX_INLINE_TEXT, inline_text};
const CLIPBOARD_TOPIC: u8 = 2;
const MAX_PACKET: usize = 131_072;
const MAX_TOPICS: usize = 256;
pub(super) const MIME_TEXT: u8 = 236;
const MIME_JPEG: u8 = 155;
const MIME_PNG: u8 = 157;
const MIME_BOTH: u8 = 239;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Query {
    pub sequence: u8,
    pub item: u8,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClipboardEvent {
    Text(String),
    Fetch(Query),
    Image(Query),
    File(Query, String),
    Unsupported,
}

#[derive(Debug, PartialEq, Eq)]
struct Topic<'a> {
    id: u8,
    base: &'a [u8],
    extension: &'a [u8],
}

impl Topic<'_> {
    fn short_text(&self) -> Option<&str> {
        let (CLIPBOARD_TOPIC, [flags, MIME_TEXT]) = (self.id, self.base) else {
            return None;
        };
        let text = std::str::from_utf8(self.extension).ok()?;
        (flags & 1 == 0 && inline_text(text)).then_some(text)
    }
    fn event(&self) -> ClipboardEvent {
        if let Some(text) = self.short_text() {
            return ClipboardEvent::Text(text.into());
        }
        let Some((&flags, types)) = self.base.split_first() else {
            return ClipboardEvent::Unsupported;
        };
        let advanced = flags & 1 != 0;
        let query = |item| Query {
            sequence: flags >> 1,
            item,
        };
        match types {
            [MIME_PNG] if advanced || crate::clipboard_data::png_name(self.extension) => {
                return ClipboardEvent::Image(query(0));
            }
            // HyperOS Notes also publishes named JPEG files without the advanced bit.
            [code] if advanced || *code == MIME_JPEG => {
                if let Ok(name) = std::str::from_utf8(self.extension)
                    && crate::clipboard_data::kind(name).is_some_and(|kind| kind.code == *code)
                {
                    return ClipboardEvent::File(query(0), name.into());
                }
            }
            [MIME_TEXT] if (1..=MAX_INLINE_TEXT).contains(&self.extension.len()) => {
                return ClipboardEvent::Unsupported;
            }
            _ => {}
        }
        match types
            .iter()
            .position(|code| matches!(*code, MIME_TEXT | MIME_BOTH))
        {
            Some(index) => ClipboardEvent::Fetch(query(index as u8)),
            None => ClipboardEvent::Unsupported,
        }
    }
}
fn topic_length(input: &mut &[u8]) -> Option<usize> {
    let low = input.split_off_first()?;
    if *low < 128 {
        return Some((*low).into());
    }
    let high = *input.split_off_first()?;
    (high < 128).then_some(usize::from(high) * 128 + usize::from(low & 127))
}
fn registration(data: &[u8]) -> Option<&[u8]> {
    let (header, name) = data.split_first_chunk::<3>()?;
    name.get(..usize::from(header[2]))
}
fn decode(packet: &[u8]) -> Option<Vec<Topic<'_>>> {
    let mut rest = packet.strip_prefix(&[0])?;
    if rest.is_empty() || packet.len() > MAX_PACKET {
        return None;
    }
    let mut records = Vec::new();
    while !rest.is_empty() && records.len() < MAX_TOPICS {
        let id = *rest.split_off_first()?;
        let width = usize::from(*rest.split_off_first()? >> 4);
        let base = rest.split_off(..width)?;
        let size = topic_length(&mut rest)?;
        let extension = rest.split_off(..size)?;
        if id == 255 {
            registration(extension)?;
        }
        records.push(Topic {
            id,
            base,
            extension,
        });
    }
    rest.is_empty().then_some(records)
}
pub(super) fn clipboard_event(payload: &[u8]) -> Option<ClipboardEvent> {
    let envelope = payload.strip_prefix(&[1])?;
    if !wire::fields(envelope)?.contains(&Field::Integer(1, 4)) {
        return None;
    }
    let data = [8, 1].into_iter().try_fold(envelope, wire::bytes_field)?;
    let mut alias = false;
    let mut selected = None;
    for topic in decode(data)? {
        match topic.id {
            255 => {
                alias = topic.extension.starts_with(&[0, CLIPBOARD_TOPIC])
                    && registration(topic.extension)? == b"topic.name:universalClipboard"
            }
            254 if alias => {
                selected = Some(Topic {
                    id: CLIPBOARD_TOPIC,
                    ..topic
                })
            }
            CLIPBOARD_TOPIC => selected = Some(topic),
            _ => {}
        }
    }
    Some(selected?.event())
}

// The desktop advanced bit and the inline limit are independent. An empty
// extension already requests lazy delivery; never send a truncated preview.
const ADVANCED_TEXT: usize = 20 * 1024;

pub(super) fn offer_payload(sequence: u8, bytes: usize) -> Vec<u8> {
    encode_topic(sequence, bytes >= ADVANCED_TEXT, MIME_TEXT, &[])
}

pub(super) fn file_payload(sequence: u8, name: &str) -> Option<Vec<u8>> {
    Some(encode_topic(
        sequence,
        true,
        crate::clipboard_data::kind(name)?.code,
        name.as_bytes(),
    ))
}

pub(super) fn image_payload(sequence: u8, name: &[u8]) -> Vec<u8> {
    encode_topic(sequence, true, MIME_PNG, name)
}

/// Encode one inline UTF-8 text item inside its networking module envelope.
/// Callers must encrypt the result with the authenticated session key.
pub(super) fn text_payload(text: &str, sequence: u8) -> Option<Vec<u8>> {
    if !inline_text(text) {
        return None;
    }
    Some(encode_topic(sequence, false, MIME_TEXT, text.as_bytes()))
}

fn encode_topic(sequence: u8, advanced: bool, mime: u8, data: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(data.len() + 7);
    packet.extend([0, CLIPBOARD_TOPIC, 32 + sequence % 16]);
    packet.extend([sequence.wrapping_mul(2) + u8::from(advanced), mime]);
    let size = data.len();
    match size {
        0..=127 => packet.push(size as u8),
        _ => packet.extend([128 | (size as u8 & 127), (size / 128) as u8]),
    }
    packet.extend_from_slice(data);
    [vec![1], integer(1, 4), message(8, &message(1, &packet))].concat()
}

#[cfg(test)]
mod tests;
