//! Inspect formats and perform conditional writes under one Windows clipboard lock.
mod dib;
use super::{
    Backend, ClipboardError, MAX_PNG, Picture, Stamp, Write, picture::png_length, replace_checked,
};
use clipboard_win::{Clipboard, formats, is_format_avail, raw, register_format, seq_num};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

pub(super) struct SystemClipboard {
    formats: Formats,
}

struct Formats {
    limit: usize,
    skip: [u32; 4],
    permissions: [u32; 2],
}

impl Formats {
    fn register(limit: usize) -> Option<Self> {
        // Treat Xiaomi's own clipboard formats as already handled. Do not
        // publish those markers ourselves or interpret their private payloads.
        Some(Self {
            limit,
            skip: [
                formats::CF_HDROP,
                register_format("mi_data")?.get(),
                register_format("mi_data_from_phone")?.get(),
                register_format("ExcludeClipboardContentFromMonitorProcessing")?.get(),
            ],
            permissions: [
                register_format("CanUploadToCloudClipboard")?.get(),
                register_format("CanIncludeInClipboardHistory")?.get(),
            ],
        })
    }

    fn read_text(
        &self,
        available: impl Fn(u32) -> bool,
        read: impl Fn(u32, &mut [u8]) -> Option<usize>,
    ) -> Result<String, ClipboardError> {
        if !available(formats::CF_UNICODETEXT) {
            return Err(ClipboardError::ContentNotAvailable);
        }
        self.check_permissions(&available, &read)?;
        self.unicode(read)
    }

    fn check_permissions(
        &self,
        available: impl Fn(u32) -> bool,
        read: impl Fn(u32, &mut [u8]) -> Option<usize>,
    ) -> Result<(), ClipboardError> {
        if self.skip.iter().any(|&id| available(id)) {
            return Err(ClipboardError::ContentNotAvailable);
        }
        // These Windows formats carry DWORDs. An unreadable opt-out
        // must not silently turn into permission to send text.
        for &id in &self.permissions {
            let mut bytes = [0; 4];
            if available(id)
                && (read(id, &mut bytes) != Some(bytes.len()) || u32::from_le_bytes(bytes) != 1)
            {
                return Err(ClipboardError::ContentNotAvailable);
            }
        }
        Ok(())
    }

    fn unicode(
        &self,
        read: impl Fn(u32, &mut [u8]) -> Option<usize>,
    ) -> Result<String, ClipboardError> {
        // Each UTF-16 code unit contributes at least one UTF-8 byte. Include
        // room for the terminator without allocating the entire source object.
        let mut bytes = vec![0; (self.limit + 1) * 2];
        let count = read(formats::CF_UNICODETEXT, &mut bytes).ok_or(ClipboardError::Unavailable)?;
        decode_text(&bytes[..count])
    }
}

impl SystemClipboard {
    pub(super) fn new(limit: usize) -> Result<Self, ClipboardError> {
        Ok(Self {
            formats: Formats::register(limit).ok_or(ClipboardError::Unavailable)?,
        })
    }

    fn read_locked(&self, _lock: &Clipboard) -> Result<String, ClipboardError> {
        self.formats
            .read_text(is_format_avail, |id, buffer| raw::get(id, buffer).ok())
    }
}

impl Backend for SystemClipboard {
    fn revision(&self) -> Option<NonZeroU32> {
        seq_num()
    }

    fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
        let _lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        if !is_format_avail(formats::CF_HDROP) {
            return Err(ClipboardError::ContentNotAvailable);
        }
        // CF_HDROP is the only exception to the normal exclusion list. Never
        // fall back to text or pixels for a private or malformed file list.
        self.formats
            .check_permissions(
                |id| id != formats::CF_HDROP && is_format_avail(id),
                |id, buf| raw::get(id, buf).ok(),
            )
            .map_err(|_| ClipboardError::Unsupported)?;
        let size = raw::size(formats::CF_HDROP)
            .ok_or(ClipboardError::Unavailable)?
            .get();
        if size > 66 * 1024 {
            return Err(ClipboardError::Unsupported);
        }
        let mut bytes = vec![0; size];
        let n = raw::get(formats::CF_HDROP, &mut bytes).map_err(|_| ClipboardError::Unavailable)?;
        single_drop(&bytes[..n]).ok_or(ClipboardError::Unsupported)
    }
    fn replace_file(&mut self, path: &Path, stamp: Stamp) -> Result<Write, ClipboardError> {
        let Stamp::Revision(expected) = stamp else {
            return Ok(Write::Stale);
        };
        let path = path.to_str().ok_or(ClipboardError::Unsupported)?;
        let _lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        if seq_num() != Some(expected) {
            return Ok(Write::Stale);
        }
        raw::set_file_list_with(&[path], clipboard_win::options::DoClear)
            .map_err(|_| ClipboardError::Unavailable)?;
        Ok(seq_num().map_or(Write::Written, Write::Updated))
    }
    fn get_image(&mut self) -> Result<Picture, ClipboardError> {
        let lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        self.formats
            .check_permissions(is_format_avail, |id, buf| raw::get(id, buf).ok())?;
        if is_format_avail(formats::CF_UNICODETEXT) {
            return Err(ClipboardError::ContentNotAvailable);
        }
        let png = register_format("PNG")
            .ok_or(ClipboardError::Unavailable)?
            .get();
        let format = [png, formats::CF_DIBV5, formats::CF_DIB]
            .into_iter()
            .find(|&id| is_format_avail(id))
            .ok_or(ClipboardError::ContentNotAvailable)?;
        let size = raw::size(format).ok_or(ClipboardError::Unavailable)?.get();
        if size
            > if format == png {
                MAX_PNG + 64
            } else {
                36 * 1024 * 1024
            }
        {
            return Err(ClipboardError::Unsupported);
        }
        let mut data = zeroize::Zeroizing::new(vec![0; size]);
        let n = raw::get(format, &mut data).map_err(|_| ClipboardError::Unavailable)?;
        drop(lock);
        let bytes = &data[..n];
        if format == png {
            png_length(bytes).and_then(|len| Picture::decode(&bytes[..len]))
        } else {
            dib::decode(bytes)
        }
        .ok_or(ClipboardError::Unsupported)
    }

    fn replace_image(&mut self, image: &Picture, stamp: Stamp) -> Result<Write, ClipboardError> {
        let Stamp::Revision(expected) = stamp else {
            return Ok(Write::Stale);
        };
        let bytes = dib::encode(image);
        let _lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        if seq_num() != Some(expected) {
            return Ok(Write::Stale);
        }
        raw::set(formats::CF_DIBV5, &bytes).map_err(|_| ClipboardError::Unavailable)?;
        Ok(seq_num().map_or(Write::Written, Write::Updated))
    }

    fn get_text(&mut self) -> Result<String, ClipboardError> {
        let lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        self.read_locked(&lock)
    }

    fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
        let lock = Clipboard::new_attempts(5).map_err(|_| ClipboardError::Unavailable)?;
        // Reading delayed-rendered data can itself advance the sequence.
        let current = self.read_locked(&lock);
        let result = replace_checked(current, seq_num(), stamp, text, |value| {
            raw::set_string(value).map_err(|_| ClipboardError::Unavailable)
        })?;
        Ok(match result {
            Write::Written => seq_num().map_or(Write::Written, Write::Updated),
            other => other,
        })
    }
}

// A Unicode DROPFILES header followed by one double-NUL-terminated path.
fn single_drop(bytes: &[u8]) -> Option<PathBuf> {
    let offset = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    if offset < 20 || offset % 2 != 0 || bytes.get(16..20)? == [0; 4] {
        return None;
    }
    let (units, _) = bytes.get(offset..)?.as_chunks::<2>();
    let end = units.iter().position(|u| *u == [0; 2])?;
    if end == 0 || *units.get(end + 1)? != [0; 2] {
        return None;
    }
    Some(PathBuf::from(decode_text(&bytes[offset..]).ok()?))
}

fn decode_text(bytes: &[u8]) -> Result<String, ClipboardError> {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().copied().map(u16::from_le_bytes);
    let end = units
        .clone()
        .position(|unit| unit == 0)
        .ok_or(ClipboardError::Unsupported)?;
    char::decode_utf16(units.take(end))
        .collect::<Result<String, _>>()
        .map_err(|_| ClipboardError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::clipboard_data::MAX_INLINE_TEXT;
    #[test]
    fn single_unicode_drop_requires_complete_terminators() {
        let mut raw = vec![0; 20];
        raw[0] = 20;
        raw[16] = 1;
        let path = r"D:\共享\示例.txt";
        raw.extend(path.encode_utf16().flat_map(u16::to_le_bytes));
        raw.extend([0; 2]);
        assert!(single_drop(&raw).is_none());
        raw.extend([0; 2]);
        assert_eq!(single_drop(&raw).unwrap(), Path::new(path));
        let n = raw.len();
        raw[n - 2] = 1;
        raw.extend([0; 4]);
        assert!(single_drop(&raw).is_none());
        raw[0] = 1;
        assert!(single_drop(&raw).is_none());
    }
    const FORMATS: Formats = Formats {
        limit: MAX_INLINE_TEXT,
        skip: [formats::CF_HDROP, 101, 102, 103],
        permissions: [104, 105],
    };

    #[test]
    fn exclusions_block_text_before_any_content_is_read() {
        fn no_read(_: u32, _: &mut [u8]) -> Option<usize> {
            panic!("must not request clipboard data");
        }
        let skipped = Err(ClipboardError::ContentNotAvailable);
        assert_eq!(FORMATS.read_text(|_| false, no_read), skipped);
        for blocked in FORMATS.skip {
            assert_eq!(
                FORMATS.read_text(|id| id == formats::CF_UNICODETEXT || id == blocked, no_read),
                skipped
            );
        }
        for permission in FORMATS.permissions {
            let available = |id| id == formats::CF_UNICODETEXT || id == permission;
            for count in [None, Some(1), Some(4)] {
                let result = FORMATS.read_text(available, |id, buf| {
                    assert_eq!(id, permission);
                    buf[0] = u8::from(count == Some(1));
                    count
                });
                assert_eq!(result, skipped);
            }
        }
    }

    #[test]
    fn allowed_text_uses_a_bounded_read_and_requires_both_flags_when_present() {
        let available = |id| id == formats::CF_UNICODETEXT || FORMATS.permissions.contains(&id);
        for allow_history in [false, true] {
            let result = FORMATS.read_text(available, |id, buf| {
                if id == formats::CF_UNICODETEXT {
                    assert!(allow_history);
                    assert_eq!(buf.len(), (MAX_INLINE_TEXT + 1) * 2);
                    buf[..4].copy_from_slice(&[b'x', 0, 0, 0]);
                } else {
                    buf.copy_from_slice(&u32::from(id == 104 || allow_history).to_le_bytes());
                }
                Some(4)
            });
            if allow_history {
                assert_eq!(result.unwrap(), "x");
            } else {
                assert_eq!(result, Err(ClipboardError::ContentNotAvailable));
            }
        }
        let text_only = |id| id == formats::CF_UNICODETEXT;
        assert_eq!(
            FORMATS.read_text(text_only, |_, _| None),
            Err(ClipboardError::Unavailable)
        );
        assert_eq!(
            FORMATS.read_text(text_only, |_, buf| {
                buf.fill(65);
                Some(buf.len())
            }),
            Err(ClipboardError::Unsupported)
        );
    }

    #[test]
    fn reads_only_complete_terminated_utf16() {
        let encode = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert_eq!(decode_text(&encode("测试📋\0padding")).unwrap(), "测试📋");
        let limit = "x".repeat(MAX_INLINE_TEXT);
        assert_eq!(decode_text(&encode(&format!("{limit}\0"))).unwrap(), limit);
        for invalid in [encode("truncated"), vec![0, 0xd8, 0, 0], vec![65, 0, 0]] {
            assert_eq!(decode_text(&invalid), Err(ClipboardError::Unsupported));
        }
    }
}
