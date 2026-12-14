use std::{
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::{frames, plugin_switches};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const PLUGIN: &str = "code-block-button";
const DETECT_LANGUAGE: &str = "detect_language";
const TOGGLE: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? 00 00 48 89 fd 48 85 d2 \
                      0f 84 ? ? ? ? 4d 89 c7 49 89 d4 49 89 f5 41 0f b6 c1 \
                      48 8d 15 ? ? ? ? 4c 8b 04 c2 48 8d 15 ? ? ? ? 44 0f b6 0c 10";
const TOGGLE_MARKERS_AT: usize = 0x2a;
const TOGGLE_LENGTHS_AT: usize = 0x35;
const STATE_TAIL: &str = "50 41 0f b6 c0 4c 8d 05 ? ? ? ? 46 0f b6 0c 00 4c 8d 05 ? ? ? ? \
                          4d 8b 04 c0 e8 ? ? ? ? 3c 02 0f 95 c0 59 c3";
const STATE_MARKERS_AT: usize = 0x11;
const STATE_HEAD: &str = "48 89 d0 48 39 ca 48 89 ca 48 0f 42 d0";
const STATE_SEARCH: usize = 0x80;
const LEA_LEN: usize = 7;
const LEA_DISPLACEMENT_AT: usize = 3;
const WORD: usize = size_of::<usize>();

const MARKERS: [&[u8]; 6] = [b"**", b"*", b"__", b"~~", b"`", b"||"];
const CODE: u8 = 4;
const NO_EDIT: usize = usize::MAX;

static MARKUP: OnceLock<Option<Markup>> = OnceLock::new();
static TOGGLE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static STATE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Edit {
    capacity: usize,
    text: *mut u8,
    len: usize,
    start: usize,
    end: usize,
}

type ToggleFn = extern "C-unwind" fn(*mut Edit, *const u8, usize, usize, usize, u8) -> *mut Edit;
type StateFn = extern "C-unwind" fn(*const u8, usize, usize, usize, u8) -> bool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Markup {
    toggle: usize,
    state: Located,
}

mod language;

mod fence {
    use super::language;

    pub const FENCE: &[u8] = b"```";
    pub const CLOSE: &[u8] = b"\n```";

    #[derive(Debug, PartialEq, Eq)]
    pub struct Fenced {
        pub text: Vec<u8>,
        pub start: usize,
        pub end: usize,
    }

    fn floor_boundary(text: &[u8], at: usize) -> usize {
        let mut at = at.min(text.len());

        while at > 0 && at < text.len() && (0x80..0xc0).contains(&text[at]) {
            at -= 1;
        }

        at
    }

    pub fn selection(text: &[u8], anchor: usize, head: usize) -> (usize, usize) {
        let anchor = floor_boundary(text, anchor);
        let head = floor_boundary(text, head);

        (anchor.min(head), anchor.max(head))
    }

    fn is_tag_byte(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || b"_+#.-".contains(&byte)
    }

    fn is_opening_line(line: &[u8]) -> bool {
        line.strip_prefix(FENCE)
            .is_some_and(|tag| tag.iter().all(|&byte| is_tag_byte(byte)))
    }

    fn opening_around(text: &[u8], start: usize, end: usize) -> Option<usize> {
        let line = text[..start].strip_suffix(b"\n")?;
        let line_start = line
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |at| at + 1);

        (is_opening_line(&line[line_start..]) && text[end..].starts_with(CLOSE))
            .then_some(line_start)
    }

    fn opening_within(selected: &[u8]) -> Option<usize> {
        let line_end = selected.iter().position(|&byte| byte == b'\n')?;
        let opening = line_end + 1;

        (is_opening_line(&selected[..line_end])
            && selected.len() >= opening + CLOSE.len()
            && selected.ends_with(CLOSE))
        .then_some(opening)
    }

    pub fn is_fenced(text: &[u8], anchor: usize, head: usize) -> bool {
        let (start, end) = selection(text, anchor, head);

        opening_around(text, start, end).is_some() || opening_within(&text[start..end]).is_some()
    }

    fn joined(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn opening_fence(selected: &[u8], detect_language: bool) -> Vec<u8> {
        let tag = detect_language
            .then(|| {
                std::str::from_utf8(selected)
                    .ok()
                    .and_then(language::detect)
            })
            .flatten()
            .unwrap_or_default();

        joined(&[FENCE, tag.as_bytes(), b"\n"])
    }

    pub fn toggle(
        text: &[u8],
        anchor: usize,
        head: usize,
        detect_language: bool,
    ) -> Option<Fenced> {
        if text.is_empty() {
            return None;
        }

        let (start, end) = selection(text, anchor, head);

        let (before, selected, after) = (&text[..start], &text[start..end], &text[end..]);

        if let Some(opened) = opening_around(text, start, end) {
            return Some(Fenced {
                text: joined(&[&before[..opened], selected, &after[CLOSE.len()..]]),
                start: opened,
                end: opened + selected.len(),
            });
        }

        if let Some(opening) = opening_within(selected) {
            let inner = &selected[opening..selected.len() - CLOSE.len()];

            return Some(Fenced {
                text: joined(&[before, inner, after]),
                start,
                end: start + inner.len(),
            });
        }

        let lead: &[u8] = if before.last().is_some_and(|&byte| byte != b'\n') {
            b"\n"
        } else {
            b""
        };
        let trail: &[u8] = if after.first().is_some_and(|&byte| byte != b'\n') {
            b"\n"
        } else {
            b""
        };
        let open = opening_fence(selected, detect_language);

        let caret = start + lead.len() + open.len() + selected.len() + CLOSE.len();

        Some(Fenced {
            text: joined(&[before, lead, &open, selected, CLOSE, trail, after]),
            start: caret,
            end: caret,
        })
    }
}

fn lea_target(image: &MainImage, site: usize) -> Option<usize> {
    let code = image.code(site, LEA_LEN)?;

    if !matches!(code, [0x48 | 0x4c, 0x8d, ..]) {
        return None;
    }

    let displacement = i32::from_le_bytes(code[LEA_DISPLACEMENT_AT..].try_into().ok()?);

    (site + LEA_LEN).checked_add_signed(displacement as isize)
}

fn read_word(image: &MainImage, address: usize) -> Option<usize> {
    let bytes = image.readable(address, WORD)?;

    Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

fn tables_hold_markers(image: &MainImage, markers: usize, lengths: usize) -> bool {
    let Some(lengths) = image.readable(lengths, MARKERS.len()) else {
        return false;
    };

    MARKERS.iter().enumerate().all(|(index, marker)| {
        usize::from(lengths[index]) == marker.len()
            && read_word(image, markers + index * WORD)
                .and_then(|text| image.readable(text, marker.len()))
                .is_some_and(|text| text == *marker)
    })
}

fn matches_at(image: &MainImage, address: usize, pattern: &Pattern) -> bool {
    image
        .code(address, pattern.len())
        .is_some_and(|code| pattern.matches(code))
}

fn state_function(
    image: &MainImage,
    markers: usize,
    toggle_site: usize,
    tail: &Pattern,
    head: &Pattern,
) -> Located {
    let mut found: Vec<usize> = image
        .lea_references(&[markers])
        .into_iter()
        .filter(|&site| site != toggle_site)
        .filter_map(|site| site.checked_sub(STATE_MARKERS_AT))
        .filter(|&tail_at| matches_at(image, tail_at, tail))
        .filter_map(|tail_at| {
            let (from, window) = image.code_before(tail_at, STATE_SEARCH)?;

            head.find_all(window).last().map(|offset| from + offset)
        })
        .collect();

    found.sort_unstable();
    found.dedup();

    match found[..] {
        [] => Located::NotFound,
        [start] => Located::At(start),
        _ => Located::Ambiguous,
    }
}

fn resolve(image: &MainImage) -> Option<Markup> {
    let (Ok(toggle), Ok(tail), Ok(head)) = (
        TOGGLE.parse::<Pattern>(),
        STATE_TAIL.parse::<Pattern>(),
        STATE_HEAD.parse::<Pattern>(),
    ) else {
        return None;
    };

    let Located::At(start) = image.locate(&toggle) else {
        return None;
    };

    let markers_site = start + TOGGLE_MARKERS_AT;
    let markers = lea_target(image, markers_site)?;
    let lengths = lea_target(image, start + TOGGLE_LENGTHS_AT)?;

    if !tables_hold_markers(image, markers, lengths) {
        return None;
    }

    Some(Markup {
        toggle: start,
        state: state_function(image, markers, markers_site, &tail, &head),
    })
}

fn markup(image: &MainImage) -> Option<Markup> {
    *MARKUP.get_or_init(|| resolve(image))
}

fn write_edit(out: *mut Edit, fenced: &fence::Fenced) -> bool {
    let len = fenced.text.len();
    let text = if len == 0 {
        std::ptr::NonNull::<u8>::dangling().as_ptr()
    } else {
        let Some(frames) = frames::resolved() else {
            return false;
        };
        let text = frames.allocate(len, 1);

        if text.is_null() {
            return false;
        }

        unsafe { std::ptr::copy_nonoverlapping(fenced.text.as_ptr(), text, len) };

        text
    };

    unsafe {
        out.write(Edit {
            capacity: len,
            text,
            len,
            start: fenced.start,
            end: fenced.end,
        })
    };

    true
}

fn text_of<'a>(text: *const u8, len: usize) -> &'a [u8] {
    if text.is_null() || len == 0 {
        return &[];
    }

    unsafe { std::slice::from_raw_parts(text, len) }
}

extern "C-unwind" fn toggle_detour(
    out: *mut Edit,
    text: *const u8,
    len: usize,
    anchor: usize,
    head: usize,
    kind: u8,
) -> *mut Edit {
    let original = || unsafe {
        std::mem::transmute::<usize, ToggleFn>(TOGGLE_ORIGINAL.load(Ordering::Acquire))
    };

    if kind != CODE || !catch_unwind(|| plugin_switches::is_on(PLUGIN)).unwrap_or(false) {
        return original()(out, text, len, anchor, head, kind);
    }

    let detect_language =
        catch_unwind(|| plugin_switches::is_switched_on(PLUGIN, DETECT_LANGUAGE)).unwrap_or(false);

    match catch_unwind(|| fence::toggle(text_of(text, len), anchor, head, detect_language)) {
        Ok(Some(fenced)) if write_edit(out, &fenced) => out,
        Ok(None) => {
            unsafe { out.cast::<usize>().write(NO_EDIT) };
            out
        }
        _ => original()(out, text, len, anchor, head, kind),
    }
}

extern "C-unwind" fn state_detour(
    text: *const u8,
    len: usize,
    anchor: usize,
    head: usize,
    kind: u8,
) -> bool {
    if kind == CODE
        && catch_unwind(|| plugin_switches::is_on_without_waiting(PLUGIN)).unwrap_or(false)
    {
        return catch_unwind(|| fence::is_fenced(text_of(text, len), anchor, head))
            .unwrap_or(false);
    }

    let original =
        unsafe { std::mem::transmute::<usize, StateFn>(STATE_ORIGINAL.load(Ordering::Acquire)) };

    original(text, len, anchor, head, kind)
}

pub struct CodeBlockToggle;

impl Hook for CodeBlockToggle {
    fn id(&self) -> &'static str {
        "code-block-toggle"
    }

    fn summary(&self) -> &'static str {
        "makes the text toolbar's code button fence the selection in a ``` code block (Code Block \
         Button)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        if frames::resolve(image).is_none() {
            return Located::NotFound;
        }

        markup(image).map_or(Located::NotFound, |markup| Located::At(markup.toggle))
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, toggle_detour as *const u8, |trampoline| {
                TOGGLE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

pub struct CodeBlockState;

impl Hook for CodeBlockState {
    fn id(&self) -> &'static str {
        "code-block-state"
    }

    fn summary(&self) -> &'static str {
        "shows the text toolbar's code button pressed on a fenced selection (Code Block Button)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        markup(image).map_or(Located::NotFound, |markup| markup.state)
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        unsafe {
            InlineHook::install_with(target, state_detour as *const u8, |trampoline| {
                STATE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{fence::*, *};

    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const CODE_LEN: usize = 0x400;
    const TOGGLE_AT: usize = 0x40;
    const STATE_AT: usize = 0x200;
    const STATE_TAIL_AT: usize = STATE_AT + 0x62;
    const MARKERS_AT: usize = 0x100;
    const LENGTHS_AT: usize = 0x180;
    const STRINGS_AT: usize = 0x200;

    fn toggled_with(
        text: &str,
        anchor: usize,
        head: usize,
        detect_language: bool,
    ) -> (String, usize, usize) {
        let fenced = toggle(text.as_bytes(), anchor, head, detect_language).unwrap();

        (
            String::from_utf8(fenced.text).unwrap(),
            fenced.start,
            fenced.end,
        )
    }

    fn toggled(text: &str, anchor: usize, head: usize) -> (String, usize, usize) {
        toggled_with(text, anchor, head, false)
    }

    fn selected((text, start, end): &(String, usize, usize)) -> &str {
        &text[*start..*end]
    }

    fn after_caret((text, start, end): &(String, usize, usize)) -> &str {
        assert_eq!(start, end);

        &text[*start..]
    }

    #[test]
    fn a_whole_message_is_fenced_with_the_caret_after_the_closing_fence() {
        let fenced = toggled("let x = 1;", 0, 10);

        assert_eq!(fenced.0, "```\nlet x = 1;\n```");
        assert_eq!(after_caret(&fenced), "");
    }

    #[test]
    fn a_selection_inside_a_line_moves_onto_its_own_lines() {
        let fenced = toggled("run cargo test now", 14, 4);

        assert_eq!(fenced.0, "run \n```\ncargo test\n```\n now");
        assert_eq!(after_caret(&fenced), "\n now");
    }

    #[test]
    fn lines_already_apart_get_no_extra_newlines() {
        let fenced = toggled("see:\nfn main() {}\nthanks", 5, 17);

        assert_eq!(fenced.0, "see:\n```\nfn main() {}\n```\nthanks");
        assert_eq!(after_caret(&fenced), "\nthanks");
    }

    #[test]
    fn the_detected_language_follows_the_opening_fence() {
        let code = "fn main() {\n    println!(\"hi\");\n}";

        let detected = toggled_with(code, 0, code.len(), true);
        let plain = toggled_with(code, 0, code.len(), false);

        assert_eq!(detected.0, format!("```rust\n{code}\n```"));
        assert_eq!(after_caret(&detected), "");
        assert_eq!(plain.0, format!("```\n{code}\n```"));
    }

    #[test]
    fn prose_gets_a_bare_fence_even_with_detection_on() {
        assert_eq!(
            toggled_with("hello there", 0, 11, true).0,
            "```\nhello there\n```"
        );
    }

    #[test]
    fn a_fenced_selection_is_unfenced() {
        let text = "see:\n```\nfn main() {}\n```\nthanks";

        let unfenced = toggled(text, 9, 21);

        assert!(is_fenced(text.as_bytes(), 9, 21));
        assert_eq!(unfenced.0, "see:\nfn main() {}\nthanks");
        assert_eq!(selected(&unfenced), "fn main() {}");
    }

    #[test]
    fn a_fence_with_a_language_is_unfenced_with_its_tag() {
        let text = "see:\n```rust\nfn main() {}\n```\nthanks";

        let unfenced = toggled(text, 13, 25);

        assert!(is_fenced(text.as_bytes(), 13, 25));
        assert_eq!(unfenced.0, "see:\nfn main() {}\nthanks");
        assert_eq!(selected(&unfenced), "fn main() {}");
    }

    #[test]
    fn a_selected_block_with_its_fences_is_unfenced() {
        let bare = "```\nx\n```";
        let tagged = "```c++\nx\n```";

        assert!(is_fenced(bare.as_bytes(), 0, bare.len()));
        assert!(is_fenced(tagged.as_bytes(), 0, tagged.len()));
        assert_eq!(toggled(bare, 0, bare.len()), ("x".into(), 0, 1));
        assert_eq!(toggled(tagged, 0, tagged.len()), ("x".into(), 0, 1));
    }

    #[test]
    fn plain_and_inline_code_are_not_fenced() {
        assert!(!is_fenced(b"`x`", 1, 2));
        assert!(!is_fenced(b"x", 0, 1));
        assert!(!is_fenced(b"```a b\nx\n```", 7, 8));
        assert!(!is_fenced(b"```\n```", 0, 7));
    }

    #[test]
    fn a_selection_inside_a_character_is_floored_to_its_start() {
        assert_eq!(selection("aé".as_bytes(), 2, 3), (1, 3));
    }

    #[test]
    fn an_empty_message_has_nothing_to_fence() {
        assert_eq!(toggle(b"", 0, 0, true), None);
    }

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn lea(buffer: &mut [u8], code: usize, at: usize, to: usize) {
        let displacement = to.wrapping_sub(code + at + LEA_LEN) as i32;

        put(
            buffer,
            at + LEA_DISPLACEMENT_AT,
            &displacement.to_le_bytes(),
        );
    }

    fn bytes(pattern: &str) -> Vec<u8> {
        pattern
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap_or(0))
            .collect()
    }

    fn image_over(memory: &mut [u8], code_marker: &[u8]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;

        put(memory, TOGGLE_AT, &bytes(TOGGLE));
        lea(
            memory,
            code,
            TOGGLE_AT + TOGGLE_MARKERS_AT,
            data + MARKERS_AT,
        );
        lea(
            memory,
            code,
            TOGGLE_AT + TOGGLE_LENGTHS_AT,
            data + LENGTHS_AT,
        );
        put(memory, STATE_AT, &bytes(STATE_HEAD));
        put(memory, STATE_TAIL_AT, &bytes(STATE_TAIL));
        lea(memory, code, STATE_TAIL_AT + 5, data + LENGTHS_AT);
        lea(
            memory,
            code,
            STATE_TAIL_AT + STATE_MARKERS_AT,
            data + MARKERS_AT,
        );

        let mut text_at = STRINGS_AT;

        for (index, marker) in MARKERS.iter().enumerate() {
            let marker = if index == usize::from(CODE) {
                code_marker
            } else {
                marker
            };

            put(memory, CODE_LEN + text_at, marker);
            put(
                memory,
                CODE_LEN + MARKERS_AT + index * WORD,
                &(data + text_at).to_le_bytes(),
            );
            memory[CODE_LEN + LENGTHS_AT + index] = marker.len() as u8;
            text_at += 4;
        }

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_toggle_and_the_state_through_the_marker_table() {
        let mut memory = vec![0xcc_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, b"`");
        let code = memory.as_ptr() as usize;

        assert_eq!(
            resolve(&image),
            Some(Markup {
                toggle: code + TOGGLE_AT,
                state: Located::At(code + STATE_AT),
            })
        );
    }

    #[test]
    fn a_table_whose_code_marker_moved_is_refused() {
        let mut memory = vec![0xcc_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, b"~");

        assert_eq!(resolve(&image), None);
    }
}
