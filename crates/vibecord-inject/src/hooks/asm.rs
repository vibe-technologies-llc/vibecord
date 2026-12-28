use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};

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
const JUMP_LEN: usize = 4;
const JUMP_ENTRY: u32 = size_of::<i32>() as u32;
pub const GPRS: usize = GENERAL_REGISTERS.len();
const SLOT_CALL_LEN: usize = 6;

const ARGUMENTS: [Register; 6] = [
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];
pub const KEPT_REGISTERS: [Register; 6] = [
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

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
    if let Some(function) = image.function_at(site) {
        let from = site.saturating_sub(reach);

        return Some(
            decode_at(image, function.start, site - function.start)
                .into_iter()
                .filter(|instruction| instruction.ip() as usize >= from)
                .collect(),
        )
        .filter(|instructions: &Vec<Instruction>| !instructions.is_empty());
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JumpTable {
    pub at: usize,
    pub table: usize,
}

pub fn jump_tables(code: &[Instruction]) -> Vec<JumpTable> {
    code.windows(JUMP_LEN)
        .enumerate()
        .filter_map(|(at, run)| {
            let [lea, load, add, jump] = run else {
                return None;
            };
            let table = lea.op0_register();
            let entry = load.op0_register();

            let shaped = lea.mnemonic() == Mnemonic::Lea
                && lea.is_ip_rel_memory_operand()
                && load.mnemonic() == Mnemonic::Movsxd
                && load.memory_base() == table
                && load.memory_index_scale() == JUMP_ENTRY
                && add.mnemonic() == Mnemonic::Add
                && add.op0_register() == entry
                && add.op1_register() == table
                && jump.mnemonic() == Mnemonic::Jmp
                && jump.op0_register() == entry;

            shaped.then(|| JumpTable {
                at,
                table: lea.ip_rel_memory_address() as usize,
            })
        })
        .collect()
}

pub fn table_target(image: &MainImage, table: usize, index: usize) -> Option<usize> {
    let bytes = image.readable(table + index * size_of::<i32>(), size_of::<i32>())?;
    let entry = i32::from_le_bytes(bytes.try_into().ok()?);

    Some(table.wrapping_add_signed(entry as isize))
}

pub fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    image.word_at(address)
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
    let function = image.function_at(site).map(|function| function.start);

    if let Some(entry) = function.filter(|&entry| image.starts_shaped(prologue, entry)) {
        return Some(entry);
    }

    let reach = function.map_or(reach, |entry| reach.min(site - entry));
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryCall {
    pub at: usize,
    pub kept: Vec<Register>,
    held: Vec<(Register, Register)>,
}

impl EntryCall {
    pub fn passes(&self, argument: Register) -> Option<Register> {
        self.held
            .iter()
            .find(|(register, _)| *register == argument)
            .map(|(_, value)| *value)
    }

    pub fn keeps(&self, arguments: &[Register]) -> bool {
        arguments
            .iter()
            .all(|argument| self.kept.contains(argument))
    }
}

pub fn first_call_of(code: &[Instruction]) -> Option<EntryCall> {
    let at = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;

    let mut held: Vec<(Register, Register)> = ARGUMENTS
        .iter()
        .map(|&argument| (argument, argument))
        .collect();
    let mut kept = Vec::new();

    for instruction in &code[..at] {
        let value = (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Register)
            .then(|| general_register(instruction.op1_register()))
            .flatten()
            .and_then(|(source, _)| held.iter().find(|(register, _)| *register == source))
            .map(|(_, value)| *value);

        match instruction.op0_kind() {
            OpKind::Register if writes_its_first_operand(instruction) => {
                let Some((target, _)) = general_register(instruction.op0_register()) else {
                    continue;
                };

                held.retain(|(register, _)| *register != target);

                if let Some(value) = value {
                    held.push((target, value));

                    if KEPT_REGISTERS.contains(&target) {
                        kept.push(value);
                    }
                }
            }

            OpKind::Memory
                if matches!(instruction.memory_base(), Register::RSP | Register::RBP) =>
            {
                kept.extend(value);
            }

            _ => {}
        }
    }

    kept.sort_unstable();
    kept.dedup();

    Some(EntryCall { at, kept, held })
}

pub fn writes_its_first_operand(instruction: &Instruction) -> bool {
    !matches!(
        instruction.mnemonic(),
        Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push | Mnemonic::Bt
    )
}

pub fn direct_call_target(call: &Instruction) -> Option<usize> {
    (call.mnemonic() == Mnemonic::Call && call.op0_kind() == OpKind::NearBranch64)
        .then(|| call.near_branch64() as usize)
}

pub fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

pub fn slot_call_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    slot_call(call)
        .and_then(|slot| read_word(image, slot))
        .filter(|target| image.is_code(*target))
}

pub fn call_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    direct_call_target(call).or_else(|| slot_call_target(image, call))
}

pub fn behind_thunk(image: &MainImage, function: usize) -> usize {
    decode_at(image, function, LONGEST_INSTRUCTION)
        .first()
        .filter(|entry| entry.mnemonic() == Mnemonic::Jmp && entry.is_ip_rel_memory_operand())
        .and_then(|jump| read_word(image, jump.ip_rel_memory_address() as usize))
        .filter(|target| image.is_code(*target))
        .unwrap_or(function)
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
    let reach = decode_following(
        image,
        instructions[grow_at].next_ip() as usize,
        PUSH_STORE_REACH,
    );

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
    if let Some(function) = image.function_at(site) {
        return Some(function.start);
    }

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

pub fn only<T>(found: impl IntoIterator<Item = T>) -> Option<T> {
    let mut found = found.into_iter();

    found.next().filter(|_| found.next().is_none())
}

pub fn only_after_dedup<T: PartialEq>(mut found: Vec<T>) -> Option<T> {
    found.dedup();

    match found.len() {
        1 => found.pop(),
        _ => None,
    }
}

pub fn until_return(instructions: Vec<Instruction>) -> Vec<Instruction> {
    let end = instructions
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
        .map_or(instructions.len(), |at| at + 1);

    instructions.into_iter().take(end).collect()
}

pub fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

pub fn gpr(register: Register) -> Option<usize> {
    let from = |first: Register| (register as usize).checked_sub(first as usize);

    let index = if register.is_gpr64() {
        from(Register::RAX)?
    } else if register.is_gpr32() {
        from(Register::EAX)?
    } else if register.is_gpr16() {
        from(Register::AX)?
    } else if register.is_gpr8() {
        match from(Register::AL)? {
            low @ 0..4 => low,
            high => high - 4,
        }
    } else {
        return None;
    };

    (index < GPRS).then_some(index)
}

pub fn is_stack_read(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_index() == Register::None
}

pub fn register_copy(instruction: &Instruction) -> Option<(Register, Register)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64())
    .then(|| (instruction.op0_register(), instruction.op1_register()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteStore {
    pub base: Register,
    pub field: usize,
    pub value: u64,
}

pub fn unindexed_displacement(instruction: &Instruction) -> Option<usize> {
    (instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

pub fn byte_store(instruction: &Instruction) -> Option<ByteStore> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_size() == MemorySize::UInt8)
        .then(|| {
            Some(ByteStore {
                base: instruction.memory_base(),
                field: unindexed_displacement(instruction)?,
                value: instruction.try_immediate(1).ok()?,
            })
        })
        .flatten()
}

pub fn slot_call(instruction: &Instruction) -> Option<usize> {
    is_slot_call(instruction).then(|| instruction.ip_rel_memory_address() as usize)
}

pub fn rip_target(image: &MainImage, site: usize) -> Option<usize> {
    let lea = decode(image.code(site, SLOT_CALL_LEN + 1)?, site);

    lea.first()
        .filter(|instruction| instruction.is_ip_rel_memory_operand())
        .map(|instruction| instruction.ip_rel_memory_address() as usize)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    #[test]
    fn a_thunk_stands_for_the_function_it_jumps_to() {
        let mut memory = [0x90_u8; 0x200];

        let code = memory.as_ptr() as usize;
        let data = code + 0x100;

        memory[..6].copy_from_slice(&[0xff, 0x25, 0xfa, 0x00, 0x00, 0x00]);
        memory[0x100..0x108].copy_from_slice(&(code + 0x40).to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + 0x100,
        );
        let image = MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap();

        assert_eq!(behind_thunk(&image, code), code + 0x40);
        assert_eq!(behind_thunk(&image, code + 0x40), code + 0x40);
    }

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
    fn reads_a_jump_table_whatever_its_registers() {
        let code = [
            0x48, 0x8d, 0x15, 0x10, 0x00, 0x00, 0x00, 0x48, 0x63, 0x34, 0x82, 0x48, 0x01, 0xd6,
            0xff, 0xe6,
        ];

        assert_eq!(
            jump_tables(&decode(&code, 0x1000)),
            [JumpTable {
                at: 0,
                table: 0x1017
            }]
        );
    }

    #[test]
    fn follows_the_arguments_to_the_first_call() {
        let code = [
            0x49, 0x89, 0xd7, 0x89, 0xf5, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0xfe, 0x4c,
            0x89, 0xff, 0x31, 0xd2, 0xe8, 0x00, 0x01, 0x00, 0x00, 0x49, 0x89, 0xcc,
        ];

        let call = first_call_of(&decode(&code, 0x1000)).unwrap();

        assert_eq!(call.at, 6);
        assert!(call.keeps(&[Register::RDX, Register::RSI, Register::R8]));
        assert!(!call.keeps(&[Register::RCX]));
        assert!(!call.keeps(&[Register::RDI]));
        assert_eq!(call.passes(Register::RDI), Some(Register::RDX));
        assert_eq!(call.passes(Register::RSI), Some(Register::RDI));
        assert_eq!(call.passes(Register::RDX), None);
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
