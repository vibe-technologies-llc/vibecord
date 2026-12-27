use std::{
    ops::Range,
    thread,
    time::{Duration, Instant},
};

use tokio::sync::watch;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            Variant::VARIANT,
        },
        UI::{
            Accessibility::{
                CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
                TreeScope_Children, TreeScope_Descendants, UIA_BoundingRectanglePropertyId,
                UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
                UIA_NamePropertyId, UIA_PaneControlTypeId, UIA_SelectionItemIsSelectedPropertyId,
                UIA_TabItemControlTypeId, UIA_WindowControlTypeId,
            },
            HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{IsIconic, IsWindowVisible, PostMessageW, WM_NULL},
        },
    },
    core::Result,
};

use super::{Apartment, belongs_to};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sidebar {
    pub entry: Option<Entry>,
    pub content: RECT,
    pub header: i32,
    pub selected: Option<String>,
    pub searching: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    pub bounds: RECT,
    pub viewport: Range<i32>,
}

impl Entry {
    pub fn visible(&self) -> Range<i32> {
        let start = self.bounds.top.max(self.viewport.start);
        let end = self.bounds.bottom.min(self.viewport.end);
        (start - self.bounds.top)..(end - self.bounds.top)
    }

    fn move_to(&mut self, top: i32) {
        self.bounds.bottom += top - self.bounds.top;
        self.bounds.top = top;
    }
}

struct Tab {
    name: String,
    bounds: RECT,
}

fn relative(mut rect: RECT, origin: POINT) -> RECT {
    rect.top -= origin.y;
    rect.bottom -= origin.y;
    rect.left -= origin.x;
    rect.right -= origin.x;
    rect
}

fn valid_pane(search: RECT, pane: RECT) -> bool {
    let line = search.bottom - search.top;

    line >= 20
        && search.right - search.left >= line * 3
        && search.right <= pane.left
        && search.top >= pane.top
        && search.bottom <= pane.bottom
        && pane.right - pane.left >= 340
        && pane.bottom - pane.top >= 240
}

fn pane_bounds(search: RECT, dialog: RECT, pane: Option<RECT>) -> Option<RECT> {
    let line = search.bottom - search.top;

    if line < 20 || search.left < dialog.left || search.left - dialog.left > line * 3 {
        return None;
    }

    if let Some(pane) = pane.filter(|pane| valid_pane(search, *pane)) {
        return Some(pane);
    }

    let border = (line / 30).max(1);
    let fallback = RECT {
        left: search.right + line / 2,
        top: dialog.top + line * 5 / 4,
        right: dialog.right - border,
        bottom: dialog.bottom - border,
    };
    valid_pane(search, fallback).then_some(fallback)
}

fn entry(search: RECT, pane: RECT, tabs: &[Tab]) -> Option<Entry> {
    let phoenix = tabs
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case("Phoenix"))?
        .bounds;
    let line = search.bottom - search.top;
    let height = phoenix.bottom - phoenix.top;

    if phoenix.right > pane.left
        || phoenix.right - phoenix.left < line * 3
        || !(line * 4 / 5..=line * 6 / 5).contains(&height)
    {
        return None;
    }

    let bounds = RECT {
        top: phoenix.bottom,
        bottom: phoenix.bottom + height * 2 / 3,
        ..phoenix
    };

    if tabs.iter().any(|tab| {
        let other = tab.bounds;
        other.left < bounds.right
            && other.right > bounds.left
            && other.top >= bounds.top
            && other.top < bounds.bottom
            && other.bottom > other.top
    }) {
        return None;
    }

    Some(Entry {
        bounds,
        viewport: (search.bottom + (line / 12).max(1))..pane.bottom,
    })
}

fn page(mut pane: RECT, dialog: RECT, line: i32) -> (RECT, i32) {
    let border = (line / 30).max(1);
    let header = pane.top - dialog.top - border;

    if (line / 2..=line * 2).contains(&header)
        && dialog.left < pane.left
        && dialog.right >= pane.right
    {
        pane.top -= header;
        (pane, header)
    } else {
        (pane, 0)
    }
}

#[derive(Default)]
struct Motion {
    last_change: Option<Instant>,
}

impl Motion {
    fn moving(&self, now: Instant) -> bool {
        self.last_change
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(85))
    }

    fn interval(&self, now: Instant) -> Duration {
        if self.moving(now) {
            Duration::from_micros(1500)
        } else {
            Duration::from_millis(8)
        }
    }
}

struct Tracking {
    phoenix: IUIAutomationElement,
    layout: Sidebar,
    checked: Instant,
    motion: Motion,
}

impl Tracking {
    fn sample(&mut self, hwnd: HWND, now: Instant) -> Option<Sidebar> {
        let row = self.layout.entry.as_mut()?;
        let mut origin = POINT::default();

        let bounds = unsafe {
            ClientToScreen(hwnd, &mut origin).ok().ok()?;
            relative(self.phoenix.CurrentBoundingRectangle().ok()?, origin)
        };

        if bounds.left != row.bounds.left
            || bounds.right != row.bounds.right
            || bounds.bottom <= bounds.top
        {
            return None;
        }

        if bounds.bottom != row.bounds.top {
            row.move_to(bounds.bottom);
            self.motion.last_change = Some(now);
        }

        let age = now.duration_since(self.checked);

        if age >= Duration::from_millis(110) && !self.motion.moving(now) {
            return None;
        }
        Some(self.layout.clone())
    }
}

struct Observer {
    automation: IUIAutomation,
    rows: IUIAutomationCacheRequest,
    tracking: Option<Tracking>,
}

impl Observer {
    fn new() -> Result<Self> {
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let rows = automation.CreateCacheRequest()?;

            rows.AddProperty(UIA_NamePropertyId)?;
            rows.AddProperty(UIA_BoundingRectanglePropertyId)?;
            rows.AddProperty(UIA_SelectionItemIsSelectedPropertyId)?;

            Ok(Self {
                automation,
                rows,
                tracking: None,
            })
        }
    }

    fn locate(&mut self, hwnd: HWND) -> Result<Option<Sidebar>> {
        let now = Instant::now();

        if let Some(tracking) = self.tracking.as_mut()
            && let Some(layout) = tracking.sample(hwnd, now)
        {
            return Ok(Some(layout));
        }

        self.tracking = None;

        let mut origin = POINT::default();
        let condition = |kind: UIA_CONTROLTYPE_ID| unsafe {
            self.automation
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))
        };

        unsafe {
            ClientToScreen(hwnd, &mut origin).ok()?;

            let root = self.automation.ElementFromHandle(hwnd)?;
            let dialog =
                root.FindFirst(TreeScope_Children, &condition(UIA_WindowControlTypeId)?)?;
            let dialog_bounds = relative(dialog.CurrentBoundingRectangle()?, origin);
            let pane = dialog
                .FindFirst(TreeScope_Children, &condition(UIA_PaneControlTypeId)?)
                .and_then(|pane| pane.CurrentBoundingRectangle())
                .ok()
                .map(|rect| relative(rect, origin));
            let edits =
                dialog.FindAll(TreeScope_Descendants, &condition(UIA_EditControlTypeId)?)?;
            let mut fields = None;

            for index in 0..edits.Length()?.min(16) {
                let edit = edits.GetElement(index)?;
                let search = relative(edit.CurrentBoundingRectangle()?, origin);

                if let Some(content) = pane_bounds(search, dialog_bounds, pane) {
                    fields = Some((search, content, edit.CurrentHasKeyboardFocus()?.as_bool()));
                    break;
                }
            }

            let Some((search, content, searching)) = fields else {
                return Ok(None);
            };

            let rows = dialog.FindAllBuildCache(
                TreeScope_Descendants,
                &condition(UIA_TabItemControlTypeId)?,
                &self.rows,
            )?;
            let mut phoenix = None;
            let mut selected = None;
            let mut tabs = Vec::new();

            for index in 0..rows.Length()?.min(96) {
                let item = rows.GetElement(index)?;
                let bounds = relative(item.CachedBoundingRectangle()?, origin);

                if bounds.left < dialog_bounds.left
                    || bounds.right > content.left
                    || bounds.right <= bounds.left
                {
                    continue;
                }

                let name = item.CachedName()?.to_string().trim().to_owned();

                if item
                    .GetCachedPropertyValue(UIA_SelectionItemIsSelectedPropertyId)
                    .is_ok_and(|value| bool::try_from(&value).unwrap_or(false))
                {
                    selected = Some(name.clone());
                }

                if name.eq_ignore_ascii_case("Phoenix") {
                    phoenix = Some(item);
                }

                tabs.push(Tab { name, bounds });
            }

            if (tabs.is_empty() && !searching) || (pane != Some(content) && phoenix.is_none()) {
                return Ok(None);
            }

            let entry = if searching {
                None
            } else {
                entry(search, content, &tabs)
            };
            let (content, header) = page(content, dialog_bounds, search.bottom - search.top);

            let layout = Sidebar {
                entry,
                content,
                header,
                selected,
                searching,
            };

            if let Some(phoenix) = phoenix
                && layout.entry.is_some()
            {
                self.tracking = Some(Tracking {
                    phoenix,
                    layout: layout.clone(),
                    checked: now,
                    motion: Motion::default(),
                });
            }
            Ok(Some(layout))
        }
    }
}

pub(super) fn watch(hwnd: HWND, pid: u32, panel: HWND) -> watch::Receiver<Option<Sidebar>> {
    let address = hwnd.0 as usize;
    let wake = panel.0 as usize;
    let (tx, rx) = watch::channel(None);

    let _ = thread::Builder::new()
        .name("vibecord-sidebar".into())
        .spawn(move || -> Result<()> {
            let hwnd = HWND(address as _);

            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
                SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd));
            }

            let _apartment = Apartment;
            let mut observer = Observer::new()?;

            while !tx.is_closed() && belongs_to(hwnd, pid) {
                let started = Instant::now();
                let visible =
                    unsafe { !IsIconic(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() };
                let layout = visible
                    .then(|| observer.locate(hwnd).ok().flatten())
                    .flatten();

                let interval = if !visible {
                    observer.tracking = None;
                    Duration::from_millis(300)
                } else if layout.is_none() {
                    Duration::from_millis(140)
                } else if let Some(tracking) = &observer.tracking {
                    tracking.motion.interval(started)
                } else {
                    Duration::from_millis(24)
                };

                if *tx.borrow() != layout {
                    if tx.send(layout).is_err() {
                        break;
                    }

                    let _ = unsafe {
                        PostMessageW(Some(HWND(wake as _)), WM_NULL, WPARAM(0), LPARAM(0))
                    };
                }

                thread::sleep(
                    interval
                        .saturating_sub(started.elapsed())
                        .max(Duration::from_micros(500)),
                );
            }

            Ok(())
        });

    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn tab(name: &str, y: i32) -> Tab {
        Tab {
            name: name.to_owned(),
            bounds: rect(102, y, 220, 36),
        }
    }

    fn layout(tabs: &[Tab]) -> Option<Entry> {
        entry(rect(141, 115, 180, 38), rect(339, 75, 1145, 837), tabs)
    }

    #[test]
    fn polling_speeds_up_only_while_the_native_tab_is_moving() {
        let start = Instant::now();
        let mut motion = Motion::default();

        let idle = motion.interval(start);

        assert!(idle >= Duration::from_millis(7));

        motion.last_change = Some(start);

        assert!(motion.interval(start) < Duration::from_millis(2));

        let next = start + Duration::from_millis(70);

        motion.last_change = Some(next);

        assert!(motion.interval(next + Duration::from_millis(50)) < idle);
        assert_eq!(motion.interval(next + Duration::from_millis(100)), idle);
    }

    #[test]
    fn only_extend_the_page_over_a_matching_settings_header() {
        let pane = rect(514, 122, 1145, 837);

        assert_eq!(
            page(pane, rect(260, 72, 1400, 888), 38),
            (rect(514, 73, 1145, 886), 49)
        );
        assert_eq!(page(pane, rect(0, 0, 1920, 1032), 38), (pane, 0));
        assert_eq!(page(pane, pane, 38), (pane, 0));
        assert!(valid_pane(rect(316, 162, 180, 38), pane));
        assert!(!valid_pane(rect(111, 130, 80, 38), pane));
        assert!(!valid_pane(rect(111, 930, 180, 38), pane));
    }

    #[test]
    fn the_entry_follows_phoenix_and_leaves_the_following_tab_clickable() {
        for y in [600, 400, 171, 260, 400] {
            let tabs = [
                tab("Notifications", y - 200),
                tab("Nitro", y - 113),
                tab("Phoenix", y),
                tab("Registrierte Spiele", y + 87),
            ];
            let row = layout(&tabs).unwrap();

            assert_eq!(row.bounds, rect(102, y + 36, 220, 24));
            assert!(row.bounds.bottom < y + 65);
        }
    }

    #[test]
    fn sidebar_search_still_works_with_extra_edits_or_a_different_content_pane() {
        let dialog = rect(85, 25, 1400, 888);
        let search = rect(141, 115, 180, 38);
        let games = rect(339, 195, 1145, 717);

        assert!(pane_bounds(rect(451, 154, 220, 38), dialog, Some(games)).is_none());

        let pane = pane_bounds(search, dialog, Some(games)).unwrap();

        assert_eq!(pane_bounds(search, dialog, None), Some(pane));
        assert!(entry(search, pane, &[tab("Phoenix", 400)]).is_some());
    }

    #[test]
    fn registered_games_can_expand_or_change_roles_without_removing_the_entry() {
        let mut tabs = vec![tab("Phoenix", 15), tab("Registrierte Spiele", 102)];

        let expected = layout(&tabs).unwrap();

        assert_eq!(expected.bounds.bottom, 75);

        tabs[1].bounds = rect(98, 102, 228, 108);
        tabs.push(Tab {
            name: "Aktuelles Spiel".into(),
            bounds: rect(119, 138, 203, 36),
        });
        tabs.push(Tab {
            name: "Hinzugefügte Spiele".into(),
            bounds: rect(119, 174, 203, 36),
        });

        assert_eq!(layout(&tabs), Some(expected.clone()));

        tabs.remove(1);

        assert_eq!(layout(&tabs), Some(expected.clone()));
        assert_eq!(layout(&tabs[..1]), Some(expected));
    }

    #[test]
    fn never_use_an_unrelated_gap_or_cover_a_clipped_or_expanded_row() {
        for tabs in [
            [tab("Notifications", 400), tab("Nitro", 487)],
            [tab("Phoenix", 400), tab("Subsection", 440)],
        ] {
            assert!(layout(&tabs).is_none());
        }

        let mut clipped = tab("Phoenix", 155);

        clipped.bounds.bottom = 165;

        assert!(layout(&[clipped, tab("Games", 216)]).is_none());
    }

    #[test]
    fn scrolling_clips_only_the_part_outside_the_viewport_and_never_accumulates_drift() {
        let mut entry = layout(&[tab("Phoenix", 400), tab("Games", 487)]).unwrap();

        let initial = entry.clone();
        let viewport = entry.viewport.clone();

        for _ in 0..50 {
            entry.move_to(viewport.start - 20);

            assert_eq!(entry.visible(), 20..24);

            entry.move_to(viewport.start - 24);

            assert!(entry.visible().is_empty());

            entry.move_to(viewport.end - 12);

            assert_eq!(entry.visible(), 0..12);

            entry.move_to(viewport.end);

            assert!(entry.visible().is_empty());

            entry.move_to(initial.bounds.top);

            assert_eq!(entry, initial);
        }
    }

    #[test]
    fn discord_keeps_its_heading_at_multiple_scales_and_negative_screen_coordinates() {
        for scale in [1, 2, 3] {
            let origin = POINT { x: -1920, y: 0 };
            let mut tabs = [tab("Phoenix", 400), tab("Game settings", 487)];

            for tab in &mut tabs {
                tab.bounds = relative(
                    rect(
                        -1920 + 102 * scale,
                        tab.bounds.top * scale,
                        220 * scale,
                        36 * scale,
                    ),
                    origin,
                );
            }

            let search = rect(141 * scale, 115 * scale, 180 * scale, 38 * scale);
            let pane = rect(339 * scale, 75 * scale, 1145 * scale, 837 * scale);

            let row = entry(search, pane, &tabs).unwrap();

            assert_eq!(row.bounds.top, 436 * scale);
            assert!(row.bounds.bottom < 465 * scale);
            assert_eq!(row.bounds.left, 102 * scale);
        }
    }
}
