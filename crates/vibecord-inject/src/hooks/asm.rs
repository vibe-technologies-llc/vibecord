use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};

use crate::{image::MainImage, scan::Pattern};

pub const WORD: usize = size_of::<usize>();
const REL32: usize = 4;
const LONGEST_INSTRUCTION: usize = 15;
const MOST_JUMPS_FOLLOWED: usize = 4;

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

pub fn decode_following(image: &MainImage, at: usize, count: usize) -> Vec<Instruction> {
    let mut instructions = Vec::with_capacity(count);
    let mut next = at;
    let mut jumps = 0;

    while instructions.len() < count {
        let Some(instruction) = decode_at(image, next, LONGEST_INSTRUCTION)
            .into_iter()
            .next()
        else {
            break;
        };

        if is_direct_jump(&instruction) && jumps < MOST_JUMPS_FOLLOWED {
            jumps += 1;
            next = instruction.near_branch_target() as usize;
            continue;
        }

        next = instruction.next_ip() as usize;
        instructions.push(instruction);
    }

    instructions
}

fn is_direct_jump(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Jmp
        && matches!(
            instruction.op0_kind(),
            OpKind::NearBranch64 | OpKind::NearBranch32 | OpKind::NearBranch16
        )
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
