use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::locate::{
    PagePicks, call_target, decode, decode_before, decode_function, takes_any_element, vote, writes,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlagSetter {
    pub function: usize,
    pub flag: u32,
    pub element_size: u32,
}

pub struct ShapedPage {
    pub picks: PagePicks,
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
}
