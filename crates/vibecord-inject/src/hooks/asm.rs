use iced_x86::{Decoder, DecoderOptions, Instruction};

use crate::{image::MainImage, scan::Pattern};

pub const WORD: usize = size_of::<usize>();
const REL32: usize = 4;

pub fn decode(code: &[u8], at: usize) -> Vec<Instruction> {
    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
}

pub fn decode_at(image: &MainImage, at: usize, bytes: usize) -> Vec<Instruction> {
    image
        .code(at, bytes)
        .map(|code| decode(code, at))
        .unwrap_or_default()
}

pub fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, WORD)?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

pub fn code_i32(image: &MainImage, address: usize) -> Option<i32> {
    let bytes = image.code(address, REL32)?;

    Some(i32::from_le_bytes(bytes.try_into().ok()?))
}

pub fn matches_at(image: &MainImage, address: usize, pattern: &Pattern) -> bool {
    image
        .code(address, pattern.len())
        .is_some_and(|code| pattern.matches(code))
}

pub fn last_before(
    image: &MainImage,
    site: usize,
    reach: usize,
    prologue: &Pattern,
) -> Option<usize> {
    let (from, window) = image.code_before(site, reach)?;

    Some(from + prologue.find_all(window).last()?)
}
