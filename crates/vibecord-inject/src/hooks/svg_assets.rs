use std::{
    collections::HashMap,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{KEPT_REGISTERS, function, general_register, slot_call_target, writes_its_first_operand},
    kits::Kits,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook},
};

const ZERO_SIZE_MESSAGE: &[u8] = b"can't render at a zero size";
const PARAMS_AT: u64 = 0x08;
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

pub fn icon(path: &[u8]) -> Option<&'static str> {
    ICONS
        .iter()
        .find(|(name, _)| name.as_bytes() == path)
        .map(|(_, svg)| *svg)
}

pub fn serving() -> bool {
    SERVING.load(Ordering::Acquire)
}

fn loads_params(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RSI
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == PARAMS_AT
}

fn jumps_away(instruction: &Instruction) -> bool {
    matches!(
        instruction.mnemonic(),
        Mnemonic::Jmp | Mnemonic::Ret | Mnemonic::Ud2
    )
}

fn branches_on_a_condition(instruction: &Instruction) -> bool {
    instruction.op0_kind() == OpKind::NearBranch64
        && !matches!(instruction.mnemonic(), Mnemonic::Jmp | Mnemonic::Call)
}

fn holders_after(instruction: &Instruction, mut holders: Vec<Register>) -> Vec<Register> {
    let copies = instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && holders.contains(&instruction.op1_register());

    if instruction.mnemonic() == Mnemonic::Call {
        holders.retain(|holder| KEPT_REGISTERS.contains(holder));
    } else if writes_its_first_operand(instruction)
        && let Some((written, _)) = general_register(instruction.op0_register())
    {
        holders.retain(|holder| *holder != written);
    }

    if copies || loads_params(instruction) {
        holders.push(instruction.op0_register());
    }

    holders
}

pub fn path_call(code: &[Instruction]) -> Option<&Instruction> {
    let mut holders: Vec<Register> = Vec::new();
    let mut at_targets: HashMap<u64, Vec<Register>> = HashMap::new();
    let mut reached = true;
    let mut handed: Option<&Instruction> = None;

    for instruction in code {
        if let Some(from_jump) = at_targets.remove(&instruction.ip()) {
            holders = if reached {
                holders
                    .into_iter()
                    .filter(|holder| from_jump.contains(holder))
                    .collect()
            } else {
                from_jump
            };
            reached = true;
        }

        if calls_loader(instruction) {
            return handed;
        }

        if instruction.mnemonic() == Mnemonic::Call
            && instruction.is_ip_rel_memory_operand()
            && holders.contains(&Register::RDI)
        {
            handed = Some(instruction);
        }

        if branches_on_a_condition(instruction) {
            at_targets.insert(instruction.near_branch_target(), holders.clone());
        }

        if jumps_away(instruction) {
            reached = false;
            holders.clear();
        } else {
            holders = holders_after(instruction, holders);
        }
    }

    None
}

fn calls_loader(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == LOAD_VTABLE_SLOT
}

fn render_with(image: &MainImage, render: usize) -> Option<SvgRender> {
    let code = image.function_code(render)?;

    let path_of = slot_call_target(image, path_call(&code)?)?;

    Some(SvgRender { render, path_of })
}

pub fn resolve(image: &MainImage) -> Option<SvgRender> {
    let sites = image.lea_references(&image.find_data(ZERO_SIZE_MESSAGE));

    let renders: Vec<SvgRender> = image
        .functions_holding(&sites)
        .into_iter()
        .filter_map(|function| render_with(image, function.start))
        .collect();

    match renders[..] {
        [render] => Some(render),
        _ => None,
    }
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

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        match resolve(image) {
            Some(render) => {
                let at = render.render;

                found.keep(render);

                Located::At(at)
            }

            None => Located::NotFound,
        }
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&render) = found.get::<SvgRender>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        let _ = RENDER.set(render);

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
    use crate::hooks::asm::decode;

    fn decoded(parts: &[&str]) -> Vec<Instruction> {
        let code: Vec<u8> = parts
            .iter()
            .flat_map(|part| part.split_whitespace())
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();

        decode(&code, 0x1000)
    }

    const LOAD: &str = "ff 50 18";

    #[test]
    fn the_path_is_read_by_the_call_given_the_params() {
        let through_rdx = decoded(&["48 8b 56 08 48 89 d7 ff 15 10 00 00 00", LOAD]);
        let straight = decoded(&["48 8b 7e 08 ff 15 10 00 00 00", LOAD]);
        let overwritten = decoded(&["48 8b 7e 08 48 89 c7 ff 15 10 00 00 00", LOAD]);
        let no_loader = decoded(&["48 8b 7e 08 ff 15 10 00 00 00"]);

        assert_eq!(path_call(&through_rdx).map(Instruction::ip), Some(0x1007));
        assert_eq!(path_call(&straight).map(Instruction::ip), Some(0x1004));
        assert_eq!(path_call(&overwritten), None);
        assert_eq!(path_call(&no_loader), None);
    }

    #[test]
    fn the_params_are_followed_past_the_branch_for_inline_bytes() {
        let code = decoded(&[
            "48 8b 7e 08",
            "48 85 d2",
            "74 03",
            "31 ff",
            "c3",
            "ff 15 10 00 00 00",
            LOAD,
        ]);

        assert_eq!(path_call(&code).map(Instruction::ip), Some(0x100c));
    }

    #[test]
    fn serves_only_its_own_paths() {
        assert!(icon(KEYBOARD_SLASH.as_bytes()).is_some_and(|svg| svg.starts_with("<svg")));
        assert_eq!(icon(b"icons/Keyboard.svg"), None);
    }
}
