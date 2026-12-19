use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{decode_at, decode_up_to, general_register, last_before, offset_from, read_word},
    text_field::slot_call,
};
use crate::{image::MainImage, parts::Part, scan::Pattern};

const MISSING_HANDLE: &[u8] = b"rail item drawn without a focus handle";
const LOOKUP_PROLOGUE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec";
const LOOKUP_REACH: usize = 0x200;
const LOOKUP_DECODE: usize = 0x80;
const TAIL_DECODE: usize = 0xA0;
const REBUILD_BEFORE: usize = 0x100;
const REBUILD_AFTER: usize = 0x300;
const MAP_CALLEE_DECODE: usize = 0x30;
const KEY_WORDS: usize = 6;
const HANDLE_WORDS: usize = 8;
const REPLACED_WORDS: usize = 8;
const ELEMENT_NAME: usize = 2;
const STATIC_TEXT: usize = 0x18;
const CALLEE_SAVED: [Register; 6] = [
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapFields {
    pub map: usize,
    pub items: usize,
    pub hasher: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandleMaker {
    pub slot: usize,
    pub location: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapCalls {
    pub contains: usize,
    pub insert: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailFocus {
    map: usize,
    make: usize,
    location: usize,
    contains: usize,
    insert: usize,
}

type ContainsFn = extern "C-unwind" fn(*const u8, *const usize) -> bool;
type MakeFn = extern "C-unwind" fn(*mut usize, *mut c_void, *const c_void) -> *mut usize;
type InsertFn = extern "C-unwind" fn(*mut usize, *mut u8, *const usize, *const usize) -> *mut usize;

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

fn full(register: Register) -> Register {
    general_register(register).map_or(register, |(full, _)| full)
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    instruction.op_count() > 0
        && instruction.op0_kind() == OpKind::Register
        && full(instruction.op0_register()) == register
}

fn compares_with_zero(instruction: &Instruction, base: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Cmp
        && instruction.op0_kind() == OpKind::Memory
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate8to64 | OpKind::Immediate32to64
        )
        && instruction.immediate(1) == 0)
        .then(|| offset_from(instruction, base))
        .flatten()
}

fn rip_lea(instruction: &Instruction, register: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Lea
        && instruction.op0_register() == register
        && instruction.is_ip_rel_memory_operand())
    .then(|| instruction.ip_rel_memory_address() as usize)
}

pub fn map_fields(lookup: &[Instruction]) -> Option<MapFields> {
    let items = lookup
        .iter()
        .find_map(|instruction| compares_with_zero(instruction, Register::RSI))?;
    let hash_at = lookup.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RDI
            && offset_from(instruction, Register::RSI).is_some()
    })?;
    let hasher = offset_from(&lookup[hash_at], Register::RSI)?;

    let copies: Vec<Register> = lookup[..hash_at]
        .iter()
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
        })
        .map(|instruction| full(instruction.op0_register()))
        .collect();
    let map = lookup[hash_at..]
        .iter()
        .skip_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && copies.contains(&instruction.memory_base()))
            .then(|| offset_from(instruction, instruction.memory_base()))
            .flatten()
        })?;

    (map < items && items < hasher).then_some(MapFields {
        map,
        items: items - map,
        hasher: hasher - map,
    })
}

pub fn handle_maker(tail: &[Instruction]) -> Option<HandleMaker> {
    tail.iter().enumerate().find_map(|(at, instruction)| {
        let slot = slot_call(instruction)?;
        let location = tail[..at]
            .iter()
            .rev()
            .take_while(|earlier| earlier.mnemonic() != Mnemonic::Call)
            .find(|earlier| writes(earlier, Register::RDX))
            .and_then(|set| rip_lea(set, Register::RDX))?;

        Some(HandleMaker { slot, location })
    })
}

#[derive(Default)]
struct MapTracker {
    registers: BTreeSet<Register>,
    stack: BTreeSet<u64>,
    loaded_slots: BTreeMap<Register, usize>,
}

impl MapTracker {
    fn holds(&self, register: Register) -> bool {
        self.registers.contains(&register)
    }

    fn forget(&mut self, register: Register) {
        self.registers.remove(&register);
        self.loaded_slots.remove(&register);
    }

    fn called_slot(&self, call: &Instruction) -> Option<usize> {
        slot_call(call).or_else(|| {
            (call.op0_kind() == OpKind::Register)
                .then(|| self.loaded_slots.get(&call.op0_register()).copied())
                .flatten()
        })
    }

    fn step(&mut self, instruction: &Instruction, map: usize) {
        let moves_stack = matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Pop)
            || writes(instruction, Register::RSP);

        if moves_stack {
            *self = Self::default();
            return;
        }

        let target = full(instruction.op0_register());

        match instruction.mnemonic() {
            Mnemonic::Call => {
                for register in [
                    Register::RAX,
                    Register::RCX,
                    Register::RDX,
                    Register::RSI,
                    Register::RDI,
                    Register::R8,
                    Register::R9,
                    Register::R10,
                    Register::R11,
                ] {
                    self.forget(register);
                }
            }

            Mnemonic::Lea if instruction.op0_kind() == OpKind::Register => {
                let base = instruction.memory_base();
                let to_map = base != Register::RSP
                    && base != Register::RIP
                    && instruction.memory_index() == Register::None
                    && offset_from(instruction, base) == Some(map);

                self.forget(target);

                if to_map {
                    self.registers.insert(target);
                }
            }

            Mnemonic::Mov if instruction.op0_kind() == OpKind::Memory => {
                if let Some(slot) = offset_from(instruction, Register::RSP) {
                    let source = (instruction.op1_kind() == OpKind::Register)
                        .then(|| full(instruction.op1_register()));

                    if source.is_some_and(|source| self.holds(source)) {
                        self.stack.insert(slot as u64);
                    } else {
                        self.stack.remove(&(slot as u64));
                    }
                }
            }

            Mnemonic::Mov if instruction.op0_kind() == OpKind::Register => {
                let held = match instruction.op1_kind() {
                    OpKind::Register => self.holds(full(instruction.op1_register())),
                    OpKind::Memory => offset_from(instruction, Register::RSP)
                        .is_some_and(|slot| self.stack.contains(&(slot as u64))),
                    _ => false,
                };
                let slot = instruction
                    .is_ip_rel_memory_operand()
                    .then(|| instruction.ip_rel_memory_address() as usize);

                self.forget(target);

                if held {
                    self.registers.insert(target);
                }

                if let Some(slot) = slot {
                    self.loaded_slots.insert(target, slot);
                }
            }

            _ if instruction.op0_kind() == OpKind::Register => self.forget(target),
            _ => {}
        }
    }
}

pub fn map_calls(instructions: &[Instruction], maker_at: usize, map: usize) -> Option<MapCalls> {
    let mut tracker = MapTracker::default();
    let mut contains = None;

    for (at, instruction) in instructions.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Call {
            let slot = tracker.called_slot(instruction);

            if at < maker_at && tracker.holds(Register::RDI) {
                contains = slot.or(contains);
            }

            if at > maker_at && tracker.holds(Register::RSI) {
                return Some(MapCalls {
                    contains: contains?,
                    insert: slot?,
                });
            }
        }

        tracker.step(instruction, map);
    }

    None
}

pub fn is_contains(code: &[Instruction], fields: &MapFields) -> bool {
    code.first()
        .and_then(|first| compares_with_zero(first, Register::RDI))
        == Some(fields.items)
}

pub fn is_insert(code: &[Instruction], fields: &MapFields) -> bool {
    let kept: Vec<Register> = code
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RSI
        })
        .map(|instruction| full(instruction.op0_register()))
        .filter(|register| CALLEE_SAVED.contains(register))
        .collect();

    !kept.is_empty()
        && code
            .iter()
            .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
            .any(|instruction| {
                instruction.mnemonic() == Mnemonic::Lea
                    && offset_from(instruction, Register::RSI) == Some(fields.hasher)
            })
}

fn lookup_fields(image: &MainImage, site: usize) -> Option<MapFields> {
    let prologue: Pattern = LOOKUP_PROLOGUE.parse().ok()?;

    let entry = last_before(image, site, LOOKUP_REACH, &prologue)?;

    map_fields(&decode_at(image, entry, LOOKUP_DECODE))
}

fn same_file(image: &MainImage, location: usize, other: usize) -> bool {
    other != location
        && read_word(image, other).is_some()
        && read_word(image, other) == read_word(image, location)
}

fn map_calls_at(
    image: &MainImage,
    site: usize,
    maker: &HandleMaker,
    fields: &MapFields,
) -> Option<MapCalls> {
    let mut instructions = decode_up_to(image, site, REBUILD_BEFORE)?;

    let location = instructions
        .iter()
        .rev()
        .take_while(|earlier| earlier.mnemonic() != Mnemonic::Call)
        .find(|earlier| writes(earlier, Register::RDX))
        .and_then(|set| rip_lea(set, Register::RDX))?;

    if !same_file(image, maker.location, location) {
        return None;
    }

    let maker_at = instructions.len();

    instructions.extend(decode_at(image, site, REBUILD_AFTER));

    let calls = map_calls(&instructions, maker_at, fields.map)?;

    let target = |slot: usize| read_word(image, slot).filter(|target| image.is_code(*target));
    let contains = target(calls.contains)?;
    let insert = target(calls.insert)?;

    let fits = is_contains(&decode_at(image, contains, MAP_CALLEE_DECODE), fields)
        && is_insert(&decode_at(image, insert, MAP_CALLEE_DECODE), fields);

    fits.then_some(MapCalls { contains, insert })
}

pub fn resolve(image: &MainImage) -> Option<RailFocus> {
    let sites = image.lea_references(&image.find_data(MISSING_HANDLE));
    let (&first, &last) = (sites.first()?, sites.last()?);

    let fields = lookup_fields(image, first).part("fields")?;
    let maker = handle_maker(&decode_at(image, last, TAIL_DECODE)).part("maker")?;
    let make = read_word(image, maker.slot)
        .filter(|target| image.is_code(*target))
        .part("make")?;

    let mut found: Vec<MapCalls> = image
        .call_references(&[maker.slot])
        .into_iter()
        .filter_map(|site| map_calls_at(image, site, &maker, &fields))
        .collect();

    found.dedup();

    let [calls] = found[..] else {
        return None;
    };

    Some(RailFocus {
        map: fields.map,
        make,
        location: maker.location,
        contains: calls.contains,
        insert: calls.insert,
    })
}

fn element_name(id: &'static str) -> [usize; KEY_WORDS] {
    let mut key = [0; KEY_WORDS];

    key[0] = ELEMENT_NAME;
    key[1] = STATIC_TEXT;
    key[2] = id.as_ptr() as usize;
    key[3] = id.len();

    key
}

pub fn ensure(focus: &RailFocus, model: *mut u8, app: *mut c_void, id: &'static str) {
    if model.is_null() || app.is_null() {
        return;
    }

    let map = model.wrapping_add(focus.map);
    let key = element_name(id);

    if function::<ContainsFn>(focus.contains)(map, key.as_ptr()) {
        return;
    }

    let mut handle = [0_usize; HANDLE_WORDS];
    let mut replaced = [0_usize; REPLACED_WORDS];

    function::<MakeFn>(focus.make)(handle.as_mut_ptr(), app, focus.location as *const c_void);
    function::<InsertFn>(focus.insert)(replaced.as_mut_ptr(), map, key.as_ptr(), handle.as_ptr());
}

#[cfg(test)]
mod tests {
    use super::{super::asm::decode, *};

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    const LOOKUP_AT: usize = 0x0c50_e1af;
    const LOOKUP: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec b8 00 00 00 48 89 cb 48 89 fd 48 83 be \
         10 08 00 00 00 0f 84 0a 01 00 00 49 89 d6 49 89 f4 48 89 5c 24 20 48 8d be 18 08 00 00 \
         48 89 d6 ff 15 b1 db 8c 0d 49 89 c5 48 c1 e8 39 49 8b 94 24 f8 07 00 00 49 8b 8c 24 00 \
         08 00 00";

    const REBUILD_AT: usize = 0x0c51_0b84;
    const MAKER_SITE: u64 = 0x0c51_0be1;
    const REBUILD: &str = "48 8b 44 24 10 4c 8d a8 f8 07 00 00 48 05 28 08 00 00 48 89 44 24 30 4c 8b 3d 2e 82 90 \
         0d 48 8d ac 24 f0 00 00 00 48 89 9c 24 30 02 00 00 4c 89 2c 24 4d 8d 74 24 10 4c 89 ef \
         4c 89 f6 41 ff d7 84 c0 0f 85 05 02 00 00 48 8b 84 24 10 01 00 00 48 8b 30 48 89 ef 48 \
         8d 15 47 a0 00 0d ff 15 61 cb 88 0d 48 8d bc 24 20 01 00 00 4c 89 f6 e8 46 d0 01 00 48 \
         8d bc 24 88 04 00 00 4c 89 f6 e8 36 d0 01 00 48 8b 84 24 40 01 00 00 48 89 44 24 60 0f \
         10 84 24 20 01 00 00 0f 10 8c 24 30 01 00 00 0f 29 4c 24 50 0f 29 44 24 40 48 8b 84 24 \
         a8 04 00 00 48 89 84 24 10 02 00 00 f3 0f 6f 84 24 88 04 00 00 f3 0f 6f 8c 24 98 04 00 \
         00 66 0f 7f 8c 24 00 02 00 00 66 0f 7f 84 24 f0 01 00 00 4c 8b b4 24 10 01 00 00 4c 89 \
         f7 48 89 ee 4c 8b ac 24 e0 00 00 00 4c 89 ea 48 8d 4c 24 40 ff 15 3a 82 90 0d 49 89 c7 \
         48 89 d3 48 89 84 24 20 01 00 00 48 89 94 24 28 01 00 00 4c 89 f7 49 89 ee 48 89 ee 4c \
         89 ea 48 8d 8c 24 88 04 00 00 ff 15 f2 81 90 0d 4c 89 bc 24 68 02 00 00 48 89 9c 24 70 \
         02 00 00 48 89 84 24 78 02 00 00 48 89 94 24 80 02 00 00 48 8d 5c 24 40 48 89 df 49 8d \
         74 24 10 e8 55 cf 01 00 f3 0f 6f 84 24 68 02 00 00 f3 0f 6f 8c 24 78 02 00 00 66 0f 7f \
         8c 24 c0 01 00 00 66 0f 7f 84 24 b0 01 00 00 48 8d bc 24 20 01 00 00 48 8b 74 24 30 48 \
         89 da 48 8d 8c 24 b0 01 00 00 ff 15 06 9b 90 0d 4c 8b 2c 24 4c 8b 3d 9b 80 90 0d 4c 89 \
         f5 4c 8d b4 24 28 01 00 00 48 83 bc 24 20 01 00 00 00 74 15 31 db 49 8d 3c 1e e8 de 25 \
         fa ff 48 83 c3 10 48 83 fb 20 75 ed 48 8d 5c 24 40 48 89 df 49 8d 74 24 10 e8 cb ce 01 \
         00 f3 0f 6f 84 24 f0 00 00 00 f3 0f 6f 8c 24 00 01 00 00 66 0f 7f 8c 24 30 01 00 00 66 \
         0f 7f 84 24 20 01 00 00 48 8d bc 24 b0 01 00 00 4c 89 ee 48 89 da 48 8d 8c 24 20 01 00 \
         00 ff 15 86 9a 90 0d";

    #[test]
    fn the_rebuild_checks_and_then_inserts_into_the_focus_map() {
        let rebuild = decode(&bytes(REBUILD), REBUILD_AT);

        let maker_at = rebuild
            .iter()
            .position(|instruction| instruction.ip() == MAKER_SITE)
            .unwrap();

        assert_eq!(
            map_calls(&rebuild, maker_at, 0x7f8),
            Some(MapCalls {
                contains: 0x19e1_8dd0,
                insert: 0x19e1_a838,
            })
        );
    }

    #[test]
    fn a_stack_move_before_the_map_is_taken_does_not_hide_the_calls() {
        let pushed = format!("50 58 {REBUILD}");
        let rebuild = decode(&bytes(&pushed), REBUILD_AT - 2);

        let maker_at = rebuild
            .iter()
            .position(|instruction| instruction.ip() == MAKER_SITE)
            .unwrap();

        assert!(map_calls(&rebuild, maker_at, 0x7f8).is_some());
    }

    #[test]
    fn the_focus_map_fields_come_from_the_lookup() {
        let lookup = decode(&bytes(LOOKUP), LOOKUP_AT);

        assert_eq!(
            map_fields(&lookup),
            Some(MapFields {
                map: 0x7f8,
                items: 0x18,
                hasher: 0x20,
            })
        );
    }

    #[test]
    fn a_lookup_that_never_hashes_is_refused() {
        let lookup = decode(&bytes(LOOKUP), LOOKUP_AT);

        let without_hash: Vec<Instruction> = lookup
            .into_iter()
            .filter(|instruction| instruction.mnemonic() != Mnemonic::Lea)
            .collect();

        assert_eq!(map_fields(&without_hash), None);
    }

    #[test]
    fn element_names_are_static_text() {
        let key = element_name("rail-vibecord-read-all");

        assert_eq!(key[0], ELEMENT_NAME);
        assert_eq!(key[1], STATIC_TEXT);
        assert_eq!(key[3], 22);
    }
}
