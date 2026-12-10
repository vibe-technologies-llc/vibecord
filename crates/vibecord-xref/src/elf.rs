use std::{collections::HashMap, fs, io, path::PathBuf};

const SECTION_HEADER_OFFSET: usize = 0x28;
const SECTION_ENTRY_SIZE: usize = 0x3a;
const SECTION_COUNT: usize = 0x3c;
const SECTION_NAMES_INDEX: usize = 0x3e;
const RELA_ENTRY_LEN: usize = 24;
const R_X86_64_RELATIVE: u64 = 8;
const FRAME_TABLE_ENCODING: [u8; 3] = [0x1b, 0x03, 0x3b];
const FRAME_TABLE_START: usize = 12;
const FDE_RANGE_OFFSET: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum ElfError {
    #[error("reading {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the file is too short to hold the field at {offset:#x}")]
    Truncated { offset: usize },
    #[error("the file has no {name} section")]
    MissingSection { name: &'static str },
    #[error(
        "the .eh_frame_hdr search table uses encoding {found:02x?}, not {FRAME_TABLE_ENCODING:02x?}"
    )]
    UnsupportedFrameTable { found: [u8; 3] },
}

pub struct Section {
    pub name: String,
    pub address: u64,
    pub offset: u64,
    pub size: u64,
}

pub struct Elf {
    pub data: Vec<u8>,
    pub sections: Vec<Section>,
    pub relative: Vec<(u64, u64)>,
    pub relocated: HashMap<u64, u64>,
    pub functions: Vec<(u64, u64)>,
}

fn field<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N], ElfError> {
    data.get(offset..offset + N)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ElfError::Truncated { offset })
}

pub fn u16_at(data: &[u8], offset: usize) -> Result<u16, ElfError> {
    field(data, offset).map(u16::from_le_bytes)
}

pub fn u32_at(data: &[u8], offset: usize) -> Result<u32, ElfError> {
    field(data, offset).map(u32::from_le_bytes)
}

pub fn u64_at(data: &[u8], offset: usize) -> Result<u64, ElfError> {
    field(data, offset).map(u64::from_le_bytes)
}

impl Elf {
    pub fn load(path: PathBuf) -> Result<Self, ElfError> {
        let data = fs::read(&path).map_err(|source| ElfError::Read { path, source })?;
        let sections = read_sections(&data)?;

        let mut elf = Self {
            data,
            sections,
            relative: Vec::new(),
            relocated: HashMap::new(),
            functions: Vec::new(),
        };

        elf.read_relocations()?;
        elf.read_functions()?;

        Ok(elf)
    }

    pub fn section(&self, name: &'static str) -> Result<&Section, ElfError> {
        self.sections
            .iter()
            .find(|section| section.name == name)
            .ok_or(ElfError::MissingSection { name })
    }

    pub fn section_of(&self, address: u64) -> Option<&str> {
        self.sections
            .iter()
            .find(|section| {
                section.address != 0
                    && (section.address..section.address + section.size).contains(&address)
            })
            .map(|section| section.name.as_str())
    }

    fn file_offset(&self, address: u64) -> Option<usize> {
        self.sections
            .iter()
            .find(|section| {
                section.address != 0
                    && !section.name.ends_with("bss")
                    && (section.address..section.address + section.size).contains(&address)
            })
            .map(|section| (address - section.address + section.offset) as usize)
    }

    pub fn bytes(&self, address: u64, len: usize) -> Option<&[u8]> {
        let offset = self.file_offset(address)?;

        self.data.get(offset..offset + len)
    }

    pub fn function_of(&self, address: u64) -> Option<(u64, u64)> {
        let index = self
            .functions
            .partition_point(|function| function.0 <= address);
        let function = *self.functions.get(index.checked_sub(1)?)?;

        (address < function.1).then_some(function)
    }

    pub fn text_preview(&self, address: u64) -> String {
        self.bytes(address, 80)
            .unwrap_or_default()
            .iter()
            .take_while(|byte| (0x20..0x7f).contains(*byte))
            .map(|byte| *byte as char)
            .collect()
    }

    fn read_relocations(&mut self) -> Result<(), ElfError> {
        let rela = self.section(".rela.dyn")?;
        let (start, count) = (rela.offset as usize, rela.size as usize / RELA_ENTRY_LEN);

        for index in 0..count {
            let entry = start + index * RELA_ENTRY_LEN;
            let slot = u64_at(&self.data, entry)?;
            let info = u64_at(&self.data, entry + 8)?;
            let addend = u64_at(&self.data, entry + 16)?;

            if info & 0xffff_ffff == R_X86_64_RELATIVE {
                self.relative.push((addend, slot));
                self.relocated.insert(slot, addend);
            }
        }

        self.relative.sort_unstable();

        Ok(())
    }

    fn read_functions(&mut self) -> Result<(), ElfError> {
        let header = self.section(".eh_frame_hdr")?;
        let (start, base) = (header.offset as usize, header.address);

        let found: [u8; 3] = field(&self.data, start + 1)?;

        if found != FRAME_TABLE_ENCODING {
            return Err(ElfError::UnsupportedFrameTable { found });
        }

        let count = u32_at(&self.data, start + 8)? as usize;

        for index in 0..count {
            let entry = start + FRAME_TABLE_START + index * 8;
            let begin = base.wrapping_add_signed(u32_at(&self.data, entry)? as i32 as i64);
            let fde = base.wrapping_add_signed(u32_at(&self.data, entry + 4)? as i32 as i64);

            let Some(fde_offset) = self.file_offset(fde) else {
                continue;
            };
            let range = u32_at(&self.data, fde_offset + FDE_RANGE_OFFSET)? as u64;

            self.functions.push((begin, begin + range));
        }

        self.functions.sort_unstable();

        Ok(())
    }
}

fn read_sections(data: &[u8]) -> Result<Vec<Section>, ElfError> {
    let table = u64_at(data, SECTION_HEADER_OFFSET)? as usize;
    let entry_size = u16_at(data, SECTION_ENTRY_SIZE)? as usize;
    let count = u16_at(data, SECTION_COUNT)? as usize;
    let names_index = u16_at(data, SECTION_NAMES_INDEX)? as usize;

    let names = u64_at(data, table + names_index * entry_size + 0x18)? as usize;

    (0..count)
        .map(|index| {
            let entry = table + index * entry_size;
            let name_start = names + u32_at(data, entry)? as usize;
            let name_end =
                memchr::memchr(0, &data[name_start..]).map_or(data.len(), |len| name_start + len);

            Ok(Section {
                name: String::from_utf8_lossy(&data[name_start..name_end]).into_owned(),
                address: u64_at(data, entry + 0x10)?,
                offset: u64_at(data, entry + 0x18)?,
                size: u64_at(data, entry + 0x20)?,
            })
        })
        .collect()
}
