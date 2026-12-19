use std::sync::OnceLock;

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use super::asm::{WORD, decode_at, general_register, read_word};
use crate::{image::MainImage, parts::Part, scan::Pattern};

pub const ICON_TOKEN: &[u8] = b"interactive-text-default";
pub const DANGER_TOKEN: &[u8] = b"icon-feedback-critical";

const NAME_ENTRY: usize = 2 * WORD;
const LONGEST_NAME: usize = 64;
const MOST_NAMES: usize = 0x1000;
const COLOUR_SIZE: usize = size_of::<u32>();
const LOOKUP_DECODE: usize = 0x30;
const COMPARE_REACH: usize = 6;
const ARM_DECODE: usize = 0x20;
const AGREEING_ARMS: usize = 8;
const FRAME_READ: &str = "48 8b 8c 24 ? ? ? ? 48 8b 84 24 ? ? ? ? 48 85 c9 74 ? 83 f9 02 75 ? 48 \
     83 c0 ? eb ? 48 83 c0 ? 8b 90";
const TAG_AT: usize = 4;
const POINTER_AT: usize = 12;
const TAGGED_TWO_AT: usize = 29;
const TAGGED_OTHER_AT: usize = 35;
const FIELD_AT: usize = 38;
const FRAME_REACH: usize = 0x1000;
const TAG_SHIFTED: u32 = 2;
const LAST_TAG: u64 = 2;

static THEME_NAMES: OnceLock<Option<ThemeNames>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTheme {
    pub tag: usize,
    pub pointer: usize,
    pub tagged_two: usize,
    pub tagged_other: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeFields {
    pub frame: FrameTheme,
    pub icon: usize,
    pub danger: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm {
    pub theme: Register,
    pub field: usize,
    pub tail: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeNames {
    pub names: Vec<&'static [u8]>,
    pub origin: isize,
}

impl ThemeNames {
    pub fn field_of(&self, token: &[u8]) -> Option<usize> {
        let mut matching = self
            .names
            .iter()
            .enumerate()
            .filter(|(_, name)| **name == token)
            .map(|(index, _)| index);

        let (Some(index), None) = (matching.next(), matching.next()) else {
            return None;
        };

        usize::try_from(self.origin.checked_add(field_step(index)?)?).ok()
    }
}

fn field_step(index: usize) -> Option<isize> {
    isize::try_from(index.checked_mul(COLOUR_SIZE)?).ok()
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
}

fn name_at(image: &MainImage, entry: usize) -> Option<(usize, &'static [u8])> {
    let pointer = read_word(image, entry)?;
    let len = read_word(image, entry + WORD)?;

    if !(1..=LONGEST_NAME).contains(&len) {
        return None;
    }

    let text = image.readable(pointer, len)?;

    text.iter()
        .all(|byte| is_token_byte(*byte))
        .then_some((pointer, text))
}

fn names_around(image: &MainImage, entry: usize) -> Vec<(usize, &'static [u8])> {
    let mut first = entry;

    for _ in 0..MOST_NAMES {
        match first.checked_sub(NAME_ENTRY) {
            Some(previous) if name_at(image, previous).is_some() => first = previous,
            _ => break,
        }
    }

    (0..MOST_NAMES)
        .map_while(|index| name_at(image, first + index * NAME_ENTRY))
        .collect()
}

fn entries_naming(image: &MainImage, token: &[u8]) -> Vec<usize> {
    image
        .find_data(token)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter(|&entry| read_word(image, entry + WORD) == Some(token.len()))
        .collect()
}

pub fn matched_branch(instructions: &[Instruction]) -> Option<usize> {
    let call = instructions
        .iter()
        .take(COMPARE_REACH)
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
    let [test, branch] = instructions.get(call + 1..call + 3)? else {
        return None;
    };

    let tests_itself = test.mnemonic() == Mnemonic::Test
        && test.op0_kind() == OpKind::Register
        && test.op1_kind() == OpKind::Register
        && test.op0_register() == test.op1_register();
    let equal_when_zero = match test.op0_register() {
        Register::EAX => true,
        Register::AL => false,
        _ => return None,
    };
    let taken_when_equal = match branch.mnemonic() {
        Mnemonic::Je => equal_when_zero,
        Mnemonic::Jne => !equal_when_zero,
        _ => return None,
    };

    let matched = if taken_when_equal {
        branch.near_branch_target()
    } else {
        branch.next_ip()
    };

    tests_itself.then_some(matched as usize)
}

pub fn arm_at(instructions: &[Instruction]) -> Option<Arm> {
    let [add, jump, ..] = instructions else {
        return None;
    };

    let theme = add.op0_register();
    let adds = add.mnemonic() == Mnemonic::Add
        && add.op0_kind() == OpKind::Register
        && general_register(theme) == Some((theme, WORD))
        && matches!(
            add.op1_kind(),
            OpKind::Immediate32to64 | OpKind::Immediate8to64
        );
    let rejoins = jump.mnemonic() == Mnemonic::Jmp && jump.op0_kind() == OpKind::NearBranch64;

    if !(adds && rejoins) {
        return None;
    }

    Some(Arm {
        theme,
        field: usize::try_from(add.immediate(1) as i64).ok()?,
        tail: jump.near_branch_target() as usize,
    })
}

fn arm_origin(index: usize, arm: Arm) -> Option<isize> {
    isize::try_from(arm.field)
        .ok()?
        .checked_sub(field_step(index)?)
}

pub fn field_origin(arms: &[(usize, Arm)]) -> Option<isize> {
    let mut by_tail = arms.to_vec();

    by_tail.sort_unstable_by_key(|(index, arm)| (arm.tail, *index));

    let origins: Vec<Option<isize>> = by_tail
        .chunk_by(|(_, one), (_, other)| one.tail == other.tail)
        .filter(|group| group.len() >= AGREEING_ARMS)
        .map(|group| {
            let (first_index, first) = group[0];

            let origin = arm_origin(first_index, first)?;

            group
                .iter()
                .all(|&(index, arm)| {
                    arm.theme == first.theme && arm_origin(index, arm) == Some(origin)
                })
                .then_some(origin)
        })
        .collect();

    let first = (*origins.first()?)?;

    origins
        .iter()
        .all(|origin| *origin == Some(first))
        .then_some(first)
}

fn lookup_arm(image: &MainImage, site: usize) -> Option<(usize, Arm)> {
    let instructions = decode_at(image, site, LOOKUP_DECODE);
    let lea = instructions.first()?;

    if lea.mnemonic() != Mnemonic::Lea || !lea.is_ip_rel_memory_operand() {
        return None;
    }

    let matched = matched_branch(&instructions)?;

    Some((
        lea.ip_rel_memory_address() as usize,
        arm_at(&decode_at(image, matched, ARM_DECODE))?,
    ))
}

fn calibrated(image: &MainImage, names: Vec<(usize, &'static [u8])>) -> Option<ThemeNames> {
    let mut by_pointer: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .map(|(index, (pointer, _))| (*pointer, index))
        .collect();

    by_pointer.sort_unstable();

    let unique: Vec<(usize, usize)> = by_pointer
        .chunk_by(|one, other| one.0 == other.0)
        .filter_map(|group| match group {
            [only] => Some(*only),
            _ => None,
        })
        .collect();
    let pointers: Vec<usize> = unique.iter().map(|(pointer, _)| *pointer).collect();

    let arms: Vec<(usize, Arm)> = image
        .lea_references(&pointers)
        .into_iter()
        .filter_map(|site| {
            let (pointer, arm) = lookup_arm(image, site)?;
            let at = unique
                .binary_search_by_key(&pointer, |(named, _)| *named)
                .ok()?;

            Some((unique[at].1, arm))
        })
        .collect();

    Some(ThemeNames {
        origin: field_origin(&arms)?,
        names: names.into_iter().map(|(_, name)| name).collect(),
    })
}

fn theme_names(image: &MainImage) -> Option<ThemeNames> {
    let mut found: Vec<ThemeNames> = entries_naming(image, ICON_TOKEN)
        .into_iter()
        .filter_map(|entry| calibrated(image, names_around(image, entry)))
        .collect();

    found
        .sort_unstable_by(|one, other| (&one.names, one.origin).cmp(&(&other.names, other.origin)));
    found.dedup();

    match <[ThemeNames; 1]>::try_from(found) {
        Ok([only]) => Some(only),
        Err(_) => None,
    }
}

pub fn field_offset(image: &MainImage, token: &[u8]) -> Option<usize> {
    THEME_NAMES
        .get_or_init(|| theme_names(image))
        .as_ref()?
        .field_of(token)
}

fn word_at(window: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = window.get(at..at + 4)?.try_into().ok()?;

    usize::try_from(i32::from_le_bytes(bytes)).ok()
}

fn byte_at(window: &[u8], at: usize) -> Option<usize> {
    window.get(at).map(|byte| usize::from(*byte))
}

fn moves_stack(instruction: &Instruction) -> bool {
    matches!(instruction.mnemonic(), Mnemonic::Add | Mnemonic::Sub)
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RSP
}

fn frame_unchanged(window: &[u8], from: usize, to: usize, base: usize) -> bool {
    let Some(code) = window.get(from..to) else {
        return false;
    };

    let mut reached = false;

    for instruction in Decoder::with_ip(64, code, (base + from) as u64, DecoderOptions::NONE) {
        if instruction.is_invalid() || moves_stack(&instruction) {
            return false;
        }

        reached = instruction.next_ip() as usize == base + to;
    }

    reached
}

pub fn frame_theme_in(window: &[u8], base: usize, call: usize, icon: usize) -> Option<FrameTheme> {
    let read = FRAME_READ.parse::<Pattern>().ok()?;
    let to = call.checked_sub(base)?;

    let reads: Vec<(FrameTheme, usize)> = read
        .find_all(window.get(..to)?)
        .into_iter()
        .filter(|&at| frame_unchanged(window, at, to, base))
        .filter_map(|at| {
            Some((
                FrameTheme {
                    tag: word_at(window, at + TAG_AT)?,
                    pointer: word_at(window, at + POINTER_AT)?,
                    tagged_two: byte_at(window, at + TAGGED_TWO_AT)?,
                    tagged_other: byte_at(window, at + TAGGED_OTHER_AT)?,
                },
                word_at(window, at + FIELD_AT)?,
            ))
        })
        .collect();

    let (frame, _) = *reads.last()?;
    let agreed = reads.iter().all(|(other, _)| *other == frame);
    let reads_icon = reads.iter().any(|(_, field)| *field == icon);

    (agreed && reads_icon).then_some(frame)
}

pub fn resolve(image: &MainImage, call: usize) -> Option<ThemeFields> {
    let icon = field_offset(image, ICON_TOKEN).part("icon")?;
    let danger = field_offset(image, DANGER_TOKEN).part("danger")?;
    let (base, window) = image.code_before(call, FRAME_REACH).part("base, window")?;

    let frame = frame_theme_in(window, base, call, icon).part("frame")?;

    Some(ThemeFields {
        frame,
        icon,
        danger,
    })
}

pub fn theme_base(frame: *const u8, theme: FrameTheme) -> Option<*const u8> {
    if frame.is_null() {
        return None;
    }

    let (tag, pointer) = unsafe {
        (
            frame.add(theme.tag).cast::<u64>().read_unaligned(),
            frame
                .add(theme.pointer)
                .cast::<*const u8>()
                .read_unaligned(),
        )
    };

    if pointer.is_null() || tag > LAST_TAG {
        return None;
    }

    let shift = match (tag, tag as u32) {
        (0, _) => 0,
        (_, TAG_SHIFTED) => theme.tagged_two,
        _ => theme.tagged_other,
    };

    Some(pointer.wrapping_add(shift))
}

pub fn colour(frame: *const u8, fields: ThemeFields, field: usize) -> Option<u32> {
    let base = theme_base(frame, fields.frame)?;

    Some(unsafe { base.add(field).cast::<u32>().read_unaligned() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::asm::decode;

    const ATTACH_READ: [u8; 42] = [
        0x48, 0x8b, 0x8c, 0x24, 0x28, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x84, 0x24, 0x30, 0x01, 0x00,
        0x00, 0x48, 0x85, 0xc9, 0x74, 0x0f, 0x83, 0xf9, 0x02, 0x75, 0x06, 0x48, 0x83, 0xc0, 0x10,
        0xeb, 0x04, 0x48, 0x83, 0xc0, 0x70, 0x8b, 0x90, 0xb0, 0x06, 0x00, 0x00,
    ];

    const CRITICAL_ARM: [u8; 30] = [
        0x48, 0x8d, 0x15, 0x00, 0x00, 0x00, 0x00, 0x6a, 0x16, 0x59, 0x4c, 0x89, 0xff, 0x4c, 0x89,
        0xf6, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x84, 0xc0, 0x74, 0x0c, 0x48, 0x81, 0xc3, 0xec, 0x05,
    ];

    const MEMCMP_ARM: [u8; 27] = [
        0x48, 0x8d, 0x35, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xf7, 0x4c, 0x89, 0xfa, 0xff, 0x15,
        0x00, 0x00, 0x00, 0x00, 0x85, 0xc0, 0x0f, 0x84, 0xe5, 0x00, 0x00, 0x00,
    ];

    const FIELD_ARM: [u8; 12] = [
        0x48, 0x81, 0xc3, 0xb0, 0x06, 0x00, 0x00, 0xe9, 0xf4, 0x00, 0x00, 0x00,
    ];

    fn arm() -> Vec<u8> {
        let mut code = CRITICAL_ARM.to_vec();

        code.extend_from_slice(&[0x00, 0x00, 0xe9, 0x00, 0x00, 0x00, 0x00]);
        code
    }

    fn lookup_arm(index: usize, field: usize, tail: usize) -> (usize, Arm) {
        (
            index,
            Arm {
                theme: Register::RBX,
                field,
                tail,
            },
        )
    }

    fn agreeing(count: usize, origin: usize, tail: usize) -> Vec<(usize, Arm)> {
        (0..count)
            .map(|index| lookup_arm(index * 3, origin + index * 3 * COLOUR_SIZE, tail))
            .collect()
    }

    #[test]
    fn a_compare_result_of_zero_takes_the_branch() {
        let instructions = decode(&MEMCMP_ARM, 0x1000);

        assert_eq!(matched_branch(&instructions), Some(0x1100));
    }

    #[test]
    fn a_true_equality_falls_through_to_the_arm() {
        let instructions = decode(&arm(), 0x1000);

        assert_eq!(matched_branch(&instructions), Some(0x1019));
    }

    #[test]
    fn an_arm_adds_its_field_to_the_theme_and_rejoins() {
        let new = decode(&FIELD_ARM, 0x1100);
        let old = decode(&arm()[25..], 0x1019);

        assert_eq!(
            arm_at(&new),
            Some(Arm {
                theme: Register::RBX,
                field: 0x6b0,
                tail: 0x1200,
            })
        );
        assert_eq!(arm_at(&old).map(|arm| arm.field), Some(0x5ec));
    }

    #[test]
    fn arms_of_one_lookup_give_the_first_field() {
        let mut arms = agreeing(AGREEING_ARMS, 0x40, 0x9000);

        arms.extend(agreeing(AGREEING_ARMS + 2, 0x40, 0xa000));
        arms.push(lookup_arm(5, 0x1234, 0xb000));

        assert_eq!(field_origin(&arms), Some(0x40));
    }

    #[test]
    fn one_disagreeing_arm_refuses_the_table() {
        let mut arms = agreeing(AGREEING_ARMS, 0, 0x9000);

        arms.push(lookup_arm(7, 0x5ec, 0x9000));

        assert_eq!(field_origin(&arms), None);
    }

    #[test]
    fn two_lookups_must_agree() {
        let mut arms = agreeing(AGREEING_ARMS, 0, 0x9000);

        arms.extend(agreeing(AGREEING_ARMS, 0x10, 0xa000));

        assert_eq!(field_origin(&arms), None);
        assert_eq!(field_origin(&agreeing(AGREEING_ARMS - 1, 0, 0x9000)), None);
    }

    #[test]
    fn a_token_takes_the_field_its_position_names() {
        let names = ThemeNames {
            names: vec![
                b"icon-feedback-critical",
                b"icon-feedback-info",
                b"interactive-text-default",
                b"interactive-text-default-hover",
            ],
            origin: 0x5ec,
        };
        let twice = ThemeNames {
            names: vec![b"icon-feedback-critical", b"icon-feedback-critical"],
            origin: 0,
        };

        assert_eq!(names.field_of(DANGER_TOKEN), Some(0x5ec));
        assert_eq!(names.field_of(ICON_TOKEN), Some(0x5f4));
        assert_eq!(names.field_of(b"interactive-text"), None);
        assert_eq!(twice.field_of(DANGER_TOKEN), None);
    }

    #[test]
    fn reads_the_frame_slots_the_icon_colour_uses() {
        let mut window = ATTACH_READ.to_vec();

        window.extend_from_slice(&[0x48, 0x89, 0xc7, 0x90]);

        let call = 0x2000 + window.len();

        assert_eq!(
            frame_theme_in(&window, 0x2000, call, 0x6b0),
            Some(FrameTheme {
                tag: 0x128,
                pointer: 0x130,
                tagged_two: 0x10,
                tagged_other: 0x70,
            })
        );
        assert_eq!(frame_theme_in(&window, 0x2000, call, 0x5ec), None);
    }

    #[test]
    fn a_stack_change_between_read_and_call_refuses_the_frame() {
        let mut window = ATTACH_READ.to_vec();

        window.extend_from_slice(&[0x48, 0x83, 0xc4, 0x08]);

        assert_eq!(
            frame_theme_in(&window, 0x2000, 0x2000 + window.len(), 0x6b0),
            None
        );
    }

    #[test]
    fn picks_the_theme_by_its_tag() {
        let theme = FrameTheme {
            tag: 0,
            pointer: 8,
            tagged_two: 0x10,
            tagged_other: 0x70,
        };
        let pointee = [0_u8; 0x100];
        let base = pointee.as_ptr() as usize;

        let frame_with = |tag: u64| {
            let mut frame = [0_u64; 2];

            frame[0] = tag;
            frame[1] = base as u64;
            frame
        };

        for (tag, shift) in [(0, 0), (2, 0x10), (1, 0x70)] {
            let frame = frame_with(tag);

            assert_eq!(
                theme_base(frame.as_ptr().cast(), theme),
                Some((base + shift) as *const u8)
            );
        }

        let unknown = frame_with(3);

        assert_eq!(theme_base(unknown.as_ptr().cast(), theme), None);
    }
}
