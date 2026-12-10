use std::{
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const BORROWED_PAGE_KEY: &[u8] = b"DESKTOP_PHOENIX_DEV";
const TITLE_PROLOGUE: &str = "53 48 83 ec 20 48 89 fb 40 0f b6 c6 48 8d 0d";
const TITLE_TABLE_DISPLACEMENT: usize = 15;
const TITLE_TABLE_NEXT_IP: usize = 19;
const TITLE_SEARCH_WINDOW: usize = 0x2000;
const ARM_DECODE_LIMIT: usize = 12;
const TAIL_DECODE_LIMIT: usize = 4;
const MAX_PAGES: usize = 256;

const VISIBILITY_FILTER: &str = "41 56 53 50 4c 8b 37 49 8b 3e 0f b6 1e 89 de e8 ? ? ? ? 84 c0 74 ? \
     49 8b 46 08 0f b7 48 04 0f b6 50 06 c1 e2 10 09 ca 48 c1 e2 20 8b 30 48 09 d6 89 df 48 83 c4 08 \
     5b 41 5e ff 25";

pub const TITLE_KEY: &str = "VIBECORD_SETTINGS";
pub const TITLE_TEXT: &str = "vibecord";
const TITLE_KEY_HASH: u64 = 0x7669_6265_636f_7264;
const BORROWED_DEFAULT_TAG: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowedPage {
    pub page: u8,
    pub title: usize,
    pub translate: usize,
}

static RESOLVED: OnceLock<Option<BorrowedPage>> = OnceLock::new();
static TITLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VISIBLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub fn borrowed_page(image: &MainImage) -> Option<BorrowedPage> {
    *RESOLVED.get_or_init(|| resolve(image))
}

pub fn vibecord_page() -> Option<u8> {
    RESOLVED
        .get()
        .copied()
        .flatten()
        .map(|borrowed| borrowed.page)
}

fn resolve(image: &MainImage) -> Option<BorrowedPage> {
    let keys = image.find_data(BORROWED_PAGE_KEY);
    let [site] = image.lea_references(&keys)[..] else {
        return None;
    };

    let title = title_start(image, site)?;
    let page = arm_index(image, title, site)?;
    let translate = translate_call(image, site)?;

    Some(BorrowedPage {
        page,
        title,
        translate,
    })
}

fn title_start(image: &MainImage, site: usize) -> Option<usize> {
    let prologue: Pattern = TITLE_PROLOGUE.parse().ok()?;

    let (from, window) = image.code_before(site, TITLE_SEARCH_WINDOW)?;

    prologue.find_all(window).last().map(|offset| from + offset)
}

fn read_i32(image: &MainImage, address: usize) -> Option<i32> {
    let bytes = image.readable(address, 4)?;

    Some(i32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_usize(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, 8)?;

    Some(u64::from_le_bytes(bytes.try_into().ok()?) as usize)
}

fn arm_index(image: &MainImage, title: usize, site: usize) -> Option<u8> {
    let displacement = read_i32(image, title + TITLE_TABLE_DISPLACEMENT)?;
    let table = (title + TITLE_TABLE_NEXT_IP).wrapping_add_signed(displacement as isize);

    let arms = (0..MAX_PAGES)
        .map_while(|index| {
            let entry = read_i32(image, table + index * 4)?;
            let arm = table.wrapping_add_signed(entry as isize);

            (arm > title && arm < site + TITLE_SEARCH_WINDOW).then_some(arm)
        })
        .collect::<Vec<_>>();

    let (index, _) = arms
        .iter()
        .enumerate()
        .filter(|(_, arm)| **arm <= site)
        .max_by_key(|(_, arm)| **arm)?;

    u8::try_from(index).ok()
}

fn decode(image: &MainImage, at: usize, limit: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, 15 * limit).or_else(|| image.code(at, 15)) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take(limit)
        .collect()
}

fn translate_call(image: &MainImage, site: usize) -> Option<usize> {
    let arm = decode(image, site, ARM_DECODE_LIMIT);

    let hash_at = arm.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_register() == Register::RCX
            && instruction.op1_kind() == OpKind::Immediate64
    })?;
    let after = arm.get(hash_at + 1)?;

    let tail = if after.mnemonic() == Mnemonic::Jmp && after.op0_kind() == OpKind::NearBranch64 {
        after.near_branch64() as usize
    } else {
        after.ip() as usize
    };

    decode(image, tail, TAIL_DECODE_LIMIT)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
        })
        .and_then(|call| read_usize(image, call.ip_rel_memory_address() as usize))
        .filter(|target| image.is_code(*target))
}

#[repr(C)]
struct MessageDefault {
    text: *const u8,
    len: usize,
    tag: u64,
    reserved: u64,
}

type TitleFn = extern "C" fn(*mut c_void, u8) -> *mut c_void;
type TranslateFn =
    extern "C" fn(*mut c_void, *const u8, usize, u64, *const MessageDefault) -> *mut c_void;
type VisibleFn = extern "C" fn(*const c_void, *const u8) -> bool;

extern "C" fn title_detour(out: *mut c_void, page: u8) -> *mut c_void {
    if let Some(borrowed) = RESOLVED.get().copied().flatten()
        && borrowed.page == page
    {
        let translate: TranslateFn =
            unsafe { std::mem::transmute::<usize, TranslateFn>(borrowed.translate) };
        let default = MessageDefault {
            text: TITLE_TEXT.as_ptr(),
            len: TITLE_TEXT.len(),
            tag: BORROWED_DEFAULT_TAG,
            reserved: 0,
        };

        return translate(
            out,
            TITLE_KEY.as_ptr(),
            TITLE_KEY.len(),
            TITLE_KEY_HASH,
            &default,
        );
    }

    let original: TitleFn =
        unsafe { std::mem::transmute::<usize, TitleFn>(TITLE_ORIGINAL.load(Ordering::Acquire)) };

    original(out, page)
}

extern "C" fn visible_detour(filter: *const c_void, page: *const u8) -> bool {
    if vibecord_page().is_some_and(|ours| unsafe { *page } == ours) {
        return true;
    }

    let original: VisibleFn = unsafe {
        std::mem::transmute::<usize, VisibleFn>(VISIBLE_ORIGINAL.load(Ordering::Acquire))
    };

    original(filter, page)
}

pub struct SettingsTitle;

impl Hook for SettingsTitle {
    fn id(&self) -> &'static str {
        "settings-title"
    }

    fn summary(&self) -> &'static str {
        "names the settings page vibecord borrows \"vibecord\""
    }

    fn locate(&self, image: &MainImage) -> Located {
        borrowed_page(image).map_or(Located::NotFound, |borrowed| Located::At(borrowed.title))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, title_detour as *const u8, |trampoline| {
                TITLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

pub struct SettingsSidebarEntry;

impl Hook for SettingsSidebarEntry {
    fn id(&self) -> &'static str {
        "settings-sidebar-entry"
    }

    fn summary(&self) -> &'static str {
        "shows the vibecord page in the settings sidebar"
    }

    fn locate(&self, image: &MainImage) -> Located {
        if borrowed_page(image).is_none() {
            return Located::NotFound;
        }

        match VISIBILITY_FILTER.parse() {
            Ok(pattern) => image.locate(&pattern),
            Err(_) => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, visible_detour as *const u8, |trampoline| {
                VISIBLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const CODE_LEN: usize = 0x200;
    const ARM_ONE: usize = 0x60;
    const KEY_SITE: usize = ARM_ONE + 7;
    const TAIL: usize = 0x100;
    const TRANSLATE: usize = 0x180;
    const KEY_AT: usize = 0x10;
    const TABLE_AT: usize = 0x40;
    const SLOT_AT: usize = 0x80;

    fn rel32(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn fake_client(memory: &mut [u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let table = data + TABLE_AT;

        let mut prologue = vec![
            0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xfb, 0x40, 0x0f, 0xb6, 0xc6, 0x48, 0x8d,
            0x0d,
        ];

        prologue.extend(rel32(code + TITLE_TABLE_NEXT_IP, table));
        prologue.extend([0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0]);
        put(memory, 0, &prologue);
        put(memory, 0x40, &[0xc3]);

        let mut arm = vec![0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x8d, 0x35];

        arm.extend(rel32(code + KEY_SITE + 7, data + KEY_AT));
        arm.extend([0x6a, 0x13, 0x5a, 0x48, 0xb9]);
        arm.extend(0x5b94_b531_ae6f_bb0b_u64.to_le_bytes());
        arm.push(0xe9);

        let jump_next = code + ARM_ONE + arm.len() + 4;

        arm.extend(rel32(jump_next, code + TAIL));
        put(memory, ARM_ONE, &arm);

        let mut tail = vec![0x48, 0x89, 0xdf, 0xff, 0x15];

        tail.extend(rel32(code + TAIL + 9, data + SLOT_AT));
        put(memory, TAIL, &tail);
        put(memory, TRANSLATE, &[0xc3]);

        put(memory, CODE_LEN + KEY_AT, BORROWED_PAGE_KEY);
        for (index, arm) in [0x40, ARM_ONE].into_iter().enumerate() {
            put(
                memory,
                CODE_LEN + TABLE_AT + index * 4,
                &rel32(table, code + arm),
            );
        }
        put(memory, CODE_LEN + TABLE_AT + 8, &i32::MAX.to_le_bytes());
        put(
            memory,
            CODE_LEN + SLOT_AT,
            &((code + TRANSLATE) as u64).to_le_bytes(),
        );

        let path = "/opt/phoenix/bin/discord-phoenix";
        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {path}\n{data:x}-{end:x} r--p 0 00:00 1  {path}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(path), &maps).unwrap()
    }

    #[test]
    fn resolves_the_borrowed_page_from_its_title_arm() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = fake_client(&mut memory);
        let code = memory.as_ptr() as usize;

        let borrowed = resolve(&image).unwrap();

        assert_eq!(
            borrowed,
            BorrowedPage {
                page: 1,
                title: code,
                translate: code + TRANSLATE,
            }
        );
    }

    #[test]
    fn a_missing_key_resolves_to_nothing() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = fake_client(&mut memory);

        memory[CODE_LEN + KEY_AT] = b'X';

        assert_eq!(resolve(&image), None);
    }
}
