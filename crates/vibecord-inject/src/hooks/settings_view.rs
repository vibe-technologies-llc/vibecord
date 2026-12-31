mod listing;
mod locate;
mod messages;
mod page;
mod rows;
#[cfg(unix)]
mod shaped;

use std::{
    collections::HashMap,
    ffi::c_void,
    panic::catch_unwind,
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use serde_json::Value;
use tracing::warn;
use vibecord_control::{AboutView, PluginView};

#[cfg(windows)]
use windows_sys::Win32::System::{
    Memory::{
        CFG_CALL_TARGET_INFO, MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
        SetProcessValidCallTargets, VirtualQuery,
    },
    SystemServices::PROCESS_MITIGATION_CONTROL_FLOW_GUARD_POLICY,
    Threading::{GetCurrentProcess, GetProcessMitigationPolicy, ProcessControlFlowGuardPolicy},
};

pub use self::{
    listing::search_lists_vibecord,
    locate::{ViewKit, resolve},
    messages::{MessageDefault, message_hash, static_default, static_id},
};
use self::{
    listing::{plugins, plugins_arrived, send_value},
    locate::SearchQuery,
    page::{GridCell, Page},
    rows::{
        RowText, inject_row, inject_vtable, opened_row, plugin_row, toggle_vtable, updates_row,
        updates_vtable,
    },
};
use super::{
    control_feed::settle_owed_redraw,
    ffi::{Original, function},
    frames::refresh_on_arrival,
    page_model::{self, Drawable, Item, PageLink, PageState, Role},
    text_field::{Handle, TextFieldKit},
    update_watch::{self, about},
};
use crate::hook::{HookError, InlineHook};
#[cfg(windows)]
use crate::patch::ExecBuffer;

const QUERY_MAX_LEN: usize = 256;
const OPENER: &str = "xdg-open";

static KIT: OnceLock<ViewKit> = OnceLock::new();
static TEXTS: Mutex<Option<HashMap<String, &'static RowText>>> = Mutex::new(None);
static QUERY: Mutex<String> = Mutex::new(String::new());
static SEARCH_ORIGINAL: Original<SearchFn> = Original::new();
static OPEN: Mutex<Option<String>> = Mutex::new(None);
static LINKS_READY: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static REFRESH: AtomicUsize = AtomicUsize::new(0);
#[cfg(unix)]
static PROVIDER_DATA: u8 = 1;

// All indirect calls into the injector must be valid Control Flow Guard
// targets on current Discord builds. The bridges live in a private RX page
// and keep the call ABI intact while tail-jumping to the Rust callback.
#[cfg(windows)]
static CALLBACK_BRIDGES: OnceLock<Result<CallbackBridges, CallbackTargetError>> = OnceLock::new();

#[cfg(windows)]
const CFG_ENABLED: u32 = 0x1;
#[cfg(windows)]
const CFG_CALL_TARGET_VALID: usize = 0x1;
#[cfg(windows)]
const CFG_CALL_TARGET_PROCESSED: usize = 0x2;
#[cfg(windows)]
const CFG_TARGET_ALIGNMENT: usize = 16;
#[cfg(windows)]
const RENDERER_BRIDGE_COUNT: usize = 4;
#[cfg(windows)]
const CALLBACK_BRIDGE_COUNT: usize = RENDERER_BRIDGE_COUNT + 6;
#[cfg(windows)]
const CALLBACK_BRIDGE_STRIDE: usize = 16;

#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
enum CallbackTargetError {
    #[error("querying the current process CFG policy failed (errno {errno})")]
    Policy { errno: i32 },
    #[error(
        "VirtualQuery for callback target {target:#x} returned {returned} bytes (errno {errno})"
    )]
    Query {
        target: usize,
        returned: usize,
        errno: i32,
    },
    #[error("callback target {target:#x} is not committed executable memory")]
    NotExecutable { target: usize },
    #[error("callback target {target:#x} is outside its queried memory region {base:#x}+{len:#x}")]
    OutsideRegion {
        target: usize,
        base: usize,
        len: usize,
    },
    #[error("too many CFG targets in the memory region at {base:#x}")]
    TooMany { base: usize },
    #[error("registering CFG targets in memory region {base:#x}+{len:#x} failed (errno {errno})")]
    Register { base: usize, len: usize, errno: i32 },
    #[error("CFG did not report callback target {target:#x} as processed")]
    Unprocessed { target: usize },
    #[error("building a private CFG bridge failed: {source}")]
    Bridge {
        #[source]
        source: HookError,
    },
}

#[cfg(windows)]
struct CallbackBridges {
    renderers: [usize; RENDERER_BRIDGE_COUNT],
}

#[cfg(windows)]
fn os_error() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

#[cfg(windows)]
fn renderer_targets() -> [usize; RENDERER_BRIDGE_COUNT] {
    [
        draw_combined as *const () as usize,
        draw_plugins as *const () as usize,
        draw_themes as *const () as usize,
        draw_about as *const () as usize,
    ]
}

#[cfg(windows)]
fn absolute_bridge(target: usize) -> [u8; CALLBACK_BRIDGE_STRIDE] {
    let mut bridge = [0x90; CALLBACK_BRIDGE_STRIDE];
    bridge[..2].copy_from_slice(&[0x48, 0xb8]); // mov rax, target
    bridge[2..10].copy_from_slice(&(target as u64).to_le_bytes());
    bridge[10..12].copy_from_slice(&[0xff, 0xe0]); // jmp rax
    bridge
}

#[cfg(windows)]
fn cfg_enabled() -> Result<bool, CallbackTargetError> {
    let mut policy = PROCESS_MITIGATION_CONTROL_FLOW_GUARD_POLICY::default();
    let queried = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessControlFlowGuardPolicy,
            std::ptr::addr_of_mut!(policy).cast(),
            std::mem::size_of_val(&policy),
        )
    };
    if queried == 0 {
        return Err(CallbackTargetError::Policy { errno: os_error() });
    }
    Ok(unsafe { policy.Anonymous.Flags } & CFG_ENABLED != 0)
}

#[cfg(windows)]
fn is_executable(protection: u32) -> bool {
    matches!(
        protection & 0xff,
        PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

#[cfg(windows)]
fn region_offset(target: usize, base: usize, len: usize) -> Result<usize, CallbackTargetError> {
    let Some(end) = base.checked_add(len) else {
        return Err(CallbackTargetError::OutsideRegion { target, base, len });
    };
    if !(base..end).contains(&target) {
        return Err(CallbackTargetError::OutsideRegion { target, base, len });
    }
    Ok((target - base) & !(CFG_TARGET_ALIGNMENT - 1))
}

#[cfg(windows)]
fn register_callback_bridge_targets(
    bridges: &[usize; CALLBACK_BRIDGE_COUNT],
) -> Result<(), CallbackTargetError> {
    if !cfg_enabled()? {
        return Ok(());
    }

    let mut information = MEMORY_BASIC_INFORMATION::default();
    let expected = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    let returned = unsafe { VirtualQuery(bridges[0] as *const c_void, &mut information, expected) };
    if returned != expected {
        return Err(CallbackTargetError::Query {
            target: bridges[0],
            returned,
            errno: (returned == 0).then(os_error).unwrap_or(0),
        });
    }
    if information.State != MEM_COMMIT || !is_executable(information.Protect) {
        return Err(CallbackTargetError::NotExecutable { target: bridges[0] });
    }

    let base = information.BaseAddress as usize;
    let len = information.RegionSize;
    let mut targets: Vec<CFG_CALL_TARGET_INFO> = bridges
        .iter()
        .copied()
        .map(|bridge| {
            region_offset(bridge, base, len).map(|offset| CFG_CALL_TARGET_INFO {
                Offset: offset,
                Flags: CFG_CALL_TARGET_VALID,
            })
        })
        .collect::<Result<_, _>>()?;
    let count = u32::try_from(targets.len()).map_err(|_| CallbackTargetError::TooMany { base })?;
    if unsafe {
        SetProcessValidCallTargets(
            GetCurrentProcess(),
            base as *const c_void,
            len,
            count,
            targets.as_mut_ptr(),
        )
    } == 0
    {
        return Err(CallbackTargetError::Register {
            base,
            len,
            errno: os_error(),
        });
    }
    if let Some(target) = targets
        .iter()
        .find(|target| target.Flags & CFG_CALL_TARGET_PROCESSED == 0)
    {
        return Err(CallbackTargetError::Unprocessed {
            target: base + target.Offset,
        });
    }
    Ok(())
}

#[cfg(windows)]
fn register_callback_bridges() -> Result<CallbackBridges, CallbackTargetError> {
    let renderers = renderer_targets();
    let callbacks = rows::callback_targets();
    let targets: [usize; CALLBACK_BRIDGE_COUNT] = std::array::from_fn(|index| {
        if index < RENDERER_BRIDGE_COUNT {
            renderers[index]
        } else {
            callbacks[index - RENDERER_BRIDGE_COUNT]
        }
    });
    let mut buffer =
        ExecBuffer::reserve_near(targets[0], CALLBACK_BRIDGE_STRIDE * CALLBACK_BRIDGE_COUNT)
            .map_err(|source| CallbackTargetError::Bridge { source })?;
    let base = buffer.as_ptr() as usize;
    let mut code = Vec::with_capacity(CALLBACK_BRIDGE_STRIDE * CALLBACK_BRIDGE_COUNT);
    for target in targets {
        code.extend_from_slice(&absolute_bridge(target));
    }
    buffer
        .seal(&code)
        .map_err(|source| CallbackTargetError::Bridge { source })?;
    let bridges = std::array::from_fn(|index| base + index * CALLBACK_BRIDGE_STRIDE);

    if let Err(error) = register_callback_bridge_targets(&bridges) {
        warn!(%error, "could not explicitly register Settings callback bridges; relying on default RX CFG targets");
    }
    if !rows::install_callback_bridges(std::array::from_fn(|index| {
        bridges[RENDERER_BRIDGE_COUNT + index]
    })) {
        return Err(CallbackTargetError::Bridge {
            source: HookError::Unresolved { ip: base as u64 },
        });
    }

    // Phoenix retains these code pointers for the process lifetime.
    std::mem::forget(buffer);
    Ok(CallbackBridges {
        renderers: std::array::from_fn(|index| bridges[index]),
    })
}

#[cfg(windows)]
fn callback_bridges() -> Option<&'static CallbackBridges> {
    CALLBACK_BRIDGES
        .get_or_init(register_callback_bridges)
        .as_ref()
        .ok()
}

pub fn kit() -> Option<ViewKit> {
    KIT.get().copied()
}

pub fn install_kit(kit: ViewKit) -> bool {
    #[cfg(windows)]
    if let Err(error) = CALLBACK_BRIDGES.get_or_init(register_callback_bridges) {
        warn!(%error, "not exposing Settings callbacks because the CFG bridge failed");
        return false;
    }

    let _ = KIT.set(kit);
    true
}

#[cfg(unix)]
pub fn provider(role: Role) -> Option<(usize, usize)> {
    KIT.get()?;

    let build: extern "C-unwind" fn() -> usize = match role {
        Role::Combined => build_combined,
        Role::Plugins => build_plugins,
        Role::Themes => build_themes,
        Role::About => build_about,
    };

    Some((
        &PROVIDER_DATA as *const u8 as usize,
        build as *const () as usize,
    ))
}

#[cfg(windows)]
fn renderer_index(role: Role) -> usize {
    match role {
        Role::Combined => 0,
        Role::Plugins => 1,
        Role::Themes => 2,
        Role::About => 3,
    }
}

#[cfg(windows)]
pub fn renderer(role: Role) -> Option<usize> {
    KIT.get()?;
    callback_bridges().map(|bridges| bridges.renderers[renderer_index(role)])
}

pub fn links_ready() -> bool {
    LINKS_READY.load(Ordering::Acquire)
}

pub fn enable_links() {
    LINKS_READY.store(true, Ordering::Release);
}

pub fn install_refresh(refresh: usize) {
    REFRESH.store(refresh, Ordering::Release);
}

type Refresh = extern "C-unwind" fn(*mut c_void);

pub fn refresh_window(window: *mut c_void) {
    let refresh = REFRESH.load(Ordering::Acquire);

    if refresh != 0 && !window.is_null() {
        function::<Refresh>(refresh)(window);
    }
}

pub fn close_plugin(window: *mut c_void) {
    *OPEN.lock() = None;

    refresh_window(window);
}

pub fn redraw() {
    let refresh = REFRESH.load(Ordering::Acquire);
    let window = WINDOW.load(Ordering::Acquire);

    if refresh != 0 && window != 0 {
        function::<Refresh>(refresh)(window as *mut c_void);
    }
}

fn open_path(path: &std::path::Path) {
    let spawned = Command::new(OPENER)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    match spawned {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }

        Err(error) => {
            warn!(%error, path = %path.display(), "opening a path from the vibecord page failed")
        }
    }
}

pub fn follow(url: &str) -> bool {
    let Some(link) = PageLink::parse(url) else {
        return false;
    };

    match link {
        PageLink::Plugins => *OPEN.lock() = None,
        PageLink::Plugin(id) => *OPEN.lock() = Some(id),

        PageLink::OpenConfig => {
            if let Some(about) = about() {
                open_path(&about.config_file);
            }
        }

        PageLink::OpenData => {
            if let Some(about) = about() {
                open_path(&about.data_dir);
            }
        }

        PageLink::Update => update_watch::request_update(),

        PageLink::SetNumber { plugin, key, value } => send_value(&plugin, &key, Value::from(value)),
    }

    true
}

pub fn query() -> String {
    QUERY.lock().clone()
}

pub fn searching() -> bool {
    !QUERY.lock().trim().is_empty()
}

#[repr(C)]
struct StrParts {
    ptr: *const u8,
    len: usize,
}

type AsStr = extern "C-unwind" fn(*const u8) -> StrParts;

fn read_query(query: SearchQuery, settings: *const u8) -> Option<String> {
    let parts = function::<AsStr>(query.as_str)(unsafe { settings.add(query.offset) });

    if parts.ptr.is_null() || parts.len > QUERY_MAX_LEN {
        return None;
    }

    let bytes = unsafe { std::slice::from_raw_parts(parts.ptr, parts.len) };

    Some(String::from_utf8_lossy(bytes).into_owned())
}

type SearchFn = extern "C-unwind" fn(*mut u8, *const u8, usize, usize, usize, usize) -> *mut u8;

extern "C-unwind" fn search_detour(
    out: *mut u8,
    settings: *const u8,
    cx: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
) -> *mut u8 {
    if let Some(search) = KIT.get().and_then(|kit| kit.search)
        && !settings.is_null()
        && let Ok(Some(query)) = catch_unwind(|| read_query(search.query, settings))
    {
        let mut current = QUERY.lock();

        if *current != query {
            *current = query;
            *OPEN.lock() = None;
        }
    }

    let original = SEARCH_ORIGINAL.get();

    original(out, settings, cx, fourth, fifth, sixth)
}

pub unsafe fn install_search(target: *mut u8) -> Result<InlineHook, HookError> {
    unsafe {
        InlineHook::install_with(target, search_detour as *const u8, |trampoline| {
            SEARCH_ORIGINAL.set(trampoline as usize);
        })
    }
}

#[cfg(unix)]
type DrawFn = extern "C-unwind" fn(*mut u8, *mut c_void, *mut c_void, *mut c_void);

#[cfg(unix)]
extern "C-unwind" fn build_combined() -> usize {
    draw_combined as DrawFn as usize
}

#[cfg(unix)]
extern "C-unwind" fn build_plugins() -> usize {
    draw_plugins as DrawFn as usize
}

#[cfg(unix)]
extern "C-unwind" fn build_themes() -> usize {
    draw_themes as DrawFn as usize
}

#[cfg(unix)]
extern "C-unwind" fn build_about() -> usize {
    draw_about as DrawFn as usize
}

extern "C-unwind" fn draw_combined(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Combined, out, view, window, cx);
}

extern "C-unwind" fn draw_plugins(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Plugins, out, view, window, cx);
}

extern "C-unwind" fn draw_themes(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::Themes, out, view, window, cx);
}

extern "C-unwind" fn draw_about(
    out: *mut u8,
    view: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) {
    draw(Role::About, out, view, window, cx);
}

fn draw(role: Role, out: *mut u8, _view: *mut c_void, window: *mut c_void, cx: *mut c_void) {
    let Some(kit) = KIT.get().copied() else {
        return;
    };

    WINDOW.store(window as usize, Ordering::Release);

    let app = unsafe { *cx.cast::<*mut c_void>() };
    let listing = catch_unwind(plugins).unwrap_or_default();

    settle_owed_redraw();

    if listing.is_none() {
        refresh_on_arrival(window, plugins_arrived);
    }

    let plugins = listing.unwrap_or_default();
    let sidebar_query = QUERY.lock().clone();
    let open = OPEN.lock().clone();

    let mut page = Page::new(kit, app, window);

    page.open_column();

    let can = Drawable {
        headings: kit.heading.is_some(),
        grid: kit.flex.is_some() && kit.into_element.is_some() && links_ready(),
        text_fields: kit.text_field.is_some(),
    };

    let search = page_model::has_search_field(role, &plugins, open.as_deref(), can)
        .then(|| page.plugin_search())
        .flatten();
    let typed = search.as_ref().map(|(_, _, typed)| typed.as_str());
    let query = page_model::page_query(typed, sidebar_query);
    let field = search.as_ref().map(|(fields, handle, _)| (*fields, handle));
    let about = about();

    let items = page_model::layout(&PageState {
        role,
        plugins: &plugins,
        query: &query,
        open: open.as_deref(),
        about: about.as_deref(),
        can,
    });

    for item in items {
        draw_item(&mut page, item, &plugins, about.as_deref(), field);
    }

    page.finish(out);
}

fn draw_item(
    page: &mut Page,
    item: Item,
    plugins: &[PluginView],
    about: Option<&AboutView>,
    field: Option<(TextFieldKit, &Handle)>,
) {
    match item {
        Item::Heading(text) => {
            if let Some(heading) = page.kit.heading {
                page.add_heading(heading, &text);
            }
        }

        Item::SpacedHeading(text) => page.add_spaced_heading(&text),

        Item::BackHeading(text) => {
            if let Some(heading) = page.kit.heading {
                page.add_heading_with_back(heading, &text);
            }
        }

        Item::Note(line) => {
            if let Some(heading) = page.kit.heading {
                page.add_heading(heading, line);
            }
        }

        Item::StatusHeading => {
            if let Some(heading) = page.kit.heading {
                page.add_heading(
                    heading,
                    &page_model::status_heading(about, plugins, now_ms()),
                );
            }
        }

        Item::InjectSwitch { enabled } => page.add_row(enabled, inject_row(), inject_vtable()),

        Item::UpdatesSwitch(update) => {
            page.add_row(update.automatic, updates_row(update), updates_vtable());
        }

        Item::SearchField => page.add_search_field(field),

        Item::PluginRow(index) => {
            let plugin = &plugins[index];

            page.add_row(
                page_model::switched_on(plugin),
                plugin_row(index, plugin),
                toggle_vtable(),
            );
        }

        Item::OpenedRow(index) => {
            let plugin = &plugins[index];

            page.add_row(
                page_model::switched_on(plugin),
                opened_row(index, plugin),
                toggle_vtable(),
            );
        }

        Item::GridRow(row) => {
            let Some((flex, into_element)) = page.kit.flex.zip(page.kit.into_element) else {
                return;
            };

            let cells: Vec<GridCell> = row
                .into_iter()
                .map(|index| GridCell {
                    checked: page_model::switched_on(&plugins[index]),
                    text: plugin_row(index, &plugins[index]),
                })
                .collect();

            page.add_grid_row(page.kit.heading, flex, into_element, &cells);
        }

        Item::Setting { plugin, setting } => page.add_setting(&plugins[plugin], setting),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}
