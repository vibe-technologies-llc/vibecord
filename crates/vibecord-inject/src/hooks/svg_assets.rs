use std::sync::{
    OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const ZERO_SIZE_MESSAGE: &[u8] = b"can't render at a zero size";
const RENDER_PROLOGUE: &str = "41 57 41 56 41 55 41 54 53 48 83 ec ? 48 89 fb 48 8b 56 08 83 7a ? \
     00 0f 84 ? ? ? ? 83 7a ? 00 0f 84 ? ? ? ? 48 8b 06 4c 8d b0 ? ? ? ? 48 8b 76 10 48 8b 0e 48 \
     85 c9 74";
const RENDER_REACH: usize = 0x200;
const RENDER_DECODE: usize = 0x120;
const LOAD_VTABLE_SLOT: u64 = 0x18;

pub const KEYBOARD_SLASH: &str = "vibecord/KeyboardSlash.svg";

const ICONS: &[(&str, &str)] = &[(
    KEYBOARD_SLASH,
    include_str!("../../icons/KeyboardSlash.svg"),
)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgRender {
    pub render: usize,
    pub path_of: usize,
}

#[repr(C)]
struct RenderArgs {
    owner: usize,
    params: *const u8,
    bytes: *const InlineBytes,
}

#[repr(C)]
struct InlineBytes {
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
struct PathText {
    ptr: *const u8,
    len: usize,
}

type RenderFn = extern "C-unwind" fn(*mut u8, *const RenderArgs) -> *mut u8;
type PathOfFn = extern "C-unwind" fn(*const u8) -> PathText;

static RENDER: OnceLock<SvgRender> = OnceLock::new();
static RENDER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SERVING: AtomicBool = AtomicBool::new(false);

fn function<T: Copy>(address: usize) -> T {
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

pub fn icon(path: &[u8]) -> Option<&'static str> {
    ICONS
        .iter()
        .find(|(name, _)| name.as_bytes() == path)
        .map(|(_, svg)| *svg)
}

pub fn serving() -> bool {
    SERVING.load(Ordering::Acquire)
}

fn decode(image: &MainImage, at: usize) -> Vec<Instruction> {
    let Some(code) = image.code(at, RENDER_DECODE) else {
        return Vec::new();
    };

    Decoder::with_ip(64, code, at as u64, DecoderOptions::NONE)
        .into_iter()
        .take_while(|instruction| !instruction.is_invalid())
        .collect()
}

fn moves_params_to_first_argument(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RDI
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == Register::RDX
}

fn calls_loader(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == LOAD_VTABLE_SLOT
}

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, size_of::<usize>())?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

fn path_of(image: &MainImage, render: usize) -> Option<usize> {
    let instructions = decode(image, render);

    let at = instructions.windows(2).position(|pair| {
        moves_params_to_first_argument(&pair[0])
            && pair[1].mnemonic() == Mnemonic::Call
            && pair[1].is_ip_rel_memory_operand()
    })?;

    instructions[at + 2..]
        .iter()
        .any(calls_loader)
        .then(|| read_word(image, instructions[at + 1].ip_rel_memory_address() as usize))
        .flatten()
        .filter(|target| image.is_code(*target))
}

pub fn resolve(image: &MainImage) -> Option<SvgRender> {
    let prologue = RENDER_PROLOGUE.parse::<Pattern>().ok()?;

    let mut starts: Vec<usize> = image
        .lea_references(&image.find_data(ZERO_SIZE_MESSAGE))
        .into_iter()
        .filter_map(|site| {
            let (from, window) = image.code_before(site, RENDER_REACH)?;

            prologue.find_all(window).last().map(|offset| from + offset)
        })
        .collect();

    starts.sort_unstable();
    starts.dedup();

    let [render] = starts[..] else {
        return None;
    };

    Some(SvgRender {
        render,
        path_of: path_of(image, render)?,
    })
}

fn served(render: &SvgRender, args: &RenderArgs) -> Option<&'static str> {
    let has_bytes = unsafe { !(*args.bytes).ptr.is_null() };

    if has_bytes {
        return None;
    }

    let path = function::<PathOfFn>(render.path_of)(args.params);
    let path = unsafe { std::slice::from_raw_parts(path.ptr, path.len) };

    icon(path)
}

extern "C-unwind" fn render_detour(out: *mut u8, args: *const RenderArgs) -> *mut u8 {
    let original = function::<RenderFn>(RENDER_ORIGINAL.load(Ordering::Acquire));

    let Some(render) = RENDER.get() else {
        return original(out, args);
    };
    let found = std::panic::catch_unwind(|| served(render, unsafe { &*args })).unwrap_or(None);

    let Some(svg) = found else {
        return original(out, args);
    };

    let bytes = InlineBytes {
        ptr: svg.as_ptr(),
        len: svg.len(),
    };
    let replaced = unsafe {
        RenderArgs {
            owner: (*args).owner,
            params: (*args).params,
            bytes: &bytes,
        }
    };

    original(out, &replaced)
}

pub struct SvgAssets;

impl Hook for SvgAssets {
    fn id(&self) -> &'static str {
        "svg-assets"
    }

    fn summary(&self) -> &'static str {
        "lets GPUI draw vibecord's own icons (the crossed keyboard of Silent Typing)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        match resolve(image) {
            Some(render) => {
                let _ = RENDER.set(render);

                Located::At(render.render)
            }
            None => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, render_detour as *const u8, |trampoline| {
                RENDER_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        SERVING.store(true, Ordering::Release);

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_render_prologue_parses() {
        assert!(RENDER_PROLOGUE.parse::<Pattern>().is_ok());
    }

    #[test]
    fn serves_only_its_own_paths() {
        assert!(icon(KEYBOARD_SLASH.as_bytes()).is_some_and(|svg| svg.starts_with("<svg")));
        assert_eq!(icon(b"icons/Keyboard.svg"), None);
    }
}
