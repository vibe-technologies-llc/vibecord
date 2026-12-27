use std::{cell::Cell, ops::Range};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
            CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush, DC_BRUSH, DEFAULT_CHARSET,
            DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
            DeleteObject, DrawTextW, FW_NORMAL, FW_SEMIBOLD, FillRect, GetStockObject, HDC,
            InvalidateRect, NULL_PEN, Polygon, SRCCOPY, SelectObject, SetBkMode, SetDCBrushColor,
            SetPixelV, SetTextColor, SetWindowRgn, TRANSPARENT, UpdateWindow,
        },
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED},
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                BS_OWNERDRAW, CreateWindowExW, DefWindowProcW, GW_OWNER, GetCursorPos, GetWindow,
                GetWindowTextW, HMENU, IDC_HAND, LoadCursorW, PostMessageW, RegisterClassW,
                SW_HIDE, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
                SWP_SHOWWINDOW, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_STYLE, WM_COMMAND,
                WM_DRAWITEM, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
                WS_EX_TOOLWINDOW, WS_POPUP, WS_TABSTOP, WS_VISIBLE, WindowFromPoint,
            },
        },
    },
    core::{HSTRING, Result, w},
};

use super::{PanelWindow, sidebar::Entry};

pub(super) enum Location<'a> {
    Title(RECT, &'a str),
    Sidebar(&'a Entry),
}

const SURFACE: COLORREF = COLORREF(0x393332);
const MUTED: COLORREF = COLORREF(0xbfb2b0);

thread_local! {
    static CLICKED: Cell<bool> = const { Cell::new(false) };
    static SIDEBAR: Cell<bool> = const { Cell::new(false) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

fn hovered(hwnd: HWND) -> bool {
    let mut point = POINT::default();

    unsafe { GetCursorPos(&mut point).is_ok() && WindowFromPoint(point) == hwnd }
}

fn scale(hwnd: HWND, size: i32) -> i32 {
    (size * (unsafe { GetDpiForWindow(hwnd) } as i32).max(96) + 48) / 96
}

fn text(
    dc: HDC,
    hwnd: HWND,
    mut rect: RECT,
    size: i32,
    color: COLORREF,
    bold: bool,
    centered: bool,
) {
    let mut label = [0; 256];

    unsafe {
        let n = GetWindowTextW(hwnd, &mut label) as usize;
        let font = CreateFontW(
            -scale(hwnd, size),
            0,
            0,
            0,
            if bold { FW_SEMIBOLD } else { FW_NORMAL }.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            Default::default(),
            Default::default(),
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, font.into());

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);

        let align = if centered { DT_CENTER } else { DT_LEFT };

        DrawTextW(
            dc,
            &mut label[..n],
            &mut rect,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(dc, old_font);

        let _ = DeleteObject(font.into());
    }
}

fn icon(dc: HDC, hwnd: HWND, center: i32, color: COLORREF) {
    let points =
        [(0, 0), (5, 0), (9, 8), (13, 0), (18, 0), (11, 14), (7, 14)].map(|(x, y)| POINT {
            x: scale(hwnd, 9 + x),
            y: center + scale(hwnd, y) - scale(hwnd, 7),
        });

    unsafe {
        let pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));

        SetDCBrushColor(dc, color);

        let _ = Polygon(dc, &points);

        SelectObject(dc, brush);
        SelectObject(dc, pen);
    }
}

fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);

        FillRect(dc, &rect, brush);

        let _ = DeleteObject(brush.into());
    }
}

fn highlight(dc: HDC, rect: RECT, radius: i32, light: u32) {
    let shade = |level| COLORREF(SURFACE.0 + 0x010101 * level);

    fill(dc, rect, shade(light));

    let radius = radius
        .min((rect.bottom - rect.top) / 2)
        .min((rect.right - rect.left) / 2);
    let center = radius as f32 - 0.5;

    for y in 0..radius {
        for x in 0..radius {
            let distance = (center - x as f32).hypot(center - y as f32);
            let coverage = (radius as f32 + 0.5 - distance).clamp(0.0, 1.0);

            if coverage == 1.0 {
                break;
            }

            let color = shade((coverage * light as f32).round() as u32);

            for px in [rect.left + x, rect.right - 1 - x] {
                for py in [rect.top + y, rect.bottom - 1 - y] {
                    let _ = unsafe { SetPixelV(dc, px, py, color) };
                }
            }
        }
    }
}

fn paint(item: &DRAWITEMSTRUCT) {
    let width = item.rcItem.right;
    let height = item.rcItem.bottom;
    unsafe {
        let dc = CreateCompatibleDC(Some(item.hDC));
        let bitmap = CreateCompatibleBitmap(item.hDC, width, height);

        if !dc.is_invalid() && !bitmap.is_invalid() {
            let old = SelectObject(dc, bitmap.into());

            draw(dc, item);

            let _ = BitBlt(item.hDC, 0, 0, width, height, Some(dc), 0, 0, SRCCOPY);

            SelectObject(dc, old);
        } else {
            draw(item.hDC, item);
        }

        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
    }
}

fn draw(dc: HDC, item: &DRAWITEMSTRUCT) {
    let hwnd = item.hwndItem;
    let mut rect = item.rcItem;
    let active = ACTIVE.get() || item.itemState.0 & ODS_SELECTED.0 != 0;
    let hover = hovered(hwnd) || item.itemState.0 & ODS_FOCUS.0 != 0;
    let sidebar = SIDEBAR.get();

    let color = if active || hover {
        COLORREF(0xffffff)
    } else {
        MUTED
    };

    if sidebar {
        fill(dc, rect, SURFACE);
        rect.top += scale(hwnd, 2);

        if active || hover {
            highlight(dc, rect, scale(hwnd, 8), if active { 16 } else { 8 });
        }

        icon(dc, hwnd, (rect.top + rect.bottom) / 2, color);
        rect.left += scale(hwnd, 36);
        text(dc, hwnd, rect, 15, color, active, false);
    } else {
        let background = match (active, hover) {
            (true, _) => COLORREF(0x494342),
            (_, true) => COLORREF(0x413b3a),
            _ => COLORREF(0x242020),
        };

        fill(dc, rect, background);
        text(dc, hwnd, rect, 13, color, true, true);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if SIDEBAR.get() => {
            if let Ok(owner) = unsafe { GetWindow(hwnd, GW_OWNER) } {
                let _ = unsafe { PostMessageW(Some(owner), message, w, l) };
            }
            LRESULT(0)
        }

        WM_COMMAND if w.0 == 1 => {
            CLICKED.set(true);
            LRESULT(0)
        }

        WM_DRAWITEM if w.0 == 1 && l.0 != 0 => {
            paint(unsafe { &*(l.0 as *const DRAWITEMSTRUCT) });
            LRESULT(1)
        }

        _ => unsafe { DefWindowProcW(hwnd, message, w, l) },
    }
}

pub(super) struct Button {
    host: PanelWindow,
    control: HWND,
    placement: Option<(POINT, RECT)>,
    clip: Option<Range<i32>>,
    label: String,
    hovered: bool,
}

impl Button {
    pub fn new(parent: HWND) -> Result<Self> {
        let class = w!("VibecordSettingsButton");

        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_HAND)?,
                ..Default::default()
            });

            let host = PanelWindow(CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!("Vibecord"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                None,
                None,
            )?);
            let control = CreateWindowExW(
                Default::default(),
                w!("BUTTON"),
                w!("Vibecord"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0,
                0,
                1,
                1,
                Some(host.0),
                Some(HMENU(1 as _)),
                None,
                None,
            )?;

            Ok(Self {
                host,
                control,
                placement: None,
                clip: None,
                label: "Vibecord".to_owned(),
                hovered: false,
            })
        }
    }

    pub fn clicked(&self) -> bool {
        CLICKED.replace(false)
    }

    pub fn hide(&mut self) {
        if self.placement.take().is_some() {
            let _ = unsafe { ShowWindow(self.host.0, SW_HIDE) };
        }
    }

    pub fn place(&mut self, origin: POINT, location: Location<'_>, active: bool) -> Result<()> {
        let (rect, label, clip) = match location {
            Location::Title(rect, label) => (rect, label, None),

            Location::Sidebar(entry) => {
                let visible = entry.visible();

                if visible.is_empty() {
                    self.hide();
                    return Ok(());
                }
                (entry.bounds, "Vibecord", Some(visible))
            }
        };
        let resized = SIDEBAR.replace(clip.is_some()) != clip.is_some();
        let changed = ACTIVE.replace(active) != active;

        unsafe {
            if self.label != label {
                SetWindowTextW(self.control, &HSTRING::from(label))?;
                label.clone_into(&mut self.label);
            }

            if resized || self.placement != Some((origin, rect)) || self.clip != clip {
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;

                let size_changed = resized
                    || self.placement.is_none_or(|(_, old)| {
                        old.right - old.left != w || old.bottom - old.top != h
                    });

                if size_changed {
                    SetWindowPos(self.control, None, 0, 0, w, h, flags)?;
                }

                if size_changed || self.clip != clip {
                    let region = match &clip {
                        None => {
                            let edge = scale(self.control, 14);
                            Some(CreateRoundRectRgn(0, 0, w + 1, h + 1, edge, edge))
                        }

                        Some(span) if span.start > 0 || span.end < h => {
                            Some(CreateRectRgn(0, span.start, w, span.end))
                        }

                        Some(_) => None,
                    };

                    if SetWindowRgn(self.host.0, region, true) == 0
                        && let Some(region) = region
                    {
                        let _ = DeleteObject(region.into());
                    }

                    self.clip = clip;

                    let _ = InvalidateRect(Some(self.host.0), None, false);
                }

                SetWindowPos(
                    self.host.0,
                    None,
                    origin.x + rect.left,
                    origin.y + rect.top,
                    w,
                    h,
                    if self.placement.is_none() {
                        flags | SWP_SHOWWINDOW
                    } else if size_changed {
                        flags
                    } else {
                        flags | SWP_NOSIZE
                    },
                )?;
                self.placement = Some((origin, rect));
            }

            let hover = hovered(self.control);

            if changed || resized || self.hovered != hover {
                self.hovered = hover;

                let _ = InvalidateRect(Some(self.control), None, false);
                let _ = UpdateWindow(self.control);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_CLICK, GetWindowRect, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
    };

    use super::*;
    use crate::launch::windows::panel::window::WS_POPUP;

    fn check_highlight(hwnd: HWND) {
        use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};

        unsafe {
            let client = GetDC(Some(hwnd));
            let dc = CreateCompatibleDC(Some(client));
            let bitmap = CreateCompatibleBitmap(client, 220, 24);

            let old = SelectObject(dc, bitmap.into());
            let item = DRAWITEMSTRUCT {
                hDC: dc,
                hwndItem: hwnd,
                rcItem: RECT {
                    right: 220,
                    bottom: 24,
                    ..Default::default()
                },
                itemState: ODS_SELECTED,
                ..Default::default()
            };

            paint(&item);

            let top = scale(hwnd, 2);
            let selected = COLORREF(0x494342);

            assert_eq!(GetPixel(dc, 175, 0), SURFACE);
            assert_eq!(GetPixel(dc, 175, top), selected);

            for y in [top, 23] {
                assert_eq!(GetPixel(dc, 0, y), SURFACE);
                assert_eq!(GetPixel(dc, 219, y), SURFACE);
                assert!((1..scale(hwnd, 8)).any(|x| {
                    let pixel = GetPixel(dc, x, y);
                    pixel != SURFACE && pixel != selected
                }));
            }

            SelectObject(dc, old);

            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);

            ReleaseDC(Some(hwnd), client);
        }
    }

    fn check_clip(button: &mut Button, mut entry: Entry) {
        use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};

        let origin = POINT { x: -5000, y: -5000 };

        for (top, visible, clipped) in [(142, 20, 1), (900, 2, 20)] {
            entry.bounds.top = top;
            entry.bounds.bottom = top + 24;
            button
                .place(origin, Location::Sidebar(&entry), false)
                .unwrap();
            unsafe {
                let region = CreateRectRgn(0, 0, 0, 0);

                GetWindowRgn(button.host.0, region);

                assert!(PtInRegion(region, 100, visible).as_bool());
                assert!(!PtInRegion(region, 100, clipped).as_bool());

                let _ = DeleteObject(region.into());
            }
        }

        entry.bounds.top = 912;
        entry.bounds.bottom = 936;
        button
            .place(origin, Location::Sidebar(&entry), false)
            .unwrap();

        assert!(button.placement.is_none());
    }

    #[test]
    #[ignore = "requires a Windows desktop"]
    fn native_button_tracks_its_owner_and_sends_one_click() {
        let host = PanelWindow(
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("vibecord test"),
                    WS_POPUP,
                    -5000,
                    -5000,
                    900,
                    680,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap(),
        );
        let mut button = Button::new(host.0).unwrap();
        let rect = RECT {
            left: 100,
            top: 20,
            right: 190,
            bottom: 48,
        };

        for x in [-5000, -4500] {
            button
                .place(
                    POINT { x, y: -5000 },
                    Location::Title(rect, "Vibecord"),
                    false,
                )
                .unwrap();

            let mut placed = RECT::default();

            unsafe { GetWindowRect(button.control, &mut placed) }.unwrap();

            assert_eq!(placed.left, x + 100);
            assert_eq!(placed.right, x + 190);
        }

        let entry = Entry {
            bounds: RECT {
                left: 102,
                top: 436,
                right: 322,
                bottom: 460,
            },
            viewport: 156..912,
        };

        button
            .place(
                POINT { x: -5000, y: -5000 },
                Location::Sidebar(&entry),
                false,
            )
            .unwrap();

        let mut placed = RECT::default();

        unsafe { GetWindowRect(button.control, &mut placed) }.unwrap();

        assert_eq!(placed.bottom, -5000 + 460);

        unsafe { GetWindowRect(button.host.0, &mut placed) }.unwrap();

        assert_eq!(placed.bottom, -5000 + 460);

        let motion = WPARAM(120 << 16);
        let point = LPARAM(0x12345678);
        let mut message = MSG::default();

        unsafe {
            SendMessageW(button.control, WM_MOUSEWHEEL, Some(motion), Some(point));

            assert!(
                PeekMessageW(
                    &mut message,
                    Some(host.0),
                    WM_MOUSEWHEEL,
                    WM_MOUSEWHEEL,
                    PM_REMOVE
                )
                .as_bool()
            );
        }

        assert_eq!(message.wParam, motion);
        assert_eq!(message.lParam, point);
        assert!(!button.clicked());

        unsafe { SendMessageW(button.control, BM_CLICK, None, None) };

        assert!(button.clicked());
        assert!(!button.clicked());

        check_highlight(button.control);
        check_clip(&mut button, entry);
        button.hide();
    }
}
