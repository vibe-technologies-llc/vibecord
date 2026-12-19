use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::asm::{WORD, general_register, offset_from, slot_call_target};
use crate::{
    image::{Located, MainImage},
    parts::Part,
    scan::Pattern,
};

const TAKE_A_TASK: &str =
    "83 3f 01 0f 85 ? ? ? ? ? 8b ? 08 ? 8b ? 10 48 c7 47 08 00 00 00 00 ? 85 ? 0f 84";
const MESSAGE_TASK: usize = 8;
const NANOSECONDS_WIDTH: usize = 4;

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

struct Load {
    into: Register,
    width: usize,
    offset: usize,
}

struct Forwarder {
    vtable: usize,
    entry: usize,
}

impl TaskLayout {
    pub fn resolve(image: &MainImage) -> Option<Self> {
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

        Self {
            state: state.word_within(TASK_WORDS)?,
            vtable: forwarder.vtable.word_within(TASK_WORDS)?,
            location: location.word_within(TASK_WORDS)?,
            run: forwarder.entry.word_within(VTABLE_WORDS)?,
        }
        .with_fields_apart()
    }

    fn with_fields_apart(self) -> Option<Self> {
        (self.state != self.vtable && self.state != self.location && self.vtable != self.location)
            .then_some(self)
    }
}

trait WordOffset {
    fn word_within(self, words: usize) -> Option<usize>;
}

impl WordOffset for usize {
    fn word_within(self, words: usize) -> Option<usize> {
        (self.is_multiple_of(WORD) && self / WORD < words).then_some(self / WORD)
    }
}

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

fn passes_first(instruction: &Instruction, register: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register() == Register::RDI
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == register
}

fn run_call(image: &MainImage, code: &[Instruction], task: Register) -> Option<(usize, Forwarder)> {
    code.windows(2).enumerate().find_map(|(at, pair)| {
        let target = passes_first(&pair[0], task)
            .then(|| slot_call_target(image, &pair[1]))
            .flatten()?;

        Some((at, forwarder(&image.function_code(target)?)?))
    })
}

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
    const SEGMENT: usize = 0x200;
    const RUN_AT: usize = 0x100;
    const DROP_AT: usize = 0x140;
    const RUN_SLOT: usize = SEGMENT + 0x10;
    const DROP_SLOT: usize = SEGMENT + 0x18;

    struct Build {
        metadata: u8,
        run: &'static [u8],
        drop: &'static [u8],
    }

    const VTABLE_AFTER_STATE: Build = Build {
        metadata: 0x20,
        run: &[0x48, 0x8b, 0x47, 0x18, 0xff, 0x60, 0x28],
        drop: &[
            0x53, 0x48, 0x83, 0xec, 0x10, 0x48, 0x8b, 0x1f, 0x48, 0x8b, 0x43, 0x10, 0xa8, 0x0c,
            0x48, 0x8b, 0x43, 0x18, 0x48, 0x89, 0xdf, 0xff, 0x50, 0x08, 0xc3,
        ],
    };
    const VTABLE_FIRST: Build = Build {
        metadata: 0x28,
        run: &[0x48, 0x8b, 0x07, 0xff, 0x60, 0x20],
        drop: &[
            0x53, 0x48, 0x83, 0xec, 0x10, 0x48, 0x8b, 0x1f, 0x48, 0x8b, 0x43, 0x08, 0xa8, 0x0c,
            0x48, 0x8b, 0x03, 0x48, 0x89, 0xdf, 0xff, 0x50, 0x10, 0xc3,
        ],
    };

    fn call_through(code: &mut Vec<u8>, slot: usize) {
        let next = code.len() + 6;

        code.extend([0xff, 0x15]);
        code.extend(((slot - next) as i32).to_le_bytes());
    }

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

    #[test]
    fn a_drop_that_disagrees_about_the_vtable_gives_no_layout() {
        let mixed = Build {
            drop: VTABLE_AFTER_STATE.drop,
            ..VTABLE_FIRST
        };

        assert_eq!(resolve(&mixed), None);
    }

    #[test]
    fn a_run_that_does_more_than_forward_gives_no_layout() {
        let changed = Build {
            run: &[0x48, 0x8b, 0x07, 0xff, 0x50, 0x20, 0xc3],
            ..VTABLE_FIRST
        };

        assert_eq!(resolve(&changed), None);
    }
}
