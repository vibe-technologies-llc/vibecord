use std::{
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    ptr,
};

use crate::image::{ImageError, MainImage, Segment};

const PAGE: u64 = 4096;
const ELF_MAGIC: &[u8] = b"\x7fELF\x02\x01";
const X86_64: u16 = 62;
const MACHINE: usize = 0x12;
const PROGRAM_TABLE: usize = 0x20;
const PROGRAM_ENTRY_LEN: usize = 0x36;
const PROGRAM_COUNT: usize = 0x38;
const LOAD: u32 = 1;
const DYNAMIC: u32 = 2;
const READ_ONLY_AFTER_RELOCATION: u32 = 0x6474_e552;
const EXECUTABLE: u32 = 1;
const WRITABLE: u32 = 2;
const DYNAMIC_ENTRY_LEN: usize = 16;
const RELA: u64 = 7;
const RELA_LEN: u64 = 8;
const RELR: u64 = 36;
const RELR_LEN: u64 = 35;
const RELA_ENTRY_LEN: usize = 24;
const WORD: usize = size_of::<u64>();
const RELATIVE: u64 = 8;
const BITMAP_WORDS: u64 = 63;

#[derive(Debug, thiserror::Error)]
pub enum StoredImageError {
    #[error("reading the client binary {path} failed")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not an x86-64 ELF executable")]
    NotX86Elf { path: PathBuf },
    #[error("{path} ends before its {field} at {offset:#x}")]
    Truncated {
        path: PathBuf,
        field: &'static str,
        offset: u64,
    },
    #[error("{path} has no loadable segments")]
    NothingToLoad { path: PathBuf },
    #[error("reserving {bytes} bytes to lay the client out in memory failed")]
    Reserve {
        bytes: usize,
        #[source]
        source: io::Error,
    },
    #[error("protecting the laid-out client's code failed")]
    Protect(#[source] io::Error),
    #[error(transparent)]
    Image(#[from] ImageError),
}

#[derive(Clone, Copy, Debug)]
struct ProgramHeader {
    kind: u32,
    flags: u32,
    offset: u64,
    address: u64,
    file_len: u64,
    memory_len: u64,
}

impl ProgramHeader {
    fn memory(&self) -> Range<u64> {
        self.address..self.address.saturating_add(self.memory_len)
    }
}

struct Elf<'a> {
    path: &'a Path,
    data: &'a [u8],
    headers: Vec<ProgramHeader>,
}

fn array_at<const N: usize>(data: &[u8], offset: u64) -> Option<[u8; N]> {
    let start = usize::try_from(offset).ok()?;

    data.get(start..start.checked_add(N)?)?.try_into().ok()
}

impl<'a> Elf<'a> {
    fn parse(path: &'a Path, data: &'a [u8]) -> Result<Self, StoredImageError> {
        let machine = array_at(data, MACHINE as u64).map(u16::from_le_bytes);

        if !data.starts_with(ELF_MAGIC) || machine != Some(X86_64) {
            return Err(StoredImageError::NotX86Elf {
                path: path.to_owned(),
            });
        }

        let mut elf = Self {
            path,
            data,
            headers: Vec::new(),
        };

        let table = elf.word(PROGRAM_TABLE as u64, "program header offset")?;
        let entry_len = elf.half(PROGRAM_ENTRY_LEN as u64, "program header size")?;
        let count = elf.half(PROGRAM_COUNT as u64, "program header count")?;

        elf.headers = (0..u64::from(count))
            .map(|index| elf.program_header(table + index * u64::from(entry_len)))
            .collect::<Result<_, _>>()?;

        Ok(elf)
    }

    fn truncated(&self, field: &'static str, offset: u64) -> StoredImageError {
        StoredImageError::Truncated {
            path: self.path.to_owned(),
            field,
            offset,
        }
    }

    fn half(&self, offset: u64, field: &'static str) -> Result<u16, StoredImageError> {
        array_at(self.data, offset)
            .map(u16::from_le_bytes)
            .ok_or_else(|| self.truncated(field, offset))
    }

    fn double(&self, offset: u64, field: &'static str) -> Result<u32, StoredImageError> {
        array_at(self.data, offset)
            .map(u32::from_le_bytes)
            .ok_or_else(|| self.truncated(field, offset))
    }

    fn word(&self, offset: u64, field: &'static str) -> Result<u64, StoredImageError> {
        array_at(self.data, offset)
            .map(u64::from_le_bytes)
            .ok_or_else(|| self.truncated(field, offset))
    }

    fn program_header(&self, at: u64) -> Result<ProgramHeader, StoredImageError> {
        const FIELD: &str = "program header";

        Ok(ProgramHeader {
            kind: self.double(at, FIELD)?,
            flags: self.double(at + 0x4, FIELD)?,
            offset: self.word(at + 0x8, FIELD)?,
            address: self.word(at + 0x10, FIELD)?,
            file_len: self.word(at + 0x20, FIELD)?,
            memory_len: self.word(at + 0x28, FIELD)?,
        })
    }

    fn of_kind(&self, kind: u32) -> impl Iterator<Item = &ProgramHeader> {
        self.headers
            .iter()
            .filter(move |header| header.kind == kind)
    }

    fn contents(&self, header: &ProgramHeader) -> Result<&'a [u8], StoredImageError> {
        let range = usize::try_from(header.offset).ok().and_then(|start| {
            Some(start..start.checked_add(usize::try_from(header.file_len).ok()?)?)
        });

        range
            .and_then(|range| self.data.get(range))
            .ok_or_else(|| self.truncated("segment contents", header.offset))
    }
}

struct Layout {
    base: *mut u8,
    len: usize,
}

impl Layout {
    fn reserve(len: usize) -> Result<Self, StoredImageError> {
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };

        if base == libc::MAP_FAILED {
            return Err(StoredImageError::Reserve {
                bytes: len,
                source: io::Error::last_os_error(),
            });
        }

        Ok(Self {
            base: base.cast(),
            len,
        })
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len) }
    }

    fn address(&self, offset: u64) -> usize {
        self.base as usize + offset as usize
    }

    fn word(&mut self, offset: u64) -> Option<u64> {
        array_at(self.bytes(), offset).map(u64::from_le_bytes)
    }

    fn set_word(&mut self, offset: u64, value: u64) {
        let at = offset as usize;

        if let Some(bytes) = self.bytes().get_mut(at..at.saturating_add(WORD)) {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
    }

    fn rebase(&mut self, offset: u64) {
        if let Some(value) = self.word(offset) {
            let based = self.address(value) as u64;

            self.set_word(offset, based);
        }
    }

    fn relocate(&mut self, dynamic: &ProgramHeader) {
        let entries: Vec<(u64, u64)> = (0..dynamic.memory_len / DYNAMIC_ENTRY_LEN as u64)
            .map(|index| dynamic.address + index * DYNAMIC_ENTRY_LEN as u64)
            .filter_map(|at| Some((self.word(at)?, self.word(at + WORD as u64)?)))
            .collect();
        let value_of = |tag: u64| {
            entries
                .iter()
                .find(|(found, _)| *found == tag)
                .map_or(0, |(_, value)| *value)
        };

        self.apply_rela(value_of(RELA), value_of(RELA_LEN));
        self.apply_relr(value_of(RELR), value_of(RELR_LEN));
    }

    fn apply_rela(&mut self, table: u64, len: u64) {
        for index in 0..len / RELA_ENTRY_LEN as u64 {
            let entry = table + index * RELA_ENTRY_LEN as u64;
            let fields = (
                self.word(entry),
                self.word(entry + WORD as u64),
                self.word(entry + 2 * WORD as u64),
            );

            if let (Some(slot), Some(info), Some(addend)) = fields
                && info & u64::from(u32::MAX) == RELATIVE
            {
                let based = self.address(addend) as u64;

                self.set_word(slot, based);
            }
        }
    }

    fn apply_relr(&mut self, table: u64, len: u64) {
        let mut next = 0;

        for index in 0..len / WORD as u64 {
            let Some(entry) = self.word(table + index * WORD as u64) else {
                return;
            };

            if entry & 1 == 0 {
                self.rebase(entry);
                next = entry + WORD as u64;
                continue;
            }

            for bit in (0..BITMAP_WORDS).filter(|bit| entry >> (bit + 1) & 1 == 1) {
                self.rebase(next + bit * WORD as u64);
            }

            next += BITMAP_WORDS * WORD as u64;
        }
    }

    fn protect(&self, range: &Range<u64>, protection: i32) -> Result<(), StoredImageError> {
        let len = (range.end - range.start) as usize;

        let outcome =
            unsafe { libc::mprotect(self.base.add(range.start as usize).cast(), len, protection) };

        if outcome == 0 {
            Ok(())
        } else {
            Err(StoredImageError::Protect(io::Error::last_os_error()))
        }
    }
}

fn whole_pages(range: Range<u64>) -> Range<u64> {
    range.start / PAGE * PAGE..range.end.next_multiple_of(PAGE)
}

fn read_only_part(elf: &Elf, segment: &ProgramHeader) -> Option<Range<u64>> {
    elf.of_kind(READ_ONLY_AFTER_RELOCATION)
        .map(ProgramHeader::memory)
        .find(|range| segment.memory().contains(&range.start))
        .map(|range| range.start / PAGE * PAGE..range.end / PAGE * PAGE)
        .filter(|range| !range.is_empty())
}

pub fn load(path: &Path) -> Result<MainImage, StoredImageError> {
    let data = fs::read(path).map_err(|source| StoredImageError::Read {
        path: path.to_owned(),
        source,
    })?;
    let elf = Elf::parse(path, &data)?;

    let end = elf
        .of_kind(LOAD)
        .map(|segment| whole_pages(segment.memory()).end)
        .max()
        .ok_or_else(|| StoredImageError::NothingToLoad {
            path: path.to_owned(),
        })?;

    let mut layout = Layout::reserve(end as usize)?;
    let mut segments = Vec::new();

    for segment in elf.of_kind(LOAD) {
        let contents = elf.contents(segment)?;
        let start = segment.address as usize;

        layout
            .bytes()
            .get_mut(start..start + contents.len())
            .ok_or_else(|| elf.truncated("segment memory", segment.address))?
            .copy_from_slice(contents);
    }

    if let Some(dynamic) = elf.of_kind(DYNAMIC).next() {
        layout.relocate(dynamic);
    }

    for segment in elf.of_kind(LOAD) {
        let pages = whole_pages(segment.memory());
        let executable = segment.flags & EXECUTABLE != 0;
        let writable = segment.flags & WRITABLE != 0;

        let visible = if writable {
            read_only_part(&elf, segment)
        } else {
            Some(pages)
        };
        let Some(visible) = visible else {
            continue;
        };

        layout.protect(
            &visible,
            if executable {
                libc::PROT_READ | libc::PROT_EXEC
            } else {
                libc::PROT_READ
            },
        )?;
        segments.push(Segment {
            range: layout.address(visible.start)..layout.address(visible.end),
            writable: false,
            executable,
        });
    }

    Ok(MainImage::from_segments(path.to_owned(), &segments)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE_AT: u64 = 0x1000;
    const DATA_AT: u64 = 0x2000;
    const IMAGE_LEN: usize = 0x3000;
    const NAME_AT: u64 = 0x2200;
    const RELA_AT: u64 = 0x2100;
    const RELR_AT: u64 = 0x2180;
    const DYNAMIC_AT: u64 = 0x2080;
    const SLOT: u64 = 0x2010;
    const PACKED_SLOTS: [u64; 2] = [0x2020, 0x2030];

    fn put(data: &mut [u8], at: u64, bytes: &[u8]) {
        data[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
    }

    fn put_words(data: &mut [u8], at: u64, words: &[u64]) {
        for (index, word) in words.iter().enumerate() {
            put(data, at + (index * WORD) as u64, &word.to_le_bytes());
        }
    }

    fn put_header(data: &mut [u8], index: u64, kind: u32, flags: u32, at: u64, len: u64) {
        let entry = 0x40 + index * 0x38;

        put(data, entry, &kind.to_le_bytes());
        put(data, entry + 4, &flags.to_le_bytes());
        put_words(data, entry + 8, &[at, at, at, len, len, PAGE]);
    }

    fn client() -> Vec<u8> {
        let mut data = vec![0; IMAGE_LEN];

        put(&mut data, 0, ELF_MAGIC);
        put(&mut data, MACHINE as u64, &X86_64.to_le_bytes());
        put_words(&mut data, PROGRAM_TABLE as u64, &[0x40]);
        put(&mut data, PROGRAM_ENTRY_LEN as u64, &0x38_u16.to_le_bytes());
        put(&mut data, PROGRAM_COUNT as u64, &5_u16.to_le_bytes());

        put_header(&mut data, 0, LOAD, 4, 0, 0x1000);
        put_header(&mut data, 1, LOAD, 4 | EXECUTABLE, CODE_AT, 0x1000);
        put_header(&mut data, 2, LOAD, 4 | WRITABLE, DATA_AT, 0x1000);
        put_header(&mut data, 3, DYNAMIC, 4, DYNAMIC_AT, 0x50);
        put_header(&mut data, 4, READ_ONLY_AFTER_RELOCATION, 4, DATA_AT, 0x1000);

        put_words(
            &mut data,
            DYNAMIC_AT,
            &[RELA, RELA_AT, RELA_LEN, 24, RELR, RELR_AT, RELR_LEN, 16],
        );
        put_words(&mut data, RELA_AT, &[SLOT, RELATIVE, NAME_AT]);
        put_words(&mut data, RELR_AT, &[PACKED_SLOTS[0], 0b101]);

        for slot in PACKED_SLOTS {
            put_words(&mut data, slot, &[NAME_AT]);
        }

        put(&mut data, NAME_AT, b"ANCHOR");
        put(&mut data, CODE_AT, &[0x48, 0x8d, 0x05]);
        put(
            &mut data,
            CODE_AT + 3,
            &((NAME_AT - CODE_AT - 7) as u32).to_le_bytes(),
        );

        data
    }

    fn stored(name: &str, data: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("vibecord-{name}-{}", std::process::id()));

        fs::write(&path, data).unwrap();

        path
    }

    #[test]
    fn lays_out_a_client_the_way_the_loader_does() {
        let path = stored("stored-image", &client());
        let image = load(&path).unwrap();

        fs::remove_file(&path).unwrap();

        let names = image.find_data(b"ANCHOR");

        assert_eq!(names.len(), 1);

        let pointers = image.words_within(names[0]..names[0] + 1);
        let base = names[0] - NAME_AT as usize;

        assert_eq!(
            pointers,
            [SLOT, PACKED_SLOTS[0], PACKED_SLOTS[1]].map(|slot| base + slot as usize)
        );
        assert_eq!(image.lea_references(&names), [base + CODE_AT as usize]);
    }

    #[test]
    fn refuses_what_is_not_a_client() {
        let text = stored("stored-text", b"#!/bin/sh\n");
        let cut = stored("stored-cut", &client()[..0x1800]);

        assert!(matches!(
            load(&text),
            Err(StoredImageError::NotX86Elf { .. })
        ));
        assert!(matches!(
            load(&cut),
            Err(StoredImageError::Truncated { .. })
        ));

        fs::remove_file(&text).unwrap();
        fs::remove_file(&cut).unwrap();
    }
}
