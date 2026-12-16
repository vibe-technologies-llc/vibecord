use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};

use super::{
    asm::{decode, decode_following, last_before, read_word, saved_registers_start},
    plugin_switches,
    settings_view::{MessageDefault, message_hash, static_default, static_id},
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::Hook,
    scan::Pattern,
};

const FIRST_LINE_KEY: &[u8] = b"LOADING_LINE_1";
const INDEX_CHECK: &str = "48 83 fe ? 0f 87";
const LAST_INDEX_AT: usize = 3;
const OUT_COPY: [u8; 2] = [0x89, 0xf8];
const OUT_COPY_LEN: usize = 3;
const REX_W: u8 = 0x48;
const REX_WB: u8 = 0x49;
const FRAME_LARGE: [u8; 3] = [0x48, 0x81, 0xec];
const FRAME_LARGE_LEN: usize = 7;
const FRAME_SMALL: [u8; 3] = [0x48, 0x83, 0xec];
const FRAME_SMALL_LEN: usize = 4;
const PROLOGUE_TAIL: usize = 0x20;
const FUNCTION_REACH: usize = 0x1800;
const ARM_DECODE: usize = 8;
const TAIL_DECODE: usize = 8;
const TEXT_FIELDS: [u64; 2] = [0x08, 0x18];
const TEXT_WORDS: usize = 3;
const SCRATCH_WORDS: usize = 32;
const PLAIN_TEXT: u64 = 0;
const LOADING_QUOTES: &str = "loading-quotes";
const PRESET_SETTING: &str = "preset_quotes";
const DISCORD_SETTING: &str = "discord_quotes";
const CUSTOM_SETTING: &str = "custom_quotes";
const CUSTOM_SEPARATOR: char = '|';

pub const PRESET_QUOTES: &[&str] = &[
    "Tuning the vibes…",
    "Untangling the gateway…",
    "Polishing every pixel by hand…",
    "Asking the proxy nicely…",
    "Counting snowflakes, one by one…",
    "Herding packets back into line…",
    "Brewing a fresh pot of bytes…",
    "Bribing the rate limiter…",
    "Teaching the hooks a new trick…",
    "Checking under the couch for unread messages…",
    "Sorting your servers by vibe…",
    "Loading, but with style…",
    "Dusting off the emoji drawer…",
    "Reminding the client who is in charge…",
    "Folding the settings page into a paper plane…",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadingLine {
    start: usize,
    translate: usize,
    discord_lines: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Quote(usize),
    Phoenix,
}

static LINE: OnceLock<LoadingLine> = OnceLock::new();
static LINE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SEED: OnceLock<usize> = OnceLock::new();

type LineFn = extern "C-unwind" fn(*mut u64, usize) -> *mut u64;
type TranslateFn =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;

fn out_copy(code: &[u8]) -> Option<usize> {
    let [.., rex, opcode, modrm] = *code else {
        return None;
    };

    let copies_rdi = matches!(rex, REX_W | REX_WB)
        && opcode == OUT_COPY[0]
        && modrm & OUT_COPY[1] == OUT_COPY[1];

    copies_rdi.then_some(code.len() - OUT_COPY_LEN)
}

fn frame_setup(code: &[u8]) -> Option<usize> {
    let large = code.len().checked_sub(FRAME_LARGE_LEN);
    let small = code.len().checked_sub(FRAME_SMALL_LEN);

    match (large, small) {
        (Some(at), _) if code[at..].starts_with(&FRAME_LARGE) => Some(at),
        (_, Some(at)) if code[at..].starts_with(&FRAME_SMALL) => Some(at),
        _ => None,
    }
}

pub fn line_start(code: &[u8]) -> Option<(usize, Register)> {
    let copy = out_copy(code)?;
    let frame = frame_setup(&code[..copy])?;
    let start = saved_registers_start(code, frame);

    let out = decode(&code[copy..], copy).first()?.op0_register();

    (start < frame).then_some((start, out))
}

fn is_slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call && instruction.is_ip_rel_memory_operand()
}

fn stores_text(instructions: &[Instruction], out: Register) -> bool {
    TEXT_FIELDS.iter().all(|&field| {
        instructions.iter().any(|instruction| {
            instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == out
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == field
        })
    })
}

fn translate_of(image: &MainImage, key_site: usize, out: Register) -> Option<usize> {
    let call = decode_following(image, key_site, ARM_DECODE)
        .into_iter()
        .find(is_slot_call)?;

    let tail = decode_following(image, call.next_ip() as usize, TAIL_DECODE);

    stores_text(&tail, out).then_some(())?;

    read_word(image, call.ip_rel_memory_address() as usize).filter(|&target| image.is_code(target))
}

pub fn resolve(image: &MainImage) -> Option<LoadingLine> {
    let index_check = INDEX_CHECK.parse::<Pattern>().ok()?;

    let mut found: Vec<LoadingLine> = image
        .lea_references(&image.find_data(FIRST_LINE_KEY))
        .into_iter()
        .filter_map(|site| {
            let check = last_before(image, site, FUNCTION_REACH, &index_check)?;
            let (from, code) = image.code_before(check, PROLOGUE_TAIL)?;
            let (start, out) = line_start(code)?;
            let last_index = *image.code(check + LAST_INDEX_AT, 1)?.first()?;

            Some(LoadingLine {
                start: from + start,
                translate: translate_of(image, site, out)?,
                discord_lines: usize::from(last_index) + 1,
            })
        })
        .collect();

    found.sort_unstable_by_key(|line| line.start);
    found.dedup();

    let [line] = found[..] else {
        return None;
    };

    Some(line)
}

pub fn quotes(presets: bool, custom: &str) -> Vec<&str> {
    let custom = custom
        .split(CUSTOM_SEPARATOR)
        .map(str::trim)
        .filter(|quote| !quote.is_empty());

    let presets: &[&str] = if presets { PRESET_QUOTES } else { &[] };

    presets.iter().copied().chain(custom).collect()
}

pub fn pick(index: usize, seed: usize, quotes: usize, discord_lines: Option<usize>) -> Pick {
    if quotes == 0 {
        return Pick::Phoenix;
    }

    let total = quotes + discord_lines.unwrap_or(0);
    let roll = index.wrapping_add(seed) % total;

    if roll < quotes {
        Pick::Quote(roll)
    } else {
        Pick::Phoenix
    }
}

fn seed() -> usize {
    *SEED.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                since.subsec_nanos() as usize ^ since.as_secs() as usize
            })
    })
}

fn chosen_quote(index: usize, line: &LoadingLine) -> Option<&'static str> {
    if !plugin_switches::is_on(LOADING_QUOTES) {
        return None;
    }

    let presets = plugin_switches::is_switched_on(LOADING_QUOTES, PRESET_SETTING);
    let with_discord = plugin_switches::is_switched_on(LOADING_QUOTES, DISCORD_SETTING);
    let custom = plugin_switches::text_setting(LOADING_QUOTES, CUSTOM_SETTING).unwrap_or_default();

    let quotes = quotes(presets, &custom);
    let discord_lines = with_discord.then_some(line.discord_lines);

    match pick(index, seed(), quotes.len(), discord_lines) {
        Pick::Quote(chosen) => Some(static_id(quotes[chosen].to_owned())),
        Pick::Phoenix => None,
    }
}

fn write_quote(out: *mut u64, quote: &'static str, line: &LoadingLine) {
    let key = static_id(format!(
        "VIBECORD_LOADING_QUOTE_{:016X}",
        message_hash(quote)
    ));
    let translate = unsafe { std::mem::transmute::<usize, TranslateFn>(line.translate) };
    let mut scratch = [0_u64; SCRATCH_WORDS];

    translate(
        scratch.as_mut_ptr().cast(),
        key.as_ptr(),
        key.len(),
        message_hash(key),
        &static_default(quote),
    );

    unsafe {
        out.write(PLAIN_TEXT);
        out.add(1)
            .copy_from_nonoverlapping(scratch.as_ptr(), TEXT_WORDS);
    }
}

extern "C-unwind" fn line_detour(out: *mut u64, index: usize) -> *mut u64 {
    if let Some(line) = LINE.get()
        && let Ok(Some(quote)) = catch_unwind(|| chosen_quote(index, line))
        && catch_unwind(AssertUnwindSafe(|| write_quote(out, quote, line))).is_ok()
    {
        return out;
    }

    let original: LineFn =
        unsafe { std::mem::transmute::<usize, LineFn>(LINE_ORIGINAL.load(Ordering::Acquire)) };

    original(out, index)
}

pub struct LoadingQuotes;

impl Hook for LoadingQuotes {
    fn id(&self) -> &'static str {
        "loading-quotes"
    }

    fn summary(&self) -> &'static str {
        "puts quotes of vibecord's and the user's own on the loading screen (Loading Quotes)"
    }

    fn locate(&self, image: &MainImage) -> Located {
        match resolve(image) {
            Some(line) => {
                let _ = LINE.set(line);

                Located::At(line.start)
            }

            None => Located::NotFound,
        }
    }

    unsafe fn install(&self, target: *mut u8) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, line_detour as *const u8, |trampoline| {
                LINE_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{super::asm::WORD, *};

    const CODE_LEN: usize = 0x800;
    const LINE_AT: usize = 0x40;
    const LEA_AT: usize = 0x200;
    const TAIL_AT: usize = 0x300;
    const KEY_AT: usize = 0x10;
    const SLOT_AT: usize = 0x100;
    const TRANSLATE: usize = 0x5000;
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";

    const LINE_PROLOGUE: [u8; 24] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xe0, 0x00, 0x00,
        0x00, 0x48, 0x89, 0xfb, 0x48, 0x83, 0xfe, 0x39, 0x0f,
    ];
    const LINE_INDEX_JUMP: [u8; 1] = [0x87];
    const ARM_AFTER_KEY: [u8; 7] = [0x4c, 0x8d, 0x74, 0x24, 0x08, 0xe9, 0x00];
    const TAIL_START: [u8; 10] = [0xba, 0x0e, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xf7, 0xff, 0x15];
    const TAIL_END: [u8; 19] = [
        0x49, 0x8b, 0x46, 0x10, 0x48, 0x89, 0x43, 0x18, 0x41, 0x0f, 0x10, 0x06, 0x0f, 0x11, 0x43,
        0x08, 0x4c, 0x89, 0x3b,
    ];

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], with_tail: bool) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let key = data + KEY_AT;
        let slot = (data + SLOT_AT).next_multiple_of(WORD);
        let lea = code + LEA_AT;
        let jump = LEA_AT + 7 + ARM_AFTER_KEY.len() - 2;
        let call_end = TAIL_AT + TAIL_START.len() + 4;

        put(memory, LINE_AT, &LINE_PROLOGUE);
        put(memory, LINE_AT + LINE_PROLOGUE.len(), &LINE_INDEX_JUMP);
        put(memory, LEA_AT, &[0x48, 0x8d, 0x35]);
        put(memory, LEA_AT + 3, &relative(lea + 7, key));
        put(memory, LEA_AT + 7, &ARM_AFTER_KEY);
        put(memory, jump + 1, &relative(code + jump + 5, code + TAIL_AT));
        put(memory, TAIL_AT, &TAIL_START);
        put(
            memory,
            TAIL_AT + TAIL_START.len(),
            &relative(code + call_end, slot),
        );

        if with_tail {
            put(memory, call_end, &TAIL_END);
        }

        put(memory, CODE_LEN + KEY_AT, b"LOADING_LINE_1Discord was");
        put(
            memory,
            slot - code,
            &(code + TRANSLATE % CODE_LEN).to_le_bytes(),
        );

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn finds_the_line_its_translate_and_how_many_lines_phoenix_has() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, true);
        let code = memory.as_ptr() as usize;

        assert_eq!(
            resolve(&image),
            Some(LoadingLine {
                start: code + LINE_AT,
                translate: code + TRANSLATE % CODE_LEN,
                discord_lines: 0x3a,
            })
        );
    }

    #[test]
    fn without_the_translated_tail_nothing_resolves() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, false);

        assert_eq!(resolve(&image), None);
    }

    #[test]
    fn the_line_starts_at_its_saved_registers() {
        let code = &LINE_PROLOGUE[..19];
        let with_rbp = [&[0x55], code].concat();

        assert_eq!(line_start(code), Some((0, Register::RBX)));
        assert_eq!(line_start(&with_rbp), Some((0, Register::RBX)));
        assert_eq!(line_start(&code[..16]), None);
    }

    #[test]
    fn custom_quotes_are_split_trimmed_and_follow_the_presets() {
        let only_custom = quotes(false, " First | | Second|");
        let both = quotes(true, "Mine");

        assert_eq!(only_custom, ["First", "Second"]);
        assert_eq!(both.len(), PRESET_QUOTES.len() + 1);
        assert_eq!(both.last(), Some(&"Mine"));
        assert!(quotes(false, " | ").is_empty());
    }

    #[test]
    fn the_pick_depends_only_on_the_index_and_the_seed() {
        assert_eq!(pick(3, 4, 0, Some(58)), Pick::Phoenix);
        assert_eq!(pick(3, 4, 10, None), Pick::Quote(7));
        assert_eq!(pick(3, 4, 10, None), pick(3, 4, 10, None));
        assert_eq!(pick(9, 0, 10, Some(58)), Pick::Quote(9));
        assert_eq!(pick(10, 0, 10, Some(58)), Pick::Phoenix);
        assert_eq!(pick(67, 0, 10, Some(58)), Pick::Phoenix);
        assert_eq!(pick(68, 0, 10, Some(58)), Pick::Quote(0));
    }
}
