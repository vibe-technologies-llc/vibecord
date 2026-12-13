use std::{ffi::c_void, sync::OnceLock};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    download_trust::locations_naming,
    platform_icons::{decode, function, read_usize, until_return},
    text_field::slot_call,
};
use crate::{image::MainImage, scan::Pattern};

const WINDOW_WORKSPACES: &[u8] = b"workspace/src/window_workspaces.rs";
const VOICE_SOURCE: &[u8] = b"voice user";
const QUEUE_TAIL: &str = "6a 68 59 48 89 d7 4c 89 fe f3 a4 4c 89 f7 48 89 de ff 15";
const QUEUE_PROLOGUE: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec];
const QUEUE_REACH: usize = 0x100;
const TAIL_CALL_AT: usize = 17;
const SHORT_DECODE: usize = 0x40;
const LONG_DECODE: usize = 0x400;
const SITE_DECODE: usize = 0x80;
const CALL_ONCE: usize = 3 * size_of::<usize>();
const CALL_MUT: usize = 4 * size_of::<usize>();
const SOURCE: &str = "reaction";
const REQUEST_WORDS: usize = 13;
const WORKSPACE_WORDS: usize = 4;

type QueueFn = extern "C-unwind" fn(*const usize, *mut c_void, *mut c_void, *const usize);
type WorkspaceFn = extern "C-unwind" fn(*mut usize, u32, u32, *mut c_void) -> *mut usize;

#[derive(Clone, Copy, Debug)]
struct Popout {
    queue: usize,
    workspace_of: usize,
    window_id_at: usize,
}

#[repr(C)]
struct StaticStr {
    ptr: *const u8,
    len: usize,
}

unsafe impl Sync for StaticStr {}

static SOURCES: [StaticStr; 1] = [StaticStr {
    ptr: SOURCE.as_ptr(),
    len: SOURCE.len(),
}];
static POPOUT: OnceLock<Option<Popout>> = OnceLock::new();

fn instructions(image: &MainImage, at: usize, len: usize) -> Vec<Instruction> {
    image
        .code(at, len)
        .map(|code| decode(code, at))
        .unwrap_or_default()
}

fn body(image: &MainImage, at: usize) -> Vec<Instruction> {
    until_return(instructions(image, at, LONG_DECODE))
}

fn slot_targets(image: &MainImage, run: &[Instruction]) -> Vec<usize> {
    run.iter()
        .filter_map(slot_call)
        .filter_map(|slot| read_usize(image, slot))
        .collect()
}

fn ip_lea(run: &[Instruction], register: Register) -> Option<usize> {
    run.iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea
                && instruction.op0_register() == register
                && instruction.is_ip_rel_memory_operand()
        })
        .map(|instruction| instruction.ip_rel_memory_address() as usize)
}

fn tail_jump(image: &MainImage, run: &[Instruction]) -> Option<usize> {
    let jump = run.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Jmp
            && instruction.op0_kind() == OpKind::Memory
            && instruction.is_ip_rel_memory_operand()
    })?;

    read_usize(image, jump.ip_rel_memory_address() as usize)
}

fn near_target(instruction: &Instruction) -> Option<usize> {
    (instruction.op0_kind() == OpKind::NearBranch64).then(|| instruction.near_branch64() as usize)
}

fn workspace_lookup(image: &MainImage, site: usize) -> Option<usize> {
    let helper = instructions(image, site, SITE_DECODE);
    let collect = *slot_targets(image, &helper).get(1)?;

    let iterator = instructions(image, collect, SHORT_DECODE)
        .iter()
        .find(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .and_then(near_target)?;

    let mapper_slot = instructions(image, iterator, SHORT_DECODE)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_register() == Register::R13
                && instruction.is_ip_rel_memory_operand()
        })?
        .ip_rel_memory_address() as usize;
    let mapper = read_usize(image, mapper_slot)?;

    let thunk = tail_jump(image, &instructions(image, mapper, SHORT_DECODE))?;
    let thunk_run = instructions(image, thunk, SHORT_DECODE);

    let reads: Vec<u64> = thunk_run
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Jmp)
        .filter(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSI
        })
        .map(Instruction::memory_displacement64)
        .collect();

    match reads.as_slice() {
        [low, high] if *high == low + 4 => tail_jump(image, &thunk_run),
        _ => None,
    }
}

fn workspace_of(image: &MainImage) -> Option<usize> {
    let locations = locations_naming(image, WINDOW_WORKSPACES);

    image
        .lea_references(&locations)
        .into_iter()
        .find_map(|site| workspace_lookup(image, site))
}

fn profile_openers(image: &MainImage) -> Vec<usize> {
    image
        .find_data(VOICE_SOURCE)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter(|&word| read_usize(image, word + size_of::<usize>()) == Some(VOICE_SOURCE.len()))
        .flat_map(|word| image.lea_references(&[word]))
        .filter_map(|site| {
            let opener_entry =
                *slot_targets(image, &instructions(image, site, SITE_DECODE)).first()?;

            slot_targets(image, &body(image, opener_entry))
                .into_iter()
                .last()
        })
        .collect()
}

fn reaches_opener(image: &MainImage, boxer: usize, openers: &[usize]) -> Option<()> {
    let first_vtable = ip_lea(&instructions(image, boxer, SITE_DECODE), Register::RDX)?;
    let deferred = read_usize(image, first_vtable + CALL_ONCE)?;

    let window_update =
        *slot_targets(image, &instructions(image, deferred, SHORT_DECODE)).first()?;
    let second_vtable = ip_lea(
        &instructions(image, window_update, SITE_DECODE),
        Register::R8,
    )?;
    let in_window = read_usize(image, second_vtable + CALL_MUT)?;

    let third_vtable = ip_lea(&instructions(image, in_window, LONG_DECODE), Register::R9)?;
    let closure = read_usize(image, third_vtable + CALL_MUT)?;

    slot_targets(image, &body(image, closure))
        .iter()
        .any(|target| openers.contains(target))
        .then_some(())
}

fn window_id_offset(image: &MainImage, boxer: usize) -> Option<usize> {
    instructions(image, boxer, SITE_DECODE)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Movups
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RDI
        })
        .map(|instruction| instruction.memory_displacement64() as usize)
}

fn queue_entry(image: &MainImage, tail: usize) -> Option<usize> {
    let (start, code) = image.code_before(tail, QUEUE_REACH)?;

    code.windows(QUEUE_PROLOGUE.len())
        .rposition(|window| window == QUEUE_PROLOGUE)
        .map(|at| start + at)
}

fn resolve(image: &MainImage) -> Option<Popout> {
    let openers = profile_openers(image);
    let tail = QUEUE_TAIL.parse::<Pattern>().ok()?;

    let (queue, window_id_at) = image.find_all(&tail).into_iter().find_map(|found| {
        let call = instructions(image, found + TAIL_CALL_AT, SHORT_DECODE);
        let boxer = *slot_targets(image, &call[..1.min(call.len())]).first()?;

        reaches_opener(image, boxer, &openers)?;

        Some((queue_entry(image, found)?, window_id_offset(image, boxer)?))
    })?;

    Some(Popout {
        queue,
        workspace_of: workspace_of(image)?,
        window_id_at,
    })
}

pub fn prepare(image: &MainImage) -> bool {
    POPOUT.get_or_init(|| resolve(image)).is_some()
}

pub fn available() -> bool {
    matches!(POPOUT.get(), Some(Some(_)))
}

pub fn request(user: u64, x: f32, y: f32) -> [usize; REQUEST_WORDS] {
    let point = (x.to_bits() as usize) | ((y.to_bits() as usize) << 32);

    [
        0,
        0,
        0,
        0,
        0,
        0,
        SOURCES.as_ptr() as usize,
        SOURCES.len(),
        user as usize,
        point,
        0,
        0,
        0,
    ]
}

pub fn open(window: *mut c_void, app: *mut c_void, user: u64, x: f32, y: f32) -> bool {
    let Some(Some(popout)) = POPOUT.get() else {
        return false;
    };

    let (low, high) = unsafe {
        let id = window.cast::<u8>().add(popout.window_id_at).cast::<u32>();

        (id.read_unaligned(), id.add(1).read_unaligned())
    };

    let mut workspace = [0_usize; WORKSPACE_WORDS];

    function::<WorkspaceFn>(popout.workspace_of)(workspace.as_mut_ptr(), low, high, app);

    if workspace[0] == 0 {
        return false;
    }

    let request = request(user, x, y);

    function::<QueueFn>(popout.queue)(workspace.as_ptr(), window, app, request.as_ptr());

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_tail_parses() {
        assert!(QUEUE_TAIL.parse::<Pattern>().is_ok());
    }

    #[test]
    fn a_request_carries_the_user_and_the_point_with_nothing_else() {
        let request = request(1078, 392.0, 936.0);

        assert_eq!(request.len() * size_of::<usize>(), 0x68);
        assert_eq!(request[..6], [0; 6]);
        assert_eq!(request[7], 1);
        assert_eq!(request[8], 1078);
        assert_eq!(request[9], 0x446a_0000_43c4_0000);
        assert_eq!(request[10..], [0; 3]);
    }
}
