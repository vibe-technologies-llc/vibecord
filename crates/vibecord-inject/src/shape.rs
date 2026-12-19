use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::scan::Pattern;

const BITNESS: u32 = 64;
const FILLS: [u8; 2] = [0x00, 0x11];
const COMPLETION: usize = 8;
const PROBE_PAGE: u64 = 0x1000;
const KEPT: [Register; 6] = [
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];
const ARGUMENTS: [Register; 6] = [
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];

const FAMILIES: [Register; 16] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RBX,
    Register::RSP,
    Register::RBP,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];
const WIDTHS: [(Register, usize); 4] = [
    (Register::RAX, 8),
    (Register::EAX, 4),
    (Register::AX, 2),
    (Register::SPL, 1),
];
const LOW_BYTES: [(Register, usize); 4] = [
    (Register::AL, 0),
    (Register::CL, 1),
    (Register::DL, 2),
    (Register::BL, 3),
];
const SPL_FAMILY: usize = 4;

fn family_and_width(register: Register) -> (Register, usize) {
    if let Some((_, family)) = LOW_BYTES.iter().find(|(low, _)| *low == register) {
        return (FAMILIES[*family], 1);
    }

    WIDTHS
        .iter()
        .find_map(|&(first, bytes)| {
            let skipped = if bytes == 1 { SPL_FAMILY } else { 0 };
            let at = (register as usize).checked_sub(first as usize)? + skipped;

            Some((*FAMILIES.get(at)?, bytes))
        })
        .unwrap_or((register, 0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    Exactly(u64),
    Any,
}

impl Number {
    fn accepts(self, found: Self) -> bool {
        self == Self::Any || self == found
    }

    fn agreeing(first: u64, second: u64) -> Self {
        if first == second {
            Self::Exactly(first)
        } else {
            Self::Any
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Nothing,
    Register {
        family: Register,
        bytes: usize,
    },
    Memory {
        base: Register,
        index: Register,
        scale: u32,
        displacement: Number,
        bytes: usize,
    },
    Image,
    Immediate(Number),
    Branch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    SaveRegisters,
    ReserveFrame,
    Step {
        mnemonic: Mnemonic,
        places: [Place; 3],
    },
}

#[derive(Clone, Copy, Debug)]
struct Token {
    action: Action,
    first: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    actions: Vec<Action>,
}

#[derive(Clone, Debug)]
pub struct Match {
    pub at: usize,
    pub instructions: Vec<Instruction>,
}

impl Match {
    pub fn calls(&self) -> impl Iterator<Item = &Instruction> {
        self.instructions
            .iter()
            .filter(|instruction| instruction.mnemonic() == Mnemonic::Call)
    }
}

#[derive(Default)]
struct Renaming {
    pairs: Vec<(Register, Register)>,
}

impl Renaming {
    fn accepts(&mut self, authored: Register, found: Register) -> bool {
        if !KEPT.contains(&authored) || !KEPT.contains(&found) {
            return authored == found;
        }

        if let Some((_, known)) = self.pairs.iter().find(|(name, _)| *name == authored) {
            return *known == found;
        }

        let taken = self.pairs.iter().any(|(_, known)| *known == found);

        if !taken {
            self.pairs.push((authored, found));
        }

        !taken
    }
}

fn displacement(instruction: &Instruction) -> Number {
    if instruction.memory_base() == Register::RSP {
        Number::Any
    } else {
        Number::Exactly(instruction.memory_displacement64())
    }
}

fn place(instruction: &Instruction, operand: u32) -> Place {
    match instruction.op_kind(operand) {
        OpKind::Register => {
            let (family, bytes) = family_and_width(instruction.op_register(operand));

            Place::Register { family, bytes }
        }

        OpKind::Memory if instruction.is_ip_rel_memory_operand() => Place::Image,

        OpKind::Memory => Place::Memory {
            base: instruction.memory_base(),
            index: instruction.memory_index(),
            scale: instruction.memory_index_scale(),
            displacement: displacement(instruction),
            bytes: instruction.memory_size().size(),
        },

        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => Place::Branch,

        kind if is_immediate(kind) => {
            Place::Immediate(Number::Exactly(instruction.immediate(operand)))
        }

        _ => Place::Nothing,
    }
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8
            | OpKind::Immediate8_2nd
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

fn register_set_to(family: Register, value: u64) -> Action {
    Action::Step {
        mnemonic: Mnemonic::Mov,
        places: [
            Place::Register {
                family,
                bytes: size_of::<u64>(),
            },
            Place::Immediate(Number::Exactly(value)),
            Place::Nothing,
        ],
    }
}

fn zeroed(instruction: &Instruction) -> Option<Register> {
    let (family, bytes) = family_and_width(instruction.op0_register());

    (instruction.mnemonic() == Mnemonic::Xor
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register() == instruction.op1_register()
        && bytes >= size_of::<u32>())
    .then_some(family)
}

fn pushed_immediate(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Push && is_immediate(instruction.op0_kind()))
        .then(|| instruction.immediate(0))
}

fn popped(instruction: &Instruction) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Pop && instruction.op0_kind() == OpKind::Register)
        .then(|| instruction.op0_register())
}

fn step(instruction: &Instruction) -> Action {
    if let Some(register) = zeroed(instruction) {
        return register_set_to(register, 0);
    }

    let places = [0, 1, 2].map(|operand| {
        if operand < instruction.op_count() {
            place(instruction, operand)
        } else {
            Place::Nothing
        }
    });

    if let (
        Mnemonic::Mov,
        [
            Place::Register { family, bytes },
            Place::Immediate(Number::Exactly(value)),
            _,
        ],
    ) = (instruction.mnemonic(), places)
        && bytes >= size_of::<u32>()
    {
        return register_set_to(family, value);
    }

    Action::Step {
        mnemonic: instruction.mnemonic(),
        places,
    }
}

fn saves_register(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Push
        && instruction.op0_kind() == OpKind::Register
        && KEPT.contains(&instruction.op0_register())
}

fn moves_stack_down(instruction: &Instruction) -> Option<u64> {
    (instruction.mnemonic() == Mnemonic::Sub
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RSP
        && is_immediate(instruction.op1_kind()))
    .then(|| instruction.immediate(1))
}

fn touches_stack_top(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSP
        && instruction.memory_displacement64() == 0
        && is_immediate(instruction.op1_kind())
        && instruction.immediate(1) == 0
}

fn frame_len(instructions: &[Instruction]) -> usize {
    let mut len = 0;

    while let Some(amount) = instructions.get(len).and_then(moves_stack_down) {
        let probed =
            amount == PROBE_PAGE && instructions.get(len + 1).is_some_and(touches_stack_top);

        if !probed {
            return len + 1;
        }

        len += 2;
    }

    len
}

fn saved_argument(action: &Action) -> Option<usize> {
    let Action::Step {
        mnemonic: Mnemonic::Mov,
        places: [target, Place::Register { family, .. }, _],
    } = action
    else {
        return None;
    };

    let keeps = match target {
        Place::Register { family, .. } => KEPT.contains(family),
        Place::Memory { base, .. } => *base == Register::RSP,
        _ => false,
    };

    ARGUMENTS
        .iter()
        .position(|argument| argument == family)
        .filter(|_| keeps)
}

fn order_argument_saves(tokens: &mut [Token]) {
    for run in tokens.chunk_by_mut(|left, right| {
        saved_argument(&left.action).is_some() && saved_argument(&right.action).is_some()
    }) {
        if run.len() > 1 {
            run.sort_by_key(|token| saved_argument(&token.action));
        }
    }
}

fn canonical(instructions: &[Instruction], from_entry: bool) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(instructions.len());
    let mut at = 0;

    if from_entry {
        at = instructions
            .iter()
            .take_while(|instruction| saves_register(instruction))
            .count();

        if at > 0 {
            tokens.push(Token {
                action: Action::SaveRegisters,
                first: 0,
            });
        }
    }

    while let Some(instruction) = instructions.get(at) {
        let frame = frame_len(&instructions[at..]);

        if frame > 0 {
            tokens.push(Token {
                action: Action::ReserveFrame,
                first: at,
            });
            at += frame;
            continue;
        }

        if let Some(value) = pushed_immediate(instruction)
            && let Some(register) = instructions.get(at + 1).and_then(popped)
        {
            tokens.push(Token {
                action: register_set_to(register, value),
                first: at,
            });
            at += 2;
            continue;
        }

        tokens.push(Token {
            action: step(instruction),
            first: at,
        });
        at += 1;
    }

    order_argument_saves(&mut tokens);

    tokens
}

fn merge_places(first: Place, second: Place) -> Option<Place> {
    match (first, second) {
        (Place::Immediate(Number::Exactly(one)), Place::Immediate(Number::Exactly(other))) => {
            Some(Place::Immediate(Number::agreeing(one, other)))
        }

        (
            Place::Memory {
                base,
                index,
                scale,
                displacement: one,
                bytes,
            },
            Place::Memory {
                base: other_base,
                index: other_index,
                scale: other_scale,
                displacement: other,
                bytes: other_bytes,
            },
        ) if (base, index, scale, bytes) == (other_base, other_index, other_scale, other_bytes) => {
            Some(Place::Memory {
                base,
                index,
                scale,
                displacement: if one == other { one } else { Number::Any },
                bytes,
            })
        }

        _ => (first == second).then_some(first),
    }
}

fn merge(first: Action, second: Action) -> Option<Action> {
    let (
        Action::Step { mnemonic, places },
        Action::Step {
            mnemonic: other_mnemonic,
            places: other_places,
        },
    ) = (first, second)
    else {
        return (first == second).then_some(first);
    };

    if mnemonic != other_mnemonic {
        return None;
    }

    let mut merged = [Place::Nothing; 3];

    for (slot, pair) in merged.iter_mut().zip(places.into_iter().zip(other_places)) {
        *slot = merge_places(pair.0, pair.1)?;
    }

    Some(Action::Step {
        mnemonic,
        places: merged,
    })
}

fn decode_authored(pattern: &Pattern, fill: u8) -> Option<Vec<Instruction>> {
    let authored = pattern.len();
    let mut code = pattern.filled_with(fill);

    code.resize(authored + COMPLETION, fill);

    let mut instructions = Vec::new();

    for instruction in &mut Decoder::with_ip(BITNESS, &code, 0, DecoderOptions::NONE) {
        if instruction.ip() as usize >= authored {
            break;
        }

        if instruction.is_invalid() {
            return None;
        }

        instructions.push(instruction);
    }

    Some(instructions)
}

fn accepts_place(authored: Place, found: Place, names: &mut Renaming) -> bool {
    match (authored, found) {
        (
            Place::Register { family, bytes },
            Place::Register {
                family: found,
                bytes: found_bytes,
            },
        ) => bytes == found_bytes && names.accepts(family, found),

        (
            Place::Memory {
                base,
                index,
                scale,
                displacement,
                bytes,
            },
            Place::Memory {
                base: found_base,
                index: found_index,
                scale: found_scale,
                displacement: found_displacement,
                bytes: found_bytes,
            },
        ) => {
            scale == found_scale
                && bytes == found_bytes
                && displacement.accepts(found_displacement)
                && names.accepts(base, found_base)
                && names.accepts(index, found_index)
        }

        (Place::Immediate(authored), Place::Immediate(found)) => authored.accepts(found),
        _ => authored == found,
    }
}

fn accepts(authored: &Action, found: &Action, names: &mut Renaming) -> bool {
    match (authored, found) {
        (
            Action::Step { mnemonic, places },
            Action::Step {
                mnemonic: found_mnemonic,
                places: found_places,
            },
        ) => {
            mnemonic == found_mnemonic
                && places
                    .iter()
                    .zip(found_places)
                    .all(|(authored, found)| accepts_place(*authored, *found, names))
        }

        _ => authored == found,
    }
}

impl Shape {
    pub fn of(pattern: &Pattern) -> Option<Self> {
        let [first, second] = FILLS.map(|fill| decode_authored(pattern, fill));

        let (first, second) = (first?, second?);

        let starts_at_entry = saves_register(first.first()?);
        let first = canonical(&first, starts_at_entry);
        let second = canonical(&second, starts_at_entry);

        if first.len() != second.len() {
            return None;
        }

        let actions = first
            .into_iter()
            .zip(second)
            .map(|(one, other)| merge(one.action, other.action))
            .collect::<Option<Vec<_>>>()?;

        Some(Self { actions })
    }

    pub fn find_in(&self, function: &[Instruction], from_entry: bool) -> Vec<Match> {
        let tokens = canonical(function, from_entry);

        tokens
            .windows(self.actions.len())
            .enumerate()
            .filter(|(_, window)| self.accepts(window))
            .map(|(at, window)| {
                let first = window
                    .iter()
                    .map(|token| token.first)
                    .min()
                    .unwrap_or_default();
                let end = tokens
                    .get(at + self.actions.len())
                    .map_or(function.len(), |token| token.first)
                    .max(first);

                Match {
                    at: function[first].ip() as usize,
                    instructions: function[first..end].to_vec(),
                }
            })
            .collect()
    }

    fn accepts(&self, window: &[Token]) -> bool {
        let mut names = Renaming::default();

        self.actions
            .iter()
            .zip(window)
            .all(|(authored, token)| accepts(authored, &token.action, &mut names))
    }
}

pub fn decode_function(code: &[u8], at: usize) -> Vec<Instruction> {
    Decoder::with_ip(BITNESS, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORED: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 44 89 4c 24 ? \
                            4d 89 c5 49 89 cc 49 89 d7 89 f3";

    fn shape(text: &str) -> Shape {
        Shape::of(&text.parse().unwrap()).unwrap()
    }

    fn code(text: &str) -> Vec<Instruction> {
        let pattern: Pattern = text.parse().unwrap();

        decode_function(&pattern.filled_with(0), 0x1000)
    }

    fn starts(authored: &str, function: &str) -> Vec<usize> {
        shape(authored)
            .find_in(&code(function), true)
            .iter()
            .map(|found| found.at)
            .collect()
    }

    #[test]
    fn other_kept_registers_still_match() {
        let same = "55 41 57 41 56 41 55 41 54 53 48 81 ec e8 02 00 00 44 89 4c 24 1c \
                    4d 89 c5 49 89 cc 49 89 d7 89 f3";
        let renamed = "55 41 57 41 56 41 55 41 54 53 48 81 ec a8 03 00 00 44 89 4c 24 2c \
                       4d 89 c5 48 89 cb 49 89 d7 89 f5";

        assert_eq!(starts(AUTHORED, same), [0x1000]);
        assert_eq!(starts(AUTHORED, renamed), [0x1000]);
    }

    #[test]
    fn one_register_never_stands_for_two() {
        let collapsed = "55 41 57 41 56 41 55 41 54 53 48 81 ec a8 03 00 00 44 89 4c 24 2c \
                         4d 89 c5 49 89 cd 49 89 d7 89 f3";

        assert!(starts(AUTHORED, collapsed).is_empty());
    }

    #[test]
    fn arguments_keep_their_registers() {
        let swapped = "55 41 57 41 56 41 55 41 54 53 48 81 ec a8 03 00 00 44 89 4c 24 2c \
                       4d 89 c5 49 89 d4 49 89 cf 89 fb";

        assert!(starts(AUTHORED, swapped).is_empty());
    }

    #[test]
    fn argument_saves_match_in_any_order() {
        let reordered = "55 41 57 41 56 53 48 83 ec 58 89 f3 49 89 d7 49 89 cc 4d 89 c5 \
                         44 89 4c 24 2c";

        assert_eq!(starts(AUTHORED, reordered), [0x1000]);
    }

    #[test]
    fn a_probed_frame_is_a_frame() {
        let probed = "53 48 81 ec 00 10 00 00 48 c7 04 24 00 00 00 00 48 81 ec 80 00 00 00 \
                      48 89 fb ff 15 00 00 00 00";

        assert_eq!(starts("53 48 83 ec ? 48 89 fb ff 15", probed), [0x1000]);
    }

    #[test]
    fn one_value_is_set_in_many_ways() {
        let authored = "be 03 00 00 00 31 d2 ff 15";

        assert_eq!(
            starts(authored, "90 6a 03 5e ba 00 00 00 00 ff 15 00 00 00 00"),
            [0x1001]
        );
        assert!(starts(authored, "90 6a 04 5e 31 d2 ff 15 00 00 00 00").is_empty());
    }

    #[test]
    fn authored_offsets_are_kept_and_wildcards_are_not() {
        let authored = "48 8b 43 28 48 8b 8b ? ? ? ? ff 15";

        assert_eq!(
            starts(
                authored,
                "49 8b 46 28 49 8b 8e 10 02 00 00 ff 15 00 00 00 00"
            ),
            [0x1000]
        );
        assert!(
            starts(
                authored,
                "49 8b 46 30 49 8b 8e 10 02 00 00 ff 15 00 00 00 00"
            )
            .is_empty()
        );
    }

    #[test]
    fn a_match_hands_out_its_instructions() {
        let function = code("90 48 89 df e8 10 00 00 00 48 83 f8 01 c3");
        let found = shape("48 89 df e8 ? ? ? ? 48 83 f8 01").find_in(&function, true);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].instructions.len(), 3);
        assert_eq!(
            found[0].calls().map(Instruction::near_branch64).next(),
            Some(0x1019)
        );
    }
}
