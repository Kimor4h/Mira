use super::*;
use crate::lyra::{
    clipboard::{ClipboardEvent, clipboard_event},
    flush_clipboard,
};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::sync::Mutex;

fn png(side: u32, mut seed: u32) -> Vec<u8> {
    let rgba: Vec<u8> = (0..side * side * 4)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&rgba, side, side, ExtendedColorType::Rgba8)
        .unwrap();
    out
}

mod completion;
mod files;
mod images;
mod staging;
