//! Clipboard values and limits shared by local adapters and the wire protocol.
use sha2::{Digest, Sha256};
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stamp {
    Empty,
    File([u8; 32]),
    Revision(NonZeroU32),
    Digest([u8; 32]),
    Image([u8; 32]),
}

pub(crate) const MAX_INLINE_TEXT: usize = 3072;
// Leave room for protobuf, TLV and authenticated framing in one u16-sized message.
pub(crate) const MAX_TEXT: usize = 60 * 1024;
/// Embedded NULs would truncate the text on Windows and echo the prefix.
pub(crate) fn inline_text(text: &str) -> bool {
    text.len() <= MAX_INLINE_TEXT && valid_text(text)
}

pub(crate) fn valid_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TEXT && !text.contains('\0')
}

/// A PNG display name is metadata only, never a filesystem path.
pub(crate) fn png_name(name: &[u8]) -> bool {
    let Ok(label) = std::str::from_utf8(name) else {
        return false;
    };
    let Some((stem, extension)) = label.rsplit_once('.') else {
        return false;
    };
    label.len() <= 240
        && !stem.is_empty()
        && extension.eq_ignore_ascii_case("png")
        && !stem.contains([':', '/', '\\'])
        && !stem.contains(char::is_control)
}

pub(crate) const MAX_FILE: usize = 4 * 1024 * 1024;
// The type codes refer to files. In particular 189 is not inline text (236).
// Keep PNG exclusively on the pixel clipboard path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Kind {
    pub code: u8,
    pub mime: &'static [u8],
}

pub(crate) fn kind(name: &str) -> Option<Kind> {
    if name.len() > 240
        || name.starts_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '%'])
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let stem = name.split('.').next()?.trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|n| {
            n.chars().count() == 1
                && n.contains([
                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                ])
        })
    }) {
        return None;
    }
    let (_, suffix) = name.rsplit_once('.')?;
    let extension = if suffix.eq_ignore_ascii_case("jpg") {
        "jpeg"
    } else {
        suffix
    };
    FILE_FORMATS
        .iter()
        .find(|(key, _, _)| extension.eq_ignore_ascii_case(key))
        .map(|&(_, code, mime)| Kind { code, mime })
}

// Wire identifiers describe file attachments, including text files. Inline text
// and clipboard pixels travel as distinct topics.
const FILE_FORMATS: [(&str, u8, &[u8]); 9] = [
    (
        "docx",
        36,
        b"application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("jpeg", 155, b"image/jpeg"),
    ("mp3", 138, b"audio/mpeg"),
    ("mp4", 222, b"video/mp4"),
    ("pdf", 11, b"application/pdf"),
    (
        "pptx",
        42,
        b"application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("txt", 189, b"text/plain"),
    (
        "xlsx",
        39,
        b"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("zip", 18, b"application/zip"),
];

pub(crate) fn hash_text(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}
