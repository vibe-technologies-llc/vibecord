use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::{image::MainImage, scan::Pattern};

pub const ICON_TOKEN: &[u8] = b"interactive-text-default";
pub const DANGER_TOKEN: &[u8] = b"icon-feedback-critical";

const LOOKUP_DECODE: usize = 0x30;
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

fn decode(code: &[u8], at: usize) -> Vec<Instruction> {
    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
}

fn length_argument(instructions: &[Instruction]) -> Option<u64> {
    instructions.windows(2).find_map(|pair| {
        let pushed = pair[0].mnemonic() == Mnemonic::Push
            && pair[1].mnemonic() == Mnemonic::Pop
            && pair[1].op0_register() == Register::RCX;
        let moved = pair[0].mnemonic() == Mnemonic::Mov
            && pair[0].op0_kind() == OpKind::Register
            && pair[0].op0_register() == Register::ECX
            && pair[0].op1_kind() == OpKind::Immediate32;

        if pushed {
            Some(pair[0].immediate64())
        } else if moved {
            Some(u64::from(pair[0].immediate32()))
        } else {
            None
        }
    })
}

pub fn field_in_arm(code: &[u8], at: usize, token_len: usize) -> Option<usize> {
    let instructions = decode(code, at);

    if length_argument(&instructions)? != token_len as u64 {
        return None;
    }

    let test_at = instructions.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Test && instruction.op0_register() == Register::AL
    })?;
    let add = instructions.get(test_at + 2)?;

    let adds_field = add.mnemonic() == Mnemonic::Add
        && add.op0_kind() == OpKind::Register
        && add.op1_kind() == OpKind::Immediate32to64;

    adds_field
        .then(|| usize::try_from(add.immediate32to64()).ok())
        .flatten()
}

pub fn field_offset(image: &MainImage, token: &[u8]) -> Option<usize> {
    let mut offsets: Vec<usize> = image
        .lea_references(&image.find_data(token))
        .into_iter()
        .filter_map(|site| field_in_arm(image.code(site, LOOKUP_DECODE)?, site, token.len()))
        .collect();

    offsets.sort_unstable();
    offsets.dedup();

    match offsets[..] {
        [offset] => Some(offset),
        _ => None,
    }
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
    let icon = field_offset(image, ICON_TOKEN)?;
    let danger = field_offset(image, DANGER_TOKEN)?;
    let (base, window) = image.code_before(call, FRAME_REACH)?;

    let frame = frame_theme_in(window, base, call, icon)?;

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

    const ATTACH_READ: [u8; 42] = [
        0x48, 0x8b, 0x8c, 0x24, 0x28, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x84, 0x24, 0x30, 0x01, 0x00,
        0x00, 0x48, 0x85, 0xc9, 0x74, 0x0f, 0x83, 0xf9, 0x02, 0x75, 0x06, 0x48, 0x83, 0xc0, 0x10,
        0xeb, 0x04, 0x48, 0x83, 0xc0, 0x70, 0x8b, 0x90, 0xb0, 0x06, 0x00, 0x00,
    ];

    const CRITICAL_ARM: [u8; 30] = [
        0x48, 0x8d, 0x15, 0x00, 0x00, 0x00, 0x00, 0x6a, 0x16, 0x59, 0x4c, 0x89, 0xff, 0x4c, 0x89,
        0xf6, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x84, 0xc0, 0x74, 0x0c, 0x48, 0x81, 0xc3, 0xec, 0x05,
    ];

    fn arm() -> Vec<u8> {
        let mut code = CRITICAL_ARM.to_vec();

        code.extend_from_slice(&[0x00, 0x00, 0xe9, 0x00, 0x00, 0x00, 0x00]);
        code
    }

    #[test]
    fn the_frame_read_parses() {
        assert!(FRAME_READ.parse::<Pattern>().is_ok());
    }

    #[test]
    fn a_lookup_arm_names_its_field() {
        assert_eq!(
            field_in_arm(&arm(), 0x1000, DANGER_TOKEN.len()),
            Some(0x5ec)
        );
    }

    #[test]
    fn an_arm_for_a_longer_name_is_not_taken() {
        assert_eq!(field_in_arm(&arm(), 0x1000, 12), None);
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
