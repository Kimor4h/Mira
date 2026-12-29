//! Platform clipboard contract and conditional writes.
use super::{Picture, Stamp, files, hash_text};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClipboardError {
    ContentNotAvailable,
    Unsupported,
    Unavailable,
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for ClipboardError {}

pub(super) trait Backend {
    /// An OS change counter, independent of the Lyra message sequence.
    fn revision(&self) -> Option<NonZeroU32> {
        None
    }

    fn get_image(&mut self) -> Result<Picture, ClipboardError> {
        Err(ClipboardError::ContentNotAvailable)
    }
    fn replace_image(&mut self, _image: &Picture, _stamp: Stamp) -> Result<Write, ClipboardError> {
        Err(ClipboardError::Unsupported)
    }
    fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
        Err(ClipboardError::ContentNotAvailable)
    }
    fn replace_file(&mut self, _path: &Path, _stamp: Stamp) -> Result<Write, ClipboardError> {
        Err(ClipboardError::Unsupported)
    }
    fn stamp(&mut self, images: bool, files: bool) -> Result<Stamp, ClipboardError> {
        if let Some(rev) = self.revision() {
            return Ok(Stamp::Revision(rev));
        }
        if files {
            match self.get_file() {
                Ok(path) => return Ok(Stamp::File(files::path_hash(&path))),
                Err(ClipboardError::ContentNotAvailable) => (),
                Err(error) => return Err(error),
            }
        }
        match self.get_text() {
            Ok(text) => Ok(Stamp::Digest(hash_text(&text))),
            Err(ClipboardError::ContentNotAvailable) if images => match self.get_image() {
                Ok(image) => Ok(Stamp::Image(image.digest())),
                Err(ClipboardError::ContentNotAvailable) => Ok(Stamp::Empty),
                Err(error) => Err(error),
            },
            Err(ClipboardError::ContentNotAvailable) => Ok(Stamp::Empty),
            Err(error) => Err(error),
        }
    }
    fn get_text(&mut self) -> Result<String, ClipboardError>;
    fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError>;
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Write {
    #[cfg(windows)]
    Updated(NonZeroU32),
    Stale,
    Unchanged,
    Written,
}

// A backend with an exclusive clipboard lock holds it throughout this call.
pub(super) fn replace_checked(
    current: Result<String, ClipboardError>,
    revision: Option<NonZeroU32>,
    stamp: Option<Stamp>,
    text: &str,
    write: impl FnOnce(&str) -> Result<(), ClipboardError>,
) -> Result<Write, ClipboardError> {
    if stamp.is_some() && matches!(current, Err(ClipboardError::Unavailable)) {
        return Err(ClipboardError::Unavailable);
    }
    let matches = match stamp {
        None => true,
        Some(Stamp::Image(_) | Stamp::File(_)) => false,
        Some(Stamp::Revision(expected)) => revision == Some(expected),
        Some(Stamp::Digest(expected)) => {
            revision.is_none()
                && current
                    .as_ref()
                    .is_ok_and(|value| hash_text(value) == expected)
        }
        Some(Stamp::Empty) => {
            revision.is_none() && matches!(current, Err(ClipboardError::ContentNotAvailable))
        }
    };
    if !matches {
        return Ok(Write::Stale);
    }
    if current.as_deref() == Ok(text) {
        return Ok(Write::Unchanged);
    }
    write(text)?;
    Ok(Write::Written)
}

#[cfg(any(test, not(windows)))]
fn stamp_matches(backend: &mut impl Backend, expected: Stamp) -> Result<bool, ClipboardError> {
    // Recheck file lists first, including those also offered as text or pixels.
    // Only an empty or image stamp can match after both file and text are absent.
    let images = matches!(expected, Stamp::Empty | Stamp::Image(_));
    match backend.stamp(images, true) {
        Ok(current) => Ok(current == expected),
        Err(ClipboardError::Unsupported) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(any(test, not(windows)))]
pub(super) fn replace_file_stamped<B: Backend>(
    backend: &mut B,
    stamp: Stamp,
    write: impl FnOnce(&mut B) -> Result<(), ClipboardError>,
) -> Result<Write, ClipboardError> {
    if !stamp_matches(backend, stamp)? {
        return Ok(Write::Stale);
    }
    write(backend)?;
    Ok(Write::Written)
}

#[cfg(any(test, not(windows)))]
pub(super) fn replace_image_stamped<B: Backend>(
    backend: &mut B,
    image: &Picture,
    stamp: Stamp,
    write: impl FnOnce(&mut B) -> Result<(), ClipboardError>,
) -> Result<Write, ClipboardError> {
    if !stamp_matches(backend, stamp)? {
        return Ok(Write::Stale);
    }
    if stamp == Stamp::Image(image.digest()) {
        return Ok(Write::Unchanged);
    }
    write(backend)?;
    Ok(Write::Written)
}

#[cfg(any(test, not(windows)))]
pub(super) fn replace_text_stamped<B: Backend>(
    backend: &mut B,
    text: &str,
    stamp: Option<Stamp>,
    write: impl FnOnce(&mut B, &str) -> Result<(), ClipboardError>,
) -> Result<Write, ClipboardError> {
    if let Some(expected) = stamp {
        if !stamp_matches(backend, expected)? {
            return Ok(Write::Stale);
        }
        if matches!(expected, Stamp::Digest(hash) if hash == hash_text(text)) {
            return Ok(Write::Unchanged);
        }
        write(backend, text)?;
        return Ok(Write::Written);
    }
    let current = backend.get_text();
    replace_checked(current, None, stamp, text, |value| write(backend, value))
}

#[cfg(not(windows))]
impl Backend for arboard::Clipboard {
    fn get_file(&mut self) -> Result<PathBuf, ClipboardError> {
        let mut paths = self.get().file_list().map_err(|e| match e {
            arboard::Error::ContentNotAvailable => ClipboardError::ContentNotAvailable,
            arboard::Error::ConversionFailure => ClipboardError::Unsupported,
            _ => ClipboardError::Unavailable,
        })?;
        if paths.len() != 1 {
            return Err(ClipboardError::Unsupported);
        }
        Ok(paths.remove(0))
    }
    fn replace_file(&mut self, path: &Path, stamp: Stamp) -> Result<Write, ClipboardError> {
        replace_file_stamped(self, stamp, |clipboard| {
            clipboard
                .set()
                .file_list(&[path])
                .map_err(|_| ClipboardError::Unavailable)
        })
    }
    fn get_image(&mut self) -> Result<Picture, ClipboardError> {
        let image = arboard::Clipboard::get_image(self).map_err(|error| match error {
            arboard::Error::ContentNotAvailable => ClipboardError::ContentNotAvailable,
            arboard::Error::ConversionFailure => ClipboardError::Unsupported,
            _ => ClipboardError::Unavailable,
        })?;
        Picture::new(
            image
                .width
                .try_into()
                .map_err(|_| ClipboardError::Unsupported)?,
            image
                .height
                .try_into()
                .map_err(|_| ClipboardError::Unsupported)?,
            image.bytes.into_owned(),
        )
    }

    fn replace_image(&mut self, image: &Picture, stamp: Stamp) -> Result<Write, ClipboardError> {
        replace_image_stamped(self, image, stamp, |clipboard| {
            clipboard
                .set_image(arboard::ImageData {
                    width: image.width as usize,
                    height: image.height as usize,
                    bytes: std::borrow::Cow::Borrowed(&image.rgba),
                })
                .map_err(|_| ClipboardError::Unavailable)
        })
    }

    fn get_text(&mut self) -> Result<String, ClipboardError> {
        arboard::Clipboard::get_text(self).map_err(|error| match error {
            arboard::Error::ContentNotAvailable => ClipboardError::ContentNotAvailable,
            arboard::Error::ConversionFailure => ClipboardError::Unsupported,
            _ => ClipboardError::Unavailable,
        })
    }

    fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
        replace_text_stamped(self, text, stamp, |clipboard, value| {
            arboard::Clipboard::set_text(clipboard, value.to_owned())
                .map_err(|_| ClipboardError::Unavailable)
        })
    }
}
