use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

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
const PUSH_COMPARE_REACH: usize = 5;
const PUSH_STORE_REACH: usize = 6;
const GROW_DECODE: usize = 0x20;

const GENERAL_REGISTERS: [[Register; 4]; 16] = [
    [Register::AL, Register::AX, Register::EAX, Register::RAX],
    [Register::CL, Register::CX, Register::ECX, Register::RCX],
    [Register::DL, Register::DX, Register::EDX, Register::RDX],
    [Register::BL, Register::BX, Register::EBX, Register::RBX],
    [Register::SPL, Register::SP, Register::ESP, Register::RSP],
    [Register::BPL, Register::BP, Register::EBP, Register::RBP],
    [Register::SIL, Register::SI, Register::ESI, Register::RSI],
    [Register::DIL, Register::DI, Register::EDI, Register::RDI],
    [Register::R8L, Register::R8W, Register::R8D, Register::R8],
    [Register::R9L, Register::R9W, Register::R9D, Register::R9],
    [
        Register::R10L,
        Register::R10W,
        Register::R10D,
        Register::R10,
    ],
    [
        Register::R11L,
        Register::R11W,
        Register::R11D,
        Register::R11,
    ],
    [
        Register::R12L,
        Register::R12W,
        Register::R12D,
        Register::R12,
    ],
    [
        Register::R13L,
        Register::R13W,
        Register::R13D,
        Register::R13,
    ],
    [
        Register::R14L,
        Register::R14W,
        Register::R14D,
        Register::R14,
    ],
    [
        Register::R15L,
        Register::R15W,
        Register::R15D,
        Register::R15,
    ],
];
const HIGH_BYTES: [(Register, Register); 4] = [
    (Register::AH, Register::RAX),
    (Register::CH, Register::RCX),
    (Register::DH, Register::RDX),
    (Register::BH, Register::RBX),
];

pub type GrowFn = extern "C-unwind" fn(*mut u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VecLayout {
    pub capacity: usize,
    pub items: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlinePush {
    pub grow: usize,
    pub base: Register,
    pub vec: usize,
    pub layout: VecLayout,
    pub stride: usize,
}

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

pub fn general_register(register: Register) -> Option<(Register, usize)> {
    if let Some((_, full)) = HIGH_BYTES.iter().find(|(high, _)| *high == register) {
        return Some((*full, 1));
    }

    GENERAL_REGISTERS.iter().find_map(|family| {
        let width = family.iter().position(|member| *member == register)?;

        Some((family[3], 1 << width))
    })
}

pub fn slot_call_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    (call.mnemonic() == Mnemonic::Call && call.is_ip_rel_memory_operand())
        .then(|| read_word(image, call.ip_rel_memory_address() as usize))
        .flatten()
        .filter(|target| image.is_code(*target))
}

pub fn offset_from(instruction: &Instruction, base: Register) -> Option<usize> {
    let addresses = (0..instruction.op_count())
        .any(|operand| instruction.op_kind(operand) == OpKind::Memory)
        || instruction.mnemonic() == Mnemonic::Lea;

    (addresses && instruction.memory_base() == base && instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64() as i64).ok())
        .flatten()
}

fn loads_into(instruction: &Instruction, register: Register, base: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == register
        && instruction.op1_kind() == OpKind::Memory)
        .then(|| offset_from(instruction, base))
        .flatten()
}

fn points_rdi_at(instructions: &[Instruction], base: Register, vec: usize) -> bool {
    let Some(last) = instructions
        .iter()
        .rposition(|instruction| instruction.op0_register() == Register::RDI)
    else {
        return false;
    };
    let set = &instructions[last];

    let lea = set.mnemonic() == Mnemonic::Lea && offset_from(set, base) == Some(vec);
    let added = set.mnemonic() == Mnemonic::Add
        && set.op1_kind() == OpKind::Immediate32to64
        && usize::try_from(set.immediate32to64()).ok() == Some(vec)
        && last.checked_sub(1).is_some_and(|copy| {
            let copy = &instructions[copy];

            copy.mnemonic() == Mnemonic::Mov
                && copy.op0_register() == Register::RDI
                && copy.op1_kind() == OpKind::Register
                && copy.op1_register() == base
        });

    lea || added
}

pub fn inline_push(
    image: &MainImage,
    instructions: &[Instruction],
    grow_at: usize,
) -> Option<InlinePush> {
    let grow = slot_call_target(image, instructions.get(grow_at)?)?;
    let from = grow_at.saturating_sub(PUSH_COMPARE_REACH);

    let compare_at = from
        + instructions[from..grow_at]
            .iter()
            .rposition(|instruction| instruction.mnemonic() == Mnemonic::Cmp)?;
    let compare = &instructions[compare_at];
    let len_register = compare.op0_register();
    let base = compare.memory_base();

    if compare.op0_kind() != OpKind::Register || compare.op1_kind() != OpKind::Memory {
        return None;
    }

    let capacity = offset_from(compare, base)?;
    let len = loads_into(
        instructions.get(compare_at.checked_sub(1)?)?,
        len_register,
        base,
    )?;
    let after = instructions.get(grow_at + 1..)?;
    let reach = &after[..after.len().min(PUSH_STORE_REACH)];

    let items = reach.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov && instruction.op0_kind() == OpKind::Register)
            .then(|| loads_into(instruction, instruction.op0_register(), base))
            .flatten()
    })?;
    let shift = reach.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Shl && instruction.op1_kind() == OpKind::Immediate8
    })?;

    let vec = capacity.min(items).min(len);
    let layout = VecLayout {
        capacity: capacity - vec,
        items: items - vec,
        len: len - vec,
    };

    let mut fields = [layout.capacity, layout.items, layout.len];

    fields.sort_unstable();

    let stride = 1 << shift.immediate8();

    let shaped = fields == [0, WORD, 2 * WORD]
        && layout.capacity == 0
        && points_rdi_at(&instructions[compare_at + 1..grow_at], base, vec)
        && grown_element_size(image, grow) == Some(stride);

    shaped.then_some(InlinePush {
        grow,
        base,
        vec,
        layout,
        stride,
    })
}

fn grown_element_size(image: &MainImage, grow: usize) -> Option<usize> {
    decode_at(image, grow, GROW_DECODE)
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_register() == Register::R8D
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .and_then(|size| usize::try_from(size.immediate32()).ok())
}

pub unsafe fn push_inline(push: &InlinePush, vec: *mut u8, element: *const u8) {
    let word = |offset: usize| unsafe { vec.add(offset).cast::<usize>() };

    unsafe {
        if word(push.layout.len).read() == word(push.layout.capacity).read() {
            let grow: GrowFn = std::mem::transmute::<usize, GrowFn>(push.grow);

            grow(vec);
        }

        let count = word(push.layout.len).read();
        let items = word(push.layout.items).read() as *mut u8;

        items
            .add(count * push.stride)
            .copy_from_nonoverlapping(element, push.stride);
        word(push.layout.len).write(count + 1);
    }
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

    #[test]
    fn names_the_whole_register_and_its_width() {
        assert_eq!(general_register(Register::R14D), Some((Register::R14, 4)));
        assert_eq!(general_register(Register::DL), Some((Register::RDX, 1)));
        assert_eq!(general_register(Register::AH), Some((Register::RAX, 1)));
        assert_eq!(general_register(Register::RSI), Some((Register::RSI, 8)));
        assert_eq!(general_register(Register::XMM0), None);
    }
}
