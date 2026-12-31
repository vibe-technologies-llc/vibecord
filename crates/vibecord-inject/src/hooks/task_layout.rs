#[cfg(not(windows))]
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::asm::WORD;
#[cfg(not(windows))]
use super::asm::{general_register, offset_from, slot_call_target};
#[cfg(not(windows))]
use crate::{image::Located, parts::Part};
use crate::{image::MainImage, scan::Pattern};

#[cfg(not(windows))]
const TAKE_A_TASK: &str =
    "83 3f 01 0f 85 ? ? ? ? ? 8b ? 08 ? 8b ? 10 48 c7 47 08 00 00 00 00 ? 85 ? 0f 84";
#[cfg(not(windows))]
const MESSAGE_TASK: usize = 8;
#[cfg(not(windows))]
const NANOSECONDS_WIDTH: usize = 4;

// `Task::poll` is the one source-level anchor that async-task keeps in every
// optimized Phoenix build: its `expect` records this exact source position.
// From that wrapper we can reach the header code and verify the layout below.
// Do not loosen these checks: a mismatch must leave the main-thread hook off.
#[cfg(any(windows, test))]
const WINDOWS_TASK_SOURCE: &[u8] = b"async-task-4.8.0/src/task.rs";
#[cfg(any(windows, test))]
const WINDOWS_TASK_POLL_LINE: u32 = 463;
#[cfg(any(windows, test))]
const WINDOWS_TASK_POLL_COLUMN: u32 = 45;
#[cfg(any(windows, test))]
const WINDOWS_TASK_POLL: &str =
    "48 83 ec ? 48 8b 09 e8 ? ? ? ? 84 c0 74 ? 3c 02 0f 94 c0 48 83 c4 ? c3";
#[cfg(any(windows, test))]
const WINDOWS_HEADER: &str =
    "55 56 57 48 83 ec ? 48 8d 6c 24 ? 48 c7 45 ? fe ff ff ff 48 89 ce 48 8b 49 08";
#[cfg(any(windows, test))]
const WINDOWS_STATE: &str = "f0 48 0f b1 56 08";
#[cfg(any(windows, test))]
const WINDOWS_VTABLE: &str = "48 8b 0e 48 89 f2 e8";
#[cfg(any(windows, test))]
const WINDOWS_LAYOUT: TaskLayout = TaskLayout {
    // async-task 4.8.0's verified Header layout in this build:
    // vtable, state, awaiter (two words), propagate_panic, then RunnableMeta.
    // HeaderWithMetadata is repr(C), and RunnableMeta starts with Location.
    state: 1,
    vtable: 0,
    location: 5,
    // TaskVTable::run is its fifth word in async-task 4.8.0.
    run: 4,
};

pub const TASK_WORDS: usize = 16;
pub const VTABLE_WORDS: usize = 8;
pub const COMPLETED: usize = 1 << 2;
pub const CLOSED: usize = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskLayout {
    pub state: usize,
    pub vtable: usize,
    pub location: usize,
    pub run: usize,
}

#[cfg(not(windows))]
struct Load {
    into: Register,
    width: usize,
    offset: usize,
}

#[cfg(not(windows))]
struct Forwarder {
    vtable: usize,
    entry: usize,
}

impl TaskLayout {
    pub fn resolve(image: &MainImage) -> Option<Self> {
        #[cfg(windows)]
        {
            windows_layout(image)
        }

        #[cfg(not(windows))]
        {
            linux_layout(image)
        }
    }
}

#[cfg(not(windows))]
fn linux_layout(image: &MainImage) -> Option<TaskLayout> {
    let runner = TAKE_A_TASK.parse::<Pattern>().ok()?;
    let site = match image.locate(&runner) {
        Located::At(site) => Some(site),
        _ => None,
    }
    .part("the task runner")?;
    let code = image.function_code(site)?;

    let task = code.iter().find_map(|instruction| {
        load(instruction, Register::RDI)
            .filter(|load| load.offset == MESSAGE_TASK)
            .map(|load| load.into)
    })?;
    let (run_at, forwarder) = run_call(image, &code, task).part("the call that runs a task")?;

    let location = location_in(&code[..run_at], task).part("a task's location")?;
    let state = code
        .iter()
        .filter_map(|call| slot_call_target(image, call))
        .find_map(|target| state_dropped_by(&image.function_code(target)?, forwarder.vtable))
        .part("a task's state")?;

    TaskLayout {
        state: state.word_within(TASK_WORDS)?,
        vtable: forwarder.vtable.word_within(TASK_WORDS)?,
        location: location.word_within(TASK_WORDS)?,
        run: forwarder.entry.word_within(VTABLE_WORDS)?,
    }
    .with_fields_apart()
}

impl TaskLayout {
    #[cfg(not(windows))]
    fn with_fields_apart(self) -> Option<Self> {
        (self.state != self.vtable && self.state != self.location && self.vtable != self.location)
            .then_some(self)
    }
}

#[cfg(any(windows, test))]
fn source_position(image: &MainImage, location: usize) -> Option<(u32, u32)> {
    let position = crate::hooks::asm::read_word(image, location + 2 * WORD)?;

    Some((position as u32, (position >> 32) as u32))
}

#[cfg(any(windows, test))]
fn locations_naming(image: &MainImage, source: &[u8]) -> Vec<usize> {
    const LOCATION_REACH: usize = 0x100;

    image
        .find_data(source)
        .into_iter()
        .flat_map(|found| {
            let end = found + source.len();

            image
                .words_within(found.saturating_sub(LOCATION_REACH)..found + 1)
                .into_iter()
                .filter(move |&location| {
                    let start = crate::hooks::asm::read_word(image, location);
                    let len = crate::hooks::asm::read_word(image, location + WORD);

                    start
                        .zip(len)
                        .is_some_and(|(start, len)| start + len == end)
                })
        })
        .collect()
}

#[cfg(any(windows, test))]
fn windows_header(image: &MainImage, entry: usize) -> bool {
    let Ok(header) = WINDOWS_HEADER.parse::<Pattern>() else {
        return false;
    };
    let Ok(state) = WINDOWS_STATE.parse::<Pattern>() else {
        return false;
    };
    let Ok(vtable) = WINDOWS_VTABLE.parse::<Pattern>() else {
        return false;
    };
    let Some(function) = image.function_at(entry) else {
        return false;
    };
    let Some(code) = image.code(function.start, function.len()) else {
        return false;
    };

    function.start == entry
        && header.matches(code)
        && state.find_all(code).len() == 1
        && vtable.find_all(code).len() == 1
}

#[cfg(any(windows, test))]
fn windows_layout(image: &MainImage) -> Option<TaskLayout> {
    use super::asm::direct_call_target;

    let poll = WINDOWS_TASK_POLL.parse::<Pattern>().ok()?;
    let mut headers = Vec::new();

    for location in locations_naming(image, WINDOWS_TASK_SOURCE) {
        if source_position(image, location)
            != Some((WINDOWS_TASK_POLL_LINE, WINDOWS_TASK_POLL_COLUMN))
        {
            continue;
        }

        for site in image.lea_references(&[location]) {
            let Some(function) = image.function_at(site) else {
                continue;
            };
            let Some(code) = image.code(function.start, poll.len()) else {
                continue;
            };

            if !poll.matches(code) {
                continue;
            }

            let Some(target) = image
                .function_code(function.start)
                .and_then(|code| code.iter().find_map(direct_call_target))
            else {
                continue;
            };

            if windows_header(image, target) {
                headers.push(target);
            }
        }
    }

    headers.sort_unstable();
    headers.dedup();

    match headers[..] {
        [_] => Some(WINDOWS_LAYOUT),
        _ => None,
    }
}

#[cfg(not(windows))]
trait WordOffset {
    fn word_within(self, words: usize) -> Option<usize>;
}

#[cfg(not(windows))]
impl WordOffset for usize {
    fn word_within(self, words: usize) -> Option<usize> {
        (self.is_multiple_of(WORD) && self / WORD < words).then_some(self / WORD)
    }
}

#[cfg(not(windows))]
fn load(instruction: &Instruction, base: Register) -> Option<Load> {
    if instruction.mnemonic() != Mnemonic::Mov
        || instruction.op0_kind() != OpKind::Register
        || instruction.op1_kind() != OpKind::Memory
    {
        return None;
    }

    let (into, width) = general_register(instruction.op0_register())?;

    Some(Load {
        into,
        width,
        offset: offset_from(instruction, base)?,
    })
}

#[cfg(not(windows))]
fn passes_first(instruction: &Instruction, register: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RDI
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == register
}

#[cfg(not(windows))]
fn run_call(image: &MainImage, code: &[Instruction], task: Register) -> Option<(usize, Forwarder)> {
    code.windows(2).enumerate().find_map(|(at, pair)| {
        let target = passes_first(&pair[0], task)
            .then(|| slot_call_target(image, &pair[1]))
            .flatten()?;

        Some((at, forwarder(&image.function_code(target)?)?))
    })
}

#[cfg(not(windows))]
fn forwarder(code: &[Instruction]) -> Option<Forwarder> {
    let [fetch, jump, ..] = code else {
        return None;
    };
    let fetched = load(fetch, Register::RDI)?;

    (jump.mnemonic() == Mnemonic::Jmp && jump.op0_kind() == OpKind::Memory)
        .then(|| offset_from(jump, fetched.into))
        .flatten()
        .map(|entry| Forwarder {
            vtable: fetched.offset,
            entry,
        })
}

#[cfg(not(windows))]
fn location_in(before_run: &[Instruction], task: Register) -> Option<usize> {
    let loads: Vec<Load> = before_run
        .iter()
        .filter_map(|instruction| load(instruction, task))
        .collect();

    let nanoseconds = loads
        .iter()
        .find(|load| load.width == NANOSECONDS_WIDTH)?
        .offset;
    let seconds = nanoseconds.checked_sub(WORD)?;

    let mut words = loads
        .iter()
        .filter(|load| load.width == WORD && load.offset != seconds);

    let location = words.next()?.offset;

    (loads.len() == 3 && words.next().is_none()).then_some(location)
}

#[cfg(not(windows))]
fn state_dropped_by(code: &[Instruction], vtable: usize) -> Option<usize> {
    let task = code
        .iter()
        .find_map(|instruction| load(instruction, Register::RDI))
        .filter(|load| load.offset == 0)?
        .into;

    let tested_at = code.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Test
            && instruction.op1_kind() == OpKind::Immediate8
            && usize::from(instruction.immediate8()) == COMPLETED | CLOSED
    })?;
    let (tested, _) = general_register(code[tested_at].op0_register())?;

    let state = code[..tested_at]
        .iter()
        .rev()
        .find_map(|instruction| load(instruction, task).filter(|load| load.into == tested))?
        .offset;
    let uses_the_vtable = code[tested_at..]
        .iter()
        .any(|instruction| load(instruction, task).is_some_and(|load| load.offset == vtable));

    uses_the_vtable.then_some(state)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    #[cfg(not(windows))]
    const SEGMENT: usize = 0x200;
    #[cfg(not(windows))]
    const RUN_AT: usize = 0x100;
    #[cfg(not(windows))]
    const DROP_AT: usize = 0x140;
    #[cfg(not(windows))]
    const RUN_SLOT: usize = SEGMENT + 0x10;
    #[cfg(not(windows))]
    const DROP_SLOT: usize = SEGMENT + 0x18;

    #[cfg(not(windows))]
    struct Build {
        metadata: u8,
        run: &'static [u8],
        drop: &'static [u8],
    }

    #[cfg(not(windows))]
    const VTABLE_AFTER_STATE: Build = Build {
        metadata: 0x20,
        run: &[0x48, 0x8b, 0x47, 0x18, 0xff, 0x60, 0x28],
        drop: &[
            0x53, 0x48, 0x83, 0xec, 0x10, 0x48, 0x8b, 0x1f, 0x48, 0x8b, 0x43, 0x10, 0xa8, 0x0c,
            0x48, 0x8b, 0x43, 0x18, 0x48, 0x89, 0xdf, 0xff, 0x50, 0x08, 0xc3,
        ],
    };
    #[cfg(not(windows))]
    const VTABLE_FIRST: Build = Build {
        metadata: 0x28,
        run: &[0x48, 0x8b, 0x07, 0xff, 0x60, 0x20],
        drop: &[
            0x53, 0x48, 0x83, 0xec, 0x10, 0x48, 0x8b, 0x1f, 0x48, 0x8b, 0x43, 0x08, 0xa8, 0x0c,
            0x48, 0x8b, 0x03, 0x48, 0x89, 0xdf, 0xff, 0x50, 0x10, 0xc3,
        ],
    };

    #[cfg(not(windows))]
    fn call_through(code: &mut Vec<u8>, slot: usize) {
        let next = code.len() + 6;

        code.extend([0xff, 0x15]);
        code.extend(((slot - next) as i32).to_le_bytes());
    }

    #[cfg(not(windows))]
    fn runner(metadata: u8) -> Vec<u8> {
        let mut code = vec![
            0x83, 0x3f, 0x01, 0x0f, 0x85, 0x40, 0x00, 0x00, 0x00, 0x4c, 0x8b, 0x77, 0x08, 0x4c,
            0x8b, 0x7f, 0x10, 0x48, 0xc7, 0x47, 0x08, 0x00, 0x00, 0x00, 0x00, 0x4d, 0x85, 0xf6,
            0x0f, 0x84, 0x20, 0x00, 0x00, 0x00,
        ];

        code.extend([0x49, 0x8b, 0x56, metadata]);
        code.extend([0x49, 0x8b, 0x7e, metadata + 8]);
        code.extend([0x41, 0x8b, 0x76, metadata + 16]);
        code.extend([0x4c, 0x89, 0xf7]);
        call_through(&mut code, RUN_SLOT);
        code.extend([0x48, 0x8d, 0x7c, 0x24, 0x08]);
        call_through(&mut code, DROP_SLOT);
        code.push(0xc3);

        code
    }

    #[cfg(not(windows))]
    fn resolve(build: &Build) -> Option<TaskLayout> {
        let mut memory = vec![0xcc_u8; SEGMENT * 2];

        let code = memory.as_ptr() as usize;
        let data = code + SEGMENT;
        let runner = runner(build.metadata);

        let pieces: [(usize, &[u8]); 5] = [
            (0, &runner),
            (RUN_AT, build.run),
            (DROP_AT, build.drop),
            (RUN_SLOT, &(code + RUN_AT).to_le_bytes()),
            (DROP_SLOT, &(code + DROP_AT).to_le_bytes()),
        ];

        for (at, bytes) in pieces {
            memory[at..at + bytes.len()].copy_from_slice(bytes);
        }

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + SEGMENT,
        );
        let functions = vec![
            code..code + runner.len(),
            code + RUN_AT..code + RUN_AT + build.run.len(),
            code + DROP_AT..code + DROP_AT + build.drop.len(),
        ];

        let image = MainImage::from_maps(PathBuf::from(PATH), &maps)
            .unwrap()
            .with_functions(functions);

        TaskLayout::resolve(&image)
    }

    fn put(memory: &mut [u8], at: usize, bytes: impl AsRef<[u8]>) {
        let bytes = bytes.as_ref();

        memory[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn windows_resolve(mut header: Vec<u8>) -> Option<TaskLayout> {
        const WINDOWS_SEGMENT: usize = 0x400;
        const WRAPPER_AT: usize = 0;
        const HEADER_AT: usize = 0x100;

        let mut memory = vec![0xcc_u8; WINDOWS_SEGMENT * 2];
        let code = memory.as_ptr() as usize;
        let data = code + WINDOWS_SEGMENT;
        let source_at = WINDOWS_SEGMENT;
        let location_at = (source_at + WINDOWS_TASK_SOURCE.len()).next_multiple_of(WORD);

        put(&mut memory, source_at, WINDOWS_TASK_SOURCE);
        put(&mut memory, location_at, (data as usize).to_le_bytes());
        put(
            &mut memory,
            location_at + WORD,
            WINDOWS_TASK_SOURCE.len().to_le_bytes(),
        );
        put(
            &mut memory,
            location_at + 2 * WORD,
            ((WINDOWS_TASK_POLL_LINE as usize) | ((WINDOWS_TASK_POLL_COLUMN as usize) << 32))
                .to_le_bytes(),
        );

        let mut wrapper = vec![
            0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x09, 0xe8, 0, 0, 0, 0, 0x84, 0xc0, 0x74, 0x0c,
            0x3c, 0x02, 0x0f, 0x94, 0xc0, 0x48, 0x83, 0xc4, 0x28, 0xc3, 0x48, 0x8d, 0x0d, 0, 0, 0,
            0, 0xc3,
        ];
        let call_next = code + WRAPPER_AT + 12;
        wrapper[8..12].copy_from_slice(
            ((code + HEADER_AT - call_next) as i32)
                .to_le_bytes()
                .as_ref(),
        );
        let lea_next = code + WRAPPER_AT + 33;
        wrapper[29..33].copy_from_slice(
            ((code + location_at - lea_next) as i32)
                .to_le_bytes()
                .as_ref(),
        );

        // Keep the source anchor's direct call first, exactly as the release
        // wrapper does.  The remainder checks the state and vtable offsets.
        header.extend([0xc3]);
        put(&mut memory, WRAPPER_AT, wrapper.as_slice());
        put(&mut memory, HEADER_AT, header.as_slice());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + WINDOWS_SEGMENT,
        );
        let image = MainImage::from_maps(PathBuf::from(PATH), &maps)
            .unwrap()
            .with_functions(vec![
                code + WRAPPER_AT..code + WRAPPER_AT + wrapper.len(),
                code + HEADER_AT..code + HEADER_AT + header.len(),
            ]);

        windows_layout(&image)
    }

    fn verified_windows_header() -> Vec<u8> {
        [
            &[
                0x55, 0x56, 0x57, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x6c, 0x24, 0x30, 0x48, 0xc7,
                0x45, 0xf8, 0xfe, 0xff, 0xff, 0xff, 0x48, 0x89, 0xce, 0x48, 0x8b, 0x49, 0x08,
            ][..],
            &[0xf0, 0x48, 0x0f, 0xb1, 0x56, 0x08][..],
            &[0x48, 0x8b, 0x0e, 0x48, 0x89, 0xf2, 0xe8, 0, 0, 0, 0][..],
        ]
        .concat()
    }

    #[cfg(not(windows))]
    #[test]
    fn reads_the_header_of_2_0_101652() {
        assert_eq!(
            resolve(&VTABLE_AFTER_STATE),
            Some(TaskLayout {
                state: 2,
                vtable: 3,
                location: 4,
                run: 5,
            })
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn reads_the_header_of_2_0_101989() {
        assert_eq!(
            resolve(&VTABLE_FIRST),
            Some(TaskLayout {
                state: 1,
                vtable: 0,
                location: 5,
                run: 4,
            })
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_drop_that_disagrees_about_the_vtable_gives_no_layout() {
        let mixed = Build {
            drop: VTABLE_AFTER_STATE.drop,
            ..VTABLE_FIRST
        };

        assert_eq!(resolve(&mixed), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_run_that_does_more_than_forward_gives_no_layout() {
        let changed = Build {
            run: &[0x48, 0x8b, 0x07, 0xff, 0x50, 0x20, 0xc3],
            ..VTABLE_FIRST
        };

        assert_eq!(resolve(&changed), None);
    }

    #[test]
    fn windows_layout_requires_the_task_source_and_header_shapes() {
        assert_eq!(
            windows_resolve(verified_windows_header()),
            Some(WINDOWS_LAYOUT)
        );

        let mut changed = verified_windows_header();
        let state = WINDOWS_STATE.parse::<Pattern>().unwrap().find_all(&changed)[0];
        changed[state + 5] = 0x10;

        assert_eq!(windows_resolve(changed), None);
    }
}
