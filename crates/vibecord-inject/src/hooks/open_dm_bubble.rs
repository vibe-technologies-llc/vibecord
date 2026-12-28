use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    ops::RangeInclusive,
    panic::catch_unwind,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use vibecord_control::known::fix_discord;

use super::{
    asm::{decode_at, decode_up_to, direct_call_target, gpr},
    frames::called_through_slot,
    kits::Kits,
    plugin_switches,
};
use crate::{
    hook::{HookError, InlineHook},
    image::{Located, MainImage},
    registry::{Found, Hook, HookName, Need},
};

const PLACE_SOURCE: &[u8] = b"discord-desktop-shared/src/open_place.rs";
const APPLY_REACH: usize = 0x200;
const APPLY_DECODE: usize = 0x40;
const LEAST_APPLY_CALLERS: usize = 3;
const APPLY_ARGUMENTS: [Register; 3] = [Register::RDI, Register::RSI, Register::RDX];
const CALLEE_SAVED: [Register; 6] = [
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];
const DMS_SOURCE: &[u8] = b"discord-desktop-guild-rail/src/rail/dms.rs";
const LOOKUP_REACH: usize = 0x100;
const LOOKUP_ARGUMENTS_WITHIN: usize = 4;
const GUILDLESS_PLACES: RangeInclusive<u64> = 2..=4;

static APPLY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LOOKUP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OPEN_PRIVATE_CHANNEL: AtomicU64 = AtomicU64::new(0);

type ApplyFn = extern "C" fn(*mut c_void, *const u64, *mut c_void) -> usize;
type LookupFn = extern "C" fn(*const c_void, *const u64) -> bool;

fn only(found: BTreeSet<usize>) -> Located {
    match found.into_iter().collect::<Vec<_>>()[..] {
        [] => Located::NotFound,
        [target] => Located::At(target),
        _ => Located::Ambiguous,
    }
}

fn slot_call(instruction: &Instruction) -> bool {
    instruction.mnemonic() == Mnemonic::Call
        && instruction.op0_kind() == OpKind::Memory
        && instruction.is_ip_rel_memory_operand()
}

fn register_move(instruction: &Instruction) -> Option<(Register, Register)> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register)
        .then(|| (instruction.op0_register(), instruction.op1_register()))
}

pub fn is_apply(instructions: &[Instruction]) -> bool {
    let mut kept: Vec<(Register, Register)> = Vec::new();
    let mut tag_read = false;

    for instruction in instructions {
        if matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Ret) {
            break;
        }

        if let Some((into, from)) = register_move(instruction)
            && CALLEE_SAVED.contains(&into)
            && APPLY_ARGUMENTS.contains(&from)
        {
            kept.push((into, from));
        }

        let place = instruction.memory_base();
        let reads_tag = instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && (place == Register::RSI || kept.contains(&(place, Register::RSI)));

        tag_read |= reads_tag;
    }

    tag_read
        && APPLY_ARGUMENTS
            .iter()
            .all(|argument| kept.iter().any(|(_, from)| from == argument))
}

pub fn most_called(callers: &BTreeMap<usize, usize>) -> Located {
    let mut ranked: Vec<(usize, usize)> = callers
        .iter()
        .map(|(&target, &count)| (count, target))
        .collect();

    ranked.sort_unstable_by(|left, right| right.cmp(left));

    let runner_up = ranked.get(1).map_or(0, |&(count, _)| count);

    match ranked.first() {
        Some(&(count, target)) if count >= LEAST_APPLY_CALLERS && count > runner_up => {
            Located::At(target)
        }

        Some(&(count, _)) if count >= LEAST_APPLY_CALLERS => Located::Ambiguous,
        _ => Located::NotFound,
    }
}

pub fn place_apply(image: &MainImage) -> Located {
    let mut callers: BTreeMap<usize, usize> = BTreeMap::new();

    for site in image.lea_references(&image.locations_naming(PLACE_SOURCE)) {
        let targets: BTreeSet<usize> = decode_at(image, site, APPLY_REACH)
            .iter()
            .filter_map(direct_call_target)
            .collect();

        for target in targets {
            *callers.entry(target).or_default() += 1;
        }
    }

    callers.retain(|&target, _| is_apply(&decode_at(image, target, APPLY_DECODE)));

    most_called(&callers)
}

fn stack_slot(instruction: &Instruction) -> Option<u64> {
    (instruction.memory_base() == Register::RSP && instruction.memory_index() == Register::None)
        .then(|| instruction.memory_displacement64())
}

fn passes_channel_slot(before: &[Instruction]) -> Option<u64> {
    before.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Lea && instruction.op0_register() == Register::RSI)
            .then(|| stack_slot(instruction))
            .flatten()
    })
}

fn stores_channel(instruction: &Instruction, slot: u64) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Memory
        && stack_slot(instruction) == Some(slot)
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register().is_gpr64()
}

fn offsets_set(before: &[Instruction]) -> bool {
    before.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Add && instruction.op0_register() == Register::RDI
    })
}

fn result_kept(after: &[Instruction]) -> Option<Register> {
    let (kept, result) = register_move(after.first()?)?;

    (result == Register::EAX && kept.is_gpr32()).then_some(kept)
}

fn skips_insert(after: &[Instruction], kept: Register, site: usize) -> bool {
    let tested = gpr(kept);

    after.windows(2).any(|pair| {
        let [test, jump] = pair else {
            return false;
        };

        test.mnemonic() == Mnemonic::Test
            && test.op0_register().is_gpr8()
            && gpr(test.op0_register()) == tested
            && gpr(test.op1_register()) == tested
            && jump.mnemonic() == Mnemonic::Je
            && jump.near_branch_target() as usize > site
    })
}

pub fn lookup_calls(instructions: &[Instruction], site: usize) -> Vec<usize> {
    instructions
        .iter()
        .enumerate()
        .filter(|(_, call)| slot_call(call))
        .filter_map(|(at, call)| {
            let before = &instructions[at.saturating_sub(LOOKUP_ARGUMENTS_WITHIN)..at];
            let after = &instructions[at + 1..];
            let slot = passes_channel_slot(before)?;
            let stored = instructions[..at]
                .iter()
                .any(|instruction| stores_channel(instruction, slot));
            let kept = result_kept(after)?;

            (stored && offsets_set(before) && skips_insert(after, kept, site))
                .then_some(call.ip() as usize)
        })
        .collect()
}

pub fn rail_dm_lookup(image: &MainImage) -> Located {
    let locations = image.locations_naming(DMS_SOURCE);

    only(
        image
            .lea_references(&locations)
            .into_iter()
            .filter_map(|site| Some((site, decode_up_to(image, site, LOOKUP_REACH)?)))
            .flat_map(|(site, instructions)| lookup_calls(&instructions, site))
            .collect(),
    )
}

fn private_channel_of(tag: u64, first_field: u64) -> u64 {
    if GUILDLESS_PLACES.contains(&tag) {
        first_field
    } else {
        0
    }
}

fn hidden(open: u64, channel: u64) -> bool {
    open != 0 && open == channel
}

fn remember_place(place: *const u64) {
    if place.is_null() {
        return;
    }

    let (tag, first_field) = unsafe { (place.read(), place.add(1).read()) };

    OPEN_PRIVATE_CHANNEL.store(private_channel_of(tag, first_field), Ordering::Relaxed);
}

fn hides_open_dm_bubble() -> bool {
    catch_unwind(|| {
        plugin_switches::is_switched_on(fix_discord::ID, fix_discord::HIDE_OPEN_DM_BUBBLE)
    })
    .unwrap_or(false)
}

extern "C" fn apply_detour(model: *mut c_void, place: *const u64, cx: *mut c_void) -> usize {
    remember_place(place);

    let original: ApplyFn =
        unsafe { std::mem::transmute::<usize, ApplyFn>(APPLY_ORIGINAL.load(Ordering::Acquire)) };

    original(model, place, cx)
}

extern "C" fn lookup_detour(set: *const c_void, channel: *const u64) -> bool {
    let open = OPEN_PRIVATE_CHANNEL.load(Ordering::Relaxed);

    if !channel.is_null() && hidden(open, unsafe { channel.read() }) && hides_open_dm_bubble() {
        return false;
    }

    let original: LookupFn =
        unsafe { std::mem::transmute::<usize, LookupFn>(LOOKUP_ORIGINAL.load(Ordering::Acquire)) };

    original(set, channel)
}

pub struct OpenPlace;

impl Hook for OpenPlace {
    fn id(&self) -> &'static str {
        HookName::OpenPlace.id()
    }

    fn name(&self) -> Option<HookName> {
        Some(HookName::OpenPlace)
    }

    fn summary(&self) -> &'static str {
        "remembers the channel open in Phoenix, so the rail can leave out its DM bubble (Fix \
         Discord)"
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, _found: &mut Found) -> Located {
        place_apply(image)
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        _found: &Found,
    ) -> Result<InlineHook, HookError> {
        let installed = unsafe {
            InlineHook::install_with(target, apply_detour as *const u8, |trampoline| {
                APPLY_ORIGINAL.store(trampoline as usize, Ordering::Release);
            })
        }?;

        Ok(installed)
    }
}

pub struct RailDmBubble;

impl Hook for RailDmBubble {
    fn id(&self) -> &'static str {
        "rail-dm-bubble"
    }

    fn summary(&self) -> &'static str {
        "leaves the open DM out of the server rail's unread DM bubbles (Fix Discord)"
    }

    fn requires(&self) -> &'static [Need] {
        &[Need::Hook(HookName::OpenPlace)]
    }

    fn locate(&self, image: &MainImage, _kits: &Kits, found: &mut Found) -> Located {
        let located = rail_dm_lookup(image);

        let Located::At(call) = located else {
            return located;
        };
        let Some(lookup) = called_through_slot(image, call) else {
            return Located::NotFound;
        };

        found.keep(lookup);

        located
    }

    unsafe fn install(
        &self,
        target: *mut u8,
        _kits: &Kits,
        found: &Found,
    ) -> Result<InlineHook, HookError> {
        let Some(&lookup) = found.get::<usize>() else {
            return Err(HookError::Unresolved { ip: target as u64 });
        };

        LOOKUP_ORIGINAL.store(lookup, Ordering::Release);

        let installed = unsafe { InlineHook::redirect_call(target, lookup_detour as *const u8) }?;

        plugin_switches::refresh_in_background();

        Ok(installed)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::hooks::asm::decode;

    const CODE_LEN: usize = 0x800;
    const TARGET_AT: usize = 0x100;
    const SITES: [(usize, usize); 3] = [(0x300, 0x340), (0x400, 0x440), (0x500, 0x540)];
    const PATH_AT: usize = 0x10;
    const LOCATION_AT: usize = 0x100;
    const WORD: usize = size_of::<usize>();
    const PATH: &str = "/opt/phoenix/bin/discord-phoenix";
    const LOOKUP_SITE: usize = 0xc51_1770;
    const LOOKUP_CALL: usize = 0xc51_1729;
    const LOOKUP_FROM: usize = 0xc51_16f4;
    const LOOKUP: &str = "4c 89 b4 24 f0 01 00 00 48 8b b4 24 68 02 00 00 4c 89 e7 48 8d 15 ba 88 \
         00 0d ff 15 9c ae 88 0d 48 8b 7c 24 40 b8 a0 36 00 00 48 01 c7 48 8d b4 24 f0 01 00 00 \
         ff 15 81 06 8b 0d 89 c5 4c 89 e7 e8 06 e8 f9 ff 40 84 ed 74 3f 48 8b b4 24 30 01 00 00 \
         49 39 f5 49 0f 42 f5 4c 89 74 24 40 8b 43 08 89 44 24 48 c6 44 24 4c 00 8a 43 0d 88 44 \
         24 4d 48 8d bc 24 20 01 00 00 4c 89 e2";
    const APPLY: &str = "55 41 57 41 56 41 55 41 54 53 48 83 ec 68 48 89 d3 49 89 f6 49 89 ff 48 \
         8b 36 48 89 f0 48 83 e8 02";
    const OLDER_APPLY: &str = "55 41 57 41 56 41 55 41 54 53 48 81 ec 88 00 00 00 48 89 d3 49 89 \
         f7 49 89 fc 8b 0e 83 c1 fd";

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect()
    }

    fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
        buffer[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn relative(from_next: usize, to: usize) -> [u8; 4] {
        (to.wrapping_sub(from_next) as i32).to_le_bytes()
    }

    fn image_over(memory: &mut [u8], target: &[u8], sites: &[(usize, usize)]) -> MainImage {
        let code = memory.as_ptr() as usize;
        let data = code + CODE_LEN;
        let full_path = data + PATH_AT;
        let location = (data + LOCATION_AT).next_multiple_of(WORD);
        let full: Vec<u8> = [b"external/libdiscord/desktop/".as_slice(), PLACE_SOURCE].concat();

        put(memory, TARGET_AT, target);

        for &(lea_at, call_at) in sites {
            put(memory, lea_at, &[0x48, 0x8d, 0x0d]);
            put(memory, lea_at + 3, &relative(code + lea_at + 7, location));
            put(memory, call_at, &[0xe8]);
            put(
                memory,
                call_at + 1,
                &relative(code + call_at + 5, code + TARGET_AT),
            );
        }

        put(memory, CODE_LEN + PATH_AT, &full);
        put(memory, location - code, &full_path.to_le_bytes());
        put(memory, location - code + WORD, &full.len().to_le_bytes());

        let maps = format!(
            "{code:x}-{data:x} r-xp 0 00:00 1  {PATH}\n{data:x}-{end:x} r--p 0 00:00 1  {PATH}\n",
            end = data + CODE_LEN,
        );

        MainImage::from_maps(PathBuf::from(PATH), &maps).unwrap()
    }

    #[test]
    fn the_apply_keeps_its_arguments_and_reads_the_place_tag() {
        let other_tag = APPLY.replace("48 8b 36", "48 8b 76 08");
        let model_dropped = APPLY.replace("49 89 ff", "49 89 c7");

        assert!(is_apply(&decode(&bytes(APPLY), 0x12eb_dcf2)));
        assert!(is_apply(&decode(&bytes(OLDER_APPLY), 0x11f9_1494)));
        assert!(!is_apply(&decode(&bytes(&other_tag), 0x12eb_dcf2)));
        assert!(!is_apply(&decode(&bytes(&model_dropped), 0x12eb_dcf2)));
    }

    #[test]
    fn finds_the_apply_called_after_the_open_place_locations() {
        let mut memory = vec![0x90_u8; CODE_LEN * 2];

        let image = image_over(&mut memory, &bytes(APPLY), &SITES);
        let code = memory.as_ptr() as usize;

        assert_eq!(place_apply(&image), Located::At(code + TARGET_AT));
    }

    #[test]
    fn the_apply_needs_enough_callers_and_its_shape() {
        let mut few = vec![0x90_u8; CODE_LEN * 2];
        let mut before = vec![0x90_u8; CODE_LEN * 2];
        let mut shapeless = vec![0x90_u8; CODE_LEN * 2];
        let called_first = SITES.map(|(lea_at, call_at)| (lea_at, call_at - 0x80));

        let few = image_over(&mut few, &bytes(APPLY), &SITES[..2]);
        let before = image_over(&mut before, &bytes(APPLY), &called_first);
        let shapeless = image_over(
            &mut shapeless,
            &bytes(&APPLY.replace("48 8b 36", "48 8b 76 08")),
            &SITES,
        );

        assert_eq!(place_apply(&few), Located::NotFound);
        assert_eq!(place_apply(&before), Located::NotFound);
        assert_eq!(place_apply(&shapeless), Located::NotFound);
    }

    #[test]
    fn the_most_called_target_wins_only_alone() {
        let clear = BTreeMap::from([(0x10, 5), (0x20, 3)]);
        let tied = BTreeMap::from([(0x10, 4), (0x20, 4)]);
        let rare = BTreeMap::from([(0x10, 2)]);

        assert_eq!(most_called(&clear), Located::At(0x10));
        assert_eq!(most_called(&tied), Located::Ambiguous);
        assert_eq!(most_called(&rare), Located::NotFound);
    }

    #[test]
    fn the_rail_lookup_is_the_set_check_that_skips_the_insert() {
        let lookup = decode(&bytes(LOOKUP), LOOKUP_FROM);
        let other_slot = decode(
            &bytes(&LOOKUP.replace(
                "48 8d b4 24 f0 01 00 00 ff 15",
                "48 8d b4 24 f8 01 00 00 ff 15",
            )),
            LOOKUP_FROM,
        );
        let other_test = decode(&bytes(&LOOKUP.replace("40 84 ed", "40 84 f6")), LOOKUP_FROM);

        assert_eq!(lookup_calls(&lookup, LOOKUP_SITE), [LOOKUP_CALL]);
        assert_eq!(
            lookup_calls(&lookup, LOOKUP_SITE + 0x100),
            Vec::<usize>::new()
        );
        assert_eq!(lookup_calls(&other_slot, LOOKUP_SITE), Vec::<usize>::new());
        assert_eq!(lookup_calls(&other_test, LOOKUP_SITE), Vec::<usize>::new());
    }

    #[test]
    fn only_the_private_channel_open_is_hidden() {
        let open = 1_100_000_000_000_000_001;
        let other = 1_100_000_000_000_000_002;
        let guild = 1_100_000_000_000_000_003;

        assert!(hidden(private_channel_of(4, open), open));
        assert!(!hidden(private_channel_of(4, open), other));
        assert!(!hidden(private_channel_of(6, guild), guild));
        assert!(!hidden(private_channel_of(0, 0), 0));
    }
}
