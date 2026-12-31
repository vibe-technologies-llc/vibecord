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
const DOS_MAGIC: &[u8] = b"MZ";
const PE_MAGIC: &[u8] = b"PE\0\0";
const DOS_PE_OFFSET: usize = 0x3c;
const PE_MACHINE_AT: usize = 4;
const PE_OPTIONAL_SIZE_AT: usize = 20;
const PE_OPTIONAL_AT: usize = 24;
const PE_AMD64: u16 = 0x8664;
const PE32_PLUS: u16 = 0x20b;
const PE_IMAGE_SIZE_AT: usize = 0x38;
const PE_DIRECTORY_COUNT_AT: usize = 0x6c;
const PE_DIRECTORIES_AT: usize = 0x70;
const PE_EXCEPTION_DIRECTORY: usize = 3;
const PE_DIRECTORY_LEN: usize = 8;
const PE_RUNTIME_FUNCTION_LEN: usize = 12;
const PE_FUNCTION_BEGIN_AT: usize = 0;
const PE_FUNCTION_END_AT: usize = 4;

pub trait Memory {
    fn read(&self, address: usize, len: usize) -> Option<&'static [u8]>;
}

#[derive(Clone, Copy, Debug)]
pub enum Functions {
    Unwind {
        table: usize,
        entries: &'static [u8],
    },
    Pdata {
        base: usize,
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
        let magic = memory.read(base, 4)?;

        if magic.starts_with(ELF_MAGIC.get(..4)?) {
            return Self::elf(memory, base);
        }

        if magic.starts_with(DOS_MAGIC) {
            return Self::pe(memory, base);
        }

        None
    }

    fn elf(memory: &impl Memory, base: usize) -> Option<Self> {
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

    fn pe(memory: &impl Memory, base: usize) -> Option<Self> {
        let dos = memory.read(base, DOS_PE_OFFSET + size_of::<u32>())?;
        let pe = base.checked_add(double(dos, DOS_PE_OFFSET)? as usize)?;
        let coff = memory.read(pe, PE_OPTIONAL_AT)?;

        if coff.get(..PE_MAGIC.len()) != Some(PE_MAGIC)
            || half(coff, PE_MACHINE_AT)? != PE_AMD64 as usize
        {
            return None;
        }

        let optional_len = half(coff, PE_OPTIONAL_SIZE_AT)?;
        let optional = memory.read(pe.checked_add(PE_OPTIONAL_AT)?, optional_len)?;

        if half(optional, 0)? != PE32_PLUS as usize
            || double(optional, PE_DIRECTORY_COUNT_AT)? as usize <= PE_EXCEPTION_DIRECTORY
        {
            return None;
        }

        let image_len = double(optional, PE_IMAGE_SIZE_AT)? as usize;
        let directory = PE_DIRECTORIES_AT + PE_EXCEPTION_DIRECTORY * PE_DIRECTORY_LEN;
        let table_rva = double(optional, directory)? as usize;
        let table_len = double(optional, directory + 4)? as usize;

        if table_rva == 0 || table_len == 0 || !table_len.is_multiple_of(PE_RUNTIME_FUNCTION_LEN) {
            return None;
        }

        let table = base.checked_add(table_rva)?;
        let entries = memory.read(table, table_len)?;
        let mut previous = None;

        for entry in entries.as_chunks::<PE_RUNTIME_FUNCTION_LEN>().0 {
            let begin = double(entry, PE_FUNCTION_BEGIN_AT)? as usize;
            let end = double(entry, PE_FUNCTION_END_AT)? as usize;

            // Windows permits multiple runtime-function records with the same
            // start RVA (Discord has them in its generated .pdata).  They are
            // still ordered; only a backwards entry makes the table invalid.
            if begin >= end || end > image_len || previous.is_some_and(|last| begin < last) {
                return None;
            }

            base.checked_add(begin)?;
            base.checked_add(end)?;
            previous = Some(begin);
        }

        Some(Self::Pdata { base, entries })
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Unwind { entries, .. } => entries.len() / ENTRY_LEN,
            Self::Pdata { entries, .. } => entries.len() / PE_RUNTIME_FUNCTION_LEN,
            #[cfg(test)]
            Self::Listed(functions) => functions.len(),
        }
    }

    fn start(&self, index: usize) -> Option<usize> {
        match self {
            Self::Unwind { table, entries } => {
                Some(table.wrapping_add_signed(offset(entries, index * ENTRY_LEN)?))
            }
            Self::Pdata { base, entries } => base
                .checked_add(
                    double(entries, index.checked_mul(PE_RUNTIME_FUNCTION_LEN)?)? as usize,
                ),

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
            Self::Pdata { base, entries } => {
                let at = index.checked_mul(PE_RUNTIME_FUNCTION_LEN)?;
                let start =
                    base.checked_add(double(entries, at + PE_FUNCTION_BEGIN_AT)? as usize)?;
                let end = base.checked_add(double(entries, at + PE_FUNCTION_END_AT)? as usize)?;

                Some(start..end)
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
        let mut index = self.first_after(address).checked_sub(1)?;

        loop {
            let function = self.get(memory, index)?;

            if function.contains(&address) {
                return Some(function);
            }

            // Runtime-function records can share a start RVA.  Check every
            // member of that group before deciding the address is unknown.
            let start = function.start;
            let previous = index.checked_sub(1)?;
            if self.start(previous)? != start {
                return None;
            }
            index = previous;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA_LEN: usize = 0x400;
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

    fn pe_image(functions: &[(usize, usize)]) -> Bytes {
        const PE_AT: usize = 0x80;
        const OPTIONAL_LEN: usize = 0xf0;
        const PDATA_AT: usize = 0x200;
        const IMAGE_LEN: usize = 0x2000;

        let mut image = vec![0_u8; DATA_LEN];
        let optional = PE_AT + PE_OPTIONAL_AT;
        let directory = optional + PE_DIRECTORIES_AT + PE_EXCEPTION_DIRECTORY * PE_DIRECTORY_LEN;

        put(&mut image, 0, DOS_MAGIC);
        put(&mut image, DOS_PE_OFFSET, &(PE_AT as u32).to_le_bytes());
        put(&mut image, PE_AT, PE_MAGIC);
        put(&mut image, PE_AT + PE_MACHINE_AT, &PE_AMD64.to_le_bytes());
        put(
            &mut image,
            PE_AT + PE_OPTIONAL_SIZE_AT,
            &(OPTIONAL_LEN as u16).to_le_bytes(),
        );
        put(&mut image, optional, &PE32_PLUS.to_le_bytes());
        put(
            &mut image,
            optional + PE_IMAGE_SIZE_AT,
            &(IMAGE_LEN as u32).to_le_bytes(),
        );
        put(
            &mut image,
            optional + PE_DIRECTORY_COUNT_AT,
            &4_u32.to_le_bytes(),
        );
        put(&mut image, directory, &(PDATA_AT as u32).to_le_bytes());
        put(
            &mut image,
            directory + 4,
            &((functions.len() * PE_RUNTIME_FUNCTION_LEN) as u32).to_le_bytes(),
        );

        for (index, &(start, end)) in functions.iter().enumerate() {
            let entry = PDATA_AT + index * PE_RUNTIME_FUNCTION_LEN;

            put(&mut image, entry, &(start as u32).to_le_bytes());
            put(&mut image, entry + 4, &(end as u32).to_le_bytes());
            put(&mut image, entry + 8, &0x300_u32.to_le_bytes());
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

    #[test]
    fn pdata_names_the_function_around_an_address() {
        let ranges = [(0x1000, 0x1040), (0x1040, 0x1060), (0x1100, 0x1110)];
        let image = pe_image(&ranges);
        let base = image.base();
        let functions = Functions::of(&image, base).unwrap();
        let around = |address: usize| functions.containing(&image, base + address);

        assert_eq!(functions.len(), ranges.len());
        assert_eq!(around(0x1000), Some(base + 0x1000..base + 0x1040));
        assert_eq!(around(0x105f), Some(base + 0x1040..base + 0x1060));
        assert_eq!(around(0x1060), None);
        assert_eq!(around(0xfff), None);
        assert_eq!(around(0x1110), None);
    }

    #[test]
    fn pdata_allows_duplicate_starts_and_checks_each_record() {
        let ranges = [(0x1000, 0x1010), (0x1000, 0x1040), (0x1100, 0x1110)];
        let image = pe_image(&ranges);
        let base = image.base();
        let functions = Functions::of(&image, base).unwrap();

        assert_eq!(
            functions.containing(&image, base + 0x1020),
            Some(base + 0x1000..base + 0x1040)
        );
    }

    #[test]
    fn unsorted_or_invalid_pdata_is_refused() {
        let unsorted = pe_image(&[(0x1040, 0x1060), (0x1000, 0x1040)]);
        let empty = pe_image(&[(0x1000, 0x1000)]);

        assert!(Functions::of(&unsorted, unsorted.base()).is_none());
        assert!(Functions::of(&empty, empty.base()).is_none());
    }
}
