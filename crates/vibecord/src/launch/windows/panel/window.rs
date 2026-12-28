mod button;
mod sidebar;

use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::{info, warn};
use vibecord_control::{
    MAX_LINE, PluginView, Request, Response,
    known::{call_timer, no_system_badge, platform_indicators},
};
use vibecord_proxy::Control;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, GetAvailableCoreWebView2BrowserVersionString,
        ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment, ICoreWebView2Settings3,
    },
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, WebMessageReceivedEventHandler,
    take_pwstr, wait_with_pump,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_DIFF,
            ScreenToClient, SetWindowRgn,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::{
            HiDpi::{GetDpiForWindow, GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
            Shell::{ITaskbarList3, TaskbarList},
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GW_OWNER,
                GetClientRect, GetCursorPos, GetForegroundWindow, GetWindow,
                GetWindowThreadProcessId, IsIconic, IsWindowVisible, MSG, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SW_HIDE,
                SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos,
                ShowWindow, TranslateMessage, WM_QUIT, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
                WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, HSTRING, Interface, PWSTR, w},
};

use super::{Event, call_time, handle, loading_quote, query, sync_state, update_state};

const PAGE: &str = concat!(
    include_str!("panel.html"),
    "<style>",
    include_str!("panel.css"),
    "</style>",
    "<script>",
    include_str!("panel.js"),
    "</script>"
);

pub fn runtime_version() -> windows::core::Result<String> {
    let mut version = PWSTR::null();

    unsafe { GetAvailableCoreWebView2BrowserVersionString(None, &mut version)? };

    Ok(take_pwstr(version))
}

fn belongs_to(window: HWND, pid: u32) -> bool {
    let mut owner = 0;

    unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };

    owner == pid
}

#[derive(Default)]
struct Search {
    pid: u32,
    area: i64,
    found: Option<HWND>,
}

unsafe extern "system" fn candidate(hwnd: HWND, state: LPARAM) -> BOOL {
    let search = unsafe { &mut *(state.0 as *mut Search) };
    let mut size = RECT::default();

    if belongs_to(hwnd, search.pid)
        && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
        && unsafe { GetWindow(hwnd, GW_OWNER) }.is_err()
        && unsafe { GetClientRect(hwnd, &mut size) }.is_ok()
        && size.right >= 320
        && size.bottom >= 240
    {
        let area = i64::from(size.right) * i64::from(size.bottom);

        if area > search.area {
            search.area = area;
            search.found = Some(hwnd);
        }
    }

    BOOL(1)
}

fn find(pid: u32) -> windows::core::Result<Option<HWND>> {
    let mut search = Search {
        pid,
        ..Default::default()
    };

    unsafe { EnumWindows(Some(candidate), LPARAM(&mut search as *mut Search as isize))? };

    Ok(search.found)
}

pub fn has_window(pid: u32) -> bool {
    matches!(find(pid), Ok(Some(_)))
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct PanelWindow(HWND);

impl Drop for PanelWindow {
    fn drop(&mut self) {
        if belongs_to(self.0, std::process::id()) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
}

struct Controller(ICoreWebView2Controller);

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Close() };
    }
}

fn environment(folder: &Path) -> webview2_com::Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
            let _ = tx.send(result.and_then(|_| env.ok_or_else(|| E_POINTER.into())));
            Ok(())
        }));

    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(None, &HSTRING::from(folder), None, &handler)?;
    }

    Ok(wait_with_pump(rx)??)
}

fn create(env: &ICoreWebView2Environment, parent: HWND) -> webview2_com::Result<Controller> {
    let (tx, rx) = mpsc::channel();
    let handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, view| {
            let _ = tx.send(result.and_then(|_| view.ok_or_else(|| E_POINTER.into())));
            Ok(())
        }));

    unsafe { env.CreateCoreWebView2Controller(parent, &handler)? };

    Ok(Controller(wait_with_pump(rx)??))
}

fn load(view: &ICoreWebView2) -> windows::core::Result<Receiver<Event>> {
    let (tx, rx) = mpsc::sync_channel(32);
    let mut token = 0;

    unsafe {
        let settings = view.Settings()?;

        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings
            .cast::<ICoreWebView2Settings3>()?
            .SetAreBrowserAcceleratorKeysEnabled(false)?;

        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;

        let mut initial = true;

        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut uri = PWSTR::null();

                    args.Uri(&mut uri)?;

                    let uri = take_pwstr(uri);
                    let bundled = uri.starts_with("data:text/html;charset=utf-8;base64,")
                        || uri == "about:blank";

                    args.SetCancel(!initial || !bundled)?;
                    initial = false;
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut source = PWSTR::null();
                    let mut message = PWSTR::null();

                    args.Source(&mut source)?;

                    if take_pwstr(source) == "about:blank" {
                        args.WebMessageAsJson(&mut message)?;

                        let message = take_pwstr(message);

                        if message.len() <= MAX_LINE
                            && let Ok(event) = serde_json::from_str(&message)
                        {
                            let _ = tx.try_send(event);
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.NavigateToString(&HSTRING::from(PAGE))?;
    }

    Ok(rx)
}

fn send(view: &ICoreWebView2, message: &Value) -> windows::core::Result<()> {
    unsafe { view.PostWebMessageAsJson(&HSTRING::from(message.to_string())) }
}

fn bounds(width: i32, height: i32, dpi: u32, open: bool, timer: bool) -> RECT {
    let scale = |n: i32| (n * dpi.max(96) as i32 + 48) / 96;
    let (w, h) = if open {
        (
            scale(880).min(width - scale(24)),
            scale(650).min(height - scale(24)),
        )
    } else {
        (scale(if timer { 184 } else { 100 }), scale(26))
    };

    let left = if open {
        (width - w) / 2
    } else {
        ((width - w) / 3).min(scale(225))
    };
    let top = if open { (height - h) / 2 } else { scale(3) };

    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Frame {
    width: i32,
    height: i32,
    dpi: u32,
    header: Option<i32>,
}

impl Frame {
    fn apply(self, panel: HWND) -> windows::core::Result<()> {
        let Self {
            width,
            height,
            dpi,
            header,
        } = self;
        let edge = (24 * dpi as i32 + 48) / 96;

        let left = if header.is_some() { -edge } else { 0 };

        unsafe {
            let frame = CreateRoundRectRgn(left, 0, width + 1, height + 1, edge, edge);

            if frame.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }

            if let Some(size) = header.filter(|size| *size > 0) {
                let close = CreateRectRgn(width - size, 0, width, size);
                let result = CombineRgn(Some(frame), Some(frame), Some(close), RGN_DIFF);
                let _ = DeleteObject(close.into());

                if result.0 == 0 {
                    let _ = DeleteObject(frame.into());

                    return Err(windows::core::Error::from_thread());
                }
            }

            if SetWindowRgn(panel, Some(frame), true) == 0 {
                let _ = DeleteObject(frame.into());

                return Err(windows::core::Error::from_thread());
            }
        }

        Ok(())
    }

    fn message(self) -> Value {
        let header = self
            .header
            .filter(|size| *size > 0)
            .map_or(49.0, |size| f64::from(size) * 96.0 / f64::from(self.dpi));
        json!({ "integrated": self.header.is_some(), "header": header })
    }
}

fn on_close_button(content: RECT, header: i32, point: POINT) -> bool {
    header > 0
        && (content.right - header..content.right).contains(&point.x)
        && (content.top..content.top + header).contains(&point.y)
}

fn pump(timeout: u32) -> bool {
    let mut msg = MSG::default();

    unsafe {
        MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);

        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }

            let _ = TranslateMessage(&msg);

            DispatchMessageW(&msg);
        }
    }

    true
}

#[derive(Default)]
struct Activity {
    plugins: Vec<PluginView>,
    label: String,
    devices: Value,
    updates: Value,
    sync: Value,
    taskbar: Option<ITaskbarList3>,
    badge_error: bool,
}

impl Activity {
    fn enabled(&self, id: &str) -> bool {
        self.plugins
            .iter()
            .any(|plugin| plugin.id == id && plugin.enabled && !plugin.faulted)
    }

    fn clear_badge(&mut self, parent: HWND) -> windows::core::Result<()> {
        unsafe {
            if self.taskbar.is_none() {
                let taskbar: ITaskbarList3 =
                    CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;

                taskbar.HrInit()?;
                self.taskbar = Some(taskbar);
            }

            if let Some(taskbar) = &self.taskbar {
                taskbar.SetOverlayIcon(parent, Default::default(), None)?;
            }
        }

        Ok(())
    }

    fn update(
        &mut self,
        control: &Control,
        view: &ICoreWebView2,
        parent: HWND,
        open: bool,
        refresh: bool,
        startup: bool,
    ) -> windows::core::Result<()> {
        if let Response::Plugins { plugins } = control.request(Request::List)
            && (refresh || self.plugins != plugins)
        {
            if open {
                send(view, &json!({ "plugins": plugins }))?;
            }

            self.plugins = plugins;
        }

        let call = query(control, call_timer::ID, call_timer::CALL);
        let time = call_time(&call, jiff::Timestamp::now().as_millisecond());
        let quote = startup
            .then(|| loading_quote(&self.plugins, std::process::id() as usize))
            .flatten();

        self.label = match (time.as_deref(), quote) {
            (Some(time), _) => format!("Vibecord    {time}"),
            (_, Some(quote)) => format!("Vibecord    {quote}"),
            _ => "Vibecord".to_owned(),
        };

        if open {
            send(view, &json!({ "call": time }))?;

            if let Response::About { about } = control.request(Request::About) {
                let updates = update_state(&about);

                if refresh || updates != self.updates {
                    send(view, &json!({ "update": updates }))?;
                    self.updates = updates;
                }

                let sync = sync_state(&about, jiff::Timestamp::now().as_millisecond());

                if refresh || sync != self.sync {
                    send(view, &json!({ "sync": sync }))?;
                    self.sync = sync;
                }
            }

            let devices = query(
                control,
                platform_indicators::ID,
                platform_indicators::RECENT_DEVICES,
            );

            if refresh || devices != self.devices {
                send(view, &json!({ "devices": devices }))?;
                self.devices = devices;
            }
        }

        if self.enabled(no_system_badge::ID)
            && !self.badge_error
            && let Err(error) = self.clear_badge(parent)
        {
            warn!(%error, "could not clear the taskbar overlay");
            self.badge_error = true;
        }

        Ok(())
    }
}

fn show(
    parent: HWND,
    pid: u32,
    env: &ICoreWebView2Environment,
    control: &Control,
    stop: &Receiver<()>,
) -> webview2_com::Result<()> {
    let panel = PanelWindow(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("vibecord"),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            1,
            1,
            Some(parent),
            None,
            None,
            None,
        )?
    });
    let controller = create(env, panel.0)?;
    let view = unsafe { controller.0.CoreWebView2()? };
    let messages = load(&view)?;
    let mut button = button::Button::new(parent)?;
    let mut layouts = sidebar::watch(parent, pid, panel.0);
    let mut sidebar: Option<sidebar::Sidebar> = None;
    let mut last_position = None;
    let mut last_frame = None;
    let mut next = Instant::now();
    let mut ready = false;
    let mut open = false;
    let mut panel_focused = false;
    let mut closing_until = Instant::now();
    let mut activity = Activity::default();
    let startup = Instant::now();

    while matches!(stop.try_recv(), Err(TryRecvError::Empty))
        && belongs_to(parent, pid)
        && belongs_to(panel.0, std::process::id())
        && pump(if open { 8 } else { 33 })
    {
        let mut refresh = false;
        let previously_open = open;

        if button.clicked() {
            open = !open;
            refresh = true;
        }

        for event in messages.try_iter() {
            match event {
                Event::Ready => {
                    ready = true;
                    info!("in-client panel ready");
                }

                Event::Close => open = false,

                change => {
                    if open && let Some(message) = handle(control, change) {
                        send(&view, &message)?;
                    }
                }
            }

            refresh = true;
        }

        if !ready || unsafe { IsIconic(parent).as_bool() || !IsWindowVisible(parent).as_bool() } {
            button.hide();

            if last_position.take().is_some() {
                let _ = unsafe { ShowWindow(panel.0, SW_HIDE) };
            }

            continue;
        }

        if layouts.has_changed().unwrap_or(false) {
            let layout = layouts.borrow_and_update().clone();

            if open
                && let Some(previous) = &sidebar
                && layout.as_ref().is_none_or(|current| {
                    current.searching || matches!((&previous.selected, &current.selected), (Some(old), Some(new)) if old != new)
                })
            {
                open = false;
            }

            sidebar = layout;
        }

        let foreground = unsafe { GetForegroundWindow() };

        if open
            && panel_focused
            && foreground == parent
            && let Some(layout) = &sidebar
        {
            let mut cursor = POINT::default();

            if unsafe {
                GetCursorPos(&mut cursor).is_ok() && ScreenToClient(parent, &mut cursor).as_bool()
            } && on_close_button(layout.content, layout.header, cursor)
            {
                open = false;
                closing_until = Instant::now() + Duration::from_millis(200);
                button.hide();
            }
        }

        panel_focused = foreground == panel.0;

        if !open && last_position.take().is_some() {
            unsafe {
                let _ = ShowWindow(panel.0, SW_HIDE);

                if panel_focused {
                    let _ = SetForegroundWindow(parent);
                }

                controller.0.SetIsVisible(false)?;
            }

            panel_focused = false;
        }

        let mut position = POINT::default();

        unsafe { ClientToScreen(parent, &mut position).ok()? };

        let closing = Instant::now() < closing_until;

        if closing {
            button.hide();
        } else if let Some(layout) = &sidebar {
            if let Some(entry) = &layout.entry {
                button.place(position, button::Location::Sidebar(entry), open)?;
            } else {
                button.hide();
            }
        }

        if refresh || Instant::now() >= next {
            activity.update(
                control,
                &view,
                parent,
                open,
                refresh,
                startup.elapsed() < Duration::from_secs(5),
            )?;
            next = Instant::now() + Duration::from_secs(1);
        }

        if sidebar.is_some() && !open {
            continue;
        }

        let mut size = RECT::default();
        unsafe {
            GetClientRect(parent, &mut size)?;

            let dpi = GetDpiForWindow(parent);

            if sidebar.is_none() && !closing {
                let extended = activity.label != "Vibecord";
                let mut rect = bounds(size.right, size.bottom, dpi, false, extended);

                if activity.label.len() > 25 {
                    rect.right = (rect.left + (dpi as i32 * 390 / 96)).min(size.right * 3 / 4);
                }

                button.place(
                    position,
                    button::Location::Title(rect, &activity.label),
                    open,
                )?;
            }

            if !open {
                continue;
            }

            let rect = sidebar.as_ref().map_or_else(
                || bounds(size.right, size.bottom, dpi, true, false),
                |layout| layout.content,
            );

            let frame = Frame {
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
                dpi: dpi.max(96),
                header: sidebar.as_ref().map(|layout| layout.header),
            };

            if last_position != Some((position, rect)) || last_frame != Some(frame) {
                if last_frame != Some(frame) {
                    frame.apply(panel.0)?;
                    send(&view, &frame.message())?;
                    controller.0.SetBounds(RECT {
                        right: frame.width,
                        bottom: frame.height,
                        ..Default::default()
                    })?;
                    last_frame = Some(frame);
                }

                SetWindowPos(
                    panel.0,
                    None,
                    position.x + rect.left,
                    position.y + rect.top,
                    frame.width,
                    frame.height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOZORDER,
                )?;
                controller.0.SetIsVisible(true)?;
                controller.0.NotifyParentWindowPositionChanged()?;
                last_position = Some((position, rect));
            }

            if !previously_open {
                panel_focused = SetForegroundWindow(panel.0).as_bool();
                send(&view, &json!({ "open": true }))?;
            }
        }
    }

    Ok(())
}

pub(super) fn run(
    client: &watch::Receiver<Option<u32>>,
    folder: &Path,
    control: Control,
    stop: Receiver<()>,
) -> webview2_com::Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };

    let _apartment = Apartment;
    let mut env = None;

    while matches!(stop.try_recv(), Err(TryRecvError::Empty)) {
        let pid = *client.borrow();

        if let Some(pid) = pid
            && let Some(parent) = find(pid)?
        {
            unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(parent)) };

            if env.is_none() {
                env = Some(environment(folder)?);
            }

            if let Some(env) = &env
                && belongs_to(parent, pid)
                && let Err(error) = show(parent, pid, env, &control, &stop)
                && belongs_to(parent, pid)
            {
                return Err(error);
            }
        }

        thread::sleep(Duration::from_millis(250));
    }

    Ok(())
}

#[cfg(test)]
mod tests;
