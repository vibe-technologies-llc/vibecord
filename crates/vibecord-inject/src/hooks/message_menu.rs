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
    asm::decode,
    platform_icons::{function, read_usize},
    settings_icon::{icon_index, icon_names},
    settings_view::{MessageDefault, message_hash, static_default, static_id},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
};

const SEARCH_KEY: &[u8] = b"SEARCH_WITH_GOOGLE";
const SEARCH_ITEM_REACH: usize = 0x200;
const PROLOGUE_REACH: usize = 0x400;
const SYNC_TRIES: usize = 16;
const PUSH_ARGUMENTS: usize = 3;
const MENU_DECODE: usize = 0x2400;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuKit {
    pub site: usize,
    pub push: usize,
    pub window: usize,
    pub message: usize,
    pub message_id: usize,
    pub channel_id: usize,
    pub alloc: usize,
    pub item_size: usize,
    pub translate: usize,
    pub search_url: usize,
    pub search_item: usize,
    pub set_id: usize,
    pub set_icon: Option<usize>,
    pub icons: MenuIcons,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuIcons {
    pub edit: Option<u32>,
    pub delete: Option<u32>,
}

impl MenuIcons {
    fn from_names(names: &[u8]) -> Self {
        let id = |icon| icon_index(names, phoenix_icon(icon)).map(u32::from);

        Self {
            edit: id(MenuIcon::Edit),
            delete: id(MenuIcon::Delete),
        }
    }

    fn id(self, icon: MenuIcon) -> Option<u32> {
        match icon {
            MenuIcon::Edit => self.edit,
            MenuIcon::Delete => self.delete,
        }
    }
}

pub fn phoenix_icon(icon: MenuIcon) -> &'static str {
    match icon {
        MenuIcon::Edit => "Pencil",
        MenuIcon::Delete => "Trash",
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

#[repr(C)]
struct Section {
    capacity: usize,
    items: *mut u8,
    len: usize,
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
type PushFn = extern "C-unwind" fn(*mut u8, *mut Section);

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

fn last_before<T>(
    instructions: &[Instruction],
    read: impl Fn(&Instruction) -> Option<T>,
) -> Option<T> {
    instructions.iter().rev().find_map(read)
}

fn pushes_into(instructions: &[Instruction], at: usize, push: usize) -> Option<usize> {
    let call = &instructions[at];
    let arguments = &instructions[at.saturating_sub(PUSH_ARGUMENTS)..at];

    (is_direct_call(call) && call.near_branch64() as usize == push)
        .then(|| {
            last_before(arguments, |instruction| {
                stack_address_into(instruction, Register::RDI)
            })
        })
        .flatten()
}

pub fn id_fields(prologue: &[Instruction], message: usize) -> Option<(usize, usize)> {
    prologue.windows(5).find_map(|run| {
        let holder = run[0].op0_register();

        (holder != Register::None).then_some(())?;

        (read_into(&run[0], holder, Register::RSP) == Some(message)).then_some(())?;

        let message_id = read_into(&run[1], Register::RAX, holder)?;
        let channel_id = read_into(&run[3], Register::RAX, holder)?;

        Some((message_id, channel_id))
    })
}

pub fn kit_in(image: &MainImage, before: &[Instruction], after: &[Instruction]) -> Option<MenuKit> {
    let alloc_at = before.iter().rposition(is_direct_call)?;
    let alloc = before[alloc_at].near_branch64() as usize;
    let item_size = last_before(&before[..alloc_at], |instruction| {
        immediate_into(instruction, Register::ESI)
    })?;
    let url_at = before[..alloc_at].iter().rposition(is_slot_call)?;
    let search_url = slot_target(image, &before[url_at])?;
    let message = last_before(&before[..url_at], |instruction| {
        read_into(instruction, Register::RDI, Register::RSP)
    })?;

    let (message_id, channel_id) = id_fields(&before[..url_at], message)?;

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

    let push_at = (set_id_at..after.len()).find(|&at| is_direct_call(&after[at]))?;
    let push = after[push_at].near_branch64() as usize;

    let sections = pushes_into(after, push_at, push)?;
    let site_at =
        (push_at + 1..after.len()).find(|&at| pushes_into(after, at, push) == Some(sections))?;

    Some(MenuKit {
        site: after[site_at].ip() as usize,
        push,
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

fn decode_up_to(image: &MainImage, site: usize) -> Option<Vec<Instruction>> {
    let (start, code) = image.code_before(site, PROLOGUE_REACH)?;

    (0..SYNC_TRIES).find_map(|skip| {
        let instructions: Vec<Instruction> = decode(code.get(skip..)?, start + skip)
            .into_iter()
            .take_while(|instruction| (instruction.ip() as usize) < site)
            .collect();

        (instructions.last()?.next_ip() as usize == site).then_some(instructions)
    })
}

pub fn resolve(image: &MainImage) -> Option<MenuKit> {
    let search_keys = image.find_data(SEARCH_KEY);

    let mut found: Vec<MenuKit> = image
        .lea_references(&search_keys)
        .into_iter()
        .filter_map(|site| {
            let before = decode_up_to(image, site)?;
            let after = image.code(site, MENU_DECODE)?;

            kit_in(image, &before, decode(after, site).get(1..)?)
        })
        .collect();

    found.dedup();

    let [kit] = found[..] else {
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

fn add_section(kit: &MenuKit, sections: *mut u8, frame: *mut u8) {
    let Some(target) = target_of(kit, frame) else {
        return;
    };

    let entries = entries_for(target.message);

    if entries.is_empty() {
        return;
    }

    let window = unsafe { frame.add(kit.window).cast::<usize>().read() };
    let capacity = entries.len();
    let items = function::<AllocFn>(kit.alloc)(ITEM_ALIGN, kit.item_size * capacity);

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

    let mut section = Section {
        capacity,
        items,
        len,
    };

    function::<PushFn>(kit.push)(sections, &mut section);
}

#[unsafe(naked)]
extern "C" fn push_entry() {
    std::arch::naked_asm!(
        "lea rdx, [rsp + 8]",
        "jmp {detour}",
        detour = sym push_detour,
    )
}

extern "C-unwind" fn push_detour(sections: *mut u8, section: *mut Section, frame: *mut u8) {
    let Some(Some(kit)) = KIT.get() else {
        return;
    };

    let _ = catch_unwind(AssertUnwindSafe(|| add_section(kit, sections, frame)));

    function::<PushFn>(kit.push)(sections, section)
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
         (Message Logger)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        KIT.get_or_init(|| resolve(image))
            .map_or(Located::NotFound, |kit| Located::At(kit.site))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        if !matches!(KIT.get(), Some(Some(_))) {
            return Err(HookError::Unresolved { ip: target as u64 });
        }

        unsafe { InlineHook::redirect_direct_call(target, push_entry as *const u8) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let icons = MenuIcons::from_names(b"A Accessibility Pencil PencilSparkle Trash \0rest");

        assert_eq!(icons.id(MenuIcon::Edit), Some(2));
        assert_eq!(icons.id(MenuIcon::Delete), Some(4));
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
