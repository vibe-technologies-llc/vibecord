use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use parking_lot::Mutex;
use tracing::warn;
use vibecord_control::{Client, MenuEntry, MenuIcon, Request};

use super::{
    asm::{WORD, decode, decode_up_to},
    platform_icons::{function, read_usize},
    settings_icon::{icon_index, icon_names},
    settings_view::{MessageDefault, message_hash, static_default, static_id},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    parts::{Part, lose},
    registry::Hook,
};

const SEARCH_KEY: &[u8] = b"SEARCH_WITH_GOOGLE";
const SEARCH_ITEM_REACH: usize = 0x200;
const PROLOGUE_REACH: usize = 0x800;
const CALL_ARGUMENTS: usize = 4;
const TEXT_ARGUMENTS: usize = 6;
const PUSH_READS: usize = 16;
const MENU_DECODE: usize = 0x4000;
const MARKER: &str = "vibecord-menu-";
const SEARCH_PREFIX: &str = "https://www.google.com/search?q=";
const QUERY_TIMEOUT: Duration = Duration::from_millis(150);
const RUN_TIMEOUT: Duration = Duration::from_millis(500);
const ENTRIES_FRESH_FOR: Duration = Duration::from_secs(1);
const REMEMBERED_MESSAGES: usize = 32;
const RUN_THREAD: &str = "vibecord-menu-entry";
const REMEMBERED_ENTRIES: usize = 64;
const ITEM_ALIGN: usize = 8;
const LABEL_WORDS: usize = 4;
const STRING_WORDS: usize = 3;
const NO_STRING: usize = usize::MAX;
const ICON_ARGUMENTS: usize = 3;
const VEC_WORDS: usize = 3;
const CALLEE_SAVED: [Register; 6] = [
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuKit {
    pub site: usize,
    pub build_section: usize,
    pub grow: usize,
    pub sections: usize,
    pub layout: VecLayout,
    pub window: usize,
    pub message: usize,
    pub message_id: usize,
    pub channel_id: usize,
    pub alloc: Alloc,
    pub item_size: usize,
    pub translate: usize,
    pub search_url: usize,
    pub search_item: usize,
    pub set_id: usize,
    pub set_icon: Option<usize>,
    pub icons: MenuIcons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VecLayout {
    pub capacity: usize,
    pub items: usize,
    pub len: usize,
}

impl VecLayout {
    fn from_offsets(base: usize, capacity: usize, items: usize, len: usize) -> Option<Self> {
        let layout = Self {
            capacity: capacity.checked_sub(base)?,
            items: items.checked_sub(base)?,
            len: len.checked_sub(base)?,
        };

        let mut fields = [layout.capacity, layout.items, layout.len];

        fields.sort_unstable();

        (fields == [0, WORD, 2 * WORD]).then_some(layout)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alloc {
    pub function: usize,
    pub size_first: bool,
}

impl Alloc {
    fn call(self, size: usize) -> *mut u8 {
        let alloc = function::<AllocFn>(self.function);

        if self.size_first {
            alloc(size, ITEM_ALIGN)
        } else {
            alloc(ITEM_ALIGN, size)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuIcons {
    pub edit: Option<u32>,
    pub delete: Option<u32>,
    pub translate: Option<u32>,
    pub hide: Option<u32>,
}

impl MenuIcons {
    fn from_names(names: &[u8]) -> Self {
        let id = |icon| icon_index(names, phoenix_icon(icon)).map(u32::from);

        Self {
            edit: id(MenuIcon::Edit),
            delete: id(MenuIcon::Delete),
            translate: id(MenuIcon::Translate),
            hide: id(MenuIcon::Hide),
        }
    }

    fn id(self, icon: MenuIcon) -> Option<u32> {
        match icon {
            MenuIcon::Edit => self.edit,
            MenuIcon::Delete => self.delete,
            MenuIcon::Translate => self.translate,
            MenuIcon::Hide => self.hide,
        }
    }
}

pub fn phoenix_icon(icon: MenuIcon) -> &'static str {
    match icon {
        MenuIcon::Edit => "Pencil",
        MenuIcon::Delete => "Trash",
        MenuIcon::Translate => "Language",
        MenuIcon::Hide => "EyeSlash",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub channel: u64,
    pub message: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Clicked {
    number: u64,
    entry: MenuEntry,
    target: Target,
}

static KIT: OnceLock<Option<MenuKit>> = OnceLock::new();
static CLICKED: Mutex<(u64, VecDeque<Clicked>)> = Mutex::new((0, VecDeque::new()));
type KnownEntries = HashMap<u64, (Instant, Vec<MenuEntry>)>;

static ENTRIES: Mutex<Option<KnownEntries>> = Mutex::new(None);

type TranslateFn = extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault);
type SearchUrlFn = extern "C-unwind" fn(*mut usize, *const u8, usize) -> *mut usize;
type ItemFn = extern "C-unwind" fn(*mut u8, usize, *mut u8, *mut usize) -> *mut u8;
type SetIdFn = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type SetIconFn = extern "C-unwind" fn(*mut u8, *mut u8, u32) -> *mut u8;
type AllocFn = extern "C-unwind" fn(usize, usize) -> *mut u8;
type GrowFn = extern "C-unwind" fn(*mut u8);
type BuildSectionFn = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;

fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

fn is_direct_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64
}

fn displacement_from(instruction: &Instruction, base: Register) -> Option<usize> {
    (instruction.memory_base() == base && instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64()).ok())
        .flatten()
}

fn stack_address_into(instruction: &Instruction, register: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Lea && instruction.op0_register() == register)
        .then(|| displacement_from(instruction, Register::RSP))
        .flatten()
}

fn read_into(instruction: &Instruction, register: Register, base: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == register
        && instruction.op1_kind() == OpKind::Memory)
        .then(|| displacement_from(instruction, base))
        .flatten()
}

fn immediate_into(instruction: &Instruction, register: Register) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_register() == register
        && instruction.op1_kind() == OpKind::Immediate32)
        .then(|| instruction.immediate32() as usize)
}

fn slot_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    read_usize(image, call.ip_rel_memory_address() as usize).filter(|&target| image.is_code(target))
}

fn call_target(image: &MainImage, call: &Instruction) -> Option<usize> {
    if is_slot_call(call) {
        slot_target(image, call)
    } else if is_direct_call(call) {
        Some(call.near_branch64() as usize)
    } else {
        None
    }
}

fn last_before<T>(
    instructions: &[Instruction],
    read: impl Fn(&Instruction) -> Option<T>,
) -> Option<T> {
    instructions.iter().rev().find_map(read)
}

fn arguments_of(instructions: &[Instruction], call: usize, count: usize) -> &[Instruction] {
    &instructions[call.saturating_sub(count)..call]
}

fn writes(instruction: &Instruction, register: Register) -> bool {
    (instruction.op0_kind() == OpKind::Register && instruction.op0_register() == register)
        || (instruction.mnemonic() == Mnemonic::Call && !CALLEE_SAVED.contains(&register))
}

fn compares_with_none(instruction: &Instruction, slot: usize) -> bool {
    instruction.mnemonic() == Mnemonic::Cmp
        && instruction.op0_kind() == OpKind::Memory
        && displacement_from(instruction, Register::RSP) == Some(slot)
        && instruction.immediate(1) == NO_STRING as u64
}

fn search_url_call(instructions: &[Instruction]) -> Option<usize> {
    (0..instructions.len().saturating_sub(1)).rev().find(|&at| {
        is_slot_call(&instructions[at])
            && last_before(
                arguments_of(instructions, at, CALL_ARGUMENTS),
                |instruction| stack_address_into(instruction, Register::RDI),
            )
            .is_some_and(|out| compares_with_none(&instructions[at + 1], out))
    })
}

fn text_holder(instructions: &[Instruction], url_at: usize) -> Option<usize> {
    let arguments = arguments_of(instructions, url_at, TEXT_ARGUMENTS);
    let (holder, pointer) = arguments.iter().find_map(|instruction| {
        let holder = instruction.memory_base();

        read_into(instruction, Register::RSI, holder)
            .filter(|&pointer| holder != Register::RSP && pointer >= WORD)
            .map(|pointer| (holder, pointer))
    })?;

    let reads_len = arguments
        .iter()
        .any(|instruction| read_into(instruction, Register::RDX, holder) == Some(pointer + WORD));

    reads_len.then_some(())?;

    last_before(&instructions[..url_at], |instruction| {
        read_into(instruction, holder, Register::RSP)
    })
}

pub fn id_fields(instructions: &[Instruction], message: usize) -> Option<(usize, usize)> {
    instructions.iter().enumerate().find_map(|(at, load)| {
        let holder = load.op0_register();

        (holder != Register::None && read_into(load, holder, Register::RSP) == Some(message))
            .then_some(())?;

        let following: Vec<&Instruction> = instructions[at + 1..]
            .iter()
            .take_while(|instruction| !writes(instruction, holder))
            .collect();

        following.windows(3).find_map(|run| {
            let message_id = read_into(run[0], Register::RAX, holder)?;
            let channel_id = read_into(run[2], Register::RAX, holder)?;

            let keeps_it = run[1].mnemonic() == Mnemonic::Mov
                && run[1].op0_kind() == OpKind::Memory
                && run[1].op1_kind() == OpKind::Register
                && run[1].op1_register() == Register::RAX;

            keeps_it.then_some((message_id, channel_id))
        })
    })
}

fn alloc_in(image: &MainImage, before: &[Instruction]) -> Option<(usize, Alloc, usize)> {
    let alloc_at = before
        .iter()
        .rposition(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
    let function = call_target(image, &before[alloc_at])?;

    let arguments = arguments_of(before, alloc_at, CALL_ARGUMENTS);
    let first = last_before(arguments, |instruction| {
        immediate_into(instruction, Register::EDI)
    })?;
    let second = last_before(arguments, |instruction| {
        immediate_into(instruction, Register::ESI)
    })?;

    let (size_first, item_size) = match (first, second) {
        (size, ITEM_ALIGN) if size > ITEM_ALIGN => (true, size),
        (ITEM_ALIGN, size) if size > ITEM_ALIGN => (false, size),
        _ => return None,
    };

    Some((
        alloc_at,
        Alloc {
            function,
            size_first,
        },
        item_size,
    ))
}

struct Push {
    grow_at: usize,
    sections: usize,
    layout: VecLayout,
}

fn push_at(instructions: &[Instruction], grow_at: usize) -> Option<Push> {
    let sections = stack_address_into(instructions.get(grow_at.checked_sub(1)?)?, Register::RDI)?;

    is_slot_call(&instructions[grow_at]).then_some(())?;

    let compare = instructions[..grow_at - 1]
        .iter()
        .rposition(|instruction| instruction.mnemonic() == Mnemonic::Cmp)?;
    let len_register = instructions[compare].op0_register();
    let capacity = (instructions[compare].op1_kind() == OpKind::Memory)
        .then(|| displacement_from(&instructions[compare], Register::RSP))
        .flatten()?;

    let len = read_into(
        instructions.get(compare.checked_sub(1)?)?,
        len_register,
        Register::RSP,
    )?;
    let items = instructions[grow_at + 1..]
        .iter()
        .find_map(|instruction| read_into(instruction, Register::RAX, Register::RSP))?;

    let layout = VecLayout::from_offsets(sections, capacity, items, len)?;

    Some(Push {
        grow_at,
        sections,
        layout,
    })
}

fn starts_push(
    instructions: &[Instruction],
    at: usize,
    sections: usize,
    layout: VecLayout,
) -> bool {
    let (Some(load), Some(compare)) = (instructions.get(at), instructions.get(at + 1)) else {
        return false;
    };

    let register = load.op0_register();

    read_into(load, register, Register::RSP) == Some(sections + layout.len)
        && compare.mnemonic() == Mnemonic::Cmp
        && compare.op0_register() == register
        && displacement_from(compare, Register::RSP) == Some(sections + layout.capacity)
}

fn reads_section(instructions: &[Instruction], from: usize, section: usize) -> bool {
    instructions[from..]
        .iter()
        .take(PUSH_READS)
        .any(|instruction| {
            instruction.op1_kind() == OpKind::Memory
                && displacement_from(instruction, Register::RSP) == Some(section)
        })
}

fn section_builds(instructions: &[Instruction], push: &Push) -> Vec<usize> {
    (push.grow_at + 1..instructions.len())
        .filter(|&at| {
            is_slot_call(&instructions[at])
                && starts_push(instructions, at + 1, push.sections, push.layout)
                && last_before(
                    arguments_of(instructions, at, CALL_ARGUMENTS),
                    |instruction| stack_address_into(instruction, Register::RDI),
                )
                .is_some_and(|section| reads_section(instructions, at + 1, section))
        })
        .collect()
}

pub fn kit_in(image: &MainImage, before: &[Instruction], after: &[Instruction]) -> Option<MenuKit> {
    let (alloc_at, alloc, item_size) = alloc_in(image, before)?;
    let url_at = search_url_call(&before[..alloc_at]).part("search url call")?;
    let search_url = slot_target(image, &before[url_at])?;
    let message = text_holder(before, url_at).part("menu state")?;

    let (message_id, channel_id) =
        id_fields(&before[..url_at], message).part("message and channel ids")?;

    let reach = after[0].ip() as usize + SEARCH_ITEM_REACH;
    let calls: Vec<usize> = after
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < reach)
        .enumerate()
        .filter(|(_, instruction)| is_slot_call(instruction))
        .map(|(at, _)| at)
        .take(4)
        .collect();
    let [translate_at, item_at, set_id_at, ..] = calls[..] else {
        return None;
    };

    let set_icon = calls
        .get(3)
        .filter(|&&at| takes_an_icon(&after[set_id_at + 1..at]))
        .and_then(|&at| slot_target(image, &after[at]));

    let translate = slot_target(image, &after[translate_at])?;
    let search_item = slot_target(image, &after[item_at])?;
    let set_id = slot_target(image, &after[set_id_at])?;
    let window = last_before(&after[translate_at..item_at], |instruction| {
        read_into(instruction, Register::RSI, Register::RSP)
    })?;

    let push = (set_id_at + 1..after.len())
        .find_map(|at| push_at(after, at))
        .part("sections push")?;
    let grow = slot_target(image, &after[push.grow_at])?;

    let [build_at] = section_builds(after, &push)[..] else {
        lose("the developer section".to_owned());
        return None;
    };
    let build_section = slot_target(image, &after[build_at])?;

    Some(MenuKit {
        site: after[build_at].ip() as usize,
        build_section,
        grow,
        sections: push.sections,
        layout: push.layout,
        window,
        message,
        message_id,
        channel_id,
        alloc,
        item_size,
        translate,
        search_url,
        search_item,
        set_id,
        set_icon,
        icons: MenuIcons::default(),
    })
}

fn takes_an_icon(between: &[Instruction]) -> bool {
    between
        .iter()
        .rev()
        .take(ICON_ARGUMENTS)
        .any(|instruction| immediate_into(instruction, Register::EDX).is_some())
}

pub fn resolve(image: &MainImage) -> Option<MenuKit> {
    let search_keys = image.find_data(SEARCH_KEY);

    let mut found: Vec<MenuKit> = image
        .lea_references(&search_keys)
        .into_iter()
        .filter_map(|site| {
            let before = decode_up_to(image, site, PROLOGUE_REACH)?;
            let after = image.code(site, MENU_DECODE)?;

            kit_in(image, &before, decode(after, site).get(1..)?)
        })
        .collect();

    found.dedup();

    let [kit] = found[..] else {
        lose(format!("the menu among {} candidates", found.len()));

        return None;
    };

    Some(MenuKit {
        icons: icon_names(image)
            .map(MenuIcons::from_names)
            .unwrap_or_default(),
        ..kit
    })
}

fn digits(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

pub fn marker(number: u64) -> String {
    format!("{MARKER}{number}")
}

pub fn marked(url: &str) -> Option<u64> {
    url.strip_prefix(SEARCH_PREFIX)?
        .strip_prefix(MARKER)
        .and_then(digits)
}

pub fn is_target(target: Target) -> bool {
    target.channel != 0 && target.message >= target.channel
}

fn number_for(entry: MenuEntry, target: Target) -> u64 {
    let mut clicked = CLICKED.lock();

    let (next, remembered) = &mut *clicked;

    if let Some(known) = remembered
        .iter()
        .find(|known| known.entry == entry && known.target == target)
    {
        return known.number;
    }

    *next += 1;

    if remembered.len() == REMEMBERED_ENTRIES {
        remembered.pop_front();
    }

    remembered.push_back(Clicked {
        number: *next,
        entry,
        target,
    });

    *next
}

fn label_key(entry: &MenuEntry) -> &'static str {
    let id: String = format!("{}_{}", entry.plugin, entry.command)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    static_id(format!("VIBECORD_MENU_{id}"))
}

fn scratch(kit: &MenuKit) -> Vec<u128> {
    vec![0; kit.item_size.div_ceil(size_of::<u128>())]
}

fn build_item(
    kit: &MenuKit,
    window: usize,
    entry: MenuEntry,
    target: Target,
    into: *mut u8,
) -> bool {
    let key = label_key(&entry);
    let id = static_id(format!("vibecord-{}-{}", entry.plugin, entry.command));
    let default = static_default(static_id(entry.command.clone()));
    let icon = entry
        .icon
        .and_then(|icon| kit.icons.id(icon))
        .zip(kit.set_icon);
    let text = marker(number_for(entry, target));

    let mut label = [0_u64; LABEL_WORDS];
    let mut url = [0_usize; STRING_WORDS];
    let mut built = scratch(kit);

    function::<SearchUrlFn>(kit.search_url)(url.as_mut_ptr(), text.as_ptr(), text.len());

    if url[0] == NO_STRING {
        return false;
    }

    function::<TranslateFn>(kit.translate)(
        label.as_mut_ptr().cast(),
        key.as_ptr(),
        key.len(),
        message_hash(key),
        &default,
    );

    let built = built.as_mut_ptr().cast::<u8>();

    function::<ItemFn>(kit.search_item)(built, window, label.as_mut_ptr().cast(), url.as_mut_ptr());

    let Some((icon, set_icon)) = icon else {
        function::<SetIdFn>(kit.set_id)(into, built, id.as_ptr(), id.len());

        return true;
    };

    let mut named = scratch(kit);

    let named = named.as_mut_ptr().cast::<u8>();

    function::<SetIdFn>(kit.set_id)(named, built, id.as_ptr(), id.len());
    function::<SetIconFn>(set_icon)(into, named, icon);

    true
}

fn target_of(kit: &MenuKit, frame: *mut u8) -> Option<Target> {
    let message = unsafe { frame.add(kit.message).cast::<*const u8>().read() };

    if message.is_null() {
        return None;
    }

    let field = |offset: usize| unsafe { message.add(offset).cast::<u64>().read_unaligned() };
    let target = Target {
        channel: field(kit.channel_id),
        message: field(kit.message_id),
    };

    is_target(target).then_some(target)
}

fn ask(message: u64) -> Vec<MenuEntry> {
    Client::from_env(QUERY_TIMEOUT)
        .and_then(|mut client| client.menu_entries(message))
        .inspect_err(|error| warn!(%error, "asking the plugins for menu entries failed"))
        .unwrap_or_default()
}

fn entries_for(message: u64) -> Vec<MenuEntry> {
    let now = Instant::now();

    if let Some(entries) = ENTRIES.lock().as_ref().and_then(|known| {
        known
            .get(&message)
            .filter(|(asked, _)| now.duration_since(*asked) < ENTRIES_FRESH_FOR)
            .map(|(_, entries)| entries.clone())
    }) {
        return entries;
    }

    let entries = ask(message);
    let mut known = ENTRIES.lock();

    let known = known.get_or_insert_with(HashMap::new);

    if known.len() >= REMEMBERED_MESSAGES {
        known.retain(|_, (asked, _)| now.duration_since(*asked) < ENTRIES_FRESH_FOR);
    }

    known.insert(message, (now, entries.clone()));

    entries
}

fn word_at(base: *mut u8, offset: usize) -> *mut usize {
    unsafe { base.add(offset).cast::<usize>() }
}

fn push_section(kit: &MenuKit, frame: *mut u8, items: *mut u8, capacity: usize, len: usize) {
    let sections = unsafe { frame.add(kit.sections) };
    let layout = kit.layout;

    unsafe {
        if word_at(sections, layout.len).read() == word_at(sections, layout.capacity).read() {
            function::<GrowFn>(kit.grow)(sections);
        }

        let count = word_at(sections, layout.len).read();
        let section =
            (word_at(sections, layout.items).read() as *mut u8).add(count * VEC_WORDS * WORD);

        word_at(section, layout.capacity).write(capacity);
        word_at(section, layout.items).write(items as usize);
        word_at(section, layout.len).write(len);
        word_at(sections, layout.len).write(count + 1);
    }
}

fn add_section(kit: &MenuKit, frame: *mut u8) {
    let Some(target) = target_of(kit, frame) else {
        return;
    };

    let entries = entries_for(target.message);

    if entries.is_empty() {
        return;
    }

    let window = unsafe { frame.add(kit.window).cast::<usize>().read() };
    let capacity = entries.len();
    let items = kit.alloc.call(kit.item_size * capacity);

    if items.is_null() {
        return;
    }

    let mut len = 0;

    for entry in entries {
        let into = unsafe { items.add(kit.item_size * len) };

        if build_item(kit, window, entry, target, into) {
            len += 1;
        }
    }

    if len == 0 {
        return;
    }

    push_section(kit, frame, items, capacity, len);
}

#[unsafe(naked)]
extern "C" fn build_section_entry() {
    std::arch::naked_asm!(
        "lea rdx, [rsp + 8]",
        "jmp {detour}",
        detour = sym build_section_detour,
    )
}

extern "C-unwind" fn build_section_detour(
    out: *mut u8,
    source: *mut u8,
    frame: *mut u8,
) -> *mut u8 {
    let Some(Some(kit)) = KIT.get() else {
        return out;
    };

    let _ = catch_unwind(AssertUnwindSafe(|| add_section(kit, frame)));

    function::<BuildSectionFn>(kit.build_section)(out, source)
}

fn run(clicked: Clicked) {
    let request = Request::RunMessageCommand {
        plugin: clicked.entry.plugin,
        command: clicked.entry.command,
        guild: None,
        channel: clicked.target.channel,
        message: clicked.target.message,
    };

    let ran =
        Client::from_env(RUN_TIMEOUT).and_then(|mut client| client.run_message_command(request));

    if let Err(error) = ran {
        warn!(%error, "running a menu entry failed");
    }
}

pub fn follow(url: &str) -> bool {
    let Some(number) = marked(url) else {
        return false;
    };

    let clicked = CLICKED
        .lock()
        .1
        .iter()
        .find(|clicked| clicked.number == number)
        .cloned();

    if let Some(clicked) = clicked {
        let spawned = thread::Builder::new()
            .name(RUN_THREAD.to_owned())
            .spawn(move || run(clicked));

        if let Err(error) = spawned {
            warn!(%error, "starting a menu entry failed");
        }
    }

    true
}

pub struct MessageMenu;

impl Hook for MessageMenu {
    fn id(&self) -> &'static str {
        "message-menu"
    }

    fn summary(&self) -> &'static str {
        "adds plugins' message entries to the message menu itself, above Copy Message ID \
         (Message Logger, Translate)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        KIT.get_or_init(|| resolve(image))
            .map_or(Located::NotFound, |kit| Located::At(kit.site))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if !matches!(KIT.get(), Some(Some(_))) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        unsafe { InlineHook::redirect_call(target, build_section_entry as *const u8) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: usize = 0x1000;

    const IDS_READ: [u8; 75] = [
        0x48, 0x8b, 0x5c, 0x24, 0x30, 0x48, 0x8b, 0x73, 0x70, 0x48, 0x8d, 0xbc, 0x24, 0xc0, 0x01,
        0x00, 0x00, 0xff, 0x15, 0x6b, 0x34, 0x4b, 0x0a, 0x48, 0x8d, 0xb4, 0x24, 0xc0, 0x01, 0x00,
        0x00, 0xba, 0xb0, 0x02, 0x00, 0x00, 0x4c, 0x89, 0xff, 0xff, 0x15, 0x8d, 0xe4, 0x48, 0x0a,
        0x4c, 0x89, 0xbc, 0x24, 0x90, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x83, 0x88, 0x00, 0x00, 0x00,
        0x48, 0x89, 0x84, 0x24, 0x68, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x83, 0x80, 0x00, 0x00, 0x00,
    ];
    const SECTION_PUSH: [u8; 28] = [
        0x48, 0x8b, 0x5c, 0x24, 0x68, 0x48, 0x3b, 0x5c, 0x24, 0x58, 0x75, 0x0b, 0x48, 0x8d, 0x7c,
        0x24, 0x58, 0xff, 0x15, 0xc3, 0x53, 0x5b, 0x0a, 0x48, 0x8b, 0x44, 0x24, 0x60,
    ];
    const BUILT_SECTION_PUSH: [u8; 76] = [
        0x48, 0x8d, 0xbc, 0x24, 0x10, 0x08, 0x00, 0x00, 0x89, 0xeb, 0x41, 0xb5, 0x01, 0xff, 0x15,
        0x03, 0x5d, 0x5c, 0x0a, 0x48, 0x8b, 0x5c, 0x24, 0x68, 0x48, 0x3b, 0x5c, 0x24, 0x58, 0x75,
        0x0b, 0x48, 0x8d, 0x7c, 0x24, 0x58, 0xff, 0x15, 0xe4, 0x32, 0x5b, 0x0a, 0x48, 0x8b, 0x44,
        0x24, 0x60, 0x48, 0x8d, 0x0c, 0x5b, 0x48, 0x8b, 0x94, 0x24, 0x20, 0x08, 0x00, 0x00, 0x48,
        0x89, 0x54, 0xc8, 0x10, 0x0f, 0x10, 0x84, 0x24, 0x10, 0x08, 0x00, 0x00, 0x0f, 0x11, 0x04,
        0xc8,
    ];
    const GROW_IN_PUSH: usize = 4;

    #[test]
    fn the_ids_are_read_from_the_menu_state_slot() {
        let instructions = decode(&IDS_READ, AT);

        assert_eq!(id_fields(&instructions, 0x30), Some((0x88, 0x80)));
        assert_eq!(id_fields(&instructions, 0x38), None);
    }

    #[test]
    fn an_inline_push_gives_the_sections_and_their_layout() {
        let instructions = decode(&SECTION_PUSH, AT);

        let push = push_at(&instructions, GROW_IN_PUSH).unwrap();

        assert_eq!(push.sections, 0x58);
        assert_eq!(
            push.layout,
            VecLayout {
                capacity: 0,
                items: 8,
                len: 0x10,
            }
        );
    }

    #[test]
    fn the_section_builder_is_the_call_whose_result_is_pushed() {
        let code = [&SECTION_PUSH[..], &BUILT_SECTION_PUSH[..]].concat();

        let instructions = decode(&code, AT);
        let push = push_at(&instructions, GROW_IN_PUSH).unwrap();

        let builds = section_builds(&instructions, &push);

        assert_eq!(builds.len(), 1);
        assert_eq!(
            instructions[builds[0]].ip() as usize,
            AT + SECTION_PUSH.len() + 13
        );
        assert!(section_builds(&decode(&SECTION_PUSH, AT), &push).is_empty());
    }

    #[test]
    fn a_vec_layout_needs_three_adjacent_words() {
        assert!(VecLayout::from_offsets(0x58, 0x58, 0x60, 0x68).is_some());
        assert!(VecLayout::from_offsets(0x58, 0x58, 0x60, 0x70).is_none());
        assert!(VecLayout::from_offsets(0x58, 0x50, 0x60, 0x68).is_none());
    }

    #[test]
    fn a_marked_search_names_its_entry() {
        let url = format!("{SEARCH_PREFIX}{}", marker(7));

        assert_eq!(marked(&url), Some(7));
        assert_eq!(marked("https://www.google.com/search?q=vibecord"), None);
        assert_eq!(
            marked("https://www.google.com/search?q=vibecord-menu-7x"),
            None
        );
        assert_eq!(marked("https://example.org/?q=vibecord-menu-7"), None);
    }

    #[test]
    fn a_target_has_a_message_no_older_than_its_channel() {
        assert!(is_target(Target {
            channel: 1_580_714_867_067_850_885,
            message: 1_581_309_151_290_851_352,
        }));
        assert!(!is_target(Target {
            channel: 1_581_309_151_290_851_352,
            message: 1_580_714_867_067_850_885,
        }));
        assert!(!is_target(Target {
            channel: 0,
            message: 1,
        }));
    }

    #[test]
    fn menu_icons_are_found_by_their_place_in_the_name_list() {
        let icons = MenuIcons::from_names(b"A EyeSlash Language Pencil PencilSparkle Trash \0rest");

        assert_eq!(icons.id(MenuIcon::Hide), Some(1));
        assert_eq!(icons.id(MenuIcon::Translate), Some(2));
        assert_eq!(icons.id(MenuIcon::Edit), Some(3));
        assert_eq!(icons.id(MenuIcon::Delete), Some(5));
        assert_eq!(MenuIcons::from_names(b"A B ").id(MenuIcon::Edit), None);
    }

    #[test]
    fn the_icon_setter_is_the_call_given_an_icon_id() {
        let code = [
            0x48, 0x8d, 0x7c, 0x24, 0x08, 0x48, 0x89, 0xc6, 0xba, 0x84, 0x01, 0x00, 0x00,
        ];
        let without = [0x48, 0x8d, 0x7c, 0x24, 0x08, 0x48, 0x89, 0xc6];

        assert!(takes_an_icon(&decode(&code, 0x1000)));
        assert!(!takes_an_icon(&decode(&without, 0x1000)));
    }

    #[test]
    fn the_same_entry_keeps_its_number_across_frames() {
        let entry = MenuEntry {
            plugin: "message-logger".to_owned(),
            command: "Edit History".to_owned(),
            icon: Some(MenuIcon::Edit),
        };
        let target = Target {
            channel: 5,
            message: 9,
        };

        let first = number_for(entry.clone(), target);
        let again = number_for(entry, target);

        assert_eq!(first, again);
    }
}
