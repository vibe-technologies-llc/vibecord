use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use iced_x86::{Instruction, MemorySize, Mnemonic, OpKind, Register};

use super::{loads_a_byte_before, resolved, role_of};
use crate::{
    abi::ARGUMENT_REGISTERS,
    hook::{HookError, InlineHook},
    hooks::{
        asm::{self, KEPT_REGISTERS, WORD, general_register},
        ffi::Original,
        kits::{KitId, Kits},
        page_model::Role,
        plugin_switches, settings_view, update_watch,
    },
    image::{Located, MainImage},
    parts::Part,
    registry::{Found, Hook, HookName, Need},
};

const OUT_ARGUMENT: usize = 0;
const CAPTURES_ARGUMENT: usize = 2;
const DISPATCHER_ARGUMENTS: usize = 3;
const CAPTURE_OFFSETS: [usize; 5] = [0, WORD, 2 * WORD, 3 * WORD, 4 * WORD];
const ENTITY_ID_HALVES: [usize; 2] = [WORD, WORD + size_of::<u32>()];
const FIRST_STACK_ARGUMENT: i64 = WORD as i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnPage {
    dispatcher: usize,
    view: usize,
    page_at: usize,
    window: usize,
    cx: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Out,
    Captures,
    UnknownArgument,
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
    changed: BTreeSet<usize>,
    window_and_cx: Option<(usize, usize)>,
}

type DispatcherFn = extern "C-unwind" fn(*mut u8, usize, *const u8) -> *mut u8;
type DrawFn = fn(Role, *mut u8, *mut c_void, *mut c_void) -> bool;

#[derive(Clone, Copy)]
struct Route {
    page: OwnPage,
    role_of: fn(u8) -> Option<Role>,
    draw: DrawFn,
}

static ROUTE: OnceLock<Route> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static DISPATCHER_ORIGINAL: Original<DispatcherFn> = Original::new();

fn overwrites_its_first_operand(instruction: &Instruction) -> bool {
    match instruction.mnemonic() {
        Mnemonic::Mov
        | Mnemonic::Movzx
        | Mnemonic::Movsx
        | Mnemonic::Movsxd
        | Mnemonic::Lea
        | Mnemonic::Pop => true,

        Mnemonic::Xor => {
            instruction.op1_kind() == OpKind::Register
                && instruction.op0_register() == instruction.op1_register()
        }

        _ => false,
    }
}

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
                    index if index >= DISPATCHER_ARGUMENTS => Held::UnknownArgument,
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

    fn has_memory(instruction: &Instruction) -> bool {
        (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory)
    }

    fn uses_an_unknown_argument(&self, instruction: &Instruction) -> bool {
        let skipped = usize::from(overwrites_its_first_operand(instruction));
        let in_a_register = (0..instruction.op_count())
            .skip(skipped)
            .filter(|operand| instruction.op_kind(*operand) == OpKind::Register)
            .any(|operand| {
                self.register(instruction.op_register(operand)) == Some(Held::UnknownArgument)
            });
        let in_an_address = [instruction.memory_base(), instruction.memory_index()]
            .into_iter()
            .any(|register| self.register(register) == Some(Held::UnknownArgument));
        let on_the_stack = Self::has_memory(instruction)
            && self
                .stack_place(instruction)
                .is_some_and(|place| place >= FIRST_STACK_ARGUMENT);

        in_a_register || in_an_address || on_the_stack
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

            Some(Held::Capture(capture)) => {
                if instruction.mnemonic() == Mnemonic::Lea || changes_memory(instruction) {
                    self.changed.insert(capture);
                }

                if instruction.memory_size() == MemorySize::UInt32 {
                    self.halves_read.insert((capture, at));
                }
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

fn passes_out_to_its_first_call(walk: &Walk, arm: &[Instruction]) -> bool {
    let mut walk = walk.clone();

    for instruction in arm {
        if instruction.mnemonic() == Mnemonic::Call {
            return walk.register(ARGUMENT_REGISTERS[0]) == Some(Held::Out);
        }

        walk.step(instruction);
    }

    false
}

fn returns_out(walk: &Walk, rest: &[Instruction]) -> bool {
    let mut walk = walk.clone();

    for instruction in rest {
        if instruction.mnemonic() == Mnemonic::Ret {
            return walk.register(Register::RAX) == Some(Held::Out);
        }

        walk.step(instruction);
    }

    false
}

fn read_dispatcher(code: &[Instruction], table: usize, shared_arm: usize) -> Option<OwnPage> {
    let dispatcher = code.first()?.ip() as usize;
    let jump = asm::jump_tables(code)
        .into_iter()
        .find(|jump| jump.table == table && loads_a_byte_before(code, jump.at))
        .part("the page's jump table")?;
    let (before, after) = code.split_at(jump.at);
    let (page_load, before) = before.split_last()?;
    let arm = code
        .iter()
        .position(|instruction| instruction.ip() as usize == shared_arm)
        .part("the arm hosted pages share")?;

    let mut walk = Walk::from_the_entry();
    let mut seen = Seen::default();

    for instruction in before {
        if walk.uses_an_unknown_argument(instruction) {
            return None.part("a dispatcher of three arguments");
        }

        seen.notice(&walk, instruction);
        walk.step(instruction);
    }

    let Some(Held::Capture(view)) = walk.register(page_load.memory_base()) else {
        return None.part("the settings view the page is read from");
    };
    let page_at = asm::offset_from(page_load, page_load.memory_base()).part("the page's place")?;
    let (window, cx) = seen.window_and_cx.part("the window and the app")?;

    if !seen.reads_an_entity_id_from(cx) {
        return None.part("the view's context");
    }

    if !seen.captures.iter().eq(&CAPTURE_OFFSETS) || !leaves_one_fat_pointer([view, window, cx]) {
        return None.part("the dispatcher's five captures");
    }

    if seen.changed.contains(&view) {
        return None.part("a dispatcher that picks the page before changing its view");
    }

    if !passes_out_to_its_first_call(&walk, &code[arm..]) || !returns_out(&walk, after) {
        return None.part("the element the dispatcher fills in");
    }

    Some(OwnPage {
        dispatcher,
        view,
        page_at,
        window,
        cx,
    })
}

pub fn resolve(image: &MainImage, table: usize, shared_arm: usize) -> Option<OwnPage> {
    if cfg!(windows) {
        return None;
    }

    let code = image
        .function_code(shared_arm)
        .part("the content dispatcher's code")?;

    read_dispatcher(&code, table, shared_arm)
}

pub fn is_installed() -> bool {
    READY.load(Ordering::Acquire)
}

unsafe fn capture(captures: *const u8, at: usize) -> *mut c_void {
    unsafe { captures.add(at).cast::<*mut c_void>().read() }
}

unsafe fn draws_own_page(out: *mut u8, captures: *const u8) -> bool {
    let Some(route) = ROUTE.get() else {
        return false;
    };
    let layout = route.page;

    let page = unsafe {
        capture(captures, layout.view)
            .cast::<u8>()
            .add(layout.page_at)
            .read()
    };
    let Some(role) = (route.role_of)(page) else {
        return false;
    };
    let (window, cx) = unsafe {
        (
            capture(captures, layout.window),
            capture(captures, layout.cx),
        )
    };

    (route.draw)(role, out, window, cx)
}

extern "C-unwind" fn dispatcher_detour(out: *mut u8, label: usize, captures: *const u8) -> *mut u8 {
    if unsafe { draws_own_page(out, captures) } {
        return out;
    }

    let original = DISPATCHER_ORIGINAL.get();

    original(out, label, captures)
}

unsafe fn attach(target: *mut u8, route: Route) -> Result<InlineHook, HookError> {
    unsafe {
        InlineHook::install_with(target, dispatcher_detour as *const u8, |trampoline| {
            DISPATCHER_ORIGINAL.set(trampoline as usize);

            let _ = ROUTE.set(route);
        })
    }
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
        "draws vibecord's own settings pages where Phoenix Dev's page has no body to borrow"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Kit(KitId::SettingsPages), Need::Kit(KitId::View)]
    }

    fn locate(&self, _image: &MainImage, kits: &Kits, _found: &mut Found) -> Located {
        let Some(pages) = kits.settings_pages else {
            return Located::NotFound;
        };

        if !pages.phoenix_dev_is_hosted() {
            return Located::NotInThisBuild;
        }

        pages
            .own_page
            .map_or(Located::NotFound, |page| Located::At(page.dispatcher))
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
                target,
                Route {
                    page,
                    role_of,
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
            CANDIDATES, PLUGINS_BODY, PageSet, SettingsBody, SettingsPages, SettingsSectionArms,
            dispatch_arms, dispatch_table, pages_with_an_arm_of_their_own, shares_its_arm,
        },
        *,
    };
    use crate::{parts, patch::ExecBuffer};

    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const WINDOW_CALL_AT: usize = 0x200;
    const EMPTY_AT: usize = 0x210;
    const DATA_AT: usize = 0x300;
    const WINDOW_SLOT_AT: usize = DATA_AT;
    const EMPTY_SLOT_AT: usize = DATA_AT + 0x08;
    const LOADING_ID_AT: usize = DATA_AT + 0x10;
    const TABLE_AT: usize = DATA_AT + 0x40;
    const MEMORY_LEN: usize = 0x400;

    const WINDOW: usize = 0x5150;
    const PAGE_AT: usize = 0x30;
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
        LikePhoenix,
        WithoutTheWindowCall,
        ChangingTheViewFirst,
        WithAFourthArgument,
        WithAStackArgument,
        WithoutTheEntityId,
        WithFourCaptures,
        FillingInSomethingElse,
        ReturningSomethingElse,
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
        fn made(made: Made, phoenix_dev_is_hosted: bool) -> Self {
            let mut code = Assembly::default();

            code.put(&[0x55, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53]);
            code.put(&[0x48, 0x83, 0xec, 0x20]);
            code.put(&[0x48, 0x89, 0xd3]);
            code.put(&[0x48, 0x89, 0x7c, 0x24, 0x08]);
            code.put(&[0x4c, 0x8b, 0x23]);
            code.put_when(made != Made::WithFourCaptures, &[0x48, 0x8b, 0x6b, 0x08]);
            code.put(&[0x48, 0x8b, 0x43, 0x10, 0x48, 0x89, 0x44, 0x24, 0x18]);
            code.put(&[0x48, 0x8b, 0x7b, 0x18, 0x4c, 0x8b, 0x6b, 0x20]);
            code.put(&[0x4d, 0x8b, 0x75, 0x00, 0x48, 0x89, 0x7c, 0x24, 0x10]);
            code.put_when(made == Made::WithAFourthArgument, &[0x49, 0x89, 0xc8]);
            code.put_when(
                made == Made::WithAStackArgument,
                &[0x48, 0x8b, 0x44, 0x24, 0x50],
            );
            code.put_when(made != Made::WithoutTheWindowCall, &[0x4c, 0x89, 0xf6]);
            code.put_to(&[0xff, 0x15], WINDOW_SLOT_AT);
            code.put(&[0x41, 0x8b, 0x5d, 0x08]);
            code.put_when(made != Made::WithoutTheEntityId, &[0x41, 0x8b, 0x6d, 0x0c]);
            code.put_when(
                made == Made::ChangingTheViewFirst,
                &[0x49, 0x8d, 0x44, 0x24, 0x40],
            );
            code.put(&[0x41, 0x0f, 0xb6, 0x44, 0x24, PAGE_AT as u8]);
            code.put_to(&[0x48, 0x8d, 0x0d], TABLE_AT);
            code.put(&[0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0]);

            let hosted = code.at();
            let out_slot = if made == Made::FillingInSomethingElse {
                0x10
            } else {
                0x08
            };

            code.put(&[0x48, 0x8b, 0x7c, 0x24, out_slot]);
            code.put_to(&[0xff, 0x15], EMPTY_SLOT_AT);

            let end = code.at();
            let returned_slot = if made == Made::ReturningSomethingElse {
                0x10
            } else {
                0x08
            };

            code.put(&[0x48, 0x8b, 0x44, 0x24, returned_slot]);
            code.put(&[0x48, 0x83, 0xc4, 0x20]);
            code.put(&[0x5b, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x5d, 0xc3]);

            let own_arms = [(); 3].map(|()| {
                let arm = code.at();

                code.put_to(&[0x48, 0x8d, 0x35], LOADING_ID_AT);
                code.put(&[0x48, 0x8b, 0x7c, 0x24, 0x08]);
                code.put(&[0x48, 0xc7, 0x07, DRAWN_BY_PHOENIX as u8, 0, 0, 0]);
                code.put_to(&[0xe9], end);

                arm
            });
            let length = code.at();

            assert!(length <= WINDOW_CALL_AT);

            let arms = [
                hosted,
                own_arms[0],
                own_arms[1],
                if phoenix_dev_is_hosted {
                    hosted
                } else {
                    own_arms[2]
                },
            ];

            Self::laid_out(code.code, length, &arms)
        }

        fn laid_out(mut memory: Vec<u8>, length: usize, arms: &[usize]) -> Self {
            let mut buffer =
                ExecBuffer::reserve_near(dispatcher_detour as *const () as usize, MEMORY_LEN)
                    .unwrap();

            let base = buffer.as_ptr() as usize;
            let empty = [0x48, 0xc7, 0x07, DRAWN_EMPTY as u8, 0, 0, 0, 0xc3];
            let loading_id = b"family-center-loading";

            let mut put = |at: usize, bytes: &[u8]| {
                memory.resize(memory.len().max(MEMORY_LEN), 0xcc);
                memory[at..at + bytes.len()].copy_from_slice(bytes);
            };

            put(WINDOW_CALL_AT, &[0xc3]);
            put(EMPTY_AT, &empty);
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

            let own_page = shares_its_arm(PHOENIX_DEV_PAGE, own_arms, dispatch_pages)
                .then(|| resolve(&self.image, table, arms[usize::from(PHOENIX_DEV_PAGE)]))
                .flatten();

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

        fn draw(&self, page: u8) -> (u64, bool) {
            let mut view = [0_u8; PAGE_AT + 1];
            let mut app = 0_usize;

            let context = [&raw mut app as usize, 7];
            let mut out = [0_u64; 4];

            view[PAGE_AT] = page;

            let captures = [
                view.as_ptr() as usize,
                0,
                0,
                WINDOW,
                context.as_ptr() as usize,
            ];
            let dispatch: DispatcherFn = unsafe { std::mem::transmute(self.buffer.as_ptr()) };

            let filled = out.as_mut_ptr().cast::<u8>();
            let returned = dispatch(filled, 0, captures.as_ptr().cast());

            (out[0], returned == filled)
        }
    }

    fn borrows_phoenix_dev_and_an_own_arm(page: u8) -> Option<Role> {
        [PHOENIX_DEV_PAGE, OWN_ARM_PAGE]
            .contains(&page)
            .then_some(Role::Plugins)
    }

    fn marks_the_element(role: Role, out: *mut u8, window: *mut c_void, cx: *mut c_void) -> bool {
        let id = unsafe { cx.cast::<usize>().add(1).read() };

        assert_eq!((role, window as usize, id), (Role::Plugins, WINDOW, 7));

        unsafe { out.cast::<u64>().write(DRAWN_BY_VIBECORD) };

        true
    }

    #[test]
    fn a_hosted_phoenix_dev_still_gives_borrowed_pages_vibecord_s_body() {
        let dispatcher = Dispatcher::made(Made::LikePhoenix, true);
        let mut kits = Kits::default();

        let pages = dispatcher.pages();
        let page = pages.own_page.unwrap();

        kits.settings_pages = Some(pages);

        let located = SettingsOwnPage.locate(&dispatcher.image, &kits, &mut Found::default());

        assert_eq!(
            page,
            OwnPage {
                dispatcher: dispatcher.buffer.as_ptr() as usize,
                view: 0,
                page_at: PAGE_AT,
                window: 0x18,
                cx: 0x20,
            }
        );
        assert_eq!(located, Located::At(page.dispatcher));
        assert_eq!(dispatcher.draw(PHOENIX_DEV_PAGE), (DRAWN_EMPTY, true));
        assert_eq!(dispatcher.draw(OWN_ARM_PAGE), (DRAWN_BY_PHOENIX, true));

        let hook = unsafe {
            attach(
                page.dispatcher as *mut u8,
                Route {
                    page,
                    role_of: borrows_phoenix_dev_and_an_own_arm,
                    draw: marks_the_element,
                },
            )
        }
        .unwrap();

        assert_eq!(dispatcher.draw(PHOENIX_DEV_PAGE), (DRAWN_BY_VIBECORD, true));
        assert_eq!(dispatcher.draw(OWN_ARM_PAGE), (DRAWN_BY_VIBECORD, true));
        assert_eq!(
            dispatcher.draw(OTHER_OWN_ARM_PAGE),
            (DRAWN_BY_PHOENIX, true)
        );
        assert_eq!(dispatcher.draw(HOSTED_PAGE), (DRAWN_EMPTY, true));

        drop(hook);

        assert_eq!(dispatcher.draw(PHOENIX_DEV_PAGE), (DRAWN_EMPTY, true));
    }

    fn located(dispatcher: &Dispatcher) -> [Located; 3] {
        let mut kits = Kits::default();

        kits.settings_pages = Some(dispatcher.pages());

        let hooks: [&dyn Hook; 3] = [
            &SettingsOwnPage,
            &SettingsBody::<PLUGINS_BODY>,
            &SettingsSectionArms,
        ];

        hooks.map(|hook| hook.locate(&dispatcher.image, &kits, &mut Found::default()))
    }

    #[test]
    fn the_own_page_stands_in_for_phoenix_dev_s_body_and_the_arm_stubs() {
        let dispatcher = Dispatcher::made(Made::LikePhoenix, true);
        let pages = dispatcher.pages();

        assert_eq!(
            located(&dispatcher),
            [
                Located::At(dispatcher.buffer.as_ptr() as usize),
                Located::NotInThisBuild,
                Located::NotInThisBuild,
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
    fn a_phoenix_dev_with_an_arm_of_its_own_never_uses_the_own_page() {
        let dispatcher = Dispatcher::made(Made::LikePhoenix, false);

        assert_eq!(dispatcher.pages().own_page, None);
        assert_eq!(located(&dispatcher)[0], Located::NotInThisBuild);
    }

    #[test]
    fn a_dispatcher_that_does_not_read_like_phoenix_s_is_refused() {
        let three_arguments = "a dispatcher of three arguments";
        let element = "the element the dispatcher fills in";

        for (made, missing) in [
            (Made::WithoutTheWindowCall, "the window and the app"),
            (
                Made::ChangingTheViewFirst,
                "a dispatcher that picks the page before changing its view",
            ),
            (Made::WithAFourthArgument, three_arguments),
            (Made::WithAStackArgument, three_arguments),
            (Made::WithoutTheEntityId, "the view's context"),
            (Made::WithFourCaptures, "the dispatcher's five captures"),
            (Made::FillingInSomethingElse, element),
            (Made::ReturningSomethingElse, element),
        ] {
            parts::take_lost();

            let dispatcher = Dispatcher::made(made, true);

            let plugins_page = dispatcher.pages().plugins_page();
            let mut lost = parts::take_lost();

            lost.retain(|part| part.contains("(own_page.rs"));

            assert_eq!(plugins_page, None, "{made:?}");
            assert!(
                matches!(&lost[..], [only] if only.starts_with(missing)),
                "{made:?}: {lost:?}"
            );
            assert_eq!(located(&dispatcher), [Located::NotFound; 3], "{made:?}");
        }
    }
}
