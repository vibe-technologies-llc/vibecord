use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

use super::{
    choice_stub::{ChoiceStub, MOST_STUB_BYTES, PageByte, Place},
    loads_a_byte_before, resolved, role_of,
};
use crate::{
    abi::ARGUMENT_REGISTERS,
    hook::{HookError, InlineHook},
    hooks::{
        asm::{self, KEPT_REGISTERS, WORD, general_register},
        kits::{KitId, Kits},
        page_model::Role,
        plugin_switches, settings_view, update_watch,
    },
    image::{Located, MainImage},
    parts::Part,
    patch::ExecBuffer,
    registry::{Found, Hook, HookName, Landing, Need},
};

const OUT_ARGUMENT: usize = 0;
const CAPTURES_ARGUMENT: usize = 2;
const CAPTURE_OFFSETS: [usize; 5] = [0, WORD, 2 * WORD, 3 * WORD, 4 * WORD];
const ENTITY_ID_HALVES: [usize; 2] = [WORD, WORD + size_of::<u32>()];
const STACK_ALIGNMENT: i64 = 16;
const FEWEST_PAGES_ON_A_SHARED_ARM: usize = 2;
const ROLES: [Role; 4] = [Role::Combined, Role::Plugins, Role::Themes, Role::About];
const PHOENIX_DRAWS: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnPage {
    choice: usize,
    page: PageByte,
    overwritten: Register,
    out: Place,
    window: Place,
    cx: Place,
    drawn: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Out,
    Captures,
    Capture(usize),
    PointedAtBy(usize),
}

#[derive(Clone)]
struct Walk {
    registers: Vec<(Register, Held)>,
    slots: Vec<(i64, Held)>,
    pushed: i64,
}

#[derive(Default)]
struct Seen {
    captures: BTreeSet<usize>,
    halves_read: BTreeSet<(usize, usize)>,
    window_and_cx: Option<(usize, usize)>,
}

type DrawFn = fn(Role, *mut u8, *mut c_void, *mut c_void);

#[derive(Clone, Copy)]
struct Route {
    role_of: fn(u8) -> Option<Role>,
    draw: DrawFn,
}

static ROUTE: OnceLock<Route> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static PHOENIX_CHOICE: AtomicUsize = AtomicUsize::new(0);

fn changes_memory(instruction: &Instruction) -> bool {
    instruction.op0_kind() == OpKind::Memory
        && asm::writes_its_first_operand(instruction)
        && !matches!(
            instruction.mnemonic(),
            Mnemonic::Call | Mnemonic::Jmp | Mnemonic::Nop
        )
}

impl Walk {
    fn from_the_entry() -> Self {
        let registers = ARGUMENT_REGISTERS
            .iter()
            .enumerate()
            .filter_map(|(index, register)| {
                let held = match index {
                    OUT_ARGUMENT => Held::Out,
                    CAPTURES_ARGUMENT => Held::Captures,
                    _ => return None,
                };

                Some((*register, held))
            })
            .collect();

        Self {
            registers,
            slots: Vec::new(),
            pushed: 0,
        }
    }

    fn register(&self, register: Register) -> Option<Held> {
        let (full, _) = general_register(register)?;

        self.registers
            .iter()
            .find(|(known, _)| *known == full)
            .map(|(_, held)| *held)
    }

    fn slot(&self, at: i64) -> Option<Held> {
        self.slots
            .iter()
            .find(|(known, _)| *known == at)
            .map(|(_, held)| *held)
    }

    fn stack_place(&self, instruction: &Instruction) -> Option<i64> {
        (instruction.memory_base() == Register::RSP && instruction.memory_index() == Register::None)
            .then(|| instruction.memory_displacement64() as i64 - self.pushed)
    }

    fn place_of(&self, wanted: Held) -> Option<Place> {
        let register = self
            .registers
            .iter()
            .find(|(register, held)| *held == wanted && KEPT_REGISTERS.contains(register))
            .map(|(register, _)| Place::Register(*register));
        let slot = self
            .slots
            .iter()
            .filter(|(_, held)| *held == wanted)
            .find_map(|(place, _)| u32::try_from(place + self.pushed).ok())
            .map(Place::Stack);

        register.or(slot)
    }

    fn is_aligned_for_a_call(&self) -> bool {
        (self.pushed + WORD as i64) % STACK_ALIGNMENT == 0
    }

    fn loaded(&self, instruction: &Instruction) -> Option<Held> {
        if instruction.mnemonic() != Mnemonic::Mov {
            return None;
        }

        if instruction.op1_kind() == OpKind::Register {
            return self.register(instruction.op1_register());
        }

        if instruction.op1_kind() != OpKind::Memory
            || instruction.memory_size() != MemorySize::UInt64
        {
            return None;
        }

        if let Some(place) = self.stack_place(instruction) {
            return self.slot(place);
        }

        let at = asm::offset_from(instruction, instruction.memory_base())?;

        match self.register(instruction.memory_base())? {
            Held::Captures => Some(Held::Capture(at)),
            Held::Capture(capture) if at == 0 => Some(Held::PointedAtBy(capture)),
            _ => None,
        }
    }

    fn hold(&mut self, register: Register, held: Option<Held>) {
        let Some((full, _)) = general_register(register) else {
            return;
        };

        self.registers.retain(|(known, _)| *known != full);
        self.registers.extend(held.map(|held| (full, held)));
    }

    fn store(&mut self, instruction: &Instruction) {
        let Some(place) = self.stack_place(instruction) else {
            return;
        };
        let end = place + instruction.memory_size().size() as i64;
        let held = (instruction.mnemonic() == Mnemonic::Mov
            && instruction.memory_size() == MemorySize::UInt64
            && instruction.op1_kind() == OpKind::Register)
            .then(|| self.register(instruction.op1_register()))
            .flatten();

        self.slots
            .retain(|(known, _)| known + WORD as i64 <= place || *known >= end);
        self.slots.extend(held.map(|held| (place, held)));
    }

    fn step(&mut self, instruction: &Instruction) {
        match instruction.mnemonic() {
            Mnemonic::Push => {
                self.pushed += WORD as i64;

                return;
            }

            Mnemonic::Pop => self.pushed -= WORD as i64,

            Mnemonic::Sub | Mnemonic::Add if instruction.op0_register() == Register::RSP => {
                let moved = instruction.immediate(1) as i64;

                self.pushed += if instruction.mnemonic() == Mnemonic::Sub {
                    moved
                } else {
                    -moved
                };
            }

            Mnemonic::Call => {
                self.registers
                    .retain(|(register, _)| KEPT_REGISTERS.contains(register));

                return;
            }

            _ => {}
        }

        if changes_memory(instruction) {
            self.store(instruction);
        } else if instruction.op0_kind() == OpKind::Register
            && asm::writes_its_first_operand(instruction)
        {
            let held = self.loaded(instruction);

            self.hold(instruction.op0_register(), held);
        }
    }
}

impl Seen {
    fn notice(&mut self, walk: &Walk, instruction: &Instruction) {
        if instruction.mnemonic() == Mnemonic::Call {
            let first = walk.register(ARGUMENT_REGISTERS[0]);
            let second = walk.register(ARGUMENT_REGISTERS[1]);

            if let (None, Some(Held::Capture(window)), Some(Held::PointedAtBy(cx))) =
                (self.window_and_cx, first, second)
            {
                self.window_and_cx = Some((window, cx));
            }
        }

        let Some(at) = asm::offset_from(instruction, instruction.memory_base()) else {
            return;
        };

        match walk.register(instruction.memory_base()) {
            Some(Held::Captures) => {
                self.captures.insert(at);
            }

            Some(Held::Capture(capture)) if instruction.memory_size() == MemorySize::UInt32 => {
                self.halves_read.insert((capture, at));
            }

            _ => {}
        }
    }

    fn reads_an_entity_id_from(&self, capture: usize) -> bool {
        ENTITY_ID_HALVES
            .iter()
            .all(|half| self.halves_read.contains(&(capture, *half)))
    }
}

fn leaves_one_fat_pointer(known: [usize; 3]) -> bool {
    let rest: Vec<usize> = CAPTURE_OFFSETS
        .into_iter()
        .filter(|offset| !known.contains(offset))
        .collect();

    matches!(rest[..], [data, vtable] if vtable == data + WORD)
}

fn shared_arm(arms: &[usize]) -> Option<usize> {
    let pages_on = |arm: usize| arms.iter().filter(|other| **other == arm).count();
    let most = arms.iter().map(|arm| pages_on(*arm)).max()?;

    if most < FEWEST_PAGES_ON_A_SHARED_ARM {
        return None;
    }

    let busiest: BTreeSet<usize> = arms
        .iter()
        .copied()
        .filter(|arm| pages_on(*arm) == most)
        .collect();

    asm::only(busiest)
}

fn code_from(code: &[Instruction], address: usize) -> Option<&[Instruction]> {
    let at = code
        .iter()
        .position(|instruction| instruction.ip() as usize == address)?;

    Some(&code[at..])
}

fn place_read_by(instruction: &Instruction) -> Option<Place> {
    if instruction.mnemonic() != Mnemonic::Mov {
        return None;
    }

    match instruction.op1_kind() {
        OpKind::Register => general_register(instruction.op1_register())
            .filter(|(_, width)| *width == WORD)
            .map(|(register, _)| Place::Register(register)),

        OpKind::Memory if instruction.memory_size() == MemorySize::UInt64 => {
            asm::offset_from(instruction, Register::RSP)
                .and_then(|at| u32::try_from(at).ok())
                .map(Place::Stack)
        }

        _ => None,
    }
}

fn overwrites(instruction: &Instruction, place: Place) -> bool {
    match place {
        Place::Register(register) => {
            instruction.op0_kind() == OpKind::Register
                && asm::writes_its_first_operand(instruction)
                && general_register(instruction.op0_register())
                    .is_some_and(|(written, _)| written == register)
        }

        Place::Stack(at) => {
            let at = at as usize;

            changes_memory(instruction)
                && asm::offset_from(instruction, Register::RSP).is_some_and(|from| {
                    from < at + WORD && at < from + instruction.memory_size().size()
                })
        }
    }
}

fn reads_before_writing(arm: &[Instruction], place: Place) -> bool {
    arm.iter()
        .take_while(|instruction| !matches!(instruction.mnemonic(), Mnemonic::Jmp | Mnemonic::Ret))
        .find_map(|instruction| {
            if place_read_by(instruction) == Some(place) {
                return Some(true);
            }

            overwrites(instruction, place).then_some(false)
        })
        .unwrap_or(false)
}

fn an_arm_still_reads(code: &[Instruction], arms: &[usize], place: Place) -> bool {
    arms.iter()
        .filter_map(|arm| code_from(code, *arm))
        .any(|arm| reads_before_writing(arm, place))
}

fn return_of_the_only_call(walk: &Walk, arm: &[Instruction]) -> Option<usize> {
    let [load_out, call, ..] = arm else {
        return None;
    };
    let passes_out = load_out.mnemonic() == Mnemonic::Mov
        && load_out.op0_register() == ARGUMENT_REGISTERS[OUT_ARGUMENT]
        && walk.loaded(load_out) == Some(Held::Out);

    (passes_out && call.mnemonic() == Mnemonic::Call).then(|| call.next_ip() as usize)
}

fn is_entered_only_at_its_start(
    code: &[Instruction],
    arms: &[usize],
    start: usize,
    end: usize,
) -> bool {
    let inside = |target: usize| target > start && target < end;
    let jumps_inside = code
        .iter()
        .filter(|instruction| instruction.op0_kind() == OpKind::NearBranch64)
        .any(|instruction| inside(instruction.near_branch64() as usize));

    !jumps_inside && !arms.iter().copied().any(inside)
}

fn read_dispatcher(code: &[Instruction], table: usize, arms: &[usize]) -> Option<OwnPage> {
    let jump = asm::jump_tables(code)
        .into_iter()
        .find(|jump| jump.table == table && loads_a_byte_before(code, jump.at))
        .part("the page's jump table")?;
    let (before, after) = code.split_at(jump.at);
    let (page_load, before) = before.split_last()?;
    let hosted = shared_arm(arms)
        .and_then(|arm| code_from(code, arm))
        .part("the arm hosted pages share")?;

    let mut walk = Walk::from_the_entry();
    let mut seen = Seen::default();

    for instruction in before {
        seen.notice(&walk, instruction);
        walk.step(instruction);
    }

    let base = page_load.memory_base();
    let Some(Held::Capture(view)) = walk
        .register(base)
        .filter(|_| KEPT_REGISTERS.contains(&base))
    else {
        return None.part("the settings view the page is read from");
    };
    let at = asm::offset_from(page_load, base)
        .and_then(|at| u32::try_from(at).ok())
        .part("the page's place")?;
    let overwritten = general_register(page_load.op0_register())
        .map(|(register, _)| register)
        .filter(|register| *register != base)
        .part("a register the page is read into")?;
    let (window, cx) = seen.window_and_cx.part("the window and the app")?;

    if !seen.reads_an_entity_id_from(cx) {
        return None.part("the view's context");
    }

    if !seen.captures.iter().eq(&CAPTURE_OFFSETS) || !leaves_one_fat_pointer([view, window, cx]) {
        return None.part("the dispatcher's five captures");
    }

    let drawn = return_of_the_only_call(&walk, hosted)
        .part("the element the arm hosted pages share fills in")?;
    let out = walk.place_of(Held::Out).part("the element's place")?;
    let [window, cx] = [window, cx].map(|capture| {
        walk.place_of(Held::Capture(capture))
            .filter(|place| an_arm_still_reads(code, arms, *place))
    });

    let (window, cx) = window
        .zip(cx)
        .part("the window and the context Phoenix's pages are drawn with")?;

    let choice = page_load.ip() as usize;
    let end = after.get(asm::JUMP_LEN - 1)?.next_ip() as usize;

    if !walk.is_aligned_for_a_call() {
        return None.part("a stack a call can be made on");
    }

    if !is_entered_only_at_its_start(code, arms, choice, end) {
        return None.part("one way into the choice of page");
    }

    Some(OwnPage {
        choice,
        page: PageByte { base, at },
        overwritten,
        out,
        window,
        cx,
        drawn,
    })
}

pub fn resolve(image: &MainImage, table: usize, arms: &[usize]) -> Option<OwnPage> {
    if cfg!(windows) {
        return None;
    }

    let code = image
        .function_code(*arms.first()?)
        .part("the content dispatcher's code")?;

    read_dispatcher(&code, table, arms)
}

pub fn is_installed() -> bool {
    READY.load(Ordering::Acquire)
}

fn choice_of(role: Role) -> u32 {
    ROLES
        .iter()
        .zip(PHOENIX_DRAWS + 1..)
        .find(|(known, _)| **known == role)
        .map_or(PHOENIX_DRAWS, |(_, choice)| choice)
}

fn role_chosen(choice: u32) -> Option<Role> {
    ROLES
        .into_iter()
        .zip(PHOENIX_DRAWS + 1..)
        .find(|(_, known)| *known == choice)
        .map(|(role, _)| role)
}

extern "sysv64" fn choose_page(page: u32) -> u32 {
    let role = ROUTE
        .get()
        .zip(u8::try_from(page).ok())
        .and_then(|(route, page)| (route.role_of)(page));

    role.map_or(PHOENIX_DRAWS, choice_of)
}

extern "sysv64-unwind" fn draw_own_page(
    out: *mut u8,
    window: *mut c_void,
    cx: *mut c_void,
    choice: u32,
) -> *mut u8 {
    if let Some((route, role)) = ROUTE.get().zip(role_chosen(choice)) {
        (route.draw)(role, out, window, cx);
    }

    out
}

fn drawable_role(page: u8) -> Option<Role> {
    role_of(page).filter(|_| settings_view::can_draw())
}

unsafe fn attach(page: OwnPage, route: Route) -> Result<InlineHook, HookError> {
    let unresolved = HookError::Unresolved {
        ip: page.choice as u64,
    };
    let stub = ChoiceStub {
        page: page.page,
        overwritten: page.overwritten,
        out: page.out,
        window: page.window,
        cx: page.cx,
        drawn: page.drawn,
        choose: choose_page as *const () as usize,
        draw: draw_own_page as *const () as usize,
        phoenix: PHOENIX_CHOICE.as_ptr() as usize,
    };

    let mut buffer = ExecBuffer::reserve_near(page.choice, MOST_STUB_BYTES)?;

    buffer.seal(&stub.code().ok_or(unresolved)?)?;

    let _ = ROUTE.set(route);

    let installed = unsafe {
        InlineHook::install_with(page.choice as *mut u8, buffer.as_ptr(), |trampoline| {
            PHOENIX_CHOICE.store(trampoline as usize, Ordering::Release);
        })
    }?;

    std::mem::forget(buffer);

    Ok(installed)
}

pub struct SettingsOwnPage;

impl Hook for SettingsOwnPage {
    fn id(&self) -> &'static str {
        HookName::OwnPage.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::OwnPage)
    }

    fn summary(&self) -> &'static str {
        "draws vibecord's own settings pages where Phoenix picks which page to draw"
    }

    fn landing(&self) -> Landing {
        Landing::AnyInstruction
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::SettingsPages), Need::Kit(KitId::View)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        if cfg!(windows) {
            return Located::NotInThisBuild;
        }

        let Some(pages) = kits.settings_pages else {
            return Located::NotFound;
        };

        pages
            .own_page
            .map_or(Located::NotFound, |page| Located::At(page.choice))
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some((page, view)) = resolved().and_then(|pages| Some((pages.own_page?, pages.view?)))
        else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        if !settings_view::install_kit(view) {
            return Err(HookError::CallbackTargets { ip: target as u64 });
        }

        let installed = unsafe {
            attach(
                page,
                Route {
                    role_of: drawable_role,
                    draw: settings_view::draw_page,
                },
            )
        }?;

        READY.store(true, Ordering::Release);
        plugin_switches::refresh_in_background();
        update_watch::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;

    use super::{
        super::{
            CANDIDATES, PageSet, SettingsPages, dispatch_arms, dispatch_table,
            pages_with_an_arm_of_their_own,
        },
        *,
    };
    use crate::parts;

    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const WINDOW_CALL_AT: usize = 0x200;
    const EMPTY_AT: usize = 0x210;
    const CLEAN_AT: usize = 0x220;
    const DATA_AT: usize = 0x300;
    const WINDOW_SLOT_AT: usize = DATA_AT;
    const EMPTY_SLOT_AT: usize = DATA_AT + 0x08;
    const CLEAN_SLOT_AT: usize = DATA_AT + 0x10;
    const LOADING_ID_AT: usize = DATA_AT + 0x18;
    const TABLE_AT: usize = DATA_AT + 0x40;
    const MEMORY_LEN: usize = 0x400;

    const WINDOW: usize = 0x5150;
    const PAGE_AT: usize = 0x30;
    const KEPT_AT: usize = 0x40;
    const CLEANED_AT: usize = 0x44;
    const VIEW_LEN: usize = 0x48;
    const PAGES: u8 = 4;
    const OWN_ARM_PAGE: u8 = 1;
    const OTHER_OWN_ARM_PAGE: u8 = 2;
    const HOSTED_PAGE: u8 = 0;
    const PHOENIX_DEV_PAGE: u8 = 3;

    const DRAWN_EMPTY: u64 = 1;
    const DRAWN_BY_PHOENIX: u64 = 2;
    const DRAWN_BY_VIBECORD: u64 = 3;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Made {
        LikeStable,
        LikeCanary,
        WithoutTheWindowCall,
        WithoutTheEntityId,
        WithFourCaptures,
        FillingInSomethingElse,
        DoingMoreForHostedPages,
        ForgettingTheWindow,
        WithAnUnalignedStack,
        JumpingIntoTheChoice,
        LosingTheView,
        WithoutHostedPages,
    }

    #[derive(Default)]
    struct Assembly {
        code: Vec<u8>,
    }

    impl Assembly {
        fn put(&mut self, bytes: &[u8]) {
            self.code.extend(bytes);
        }

        fn put_when(&mut self, wanted: bool, bytes: &[u8]) {
            if wanted {
                self.put(bytes);
            }
        }

        fn put_to(&mut self, opcode: &[u8], target: usize) {
            self.put(opcode);

            let next = self.code.len() + 4;

            self.put(&(target as i32 - next as i32).to_le_bytes());
        }

        fn at(&self) -> usize {
            self.code.len()
        }
    }

    struct Dispatcher {
        buffer: ExecBuffer,
        image: MainImage,
    }

    impl Dispatcher {
        fn made(made: Made) -> Self {
            let stack = if made == Made::WithAnUnalignedStack {
                0x28
            } else {
                0x20
            };

            let mut code = Assembly::default();

            code.put(&[0x55, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53]);
            code.put(&[0x48, 0x83, 0xec, stack]);
            code.put(&[0x48, 0x89, 0xd3]);
            code.put(&[0x48, 0x89, 0x7c, 0x24, 0x08]);
            code.put(&[0x4c, 0x8b, 0x23]);
            code.put_when(made != Made::WithFourCaptures, &[0x48, 0x8b, 0x6b, 0x08]);
            code.put(&[0x48, 0x8b, 0x43, 0x10, 0x48, 0x89, 0x44, 0x24, 0x18]);
            code.put(&[0x48, 0x8b, 0x7b, 0x18, 0x4c, 0x8b, 0x6b, 0x20]);
            code.put(&[0x4d, 0x8b, 0x75, 0x00, 0x48, 0x89, 0x7c, 0x24, 0x10]);
            code.put_when(made != Made::WithoutTheWindowCall, &[0x4c, 0x89, 0xf6]);
            code.put_to(&[0xff, 0x15], WINDOW_SLOT_AT);
            code.put(&[0x41, 0x8b, 0x5d, 0x08]);
            code.put_when(made != Made::WithoutTheEntityId, &[0x41, 0x8b, 0x6d, 0x0c]);

            if made != Made::LikeCanary {
                code.put(&[0x49, 0x8d, 0x5c, 0x24, KEPT_AT as u8]);
                code.put(&[0x41, 0x83, 0x7c, 0x24, KEPT_AT as u8, 0x00]);
                code.put(&[0x74, 0x09, 0x48, 0x89, 0xdf]);
                code.put_to(&[0xff, 0x15], CLEAN_SLOT_AT);
                code.put(&[0xc7, 0x03, 0, 0, 0, 0]);
            }

            let choice = code.at();

            let load_page = if made == Made::LosingTheView {
                [0x45, 0x0f, 0xb6, 0x64, 0x24, PAGE_AT as u8]
            } else {
                [0x41, 0x0f, 0xb6, 0x44, 0x24, PAGE_AT as u8]
            };

            code.put(&load_page);
            code.put_to(&[0x48, 0x8d, 0x0d], TABLE_AT);
            code.put(&[0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0]);

            let hosted = code.at();
            let out_slot = if made == Made::FillingInSomethingElse {
                0x10
            } else {
                0x08
            };

            code.put(&[0x48, 0x8b, 0x7c, 0x24, out_slot]);
            code.put_when(made == Made::DoingMoreForHostedPages, &[0x4c, 0x89, 0xee]);
            code.put_to(&[0xff, 0x15], EMPTY_SLOT_AT);

            let end = code.at();

            code.put(&[0x48, 0x8b, 0x44, 0x24, 0x08]);
            code.put(&[0x48, 0x83, 0xc4, stack]);
            code.put(&[0x5b, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x5d, 0xc3]);

            let own_arms = [(); 3].map(|()| {
                let arm = code.at();

                code.put_to(&[0x48, 0x8d, 0x35], LOADING_ID_AT);
                code.put_when(
                    made != Made::ForgettingTheWindow,
                    &[0x48, 0x8b, 0x74, 0x24, 0x10],
                );
                code.put(&[0x4c, 0x89, 0xea]);
                code.put(&[0x48, 0x8b, 0x7c, 0x24, 0x08]);
                code.put(&[0x48, 0xc7, 0x07, DRAWN_BY_PHOENIX as u8, 0, 0, 0]);
                code.put_to(&[0xe9], end);

                arm
            });

            if made == Made::JumpingIntoTheChoice {
                code.put_to(&[0xe9], choice + 6);
            }

            let length = code.at();

            assert!(length <= WINDOW_CALL_AT);

            let last = if made == Made::WithoutHostedPages {
                own_arms[2]
            } else {
                hosted
            };
            let arms = [hosted, own_arms[0], own_arms[1], last];

            Self::laid_out(code.code, length, &arms)
        }

        fn laid_out(mut memory: Vec<u8>, length: usize, arms: &[usize]) -> Self {
            let mut buffer =
                ExecBuffer::reserve_near(choose_page as *const () as usize, MEMORY_LEN).unwrap();

            let base = buffer.as_ptr() as usize;
            let empty = [0x48, 0xc7, 0x07, DRAWN_EMPTY as u8, 0, 0, 0, 0xc3];
            let loading_id = b"family-center-loading";

            let mut put = |at: usize, bytes: &[u8]| {
                memory.resize(memory.len().max(MEMORY_LEN), 0xcc);
                memory[at..at + bytes.len()].copy_from_slice(bytes);
            };

            put(WINDOW_CALL_AT, &[0xc3]);
            put(EMPTY_AT, &empty);
            put(CLEAN_AT, &[0xff, 0x47, (CLEANED_AT - KEPT_AT) as u8, 0xc3]);
            put(CLEAN_SLOT_AT, &(base + CLEAN_AT).to_le_bytes());
            put(WINDOW_SLOT_AT, &(base + WINDOW_CALL_AT).to_le_bytes());
            put(EMPTY_SLOT_AT, &(base + EMPTY_AT).to_le_bytes());
            put(LOADING_ID_AT, loading_id);
            put(TABLE_AT + arms.len() * 4, &i32::MAX.to_le_bytes());

            for (page, arm) in arms.iter().enumerate() {
                let entry = *arm as i32 - TABLE_AT as i32;

                put(TABLE_AT + page * 4, &entry.to_le_bytes());
            }

            buffer.seal(&memory).unwrap();

            let data = base + DATA_AT;
            let maps = format!(
                "{base:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  \
                 {PATH}\n",
                end = base + MEMORY_LEN,
            );
            let image = MainImage::from_maps(PathBuf::from(PATH), &maps)
                .unwrap()
                .with_functions(std::iter::once(base..base + length).collect());

            Self { buffer, image }
        }

        fn pages(&self) -> SettingsPages {
            let table = dispatch_table(&self.image).unwrap();
            let arms = dispatch_arms(&self.image, table);

            let own_arms = pages_with_an_arm_of_their_own(&arms);
            let dispatch_pages: PageSet = (0..arms.len() as u8).collect();

            let own_page = resolve(&self.image, table, &arms);

            assert_eq!(arms.len(), usize::from(PAGES));

            SettingsPages {
                title: 0x1000,
                translate: 0x1100,
                candidate_pages: [Some(PHOENIX_DEV_PAGE), Some(OWN_ARM_PAGE)],
                candidates: [None; CANDIDATES],
                spares: [None; 3],
                dispatch: Some(table),
                own_arms,
                dispatch_pages,
                own_page,
                sections: None,
                view: None,
            }
        }

        fn draw(&self, view: &mut View, page: u8) -> Drawn {
            let mut app = 0_usize;

            let context = [&raw mut app as usize, 7];
            let mut out = [0_u64; 4];

            view.0[PAGE_AT] = page;

            let captures = [
                view.0.as_mut_ptr() as usize,
                0,
                0,
                WINDOW,
                context.as_ptr() as usize,
            ];
            let dispatch: DispatcherFn = unsafe { std::mem::transmute(self.buffer.as_ptr()) };

            let filled = out.as_mut_ptr().cast::<u8>();
            let returned = dispatch(filled, 0, captures.as_ptr().cast());

            assert_eq!(returned, filled);

            Drawn {
                element: out[0],
                keeps: view.0[KEPT_AT],
                cleaned: view.0[CLEANED_AT],
            }
        }
    }

    type DispatcherFn = extern "sysv64" fn(*mut u8, usize, *const u8) -> *mut u8;

    struct View([u8; VIEW_LEN]);

    impl View {
        fn left_by_subscriptions() -> Self {
            let mut view = Self([0; VIEW_LEN]);

            view.0[KEPT_AT] = 1;

            view
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Drawn {
        element: u64,
        keeps: u8,
        cleaned: u8,
    }

    fn borrows_phoenix_dev_and_an_own_arm(page: u8) -> Option<Role> {
        [PHOENIX_DEV_PAGE, OWN_ARM_PAGE]
            .contains(&page)
            .then_some(Role::Plugins)
    }

    fn marks_the_element(role: Role, out: *mut u8, window: *mut c_void, cx: *mut c_void) {
        let id = unsafe { cx.cast::<usize>().add(1).read() };

        assert_eq!((role, window as usize, id), (Role::Plugins, WINDOW, 7));

        unsafe { out.cast::<u64>().write(DRAWN_BY_VIBECORD) };
    }

    fn attached(dispatcher: &Dispatcher) -> InlineHook {
        let page = dispatcher.pages().own_page.unwrap();

        unsafe {
            attach(
                page,
                Route {
                    role_of: borrows_phoenix_dev_and_an_own_arm,
                    draw: marks_the_element,
                },
            )
        }
        .unwrap()
    }

    #[test]
    fn a_vibecord_page_is_drawn_after_phoenix_cleans_up_once_and_other_pages_are_untouched() {
        for (made, cleaned) in [(Made::LikeStable, 1), (Made::LikeCanary, 0)] {
            let dispatcher = Dispatcher::made(made);
            let phoenix: Vec<Drawn> = (0..PAGES)
                .map(|page| dispatcher.draw(&mut View::left_by_subscriptions(), page))
                .collect();

            let hook = attached(&dispatcher);

            let mut view = View::left_by_subscriptions();

            let own = Drawn {
                element: DRAWN_BY_VIBECORD,
                keeps: 1 - cleaned,
                cleaned,
            };
            let first = dispatcher.draw(&mut view, PHOENIX_DEV_PAGE);
            let second = dispatcher.draw(&mut view, OWN_ARM_PAGE);
            let redrawn = dispatcher.draw(&mut view, OWN_ARM_PAGE);

            assert_eq!([first, second, redrawn], [own; 3], "{made:?}");

            for page in [HOSTED_PAGE, OTHER_OWN_ARM_PAGE] {
                let drawn = dispatcher.draw(&mut View::left_by_subscriptions(), page);

                assert_eq!(drawn, phoenix[usize::from(page)], "{made:?}");
            }

            drop(hook);

            let restored: Vec<Drawn> = (0..PAGES)
                .map(|page| dispatcher.draw(&mut View::left_by_subscriptions(), page))
                .collect();

            assert_eq!(restored, phoenix, "{made:?}");
            assert_eq!(phoenix[usize::from(HOSTED_PAGE)].element, DRAWN_EMPTY);
            assert_eq!(
                phoenix[usize::from(OTHER_OWN_ARM_PAGE)].element,
                DRAWN_BY_PHOENIX
            );
        }
    }

    #[test]
    fn the_choice_of_page_is_read_from_the_dispatcher_s_own_code() {
        let dispatcher = Dispatcher::made(Made::LikeStable);
        let mut kits = Kits::default();

        let pages = dispatcher.pages();
        let page = pages.own_page.unwrap();
        let code = dispatcher.image.function_code(page.choice).unwrap();

        let choice = code
            .iter()
            .find(|instruction| instruction.ip() as usize == page.choice)
            .unwrap();
        let return_of_empty = code
            .iter()
            .rfind(|instruction| instruction.mnemonic() == Mnemonic::Call)
            .unwrap();

        kits.settings_pages = Some(pages);

        assert_eq!(
            SettingsOwnPage.locate(&dispatcher.image, &kits, &mut Found::default()),
            Located::At(page.choice)
        );
        assert_eq!(choice.mnemonic(), Mnemonic::Movzx);
        assert_eq!(page.drawn, return_of_empty.next_ip() as usize);
        assert_eq!(
            page.page,
            PageByte {
                base: Register::R12,
                at: PAGE_AT as u32,
            }
        );
        assert_eq!(
            [page.out, page.window, page.cx],
            [
                Place::Stack(0x08),
                Place::Stack(0x10),
                Place::Register(Register::R13),
            ]
        );
        assert_eq!(pages.plugins_page(), Some(PHOENIX_DEV_PAGE));
        assert_eq!(
            pages.own_page_candidates(true),
            [Some(PHOENIX_DEV_PAGE), Some(OWN_ARM_PAGE)]
        );
        assert_eq!(pages.own_page_candidates(false), [None, Some(OWN_ARM_PAGE)]);
    }

    #[test]
    fn a_role_survives_the_trip_through_the_stub() {
        for role in ROLES {
            assert_ne!(choice_of(role), PHOENIX_DRAWS);
            assert_eq!(role_chosen(choice_of(role)), Some(role));
        }

        assert_eq!(role_chosen(PHOENIX_DRAWS), None);
    }

    #[test]
    fn a_dispatcher_that_does_not_read_like_phoenix_s_is_refused() {
        let element = "the element the arm hosted pages share fills in";

        for (made, missing) in [
            (Made::WithoutTheWindowCall, "the window and the app"),
            (Made::WithoutTheEntityId, "the view's context"),
            (Made::WithFourCaptures, "the dispatcher's five captures"),
            (Made::FillingInSomethingElse, element),
            (Made::DoingMoreForHostedPages, element),
            (
                Made::ForgettingTheWindow,
                "the window and the context Phoenix's pages are drawn with",
            ),
            (Made::WithAnUnalignedStack, "a stack a call can be made on"),
            (
                Made::JumpingIntoTheChoice,
                "one way into the choice of page",
            ),
            (Made::LosingTheView, "a register the page is read into"),
            (Made::WithoutHostedPages, "the arm hosted pages share"),
        ] {
            parts::take_lost();

            let dispatcher = Dispatcher::made(made);
            let mut kits = Kits::default();

            kits.settings_pages = Some(dispatcher.pages());

            let located = SettingsOwnPage.locate(&dispatcher.image, &kits, &mut Found::default());
            let mut lost = parts::take_lost();

            lost.retain(|part| part.contains("(own_page.rs"));

            assert_eq!(located, Located::NotFound, "{made:?}");
            assert!(
                matches!(&lost[..], [only] if only.starts_with(&format!("{missing} ("))),
                "{made:?}: {lost:?}"
            );
        }
    }
}
