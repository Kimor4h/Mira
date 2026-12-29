//! Static, in-memory RGBA images. No clipboard filenames are opened or saved.
use super::ClipboardError;
use image::{
    ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits, codecs::png::PngEncoder,
};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use zeroize::Zeroizing;

pub(crate) const MAX_PNG: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: usize = 4096 * 2160;

pub(crate) struct Picture {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba: Zeroizing<Vec<u8>>,
}

pub(super) fn pixel_count(width: u32, height: u32) -> Option<usize> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return None;
    }
    let count = width as usize * height as usize;
    (count <= MAX_PIXELS).then_some(count)
}

impl Picture {
    pub(super) fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, ClipboardError> {
        let rgba = Zeroizing::new(rgba);
        if pixel_count(width, height).map(|n| n * 4) != Some(rgba.len()) {
            return Err(ClipboardError::Unsupported);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"Mira RGBA\0")
            .chain_update(self.width.to_be_bytes())
            .chain_update(self.height.to_be_bytes())
            .chain_update(&self.rgba[..])
            .finalize()
            .into()
    }

    pub(crate) fn png(&self) -> Option<Zeroizing<Vec<u8>>> {
        let mut data = Zeroizing::new(Vec::new());
        PngEncoder::new(&mut *data)
            .write_image(
                &self.rgba,
                self.width,
                self.height,
                ExtendedColorType::Rgba8,
            )
            .ok()?;
        (data.len() <= MAX_PNG).then_some(data)
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Self> {
        if png_length(data)? != data.len() {
            return None;
        }
        let mut reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode().ok()?.into_rgba8();
        Self::new(rgba.width(), rgba.height(), rgba.into_raw()).ok()
    }
}

// GlobalSize may include padding on Windows. Only the local reader may
// discard it. Wire records must end at IEND and contain exactly one picture.
pub(super) fn png_length(data: &[u8]) -> Option<usize> {
    let data = &data[..data.len().min(MAX_PNG)];
    if !data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return None;
    }
    let read = |i| Some(u32::from_be_bytes(data.get(i..i + 4)?.try_into().ok()?));
    pixel_count(read(16)?, read(20)?)?;
    let mut pos = 8;
    for _ in 0..4096 {
        let len = read(pos)? as usize;
        let tag = data.get(pos + 4..pos + 8)?;
        pos = (pos + 12).checked_add(len)?;
        if pos > data.len() || tag == b"acTL" {
            return None;
        }
        if tag == b"IEND" {
            return (len == 0 && data[pos - 4..pos] == [0xae, 0x42, 0x60, 0x82]).then_some(pos);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_validates_dimensions_end_and_transparency() {
        let pic = Picture::new(2, 1, vec![22, 33, 44, 55, 0, 0, 0, 255]).unwrap();
        let mut bytes = pic.png().unwrap();
        assert_eq!(Picture::decode(&bytes).unwrap().digest(), pic.digest());
        assert!(Picture::decode(&bytes[..bytes.len() - 1]).is_none());
        bytes.push(0);
        assert!(Picture::decode(&bytes).is_none());
        bytes.pop();
        bytes[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(png_length(&bytes).is_none());
        assert!(pixel_count(8192, 8192).is_none());
        assert!(Picture::new(1, 2, vec![0; 4]).is_err());
    }
}
