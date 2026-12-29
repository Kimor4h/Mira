//! Common packed Windows clipboard bitmaps. Reject palettes, profiles and
//! unsupported bit masks instead of guessing the location of the pixels.
use super::super::{Picture, picture::pixel_count};
use zeroize::Zeroizing;

const MASKS: [u32; 4] = [0x00ff0000, 0x0000ff00, 0x000000ff, 0xff000000];

pub(super) fn decode(data: &[u8]) -> Option<Picture> {
    let word = |i| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let size = word(0)? as usize;
    if !matches!(size, 40 | 108 | 124) || word(32)? != 0 || (size == 124 && word(116)? != 0) {
        return None;
    }
    let width = word(4)?;
    let signed_height = word(8)? as i32;
    let height = signed_height.unsigned_abs();
    let count = pixel_count(width, height)?;
    let step = match word(12)? {
        0x180001 => 3,
        0x200001 => 4,
        _ => return None,
    };
    let (offset, alpha) = match word(16)? {
        0 => (size, false),
        3 if step == 4
            && word(40)? == MASKS[0]
            && word(44)? == MASKS[1]
            && word(48)? == MASKS[2] =>
        {
            (size.max(52), size >= 108 && word(52)? == MASKS[3])
        }
        _ => return None,
    };
    let stride = (width as usize * step).next_multiple_of(4);
    let rows = data.get(offset..offset + stride * height as usize)?;
    let mut rgba = Vec::with_capacity(count * 4);
    for y in 0..height as usize {
        let y = if signed_height < 0 {
            y
        } else {
            height as usize - 1 - y
        };
        for pixel in rows[y * stride..][..width as usize * step].chunks_exact(step) {
            rgba.extend([
                pixel[2],
                pixel[1],
                pixel[0],
                if alpha { pixel[3] } else { 255 },
            ]);
        }
    }
    Picture::new(width, height, rgba).ok()
}

pub(super) fn encode(image: &Picture) -> Zeroizing<Vec<u8>> {
    let mut data = Zeroizing::new(vec![0; 124]);
    for (offset, value) in [
        (0, 124),
        (4, image.width),
        (8, (-(image.height as i32)) as u32),
        (12, 0x200001),
        (16, 3),
        (20, image.rgba.len() as u32),
        (56, 0x73524742),
        (108, 4),
    ] {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (dst, mask) in data[40..56].as_chunks_mut::<4>().0.iter_mut().zip(MASKS) {
        dst.copy_from_slice(&mask.to_le_bytes());
    }
    data.reserve(image.rgba.len());
    for p in image.rgba.as_chunks::<4>().0 {
        data.extend([p[2], p[1], p[0], p[3]]);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dib_orientation_alpha_padding_and_bounds() {
        let pic = Picture::new(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let bytes = encode(&pic);
        assert_eq!(decode(&bytes).unwrap().digest(), pic.digest());
        for end in 0..bytes.len() {
            assert!(decode(&bytes[..end]).is_none());
        }
        let mut rgb = vec![0; 40];
        rgb[0] = 40;
        rgb[4] = 1;
        rgb[8] = 2;
        rgb[12] = 1;
        rgb[14] = 24;
        rgb.extend([3, 2, 1, 0, 7, 6, 5, 0]);
        assert_eq!(
            &decode(&rgb).unwrap().rgba[..],
            &[5, 6, 7, 255, 1, 2, 3, 255]
        );
        rgb[16] = 1;
        assert!(decode(&rgb).is_none());
    }
}
