use std::ops::Range;

const ELF_MAGIC: &[u8] = b"\x7fELF\x02\x01";
const ELF_HEADER_LEN: usize = 0x40;
const PROGRAM_TABLE: usize = 0x20;
const PROGRAM_ENTRY_LEN: usize = 0x36;
const PROGRAM_COUNT: usize = 0x38;
const PROGRAM_ADDRESS: usize = 0x10;
const UNWIND_TABLE: u32 = 0x6474_e550;
const TABLE_ENCODING: [u8; 4] = [1, 0x1b, 0x03, 0x3b];
const TABLE_HEADER_LEN: usize = 12;
const COUNT_AT: usize = 8;
const ENTRY_LEN: usize = 8;
const RANGE_IN_DESCRIPTION: usize = 12;

pub trait Memory {
    fn read(&self, address: usize, len: usize) -> Option<&'static [u8]>;
}

#[derive(Clone, Copy, Debug)]
pub enum Functions {
    Unwind {
        table: usize,
        entries: &'static [u8],
    },
    #[cfg(test)]
    Listed(&'static [Range<usize>]),
}

fn half(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?).into())
}

fn double(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn word(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from_le_bytes(
        bytes.get(at..at + 8)?.try_into().ok()?,
    ))
}

fn offset(bytes: &[u8], at: usize) -> Option<isize> {
    Some(double(bytes, at)?.cast_signed() as isize)
}

impl Functions {
    pub fn of(memory: &impl Memory, base: usize) -> Option<Self> {
        let header = memory.read(base, ELF_HEADER_LEN)?;

        if !header.starts_with(ELF_MAGIC) {
            return None;
        }

        let programs = word(header, PROGRAM_TABLE)?;
        let program_len = half(header, PROGRAM_ENTRY_LEN)?;

        let table = (0..half(header, PROGRAM_COUNT)?).find_map(|index| {
            let entry = memory.read(base + programs + index * program_len, program_len)?;

            (double(entry, 0)? == UNWIND_TABLE)
                .then(|| word(entry, PROGRAM_ADDRESS))
                .flatten()
        })?;
        let table = base + table;
        let start = memory.read(table, TABLE_HEADER_LEN)?;

        if start[..TABLE_ENCODING.len()] != TABLE_ENCODING {
            return None;
        }

        let count = double(start, COUNT_AT)? as usize;

        Some(Self::Unwind {
            table,
            entries: memory.read(table + TABLE_HEADER_LEN, count * ENTRY_LEN)?,
        })
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Unwind { entries, .. } => entries.len() / ENTRY_LEN,
            #[cfg(test)]
            Self::Listed(functions) => functions.len(),
        }
    }

    fn start(&self, index: usize) -> Option<usize> {
        match self {
            Self::Unwind { table, entries } => {
                Some(table.wrapping_add_signed(offset(entries, index * ENTRY_LEN)?))
            }

            #[cfg(test)]
            Self::Listed(functions) => Some(functions.get(index)?.start),
        }
    }

    pub fn get(&self, memory: &impl Memory, index: usize) -> Option<Range<usize>> {
        match self {
            Self::Unwind { table, entries } => {
                let start = self.start(index)?;
                let description =
                    table.wrapping_add_signed(offset(entries, index * ENTRY_LEN + 4)?);
                let len = double(memory.read(description + RANGE_IN_DESCRIPTION, 4)?, 0)? as usize;

                Some(start..start + len)
            }

            #[cfg(test)]
            Self::Listed(functions) => functions.get(index).cloned(),
        }
    }

    pub fn first_after(&self, address: usize) -> usize {
        let mut low = 0;
        let mut high = self.len();

        while low < high {
            let middle = low + (high - low) / 2;

            if self.start(middle).is_some_and(|start| start <= address) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }

        low
    }

    pub fn containing(&self, memory: &impl Memory, address: usize) -> Option<Range<usize>> {
        let index = self.first_after(address).checked_sub(1)?;

        self.get(memory, index)
            .filter(|function| function.contains(&address))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA_LEN: usize = 0x200;
    const PROGRAMS_AT: usize = 0x40;
    const TABLE_AT: usize = 0x80;
    const DESCRIPTIONS_AT: usize = 0x100;
    const DESCRIPTION_LEN: usize = 0x18;
    const FUNCTIONS: [(usize, usize); 3] = [(0x1000, 0x40), (0x1040, 0x20), (0x1100, 0x10)];

    struct Bytes(&'static [u8]);

    impl Bytes {
        fn base(&self) -> usize {
            self.0.as_ptr() as usize
        }
    }

    impl Memory for Bytes {
        fn read(&self, address: usize, len: usize) -> Option<&'static [u8]> {
            let at = address.checked_sub(self.base())?;

            self.0.get(at..at + len)
        }
    }

    fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
        image[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn image(encoding: [u8; 4]) -> Bytes {
        let mut image = vec![0_u8; DATA_LEN];

        put(&mut image, 0, ELF_MAGIC);
        put(&mut image, PROGRAM_TABLE, &PROGRAMS_AT.to_le_bytes());
        put(&mut image, PROGRAM_ENTRY_LEN, &56_u16.to_le_bytes());
        put(&mut image, PROGRAM_COUNT, &1_u16.to_le_bytes());
        put(&mut image, PROGRAMS_AT, &UNWIND_TABLE.to_le_bytes());
        put(
            &mut image,
            PROGRAMS_AT + PROGRAM_ADDRESS,
            &TABLE_AT.to_le_bytes(),
        );
        put(&mut image, TABLE_AT, &encoding);
        put(
            &mut image,
            TABLE_AT + COUNT_AT,
            &(FUNCTIONS.len() as u32).to_le_bytes(),
        );

        for (index, (start, len)) in FUNCTIONS.into_iter().enumerate() {
            let entry = TABLE_AT + TABLE_HEADER_LEN + index * ENTRY_LEN;
            let description = DESCRIPTIONS_AT + index * DESCRIPTION_LEN;

            put(
                &mut image,
                entry,
                &((start - TABLE_AT) as i32).to_le_bytes(),
            );
            put(
                &mut image,
                entry + 4,
                &((description - TABLE_AT) as i32).to_le_bytes(),
            );
            put(
                &mut image,
                description + RANGE_IN_DESCRIPTION,
                &(len as u32).to_le_bytes(),
            );
        }

        Bytes(Box::leak(image.into_boxed_slice()))
    }

    #[test]
    fn names_the_function_around_an_address() {
        let image = image(TABLE_ENCODING);
        let base = image.base();

        let functions = Functions::of(&image, base).unwrap();
        let around = |address: usize| functions.containing(&image, base + address);

        assert_eq!(functions.len(), FUNCTIONS.len());
        assert_eq!(around(0x1000), Some(base + 0x1000..base + 0x1040));
        assert_eq!(around(0x105f), Some(base + 0x1040..base + 0x1060));
        assert_eq!(around(0x1060), None);
        assert_eq!(around(0xfff), None);
        assert_eq!(around(0x1110), None);
    }

    #[test]
    fn a_table_of_another_encoding_is_refused() {
        let image = image([1, 0x1b, 0x03, 0x3c]);

        assert!(Functions::of(&image, image.base()).is_none());
    }
}
