use std::{ffi::c_void, sync::OnceLock};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{WORD, decode, function_containing},
    download_trust::locations_naming,
    platform_icons::{function, gpr, read_usize, synced_before, until_return},
    text_field::slot_call,
};
use crate::{image::MainImage, parts::Part, scan::Pattern};

const WINDOW_WORKSPACES: &[u8] = b"workspace/src/window_workspaces.rs";
const VOICE_SOURCE: &[u8] = b"voice user";
const WIDTH_ADDED: [&str; 4] = [
    "f3 0f 58 47 08",
    "f3 0f 58 4f 08",
    "f3 0f 58 57 08",
    "f3 0f 58 5f 08",
];
const CONTAINS_LONGEST: usize = 0x200;
const BOUNDS_FIELDS: [u64; 4] = [0, 4, 8, 12];
const POINT_FIELDS: [u64; 2] = [0, 4];
const CONTAINS_REACH: usize = 0x30;
const QUORUM: usize = 3;
const SHORT_DECODE: usize = 0x40;
const LONG_DECODE: usize = 0x400;
const SITE_DECODE: usize = 0x80;
const LOOKUP_DECODE: usize = 0x100;
const FUNCTION_REACH: usize = 0x800;
const CALL_ONCE: usize = 3 * WORD;
const CALL_MUT: usize = 4 * WORD;
const SOURCE: &str = "reaction";
const REQUEST_WORDS: usize = 13;
const REQUEST_LEN: usize = REQUEST_WORDS * WORD;
const COPIED_WORDS: std::ops::RangeInclusive<usize> = 1..=8;
const CALLER_SAVED: [Register; 9] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];
const POINT_AT: usize = 9 * WORD;
const HANDLE_LEN: usize = 4 * WORD;
const RESULT_WORDS: usize = 8;
const SOME_TAG: u64 = 1;

type QueueFn = extern "C-unwind" fn(*const usize, *mut c_void, *mut c_void, *const usize);
type WorkspaceFn = extern "C-unwind" fn(*mut usize, u32, u32, *mut c_void) -> *mut usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Tagged,
    Niche,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HandleLayout {
    presence: Presence,
    at: usize,
}

#[derive(Clone, Copy, Debug)]
struct Popout {
    queue: usize,
    workspace_of: usize,
    handle: HandleLayout,
    window_id_at: usize,
    mouse_at: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Chain {
    closure: usize,
    deferred: usize,
    boxer: usize,
    queue: usize,
    boxer_call: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub guild: Option<u64>,
    pub channel: Option<u64>,
    pub message: Option<u64>,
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

fn unique(mut found: Vec<usize>) -> Vec<usize> {
    found.sort_unstable();
    found.dedup();

    found
}

fn containing(image: &MainImage, sites: Vec<usize>) -> Vec<usize> {
    unique(
        sites
            .into_iter()
            .filter_map(|site| function_containing(image, site, FUNCTION_REACH))
            .collect(),
    )
}

fn slot_calls_to(image: &MainImage, function: usize) -> Vec<usize> {
    image.call_references(&image.words_within(function..function + 1))
}

fn vtable_loads(
    image: &MainImage,
    function: usize,
    entry: usize,
    register: Register,
) -> Vec<usize> {
    let vtables: Vec<usize> = image
        .words_within(function..function + 1)
        .into_iter()
        .filter_map(|word| word.checked_sub(entry))
        .collect();

    image
        .lea_references(&vtables)
        .into_iter()
        .filter(|&site| {
            instructions(image, site, SHORT_DECODE)
                .first()
                .is_some_and(|lea| {
                    lea.mnemonic() == Mnemonic::Lea && lea.op0_register() == register
                })
        })
        .collect()
}

fn profile_openers(image: &MainImage) -> Vec<usize> {
    image
        .find_data(VOICE_SOURCE)
        .into_iter()
        .flat_map(|text| image.words_within(text..text + 1))
        .filter(|&word| read_usize(image, word + WORD) == Some(VOICE_SOURCE.len()))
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

fn chains_to(image: &MainImage, opener: usize) -> Vec<Chain> {
    let mut chains = Vec::new();

    for closure in containing(image, slot_calls_to(image, opener)) {
        for in_window in containing(image, vtable_loads(image, closure, CALL_MUT, Register::R9)) {
            let updates = containing(
                image,
                vtable_loads(image, in_window, CALL_MUT, Register::R8),
            );

            for deferred in updates
                .into_iter()
                .flat_map(|update| containing(image, slot_calls_to(image, update)))
            {
                for boxer in containing(
                    image,
                    vtable_loads(image, deferred, CALL_ONCE, Register::RDX),
                ) {
                    for boxer_call in slot_calls_to(image, boxer) {
                        if let Some(queue) = function_containing(image, boxer_call, FUNCTION_REACH)
                        {
                            chains.push(Chain {
                                closure,
                                deferred,
                                boxer,
                                queue,
                                boxer_call,
                            });
                        }
                    }
                }
            }
        }
    }

    chains
}

fn first_immediate(run: &[Instruction], register: Register) -> Option<usize> {
    run.iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == register
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(|instruction| instruction.immediate32() as usize)
}

fn state_len(image: &MainImage, chain: &Chain) -> Option<usize> {
    let window_at = body(image, chain.deferred)
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Lea
                && instruction.op0_register() == Register::RSI
                && instruction.memory_base() == Register::RDI
                && instruction.memory_index() == Register::None
        })?
        .memory_displacement64() as usize;

    let copied = first_immediate(
        &instructions(image, chain.boxer, SITE_DECODE),
        Register::EDX,
    )?;

    (copied == window_at).then_some(window_at)
}

fn count_before(run: &[Instruction]) -> Option<usize> {
    let at = run.iter().rposition(|instruction| {
        instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && matches!(instruction.op0_register(), Register::ECX | Register::RCX)
    })?;

    let setter = &run[at];

    match setter.mnemonic() {
        Mnemonic::Mov if setter.op1_kind() == OpKind::Immediate32 => {
            Some(setter.immediate32() as usize)
        }

        Mnemonic::Pop => {
            let push = run[..at].last()?;

            (push.mnemonic() == Mnemonic::Push && push.op0_kind() == OpKind::Immediate8to64)
                .then(|| push.immediate8to64() as usize)
        }

        _ => None,
    }
}

fn copied_len(run: &[Instruction]) -> Option<usize> {
    let at = run.iter().rposition(|instruction| {
        instruction.has_rep_prefix() && instruction.op0_kind() == OpKind::MemoryESRDI
    })?;

    Some(count_before(&run[..at])? * run[at].memory_size().size())
}

fn request_len(image: &MainImage, chain: &Chain) -> Option<usize> {
    let before_call: Vec<Instruction> = body(image, chain.queue)
        .into_iter()
        .take_while(|instruction| (instruction.ip() as usize) < chain.boxer_call)
        .collect();

    copied_len(&before_call)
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

fn written_gpr(instruction: &Instruction) -> Option<usize> {
    (instruction.op_count() > 0 && instruction.op0_kind() == OpKind::Register)
        .then(|| gpr(instruction.op0_register()))
        .flatten()
}

fn moves_stack(instruction: &Instruction) -> bool {
    matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Pop)
        || written_gpr(instruction) == gpr(Register::RSP)
}

#[derive(Default)]
struct Frame {
    pointers: Vec<(usize, i64)>,
    stores: Vec<i64>,
}

impl Frame {
    fn pointer(&self, register: Register) -> Option<i64> {
        if register == Register::RSP {
            return Some(0);
        }

        let held = gpr(register)?;

        self.pointers
            .iter()
            .find(|&&(pointer, _)| pointer == held)
            .map(|&(_, offset)| offset)
    }

    fn address(&self, instruction: &Instruction) -> Option<i64> {
        (instruction.memory_index() == Register::None)
            .then(|| self.pointer(instruction.memory_base()))
            .flatten()
            .map(|offset| offset + instruction.memory_displacement64() as i64)
    }

    fn forget(&mut self, register: Register) {
        if let Some(held) = gpr(register) {
            self.forget_gpr(held);
        }
    }

    fn forget_gpr(&mut self, held: usize) {
        self.pointers.retain(|&(pointer, _)| pointer != held);
    }

    fn hold(&mut self, held: usize, offset: i64) {
        self.forget_gpr(held);
        self.pointers.push((held, offset));
    }

    fn forget_caller_saved(&mut self) {
        for register in CALLER_SAVED {
            self.forget(register);
        }
    }
}

fn request_reads(run: &[Instruction]) -> Option<Vec<(Register, i64)>> {
    let framed = run.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Sub && instruction.op0_register() == Register::RSP
    })? + 1;

    let mut frame = Frame::default();
    let mut base = None;
    let mut reads = Vec::new();

    for instruction in &run[framed..] {
        if moves_stack(instruction) {
            break;
        }

        let memory_written = instruction.op_count() > 0 && instruction.op0_kind() == OpKind::Memory;
        let memory_read = instruction.op_count() > 1 && instruction.op1_kind() == OpKind::Memory;

        if instruction.has_rep_prefix() && instruction.op0_kind() == OpKind::MemoryESRDI {
            let destination = frame.pointer(Register::RDI);

            if base.is_none()
                && let Some(destination) = destination
            {
                let word = WORD as i64;

                let tag_stored_before = frame.stores.contains(&(destination - word));

                base = Some(if tag_stored_before {
                    destination - word
                } else {
                    destination
                });
            }

            for register in [Register::RDI, Register::RSI, Register::RCX] {
                frame.forget(register);
            }

            continue;
        }

        if memory_written && let Some(offset) = frame.address(instruction) {
            frame.stores.push(offset);
        }

        if let Some(start) = base
            && memory_read
            && matches!(instruction.mnemonic(), Mnemonic::Mov | Mnemonic::Movss)
            && let Some(offset) = frame.address(instruction)
        {
            reads.push((instruction.op0_register(), offset - start));
        }

        if instruction.mnemonic() == Mnemonic::Call {
            frame.forget_caller_saved();

            continue;
        }

        let Some(written) = written_gpr(instruction) else {
            continue;
        };

        let pointed = match instruction.mnemonic() {
            Mnemonic::Lea => frame.address(instruction),

            Mnemonic::Mov if instruction.op1_kind() == OpKind::Register => {
                frame.pointer(instruction.op1_register())
            }

            _ => None,
        };

        match pointed {
            Some(offset) => frame.hold(written, offset),
            None => frame.forget_gpr(written),
        }
    }

    base.map(|_| reads)
}

fn reads_request(reads: &[(Register, i64)]) -> bool {
    let read = |register: Register, offset: usize| reads.contains(&(register, offset as i64));
    let read_whole = |offset: usize| {
        reads
            .iter()
            .any(|&(register, at)| at == offset as i64 && register.is_gpr64())
    };

    COPIED_WORDS.clone().all(|word| read_whole(word * WORD))
        && read_whole(REQUEST_LEN)
        && read(Register::XMM0, POINT_AT)
        && read(Register::XMM1, POINT_AT + 4)
}

fn handle_layout(run: &[Instruction]) -> Option<HandleLayout> {
    let out = run
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RDI
        })?
        .op0_register();

    let stores: Vec<&Instruction> = run
        .iter()
        .filter(|instruction| {
            instruction.op_count() > 1
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == out
                && instruction.memory_index() == Register::None
        })
        .collect();

    let end = stores
        .iter()
        .map(|store| store.memory_displacement64() as usize + store.memory_size().size())
        .max()?;

    let tags: Vec<u64> = stores
        .iter()
        .filter(|store| store.memory_displacement64() == 0 && store.op1_kind() != OpKind::Register)
        .filter_map(|store| store.try_immediate(1).ok())
        .collect();

    let layout = if tags.contains(&SOME_TAG) {
        HandleLayout {
            presence: Presence::Tagged,
            at: stores
                .iter()
                .map(|store| store.memory_displacement64() as usize)
                .filter(|&offset| offset > 0)
                .min()?,
        }
    } else {
        HandleLayout {
            presence: Presence::Niche,
            at: 0,
        }
    };

    let fits = layout.at % WORD == 0 && end - layout.at == HANDLE_LEN && end <= RESULT_WORDS * WORD;

    fits.then_some(layout)
}

fn id_pair_call(image: &MainImage, site: usize) -> Option<usize> {
    let mut low = None;
    let mut high = None;

    for instruction in instructions(image, site, LOOKUP_DECODE) {
        if instruction.mnemonic() == Mnemonic::Call {
            let pair = low.zip(high).is_some_and(
                |((low_base, low_at), (high_base, high_at)): ((Register, u64), (Register, u64))| {
                    low_base == high_base && high_at == low_at + 4
                },
            );

            if pair && let Some(slot) = slot_call(&instruction) {
                return read_usize(image, slot);
            }

            low = None;
            high = None;

            continue;
        }

        let loads_half = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && !matches!(instruction.memory_base(), Register::RIP | Register::RSP);
        let half = (
            instruction.memory_base(),
            instruction.memory_displacement64(),
        );

        match instruction.op0_register() {
            Register::ESI if loads_half => low = Some(half),
            Register::EDX if loads_half => high = Some(half),
            _ => {}
        }
    }

    None
}

fn workspace_of(image: &MainImage) -> Option<usize> {
    let locations = locations_naming(image, WINDOW_WORKSPACES);

    let found = unique(
        image
            .lea_references(&locations)
            .into_iter()
            .filter_map(|site| id_pair_call(image, site))
            .collect(),
    );

    match found[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn point_load(run: &[Instruction]) -> Option<usize> {
    let argument = run.iter().rev().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Lea
            && instruction.op0_register() == Register::RSI
            && instruction.memory_base() == Register::RSP
    })?;
    let at = run
        .iter()
        .position(|instruction| instruction.ip() == argument.ip())?;

    let spill = run[..at].iter().rev().find(|instruction| {
        instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RSP
            && instruction.memory_displacement64() == argument.memory_displacement64()
    })?;

    if spill.mnemonic() != Mnemonic::Movsd || !spill.op1_register().is_xmm() {
        return None;
    }

    let held = spill.op1_register();
    let spill_at = run
        .iter()
        .position(|instruction| instruction.ip() == spill.ip())?;

    let load = run[..spill_at]
        .iter()
        .rev()
        .find(|instruction| instruction.op0_register() == held)?;

    let loads_point = matches!(
        load.mnemonic(),
        Mnemonic::Movsd | Mnemonic::Movups | Mnemonic::Movq
    ) && load.op1_kind() == OpKind::Memory
        && load.memory_index() == Register::None
        && !matches!(load.memory_base(), Register::RSP | Register::RIP);

    loads_point.then(|| load.memory_displacement64() as usize)
}

fn agreed(offsets: impl IntoIterator<Item = usize>) -> Option<usize> {
    let mut counts: Vec<(usize, usize)> = Vec::new();

    for offset in offsets {
        match counts.iter_mut().find(|(seen, _)| *seen == offset) {
            Some((_, count)) => *count += 1,
            None => counts.push((offset, 1)),
        }
    }

    counts.sort_by_key(|&(_, count)| std::cmp::Reverse(count));

    match counts.as_slice() {
        [(offset, count)] if *count >= QUORUM => Some(*offset),

        [(offset, count), (_, runner_up), ..] if *count >= QUORUM && *count > 2 * runner_up => {
            Some(*offset)
        }

        _ => None,
    }
}

fn floats_read(body: &[Instruction], base: Register) -> Vec<u64> {
    let mut read: Vec<u64> = body
        .iter()
        .filter(|instruction| {
            instruction.op_count() == 2
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_base() == base
                && instruction.memory_index() == Register::None
                && instruction.memory_size().size() == size_of::<f32>()
        })
        .map(Instruction::memory_displacement64)
        .collect();

    read.sort_unstable();
    read.dedup();

    read
}

fn tells_a_point_inside_bounds(body: &[Instruction]) -> bool {
    floats_read(body, Register::RDI) == BOUNDS_FIELDS
        && floats_read(body, Register::RSI) == POINT_FIELDS
        && !body
            .iter()
            .any(|instruction| instruction.mnemonic() == Mnemonic::Call)
}

fn bounds_checks(image: &MainImage) -> Vec<usize> {
    let widths: Vec<usize> = WIDTH_ADDED
        .iter()
        .filter_map(|added| added.parse::<Pattern>().ok())
        .flat_map(|added| image.find_all(&added))
        .collect();

    image
        .functions_holding(&widths)
        .into_iter()
        .filter(|function| function.len() <= CONTAINS_LONGEST)
        .filter(|function| {
            image
                .code(function.start, function.len())
                .is_some_and(|code| tells_a_point_inside_bounds(&decode(code, function.start)))
        })
        .map(|function| function.start)
        .collect()
}

fn mouse_position_offset(image: &MainImage) -> Option<usize> {
    let slots: Vec<usize> = bounds_checks(image)
        .into_iter()
        .flat_map(|contains| image.words_within(contains..contains + 1))
        .collect();

    agreed(
        image
            .call_references(&slots)
            .into_iter()
            .filter_map(|site| point_load(&synced_before(image, site, CONTAINS_REACH)?)),
    )
}

fn queue_chain(image: &MainImage) -> Option<Chain> {
    let mut chains: Vec<Chain> = unique(profile_openers(image))
        .into_iter()
        .flat_map(|opener| chains_to(image, opener))
        .collect();

    chains.sort_unstable();
    chains.dedup();

    match chains[..] {
        [only] => Some(only),
        _ => None,
    }
}

fn resolve(image: &MainImage) -> Option<Popout> {
    let chain = queue_chain(image).part("chain")?;

    let state = state_len(image, &chain).part("state")?;
    let request = request_len(image, &chain).part("request")?;
    let reads = request_reads(&body(image, chain.closure)).part("reads")?;

    let laid_out =
        request == REQUEST_LEN && state == REQUEST_LEN + HANDLE_LEN && reads_request(&reads);

    if !laid_out {
        return None;
    }

    let workspace_of = workspace_of(image).part("workspace of")?;

    Some(Popout {
        queue: chain.queue,
        workspace_of,
        handle: handle_layout(&body(image, workspace_of))?,
        window_id_at: window_id_offset(image, chain.boxer)?,
        mouse_at: mouse_position_offset(image).part("the mouse position"),
    })
}

pub fn prepare(image: &MainImage) -> bool {
    POPOUT.get_or_init(|| resolve(image)).is_some()
}

pub fn available() -> bool {
    matches!(POPOUT.get(), Some(Some(_)))
}

fn optional(id: Option<u64>) -> [usize; 2] {
    match id {
        Some(id) => [1, id as usize],
        None => [0, 0],
    }
}

pub fn request(user: u64, place: Place, x: f32, y: f32) -> [usize; REQUEST_WORDS] {
    let point = (x.to_bits() as usize) | ((y.to_bits() as usize) << 32);
    let [guild_tag, guild] = optional(place.guild);
    let [channel_tag, channel] = optional(place.channel);
    let [message_tag, message] = optional(place.message);

    [
        guild_tag,
        guild,
        channel_tag,
        channel,
        message_tag,
        message,
        SOURCES.as_ptr() as usize,
        SOURCES.len(),
        user as usize,
        point,
        0,
        0,
        0,
    ]
}

fn mouse_position(window: *mut c_void, popout: &Popout) -> (f32, f32) {
    let Some(at) = popout.mouse_at else {
        return (0.0, 0.0);
    };

    unsafe {
        let point = window.cast::<u8>().add(at).cast::<f32>();

        (point.read_unaligned(), point.add(1).read_unaligned())
    }
}

pub fn open(window: *mut c_void, app: *mut c_void, user: u64, place: Place) -> bool {
    let Some(Some(popout)) = POPOUT.get() else {
        return false;
    };

    let (low, high) = unsafe {
        let id = window.cast::<u8>().add(popout.window_id_at).cast::<u32>();

        (id.read_unaligned(), id.add(1).read_unaligned())
    };

    let mut workspace = [0_usize; RESULT_WORDS];

    function::<WorkspaceFn>(popout.workspace_of)(workspace.as_mut_ptr(), low, high, app);

    let present = match popout.handle.presence {
        Presence::Tagged => workspace[0] == SOME_TAG as usize,
        Presence::Niche => workspace[0] != 0,
    };

    if !present {
        return false;
    }

    let (x, y) = mouse_position(window, popout);

    let request = request(user, place, x, y);
    let handle = workspace[popout.handle.at / WORD..].as_ptr();

    function::<QueueFn>(popout.queue)(handle, window, app, request.as_ptr());

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    const CLOSURE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec f8 01 00 00 49 89 f6 48 8b 37 4c 8b 2e \
                48 c7 06 02 00 00 00 49 83 fd 02 0f 84 4b 01 00 00 49 89 cf 48 89 fb 48 83 c6 \
                08 48 8d 7c 24 68 4c 89 6f f8 b9 0d 00 00 00 f3 48 a5 4c 8d a4 24 d0 00 00 00 \
                4c 89 e7 4c 89 f6 ff 52 18 66 41 0f 6f 04 24 66 0f 74 05 f3 8d f1 f1 66 0f d7 \
                c0 3d ff ff 00 00 0f 85 0f 01 00 00 4c 89 74 24 30 48 89 5c 24 08 48 8b 73 08 \
                4c 8d 64 24 40 4c 89 e7 ff 15 78 0f 69 0a 4d 89 7c 24 f8 48 8d b4 24 b0 00 00 \
                00 48 8b 46 18 48 89 44 24 28 48 8b 5e f0 4c 8b 76 b8 4c 8b 7e c0 48 8b 46 c8 \
                48 89 44 24 10 4c 8b 66 d0 48 8b 6e d8 48 8b 46 e0 48 89 44 24 20 48 8b 46 e8 \
                48 89 44 24 18 f3 0f 10 46 f8 f3 0f 10 4e fc 48 8d bc 24 10 01 00 00 ff 15 9b \
                59 7c 0a";
    const WORKSPACE_OF: &str = "53 48 83 ec 20 48 89 fb 89 f7 89 d6 48 89 ca ff 15 1a e2 d5 09 48 85 c0 74 4d \
                48 89 44 24 08 48 8b 48 10 48 ba ff ff ff ff ff ff ff 7f 48 39 d1 73 75 48 8d \
                51 01 48 89 50 10 8b 50 18 85 d2 74 2f 8b 78 1c 48 8b 70 20 48 83 fe ff 74 0e \
                f0 48 ff 46 08 7e 5f 48 8b 48 10 48 ff c9 0f 10 40 28 0f 29 44 24 10 eb 09 48 \
                c7 03 00 00 00 00 eb 2e 48 89 48 10 89 53 08 89 7b 0c 48 89 73 10 0f 28 44 24 \
                10 0f 11 43 18 48 c7 03 01 00 00 00 48 ff 08 75 0b 48 8d 7c 24 08 ff 15 e1 bf \
                d5 09 48 89 d8 48 83 c4 20 5b c3";

    fn closure_reads(hex: &str) -> Option<Vec<(Register, i64)>> {
        request_reads(&decode(&bytes(hex), 0xf70_b638))
    }

    #[test]
    fn the_open_closure_reads_the_request_where_it_is_filled() {
        let reads = closure_reads(CLOSURE).unwrap();

        assert!(reads_request(&reads));
        assert!(reads.contains(&(Register::XMM0, 0x48)));
        assert!(reads.contains(&(Register::RBX, 0x40)));
    }

    #[test]
    fn a_point_read_elsewhere_is_refused() {
        let moved = CLOSURE.replace("f3 0f 10 46 f8", "f3 0f 10 46 f0");

        assert!(!reads_request(&closure_reads(&moved).unwrap()));
    }

    #[test]
    fn the_workspace_lookup_tags_its_handle() {
        let run = until_return(decode(&bytes(WORKSPACE_OF), 0x1019_aa79));

        assert_eq!(
            handle_layout(&run),
            Some(HandleLayout {
                presence: Presence::Tagged,
                at: WORD,
            })
        );
    }

    #[test]
    fn the_queued_request_length_comes_from_its_copy() {
        let quadwords = decode(
            &bytes("b9 0d 00 00 00 48 89 d7 4c 89 fe f3 48 a5 4c 89 f7"),
            0x1000,
        );
        let bytewise = decode(&bytes("6a 68 59 48 89 d7 4c 89 fe f3 a4 4c 89 f7"), 0x1000);

        assert_eq!(copied_len(&quadwords), Some(REQUEST_LEN));
        assert_eq!(copied_len(&bytewise), Some(REQUEST_LEN));
    }

    #[test]
    fn the_patterns_parse() {
        for added in WIDTH_ADDED {
            assert!(added.parse::<Pattern>().is_ok());
        }
    }

    #[test]
    fn a_bounds_check_is_known_by_what_it_reads_however_it_compares() {
        let compared_as_integers = bytes(
            "8b 16 8b 0f 89 d0 c1 f8 1f d1 e8 31 d0 89 ca c1 fa 1f d1 ea 31 ca 39 d0 7c 36 66 \
             0f 6e c1 f3 0f 58 47 08 66 0f 7e c1 89 ca c1 fa 1f d1 ea 31 ca 39 d0 7d 1c 8b 56 \
             04 8b 4f 04 89 d0 c1 f8 1f d1 e8 31 d0 89 ca c1 fa 1f d1 ea 31 ca 39 d0 7d 03 31 \
             c0 c3 66 0f 6e c1 f3 0f 58 47 0c 66 0f 7e c1 89 ca c1 fa 1f d1 ea 31 ca 39 d0 0f \
             9c c0 c3",
        );
        let compared_as_floats = bytes(
            "f3 0f 10 06 f3 0f 10 0f 0f 2e c1 7a 4b 0f 2e c8 0f 87 bf 00 00 00 f3 0f 58 4f 08 \
             0f 2e c1 7a 62 0f 2e c8 0f 86 ac 00 00 00 f3 0f 10 46 04 f3 0f 10 4f 04 0f 2e c1 \
             7a 71 0f 2e c8 0f 87 94 00 00 00 f3 0f 58 4f 0c 0f 2e c8 0f 97 c0 0f 2e c1 0f 8a \
             85 00 00 00 24 01 c3 0f 28 d0 0f 14 d1 0f 28 da 66 0f 72 e3 1f 66 0f 72 d3 01 66 \
             0f ef da 66 0f 70 d3 55 66 0f 66 d3 66 0f 7e d0 a8 01 74 96 eb 53 0f 14 c1 0f 28 \
             c8 66 0f 72 e1 1f 66 0f 72 d1 01 66 0f ef c8 66 0f 70 c1 55 66 0f 66 c1 66 0f 7e \
             c0 a8 01 75 82 eb 2c 0f 28 d0 0f 14 d1 0f 28 da 66 0f 72 e3 1f 66 0f 72 d3 01 66 \
             0f ef da 66 0f 70 d3 55 66 0f 66 d3 66 0f 7e d0 a8 01 0f 84 6c ff ff ff 31 c0 24 \
             01 c3 0f 14 c1 0f 28 c8 66 0f 72 e1 1f 66 0f 72 d1 01 66 0f ef c8 66 0f 70 c1 55 \
             66 0f 66 c1 66 0f 7e c0 24 01 c3",
        );
        let right_and_bottom = bytes("f3 0f 10 07 f3 0f 10 4f 04 f3 0f 58 47 08 f3 0f 58 4f 0c c3");

        assert!(tells_a_point_inside_bounds(&decode(
            &compared_as_integers,
            0x1000
        )));
        assert!(tells_a_point_inside_bounds(&decode(
            &compared_as_floats,
            0x1000
        )));
        assert!(!tells_a_point_inside_bounds(&decode(
            &right_and_bottom,
            0x1000
        )));
    }

    #[test]
    fn a_hover_check_loads_the_window_s_mouse_position() {
        let run = decode(
            &bytes(
                "4d 89 ce 48 83 c1 08 f2 41 0f 10 87 68 40 00 00 f2 0f 11 44 24 08 48 8d 74 24 08 \
                 48 89 cf",
            ),
            0x129f_679d,
        );

        assert_eq!(point_load(&run), Some(0x4068));
    }

    #[test]
    fn a_point_built_on_the_stack_is_not_a_load() {
        let run = decode(
            &bytes("f3 0f 11 44 24 08 f3 0f 11 4c 24 0c 48 8d 74 24 08 48 89 cf"),
            0x1000,
        );

        assert_eq!(point_load(&run), None);
    }

    #[test]
    fn the_offset_most_hover_checks_load_wins_only_clearly() {
        assert_eq!(agreed([0x4068, 0xac, 0x4068, 0x4068, 0x154]), Some(0x4068));
        assert_eq!(agreed([0x4068, 0x4068]), None);
        assert_eq!(agreed([0x4068, 0x4068, 0x4068, 0xac, 0xac]), None);
    }

    #[test]
    fn a_request_carries_the_user_and_the_point_with_nothing_else() {
        let request = request(1078, Place::default(), 392.0, 936.0);

        assert_eq!(request.len() * size_of::<usize>(), 0x68);
        assert_eq!(request[..6], [0; 6]);
        assert_eq!(request[7], 1);
        assert_eq!(request[8], 1078);
        assert_eq!(request[9], 0x446a_0000_43c4_0000);
        assert_eq!(request[10..], [0; 3]);
    }

    #[test]
    fn a_request_names_the_place_as_options() {
        let place = Place {
            guild: Some(70),
            channel: Some(50),
            message: Some(9),
        };

        let in_a_server = request(1078, place, 0.0, 0.0);

        assert_eq!(in_a_server[..6], [1, 70, 1, 50, 1, 9]);

        let in_a_dm = request(
            1078,
            Place {
                guild: None,
                ..place
            },
            0.0,
            0.0,
        );

        assert_eq!(in_a_dm[..6], [0, 0, 1, 50, 1, 9]);
    }
}
