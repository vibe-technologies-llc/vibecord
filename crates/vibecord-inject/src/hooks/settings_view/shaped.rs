use std::collections::HashMap;

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

use super::{
    super::{
        asm::{self, WORD, offset_from, read_word, register_copy, slot_call_target},
        ffi::SCRATCH_BYTES,
    },
    locate::{
        Heading, HeadingMake, PagePicks, call_target, decode, decode_before, decode_function,
        takes_any_element, vote, writes,
    },
};
use crate::{image::MainImage, parts::Part, scan::Pattern};

const FLAG_SETTER: &str = "41 56 53 50 48 89 f3 49 89 fe 48 8b 06 48 85 c0 74 ? 80 78 10 00 74 ? \
                           48 8b 43 08 48 8b 80 ? ? 00 00 c6 80 ? ? 00 00 01 ba ? ? 00 00";
const FLAG_AT: usize = 37;
const SIZE_AT: usize = 43;
const SETTER_BYTES: usize = 47;
const SITE_BEFORE_BYTES: usize = 0x60;
const SITE_AFTER_BYTES: usize = 0x200;
const ELEMENT_CONVERSION_BYTES: usize = 0x80;
const LONGEST_SOURCE_PATH: usize = 0x200;
const MIN_SITES: usize = 8;
const HEADING_TYPE_NAME: &[u8] = b"leyline::hosted::display::Heading";
const HEADING_VARIANT_NAME: &[u8] = b"heading-lg/semibold";
const HEADING_VARIANT_PREFIX: &[u8] = b"heading-";
const HEADING_NAME_STORE_REACH: usize = 4;
const HEADING_FUNCTION_REACH: usize = 0x200;
const HEADING_CHILD_MAX_BYTES: usize = 0x100;
const HEADING_MAKER_MAX_BYTES: usize = 0x100;
const HEADING_BEFORE_BYTES: usize = 0x80;
const HEADING_LOCATION_REACH: usize = 4;
const HEADING_MIN_VOTES: usize = 2;
const VARIANT_ENTRY_BYTES: usize = 5 * WORD;
const MOST_VARIANT_STEPS: usize = 32;
const MAX_VARIANT_NAME_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlagSetter {
    pub function: usize,
    pub flag: u32,
    pub element_size: u32,
}

pub struct ShapedPage {
    pub picks: PagePicks,
    pub heading: Option<Heading>,
    pub into_any: usize,
    pub child: usize,
}

pub fn flex_column_pair(setters: &[FlagSetter]) -> Option<(FlagSetter, FlagSetter)> {
    let mut pairs = setters.iter().flat_map(|flex| {
        setters
            .iter()
            .filter(|column| {
                column.element_size == flex.element_size
                    && flex.flag.checked_add(1) == Some(column.flag)
            })
            .map(move |column| (*flex, *column))
    });

    let pair = pairs.next()?;

    pairs.next().is_none().then_some(pair)
}

fn flag_setters(image: &MainImage) -> Vec<FlagSetter> {
    let Ok(pattern) = FLAG_SETTER.parse::<Pattern>() else {
        return Vec::new();
    };

    image
        .find_all(&pattern)
        .into_iter()
        .filter_map(|function| {
            let code = image.code(function, SETTER_BYTES)?;
            let word = |at: usize| Some(u32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?));

            Some(FlagSetter {
                function,
                flag: word(FLAG_AT)?,
                element_size: word(SIZE_AT)?,
            })
        })
        .collect()
}

fn calls_of<'a>(
    image: &'a MainImage,
    code: &'a [Instruction],
) -> impl DoubleEndedIterator<Item = (usize, usize)> + 'a {
    code.iter().enumerate().filter_map(|(index, instruction)| {
        call_target(image, instruction).map(|target| (index, target))
    })
}

fn names_a_location(image: &MainImage, address: usize) -> bool {
    let start = image.word_at(address);
    let len = image.word_at(address + size_of::<usize>());

    start.zip(len).is_some_and(|(start, len)| {
        (1..=LONGEST_SOURCE_PATH).contains(&len) && image.readable(start, len).is_some()
    })
}

fn div_before(image: &MainImage, site: usize, flex: usize) -> Option<(usize, usize)> {
    let code = decode_before(image, site, SITE_BEFORE_BYTES);
    let mut calls = calls_of(image, &code).rev();

    let (_, previous) = calls.next()?;
    let (div_at, div) = calls.next().filter(|_| previous == flex)?;
    let location = code[..div_at]
        .iter()
        .rev()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand()
        })
        .map(|lea| lea.ip_rel_memory_address() as usize)
        .filter(|&location| names_a_location(image, location))?;

    Some((div, location))
}

pub fn converts_an_element(code: &[Instruction], element_size: u32) -> bool {
    let reads_the_arena_flag = code.iter().any(|instruction| {
        instruction.segment_prefix() == Register::FS && instruction.mnemonic() == Mnemonic::Mov
    });
    let copies_the_element = code.iter().any(|instruction| {
        writes(instruction, Register::EDX)
            && instruction.op1_kind() == OpKind::Immediate32
            && instruction.immediate32() == element_size
    });

    reads_the_arena_flag && copies_the_element
}

fn names_heading_element(image: &MainImage, site: usize) -> bool {
    decode(image, site, HEADING_NAME_STORE_REACH * 15)
        .iter()
        .take(HEADING_NAME_STORE_REACH)
        .any(|store| {
            store.mnemonic() == Mnemonic::Mov
                && store.op0_kind() == OpKind::Memory
                && matches!(
                    store.op1_kind(),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate32
                )
                && store.immediate(1) == HEADING_TYPE_NAME.len() as u64
        })
}

fn heading_into_any(image: &MainImage) -> Option<usize> {
    let names = image.find_data(HEADING_TYPE_NAME);

    let mut found: Vec<usize> = image
        .lea_references(&names)
        .into_iter()
        .filter(|&site| names_heading_element(image, site))
        .filter_map(|site| {
            let function = asm::function_containing(image, site, HEADING_FUNCTION_REACH)?;
            let size = decode_function(image, function, site - function)
                .iter()
                .find(|instruction| {
                    writes(instruction, Register::EDX)
                        && instruction.op1_kind() == OpKind::Immediate32
                })?
                .immediate32() as usize;

            (size > 0 && size <= SCRATCH_BYTES).then_some(function)
        })
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [function] => Some(function),
        _ => None,
    }
}

pub fn is_div_child_of(
    code: &[Instruction],
    slot_target: impl Fn(&Instruction) -> Option<usize>,
    into_any: usize,
    div_size: u32,
) -> bool {
    let Some((call_at, target)) = code
        .iter()
        .enumerate()
        .find_map(|(at, instruction)| Some((at, slot_target(instruction)?)))
    else {
        return false;
    };

    if target != into_any {
        return false;
    }

    let has_location = code[call_at.saturating_sub(HEADING_LOCATION_REACH)..call_at]
        .iter()
        .any(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea && instruction.is_ip_rel_memory_operand()
        });
    let copy = code
        .iter()
        .rev()
        .find(|instruction| {
            writes(instruction, Register::EDX) && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(Instruction::immediate32);

    has_location && copy == Some(div_size)
}

fn heading_children(image: &MainImage, into_any: usize, div_size: u32) -> Vec<usize> {
    let slots = image.words_within(into_any..into_any + 1);

    image
        .functions_holding(&image.call_references(&slots))
        .into_iter()
        .filter(|function| function.len() <= HEADING_CHILD_MAX_BYTES)
        .filter(|function| {
            let code = decode_function(image, function.start, function.len());

            is_div_child_of(
                &code,
                |instruction| slot_call_target(image, instruction),
                into_any,
                div_size,
            )
        })
        .map(|function| function.start)
        .collect()
}

pub fn is_heading_new(code: &[Instruction]) -> bool {
    let Some(ret_at) = code
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Ret)
    else {
        return false;
    };
    let body = &code[..ret_at];

    let is_leaf = body
        .iter()
        .all(|instruction| instruction.mnemonic() != Mnemonic::Call);
    let returns_out = body
        .iter()
        .any(|instruction| register_copy(instruction) == Some((Register::RAX, Register::RDI)));
    let reads_text_head = body.iter().any(|instruction| {
        matches!(instruction.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            && instruction.op1_kind() == OpKind::Memory
            && offset_from(instruction, Register::RDX) == Some(0)
    });
    let reads_text_tail = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Memory
            && offset_from(instruction, Register::RDX) == Some(2 * WORD)
    });
    let stores_variant = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RDI
            && instruction.memory_size() == MemorySize::UInt16
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::SI
    });

    is_leaf && returns_out && reads_text_head && reads_text_tail && stores_variant
}

pub fn variant_before_call(arguments: &[Instruction]) -> Option<u32> {
    let set = arguments.iter().rev().find(|instruction| {
        instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && matches!(
                instruction.op0_register(),
                Register::ESI | Register::RSI | Register::SI
            )
    })?;

    match set.mnemonic() {
        Mnemonic::Mov
            if matches!(
                set.op1_kind(),
                OpKind::Immediate32 | OpKind::Immediate16 | OpKind::Immediate8
            ) =>
        {
            u32::try_from(set.try_immediate(1).ok()?).ok()
        }

        Mnemonic::Xor
            if set.op1_kind() == OpKind::Register && set.op1_register() == set.op0_register() =>
        {
            Some(0)
        }

        _ => None,
    }
}

fn heading_name_at(image: &MainImage, entry: usize) -> Option<&'static [u8]> {
    let pointer = read_word(image, entry)?;
    let len = read_word(image, entry + WORD)?;

    if !(HEADING_VARIANT_PREFIX.len()..=MAX_VARIANT_NAME_LEN).contains(&len) {
        return None;
    }

    let text = image.readable(pointer, len)?;

    text.starts_with(HEADING_VARIANT_PREFIX).then_some(text)
}

fn heading_variant(image: &MainImage, name: &[u8]) -> Option<u32> {
    let mut found: Vec<u32> = image
        .find_data(name)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter(|&entry| read_word(image, entry + WORD) == Some(name.len()))
        .filter_map(|entry| {
            let previous = entry.checked_sub(VARIANT_ENTRY_BYTES)?;

            heading_name_at(image, previous)?;

            let mut index = 0_u32;
            let mut cursor = entry;

            for _ in 0..MOST_VARIANT_STEPS {
                match cursor.checked_sub(VARIANT_ENTRY_BYTES) {
                    Some(earlier) if heading_name_at(image, earlier).is_some() => {
                        cursor = earlier;
                        index += 1;
                    }

                    _ => break,
                }
            }

            Some(index)
        })
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [variant] => Some(variant),
        _ => None,
    }
}

fn resolve_heading(image: &MainImage, div_size: u32) -> Option<Heading> {
    let into_any = heading_into_any(image)?;
    let children = heading_children(image, into_any, div_size);
    let append = *children.first()?;

    let child_slots: Vec<usize> = children
        .iter()
        .flat_map(|&child| image.words_within(child..child + 1))
        .collect();
    let sites = image.call_references(&child_slots);

    let mut checked: HashMap<usize, bool> = HashMap::new();
    let mut calls: Vec<(usize, Option<u32>)> = Vec::new();

    for site in sites {
        let before = decode_before(image, site, HEADING_BEFORE_BYTES);

        let Some((at, target)) = calls_of(image, &before).rev().find(|&(_, target)| {
            *checked.entry(target).or_insert_with(|| {
                let code = decode(image, target, HEADING_MAKER_MAX_BYTES);

                is_heading_new(&code)
            })
        }) else {
            continue;
        };

        let start = before[..at]
            .iter()
            .rposition(|instruction| instruction.mnemonic() == Mnemonic::Call)
            .map_or(0, |previous| previous + 1);
        let variant = variant_before_call(&before[start..at]);

        calls.push((target, variant));
    }

    let make = vote(calls.iter().map(|(target, _)| *target), HEADING_MIN_VOTES)?;
    let variant = heading_variant(image, HEADING_VARIANT_NAME)?;

    let confirmed = calls
        .iter()
        .any(|&(target, passed)| target == make && passed == Some(variant));

    confirmed.then_some(Heading {
        make: HeadingMake::Variant {
            function: make,
            variant,
        },
        append,
    })
}

pub fn resolve(image: &MainImage) -> Option<ShapedPage> {
    let (flex, column) = flex_column_pair(&flag_setters(image)).part("flex column pair")?;

    let slots = image.words_within(column.function..column.function + 1);
    let sites: Vec<(usize, usize, usize)> = image
        .call_references(&slots)
        .into_iter()
        .filter_map(|site| {
            let (div, location) = div_before(image, site, flex.function)?;

            Some((site, div, location))
        })
        .collect();

    let div = vote(sites.iter().map(|(_, div, _)| *div), MIN_SITES).part("div")?;
    let location = sites
        .iter()
        .filter(|(_, made, _)| *made == div)
        .map(|(_, _, location)| *location)
        .min()
        .part("location")?;

    let mut children = Vec::new();
    let mut conversions = Vec::new();

    for (site, _, _) in sites.iter().filter(|(_, made, _)| *made == div) {
        let code = decode(image, *site, SITE_AFTER_BYTES);

        for (_, target) in calls_of(image, &code) {
            if takes_any_element(image, target) {
                children.push(target);
            } else if converts_an_element(
                &decode_function(image, target, ELEMENT_CONVERSION_BYTES),
                column.element_size,
            ) {
                conversions.push(target);
            }
        }
    }

    Some(ShapedPage {
        picks: PagePicks {
            div,
            location,
            column: [flex.function, column.function],
        },
        heading: resolve_heading(image, column.element_size),
        into_any: vote(conversions, MIN_SITES).part("into any")?,
        child: vote(children, MIN_SITES).part("child")?,
    })
}

#[cfg(test)]
mod tests {
    use super::{super::super::asm, *};

    fn setter(function: usize, flag: u32) -> FlagSetter {
        FlagSetter {
            function,
            flag,
            element_size: 0x88,
        }
    }

    #[test]
    fn flex_and_flex_column_set_neighbouring_flags() {
        let setters = [setter(1, 0x277), setter(2, 0x275), setter(3, 0x278)];

        assert_eq!(
            flex_column_pair(&setters),
            Some((setter(1, 0x277), setter(3, 0x278)))
        );
    }

    #[test]
    fn two_pairs_of_neighbouring_flags_name_no_column() {
        let setters = [
            setter(1, 0x277),
            setter(2, 0x278),
            setter(3, 0x300),
            setter(4, 0x301),
        ];

        assert_eq!(flex_column_pair(&setters), None);
    }

    #[test]
    fn an_element_conversion_reads_the_arena_flag_and_copies_the_element() {
        let code = [
            0x64, 0x48, 0x8b, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00,
        ];
        let code = asm::decode(&code, 0x1000);

        assert!(converts_an_element(&code, 0x88));
        assert!(!converts_an_element(&code, 0x90));
        assert!(!converts_an_element(&code[1..], 0x88));
    }

    #[test]
    fn recognises_hosted_heading_constructor_and_rejects_near_misses() {
        let heading_new = asm::decode(
            &[
                0x48, 0x89, 0xf8, 0x48, 0x8b, 0x4a, 0x10, 0x48, 0x89, 0x4f, 0x78, 0x0f, 0x10, 0x02,
                0x0f, 0x11, 0x47, 0x68, 0x66, 0x89, 0xb7, 0xb4, 0x00, 0x00, 0x00, 0xc3,
            ],
            0x1000,
        );
        let without_variant = asm::decode(
            &[
                0x48, 0x89, 0xf8, 0x48, 0x8b, 0x4a, 0x10, 0x0f, 0x10, 0x02, 0xc3,
            ],
            0x1000,
        );
        let with_call = asm::decode(
            &[
                0x48, 0x89, 0xf8, 0x48, 0x8b, 0x4a, 0x10, 0x0f, 0x10, 0x02, 0x66, 0x89, 0xb7, 0xb4,
                0x00, 0x00, 0x00, 0xe8, 0x00, 0x00, 0x00, 0x00, 0xc3,
            ],
            0x1000,
        );

        assert!(is_heading_new(&heading_new));
        assert!(!is_heading_new(&without_variant));
        assert!(!is_heading_new(&with_call));
    }

    #[test]
    fn recognises_div_child_of_heading_and_reads_variant_argument() {
        let child = asm::decode(
            &[
                0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0x48, 0x89, 0xe7, 0x48, 0x89, 0xd6, 0x48,
                0x89, 0xc2, 0xff, 0x15, 0x20, 0x00, 0x00, 0x00, 0xba, 0x88, 0x00, 0x00, 0x00,
            ],
            0x1000,
        );
        let slot = |instruction: &Instruction| {
            (instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand())
                .then_some(0x5000)
        };

        assert!(is_div_child_of(&child, slot, 0x5000, 0x88));
        assert!(!is_div_child_of(&child, slot, 0x5000, 0x90));
        assert!(!is_div_child_of(&child, slot, 0x6000, 0x88));

        let with_seven = asm::decode(&[0xbe, 0x07, 0x00, 0x00, 0x00], 0x1000);
        let with_zero = asm::decode(&[0x31, 0xf6], 0x1000);
        let clobbered = asm::decode(&[0xbe, 0x07, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc6], 0x1000);

        assert_eq!(variant_before_call(&with_seven), Some(7));
        assert_eq!(variant_before_call(&with_zero), Some(0));
        assert_eq!(variant_before_call(&clobbered), None);
    }
}
