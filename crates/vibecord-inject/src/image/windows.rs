use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf, ptr, slice};

use windows_sys::Win32::{
    Foundation::HMODULE,
    System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW},
};

use super::{ImageError, Segment};

const DOS_MAGIC: &[u8; 2] = b"MZ";
const PE_MAGIC: &[u8; 4] = b"PE\0\0";
const AMD64: u16 = 0x8664;
const PE32_PLUS: u16 = 0x20b;
const DOS_PE_OFFSET: usize = 0x3c;
const COFF_LEN: usize = 20;
const OPTIONAL_HEADER_AT: usize = 4 + COFF_LEN;
const MACHINE_AT: usize = 4;
const SECTION_COUNT_AT: usize = 6;
const OPTIONAL_SIZE_AT: usize = 20;
const IMAGE_SIZE_AT: usize = 0x38;
const HEADERS_SIZE_AT: usize = 0x3c;
const SECTION_LEN: usize = 40;
const SECTION_VIRTUAL_SIZE_AT: usize = 8;
const SECTION_RVA_AT: usize = 12;
const SECTION_RAW_SIZE_AT: usize = 16;
const SECTION_CHARACTERISTICS_AT: usize = 36;
const SECTION_EXECUTABLE: u32 = 0x2000_0000;
const SECTION_READABLE: u32 = 0x4000_0000;
const SECTION_WRITABLE: u32 = 0x8000_0000;
const HEADER_PROBE: usize = 4096;
const MAX_HEADERS: usize = 16 * 1024 * 1024;
const MAX_PATH: usize = 32_768;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeaderLayout {
    section_table: usize,
    section_count: usize,
    header_len: usize,
    image_len: usize,
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn double(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn invalid(reason: &'static str) -> ImageError {
    ImageError::InvalidPortableExecutable { reason }
}

fn layout(headers: &[u8]) -> Result<HeaderLayout, ImageError> {
    if headers.get(..DOS_MAGIC.len()) != Some(DOS_MAGIC) {
        return Err(invalid("missing DOS signature"));
    }

    let pe = double(headers, DOS_PE_OFFSET)
        .and_then(|offset| usize::try_from(offset).ok())
        .ok_or_else(|| invalid("missing PE header offset"))?;
    let optional = pe
        .checked_add(OPTIONAL_HEADER_AT)
        .ok_or_else(|| invalid("PE header offset overflow"))?;
    let fixed_end = optional
        .checked_add(HEADERS_SIZE_AT + size_of::<u32>())
        .ok_or_else(|| invalid("optional header overflow"))?;

    if headers.get(pe..pe + PE_MAGIC.len()) != Some(PE_MAGIC) || fixed_end > headers.len() {
        return Err(invalid("truncated PE headers"));
    }

    if half(headers, pe + MACHINE_AT) != Some(AMD64) {
        return Err(invalid("image is not AMD64"));
    }

    if half(headers, optional) != Some(PE32_PLUS) {
        return Err(invalid("image is not PE32+"));
    }

    let section_count = half(headers, pe + SECTION_COUNT_AT)
        .map(usize::from)
        .ok_or_else(|| invalid("missing section count"))?;
    let optional_len = half(headers, pe + OPTIONAL_SIZE_AT)
        .map(usize::from)
        .ok_or_else(|| invalid("missing optional header size"))?;

    if optional_len < HEADERS_SIZE_AT + size_of::<u32>() {
        return Err(invalid("optional header is too short"));
    }

    let section_table = optional
        .checked_add(optional_len)
        .ok_or_else(|| invalid("section table offset overflow"))?;
    let section_end = section_count
        .checked_mul(SECTION_LEN)
        .and_then(|len| section_table.checked_add(len))
        .ok_or_else(|| invalid("section table size overflow"))?;
    let header_len = double(headers, optional + HEADERS_SIZE_AT)
        .and_then(|len| usize::try_from(len).ok())
        .ok_or_else(|| invalid("missing header size"))?;
    let image_len = double(headers, optional + IMAGE_SIZE_AT)
        .and_then(|len| usize::try_from(len).ok())
        .ok_or_else(|| invalid("missing image size"))?;

    if header_len < section_end || header_len > MAX_HEADERS || image_len < header_len {
        return Err(invalid("invalid image or header size"));
    }

    Ok(HeaderLayout {
        section_table,
        section_count,
        header_len,
        image_len,
    })
}

fn segments(base: usize, headers: &[u8]) -> Result<Vec<Segment>, ImageError> {
    let layout = layout(headers)?;

    if headers.len() < layout.header_len {
        return Err(invalid("truncated section table"));
    }

    let header_end = base
        .checked_add(layout.header_len)
        .ok_or_else(|| invalid("header address overflow"))?;
    let mut segments = vec![Segment {
        range: base..header_end,
        writable: false,
        executable: false,
    }];

    for index in 0..layout.section_count {
        let entry = layout.section_table + index * SECTION_LEN;
        let virtual_len = double(headers, entry + SECTION_VIRTUAL_SIZE_AT)
            .and_then(|len| usize::try_from(len).ok())
            .ok_or_else(|| invalid("truncated section virtual size"))?;
        let raw_len = double(headers, entry + SECTION_RAW_SIZE_AT)
            .and_then(|len| usize::try_from(len).ok())
            .ok_or_else(|| invalid("truncated section raw size"))?;
        let rva = double(headers, entry + SECTION_RVA_AT)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| invalid("truncated section address"))?;
        let characteristics = double(headers, entry + SECTION_CHARACTERISTICS_AT)
            .ok_or_else(|| invalid("truncated section characteristics"))?;

        let len = virtual_len.max(raw_len);

        if len == 0 || characteristics & (SECTION_EXECUTABLE | SECTION_READABLE) == 0 {
            continue;
        }

        let end_rva = rva
            .checked_add(len)
            .ok_or_else(|| invalid("section size overflow"))?;

        if end_rva > layout.image_len {
            return Err(invalid("section extends past the loaded image"));
        }

        let start = base
            .checked_add(rva)
            .ok_or_else(|| invalid("section address overflow"))?;
        let end = base
            .checked_add(end_rva)
            .ok_or_else(|| invalid("section address overflow"))?;

        segments.push(Segment {
            range: start..end,
            writable: characteristics & SECTION_WRITABLE != 0,
            executable: characteristics & SECTION_EXECUTABLE != 0,
        });
    }

    Ok(segments)
}

fn module_path(module: HMODULE) -> Result<PathBuf, ImageError> {
    let mut capacity = 260;

    loop {
        let mut wide = vec![0_u16; capacity];

        let len =
            unsafe { GetModuleFileNameW(module, wide.as_mut_ptr(), capacity as u32) } as usize;

        if len == 0 {
            return Err(ImageError::Executable(io::Error::last_os_error()));
        }

        if len < capacity {
            wide.truncate(len);
            return Ok(PathBuf::from(OsString::from_wide(&wide)));
        }

        if capacity >= MAX_PATH {
            return Err(ImageError::Executable(io::Error::new(
                io::ErrorKind::InvalidData,
                "the running executable path is too long",
            )));
        }

        capacity = (capacity * 2).min(MAX_PATH);
    }
}

pub fn current() -> Result<(PathBuf, Vec<Segment>), ImageError> {
    let module = unsafe { GetModuleHandleW(ptr::null()) };

    if module.is_null() {
        return Err(ImageError::Executable(io::Error::last_os_error()));
    }

    let base = module as usize;
    let probe = unsafe { slice::from_raw_parts(base as *const u8, HEADER_PROBE) };
    let preliminary = layout(probe)?;

    let headers = if preliminary.header_len <= probe.len() {
        probe
    } else {
        unsafe { slice::from_raw_parts(base as *const u8, preliminary.header_len) }
    };

    Ok((module_path(module)?, segments(base, headers)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PE_AT: usize = 0x80;
    const OPTIONAL_LEN: usize = 0xf0;
    const HEADERS_LEN: usize = 0x400;
    const IMAGE_LEN: usize = 0x5000;

    fn put(bytes: &mut [u8], at: usize, value: impl AsRef<[u8]>) {
        let value = value.as_ref();

        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn image() -> Vec<u8> {
        let mut image = vec![0_u8; HEADERS_LEN];
        let optional = PE_AT + OPTIONAL_HEADER_AT;
        let sections = optional + OPTIONAL_LEN;

        put(&mut image, 0, DOS_MAGIC);
        put(&mut image, DOS_PE_OFFSET, (PE_AT as u32).to_le_bytes());
        put(&mut image, PE_AT, PE_MAGIC);
        put(&mut image, PE_AT + MACHINE_AT, AMD64.to_le_bytes());
        put(&mut image, PE_AT + SECTION_COUNT_AT, 3_u16.to_le_bytes());
        put(
            &mut image,
            PE_AT + OPTIONAL_SIZE_AT,
            (OPTIONAL_LEN as u16).to_le_bytes(),
        );
        put(&mut image, optional, PE32_PLUS.to_le_bytes());
        put(
            &mut image,
            optional + IMAGE_SIZE_AT,
            (IMAGE_LEN as u32).to_le_bytes(),
        );
        put(
            &mut image,
            optional + HEADERS_SIZE_AT,
            (HEADERS_LEN as u32).to_le_bytes(),
        );

        put(
            &mut image,
            sections + SECTION_VIRTUAL_SIZE_AT,
            0x1200_u32.to_le_bytes(),
        );
        put(
            &mut image,
            sections + SECTION_RVA_AT,
            0x1000_u32.to_le_bytes(),
        );
        put(
            &mut image,
            sections + SECTION_RAW_SIZE_AT,
            0x1400_u32.to_le_bytes(),
        );
        put(
            &mut image,
            sections + SECTION_CHARACTERISTICS_AT,
            (SECTION_READABLE | SECTION_EXECUTABLE).to_le_bytes(),
        );

        let read_only = sections + SECTION_LEN;

        put(
            &mut image,
            read_only + SECTION_VIRTUAL_SIZE_AT,
            0x800_u32.to_le_bytes(),
        );
        put(
            &mut image,
            read_only + SECTION_RVA_AT,
            0x3000_u32.to_le_bytes(),
        );
        put(
            &mut image,
            read_only + SECTION_CHARACTERISTICS_AT,
            SECTION_READABLE.to_le_bytes(),
        );

        let writable = sections + 2 * SECTION_LEN;

        put(
            &mut image,
            writable + SECTION_VIRTUAL_SIZE_AT,
            0x500_u32.to_le_bytes(),
        );
        put(
            &mut image,
            writable + SECTION_RVA_AT,
            0x4000_u32.to_le_bytes(),
        );
        put(
            &mut image,
            writable + SECTION_CHARACTERISTICS_AT,
            (SECTION_READABLE | SECTION_WRITABLE).to_le_bytes(),
        );

        image
    }

    #[test]
    fn section_characteristics_define_live_scan_ranges() {
        let found = segments(0x1400_0000, &image()).unwrap();

        assert_eq!(found.len(), 4);
        assert_eq!(found[0].range, 0x1400_0000..0x1400_0400);
        assert_eq!(found[1].range, 0x1400_1000..0x1400_2400);
        assert!(found[1].executable && !found[1].writable);
        assert_eq!(found[2].range, 0x1400_3000..0x1400_3800);
        assert!(!found[2].executable && !found[2].writable);
        assert!(found[3].writable && !found[3].executable);
    }

    #[test]
    fn a_section_outside_size_of_image_is_refused() {
        let mut image = image();
        let optional = PE_AT + OPTIONAL_HEADER_AT;

        put(
            &mut image,
            optional + IMAGE_SIZE_AT,
            0x4100_u32.to_le_bytes(),
        );

        assert!(segments(0x1400_0000, &image).is_err());
    }
}
