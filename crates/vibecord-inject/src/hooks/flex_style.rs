use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::{image::MainImage, parts::Part, scan::Pattern};

const SETTER_DECODE_BYTES: usize = 0x60;
const SEARCH_RADIUS: usize = 0x40_0000;
const FULL_SIZE: &str = "48 b9 ? ? ? ? 00 00 80 3f 48 89 88 ? ? ? ? 48 89 88 ? ? ? ?";
const FULL_LENGTH: &str = "48 b9 ? ? ? ? 00 00 80 3f 48 89 88";
const WIDTH_FIELD_AT: usize = 13;
const HEIGHT_FIELD_AT: usize = 20;
const LENGTH_FIELD_BYTES: u32 = 8;
const OVERFLOW_BOTH_AXES: &str = "c6 81 ? ? ? ? 02 48 8b 00 c6 80 ? ? ? ? 02";
const OVERFLOW_FIELDS_AFTER_LOAD: usize = 13;
const OVERFLOW_X_AT: usize = 2;
const OVERFLOW_Y_AT: usize = 12;
const ENTRY_SEARCH: usize = 0x80;
const FOUR_SIDES: &str = "0f 28 05 ? ? ? ? 0f 11 80 ? ? ? ? 0f 11 80 ? ? ? ?";
const FOUR_SIDES_CONSTANT_AT: usize = 3;
const FOUR_SIDES_LOAD_LEN: usize = 7;
const FOUR_SIDES_FIRST_FIELD_AT: usize = 10;
const FOUR_SIDES_SECOND_FIELD_AT: usize = 17;
const EDGE_PAIR_BYTES: usize = 16;
const LENGTH_BYTES: usize = 8;
const BACKGROUND_FROM_RDX: &str = "48 c7 80 ? ? ? ? 00 00 00 00 0f 10 02 0f 11 80 ? ? ? ? \
    0f 57 c0 0f 11 80 ? ? ? ? 0f 11 80 ? ? ? ? 0f 11 80 ? ? ? ?";
const BACKGROUND_FROM_R8: &str = "48 c7 80 ? ? ? ? 00 00 00 00 41 0f 10 00 0f 11 80 ? ? ? ? \
    0f 57 c0 0f 11 80 ? ? ? ? 0f 11 80 ? ? ? ? 0f 11 80 ? ? ? ?";
const ARENA_POINTER_AT: usize = 8;
const REMS_TAG: u64 = 1;
const NO_LENGTH: u64 = 0;
const GUTTER_SIDES: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x3f, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x3f,
];
const SHORT_DISPLACEMENT: usize = 1;
const NEAR_DISPLACEMENT: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaddingFields {
    pub style: usize,
    pub top: usize,
}

impl PaddingFields {
    pub fn right(self) -> usize {
        self.top + LENGTH_BYTES
    }

    pub fn bottom(self) -> usize {
        self.top + EDGE_PAIR_BYTES
    }

    pub fn left(self) -> usize {
        self.top + EDGE_PAIR_BYTES + LENGTH_BYTES
    }

    pub fn write_rems(self, div: *mut u8, [top, right, bottom, left]: [f32; 4]) {
        let length = |value: f32| {
            if value == 0.0 {
                NO_LENGTH
            } else {
                (u64::from(value.to_bits()) << 32) | REMS_TAG
            }
        };

        unsafe {
            let arena = div.add(ARENA_POINTER_AT).cast::<*mut u8>().read_unaligned();
            let style = arena.add(self.style).cast::<*mut u8>().read_unaligned();

            for (side, value) in [
                (self.top, top),
                (self.right(), right),
                (self.bottom(), bottom),
                (self.left(), left),
            ] {
                style.add(side).cast::<u64>().write_unaligned(length(value));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSetters {
    pub full_width: usize,
    pub overflow_hidden: usize,
    pub gutter: usize,
    pub background: Option<usize>,
    pub padding: PaddingFields,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetterShape {
    prefix: Vec<String>,
    suffix: Vec<String>,
    entry: Vec<String>,
    element_load: Vec<String>,
    style_offset: u32,
}

fn tokens(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes.iter().map(|byte| format!("{byte:02x}"))
}

fn branch_displacement(instruction: &Instruction) -> usize {
    let branches = matches!(
        instruction.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    );

    match (branches, instruction.len()) {
        (false, _) => 0,
        (true, 2) => SHORT_DISPLACEMENT,
        (true, _) => NEAR_DISPLACEMENT,
    }
}

fn loads_through(instruction: &Instruction, base: Option<Register>) -> Option<Register> {
    let loads = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_index() == Register::None
        && !matches!(
            instruction.memory_base(),
            Register::RSP | Register::RIP | Register::None
        )
        && base.is_none_or(|base| instruction.memory_base() == base);

    loads.then(|| instruction.op0_register())
}

fn stores_byte_through(instruction: &Instruction, base: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.op1_kind() == OpKind::Immediate8
}

fn sets_copy_size(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        // The settings view's fluent element builders use System V's third
        // argument register on Linux and Win64's on Windows.  The rest of
        // this resolver derives its byte pattern from the live function, so
        // accepting both only covers the ABI difference.
        && matches!(instruction.op0_register(), Register::EDX | Register::R8D)
        && instruction.op1_kind() == OpKind::Immediate32
}

pub fn setter_shape(code: &[u8], start: usize) -> Option<SetterShape> {
    let instructions: Vec<Instruction> =
        Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE)
            .into_iter()
            .take_while(|instruction| !instruction.is_invalid())
            .collect();

    let at = instructions.windows(4).position(|window| {
        loads_through(&window[0], None).is_some_and(|element| {
            loads_through(&window[1], Some(element)).is_some_and(|style| {
                stores_byte_through(&window[2], style) && sets_copy_size(&window[3])
            })
        })
    })?;

    let bytes_of = |instruction: &Instruction| {
        let from = instruction.ip() as usize - start;

        &code[from..from + instruction.len()]
    };

    let entry_len = instructions
        .iter()
        .position(|instruction| {
            loads_through(instruction, None).is_some()
                && matches!(instruction.memory_base(), Register::RSI | Register::RDX)
        })
        .filter(|entry| *entry > 0 && *entry <= at)?;

    let prefix = instructions[..at + 2]
        .iter()
        .flat_map(|instruction| {
            let bytes = bytes_of(instruction);
            let fixed = bytes.len() - branch_displacement(instruction);

            tokens(&bytes[..fixed]).chain(std::iter::repeat_n("?".to_owned(), bytes.len() - fixed))
        })
        .collect();

    Some(SetterShape {
        prefix,
        suffix: tokens(bytes_of(&instructions[at + 3])).collect(),
        entry: instructions[..entry_len]
            .iter()
            .flat_map(|instruction| tokens(bytes_of(instruction)))
            .collect(),
        element_load: tokens(bytes_of(&instructions[at])).collect(),
        style_offset: u32::try_from(instructions[at + 1].memory_displacement64()).ok()?,
    })
}

fn pattern(shape: &SetterShape, store: &str) -> Option<Pattern> {
    shape
        .prefix
        .iter()
        .map(String::as_str)
        .chain([store])
        .chain(shape.suffix.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
        .parse()
        .ok()
}

fn field_at(window: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(window.get(at..at + 4)?.try_into().ok()?))
}

fn joined(tokens: &[String]) -> String {
    tokens.join(" ")
}

fn overflow_hidden(shape: &SetterShape, window: &[u8]) -> Option<usize> {
    let offset = joined(&tokens(&shape.style_offset.to_le_bytes()).collect::<Vec<_>>());
    let body = format!(
        "{} 48 8b 88 {offset} 48 05 {offset} {OVERFLOW_BOTH_AXES} {}",
        joined(&shape.element_load),
        joined(&shape.suffix)
    );
    let fields_at = shape.element_load.len() + OVERFLOW_FIELDS_AFTER_LOAD;

    let entry: Pattern = joined(&shape.entry).parse().ok()?;

    let starts: Vec<usize> = body
        .parse::<Pattern>()
        .ok()?
        .find_all(window)
        .into_iter()
        .filter(|at| {
            let x = field_at(window, at + fields_at + OVERFLOW_X_AT);
            let y = field_at(window, at + fields_at + OVERFLOW_Y_AT);

            x.is_some() && x.and_then(|x| x.checked_add(1)) == y
        })
        .filter_map(|at| {
            let from = at.saturating_sub(ENTRY_SEARCH);

            entry
                .find_all(&window[from..at])
                .last()
                .map(|offset| from + offset)
        })
        .collect();

    starts.first().copied()
}

fn padding_fields(shape: &SetterShape, window: &[u8], at: usize) -> Option<PaddingFields> {
    let load_at = at + shape.prefix.len();
    let first = usize::try_from(field_at(window, load_at + FOUR_SIDES_FIRST_FIELD_AT)?).ok()?;
    let second = usize::try_from(field_at(window, load_at + FOUR_SIDES_SECOND_FIELD_AT)?).ok()?;

    let top = first.min(second);

    (first.abs_diff(second) == EDGE_PAIR_BYTES).then_some(PaddingFields {
        style: usize::try_from(shape.style_offset).ok()?,
        top,
    })
}

fn gutter<'a>(
    shape: &SetterShape,
    window: &[u8],
    base: usize,
    read: impl Fn(usize, usize) -> Option<&'a [u8]>,
) -> Option<(usize, PaddingFields)> {
    let load_at = shape.prefix.len();

    let candidates: Vec<(usize, PaddingFields)> = pattern(shape, FOUR_SIDES)?
        .find_all(window)
        .into_iter()
        .filter_map(|at| padding_fields(shape, window, at).map(|padding| (at, padding)))
        .collect();

    // Linux currently exposes the 0.75rem edge preset verbatim. The Win64
    // build uses an equivalent four-edge method with a folded constant, so
    // prefer the known preset but accept the first verified edge setter. Its
    // stores still name adjacent style fields and it has the exact fluent
    // builder shape derived above.
    let preferred = candidates.iter().find(|(at, _)| {
        let Some(displacement) = field_at(window, at + load_at + FOUR_SIDES_CONSTANT_AT) else {
            return false;
        };

        let constant = (base + at + load_at + FOUR_SIDES_LOAD_LEN)
            .wrapping_add_signed(displacement as i32 as isize);

        read(constant, GUTTER_SIDES.len()) == Some(&GUTTER_SIDES[..])
    });

    preferred.copied().or_else(|| candidates.into_iter().next())
}

fn background(shape: &SetterShape, window: &[u8]) -> Option<usize> {
    let candidates: Vec<usize> = [BACKGROUND_FROM_RDX, BACKGROUND_FROM_R8]
        .into_iter()
        .flat_map(|store| {
            pattern(shape, store)
                .into_iter()
                .flat_map(|pattern| pattern.find_all(window))
        })
        .collect();

    match candidates.as_slice() {
        [setter] => Some(*setter),
        _ => None,
    }
}

pub fn pick_setters<'a>(
    shape: &SetterShape,
    window: &[u8],
    base: usize,
    read: impl Fn(usize, usize) -> Option<&'a [u8]>,
) -> Option<CellSetters> {
    let prefix_len = shape.prefix.len();

    let widths: Vec<u32> = pattern(shape, FULL_SIZE)?
        .find_all(window)
        .into_iter()
        .filter_map(|at| {
            let width = field_at(window, at + prefix_len + WIDTH_FIELD_AT)?;
            let height = field_at(window, at + prefix_len + HEIGHT_FIELD_AT)?;

            (height == width.checked_add(LENGTH_FIELD_BYTES)?).then_some(width)
        })
        .collect();

    let width = *widths.first()?;

    if widths.iter().any(|other| *other != width) {
        return None;
    }

    let field: String = tokens(&width.to_le_bytes()).collect::<Vec<_>>().join(" ");
    let full_width = format!("{FULL_LENGTH} {field}");

    let at = *pattern(shape, &full_width)?.find_all(window).first()?;

    let (gutter, padding) = gutter(shape, window, base, read)?;

    Some(CellSetters {
        full_width: base + at,
        overflow_hidden: base + overflow_hidden(shape, window)?,
        gutter: base + gutter,
        background: background(shape, window).map(|setter| base + setter),
        padding,
    })
}

pub fn resolve(image: &MainImage, flex_column: usize) -> Option<CellSetters> {
    let code = image
        .code(flex_column, SETTER_DECODE_BYTES)
        .or_else(|| image.code(flex_column, 1))
        .part("code")?;
    let shape = setter_shape(code, flex_column).part("shape")?;
    let (base, window) = image
        .code_around(flex_column, SEARCH_RADIUS)
        .part("base, window")?;

    pick_setters(&shape, window, base, |address, len| {
        image.readable(address, len)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLEX_COLUMN: [u8; 72] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x06, 0x48, 0x85,
        0xc0, 0x74, 0x06, 0x80, 0x78, 0x10, 0x00, 0x74, 0x2e, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x80, 0x10, 0x04, 0x00, 0x00, 0xc6, 0x80, 0x78, 0x02, 0x00, 0x00, 0x01, 0xba, 0x88, 0x00,
        0x00, 0x00, 0x4c, 0x89, 0xf7, 0x48, 0x89, 0xde, 0xff, 0x15, 0xdd, 0x23, 0x70, 0x04, 0x4c,
        0x89, 0xf0, 0x48, 0x83, 0xc4, 0x08, 0x5b, 0x41, 0x5e, 0xc3, 0xcc, 0xcc,
    ];

    const FULL_SIZE_SETTER: [u8; 70] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x06, 0x48, 0x85,
        0xc0, 0x74, 0x06, 0x80, 0x78, 0x10, 0x00, 0x74, 0x3f, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x80, 0x10, 0x04, 0x00, 0x00, 0x48, 0xb9, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f,
        0x48, 0x89, 0x88, 0xe8, 0x01, 0x00, 0x00, 0x48, 0x89, 0x88, 0xf0, 0x01, 0x00, 0x00, 0xba,
        0x88, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xf7, 0x48, 0x89, 0xde,
    ];

    const FULL_WIDTH_SETTER: [u8; 57] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x06, 0x48, 0x85,
        0xc0, 0x74, 0x06, 0x80, 0x78, 0x10, 0x00, 0x74, 0x38, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x80, 0x10, 0x04, 0x00, 0x00, 0x48, 0xb9, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f,
        0x48, 0x89, 0x88, 0xe8, 0x01, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00,
    ];

    const FULL_HEIGHT_SETTER: [u8; 57] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x06, 0x48, 0x85,
        0xc0, 0x74, 0x06, 0x80, 0x78, 0x10, 0x00, 0x74, 0x38, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x80, 0x10, 0x04, 0x00, 0x00, 0x48, 0xb9, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f,
        0x48, 0x89, 0x88, 0xf0, 0x01, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00,
    ];

    const OVERFLOW_HIDDEN_SETTER: [u8; 118] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x0e, 0x48, 0x85,
        0xc9, 0x74, 0x26, 0x80, 0x79, 0x10, 0x00, 0x74, 0x5e, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x90, 0x10, 0x04, 0x00, 0x00, 0xc6, 0x82, 0x70, 0x02, 0x00, 0x00, 0x02, 0x80, 0x79, 0x10,
        0x00, 0x74, 0x46, 0x48, 0x05, 0x10, 0x04, 0x00, 0x00, 0xeb, 0x18, 0x48, 0x8b, 0x43, 0x08,
        0x48, 0x8b, 0x88, 0x10, 0x04, 0x00, 0x00, 0x48, 0x05, 0x10, 0x04, 0x00, 0x00, 0xc6, 0x81,
        0x70, 0x02, 0x00, 0x00, 0x02, 0x48, 0x8b, 0x00, 0xc6, 0x80, 0x71, 0x02, 0x00, 0x00, 0x02,
        0xba, 0x88, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xf7, 0x48, 0x89, 0xde, 0xff, 0x15, 0x0d, 0x28,
        0x70, 0x04, 0x4c, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x08, 0x5b, 0x41, 0x5e, 0xc3,
    ];

    const PADDING_SETTER: [u8; 61] = [
        0x41, 0x56, 0x53, 0x50, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfe, 0x48, 0x8b, 0x06, 0x48, 0x85,
        0xc0, 0x74, 0x06, 0x80, 0x78, 0x10, 0x00, 0x74, 0x3c, 0x48, 0x8b, 0x43, 0x08, 0x48, 0x8b,
        0x80, 0x10, 0x04, 0x00, 0x00, 0x0f, 0x28, 0x05, 0x00, 0x10, 0x00, 0x00, 0x0f, 0x11, 0x80,
        0xa8, 0x01, 0x00, 0x00, 0x0f, 0x11, 0x80, 0x98, 0x01, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00,
        0x00,
    ];

    fn background_setter() -> Vec<u8> {
        let mut setter = FLEX_COLUMN[..35].to_vec();

        // `bg(Hsla)` has the same fluent-element entry as the sizing
        // setters. It records the solid fill tag, copies its 16-byte HSLA
        // value, then clears the remaining gradient payload.
        setter.extend_from_slice(&[
            0x48, 0xc7, 0x80, 0x50, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0f, 0x10, 0x02,
            0x0f, 0x11, 0x80, 0x58, 0x01, 0x00, 0x00, 0x0f, 0x57, 0xc0, 0x0f, 0x11, 0x80, 0x68,
            0x01, 0x00, 0x00, 0x0f, 0x11, 0x80, 0x78, 0x01, 0x00, 0x00, 0x0f, 0x11, 0x80, 0x88,
            0x01, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00,
        ]);
        setter
    }

    fn padding_constant(window_base: usize, padding_at: usize) -> usize {
        window_base + padding_at + 35 + 7 + 0x1000
    }

    fn window(parts: &[&[u8]]) -> (Vec<u8>, Vec<usize>) {
        let mut bytes = Vec::new();
        let mut starts = Vec::new();

        for part in parts {
            starts.push(bytes.len());
            bytes.extend_from_slice(part);
            bytes.extend_from_slice(&[0xcc; 10]);
        }

        (bytes, starts)
    }

    #[test]
    fn the_shape_wildcards_the_branches_of_the_flex_column_prologue() {
        let shape = setter_shape(&FLEX_COLUMN, 0x1000).unwrap();

        assert_eq!(shape.prefix.len(), 35);
        assert_eq!(shape.prefix[17], "?");
        assert_eq!(shape.prefix[23], "?");
        assert_eq!(shape.prefix[16], "74");
        assert_eq!(shape.suffix, ["ba", "88", "00", "00", "00"]);
    }

    #[test]
    fn finds_the_full_width_setter_from_the_full_size_one_beside_the_flex_column() {
        let shape = setter_shape(&FLEX_COLUMN, 0x1000).unwrap();
        let background = background_setter();
        let (bytes, starts) = window(&[
            &FLEX_COLUMN,
            &FULL_HEIGHT_SETTER,
            &FULL_SIZE_SETTER,
            &FULL_WIDTH_SETTER,
            &OVERFLOW_HIDDEN_SETTER,
            &background,
            &PADDING_SETTER,
            &PADDING_SETTER,
        ]);
        let wanted = padding_constant(0x10_0000, starts[7]);
        let read = |address: usize, len: usize| {
            (address == wanted && len == GUTTER_SIDES.len()).then_some(&GUTTER_SIDES[..])
        };

        assert_eq!(
            pick_setters(&shape, &bytes, 0x10_0000, read),
            Some(CellSetters {
                full_width: 0x10_0000 + starts[3],
                overflow_hidden: 0x10_0000 + starts[4],
                gutter: 0x10_0000 + starts[7],
                background: Some(0x10_0000 + starts[5]),
                padding: PaddingFields {
                    style: 0x410,
                    top: 0x198,
                },
            })
        );
    }

    #[test]
    fn the_padding_sides_follow_the_top_in_edge_order() {
        let padding = PaddingFields {
            style: 0x410,
            top: 0x198,
        };

        assert_eq!(
            [padding.right(), padding.bottom(), padding.left()],
            [0x1a0, 0x1a8, 0x1b0]
        );
    }

    #[test]
    fn without_a_full_size_setter_the_width_field_is_unknown() {
        let shape = setter_shape(&FLEX_COLUMN, 0x1000).unwrap();
        let (bytes, _) = window(&[
            &FLEX_COLUMN,
            &FULL_HEIGHT_SETTER,
            &FULL_WIDTH_SETTER,
            &OVERFLOW_HIDDEN_SETTER,
            &PADDING_SETTER,
        ]);

        assert_eq!(
            pick_setters(&shape, &bytes, 0, |_, _| Some(&GUTTER_SIDES[..])),
            None
        );
    }

    #[test]
    fn a_function_without_a_style_store_has_no_shape() {
        assert_eq!(setter_shape(&[0x90, 0x90, 0xc3], 0x1000), None);
    }
}
