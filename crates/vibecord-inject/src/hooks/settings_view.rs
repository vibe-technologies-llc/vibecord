mod listing;
mod locate;
mod messages;
mod page;
mod rows;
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
        INJECT_VTABLE, RowText, TOGGLE_VTABLE, UPDATES_VTABLE, inject_row, opened_row, plugin_row,
        updates_row,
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
static PROVIDER_DATA: u8 = 1;

pub fn kit() -> Option<ViewKit> {
    KIT.get().copied()
}

pub fn install_kit(kit: ViewKit) {
    let _ = KIT.set(kit);
}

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

type DrawFn = extern "C-unwind" fn(*mut u8, *mut c_void, *mut c_void, *mut c_void);

extern "C-unwind" fn build_combined() -> usize {
    draw_combined as DrawFn as usize
}

extern "C-unwind" fn build_plugins() -> usize {
    draw_plugins as DrawFn as usize
}

extern "C-unwind" fn build_themes() -> usize {
    draw_themes as DrawFn as usize
}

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

        Item::InjectSwitch { enabled } => page.add_row(enabled, inject_row(), &INJECT_VTABLE),

        Item::UpdatesSwitch(update) => {
            page.add_row(update.automatic, updates_row(update), &UPDATES_VTABLE);
        }

        Item::SearchField => page.add_search_field(field),

        Item::PluginRow(index) => {
            let plugin = &plugins[index];

            page.add_row(
                page_model::switched_on(plugin),
                plugin_row(index, plugin),
                &TOGGLE_VTABLE,
            );
        }

        Item::OpenedRow(index) => {
            let plugin = &plugins[index];

            page.add_row(
                page_model::switched_on(plugin),
                opened_row(index, plugin),
                &TOGGLE_VTABLE,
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

            page.add_grid_row(flex, into_element, &cells);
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
