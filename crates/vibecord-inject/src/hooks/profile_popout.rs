use std::{ffi::c_void, sync::OnceLock};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::decode,
    download_trust::locations_naming,
    platform_icons::{function, read_usize, synced_before, until_return},
    text_field::slot_call,
};
use crate::{image::MainImage, scan::Pattern};

const WINDOW_WORKSPACES: &[u8] = b"workspace/src/window_workspaces.rs";
const VOICE_SOURCE: &[u8] = b"voice user";
const CONTAINS: &str = "8b 16 8b 0f 89 d0 c1 f8 1f d1 e8 31 d0 89 ca c1 fa 1f d1 ea 31 ca 39 d0 7c ? \
     66 0f 6e c1 f3 0f 58 47 08";
const CONTAINS_REACH: usize = 0x30;
const QUORUM: usize = 3;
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
    mouse_at: Option<usize>,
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

fn mouse_position_offset(image: &MainImage) -> Option<usize> {
    let pattern = CONTAINS.parse::<Pattern>().ok()?;

    let [contains] = image.find_all(&pattern)[..] else {
        return None;
    };

    let slots = image.words_within(contains..contains + 1);

    agreed(
        image
            .call_references(&slots)
            .into_iter()
            .filter_map(|site| point_load(&synced_before(image, site, CONTAINS_REACH)?)),
    )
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
        mouse_at: mouse_position_offset(image),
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

    let mut workspace = [0_usize; WORKSPACE_WORDS];

    function::<WorkspaceFn>(popout.workspace_of)(workspace.as_mut_ptr(), low, high, app);

    if workspace[0] == 0 {
        return false;
    }

    let (x, y) = mouse_position(window, popout);

    let request = request(user, place, x, y);

    function::<QueueFn>(popout.queue)(workspace.as_ptr(), window, app, request.as_ptr());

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

    #[test]
    fn the_patterns_parse() {
        assert!(QUEUE_TAIL.parse::<Pattern>().is_ok());
        assert!(CONTAINS.parse::<Pattern>().is_ok());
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
