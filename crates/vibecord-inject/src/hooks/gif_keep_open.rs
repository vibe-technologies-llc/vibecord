use std::{
    ffi::c_void,
    panic::catch_unwind,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::known::better_gif_picker;

use super::{
    asm::{decode_at, read_word},
    kits::{KitId, Kits},
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, HookName, Need},
    scan::Pattern,
};

const GIF_TAB: usize = 3;

const WEAK_UPGRADE: &str = "48 8b 7f 08 ff 15";
const CLOSURE_REACH: usize = 0x30;
const PROLOGUE_REACH: usize = 0x60;

const SEND: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 4c 89 4c 24 08 44 89 c5 49 89 \
                    cc 49 89 d6 48 89 f3 49 89 fd 4c 8b bc 24 ? ? ? ? 49 8b 37 48 8d bc 24 ? ? ? \
                    ? ff 15";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepOpenKit {
    pub open: usize,
    pub send: usize,
}

type OpenFn = extern "C-unwind" fn(
    *mut c_void,
    usize,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    f32,
    f32,
) -> usize;
type SendFn = extern "C-unwind" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    usize,
    *mut c_void,
    *mut c_void,
) -> usize;

static OPEN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SEND_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ANCHOR: AtomicU64 = AtomicU64::new(0);
static ANCHORED: AtomicBool = AtomicBool::new(false);

fn slot_call(instruction: &Instruction) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand())
        .then(|| usize::try_from(instruction.ip_rel_memory_address()).ok())
        .flatten()
}

fn branches(instruction: &Instruction) -> bool {
    matches!(
        instruction.mnemonic(),
        Mnemonic::Call | Mnemonic::Ret | Mnemonic::Jmp
    ) || matches!(
        instruction.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}

fn writes_tab(instruction: &Instruction) -> bool {
    instruction.op0_kind() == OpKind::Register
        && matches!(instruction.op0_register(), Register::ESI | Register::RSI)
}

fn tab_and_slot(instructions: &[Instruction]) -> Option<(u64, usize)> {
    let [_, upgrade, rest @ ..] = instructions else {
        return None;
    };

    slot_call(upgrade)?;

    let mut tab = None;
    let mut pushed = None;

    for instruction in rest {
        match instruction.mnemonic() {
            Mnemonic::Jmp if instruction.is_ip_rel_memory_operand() => {
                return Some((
                    tab?,
                    usize::try_from(instruction.ip_rel_memory_address()).ok()?,
                ));
            }

            _ if branches(instruction) => return None,
            Mnemonic::Push => pushed = instruction.try_immediate(0).ok(),
            Mnemonic::Pop if writes_tab(instruction) => tab = pushed,
            Mnemonic::Mov if writes_tab(instruction) => tab = instruction.try_immediate(1).ok(),
            _ => {}
        }
    }

    None
}

fn opened_by_the_button(image: &MainImage) -> Option<usize> {
    let upgrade: Pattern = WEAK_UPGRADE.parse().ok()?;

    let mut slots: Vec<usize> = image
        .find_all(&upgrade)
        .into_iter()
        .filter_map(|site| tab_and_slot(&decode_at(image, site, CLOSURE_REACH)))
        .filter(|&(tab, _)| tab == GIF_TAB as u64)
        .map(|(_, slot)| slot)
        .collect();

    slots.sort_unstable();
    slots.dedup();

    match slots[..] {
        [slot] => read_word(image, slot),
        _ => None,
    }
}

fn saves_the_point(instructions: &[Instruction]) -> bool {
    let saved = |register: Register| {
        instructions.iter().any(|instruction| {
            instruction.mnemonic() == Mnemonic::Movss
                && instruction.op0_kind() == OpKind::Memory
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == register
        })
    };

    saved(Register::XMM0) && saved(Register::XMM1)
}

fn first_slot_call(instructions: &[Instruction]) -> Option<usize> {
    instructions
        .iter()
        .find(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .and_then(slot_call)
}

fn located(image: &MainImage, text: &str) -> Option<usize> {
    let pattern: Pattern = text.parse().ok()?;

    match image.locate(&pattern) {
        Located::At(address) => Some(address),
        _ => None,
    }
}

pub fn resolve(image: &MainImage) -> Option<KeepOpenKit> {
    let open = opened_by_the_button(image).part("open")?;
    let send = located(image, SEND).part("send")?;

    let opening = decode_at(image, open, PROLOGUE_REACH);
    let sending = decode_at(image, send, PROLOGUE_REACH);

    let before_lookup: Vec<Instruction> = opening
        .iter()
        .copied()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .collect();
    let open_lookup = first_slot_call(&opening).part("open lookup")?;
    let send_lookup = first_slot_call(&sending).part("send lookup")?;

    (saves_the_point(&before_lookup) && open_lookup == send_lookup)
        .then_some(KeepOpenKit { open, send })
}

pub fn pack(x: f32, y: f32) -> u64 {
    (u64::from(x.to_bits()) << 32) | u64::from(y.to_bits())
}

pub fn unpack(anchor: u64) -> (f32, f32) {
    (
        f32::from_bits((anchor >> 32) as u32),
        f32::from_bits(anchor as u32),
    )
}

fn keeps_open() -> bool {
    catch_unwind(|| {
        plugin_switches::is_switched_on_without_waiting(
            better_gif_picker::ID,
            better_gif_picker::KEEP_OPEN,
        )
    })
    .unwrap_or(false)
}

fn open_original() -> OpenFn {
    unsafe { std::mem::transmute::<usize, OpenFn>(OPEN_ORIGINAL.load(Ordering::Acquire)) }
}

extern "C-unwind" fn open_detour(
    pane: *mut c_void,
    tab: usize,
    window_again: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
    x: f32,
    y: f32,
) -> usize {
    if tab == GIF_TAB {
        ANCHOR.store(pack(x, y), Ordering::Relaxed);
        ANCHORED.store(true, Ordering::Release);
    }

    open_original()(pane, tab, window_again, window, cx, x, y)
}

extern "C-unwind" fn send_detour(
    pane: *mut c_void,
    gif: *mut c_void,
    query: *mut c_void,
    source: *mut c_void,
    flag: usize,
    window: *mut c_void,
    cx: *mut c_void,
) -> usize {
    let original: SendFn =
        unsafe { std::mem::transmute::<usize, SendFn>(SEND_ORIGINAL.load(Ordering::Acquire)) };

    let sent = original(pane, gif, query, source, flag, window, cx);

    if ANCHORED.load(Ordering::Acquire) && keeps_open() {
        let (x, y) = unpack(ANCHOR.load(Ordering::Relaxed));

        open_original()(pane, GIF_TAB, window, window, cx, x, y);
    }

    sent
}

pub struct GifPickerAnchor;

impl Hook for GifPickerAnchor {
    fn id(&self) -> &'static str {
        HookName::GifPickerAnchor.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::GifPickerAnchor)
    }

    fn summary(&self) -> &'static str {
        "remembers where the GIF button opened the picker, so it can open again there after a \
         send (Better GIF Picker's keep_open)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::GifKeepOpen)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.gif_keep_open
            .map_or(Located::NotFound, |kit| Located::At(kit.open))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, open_detour as *const u8, |trampoline| {
                OPEN_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

pub struct GifPickerKeepOpen;

impl Hook for GifPickerKeepOpen {
    fn id(&self) -> &'static str {
        "gif-picker-keep-open"
    }

    fn summary(&self) -> &'static str {
        "opens the GIF picker again after a GIF from it is sent (Better GIF Picker's keep_open)"
    }

    fn requires(&self) -> &'static [Need] {
        &[
            Need::Kit(KitId::GifKeepOpen),
            Need::Hook(HookName::GifPickerAnchor),
        ]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        kits.gif_keep_open
            .map_or(Located::NotFound, |kit| Located::At(kit.send))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, send_detour as *const u8, |trampoline| {
                SEND_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const CODE_LEN: usize = 0x400;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const CLOSURE_AT: usize = 0x20;
    const OPEN_AT: usize = 0x80;
    const SEND_AT: usize = 0x100;
    const BUTTON_SLOT_AT: usize = 0x10;
    const LOOKUP_SLOT_AT: usize = 0x20;
    const OTHER_SLOT_AT: usize = 0x28;

    const SLOT_CALL_LEN: usize = 6;
    const DISP_AT: usize = 2;
    const UPGRADE_CALL_AT: usize = 18;
    const OPEN_LOOKUP_CALL_AT: usize = 55;
    const SEND_LOOKUP_CALL_AT: usize = 56;

    const UPGRADE: [u8; 24] = [
        0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x89, 0xcb, 0x49, 0x89, 0xd6, 0x49, 0x89, 0xf7, 0x48,
        0x8b, 0x7f, 0x08, 0xff, 0x15, 0x00, 0x00, 0x00, 0x00,
    ];
    const TAIL: [u8; 23] = [
        0x4c, 0x89, 0xff, 0x4c, 0x89, 0xf1, 0x49, 0x89, 0xd8, 0x5b, 0x41, 0x5e, 0x41, 0x5f, 0xff,
        0x25, 0x00, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90,
    ];
    const OPEN_CODE: [u8; 61] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xe8, 0x00,
        0x00, 0x00, 0x4c, 0x89, 0xc3, 0x49, 0x89, 0xce, 0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x0c, 0xf3,
        0x0f, 0x11, 0x44, 0x24, 0x08, 0x49, 0x89, 0xd7, 0x49, 0x89, 0xf4, 0x49, 0x89, 0xfd, 0x49,
        0x8b, 0x30, 0x48, 0x8d, 0x6c, 0x24, 0x10, 0x48, 0x89, 0xef, 0xff, 0x15, 0x00, 0x00, 0x00,
        0x00,
    ];
    const SEND_CODE: [u8; 62] = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x58, 0x01,
        0x00, 0x00, 0x4c, 0x89, 0x4c, 0x24, 0x08, 0x44, 0x89, 0xc5, 0x49, 0x89, 0xcc, 0x49, 0x89,
        0xd6, 0x48, 0x89, 0xf3, 0x49, 0x89, 0xfd, 0x4c, 0x8b, 0xbc, 0x24, 0x90, 0x01, 0x00, 0x00,
        0x49, 0x8b, 0x37, 0x48, 0x8d, 0xbc, 0x24, 0x80, 0x00, 0x00, 0x00, 0xff, 0x15, 0x00, 0x00,
        0x00, 0x00,
    ];

    #[derive(Clone, Copy)]
    enum TabSet {
        Mov(u8),
        PushPop(u8),
    }

    struct Layout {
        tab: TabSet,
        button_opens: usize,
        send_lookup: usize,
    }

    const WHOLE: Layout = Layout {
        tab: TabSet::Mov(3),
        button_opens: OPEN_AT,
        send_lookup: LOOKUP_SLOT_AT,
    };

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn point_slot(memory: &mut [u8], code: usize, call_at: usize, slot: usize) {
        put(
            memory,
            call_at + DISP_AT,
            &relative(code + call_at + SLOT_CALL_LEN, slot),
        );
    }

    fn closure(tab: TabSet) -> Vec<u8> {
        let set = match tab {
            TabSet::Mov(tab) => vec![0xbe, tab, 0x00, 0x00, 0x00],
            TabSet::PushPop(tab) => vec![0x6a, tab, 0x5e],
        };

        [&UPGRADE[..], &set, &TAIL].concat()
    }

    fn image_over(memory: &mut [u8], layout: &Layout) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;

        let closure = closure(layout.tab);
        let jump_at = CLOSURE_AT + closure.len() - 3 - SLOT_CALL_LEN;

        put(memory, CLOSURE_AT, &closure);
        put(memory, OPEN_AT, &OPEN_CODE);
        put(memory, SEND_AT, &SEND_CODE);

        point_slot(
            memory,
            code,
            CLOSURE_AT + UPGRADE_CALL_AT,
            data + OTHER_SLOT_AT,
        );
        point_slot(memory, code, jump_at, data + BUTTON_SLOT_AT);
        point_slot(
            memory,
            code,
            OPEN_AT + OPEN_LOOKUP_CALL_AT,
            data + LOOKUP_SLOT_AT,
        );
        point_slot(
            memory,
            code,
            SEND_AT + SEND_LOOKUP_CALL_AT,
            data + layout.send_lookup,
        );
        put(
            memory,
            CODE_LEN + BUTTON_SLOT_AT,
            &(code + layout.button_opens).to_le_bytes(),
        );

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    fn resolved(layout: &Layout) -> (usize, Option<KeepOpenKit>) {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, layout);
        let code = memory.as_ptr() as usize;

        (code, resolve(&image))
    }

    #[test]
    fn the_gif_button_opens_through_the_function_the_send_shares_a_lookup_with() {
        let (code, kit) = resolved(&WHOLE);

        assert_eq!(
            kit,
            Some(KeepOpenKit {
                open: code + OPEN_AT,
                send: code + SEND_AT,
            })
        );
    }

    #[test]
    fn the_tab_may_be_pushed_and_popped() {
        let (code, kit) = resolved(&Layout {
            tab: TabSet::PushPop(3),
            ..WHOLE
        });

        assert_eq!(kit.map(|kit| kit.open), Some(code + OPEN_AT));
    }

    #[test]
    fn a_button_opening_another_tab_is_not_taken() {
        let (_, kit) = resolved(&Layout {
            tab: TabSet::Mov(2),
            ..WHOLE
        });

        assert_eq!(kit, None);
    }

    #[test]
    fn a_button_opening_elsewhere_is_not_taken() {
        let (_, kit) = resolved(&Layout {
            button_opens: SEND_AT,
            ..WHOLE
        });

        assert_eq!(kit, None);
    }

    #[test]
    fn a_send_asking_another_lookup_is_not_taken() {
        let (_, kit) = resolved(&Layout {
            send_lookup: OTHER_SLOT_AT,
            ..WHOLE
        });

        assert_eq!(kit, None);
    }

    #[test]
    fn an_anchor_comes_back_as_it_was_kept() {
        let anchor = pack(812.5, -3.25);

        assert_eq!(unpack(anchor), (812.5, -3.25));
    }
}
