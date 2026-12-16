use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};

use crate::{image::MainImage, scan::Pattern};

pub const WORD: usize = size_of::<usize>();
const LONGEST_INSTRUCTION: usize = 15;
const MOST_JUMPS_FOLLOWED: usize = 4;
const SYNC_TRIES: usize = 16;
const PUSH_REX: u8 = 0x41;
const PUSH_RBP: u8 = 0x55;
const PUSH_RBX: u8 = 0x53;
const PUSH_R12_TO_R15: std::ops::RangeInclusive<u8> = 0x54..=0x57;
const MOST_PUSHES: usize = 6;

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

pub fn decode_up_to(image: &MainImage, site: usize, reach: usize) -> Option<Vec<Instruction>> {
    let (start, code) = image.code_before(site, reach)?;

    (0..SYNC_TRIES).find_map(|skip| {
        let instructions: Vec<Instruction> = decode(code.get(skip..)?, start + skip)
            .into_iter()
            .take_while(|instruction| (instruction.ip() as usize) < site)
            .collect();

        (instructions.last()?.next_ip() as usize == site).then_some(instructions)
    })
}

pub fn saved_registers_start(code: &[u8], end: usize) -> usize {
    let mut start = end;

    for _ in 0..MOST_PUSHES {
        match code[..start] {
            [.., PUSH_REX, register] if PUSH_R12_TO_R15.contains(&register) => start -= 2,
            [.., PUSH_RBP | PUSH_RBX] => start -= 1,
            _ => break,
        }
    }

    start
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

pub fn function_containing(image: &MainImage, site: usize, reach: usize) -> Option<usize> {
    let mut starts: Vec<usize> = image
        .words_within(site.saturating_sub(reach)..site + 1)
        .into_iter()
        .filter_map(|word| read_word(image, word))
        .collect();

    starts.sort_unstable();
    starts.dedup();

    starts
        .into_iter()
        .rev()
        .find(|&start| reaches_without_return(image, start, site))
}

fn reaches_without_return(image: &MainImage, start: usize, site: usize) -> bool {
    let run = decode_at(image, start, site - start + LONGEST_INSTRUCTION);
    let mut before = run
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < site);

    before.all(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        && run
            .iter()
            .any(|instruction| instruction.ip() as usize == site)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_back_over_the_saved_registers() {
        let code = [
            0x90, 0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec,
        ];

        assert_eq!(saved_registers_start(&code, 11), 1);
        assert_eq!(saved_registers_start(&code[2..], 9), 0);
        assert_eq!(saved_registers_start(&code, 1), 1);
    }
}
