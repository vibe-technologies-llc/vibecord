---
paths:
  - crates/vibecord-inject/**
  - crates/vibecord-shim/src/boot.rs
---

# In-client injection

The network layer (proxy + plugins) covers everything on the wire. Inline UI integration — entries in Discord's own
context menus and settings, message decorations, theming through its design tokens — needs code running inside
Phoenix. That is `vibecord-inject`: an x86-64 inline-hook engine the shim loads into the client process.

## Why it survives updates

Phoenix is a stripped release binary with no stable symbols or ABI, so nothing may depend on a fixed address, offset
or struct layout. Every hook is a data-defined `Hook` whose `locate` **finds its target in the live code** by the strings it uses, by what it does with its arguments and, where nothing
names it, by an authored pattern, rather than trusting an address (`inject-updates.md` has the method, the engine
pieces for it, the crash guard and the facts of the newest build). At startup the engine resolves each hook,
and a hook whose target is no longer found, or not uniquely, resolves to `NotFound`/`Ambiguous`, one whose kit or
companion hook is missing to `Unmet`, installation is wrapped in `catch_unwind`, and the outcome of every hook is written to `inject-status.json`.
A Phoenix update therefore disables the hooks it broke and leaves the rest — and `vibecord doctor` / `vibecord hooks`
name exactly which broke. The layer is on by default; `[inject] enabled = false` turns it off, and a launch without a client binary
skips it with a warning.

## Engine pieces

- `scan.rs`: `Pattern` (two-hex-digit bytes or `?`), `find_unique` (reports ambiguity), `find_all`.
  A pattern may not start or end with `?` (`EdgeWildcard`), so a prologue ends on its last fixed
  byte (`sub rsp, imm32` is `48 81 ec`, not `48 81 ec ? ? ? ?`); a pattern that fails to parse
  makes its hook `NotFound` with nothing logged, as `active-now-platforms` was at its first launch.
  A scan looks for the pattern's longest run of fixed bytes with `memchr::memmem` and checks the
  whole pattern only there, since prologue bytes such as `53` or `41 56` occur millions of times
  (a 13-byte pattern starting with `53` took 90 ms over the image on its first byte, 33 ms this
  way).
- `image.rs`: `MainImage::current` reads `/proc/self/maps`, keeps the running executable's `r-xp` ranges, and
  `locate` scans them, treating a pattern found in two places as ambiguous.
- `hook.rs`: `Trampoline::build` steals ≥14 bytes of prologue, relocates them with `iced-x86`'s `BlockEncoder` (so
  RIP-relative operands and branches stay correct) and appends a **direct** jump back to the resumption point; the
  direct back-edge and a trampoline allocated within ±2 GB (`patch::reserve_near`) are what keep CET's indirect-branch
  tracking from faulting. `InlineHook::install` patches the target (5-byte rel jump when the detour is near, 14-byte
  indirect when far) and restores it on drop. `InlineHook::redirect_call` instead repoints one
  `call qword ptr [rip+disp32]` at a pointer slot allocated within ±2 GB, for hooking a single
  call site without touching the shared callee, and `InlineHook::redirect_direct_call` repoints
a `call rel32` at a stub within ±2 GB that jumps on to the detour.
- `registry.rs`: runs every `Hook` with panic isolation and records a `HookReport`.
- `hooks/kits.rs`: every search more than one hook or a detour needs (the kits), below.
- `hooks/ffi.rs`: the FFI pieces hooks share, with nothing of GPUI in it, below.
- `memo.rs`: the scan cache (below), `inject-cache.json` at `VIBECORD_INJECT_CACHE`.
- `status.rs`: the JSON report the launcher clears before launch and the client writes; `doctor`/`hooks` read it.
  A state it does not know, or none at all, reads as `Unknown`, since another build may have
  written the file.

## What a hook takes from `ffi.rs`

A new hook defines none of these itself:

- `Original<F>`: the `static` holding what a detour calls on to, `set` before the call site or
  prologue can reach the detour; `F` must be pointer sized, checked at compile time.
- `function::<F>(address)`: the only place an address becomes a function pointer.
- `frame_entry!(name, [before..], register, detour)`: the naked stub that passes the caller's stack
  in `register` (`lea register, [rsp+8]`), after any fixed instructions that read registers or the
  return address, and jumps to `detour`.
- `Scratch`: zeroed, 16-byte aligned space Phoenix's builders write elements into
  (`Scratch::new()` is 0x1000 bytes, `Scratch::<N>::zeroed()` another size).
- `ScopedCell::enter(&CELL, value)`: sets a thread-local `Cell` for a scope and puts the previous
  value back on drop, unwinding included, for a detour that tells its callees what it is drawing.
- `ClickVtable` (`new` for a pointer-sized handler value, `zero_sized` for data Phoenix must not
  copy) and `leaked_handler(value)`, a reference-counted block whose counts never reach zero.
- `Interner::new(limit)`: leaks each distinct string once and answers `None` when full. A string
  Phoenix keeps is never leaked per call. `settings_view::static_id` then answers `None` and its
  caller leaves the item out (Phoenix's own loading line, no menu entry, no text box), and a page
  heading reads "vibecord".

## Kits and install order

`Kits::resolve` searches for every kit in one pass, before any hook installs, so no search reads
code a hook has patched. Each search is contained on its own (`catch_unwind`), and the parts it
lost stay with its kit. A kit is `None` when its search failed; nothing caches a failure.
`Kits::publish` then puts the found ones where detours read them (`OnceLock<Kit>` statics,
`settings_view::install_kit`), the only writes outside an install.

`Hook::requires()` names what a hook cannot work without: a kit (`Need::Kit(KitId)`), an earlier
hook that has to have installed (`Need::Hook(HookName)`), or one of several (`Need::AnyHook`).
The registry checks them before `locate`; an unmet one is reported as `Unmet { needs }`, with
what the hook waits on in its detail, and every other hook goes on. Only a hook that can be waited on has a `HookName`, and
`a_hook_only_waits_on_hooks_listed_before_it` keeps `builtin()` in an order that satisfies them.
A kit's lost parts are listed under the first hook that requires it, or under each hook waiting
on it.

`locate` writes nothing global: it answers from the image and the kits, and hands what only its
own `install` needs through `Found`. The first copy of the member list's and of the message
header's platform hooks require the platform icon kit; the other copies answer `NotInThisBuild`
without it.

## Loading contract

The shim's `boot.rs` registers an `.init_array` constructor that calls `vibecord_inject::init()` only when `/proc/self/exe` is `VIBECORD_INJECT_CLIENT` (the resolved main client binary) or the same file of a
sibling `phoenix-<version>` install, which is how Phoenix restarts into an update (`shim.md`). Its helper processes,
which inherit `LD_PRELOAD`, never inject: they run another binary or the client's with a helper argument
(`starts_a_helper`). Nor does a client whose proxy is gone. `init()` is a no-op unless `VIBECORD_INJECT_STATUS` is set. The launcher
sets both, and `VIBECORD_INJECT_CACHE`, only when `[inject]` is enabled and a client binary was found; without the
cache variable every launch scans.

## Locating by string, not only by bytes

Code bytes shift between builds; translation keys do not. `MainImage::find_data` finds a byte
string in the executable's read-only segments, `lea_references` finds every
`lea r64, [rip+disp32]` in its code that points at a set of addresses, `find_all` every match of a
byte pattern, `code_before` returns the
code leading up to a site so a known prologue can be found backwards, and `readable` reads data
or GOT slots. A hook that can reach its target from a stable string (a translation key such as
`DESKTOP_PHOENIX_DEV`) does that first, and keeps byte patterns for code with no anchor. Hooks share
their disassembly helpers (`decode`, `decode_at`, `decode_up_to` for the code leading to a site,
`decode_following` through direct `jmp`s, `read_word`, `matches_at`, `last_before` for the last
prologue before a site, `saved_registers_start` to walk back over a prologue's pushes,
`function_containing` for a function's start from the pointers to it,
`call_target` and `slot_call_target` for the function a call reaches, `behind_thunk` for the one a
`jmp [slot]` thunk stands for, `until_return` to cut a
run at its first `ret`, `gpr` to number a register, `slot_call` for the slot a `call [rip+..]`
goes through, `rip_target`, `only` for the single match of a search and `only_after_dedup` for
several sites agreeing on one value) in `hooks/asm.rs`; a hook never imports one from another
hook. `MainImage::locations_naming` finds the panic `Location`s naming a source file. A short,
generic prologue is never enough on its own: the settings title prologue matches 79 functions.
`vibecord-inject`, `iced-x86` and `memchr` are built at `opt-level = 3` even in dev, because these
scans run over the whole 220 MB `.text` and 170 MB of read-only data before Phoenix's `main`. With
`memchr` left at the dev default, one `find_data` took 0.7 s and the engine 35 s before `main`; with
it at 3 a `find_data` takes 5 ms. `lea_references` indexes the image's RIP-relative `lea`s once,
on its first call: one `memchr` pass for the `8d` opcode, then the `(target, site)` pairs sorted
(about a million in 2.0.101321, 16 MB, dropped with the `MainImage` after the hooks install), so
each later call is a binary search. `call_references` indexes the 3 million `ff 15` sites the same
way by slot, and `words_within` the read-only words whose value lies inside the image (a range
outside it still scans). `MainImage::prepare` builds the three indexes on parallel threads when the
scan cache has no answers, and `find_data` splits the read-only data into 16 MiB pieces searched
on a thread each (a piece reads `needle.len() - 1` bytes past its end; overlapping hits are then
dropped so the answer equals one `memmem` pass per segment).

**The scan cache.** Every scan over the whole image (`find_data`, `words_within`,
`lea_references`, `call_references`, `find_all`, `locate`) is answered from `inject-cache.json`
when it holds that query for this binary, and the answer is written there otherwise. Inputs and
sites are stored relative to the image's lowest mapping, so a different ASLR base still hits; a
query with an input outside the image is never cached. The file is keyed by the client binary's
path, size, mtime, device and inode plus `VIBECORD_INJECT_SCANS`, a hash of the scanning sources (`build.rs`, `inject-updates.md`), so a Phoenix update or a change to what a scan answers starts it
empty, while a change to a hook only misses the queries that hook changed. A recalled answer is
checked against the live image before it is used (the needle's bytes at each site, the word's
value, the `lea` or `call [rip+slot]` decoding to an asked target, the pattern matching); one
that fails empties the cache for the run and scans again. The file is rewritten only when
something was scanned or an answer went unused, and then holds just this launch's answers. A
word holding an address (a GOT slot pointing at a function) is looked up with `words_within`,
never with `find_data` on the address's bytes: ASLR changes that needle every launch, so it
always scans and rewrites the file (40–80 ms a launch).

Measured on 2.0.101321 (December 2026, 27 hooks, a debug shim, under the gdb harness below):
the engine took about 1.05 s before Phoenix's `main` with every query scanned one by one
(`words_within` 18 × 22 ms, `call_references` 9 × 41 ms, `find_data` 47 × 6 ms); with the
indexes and parallel searches a launch without a cache takes about 0.47 s, and one with a warm
cache a few milliseconds, with an identical `inject-status.json`. Phoenix logs the same number
as `main init` in the `startup summary` line of `~/.config/discord/phoenix/logs/`. Seen in real
launches (December 2026, 32 hooks, debug shim, the user's display): without a cache `main init`
read 785 ms and `inject-cache.json` was written; with it the engine took 9 ms and `main init`
37 ms, inside the 22–80 ms Phoenix logs on its own, with all 32 hooks installed both times. To measure it
without opening a window, run the client under gdb with the shim preloaded and the
`VIBECORD_INJECT_*` variables set, break at its ELF entry (the hooks are installed by then), and
time that against a run without the shim. `perf` needs `perf_event_paranoid` below 2; without
it, time the scans with `Instant` around them.

## Running on the main thread (`hooks/main_thread.rs`)

GPUI state may only be touched on the main thread, which sleeps in `epoll_pwait` until its
eventfd is written. Phoenix's background threads wake it by scheduling foreground async tasks:
async-task's schedule closure (`0x14086150` in 2.0.101321) upgrades a `Weak` of the platform
dispatcher and calls `dispatch_on_main_thread(dispatcher, runnable, priority)` through its
`dyn` vtable (`+0x28`, `0x12237b50`), which pushes the runnable onto a per-priority queue
(`0x121af0b0`; priority 2 is what tasks use) and pings the eventfd. The main loop
(`0x12239b10`) pops `{1, runnable, …}`, hands `[runnable+0x20]` (a `&'static Location`) and the
two words after it to a tracer that only stores them, and calls `Runnable::run`
(`mov rax, [rdi+0x18]; jmp [rax+0x28]`). So a runnable is async-task's header (the awaiter, two
words; `state`; the task vtable) followed by GPUI's metadata. The header's order is not stable:

| Build | `state` | vtable | `Location` | `run` in the vtable |
| --- | --- | --- | --- | --- |
| 2.0.101321, 2.0.101652 | `+0x10` | `+0x18` | `+0x20` | `+0x28` |
| 2.0.101966, 2.0.101989, 2.0.102020 | `+0x8` | `+0x0` | `+0x28` | `+0x20` |

`main-thread` hooks `dispatch_on_main_thread` (its 47 bytes are unique) to remember the
dispatcher from Phoenix's own calls (the watchdog's every few seconds), and
`main_thread::run_on_main_thread(job)` dispatches one static task of vibecord's through the
original: `state` `COMPLETED | CLOSED`, a vtable whose `run` takes the queued jobs (a bit set)
and whose other entries do nothing, and a `Location` of its own in Phoenix's layout. Only one
dispatch is in flight; a job queued meanwhile rides with it. Jobs run inside `catch_unwind`.

`hooks/task_layout.rs` reads where each of those goes from the client itself: the main loop's
runner (`TAKE_A_TASK`, unique in all five builds) gives the `Location`, the one word it loads
besides the `Instant`; the two-instruction function it calls with the task gives the vtable and
`run`; the `Runnable` drop on its unwind path gives `state`, the word tested against
`COMPLETED | CLOSED`, and must load the vtable from the same place. Anything that does not
read that way leaves the hook out. A layout written down for 2.0.101321 crashed 2.0.101989 on its
first job (chat's icons changing), at address `0x20` under the runner: the dispatch pattern still
matched, so `hooks --check` was clean.


Phoenix's user settings pages are a `u8` enum (31 values in 2.0.101321 and 2.0.101652). The sidebar reads a static
table of six sections (General, Billing, Experience, Games & Apps, Staff Only, Other), each a
translation message plus a slice of page ids, and filters each slice through a visibility
closure before drawing a row per page with the page's title and icon. vibecord **borrows a page
Phoenix hides** rather than adding a value to the enum, so every `match` on the enum stays valid.
Ids of its own (31 and up) would not be safe: a scan of 2.0.102204 found five functions that index
a table by page with no bounds check, and vibecord answers for its pages in only three of them (title,
icon, dispatcher). Opening a page also names its panel through a 31-entry jump table (`0xb09e3b5`),
where a new id would jump to a garbage address, and the `Debug` name (`0x10c0b792`) reads past its
table. 31 is probably also how `Option<Page>` stores `None`.
Which pages are hidden depends on the account: a normal account never sees Phoenix Dev, but a
staff account (or one with staff experiments, as the user's laptop has) sees Phoenix Dev with
Phoenix's own body. So the borrowed page is chosen at runtime from `CANDIDATE_KEYS`, in order:
Phoenix Dev (`DESKTOP_PHOENIX_DEV`, in Other), then Party Mode (`POGGERMODE`, in Experience),
taking the first one Phoenix's own visibility check hides. If both are shown, no row appears.

- `settings-title` finds the page title function from the one `lea` of `DESKTOP_PHOENIX_DEV`,
  walks back to its prologue and reads the translation function's address from the shared tail
  (in 2.0.101652 the tail reaches the call through a `jmp`, which `decode_following` follows).
  Each candidate's page id comes from its key's `lea` inside the title function (Party Mode's key
  also occurs inside other strings, so only references inside the title function count) and the
  title's jump table. The detour answers the borrowed page with vibecord's own key, hash and
  default text, so the sidebar row and the page header say vibecord.
- `settings-body-phoenix-dev` / `settings-body-party-mode` redirect the provider call in that
  page's arm of the content dispatcher (the function that `lea`s one of the loading ids
  `family-center-loading`, `accessibility-loading`, `overlay-loading` or `billing-loading`, tried in
  that order, and whose one jump table directly follows a load of a byte from memory. The panic
  `Location` of `src/nav/settings/user/host/section.rs`, the anchor before, left in canary
  2.0.102276. In 2.0.101652 the
  dispatcher is `0xa5f56f1`, its table `0x17fcd34`, Phoenix Dev's arm `0xa5f66ee` and Party
  Mode's `0xa5f5ee8`) through a pointer slot
  of vibecord's (`InlineHook::redirect_call`, which rewrites only the `call [rip+slot]`
  displacement). Every feature page draws its body through such a provider: the getter returns a
  `(data, build)` pair, `data == 0` means "draw nothing", and `build()` returns a builder called
  as `(out: *mut AnyElement, view, window, cx: &Context)` (the first word of `cx` is
  `&mut App`) inside Phoenix's `update_entity` of the `UserSettings` view. While the page is
  borrowed the detour returns vibecord's provider (`settings_view::provider`); otherwise it
  calls Phoenix's getter, so Phoenix Dev stays intact for staff. Both body hooks report
  `NotFound` unless the page view below resolved, so a broken view takes the row away rather
  than showing an empty page.
- `settings-own-page` (`hooks/settings_page/own_page.rs`, its stub in `choice_stub.rs`) draws every
  vibecord page and borrows no provider. Where it installs, the two body hooks and
  `settings-section-arms` are `NotInThisBuild`; they are the old route, tried only when this one is
  refused (`own_page::is_installed`), so exactly one is ever active. Hosted pages still need
  `settings-hosted-pages` to reach the dispatcher; without it only pages with an arm of their own are
  borrowed. Not used on Windows, where no client was read for it.
  - **Where.** The patch is on the load of the page byte right before the dispatcher's jump table, in
    the middle of the function (`Landing::AnyInstruction`). Stable builds up to 2.0.102204 first drop
    or hide what Nitro (26) and Subscriptions (28) keep in the view, on every page; the canary builds
    that host those two (2.0.102020 on) do not. Landing after that code means Phoenix runs its own
    cleanup, guards included, and vibecord never copies, repeats or skips a drop.
  - **The stub** saves the caller-saved registers, asks `choose_page` whether the page is vibecord's,
    and otherwise puts them back and goes on through the trampoline. For a vibecord page it jumps to
    `draw_own_page(out, window, cx, choice)` with the return address of the call in the hosted pages'
    shared arm (`mov rdi, out; call <an empty element>`). Drawing therefore stands in for that call:
    Phoenix's own code goes on after it, drops the dispatcher's locals once and returns, and a panic
    while drawing unwinds into the landing pad Phoenix has for that call (read from the exception
    tables of 2.0.102204 and 2.0.102276).
  - **What is proven first.** The dispatcher is `(out: *mut AnyElement, label, captures)`, with
    `captures` the five words `[&mut view, dyn data, dyn vtable, window, &mut Context]`.
    `read_dispatcher` follows registers and stack slots from the entry to the page's load. The view
    is what the page byte is read from; the window and the context are the first call's
    `(capture, *capture)`; the context must also have its entity id read in two halves; the two words
    left must be neighbours. The shared arm must do nothing but pass `out` to one call. The window
    and the context are taken from a place some arm of Phoenix's still reads before writing it, so a
    reused stack slot is refused. The stack must be aligned for a call, and nothing may jump into the
    instructions the patch covers. A dispatcher that misses one is `NotFound` with the part named.
  - Seen live on 2.0.102204 (1 January 2027): Plugins, Themes and About drawn between visits to
    Nitro and Subscriptions in both orders, a plugin's view opened and left again, and Account,
    Connected Apps, Appearance and Phoenix Dev still Phoenix's own.
- `settings-sidebar-entry` patches the visibility closure (byte pattern, unique; `0xa79227a` in
  2.0.101652). For a
  candidate page it asks the original closure about every candidate whose body hook installed,
  records the borrowed page, and reports it visible. It requires one of the body hooks or
  `settings-own-page`, so a borrowed page can never show Phoenix's body under vibecord's name.
- **The vibecord section** (`settings-hosted-pages`, `settings-section-arms`, `settings-section`). The page enum has 31
  values; its `Debug` names sit space-separated in the binary (`Profiles Account DataPrivacy
  Privacy Devices Mfa AccountStanding FamilyCenter … PartyMode Keybinds Language PhoenixSwitch
  …`). The sidebar's sections are a static table of 0x40-byte entries `{flag, key, key len,
  default, default len, hash, pages, page count}` (`0x17f3ee58` in 2.0.101321: General `[1 2 3
  8]`, Billing `[26..30]`, Experience `[10..16]`, Games & Apps `[20 18 9 21 19]`, Staff Only
  `[22 Experiments, 23 Build Overrides, 24 Developer Options]`, Other `[17 Developer, 25 Phoenix
  Dev]`; pages 0 and 4–7 are in none, and 4–7 open from Account's own links). The flag is 1 on
  General and Other, the two drawn without a title. The table is read by the sidebar render, the
  search index and one more function with the count compiled in, so vibecord rewrites entries
  rather than adding one. Staff Only and Other are found from the words pointing at
  `USER_SETTINGS_STAFF_ONLY_SECTION` and `USER_SETTINGS_UTILITY_SECTION` (key length checked,
  pages all below 32, the two adjacent), and the entries before them by walking back while an
  entry holds an upper-case key and a page list.
  - **Slots.** The section needs three page ids Phoenix hides, taken in preference order: Phoenix
    Dev (from its candidate key), the first two Staff Only pages, then Phoenix's
    `PhoenixSwitch` page (key `PHOENIX`), Profiles (`USER_SETTINGS_PROFILES`) and Party Mode
    (`POGGERMODE`), each found by its key's `lea` in the title function. A normal account gets
    `[25, 22, 23]`; a staff account (Experiments plugin on) hides only 0, 13 and 16 and gets
    `[16, 0, 13]`; another staff account (the user's desktop, December 2026) is shown
    `PhoenixSwitch` too and hides only 0 and 13. Profiles is hidden for every account and nothing
    seen opens it: **Edit Profile** in the user popout and **Edit Profiles** at the top of
    settings both open the separate profile editor. Party Mode is last, so it lands on
    About. The section takes as many rows as Phoenix hides pages, up to three, and
    `Role::section(rows)` names them: three are Plugins, Themes and About, two drop Themes (still
    a stub), and one is the combined page. When `settings-hosted-pages` installs, every page in the
    content dispatcher's jump table (`dispatch_pages`) is eligible — hosted pages included — in the
    same preference order, so accounts that work today keep the same pages and builds where every
    hidden page is hosted still get all three rows. Without `settings-hosted-pages`, a page is taken
    only when its arm of the content dispatcher is its own (`own_arms`), since hosted pages share
    one arm and never reach the dispatcher (`inject-updates.md`). Only when no eligible page is
    hidden does the section stay off and the single borrowed row above apply; requiring all three
    left that desktop account with no section at all.
  - **Layout.** The Staff Only entry becomes `VIBECORD_SECTION` / `vibecord` with the slots
    (`Role::section` of the slot count); every other entry loses the slot pages, since the
    visibility detour answers a slot as shown wherever it is listed; Other's entry takes Staff
    Only's pages ahead of its own. When Phoenix shows a Staff Only page that is not a slot (a
    staff account), Other's entry also takes Staff Only's flag, key, default and hash, so a
    **Staff Only** heading sits below vibecord with Experiments, Build Overrides, Developer
    Options, Developer and Phoenix Dev; otherwise the bottom stays Phoenix's untitled Other.
  - **Deciding.** `plan_section` runs in the visibility detour at most every 250 ms and never
    while a search is typed; `SectionState::apply` writes only when the plan changes. Each
    distinct slot set's page lists are leaked once and reused. The entries' page is kept
    writable and each change writes lengths down before pointers so no reader sees a slice
    longer than its data.
  - **Hosted pages (`settings-hosted-pages`).** `UserSettingsFrame` keeps a `HashMap<Page, Rc<dyn
    Factory>>` of hosted page overrides alongside its `FrameHost`. Inside its `us-sidebar-native`
    render body (found as the single `us-sidebar-native` function reached by a call chain from the
    non-generic `discord_desktop_user_settings_view::view::UserSettingsFrame` type name, excluding
    `UserSettingsFrame<GuildSettingsSection>` for server settings from 2.0.102180 on), it checks
    `contains_key(&overrides, &page)` (`call [slot]; test al, al; je <fallback>`) and then an
    indirect `FrameHost` vtable call (`test al, al; je <hosted>`) before `<fallback>`; when
    `contains_key` answers false it clears any cached hosted page and builds `PageArea`, which
    renders `PageContent` and reaches the content dispatcher. `settings-hosted-pages` redirects that
    one GOT call site (by pointer `[rsi]` on 2.0.101652+, or by value `esi` on 2.0.101321),
    returning `false` whenever `role_of(page)` is `Some(_)` and calling Phoenix's original
    otherwise. It runs before the section's hooks so its install state decides whether hosted
    pages are eligible in `slot_preference`, and returns `NotInThisBuild` on a build whose
    dispatcher has no shared arms.
  - **Bodies.** (The old route, used only where `settings-own-page` above is refused.) Only
    Phoenix Dev's dispatcher arm can take a vibecord body (Staff Only arms use
    other provider protocols: Experiments reads state from the view, Developer Options' getter
    returns a builder of another signature), so `settings-section-arms` builds a stub per
    preferred page (`push rax; mov rax, &OPENED_PAGE; mov byte [rax], page; pop rax; jmp
    <Phoenix Dev's arm>`, within ±2 GB of the table) and points the content dispatcher's
    jump-table entries of the current slots at them, the rest back at Phoenix's arms. The
    Phoenix Dev body detour takes the page the stub recorded and clears it, so Phoenix Dev opened
    from its own row (a staff account) finds nothing recorded and draws Phoenix's page. Each
    role has its own builder (`settings_view`: Plugins is the plugin grid, its search and the
    plugin views; Themes a stub; About the status heading and the in-client switch);
    `Role::Combined` is the old single page. The title, icon and visibility detours answer by
    `role_of(page)`; Themes and About are listed by a search that their title or "vibecord"
    contains, Plugins by the plugin search.
  - Seen live on 2.0.101652 (December 2026, the staff account): the section under Games & Apps
    with Plugins, Themes and About and their icons, Staff Only below it with Experiments, Build
    Overrides, Developer Options, Developer and Phoenix Dev, and each vibecord row opening its
    page.
  - Seen live on 2.0.101321 on both accounts: the section shows under Games & Apps with the three rows and
    their icons, each opens its page, and the search narrows the rows. On the staff account,
    Staff Only follows it and Phoenix Dev opens Phoenix's own page. On the two-page account the
    section holds Plugins and About, both open their pages, and Staff Only follows it.
- `settings-icon` (`hooks/settings_icon.rs`) gives each vibecord row its icon (`PuzzlePiece`,
  `PaintPalette` 430, `CircleInformation` 123 in 2.0.101321) by role.
  A page's sidebar icon is an entry of a 32-entry `u16` table indexed by page, so the hook writes
  the table and patches no code. The table is read (`lea reg, [table]; movzx r, word [reg+page*2]`)
  within 0x60 bytes after a `call [slot]` whose GOT slot holds the title function, since the sidebar
  asks for a page's title and then its icon: in a 16-byte function called there, or inlined in the
  sidebar from 2.0.102180 on. The first 31 entries must all be ids of known icons, and every title call has
  to agree on one table. An icon id is the position of its name in Phoenix's space-separated icon
  name list, found by its start `A Accessibility Achievements ` (Fire is 293, PuzzlePiece 506 in
  2.0.101321). The table's page is kept writable (`InlineHook::keep_data`) with a copy of
  Phoenix's ids, and `show_icons` writes each role's icon over its page and Phoenix's own id
  everywhere else. `settings_page.rs` calls it whenever the section's plan or the borrowed page
  changes. Seen live on 2.0.102170: Plugins and About with their icons, Phoenix's rows with theirs.
- `settings-badge` (same file) keeps Party Mode's confetti cannon off the vibecord row on its
  page. The icon is not the culprit: after the row is built, the sidebar asks a 21-byte badge
  lookup, `(page) -> (path, len)` (`0x11c95b73`, `cmp dil, 0xd; lea rcx,
  [web/poggermode/poggermode_settings_badge.svg]; cmove`; `0x12b459e2` in 2.0.101652, which
  ends `mov edx, 0x2c; ret` where 2.0.101321 had `push 0x2c; pop rdx; ret`, so the pattern stops
  at the `cmove`), and with a path it replaces the row's
  icon with that SVG. The lookup is found from the path's `lea` (two code sites use it; the one
  inside the lookup's byte shape is taken) and its one caller through its GOT slot (`0xac94caa`),
  whose call is redirected. The detour answers none (`(null, 0)`) for a page with a vibecord role
  and calls the original otherwise. Seen live in a launch (December 2026, 43 hooks): About, on
  Party Mode's page, drew its info icon instead of the confetti cannon.

## The page body (`hooks/settings_view.rs`)

`hooks/settings_view.rs` holds the kit, the public entry points and the draw walk, and
`settings_view/` one concern a module: `locate.rs` finds the functions in the client, `page.rs`
builds elements with them, `rows.rs` holds each row's texts and click handlers, `messages.rs` the
keys and defaults handed to Phoenix's translator, `listing.rs` the cached plugin list and its
control-socket calls. Which items a page holds, in which order and grid column, is decided by
`page_model::layout`, a pure function returning typed `Item`s that the draw walks.

The body is built from Phoenix's own GPUI functions, found from two anchors and a vote over
Phoenix's own switch rows (addresses as of 2.0.101652). 2.0.101652 moved most settings pages onto
hosted `Part` components (builders returning pointers, a toggle row taking an `Rc<dyn Any>`
action) and dropped the Developer arm's "Developer Mode" row the earlier recipe decoded, but the
leyline `Switch` row is still Phoenix's own (124 call sites), so the rows stay on it. Every
value moves through out-pointers, so each step writes into a 4 KiB, 16-aligned scratch buffer.

- **The page.** Phoenix Dev's page builder (`0xa755d60`) holds the one `lea` of
  `DESKTOP_PHOENIX_FOLDERS`. The last three calls before it (decoded from the first of 16
  starting bytes that lands on the `lea`) are `div(out, &Location)` (`0x1515c0f0`; the
  `Location` is the last RIP-relative `lea` before it) and the two column styles (`0x151a0ee0`,
  `display: flex`, and `0x151a1200`, `flex_col`). After the anchor come the heading (below);
  `into_any(out, div)` (`0x14f58730`), the target every call there agrees on that loads `rdi`
  from memory and sets `rsi` in the two instructions before; and `Div::child<AnyElement>(out,
  div, &element)` (`0x14b0cde0`), the one callee there whose first slot call is an `AnyElement`
  move (`mov rax, rdi`, four `movups`/`movaps` of 32 bytes, `ret`).
- **The page without its anchor** (`shaped.rs`, used when the Folders page is not found; canary
  2.0.102276 has no `DESKTOP_PHOENIX_FOLDERS`). The flex setters are the functions that only set
  one style flag: `display: flex` and `flex_col` are the one pair whose flags sit a byte apart and
  write values of one size. `div` is the callee most often called just before that pair (at least 8
  sites), its `Location` the nearest one taken before it, `Div::child` the callee those sites agree
  on whose first slot call moves an `AnyElement`, and `into_any` the callee they agree on that
  converts an element of the div's size. It also resolves `leyline::hosted::display::Heading`
  (`Heading::into_any` from that type name + length store, `Div::child<Heading>` calling it and
  copying the div's size, and the leaf `Heading::new(out, variant, &text)` voted across their
  callers with `heading-lg/semibold`'s index from the typography table, verified against a caller's
  `esi` immediate). Even when no heading resolves, `page_model::layout` keeps Plugins (with its
  search bar, grid and opened plugin view), Themes and About separate, omitting only heading items
  and keeping the **Back to all plugins** link in an opened plugin's description. On 2.0.101652 to
  2.0.102204 `anchored_page` succeeds first and nothing changes.
- **The switch.** `Switch::new(out, id, len, checked)` (`0x11394f42`) is the call after a
  `lea rsi` of one of four switch ids Phoenix's pages use (`a11y-sync-forced-colors`,
  `dp-persistent-codes`, `forum-post-everyone`, `access-rules-gate`) with `mov edx, <id length>`
  before it. Each of its call sites (through every GOT slot holding it) is decoded to its first
  24 calls, a call counting as hashed when the last write to `rcx` since the previous call is a
  `mov rcx, imm64`. Per site the label setter is the first call that is neither `Switch::new`
  nor the plain translate and is not hashed, the rich translate the next hashed one, and the
  description setter the call right after that; each is then a vote over all sites (a unique
  winner with at least two votes, or one for a description setter, which must also copy the label
  setter's field and take no vtable's address, since 2.0.101989's other one attaches a help link): `label(out, &switch, text)` `0x1334f810`, the rich translate
  `0x140dea70`, `description(out, &switch, rich)` `0x137ed6d0`. The click slot is the vote of
  `click_slot_in` over each site's callees after the label (0x240; `Switch::new` writes `None`
  there). `row_element(out, &switch)` (`0x13c43420`), the switch's conversion to an
  `AnyElement`, is the function holding the `lea` of the type name `leyline::hosted::Switch`
  followed within four instructions by a store of its length, its start the highest function
  pointer in read-only data within 0x200 bytes before the `lea` that decodes to it without a
  `ret`; its first `mov edx, imm32` is the switch's size (0x258). Canary 2.0.102276 reaches the
  setters through one-jump wrappers and builds switches that are seeded elsewhere, so the field
  size is read through the wrapper and a site counts only when it seeds the switch itself.
- `label` and `description` write only the switch's first `field_size` bytes into `out` (the
  last `mov edx, imm32` before their `ret`, 0x1e8, the shared field part), so each writes into a
  spare scratch and vibecord copies those bytes back over the switch before the next step.
  Resolving checks that both copy the same size, that it ends before the click slot, and that
  the slot and its vtable word fit in the switch.
- A row is `Switch::new`, the plain translate, `label`, the rich translate, `description`, the
  handler written at the click slot and `row_element`; the element goes into the column with
  `Div::child<AnyElement>` inside a `div` styled `p_3` rewritten to 0.5 rem above and below,
  because the switch row brings no spacing of its own (seen live without it: rows touching).
  Without the flex setters the element goes into the column bare.
- Labels are the 24-byte `{tag 0x18, ptr, len}` string the plain translate returns.
  Descriptions must come from the rich translate `(out, key, len, hash, &default, args,
  count)` called with no arguments: `description` reads its argument as a slice of 0x38-byte
  rich-text spans, and a plain string there aborts Phoenix with a garbage allocation size.
  Keys are `VIBECORD_PLUGIN_<ID>_NAME`/`_DESCRIPTION` with an FNV-1a hash, so Phoenix's catalog
  misses and the default text (`tag 1`, `&'static str`) is drawn. Ids and texts are leaked once
  per plugin, since every one of these takes `&'static str`.
- The row's click handler is an `Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>` that
  Phoenix's `on_click` setters store at an offset read from their own code (the `mov [reg+D],
  rax` after the `lea` of a vtable; `D - 8` is the slot, 0x240 in 2.0.101321 and
  2.0.101652). `Switch::new` leaves it
  `None`, so vibecord writes a leaked `RcBox { strong: 1 << 40, weak, plugin index }` and a
  static vtable (`drop` a no-op, size 8, align 8, `call_once`/`call_mut`/`call` all `toggle`)
  there without dropping anything. The counts never reach zero, so Phoenix never frees memory
  its allocator did not hand out. `toggle` gets the new state by value and sends
  `set_enabled` over the control socket.
- Each `bool` setting gets a switch row of its own (`setting_row`), labelled with
  `setting_label` (the key in sentence case, as on the `/vibecord` panel) and described by the
  setting's description, under keys `VIBECORD_PLUGIN_<ID>_SETTING_<KEY>_NAME`/`_DESCRIPTION`.
  Its handler is the same leaked `RcBox` shape whose value points at a leaked
  `SettingTarget { plugin, key }`, with a second static vtable whose calls are `flip_setting`,
  which sends `SetValue`; either answer's `PluginView` replaces that plugin in the cached list
  by id. Seen live: the rows draw like Phoenix's own, and a click flips the switch and lands in
  `config.toml`.
- The page is laid out in sections drawn with the heading Phoenix Dev's page uses for
  "Folders": the plain translate, then `heading(out, &text)` and `append(out, column,
  heading)`, the two calls after the translate that follows the one `lea` of
  `DESKTOP_PHOENIX_FOLDERS` (`0xa5fa5c0` and `0x13efe180` in 2.0.101652). Phoenix's column styles are flex flags with no gap, and a heading
  has no top margin, so a heading with a single space stands before a section as its spacing.
  Heading texts are leaked once per distinct text under `VIBECORD_PAGE_HEADING_<hash>` keys,
  in an interner bounded far above what a session draws, since search queries and relative times
  make new headings.
  Without the heading the page falls back to one column, each plugin row followed by its
  setting rows. The overview (`page_model.rs` holds its texts and links, unit-tested) is:
  1. A status heading, `vibecord <version> · <on> of <total> plugins on`, naming a plugin that
     faulted this session (or counting several), from the control socket's `about`.
  2. The **In-client integration** switch, `[inject] enabled` through `set_inject` (applies at
     the next launch), whose description links **Open config.toml** and **Open the data
     folder**.
     Under it, when this copy updates itself, the **Automatic updates** switch, whose description is
     the updater's stage with **Check now** or **Update now** (`update.md`).
  3. A **Plugins** heading over a two-column grid of the plugins' switch rows, sorted by name.
     A plugin with settings ends its description with a **Settings** link. A faulted one starts
     with the hook and message it crashed in and how to get it back, and its switch draws off, so
     switching it on starts it again (`plugin-host.md`); its description key carries a hash of the
     text, so the client does not draw a cached one.
- Clicking **Settings** opens that plugin's own view: a back arrow and the `<Name> settings`
  heading on one row, its switch row (whose description links **Back to all plugins** only when
  the arrow cannot be drawn, and names the `text` settings still
  changed with `/vibecord` when the text field below did not resolve), then its settings in
  declared order, shown whether or not the plugin is on. A `bool` is a switch row. A `choice` is one switch row per option (`<Setting>: <option label>`,
  on for the chosen one); turning one on sends it with `SetValue`, and turning the chosen one off
  sends nothing, so the redraw leaves it on (`ValueTarget { send_when: true }`). An `integer` is a
  row labelled `<Setting>: <value>` whose description gives the range and page links
  `https://vibecord.invalid/set/<plugin>/<key>/<value>` (`PageLink::SetNumber`, followed by
  `follow` and redrawn by `page-links`): two steps down and two up, the small one 10^(digits of
  the span − 3) and the large ten times that, clamped to the range and labelled by the real
  change (`−600` when 1000 would pass the floor), plus `Default: <n>` when the value differs. Its
  switch is on while the value differs from the default, and turning it off sends the default
  (`send_when: false`). Phoenix keeps a rich text by its message key, so a number row's keys
  carry the value; with the same key its links stayed those of the first value drawn. Seen live
  on Message Logger's view: steps, the default link and the option switches land in
  `config.toml` and redraw at once.
- A `list` setting is one toggle row per option, labelled `<Setting>: <option label>`, on for
  the entries in the list; a click sends the array with that option added or removed, in option
  order (`page_model::list_toggled`). A setting whose `shown` is false is not drawn at all, so a
  dependent row appears and disappears with the setting it needs.
- A `text` setting is a row labelled `<Setting>: “<value>”` (`empty`, or the first 48
  characters and `…`), switched on while the value differs from the default (turning it off
  sends the default, as for integers, and the description names it), then a text field of
  Phoenix's own under it (`hooks/text_field.rs`). Its keys carry a hash of the value, for the
  reason number rows carry theirs. Seen live on Message Logger's view: typing lands in
  `config.toml` a second after the last key, the row redraws with the new value on the next
  redraw (a pointer move), the switch restores the default, and the value shows after a
  relaunch.
- **The text field** is a `RichTextState` entity (`mana-gpui`'s `rich_text`), kept one per
  (plugin, setting) for the process (a new one if the page draws into another window); the page
  reads its text on every draw, which a keystroke triggers because the field's element reads the
  entity during the `UserSettings` render. A changed text is queued, and the control worker (`text_field`'s `TypingSaver`) sends `SetValue` once it has been unchanged for a second (one send per setting, the
  latest text). Saving does not redraw (`Window::refresh` is main-thread only). No setter for a
  state's text was found, so a saved field is renewed instead: once its value is saved, and the
  field still reads what was saved, the entry is forgotten and the next draw creates a fresh,
  empty state; turning a text row's switch off (back to the default) forgets it too, with any
  typing still waiting. Forgotten states are never dropped, since vibecord holds no destructor
  for them; one leaks per save. Seen live on Message Logger's view: typing `xy` into Edited
  prefix landed in `config.toml`, the row read `“xy”` and the field showed its placeholder again
  on the next redraw. Everything comes from code found by anchors (2.0.101321 addresses in
  brackets unless marked):
  - **Plain field**, Phoenix's `TextInput` (`leyline::hosted::text_input`, the one Friend
    Nickname and devtools fields use, no icon, 0x310 bytes): `TextInput::new(out, &handle)`
    (`0x12a74a00`) is the one function matching `53 48 89 fb 48 81 c7 <imm32> ff 15` whose
    immediate is the handle offset the text-input renderer loads into `esi` just before its
    entity lookup (0x298) and whose slot call is the entity clone `SearchBar::new` calls first.
    `Div::child<TextInput>(out, div, &input)` is the lowest of the identical 114-byte copies
    (`41 56 53 48 83 ec 48 … 48 89 c2 ff 15`, `0xbb670c9`) whose callee, the `into_element`
    (`0x12e9bcf0`), `lea`s the type name `leyline::hosted::text_input::TextInput` and stores
    its length right after. The field needs no element id. The div then goes through the
    search box's `element` conversion below. Without the plain field the search box is used.
    (`VoidTextArea::new`, `0x12a4e920`, custom status's builder, is a different element.)
  - **Search field** (the fallback), from the sidebar's search box, the `lea` of `user-settings-search` with a
    `call [slot]` ending right before it: that call is the builder `(out, &handle)`
    (`0x12a4d500`, the search-bar component, hence the magnifier), the first slot call after the
    `lea` is `with_id(out, &builder, id, len)`, the first `mov byte [reg+D], 1` after it is a
    flag the sidebar sets (`0xE4`), the first slot call after that loading `rsi` and `rdx` is
    `Div::child(out, div, &builder)` and the next is the conversion to an element. The sidebar's
    change handler (`0xaafc287`) is skipped. The div gets `p_3` when the flex setters resolved, rewritten to 0.75 rem above and below
    only (`PaddingFields::write_rems`), so the field lines up with the rows and headings.
  - **Reading**, from the code before a `lea` of `text-input` (the text-input renderer
    `0x12e281d0`; decoding is retried from 16 starting bytes until it syncs): `lea rdi,
    [app+0x28]` and the entity lookup `(entities, id_low, id_high) -> (data, vtable)`, the
    `type_id` call through the vtable (`+0x18`, written through an out pointer) and the two
    `mov r64, imm64` it is compared with (`RichTextState`'s `TypeId`), then `text(out, state)`
    giving a `SharedString` and `as_str`; the release is the `cmp byte [..], 0x19` (an `Arc`
    tag) and the slot call after the `lock dec` (`drop_slow`).
  - **Creation**, the functions matching `CREATOR_PATTERN` (`sub rsp, imm32; mov r12, rdx;
    mov rbx, rsi; mov r14, rdi; inc qword [rsi+D]; lea r15, [rsi+0x28]`, the body of a whole
    `cx.new(|cx| RichTextState::new(window, cx))` taking `(out, &mut App, &mut Window)`), walked
    back over their pushes to the `push rbp` (`pushes_start`; 2.0.101652 added `push r13`), whose
    first `movups xmm, [rip+X]` loads that `TypeId`. In 2.0.101652 a creator follows
    `RichTextState::new` (the slot call after the `mov [rdx], rbx` storing the context) with
    setters taking a static text, `(out, state, ptr, len)` with `lea rdx, [rip+text]` and
    `mov ecx, len` before the call: `with_placeholder_text` (`0x113792a7`) and `with_text`
    (`0x113796c1`, the initial value, which Phoenix Dev's text playground fills with `wumpus`,
    `vacation.mp4` and the like). The setter more code calls is the placeholder's, and the
    creator used is one whose follower is that setter, with the fewest calls (`0xae984f6`, a
    plain "Enter your response..." field). The earlier rule, the largest group of creators with
    identical callees, took a playground creator on 2.0.101652, whose field showed `wumpus` and
    filtered the page by it, and its follower taken as the placeholder setter crashed Phoenix
    with a garbage allocation size when the Plugins page opened (both seen live). When no
    creator's follower takes a static text (2.0.101321) that rule still applies: grouped by
    callees until `ret`, the largest group wins and its lowest address is used (`0xabc58d3`,
    the search box's own).
  - **Placeholder.** Each setter edits the state in place and then copies it to `out`, so
    vibecord calls it on the live state once after creating it, with a 4 KiB copy it never
    drops. In 2.0.101652 it is `with_placeholder_text` above, given "Type a new value" or
    "Search plugins" as a static text (`PlaceholderSetter::Text`). In 2.0.101321 it is
    `with_placeholder(out, state, &message)` (`0x11efb9db`, `PlaceholderSetter::Message`), the
    call that most often follows `RichTextState::new` within 1 MiB of the creator, other than
    the plain creator's own follower, given a message `{key, len, default, len, hash}`
    (`VIBECORD_TEXT_SETTING_PLACEHOLDER`). Without it the field says "Search".
- **Grid rows.** A grid row is a `div` with only the first column style, which is
  `display: flex` and leaves the default row direction. Each cell is a plugin's row element
  styled `overflow_hidden` (so its automatic minimum width is zero, since GPUI text reports its
  unwrapped width as its minimum), `w_full` (equal flex bases, so equal shares) and `p_3`
  (0.75 rem padding, the gutter; its outer side is then rewritten to zero, so the grid's edges
  line up with the headings above it while the two columns keep a 1.5 rem gap). The cell is a
  `div` holding the switch element, turned into an element with the kit's `into_element`, which
  is `into_any` since 2.0.101652 (2.0.101321's was the conversion inside the settings `keyed`
  wrapper, which handed the div to a search-highlighting hook whose own element ignored the
  cell's styles; no keyed wrapper is used now). An odd last row gets an empty filler cell. The
  style setters (`flex_style.rs`) come from the second column style,
  `flex_col`: its code gives the setter shape (prologue with branch displacements wildcarded,
  `mov rax,[rbx+8]; mov rax,[rax+0x410]`, then `mov edx, 0x88` and the 0x88-byte copy of the
  `Div`); within 4 MiB of it, `size_full` is the setter storing two adjacent 8-byte lengths of
  `0x3f800000_00000002` (relative 1.0; a length's low word is its tag, 0 pixels, 1 rems, 2
  relative), `w_full` the one storing that length only at `size_full`'s first field (0x1e8),
  `p_3` the one copying 16 bytes of `{1, 0.75, 1, 0.75}` into two adjacent 16-byte fields, and
  `overflow_hidden` the one writing 2 to two adjacent bytes (0x270, 0x271). Without all four the
  overview lists plugins one per row with their settings sections under them.
- **Page links** are `https://vibecord.invalid/…` URLs (`plugins`, `plugin/<id>`,
  `open/config`, `open/data`) passed to the rich translate as arguments: a 0x28-byte
  `{name ptr, name len, value}` where the value is `{usize::MAX, ptr, len}` (a borrowed static
  string), with `[label]({argument})` in the default text. A click reaches Phoenix's
  main-thread link function `open_url(out, &App, url, len)` (`page-links`,
  `hooks/page_links.rs`), which spawns the opener task on a worker. It is found as the function behind a `lea` of a `Location` in `mana-foundation/src/external_url.rs` followed by a GOT
  call, whose prologue is `push rbp … push rbx; sub rsp, imm32` and which keeps all four arguments and passes the app on
  first, choosing the one most code calls through its GOT slot (nine sites in 2.0.101321). 2.0.101989 has no such
  function; there the hook sits on the router `open_url(url, len, window, app)` (`inject-updates.md`), returns without
  calling it for a page link, and opens a trusted masked link through the platform opener the router ends in. The detour follows a page link on the
  main thread, calls `Window::refresh` on the window the page last drew into (the
  function below, now resolved by `page-links`), and hands Phoenix an empty link instead, which
  its opener refuses with a warning, so nothing opens and the return value stays Phoenix's own.
  The refresh re-renders the page within a frame with the pointer still. `open-link` follows
  page links too (on the worker, with no redraw) in case `page-links` is missing. **Open
  config.toml** and **Open the data folder** run `xdg-open` on the paths `about` gave.
- **The Plugins page's own search bar.** Under the page's heading, above the grid or the search
  results, sits a text field of the same kind as a
  `text` setting's (`text_field::field` under the owner `""` and key `plugin-search`, with its
  own placeholder `VIBECORD_PLUGIN_SEARCH_PLACEHOLDER`, "Search plugins", and 0.25 rem below it),
  read on every draw and
  never saved. When it holds text it is the query; otherwise the sidebar's is. A keystroke
  redraws the page, as for text settings, so the grid narrows as the user types. Without the
  text field kit the page has no bar and only the sidebar's search filters it. Seen live
  (December 2026): "Search plugins" while empty, the heading reading `53 plugins match “mes”`
  then `43 plugins match “message”` key by key with the bar keeping focus, and the grid back
  once cleared.
- The settings search filters the page. The sidebar keeps its query in the `UserSettings` view,
  but the page builder's `view` argument is a per-page entity, not that view, so the query is
  read where the sidebar reads it: `settings-search` hooks the function the sidebar calls
  directly after the `lea` of `user-settings-search` (two code sites reference the string; the
  one with the call is used). That function takes `(out, &UserSettings, cx)` and starts with
  `add rsi, <offset>` (0x188 in 2.0.101321; 0x178 in 2.0.101652, `0xa6ec69b`), copies the
  query into `[rsp+A]` (through a call given `lea rdi, [rsp+A]`, or in 2.0.101652 a `movaps`
  store) and reads it with `as_str` (`0x151a4540`, the `call [slot]` right after
  `lea rdi, [rsp+A]`), returning `(ptr, len)` in `rax:rdx`. The
  detour calls `as_str` on the live field, keeps a copy of the query, and calls the original.
  A plugin matches when its name, id or description contains the query (case-insensitive) and
  then shows all its settings; a plugin matching only by settings (of any kind, so a plugin
  that is off can be found by them) shows just those. The first heading then reads `N plugins
  match “q”` or `No plugins match “q”`.
- **The row in search results.** Phoenix decides a page's row with the visibility closure
  `settings-sidebar-entry` patches: `page_matches(&{results, query}, page) && shown(page)`,
  where `page_matches` is true with no query, when one of the page's search terms is in the
  engine's results, or, for a page without terms, when its title contains the query. A section
  is drawn when one of its rows is. The detour answers the borrowed page with
  `settings_view::search_lists_vibecord`: always with no query, and with one only when
  `page_model::listed` finds a plugin in the cached list (asked for the first time, the row showing meanwhile). So "message" lists the row with Phoenix's pages and "billing" does not. While a
  query is typed the borrowed page is kept as it was chosen without one, since the search hides
  every candidate and choosing again would move a staff account's row to Phoenix Dev. The
  closure that filters a selected page's own entries (Account Info and the like, `0xacfdc02` in
  2.0.101321) looks up category keys such as `account_info_category` and is not involved.
- The plugin list and `about` are feeds of the control worker (`plugin_switches`, `update_watch`), primed
  when a body hook installs, so a draw never waits. A change made on the `/vibecord` panel redraws the page
  at most two seconds after its last draw. A page drawn before the first list redraws itself when the list
  lands (`frames::refresh_on_arrival`).
- A click on a switch redraws the page by itself: Phoenix re-renders the `UserSettings` view
  within a few milliseconds of `toggle` returning, and `draw` then reads the state
  `plugin_switches::set_enabled` wrote before it sent anything. The answer corrects it and redraws only when
  it differs (a dependent setting now shown); a refused or lost change asks for the list again at once. A page link has no such re-render, so `page-links` calls
  `Window::refresh(&mut Window)`, which is out of line in 2.0.101321: the 70-byte function
  matching `48 89 f8 48 8b bf ? ? ? ? 48 b9 ff ff ff ff ff ff ff 7f 48 39 4f 10 73 ? 0f b6 4f ?
  80 c1 fd 80 f9 fd 77 ? c6 80 ? ? ? ? 01 be 01 00 00 00 e9` (unique), whose borrow-panic
  `Location` names `gpui-pre/src/window/discord_invalidation.rs`. From 2.0.102180 on the invalidator is
  part of the window rather than behind a pointer, so the function reads it at `rdi+D` and ends by jumping through a
  slot after `add rdi, D; mov esi, 1`. `WINDOW_REFRESHES` holds both shapes; the second also occurs inside
  larger functions, so only a match that starts a function counts. Every hook that redraws
  depends on it, and `hooks --check` names it as `Window::refresh` when it is lost. It sets the window's refresh
  flag and calls the invalidator's `set_dirty(true)`; seen live, the next frame re-renders the
  cached settings view. The window is the one `draw` was last called with (its `Window` lives in
  a box GPUI never moves), and the call is made on the main thread inside the click's dispatch.

Seen live on 2.0.101652 (December 2026, the staff account, a private X display): Plugins
showed `Plugins · 19 of 84 on`, the empty **Search plugins** bar and the two-column grid; a
grid switch turned Auto DND While Playing on in `config.toml` and redrew; its **Settings** opened
the view, where a choice option's switch set `status = "idle"`; Message Logger's view drew its
bool, integer, choice and text rows, a step link wrote `log_size = 1500` and the row's switch
restored 500, typing `xy` into Edited prefix saved it a second later and its switch restored
`""`; **Back to all plugins** returned to the page; the bar narrowed it to `43 plugins match
“message”`; the sidebar search kept the section with Plugins for "message", all three rows for
"vibecord" and none for "billing"; Themes showed its stub and About the status heading, the
in-client switch and its links. Always Trust's view drew `← Always Trust settings` with the arrow
beside the heading, and a click on the arrow returned to the grid.

Seen live on a normal account (2.0.101321): the row sits in Other between Developer and Log Out with the
puzzle-piece icon; the overview shows the status heading, the in-client switch and the
two-column grid; **Settings**, **Back to all plugins** and the switches redraw at once with the
pointer still; switches and the in-client switch land in `config.toml`; and typing in the
settings search narrows the open page keystroke by keystroke. The single borrowed row is now
only the fallback when Phoenix hides fewer than three of the section's pages; its staff path
(Party Mode borrowed, Phoenix Dev left alone) is covered by
`borrows_the_first_candidate_phoenix_hides`.

## Opening links (`hooks/open_link.rs`)

Phoenix opens every link through one opener, a zero-sized closure kept as an
`Rc<dyn Fn>`, whose body is the only code referencing `the OpenURI portal didn't open a link`
(twice). It takes `(closure, url, url_len, token, token_len)` in `rdi`..`r8`, where `token` is
an optional `XDG_ACTIVATION_TOKEN` (null when absent), with no stack arguments. It checks the
scheme, then tries the opener commands (`xdg-open`, `gio`, `open`) and the OpenURI portal.
`open-link` finds it from that string: the function holding a `lea` of it, taken only when the
code up to its first call copies `rsi`, `rdx`, `rcx` and `r8` away and passes `(url, url_len)`
straight to the scheme check (`mov rdi, rsi; mov rsi, rdx; call`). The registers it keeps them
in change between builds (2.0.101652, `0x11f003c9`, keeps `url` in `rbp` where 2.0.101321 used
`rbx`, and spills the token with `sub rsp, imm32`), so they are decoded, not matched as bytes. The detour asks the plugins over the control socket
(`open_link`, 250 ms timeout) and calls the original with their link, or with Phoenix's own
when the socket fails, the link is not UTF-8 or no plugin changed it. The opener returns an
error object in `rax` (`not an absolute URL a launcher can take` and the like) that its caller
reads, so a detour always returns what the original returned; returning without calling it
crashed Phoenix. The replacement lives
until the original returns, which is enough because the opener copies what it spawns. Seen live
(December 2026, with `xdg-open` stubbed to log): a Steam store link clicked in a message
reached the opener and went out as `steam://openurl/<link>` with Open In App on, an
`https://example.org/setup.exe` link went unchanged, and **Search with Google** on a selected
word went out as `https://duckduckgo.com/?q=<word>` with Replace Google Search on and as
`https://www.google.com/search?q=<word>` with it off.

## Asking vibecord from a hook (`hooks/control_feed.rs`)

One thread, `vibecord-control`, talks to the control socket for every hook, over one kept-open `Client`.
It starts with the first question; if it cannot start, the last answers stand. Hooks reach it in three ways:

- **`Feed<T>`** (`control_feed/feed.rs`) is one question with one answer: the plugin list, `about`, Call
  Timer's call, the file marks. `latest()` returns the last answer at once and asks for a newer one when
  that one passes `Pace::fresh_for`, so the last draw is always followed by one more question. An answer
  that differs from the last one redraws the main window.
- **`Source`** is the trait under it, for questions that carry state: `platforms.rs` and
  `reaction_avatars.rs` (batched ids), `menu_entries.rs`, and `text_field.rs`'s delayed saves. `due` must be
  quick and must not reach `nudge` or `fire`, not even through `plugin_switches::is_on` (use `was_last_on`,
  which only reads the last list): the worker calls it holding its own lock. Message Latency's first `due`
  did, and froze the client within seconds of opening a channel (seen live, December 2026), so the worker
  now ignores a nudge and refuses an action from inside `due`, with a warning.
- **`fire(name, request, done)`** sends one action. `done` gets the response, or `None` when it was refused
  or lost, which the worker has already logged.

What to know before changing it:

- **Order.** Waiting actions go before any question, then hurried questions, then the one due longest
  (`schedule::next`). A request in flight is not interrupted: a question holds the line for at most 250 ms,
  an action 500 ms.
- **Replies are matched by order alone**, so a client that failed in any way is dropped, never reused. Only
  a request that hit a closed socket before it was delivered is sent again, on a new one.
- **A failure** keeps the last answer, is logged once in a row, and is retried after `Pace::retry_after`,
  three times without a reader. A panic in a parser or a `done` counts as one and stays inside it.
- **A click edits the feed first** (`Feed::edit`), then fires. An answer to a question asked before the edit
  is dropped, so it cannot undo the click. `edit`'s closure runs under the feed's lock and must not read
  another feed: `nudge` takes the worker's lock, and the worker takes the two in the other order.
- **A redraw** is `Job::RefreshMainWindow`. With no dispatcher yet it is owed, and the next platform, reactor
  or settings draw pays it (`settle_owed_redraw`).

**What still waits for the socket.** `ask_now` opens a client of its own, so a busy worker cannot delay it.

| Where | Waits at most | Why |
| --- | --- | --- |
| `open-link` | 250 ms | The answer is the link to open; runs on Phoenix's worker |
| Trust checks, pin prompt, middle-click paste, the code button (`is_on_now`, `is_switched_on_now`) | 100 ms, only when the list is over two seconds old | The click's outcome is the return value |
| `no-call-disconnect` | the same | A timer that asks once, and a wrong answer ends the call |
| Opening a message menu | 150 ms | No late answer has been seen to reach an open menu |
| Member list rows | 50 ms, then not again for a second | `Window::refresh` does not rebuild them, so a late answer shows only at the next hover |

The last two are renders. The member row waits on the worker's own hurried question, not on `ask_now`.

## Plugin switches in hooks (`hooks/plugin_switches.rs`)

A hook that acts only while a plugin is on (a plugin with no wire hooks, such as Always Trust)
asks `plugin_switches::is_on(id)`, `is_switched_on(id, key)` for a `bool` setting or
`text_setting(id, key)`. They answer at once from the plugin list's feed, which the settings page draws
from too: a plugin counts when it is on and not faulted, and a setting only while it is `shown`, so one
hidden by its parent's switch is off (or no text). Before the first answer every plugin counts as off; each
hook primes the feed at install (`refresh_in_background`), which runs before Phoenix's `main`. Where the
answer decides what a click does, `is_on_now` and `is_switched_on_now` refresh a list older than two seconds
first, so the first click after a plugin is turned on elsewhere already sees it. Never call those from a render.

## Trusting every link (`hooks/link_trust.rs`)

Phoenix's masked-link handling (`ops-chat/src/masked_links.rs`, web's `getOnClick`) opens a
link directly when `is_trusted_domain(store, url, len) -> bool` says its host is in the user's
trusted list (the `libdiscord.masked_link.trusted` setting), and otherwise returns the variant
that shows the warning. `link-trust` finds that check from the key: the key string, the
setting descriptor word pointing at it, the list getter whose `lea rsi, [descriptor]` sits
within its first 0x20 bytes, then the one function near it with the prologue
`41 56 53 48 83 ec ? 48 89 d3 49 89 f6 48 89 fe 48 8d 7c 24 ? e8` whose call goes to that
getter (one match in the whole 2.0.101321 binary, `0x14b8ce7e`). The sibling `0x14b8cc68` checks
non-web schemes against another list and is left alone. The check is pure (it reads the list,
looks the host up and drops both), so while Always Trust and its `domain` setting are on the
detour returns `true` without calling it; otherwise it calls the original. The RPC link handler
asks the same check. A masked link clicked in a message does not (seen live, December 2026: the
**Leaving Discord** dialog showed with the plugin on and the detour was never called); that path
is `masked-link-alert` below.

## The masked link dialog (`hooks/masked_link_alert.rs`)

A masked link clicked in chat decides on the dialog before anything vibecord could answer: the
click queues a chat pane handler (`0xf8f86d2` in 2.0.101321, through two deferred closures), and
that handler defers one more closure (`0xf4bb11a` boxes it, 0xA0 bytes, vtable `0x182abb38`)
whose `call_once` (`0xf7a36fc`, `(closure, &mut App)`) calls the dialog's builder through a GOT
slot (`0x111c9296` → `0x111c8c5c`, which boxes the overlay closure whose `call_once`,
`0x110c1337`, `lea`s `MASKED_LINK_ALERT_V2_WARNING_WEBSITE`; the window root then draws it each
frame through `0x1106c971`). The closure holds the link twice as `String`s (`{capacity, ptr,
len}` at +0x38 and +0x50, both `https://example.org/` for `[docs](https://example.org)`) and a
boxed callback, all handed to the builder. `masked-link-alert` finds that `call_once` by its bytes
(unique), verified by following its slot call and the first direct call to the builder, which
must `lea` a vtable whose `call_once` lies within 0x800 bytes before a `lea` of the warning key;
the link's offset is its first `movups xmm, [rdi+D]`. While Always Trust and `domain` are on, the
detour calls Phoenix's link opener (`open_url(out, &App, url, len)`, the address `page-links`
located, since its patch hides the opener's prologue from a later scan) with that link and returns
without building the dialog, leaking the closure's fields and the opener's 4 KiB result, which
holds the spawned task. Otherwise it calls the original. Seen live (December 2026, test server):
with the plugin and `domain` on, a masked link went straight to the opener (a vibecord page link,
so `page-links` refused it rather than a browser opening) with no dialog; with `domain` off the
**Leaving Discord** dialog showed.

## Skipping the pin prompt (`hooks/pin_prompt.rs`)

**Pin Message** and **Unpin Message** run the dialog handler
`dialog(window, &message, state, &extra, cx)` (2.0.101652: `0xf97be13`; 2.0.101321:
`0xf8f87fd`), which moves its arguments into a `PinMessageDialog` and opens it as
`chat-pin-message`; confirming pins or unpins. A shift-click instead reaches
`pin(window, &message, skip_confirm, &extra, cx)` (`0xf97d5ab`; `0xf8fa7fc`) with
`skip_confirm` set, which toggles the pin at once (`PUT` or
`DELETE channels/<c>/messages/pins/<m>`) and consumes the message and `extra` the same way.
`pin-prompt` finds both from their panic locations, `chat/dialogs/pin_message.rs` and
`chat/dialogs/pin_message_shared.rs` (`MainImage::locations_naming`): the last `push rbx;
sub rsp, imm32` before a location `lea`, walked back over the pushes before it (2.0.101652 added
`push rbp` to the dialog's), and taken only when the code up to its first call copies `rdi`,
`rsi`, `rcx` and `r8` away and `rdx` whole for the dialog's `state` or `edx` for the shared
one's bool. The second `pin_message.rs` location sits in another function that has no such
entry. `state` is an `Rc`: the handler spills it (`mov [rsp+D], rdx`) and drops it on its unwind
path, which 2.0.101321 did with `lea rdi, [rsp+D]; call drop` and 2.0.101652 inlines as
`mov rax, [rsp+D]; dec qword [rax]; jne; mov rdi, rsp; call [drop_slow]`; both shapes are read
(`StateDrop::Whole`, `StateDrop::CountThenSlow`, a `lock dec` meaning an `Arc`). While Bypass
Pin Prompt is on the detour drops `state` the way the handler would and calls `pin` with
`skip_confirm` true; otherwise it calls the handler. The inlined drop on 2.0.101652 is not yet
seen live (`docs/VERIFICATION.md`). Seen live (December 2026):
unpin and pin went out with no dialog with the plugin on, and the dialog showed with it off.

## Trusting every download (`hooks/download_trust.rs`)

Phoenix decides whether a link gets `link_warnings::SuspiciousDownloadDialog` in one function of
`markup/src/suspicious_download.rs`, `(out, url, len) -> out`: it parses the URL, lets GitHub's
`/releases/download/`, `/archive/refs/`, `/raw/` and `/user-attachments/` paths through, and
checks the file's extension against its list (`7z`, `rar`, `cab`, `iso`, `lnk`, `scr`, `hta` and
more). Every path that finds nothing writes `usize::MAX` into the first word of `out`
(`mov qword ptr [rbx], -1`); a flagged link gets the extension there instead. `download-trust` finds it from its one panic `Location`, the data word pair `{ptr, len}` whose
string ends with `crates/markup/src/suspicious_download.rs`, taking the function holding the `lea`
from `.eh_frame_hdr` (or falling back to the prologue pattern when no unwind table is present) only
when the function copies `rdi` into a callee-saved register before its first call, writes `-1`
(`u64::MAX`) to `[kept_rdi]` and returns that register in `rax` (`0x16c826a0` in 2.0.101321,
`0x1b790280` in 2.0.102276, which drops `push rbp` and passes `(rsi, rdx)` straight to the URL
parser). While Always Trust and its `file` setting are on, the detour writes `usize::MAX`
itself and returns `out` without calling the check; otherwise it calls the original. Seen live
(December 2026): `https://example.org/setup.exe` in a message opened at once with the plugin and
`file` on, and showed **Potential Dangerous Download** with `file` off.

## The taskbar badge (`hooks/system_badge.rs`)

Phoenix publishes its unread badge as a `com.canonical.Unity.LauncherEntry` `Update` signal
with `count` and `count-visible` (`count != 0`). The function building it, the one code
referencing `count-visible` (`0x1207d958` in 2.0.101652), first sums the unread state into a
badge with `sum(units: Vec<(kind, count)>) -> (kind, count)` in `eax:edx` (kind 0 none, 1 a
dot, 2 a count; `0x11ce4c86`, called through a GOT slot from that one site, `0x1207da23`),
which consumes the `Vec`, then drops the dot unless the user's notification setting asks for
it. 2.0.101321 made that a separate decision `(kind, count, &App)`; 2.0.101652 inlines it
(`test bl, bl; cmovne r13d, ebp; cmp ebp, 1; cmovne r13d, ebp`). `system-badge` redirects the
sum's call (`redirect_call`): the slot call within 0x800 bytes before the `lea` of
`count-visible` whose callee ends in `mov eax, 2; cmove eax, r32; … mov edx, r32` and whose
caller copies `eax` within four instructions and compares that copy with 1. The detour always
calls the sum, since it frees the `Vec`, and while No System Badge is on returns `(0, 0)` in
place of its answer (a `#[repr(C)]` pair of `u64` in `rax:rdx`). The caller compares the result
with the badge it sent last and sends only a change. The redirected call on 2.0.101652 is not
yet seen live (`docs/VERIFICATION.md`); what follows was seen with the decision hook. Seen live: with the plugin off Phoenix
sent `count 76`; after turning it on, an update went out with `count 0`, `count-visible false`
(the first one still carried the count, before the switch cache refreshed when it went stale).
The tray icon carries no badge of its own: Phoenix's `StatusNotifierItem` (`Title` "Discord", no
icon names, no overlay or attention pixmap) is a fixed 24×24 `IconPixmap` of the plain logo,
read unchanged over D-Bus with unread DMs and the plugin off.

## The loading screen's line (`hooks/loading_quotes.rs`)

The connecting screen (the function referencing `connecting-text` and `LOADING_DID_YOU_KNOW`)
draws its line with `loading_line(out, index) -> out` (`0x119e451c` in 2.0.101652), where
`index` (0..=0x39 in 2.0.101321 and 2.0.101652) was chosen once when the screen's state was
made. Each arm of its jump table passes a `LOADING_LINE_n`, `ACCESSIBILITY_LOADING_TIP_n` or
`LOADING_KEYBIND_TIP_n` key, hash and default to the plain translate; plain arms jump to a tail
that translates into a scratch, writes 0 to `out[0]` and copies the 24-byte text to
`out[1..4]`. `loading-quotes` finds the function from the `lea` of `LOADING_LINE_1`: the last
`cmp rsi, imm8; ja` before it (the `imm8` is the last index), preceded by `mov r, rdi` (the
`out` register), `sub rsp, imm` and the pushes, walked back to the first (2.0.101652 dropped
`push rbp`). The translate is the first slot call reached from that `lea` following the arm's
`jmp`s (`decode_following`), taken when the instructions after it store to `out+0x8` and
`out+0x18`. Phoenix calls the line on every frame of the screen, so the detour's pick is
a function of `index` and a seed taken once per launch: `(index + seed) % (quotes + Discord's
lines)`, a quote below the quote count and Phoenix's own line above it. A quote is translated
under `VIBECORD_LOADING_QUOTE_<hash>` with the quote as its default and written the way the tail
writes. Phoenix draws this screen only before it has a UI to show: with its local cache it
starts on the cached UI, and a gateway held back 25 seconds at the proxy still never called the
line.

## Middle-click paste (`hooks/primary_paste.rs`)

`mana-gpui`'s `rich_text` editor pastes the primary selection by dispatching its
`rich_text::PastePrimary` action from the middle button's release (the action's own
documentation string says so, after Blink's `HandlePasteGlobalSelection`). The release handler,
`(editor, pressed, window, cx)` returning nothing, checks its state and calls the editor's action
dispatch with `PastePrimary`'s `Action` vtable; it is the only code that boxes that action
(`0x1329b390` in 2.0.101321). `primary-paste` finds it from the action's name: the 13-byte name
function (`lea rax, [name]; mov edx, len; ret`), the vtable slot holding it, the `lea rdx,
[vtable]` within 0x40 bytes before that slot followed by `mov esi, 1; mov rdi, r15; mov rcx,
r14; mov r8, rbx; call`, and the prologue before it. While No Middle Click Paste is on the
detour returns without calling it. Seen live in the settings search: with the plugin off a
middle click pasted the selection, with it on nothing, and off again it pasted.

## Solo-call timeout (`hooks/no_call_disconnect.rs`)

Phoenix leaves a call it is alone in after a timeout (`discord-desktop-voice`'s `call_idle`,
whose disconnect carries the reason `BOT_CALL_IDLE_DISCONNECT_2`). Before it disconnects, the
expired timer asks a decision `(context, channel filter, channel) -> (present, channel)`, a
pair in `rax:rdx`, whether the call is still the idle one. `no-call-disconnect` finds the
`call` to it in the 0x200 bytes before each `lea` of the reason (`mov rdi, rsp; xor esi, esi;
call; cmp rax, 1; jne`), and takes the site only when the callee has the decision's prologue
and exactly one such site exists. While No Call Disconnect is on the detour answers `(0, 0)`, so
the timer takes Phoenix's own cleanup branch and the call stays; otherwise it calls the
original. Checked under the debugger on 2.0.101321 (both branches); a real solo call past the
timeout is still to be seen (`docs/VERIFICATION.md`).

## The GIF picker's favourites (`hooks/gif_favourites.rs`)

Phoenix's GIF picker (`discord_desktop_expressions::chat::gif_picker::GifPicker`, a 0x490-byte
view) keeps its page in a byte, `view` (`0x48e` in 2.0.101321: 0 the front page of tiles, 1 a
search, 2 a category, 3 Trending, 4 Favorites), and next to it `result` (`0x48f`), the result
type its analytics report, which `GifPicker::new` (`0xcea09e7`) starts at `0xff` and every tile
choice sets (Trending 0, Favorites 1, a category 2); **Back** (`0xceb1e63`) puts `view` back to
0 and leaves `result`. The front page's tiles are a `Vec` of 0x38-byte tiles read through
`tiles(picker) -> (ptr, len)` (`0xce9d508`, empty until the front page has loaded, from cache or
the fetch); a tile's kind byte (`0x31`) is 0 Favorites, 1 Trending and 2 a category, and the
front-page builder (`0x15753490`) puts Favorites first and Trending second. A click on a tile
runs `select_tile(picker, index, window, cx)` (`0xcea2213`): it clones the tile and, for
Favorites, sets `view` 4, clears the favourite category, resets the scroll, sets `result` 1,
loads the favourites and notifies. The picker renders with `render(out, picker, window, cx)`
(`0xcea3ef7`), whose `cx` has the same shape as the one `select_tile` takes (`&mut App` first).

`gif-picker-favourites` hooks the render and, while Better GIF Picker is on, calls
`select_tile` on the Favorites tile before Phoenix draws a picker nobody has moved yet
(`view` 0 and `result` `0xff`) once its tiles have loaded, so it opens straight on the
favourites; **Back** then shows the tiles as usual, since `result` no longer reads `0xff`. The
plugin switch is read with `plugin_switches::is_on`, since the render runs every
frame. Every part is found by decoding with `iced-x86` from string anchors and the picker's own
stores, since 2.0.101652 changed every byte pattern the first version used (a near `jne` in the
title, the tiles getter inlined, the `push 3; pop rsi` of the button closure below):

- **Tile kind**: the title function holds the `lea` of `GIF_PICKER_RESULT_TYPE_TRENDING_GIFS`;
  within 0x40 bytes before it (decoded from every starting byte) sits the kind switch
  `movzx r, byte [base+K]; test r, r; je; cmp r, 1`, whose `je` arm holds the `lea` of
  `CATEGORY_FAVORITE` within 0x40 bytes. `K` is the kind (0x31 in both builds).
- **Render and `view`**: the last stack-probing prologue (`push rbp … sub rsp, 0x1000; mov
  qword [rsp], 0; sub rsp`) within 0x4000 bytes before the one `lea` of `gif-front-list`
  (`0xcdd539a` in 2.0.101652, 0x1e20 bytes before it); `view` is the first `cmp byte
  [picker+D], 0` in its first 0x100 bytes, `picker` being `rsi` or a register it was copied to.
  In 2.0.101652 the render first tests `[picker+0x480]` and tail-calls the refreshed picker when
  it is set; the hook runs before that choice either way.
- **`select_tile`** (`0xcdbab33`): the one `mov byte [r+view], 4` in the binary (a scan for
  `c6 ? <view> 04`, a REX byte before it allowed) whose function, the last `push r15; push r14;
  push r13; push r12; push rbx; sub rsp` within 0x400 bytes before (a `push rbp` before it
  included), pushes as many registers as it pops before its first `ret`, and decodes in step up
  to the store, where a kind switch on a stack byte (`[rsp+0x41]`, the cloned tile) has the
  store as its `je` arm. `result` is the first `mov byte [picker+D], 1` within 0x80 bytes after
  the store.
- **Tiles**: 2.0.101652 inlined `tiles(picker)` into `select_tile` (`mov rax, [rdi+0xB0]; mov
  rcx, [rdi+0xC8]; …; cmp rax, 1; jne; mov rdx, [picker+0xC0]; imul rsi, index, 0x38; add rsi,
  rdx; cmp rcx, index`), so the detour reads the list itself at the offsets that code gives: the
  field compared with an immediate is the tag and the immediate the "loaded" value, the field
  added to the `imul` product the pointer, the field compared with the index the length, and the
  `imul` immediate the tile size. Fewer than 256 tiles and a non-null pointer are required.

Seen live on 2.0.101321 (December 2026, test server): right after a relaunch and again with the
front page cached, the picker opened on Favorites; **Back** showed the tiles and stayed,
Trending and **Back** worked, and with the plugin off it opened on the tiles. On 2.0.101652 the
hook installs in the live client, but its direct read of the tile list is not yet seen: the
picker opened empty because Discord refused the front page's `GET gifs/trending` that day
(`surface.md`, `docs/VERIFICATION.md`). In 2.0.101652 the trending and category arms store `view` and
`result` together as one word (`mov word [picker+view], 3` and `0x202`); `GifPicker::new` stores
`0xff00` (`0xcd52822`).

`select_tile` copies the tile out of the loaded list first and does nothing without one, so the
picker cannot reach Favorites while the front page is missing. The list is what the front-page
builder (`0x17f983d0` in 2.0.101989) makes of `GET gifs/trending`: Favorites always, Trending only
when `gifs` has an entry, then the categories. Better GIF Picker therefore turns a refused front
page into an empty one on the wire (`builtin-plugins.md`). In 2.0.101989 `select_tile` is `0xd177781`, the render `0xd181be1`, the list's tag, pointer and
length at `0xd0`, `0xe0` and `0xe8`, `view` at `0x4d7` and `result` at `0x4d8`.

### The newer picker (`hooks/gif_host_favourites.rs`)

2.0.101966 and later hold a second GIF picker beside the one above, and on 2.0.101989 the GIF button
opens only the second: `gif-picker-favourites` installs and its target never runs. An `on` in
`vibecord hooks` says a target was found, not that Phoenix still calls it. Both hooks stay, since
both pickers are in every build so far. Addresses here are 2.0.101989's.

The view's `render(picker, cx) -> element` (`0x10fdf123`) copies the picker out for the body
(`0x10fbf96f`, the holder of `gif-picker-front-loader`). Everything the user does goes through one
`handle(picker, &event, cx)` (`0x10fdf754`), which switches on the event's tag byte: 1 is **Back**, 2 opens
the tile whose index is the word at `+8`. The page is an `Option`-like byte (`0x480`): `0xff` the front
page, 0 Trending, 1 Favorites, 4 a search. The tiles are a shared `Vec` (pointer at `0x410`, its
items at `+0x18` and length at `+0x20`) of the same 0x38-byte tiles as before.

`gif-picker-favourites-2` hooks the render and sends the Favorites tile's event through `handle`
before Phoenix draws a picker it has not settled yet. This picker has no `result` byte telling a
new one from one gone **Back**, so the hook remembers the entity id in `cx` (`+8`): each open, and each
return to the GIF tab, makes a new entity. On the first open after a launch the tiles come about
0.4 s before the favourites, and `handle` focuses the search box only when there are favourites
(`picker+0x3c0`, count at `+0x28`); the hook sends the event once more when they arrive, if the picker
is still on that page, or typing would go nowhere.

- **Render**: the one function calling the body through its GOT slot.
- **`handle`**: the one function holding `gif-results-stop` whose first jump table (allowing a
  spill between `add` and `jmp`) has exactly one arm reading an event index (`imul i, size; add
  [list+items]; cmp i, [list+len]`). Before 2.0.102276 the event is copied to the stack and
  dispatched on its tag byte; in 2.0.102276 it is read directly from `[rsi]` with bit-63 niche
  encoding (`mov r, [rsi]; btc copy, 63; test r, r; mov idx, niche; cmovs idx, copy`), so
  `OpenTileEvent::at` sets bit 63 on the tag word (`(1 << 63) | tag`) and `open_tile` reads the
  index from `[rsi+8]`. That arm gives the tag, its encoding, the index's place in the event and
  the tile list.
- **Page**: the byte stored right after the cloned tile's kind switch; one arm's callee must store
  `0xff` there. The favourites count is the list the switch's Favorites arm tests for 0.
- **Entity**: the two halves every `notify` loads (`mov rdi,[cx]; mov esi,[cx+8]; mov edx,[cx+0xc]`),
  whether `cx` (`rdx`) stays in a register or is reloaded from a stack slot it was spilled to before
  the first call. The render must read both the page and the entity from its own arguments.

Seen live on 2.0.101989 (December 2026, test server): right after a relaunch, on reopening and on
coming back from the Stickers tab it opened on Favorites with the search box focused; **Back** and
Trending worked; with the plugin off it opened on the tiles; with the front page refused
(simulated in the plugin) it opened on Favorites and **Back** showed that tile alone. On 2.0.102020
the hook resolves offline.

## Keeping the GIF picker open (`hooks/gif_keep_open.rs`)

A GIF picked in chat cannot be sent with the picker left open: the picker's pick (`0xce9f14e` in
2.0.101321; its target at `+0x270` is `0x8000000000000000` in chat) defers the send, which
reaches the chat pane's `send(pane, …, flag, window, &Context)` (`0xf84494f`, seven arguments,
the `Context` on the stack; its only caller is the deferred `ChatPaneView` update `0xce49d72`,
whose window is the pointer the window update `0xce37d9a` stored in the closure). That calls
the pane's handler table (`0xf5903f4` returns a copy of the static table `0x182cdd68`; entry
`+0xa8` is the send, `0xfa35d5a` → `0xf924823`), which takes the expression picker's state out
of the pane (`pane+0x888`, 2 = `None`): taking it is the close, and the state carries the
callback that sends the GIF, so the picker can only be opened again afterwards. Skipping the
deferral left the picker open and sent nothing (seen).

The GIF button's click (`Rc<dyn Fn>` vtable `0x180b4328` → `0xcde0165` → `0xce60c15`) updates
the `ChatPaneView` through a weak handle with a closure (`0xce5faa5`) that computes the click's
point and tail-calls `open(pane, tab, window, window, &Context, x, y)` (`0xf844bf1`, the point
in `xmm0`/`xmm1`, tab 3 the GIFs; the emoji and sticker buttons have closures of the same shape
with other tabs). `open` passes everything to handler entry `+0` (`0xf926784` →
`0xf925598`), which opens the picker on that tab.

`gif-picker-anchor` hooks `open` and keeps the point of the last open on the GIF tab.
`gif-picker-keep-open` hooks `send`, found by its prologue (unique), and after the original
returns, while Better GIF Picker's `keep_open` is on and a point was kept, calls `open` with the
GIF tab, the window it got and its `Context`. `open` is where the GIF button's closure jumps:
every `mov rdi, [rdi+8]; call [slot]` (the weak upgrade, about 280 sites in 2.0.101652) is
decoded on to its tail `jmp [slot]`, with no other branch between, and the closures that set
`esi` to 3 there (`mov esi, 3` in 2.0.101652 at `0xcd615f4`, `push 3; pop rsi` in 2.0.101321)
must all jump through one slot, which holds `open` (`0xf8cc6bb`; the sticker closure right after
it sets 2). `open` must save `xmm0` and `xmm1` before its first call, and that call and the first
call in `send` (`0xf8cc48b`) must go through the same GOT slot, the handler lookup. The keep-open hook requires
the anchor. A reopened picker starts fresh, on Favorites with the plugin on
(`gif-picker-favourites`), so a search or category is not kept. Seen live (December 2026, test
server): a favourite GIF sent from the picker landed and the picker was open again on Favorites;
Escape went back to the tiles and closed it as usual.

## The voice panel's status (`hooks/call_timer.rs`)

The voice panel's status line ("Voice Connected" over the channel name) is the text of
`status_text(out: *mut String, status: u8, cx) -> out` (`0x12404b10` in 2.0.101321), called
through its GOT slot by the panel's status row (`rtc-status-roll`, `rtc-ping-chip`) among
others. It reads the status's key from a table of `&'static str` pointers (index 0
`DESKTOP_NO_VOICE_ENGINE`, 1 `CONNECTION_STATUS_VOICE_CONNECTED`, 2 `…_VIDEO_CONNECTED`, then
connecting, authenticating, RTC states, no route, disconnected) and its length from a byte
table, hashes the key, looks it up in the locale catalog with `lookup(catalog + 0x10, key, len,
hash_low, hash_high) -> (ptr, len)` and copies the text into a `String` of Phoenix's allocator.
Phoenix's global allocator is its own (`__rust_alloc` calls into a `.bss` allocator, not libc
`malloc`), so no hook may free or hand Phoenix a `String` it did not allocate. `call-timer`
therefore redirects only that lookup call (`InlineHook::redirect_call`): it is found from the
key table, the data words holding the address of `CONNECTION_STATUS_VOICE_CONNECTED`, a `lea`
of the table's start (up to 16 entries back) followed by `mov r15, [rcx+rax*8]`, the catalog
call, the hash call and the argument moves, with the lookup's `call [slot]` 0x3a bytes after
the `lea`. The detour calls the real lookup and, for the two connected keys while the plugin
answers with a call, returns its own `<text> · <elapsed>` from a thread-local buffer, which the
caller copies at once. When the call started comes from the plugin over the control socket
(`query`), as a feed that is fresh for a second.

`call-timer-redraw` hooks the status row and uses its native recompute path while a call timer
is active. The row is `row(out, model, voice, context, flags: u32, kind: u32, &status, id, id_len,
window, app) -> out` (eleven arguments, five on the stack; `0xe73edcf` in 2.0.101652): it reads
the status's tag at `+0x20` and recomputes the text when it is 2, so the detour passes a status
of its own with tag 2. It is found from the `lea` of `rtc-ping-chip`: the last stack-probing
prologue (`push rbp … push rbx; sub rsp, 0x1000; mov qword [rsp], 0`) within 0x2000 bytes before
it, taken only when, decoded, the frame size from its pushes and `sub rsp`s puts the first stack
argument where a `mov r, [rsp+D]` loads the register whose byte at `+0x20` is loaded and compared
with 2, and a later call gets the fourth stack argument (the window) in `rsi` and the fifth (the
app) in another argument register, with `rsp` unmoved in between. 2.0.101321 had a 0x2a8-byte
frame and passed the app in `r8`; 2.0.101652 has 0x298 and passes it in `rcx`. The lookup decorates that fresh text during the row render, so timed text does not
enter Phoenix's status cache. The row queues one GPUI next-frame callback on the supplied
window. Its layout, vector growth, allocator, frame scheduling and wake functions come from
the instruction sequence in GPUI's animation-frame queue builder (`hooks/frames.rs`, shared
with the chat refresh above; a callback is a `FrameCallback<T>` vtable with the value it is
called with, and queueing again while one with the same vtable waits only replaces its value). The callback gets the live
window from GPUI, compares the current call and displayed unit to the row's last draw, and uses
`Window::refresh` when they change. While the plugin is on and the call is not known yet (the
row drew before the plugin's answer) it refreshes once a second (`Tick::Awaiting`), so the timer
appears by itself; it stops when the plugin is off or when a refresh no longer renders the row.
So a timer missing from a drawn row means the plugin holds no call. In 2.0.101652 `status_text` is `0x14d9c920`.

## The Read All button (`hooks/read_all_button.rs`)

The guild rail draws each top item with `rail_item(out, model, index, …, window, cx)` (eight
arguments, the last two on the stack; `0xc5065d6` in 2.0.101652, `0xc6cd0fc` in 2.0.101321),
found as the last `push rbp; push r15 … push rbx; sub rsp, imm32` within 0x2000 bytes before the
`lea` of `home-face`, taken only when decoding from it lands on that `lea` (2.0.101652 dropped the
stack probe the earlier prologue pattern required). Its item list is read from its bounds check,
decoded: `cmp rdx, [model+len]; jae`, then the first `mov r, [model+ptr]` and the `shl` giving
the item size (`0x360`, `0x358`, 16 bytes in 2.0.101652; an item's first `u32` is its kind, and
Home is kind 0, the jump table's first arm leading to `home-face`). The tile is built the way the
rail builds **Download Apps**, decoded around the `lea` of `DOWNLOAD_APPS` (`0xc51f292`, called
from `rail_item` with `(out, model, index, &kind, window, cx)`):

- The tile builder is the first direct call after the `lea` with three `push`es right before it
  (`0xc4f2c2d`): `(out, &state, id, len, id, len, icon, &label, cx)`. The label struct is nine
  words (label, id, id length, id, id length, icon, `cx`). The state is four words the builder's
  caller fills before the `lea`, read by following the registers and stack stores from its
  prologue (`Frame` in the hook): in 2.0.101652 `[&selected, window, model+0x4D0, &model]`
  (`StateWord::Unselected`, `Window`, `ModelField`, `ModelSlot`; the byte at `+0x4D0` is an
  `Option` with `0xFF` for none, and `selected` is read only for `rail-discover`); in 2.0.101321 it
  was `[&false, &false, window, model]`. A word of another shape leaves the hook `NotFound`.
- Its interactivity is the first slot call after it given the tile in `rdi` (`0x11ab3bc8`), whose
  result is copied to a register; the click handler `Vec` is the inline push through that
  register (`asm::inline_push`: `mov r, [base+len]; cmp r, [base+cap]; jne; rdi = base+vec;
  call [grow_one]`, the items load and the `shl` after it; `grow_one`'s `mov r8d, <size>` must equal
  the stride). In 2.0.101652 it sits at `+0x2E8` with 16-byte `{RcBox, vtable}` items and
  `grow_one` `0xa708780`; 2.0.101321 called a push function instead.
- `into_any(out, &tile)` is the first slot call into the image at the target of the first `jmp`
  after the push (`0x1334186b`, after a 0xF0-byte copy of the tile).
- **Canary 2.0.102276 (`DownloadPath::Handler`)**: Phoenix moved the click handler into the tile
  builder itself (`0xd0f9468`, two pushes before the direct call: `cx` and a click vtable): `(out,
  &state, kind, icon, &label_bundle, handler_data, handler_vtable, cx)` with a 3-word state
  `[&unselected, window, model]`, followed directly by `into_any` (`0x165786e3`). The detour passes
  `ClickVtable::zero_sized(clicked)` with a non-null static data pointer (Phoenix's `Box<dyn Fn>`
  drop calls `keep` and skips `dealloc` when `size == 0`) and resolves the tile's static element id
  through the builder's first direct call (`0xd103ee8`) so `rail_focus::ensure` keeps its focus
  handle present.

While Read All is on, the detour draws Home into a scratch buffer, builds the tile
(`VIBECORD_RAIL_READ_ALL`, id `rail-vibecord-read-all`, `DoubleCheckmark` 163) with the state
built from those words (a `&false`, the window, the model's field, a slot on its stack holding
the model), pushes a leaked `RcBox` with a static vtable into the handler `Vec` (calling
`grow_one` when it is full), and writes a column of Home and a row holding the tile. The row gets
`p_3` and then 0.5 rem above and nothing on its other sides, written at the padding fields `p_3`
itself stores to (`PaddingFields` in `flex_style.rs`: the style pointer at `[[div+8]+0x410]`,
`{top, right}` at the lower of its two 16-byte stores, 0x198, then `{bottom, left}`; a length is
`{tag u32, f32}`, so zero pixels is a zero word). No setter of the `flex_col` shape writes one
side (the 15 in 2.0.101321 are flags, `w_full`, `size_full`, `p_3`, `border_1` and two
zero-length stores), and a full `p_3` pushed the tile right of Home. The click
fires `act read-all read_all`. Home is a cached
view, so turning Read All on shows the button only after the rail is rebuilt (a relaunch).
Seen live on 2.0.101321: the tile under Home, aligned with it, with the gap the rail leaves
between its items. Seen live on 2.0.101652 (December 2026): the tile under Home, its hover
showing the **Read All** tooltip; the click is not pressed in checks, since it marks the whole
account read (`docs/VERIFICATION.md`).

**The tile's focus handle** (`hooks/rail_focus.rs`). The tile builder's focus wrapper looks its
id up in the rail model's `HashMap<ElementId, FocusHandle>` (hashbrown, at `model+0x7F8` in
2.0.101652) with `lookup(out, model, &key, &App)` (`0xc50e1af`), and when the id is missing makes
a throwaway handle and logs `WARN discord_desktop_guild_rail::rail: rail item drawn without a
focus handle`, which vibecord's tile did on every rail draw (about 37 a minute; none in a launch
without vibecord). Phoenix's own tiles get theirs in the rail rebuild (`0xc50e588`): for each
item, `contains(map, &key)` (a GOT slot loaded into `r15` and called through it), then
`FocusHandle::new(out, &mut App, &Location)` (`0x150dd470`) with a `Location` of the rail's own
file, then `insert(out, map, &key, &handle)` (the old value comes back in `out`, tag 2 at
`+0x18` for none). `rail_focus::resolve` finds all of it from the warning's `lea`s: the first
sits in the lookup, whose code after its six-push prologue gives the item count's offset (`cmp
qword [rsi+D], 0`), the hasher's (`lea rdi, [rsi+H]`) and the map's (the first load through a
copy of `rsi` after the hash call), checked `map < items < hasher`; the last is followed by the
fallback, whose first slot call with a `lea rdx, [Location]` since the previous call is the
handle maker. Among the maker's call sites whose `Location` names the same file (the `Location`'s
first word, the file's `&str`, equal; its own site excluded), the rebuild is the one where,
following which registers and stack slots hold `base + map` (a push, pop or `rsp` write resets
what is followed), a call with the map in `rdi` precedes the maker and one with it in `rsi`
follows; the first callee must open with `cmp qword [rdi+items], 0` and the second copy `rsi`
to a callee-saved register and take `lea r, [rsi+hasher]` before its first call. Exactly one
site must agree. Before each draw of the tile, `ensure` asks `contains` for the tile's id (an
`ElementId::Name` of static text, `{2, 0x18, ptr, len, 0, 0}`) and, when it is missing, makes a
handle with the rail's `Location` and inserts it, so a handle a rebuild dropped is made again
at the next draw. Seen live on 2.0.101652 (December 2026): no warning in a session of
several minutes with the rail hovered, against about 37 a minute before, and the tile's hover
and tooltip as before. Without the parts the tile draws as it did, with the warnings.

## The open DM's rail bubble (`hooks/open_dm_bubble.rs`)

The rail (`discord_desktop_guild_rail`) keeps its unread DM bubbles in the `RailModel` as a `Vec`
of 16-byte entries `{channel u64, count u32, shown u8, state u8}` (item kind 4 in the rail's item
list indexes it). Its rebuild (`0xc50e588` in 2.0.101652) turns the `RailUnreadDms` selector's
rows into that list, keeps an entry that left the list for its shrink animation, and asks one
check for each: borrow the store, look the channel up in a set of it, release the store, and
drop the channel, animation and all, when the lookup answers `false`. 2.0.101321 made that check
a function, `filter(&store, channel) -> bool` (`0xc6be5fe`, the set at `+0x3c60`); 2.0.101652
inlines it, spilling the channel to `[rsp+0x1F0]` and calling the set's `contains(set, &channel)
-> bool` through a GOT slot (`0xc511729`, `rdi` the store plus `0x36A0`, a thunk adding `0x18`).
The check takes no notice of the open channel, so a message in the DM being read put its bubble in
the rail until Phoenix's ack cleared it again. `rail-dm-bubble` redirects that lookup's call
(`redirect_call`), found from the panic `Location` of `discord-desktop-guild-rail/src/rail/dms.rs`
the rebuild passes to its insert: in the 0x100 bytes before that `lea`, the slot call with an
`add rdi, …` and a `lea rsi, [rsp+D]` among the four instructions before it, an earlier
`mov [rsp+D], r64` storing the channel, its result copied at once (`mov r32, eax`) and that
copy's low byte tested by a `test; je` jumping past the `lea` (the insert). The original is the
slot's target, read at locate. While Fix Discord's `hide_open_dm_bubble` is on, the detour
answers `false` for the private channel open; otherwise it calls the original. The detour now
reads the channel through a pointer (it took it by value from the 2.0.101321 filter); that is
not yet seen live.

The open channel comes from `discord_desktop_shared::open_place::PlaceModel`. Every place change
goes through one apply function, `(model, &place, cx)` (`0x12ebdcf2` in 2.0.101652), which hands
the 32-byte place to its setter for the requested and the shown place. The place is an enum on its
first word: 2 to 4 have no guild, 5 is a guild (+8) and 6 a guild channel (+8, +16), 7 Favorites,
0 and 1 a guild page with an optional guild; opening a private channel writes `{4, channel}`.
`open-place` finds the apply among the direct calls within 0x200 bytes after each `lea` of a
`Location` of `discord-desktop-shared/src/open_place.rs` (the `open_*` functions; eight call it
in 2.0.101652): the target called after the most of those `lea`s, at least three and more than
any other, whose code before its first call copies `rdi`, `rsi` and `rdx` into callee-saved
registers and loads the place's tag from `[rsi]`. 2.0.101321's apply had `sub rsp, imm32` and
`mov ecx, [rsi]; add ecx, -3`; 2.0.101652's has `sub rsp, 0x68` and `mov rsi, [rsi]; …; sub rax,
2`. The detour keeps the first field of a place without a guild as the open private channel (0
for any other place) and calls the original. `rail-dm-bubble` requires
`open-place`.

## The Home button's count (`hooks/home_badge.rs`)

The number on the rail's Home button is `libdiscord_api::selectors::badges::HomeBadge`
(`crates/api/src/selectors/badges.rs`), a memoised selector whose compute (`0x1245d440` in
2.0.101321, `(cx, _, store) -> u32`, called through a GOT slot) adds two counts with
saturation: a Nitro offer count (`billing.rs`, `nitro_subscriber_home.rs`) and the pending
count, itself the sum of two friend request counts and the message request count (the same
function the DM list's **Message Requests** row and `message_request_analytics.rs` call). Unread
DMs are not in it; they are the rail's own bubbles. So a Home count that reading never clears
is pending requests or offers. `home-badge` takes the one `lea` of a `Location` naming
`badges.rs` that is followed at once by the sum (`mov rdi, rbx; call [slot]; add eax, ebp;
mov ecx, -1; cmovb eax, ecx`) and walks back at most 0x80 bytes to the prologue (`push rbp;
push r14; push rbx; sub rsp, imm8; mov r14, rdx; mov rbx, rdi`). The selector's other
`badges.rs` reference (its dependency list) is a `mov`, not a `lea`. While Fix Discord's
`hide_pending_count` is on, the detour answers 0 without calling the original; otherwise it
calls it. The selector caches its answer until a store it depends on changes, so a switch
flipped mid-session shows at the next friend request, message request or relaunch. Seen
installing under the gdb harness on 2.0.101321 (all 39 hooks), and on 2.0.101652 the detour
was seen called during a launch under gdb, the Home button then showing no count; with nothing
pending that day the count was not there with the setting off either, so the badge is not yet
seen gone (`VERIFICATION.md`).

## The Silent Typing button (`hooks/silent_typing_button.rs`)

The generic button kit (`ButtonKit`, its search `attach_run`, `build_icon_button` and
`element_button`) is `hooks/widgets.rs`, which the back arrow, Platform Indicators and Who Reacted
build on too.

The back arrow of a plugin's view is built by the same code (`back_button`): a 24 px icon
button of the composer's variant with Phoenix's `ArrowLargeLeft` icon at 20 px in the fixed grey
(the theme's colour is read from the composer's frame, which the settings page has none of),
labelled `VIBECORD_BACK_TO_PLUGINS`. It sits in a flex row with the heading, since on a line of
its own above it the arrow reads as stray and indented: the button in a `div` whose padding is
0.5 rem on the right only (`p_3`, then `PaddingFields::write_rems`), turned into an element with
`into_any`, then the heading appended with the heading's own `append`. Its click clears the opened plugin and calls
`Window::refresh` on the window it was given. Seen live in the row (December 2026): the arrow
centred on the heading's capitals with a small gap, the description without the link, and a
click back on the grid. Without the Silent Typing button's kit, the icon
or the flex setters, the view draws the plain heading and keeps the **Back to all plugins** link
in the plugin's description.

The composer collects its right-hand buttons (gift, GIF, sticker, emoji) in a `Vec` of 32-byte
`AnyElement`s on its stack and hands it to `Div::children` through a GOT slot: before 2.0.102276
as a moved `Vec` `{capacity, ptr, len}` in `rdx` (`0x14b0d1c0` in 2.0.101652, call `0xf9cb97f`),
and in 2.0.102276 as a 4-word `IntoIter<AnyElement>` `{buf, ptr, cap, end}` in `rsi` (`0xe98c767`,
call `0xeea7565`, taking `(div, &mut IntoIter) -> div`). `silent-typing-button` redirects that one
call and pushes its own button into the `Vec` (or reconstructs the `Vec` layout from `IntoIter`,
calls `push_inline` and writes `{buf, ptr, cap, end}` back) before calling the real `children`. All
of it is decoded around the `lea` of `CHAT_ATTACH_PLUS_BUTTON_A11Y_LABEL` (only the composer's site
yields one): before it, the inline pushes into a stack `Vec` of 32-byte items (`asm::inline_push`),
and after it either the `movups xmm, [rsp+V]; movaps [rdx], xmm` copy of that `Vec` or the loads of
`capacity`, `items` and `len` (`shl 5; add`) into `[rsi+0..0x20]` feeding the slot call.
2.0.101321 pushed through a function found with byte patterns of the slot loop
(`49 83 fe 06 0f 84 …`) and the `Vec`'s initialisation; 2.0.101652 inlines the push and the
loop counts up to 6 in another register, so those patterns are gone. The button is built the way
the composer builds its attach button, decoded from that `lea`: `Button::new(out, id, len,
&label)` (`0x1173fe44`) and the variant `(out, button, variant, selected)` (`0x1380fca0`, the
variant a byte in a lazily allocated style, `selected` at `+0x6F1`) are its second and third
slot calls, the variant value the immediate (or `xor`) given to `edx` before that call (0 in
2.0.101652; 2.0.101321's 4 was hard-coded); the size is the slot call after the first `mulss`
(32.0, `0x118854cd`, whose `mov edx, 0x6F8` gives the button's size), and the three slot calls
after it are the centring setters (`display: flex`, `align-items: center`, `justify-content:
center`; `0x13d0ec10`, `0x13d0ebd0`, `0x13d0ebf0`; each writes one style byte and moves the
0x6F8-byte button), without which the icon sits in the button's top-left corner, 6 px above the
other buttons' icons. The scale before the `mulss` was a direct call with no arguments in
2.0.101321; in 2.0.101652 it is `LocalKey::with(&KEY) -> f32` (`0x14cf6f99`, `lea rdi, [KEY]`
`0x193e0e38` right before the slot call), so `ScaleCall` keeps the function and the key, and the
kit's `scale` is vibecord's own `current_scale()` thunk, which other hooks call with no
arguments as before. The 2.0.101652 attach button also calls four setters the kit skips (a
`{0 px 4, 0 px 4}` length pair, `0x1335e860`; its `ta-attach` test id; a style byte at `+0x275`;
a length from the frame at `+0x1C8`, inlined in 2.0.102276). The `Svg` is made by the slot call right before
`mov edi, <icon>` that has a `lea rsi, [Location]` among the three instructions before it
(`0x1515c260`; a `mov edi, 2` for another call now comes first), then `icon_path(id) -> (ptr,
len)`, `Svg::path`, `Svg::size` (after the second `mulss`, 20.0), the colour `(out, svg, rgba)`
(the first slot call after `Svg::size` whose preceding setup writes both `rsi` and `edx`, skipping
2.0.102276's out-of-line theme deref call `0x1743a4a0`), Phoenix's group hover (skipped) and
`Button::child` (`0x12afcc15`). The click slot is the offset
its on-click setter stores the `RcBox` at (`mov [rbx+D], r15; lea rax, [vtable]; mov [rbx+D+8],
rax`, 0x6b0, `0xf477714`), which lies 0x5D5 bytes after the anchor in 2.0.101652, so the run is
decoded for 0x800 bytes. The button becomes an element with `into_any(out, &button, &Location)`
(`0x13c2bf60`, wrapping it as `leyline::hosted::clickable::Clickable`), taken from the sticker
button's builder (the slot call within four instructions of a `lea rdx` in the run after the
`lea` of `STICKER_BUTTON_LABEL`) and only when its first `mov edx, imm32` copies the button's
size: the second sticker site's first such call builds a lottie button. The detour
builds `vibecord-silent-typing` with the attach button's variant, the `Keyboard` icon (368) in
the theme's icon
colour while Silent Typing is off, and selected with vibecord's crossed keyboard
(`vibecord/KeyboardSlash.svg`, `svg-assets` below) in its danger colour while it is on (the
plain keyboard when `svg-assets` did not install, and `0xb5bac1ff` and `0xf23f43ff` when the
theme is not found), writes a leaked `RcBox` and a
static vtable into the click slot, pushes the element (`asm::push_inline`), and the click flips
`silent-typing` with `set_enabled` and calls `Window::refresh` on the window it was given. Seen
live on 2.0.101321 in a preview drawn in the rail (the composer needs an open channel): the
keyboard draws, and clicks turn the plugin on and off in `config.toml` with the icon changing
between the grey keyboard and the red crossed one. Seen live on 2.0.101652 (December 2026, test
server, nothing sent): the crossed keyboard at the end of the row after the send button, sized
like the other buttons, in the fixed red (that build predated the theme colours' repair); a click
set `enabled = false` and drew the grey keyboard, typing then sent `POST channels/<c>/typing`,
and with it on again typing sent none.

The row's spacing leaves the icon 21 px from the send arrow and 18 px from the box's edge, so the
button is drawn 1.5 px further left (`EVENING_SHIFT_PIXELS`) through the style's left inset, which moves it
without moving its neighbours. The attach button sets its own top inset with the slot call before
the size (`0x12ce9481` in 2.0.102170, `[rsi+0x1C8]`); the inset's four lengths (top, right, bottom,
left, 8 bytes each, pixels in the high half) end where the size setter's width begins (`0x1E8`), and
`left_of_inset` takes the left one (`0x1E0`) only when they do. Without it the button is not shifted. Seen
live on 2.0.102170 (December 2026): 20 px and 19 px.

The colours are the theme's (`hooks/theme_colours.rs`). Phoenix's theme is a struct of `u32`
RGBA fields filled from its token file by a lookup `(theme, name, len) -> &mut u32` that matches
each token name and returns `theme + field` from an arm `add rbx, imm; jmp <tail>`. 2.0.101321
compared each name in a call given its `lea` and its length (`test al, al; je` past the arm).
2.0.101652 dispatches on the length first and compares a name either with `bcmp(input, lea,
len)` (`test eax, eax; je <arm>`) or inline with `mov r64, imm64` words and SSE compares;
`interactive-text-default` is one of the inline ones and has no `lea` any more. The lookup is two
39 KiB copies (`0x14cfd4da`, `0x14d06e0a`). Its fields follow a table of 752 `&str` token names in
`.data.rel.ro` (`0x196af148`, the theme's serde field list), four bytes each from offset 0:
`interactive-text-default` is entry 428, field `0x6B0` (the colour the attach button's icon
uses), `icon-feedback-critical` entry 379, `0x5EC`, and the status tokens `0x620`, `0x618`,
`0x614`. `field_offset` finds the table from the `{ptr, len}` word pair naming
`interactive-text-default` and walks it back and forth over every adjacent pair whose text is a
token (`[a-z0-9-]`, up to 64 bytes). It then calibrates the table with the lookup's own arms:
every `lea` of a table name (a pointer only one entry holds) followed within six instructions by
a call, a `test` of `eax` or `al` with itself and a `je` or `jne`, whose matched branch (`eax`
zero, `al` true) is an `add r64, imm` and a `jmp`. Grouped by the `jmp`'s tail, every group of
at least eight arms must give one origin (the field minus four times the entry's index; 1,112 arms
in two groups give 0 in 2.0.101652), and a token's field is that origin plus four times its
index. A name listed twice, one disagreeing arm, or two tables that both calibrate leave every
colour at its fallback. The table is found and calibrated once per launch (about 7 ms in a debug
shim). Whether 2.0.101321 had the table was never checked; its arms have a shape the calibration
accepts too.

The composer calls `theme(&App)` (`0x13314650` in 2.0.101321, through a GOT slot from about 5,000
sites), clones the tagged pointer at `theme+0x10` into its frame and keeps it until it returns;
each icon colour read takes the pointer itself for tag 0, `+0x10` for tag 2 and `+0x70`
otherwise, then `mov edx, [rax+field]`. `frame_theme_in` reads those offsets from the reads
before the `children` call (all must agree, one must read the icon field, and nothing between
may move `rsp`): `[rsp+0x128]` tag and `[rsp+0x130]` pointer in 2.0.101321, `[rsp+0x130]` and
`[rsp+0x138]` in 2.0.101652. The call is redirected to a naked stub, `lea rcx, [rsp+8]; jmp
children_detour`, so the detour gets the composer's frame as a fourth argument and reads the
colour there; a null pointer or an unknown tag falls back to the fixed colours. Seen live on
2.0.101321: the offsets resolve and the keyboard drew grey and red in the dark theme, which the
fixed colours would match too. On
2.0.101652 `resolve` succeeds in the offline check (icon `0x6B0`, danger `0x5EC`, the frame
above), and Platform Indicators get the status colours from the same table; neither is seen
drawing yet (`docs/VERIFICATION.md`).

## Hiding the user's own typing (`hooks/own_typing.rs`)

Swallowing `POST channels/*/typing` keeps others from seeing the user type, but Phoenix still
drew typing dots on the user's own avatar in the member list (seen live, December 2026, test
server, with the 204 answered by the plugin). That state is Phoenix's own, not the wire's: the
client ops in `crates/client/src/ops/typing.rs` keep the user's typing as an optional
`{ channel, throttle }` behind a mutex in the client state. `start_typing(client, kind, channel,
_, _, flag)` (`0x1564d390` in 2.0.101321, called on each keystroke from the composer and through
a thunk) sets it, notifies the channel's observers and only then decides, with its throttle,
whether to send the request; `stop_typing(client, channel)` (`0x1564d170`) clears it and
notifies, which is why emptying the composer took the dots away at once. No `TYPING_START`
reached Phoenix for the user's own typing, so a network-side fix cannot reach it.

`own-typing` finds `start_typing` from the panic `Location`s naming `ops/typing.rs`
(`locations_naming`), the `lea`s of them, and the last match of its six-argument prologue
`55 41 57 41 56 41 55 41 54 53 48 81 ec ? ? ? ? 44 89 4c 24 ? 4d 89 c5 49 89 cc 49 89 d7 89 f3`
within 0x400 bytes before each `lea` (one in the whole binary; three of the file's `Location`s
sit in it, the other functions using the file do not have it). While Silent Typing is on
(`is_on`, which never waits, since it runs on every keystroke) the detour returns without calling
it, so the state is never set and no request leaves either; otherwise it calls the original
with its six arguments unchanged. The function returns nothing, so skipping it needs no answer.
Seen live (December 2026, test server, composer only, nothing sent): with the plugin on, typing
drew no dots on the user's avatar and the proxy logged no typing request; turned off with the
composer button, the dots showed at once and the request went to Discord; turned on again, no
dots, without a relaunch. The chat's "is typing" line never shows the user's own typing
(Phoenix's staff option `preview_own_typing_indicator` exists to preview it).

## Platform icons (`hooks/platform_icons.rs`, `hooks/platform_badges.rs`)

Phoenix's member list rows are not GPUI elements but a retained-node builder: every builder
function takes a node handle (`u64`) and returns it, `new()` makes one and `append(parent,
child)` adds a child. A row's name line runs through a few such steps, one of them the owner
crown builder `(node, &{text: Option<text>, theme}) -> node` (`0xd62d466` in 2.0.101652,
`0xf3ecb31` in 2.0.101321, where a 39-byte wrapper `(node, &text, theme)` packed the argument
and the row called that; 2.0.101652 inlines the wrapper and the row calls the builder itself),
which returns the node as it is for `None` and otherwise builds `new` → `style` → `set(n,
0x1c)` → three tooltip calls → `icon(n, &spec)` → `append(parent, n)`. The spec is 0x1c bytes:
`{6, size, colour, 0, 0, icon id | 0x01000000}`, the size `scale * 14.0` and the colour a theme
field (`icon-feedback-warning`, `0x5FC`) read through the theme pointer at `+0x18` of the
argument, the same base `theme_colours::field_offset` reads. That offset is read from the
builder (`theme_argument_at`: the register the colour is loaded through, loaded from `[rsi+D]`
before anything writes `rsi`). The scale is a thread-local read, `scale(&'static LocalKey) ->
f32` (`0x14cf6f99` through a GOT slot, `lea rdi, [key]` before it, the key `0x193e0e38`; about
24,000 sites read it), where 2.0.101321 made a direct call with no argument; `UiScale` keeps the
function and the key, and the GPUI places use the same one.

`member-list-platforms`, `-2` and `-3` each redirect one call of the crown builder
(`0xd622415` and `0xd625357` in the two copies of the guild member row, `0xd620fd6` and
`0xd623ee4`, and `0x10ebed65` in a third row builder, `0x10ebd78e`, with a builder of its own,
`0x10ecfbc6`; 2.0.101321: `0xf3e387a`, `0xf3e575c`, `0x1048d640`). All of it comes from the
row's own id: the `lea` of the `member-row-{}` format pieces (the text, or the byte before it,
the template's length byte; 2.0.101652 keeps one template per argument list,
`\x0bmember-row-\xc0\x00` and a two-argument `member-row-{}-{}`, so each row has two such
`lea`s), the last `mov r64, [rsp+S]` before it that loads the user id it formats (2.0.101652
copies it into a temporary whose address goes into the `{&value, fmt}` argument, so the read
sits a few instructions before the `lea`; `0x98`, `0xb8`, `0xa8`; 2.0.101321 `0x30`, `0x38`,
`0x70`; decoding retried from 16 starting bytes until it syncs), and, decoding on from the
`lea` for up to 8 KiB (the call is `0x11ce` bytes after it in 2.0.101652), the first `call
[slot]` whose target is a builder that stores the `Crown` icon's id (156) into its spec. The
stack has to stay where it was (only `push imm; pop reg` pairs between, no `add`/`sub rsp` or
`ret`) and nothing may store to `[rsp+S]` on the way, so the slot still holds the id at the
call. The builder is decoded up to its `ret` for its calls by position (the first three slot
calls; `set`'s value from the `mov esi, imm` or `push imm; pop rsi` before the third), the
`scale` call before the `mulss` (direct or through a slot, with the `lea rdi` before it as its
key) and the factor it multiplies by, the two slot calls after the icon store (`icon`,
`append`), and the spec from the stores into the icon store's base register: `and` with 0 and
`mov` immediates become a template, the `movss` the size and the 32-bit register store the
colour, and the stores must cover every byte up to the last.

The call is redirected to a naked stub, `mov rdx, [rsp]; lea rcx, [rsp+8]; jmp crown_detour`,
which gives the detour the return address (which site called) and the row builder's frame. The
detour reads the theme pointer from the argument, calls that site's builder, reads the user id
at `frame + S`, and for each platform with a
status appends a node built the way the crown is (no tooltips yet) with the platform's icon
(`Screen` 537, `MobilePhone` 406, `GlobeEarth` 314, `GameController` 311) in the theme's
`icon-status-online`, `-idle` or `-dnd` colour (`0x620`, `0x618`, `0x614`; Discord's own colours
when a token is not found). The member detour also keeps the theme's three status colours it read, for the
message headers below.

**Messages** (`message-platforms`, `-2`). The message header is built with the same node builder
(`new()` is the same function), in two copies (`0xf6047b5` and `0xf605f33` in 2.0.101652,
`0xf5a5bb7` and `0xf5a7d90` in 2.0.101321, found from the `lea`s of `message-time-text`). Each
ends by handing the line to a container (`0xf604419` and `0xf6045e4`; 2.0.101321 `0xf5a5906` and
`0xf5a5a60`, through their own GOT slots), which makes the line node and appends the time node
first and the name second, then the items (tags and a spacer). 2.0.101321's container was
`(time, name, &items) -> node`; 2.0.101652's takes a fourth argument first, a pointer to a
stack value it hands its tail call, so it is `(extra, time, name, &items)` with the items in
`rcx` (three in the first copy, four in the second). The items argument is found, not assumed:
the one argument register whose last write before the call is `lea r, [rsp+D]` followed by
64-bit stores through it at 0, 8 and 0x10 (`items_argument`; the second copy's `extra` gets a
`mov [rdi], rax` too, so a single store is not enough). Each item is wrapped by the header's item
wrapper `(node) -> node` (`0xf609ba9`; 2.0.101321 `0xf5aaba6`: a new node
styled `display: flex`, `align-items: baseline`, 22 px minimum height, holding the node; the time
node is such a wrapper too). The time draws right of the name although it is appended first, and
an item wrapper put in its place drew left of the name with the time still right of it (seen
live, December 2026), so the time is placed by something of its own and the first slot is not
where it draws. The items draw after the name. So the hook leaves the name and the time alone and
puts the icons in the first item: the container call is redirected to a naked stub (`mov r8,
[rsp]; lea r9, [rsp+8]; jmp container_detour`), and the detour passes the four argument
registers on unchanged except the items, a copy (four words are copied) whose first is an
item wrapper holding a row of the icons and then the item that was there, if any (`0` is an empty
item). The row is styled with the member list's name line setters, `display: flex`
(`0x10ef2a09` in 2.0.101652, `0x104a228b` in 2.0.101321, byte `0x277` = 1) and `align-items:
center` (`0x10ef25e7`, `0x104a1fb2`, byte `0x279` = 4), spaced by that line's gap (`mov edi, 4`
or `push 4; pop rdi`, then `call [spacing]`, `0x14cfc38f`, `0x13f4bf17`, units to pixels, then
the setter after it, `0x10ecd768`, `0x104962ae`, `(node, f32)`, writing both gap lengths;
`line_gap`),
with an empty node at each end so the gap also stands after the name and after the icons; the
wrapper gets `align-items: center` too. Everything is found from the header: the container call is the last slot call before the
`ret` after the `lea` whose target calls the function holding the `lea` of
`display:inline;margin-inline-end:0.25rem` (its name styling), the item wrapper is the slot call
just before it (checked by its first call making a wrapper whose first call is `new`, compared through
`asm::behind_thunk`, since 2.0.102180 calls `new` through a `jmp [slot]` thunk), and the
message is the header's first argument, which it passes on to the name builder (`0xf603754`,
2.0.101321 `0xf5a2cc5`, the one calling a function holding the `lea` of `name-probe-{}` within
its first 0x40 bytes, which formats that argument as the probe's `u64`; the call is up to 0x800
bytes before the `message-time-text` `lea`, 0x56e in 2.0.101652's first copy): the spill of the
value that call gets in `rdi` (`[rsp+0xa0]` and `[rsp+0x80]`; 2.0.101321 `[rsp+0x18]` and
`[rsp+8]`, its second copy moving it through `r15`, so the register copies are followed), with
the stack back where it was and the slot untouched up to the container call. On 2.0.102276
`display:inline;margin-inline-end:0.25rem` is gone and the containers (`0xeb44b90` called at
`0xeb45ed8` in `0xeb451fb`, and `0xeb44ebf` called at `0xeb470b1` in `0xeb4659e`) take seven
integer/stack arguments plus `xmm0` (`(extra1, time, extra2, name, opt_rc, flag, xmm0, &items)`),
where `[rsp+8]` points to 16-byte tagged `HeaderItem`s (`u32 tag` at `+0`, `f32` at `+4`, `u64 node`
at `+8`; `node = 0`, `spacer = 1`, `none = 2`; 3 items in the first copy, 4 in the second). When the
legacy path does not match, `tagged_header` reads the item count, stride, tags, item wrapper
(`0xeb47703`, tail-called by the item helper `0xedc9d51`) and stack-depth-adjusted message slot
(`+0x58` / `+0x38`) directly from the header and container code; `tagged_container_entry` passes the
caller frame in unused `xmm1` and the detour builds a 16-byte-aligned copy of the tagged items with
the platform icon row wrapped into the first item. The header's theme argument is not the colour
struct, so the icons take the colours the member list (or the retained-node Friends page) last read
(Discord's own until one has drawn).

**Message latency** (`hooks/message_latency.rs`, shared with `message-platforms`, `-2`). The same
header container detour acts whenever either Platform Indicators (`messages`) or Message Latency
(`plugin_switches::is_on`) is on, leaving Platform Indicators' row unchanged while Message Latency
is off and appending the latency text node inside the same flex row (after any platform icons, or
alone when Platform Indicators is off) when a message has a delay above `threshold_ms`. Each
message header already builds its timestamp text node ahead of `message-time-text`, and
`header_text_node` resolves those calls from the header's own code: `child_text(node, &mut String)`
(`0x114f240e` in 2.0.102204, `0x12895c1d` in 2.0.102276; two slot calls passing a stack `Child`
and a code appender, whose first callee `into_child` loads `ptr` and `len` into `SmolStr::new`,
calls `drop_string` whose tail chain to `RawVec::drop` verifies the `cap == 0` skip-dealloc word,
and writes tag `1`, proving the three-word `RawStringLayout` so passing `cap = 0` allocates nothing
and frees nothing), `text_color(node, rgba: u32)` (`0x1414342c`, `0x15cb72bd`; two slot calls
passing stack `Hsla` to a setter storing `dword [rax+S] = 1` and `movups [rax+S+4]`),
`typography(node, variant: u32)` (`0x12beee5f`, `0x146c7a50`; tail-jumping to a function that
loads the `heading-` / `gg sans` tables, with the timestamp's immediate variant `13`,
`body-xs/medium`), and optional `nowrap(node)` (`0x1140b60c`, `0x1288ec32`, shared across header
copies). The muted text colour is read live from the header frame slot that `text_color` itself
loaded (`HeaderColour`, stack-depth-adjusted by `slot_at_call`), falling back to `text-muted` read
from `&Theme` in `remember_theme_colours` / `decorate`, or `0x9d9ea5ff`. `hooks/message_latency.rs`
batches message ids to `query` `message-latency` `latency [ids…]`, tracks `epoch` for setting and
clock-offset updates, formats `2.4 s` under a minute and `1 min` / `1 min 5 s` from there, and
triggers a main-window refresh when any drawn message's latency changes. Verified offline across
2.0.101652–2.0.102276; live check pending (`docs/VERIFICATION.md`).

Earlier versions wrapped or extended the name node instead, and every one drew wrong (seen live,
December 2026): icons appended to the name, even styled `inline-block`, landed under it; a row of
the name and the icons put them beside the name but the time still sat where the name alone
ends, so it overlapped the icons. **Phoenix ignores CSS text on these nodes**: the applier the
header's `display:block;line-height:1.375rem` and the name's `display:inline;…` strings go
through (`apply_css(style, text, len)`, `0xa9f85c0`) is `mov rax, rdi; ret`, so only setters
style a node, and CSS text must not be relied on. The member list's setters are the slot calls
between its row's last `new` and its crown call whose first `mov byte [reg+D], imm8` matches the
Silent Typing button's first two centring setters (`display: flex`, `align-items: center`, which
write the same `Style` bytes on the button). Without them the row keeps the default style, which
`vibecord hooks` lists only as a missing part: the row in 2.0.101321 makes nine calls there,
and a first version that kept eight dropped them all and drew the old way. Such optional parts of
a kit are checked by reading the `KIT` statics under the gdb harness at Phoenix's entry (the
release shim keeps its symbols, so `&'vibecord_inject::hooks::platform_icons::KIT'` resolves) and
looking for the expected addresses.

Platforms and authors come from the plugin over the control socket (`hooks/platforms.rs`):
`query` `platforms <epoch> <version> [ids…]` answers the users whose platforms changed and the
author of each asked message id (up to 100 ids a question; one the plugin did not know is asked
again after 100 ms: Phoenix draws a channel from its local cache before the channel's page
reaches the plugin, then draws it again when the page arrives a few hundred milliseconds later,
and a draw inside the wait asks nothing; with ten seconds chat icons showed that late, and with
one second only after a hover, seen live). The answers are deltas since the last version, so a question
costs one small round trip. They are asked for by the control worker when the last answer is 100 ms old, or
20 ms old with message ids waiting.

**A draw must be corrected when its answer lands late.** Phoenix redraws a row when it applies a presence
change or a new message, and the plugin has seen that event before Phoenix has, but a draw no longer waits
to hear of it. So each draw notes what it showed, even when that was nothing: per message in chat
(`platforms_of_author`), per person on the Friends page, in the DM list, on profiles and Active Now
(`platforms_of`), and which places were asked about (`shows`), each up to 2,000. Every answer is compared
with those notes and a difference refreshes the main window, which rebuilds the chat's headers (seen live,
December 2026, before the worker) and, being plain GPUI views, should rebuild the others
(not yet seen live). A changed person's note is dropped, so someone no longer on screen costs one refresh
at most. The main window is the one the rail last drew into (`read-all-button`'s `rail_item` detour calls
`frames::remember_main_window`; GPUI never moves a `Window`).

**Member list rows wait.** They are not rebuilt by a refresh, only when Phoenix's own data for them changes;
answers fetched in the background left them stale until the next hover (seen live, December 2026). So
`platforms_in_member_list` puts a hurried question when the last answer is 100 ms old and waits up to 50 ms
for it. The other rows of the frame then find it fresh. After a wait that ran out no row waits for a second,
nor after a failure, nor while the plugin or its `member_list` place is off.

**Chat catches up by itself.** With the member list hidden nothing else asks, so while the `messages` place
is shown, chat has drawn a header and `main-thread` (above) has a dispatcher, the question comes back every
500 ms without a draw. It also asks again about drawn messages whose author the plugin did not know
(`Known::take_question`), since a channel drawn from Phoenix's cache before its page reached the plugin
otherwise kept no icons until a hover. Seen live with the thread this replaced (December 2026, test server,
member list hidden, pointer still): about 100 seconds after the user went Online the refresh ran, a frame
drew 7 ms later, and a member's phone icon left their header; after a relaunch the headers had their icons
without a hover.

The plugin's answer also carries `places`, one bit per entry of its `places` list (`member-list`, `messages`,
`friends-page`, `active-now`, `dm-list`, `profiles`, in that order), and each hook draws only
while its place's bit is set (`platforms::shows`).

**GPUI places** (`platform_badges.rs`). The Direct Messages list, the Friends page, profiles and
the Active Now cards are GPUI elements built by value, not the node builder. Each wraps the name
element in a flex row of the name and one cell per platform, both with the settings column's first style (`display:
flex`, row direction; the DM row's own style after its `div`, `0x13dd9e50`, stacks its children
and drew the icons under the name on the Friends page and profiles, seen live December 2026) and
`items_center` (without it the icons sat at the top of the line, seen live). `items_center` for
a `Div` (`0x14b552d3` in 2.0.101652, `0x13dd8d90` in 2.0.101321) is found by its bytes: the
setter prologue calling the style accessor, then the `mov byte [rax+D], V` the Silent Typing
button's second centring setter stores (`0x279`, 4) and the `mov edx, <size>` of the `Div` copy
that the settings view's `Div::child` uses (0x88); both builds have two identical copies and the
first is taken. The cell is a `div` with `p_3` rewritten to
0.25 rem on the left only, and an `Svg` built the way the Silent Typing button builds its icon
(`Svg::new`, `icon_path`, `Svg::path`, `Svg::size` at 16 px times the scale, the colour), turned
into an `AnyElement` with the conversion `Button::child` calls first (`0x134c7180` in
2.0.101321). The scale is the member list's `UiScale` (above), not the button kit's, and 1.0
when the member list did not resolve. The row is
then turned into an element with the page view's `into_any`, so the name keeps its own styles and
the icons sit after it on its line. The sites below (`Places`) resolve independently of each other and of the GPUI drawer (`Kit`), so
losing one place never switches another off and `platform_badges::avatar_builder` does not wait on
the button; drawing GPUI places needs the Silent Typing button's kit too (its `svg`, `svg_location`,
`icon_path`, `path`, `svg_size`, `colour`, `child` and, for `items_center`, `centring[1]`), while
the retained-node Friends page on 2.0.102276 draws through `platform_icons::append_platform_row`
and needs only `platform_icons`. Each site:

- `dm-list-platforms` and `friends-page-platforms`: on builds with `friend-row-name` (through
  2.0.102204), both redirect the GPUI call that hands the name element to its parent: the
  `dm-name-box` row's `Div::child` (`0xb637da5` in 2.0.101652, `0xb96509f` in 2.0.101321, the first
  slot call after the `lea` whose target is the settings view's `Div::child`, `0x14b0cde0`), and on
  the Friends page the `friend-row-name` wrapper's own `child` (`0xc9618b5` to `0x1186f1d9`;
  2.0.101321 `0xcabe105`, the first slot call whose target is not `Div::child` but starts with the
  same `AnyElement` conversion, `0xaf52340`). Their keys are stack slots holding the user id, both
  taken from the avatar the row draws: the DM row keys its element ids by the channel
  (`[entry+0x58]`), and Phoenix's READY lists few private channels (`surface.md`), so the channel
  could not be mapped to a person (seen live: no icons), and 2.0.101652's Friends row hashes its id
  key inline (the word 2.0.101321's rule took, `[rsp+0xba8]`, is now the hasher's state). The
  avatar builder (`0x12b8f7b4` through slot `0x19dbde70` in 2.0.101652, `0x11cd1e09` in 2.0.101321;
  `0x15baa767` through `0x1d716918` in 2.0.102276) is identified directly by `is_avatar_builder`
  (or matched across both rows when present) as the slot call whose last write to `rdx` among the
  sixteen instructions before the call is `xor edx, edx` and last write to `rsi` a `mov rsi,
  [rsp+d]` (2.0.101652 passes the six stack arguments by `push`, which pushed the `xor` out of
  2.0.101321's eight; the last-write rule keeps a `memcpy` with `mov edx, 0x180` after the `xor`
  out). The key is that `d` corrected by every `rsp` change between the load and the hook site (the
  pushes and `add rsp, 0x30` around the avatar call): the DM row's user (`[entry+8]`, `0x80` in
  2.0.101652, `0xa8` in 2.0.102276 at `0xc69a6c8`, stored once) and the Friends row's (`[rsp+0x60]`
  on GPUI builds). A group DM's avatar is not one person, so it shows nothing. The stack must stay
  put and nothing may store to the slot between the anchor and the call, as for the member list.
  Each GPUI call goes to a naked stub, `mov ecx, <site>; lea r8, [rsp+8]; jmp child_detour`, and
  the detour passes the wrapped name (or the original when the person shows no platform) to the
  real `child`. On 2.0.102276, `friend-row-name` is gone because the Friends page row (`0x107de5b3`,
  anchored by `FRIENDS_ROW_ACCESSIBILITY_LABEL_OPEN_DM` and `\xc0\x0a-name-line\0`) moved to the
  retained node builder (`friends-row-name` at `0x107ea8eb` is the Friends widget `fw-row`, not the
  Friends page): `friends-page-platforms` redirects the `{}-username` builder call (`0x107dee05` to
  `0x1078cc80`, `(node, args) -> node`), reads the friend pointer at `[rsi+0x10]` (user id at `+0`),
  updates the cached theme colours from `&Theme` at `[rsi+0x28]` and appends icons via
  `platform_icons::append_platform_row`.
- `profile-platforms` hooks the profile name's render (`0xb37ed79` in 2.0.101652, `0xb72032e` in
  2.0.101321, `(out, &name, …)` writing an `AnyElement`, five register arguments and no stack
  ones), the direct call just before a `lea` of `profile-open-name` (two sites reference it in
  2.0.101652, three in 2.0.101321; only one follows a call). The header builder around it
  (`0xb408d2a`; 2.0.101321 `0xb78d4fe`) has a single
  caller, so the popout and the full profile are expected to share it. Seen live (December 2026):
  the icons drew on a profile, under the name until the row style above was fixed, so the key is
  the user. The name carries its element id `profile-name` keyed by the user id at the offset the render's first `add rsi, imm` gives (`0x180`; the key is the word after the id's
  tag), read before calling the original; afterwards the detour wraps the element in `out`.

- `active-now-platforms` draws on the Active Now cards. Their header is built inline by the
  Active Now render (`0xc94099c` in 2.0.101652, `0xca976c5` in 2.0.101321): the name gets the
  element id `active-now-name` keyed by the user id (the avatar's `active-now-avatar` takes the
  same key), a name component is filled by `component(out, &id, text, user, size, flag)`
  (`0x105c5af4`, `0xff2d920`, through a GOT slot; it stores the user at `+0xA8` with `mov
  [rax+0xA8], rcx`) and turned into an `AnyElement` by `element(out, &component, …)`
  (`0x12b57830` called at `0xc943294`; `0x11ca1ee2`, a GOT slot eight sites share). The hook
  redirects that one call (`redirect_call`), found from the one `lea` of `active-now-name`: the first slot
  call after it whose target stores `rcx` exactly once (the offset is the key) and the next slot
  call whose `rsi` is the register the component's `rdi` came from, untouched in between. The
  detour reads the user from the component before calling the original (which moves it), then
  wraps `out` in the row with the icons as `profile-platforms` does. Seen live (December 2026):
  icons after the names on every card, the cards keeping their width, hover and the card's
  popout working, and the `active_now` switch removing them. The friends sidebar's `fsb-name`
  builder (`0xca75647`), an earlier target, never runs while the Active Now column draws.

## Kept deletions in red (`hooks/deleted_tint.rs`)

Markdown has no red outside an `ansi` code block, so a deletion Message Logger draws `faint` is
coloured here. Phoenix's chat draws each row from the app's own row renderer (the `chat-timeline-view`
content view has its own `message-text` elements and never runs for a channel's chat). The row
builds its content element with a five-argument call that takes `&Theme` second and copies the
whole theme into the element, so the hook redirects that one call and, for a deleted message,
passes a copy of the theme whose `channels-default`, `text-default`, `text-muted` and
`text-subtle` hold `text-feedback-critical`. Nothing Phoenix owns is written. `text-strong` is left
alone: tinting it turned the author's name of a group's first message red, and bold text is red
without it. Links, mentions and code keep their own colours.

Everything is found from the code. The row is the one function that formats `chat-row-{id}`; the
message id is the stack slot that format reads, which every such format before the call must
agree on and nothing may overwrite in between. The builder is the one `call [slot]` of the row
whose target also references `MESSAGE_EDITED` and copies a theme-sized block from its second
argument. The call's naked stub passes the row's frame as a sixth argument. The theme's size and
colour offsets come from `theme_colours::theme_names`.

Which messages are deleted is Message Logger's answer to the control query `deleted`, never the
`(deleted)` text anyone can type. It is empty with the plugin off, `log_deletes` off or a
`deleted_style` other than `faint`, so Remove From Log takes the colour away with the entry. The
whole content of a deleted message is tinted, earlier versions of it included; those of a message
that was not deleted stay grey.

Seen live on 2.0.102204 (29 December 2026, test server): older deletions red in loaded history, a
fresh one red with its bold and italics as it was deleted, an ordinary subtext message grey, and
no red left after Remove From Log. The offline check installs it from 2.0.101652 on, canary builds
2.0.102180 and 2.0.102276 among them; 2.0.101321 reports the builder missing.

## Reactor avatars (`hooks/reaction_avatars.rs`)

The reaction bar under a message is drawn by
`discord-desktop-expressions/src/chat/accessories/reactions.rs` (`0xcf1c811` in 2.0.101321,
`0xce56736` in 2.0.101652, the function holding the one `lea` of
`reaction-{}-{}reaction-skin-`). It loops over the message's reactions (16-byte items, the
second word's low byte the burst flag), builds each reaction's key as a `String`,
`format!("{}-{}", emoji, n or b)`: the custom emoji's id or the unicode emoji's name, then `n`
for a normal reaction and `b` for a super reaction (seen live: `🔥-n`). Normal and super
reactions take different paths (2.0.101652 keeps the normal path's key `&str` at `[rsp+0x108]`,
the super path's at `[rsp+0x558]`). On the normal path the pill's element id hashes the message
and the key into a keyed `ElementId`, no text formatted. 2.0.101321 did that in a function,
`id(out, "reaction-{}-{}", 14, &message: u64, &key: &str)` (`0xcde405f`, a direct call right
after the format's `lea`); 2.0.101652 inlines it ahead of the `lea`: a hasher set up at
`[rsp+0x1E0]`, `hash_u64(&message, &mut hasher)` (`lea rdi, [rsp+0x5E8]`, the message id's
slot), `write(&mut hasher, key, key_len)` (`0x14cec650` through slot `0x19d9ceb0`, `rsi`/`rdx`
from `[rsp+0x108]`/`[rsp+0x110]`) and `write_u8(&mut hasher, 0xFF)`, `str`'s terminator; the
skin, confetti, pop and count ids repeat that with the same message and key. Then the pill's
render closure is put in an `Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>` (2.0.101321: data
0x2C8 bytes, vtable `0x180c8cf8`, `call` `0xce86cb5`, the super path's `0x180c8cc8`, 0x260
bytes; 2.0.101652: 0x2F0 bytes, vtable `0x19573a58`, `call` `0xcd92671`, still `(out, data,
window, cx)`) and handed with it to a view builder `build(out, ctx, …, &{rc, vtable, …}, &App)`
(`0xcf1156c`, `0xce47d0e` in 2.0.101652 called at `0xce58e8d`, through a GOT slot, seven
arguments, the `&App` pushed on the stack). The builder keeps one entity per pill and swaps in
the new closure only when what it draws changed; otherwise it drops the new `Rc` and the entity
renders with the closure it kept. The bar then lays the pills out through an animated list of
per-pill `dyn Fn` builders (`0x180c8b78`/`0x180c8b48`, the wrapper divs), so no call in the
loop hands a pill element to the bar.

So vibecord ties each pill's render to its reaction and draws reactors inside the pill with four
hooks, all found from the format's `lea`:
- `reaction-pill-ids` redirects the inlined id's key `write` (`redirect_call`, `0xce58267` in
  2.0.101652). Decoded back from the `lea` (`decode_up_to`, 0x200 bytes), the last three calls
  before it must be slot calls: the `write` with `lea rdi, [rsp+H]`, `mov rsi, [rsp+K]` and
  `mov rdx, [rsp+K+8]` before it, the hash before it with `lea rdi, [rsp+M]` (another slot than
  `H`), and the terminator after it with `mov esi, 0xFF`, with nothing moving `rsp` from the
  hash's setup to the `write`. The detour gets `(hasher, key, key_len)`, reads the message id at
  `hasher - H + M` in the caller's frame (`H` 0x1E0, `M` 0x5E8), keeps both when the id is a
  plausible snowflake and the key ends in `-n` (super reactions get no avatars, Who Reacted
  leaves them out), and calls the `write` the slot held.
- `reaction-pill-views` redirects the builder's call (`redirect_call`): the first `call [slot]`
  after the format right after a `push qword [rsp+D]` (the stack argument) with a `lea` within
  0x80 bytes before it of a `dyn Fn` vtable (drop, size, align, `call_once`, `call_mut`, `call`,
  `call_mut == call`, all code). That is the normal path's, since the format sits on it. The
  detour takes what the id detour kept and, when the closure's vtable is that one, remembers the
  closure's data (`rc + 0x10`, the `RcBox` counts rounded to the vtable's align) with the
  message, the key and the `&App`, then calls the original. Keyed by address, an entry is
  overwritten whenever an `Rc` is made at a reused address, and a kept closure's address
  cannot be reused while it lives.
- `reaction-avatars` hooks the pill render closure's `call` (`install_with`; it requires the
  other two). The pill render closure builds a leyline retained node (`flex`, `items_center`,
  `justify_center`, `flex_none`, `py` 2 px, `px` 6 px, no fixed width and no overflow clip) with
  named slots (`"pointer"`, optional `"confetti"`, `"emoji"`, `"count"`), then renders that node
  synchronously into an `AnyElement` before returning — invoking the `"count"` slot's
  `Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>` closure on the same stack. When
  `reaction-pill-count` is installed (`COUNT_ORIGINAL.is_set()`), `render_detour` looks up the
  pill's reactors, puts the `Option<PendingPill>` in a stack slot pointed to by a thread-local
  `ScopedCell` (`DRAWING_PILL`, even when `None` so an empty nested pill cannot steal an outer
  pill's reactors) and calls the original pill closure directly; it never wraps the pill
  externally in that mode. When `reaction-pill-count` did not install on a build, `render_detour`
  keeps the after-pill fallback: it renders the pill into a scratch and writes a flex row
  (`items_center`) of the pill followed by one cell per avatar (`cell_gaps`: 0 before the first,
  0.25 rem between avatars, 0.25 rem after the last). Everything without reactors calls the
  original untouched.
- `reaction-pill-count` hooks the `"count"` slot closure's `call` (`install_with`, `0xcd6c0cf` in
  2.0.101652, `0xd13c9a7` in 2.0.102204, `0xd6ec51e` in 2.0.102276; requires the other three).
  Inside the pill render closure, it finds the unique call whose last write to `rsi` before the
  call `lea`s bytes starting with `"count"` and whose last write to `rdx` sets `edx = 5`. It
  follows that slot-factory call (and, when the factory is a thin wrapper as in 2.0.102276, its
  last call before `ret`) to the unique `DynFnVtable` loaded by RIP-relative `lea`, then checks
  the closure's sret argument layout (`is_count_closure`: frame prologue, saves `rdi` in a
  callee-saved register, reads `rsi`, passes that register in `rdi` to its last call, and returns
  it in `rax` before `ret`). When the detour runs, it takes the `PendingPill` from `DRAWING_PILL`
  (`.take()`, so repeated invocations in one render never duplicate avatars): if `None`, it calls
  the original count closure directly; otherwise it builds the avatar cells, renders Phoenix's
  count element into a scratch, and returns a flex row (`items_center`) of the avatar cells
  followed by the count (`cell_gaps` leaves the pill's own emoji-to-count gap before the first
  avatar, 0.25 rem between avatars, and 0.25 rem between the last avatar and the count).
  Each avatar is built with Phoenix's avatar builder (`0x11cd1e09` in 2.0.101321,
  `0x12b8f7b4` in 2.0.101652): `(out 0x180, user, Option guild tag 0, guild, name, name len,
  size, flag, flag, 1, 1, &App)`, size 0 the smallest of the `f32` table `[16, 20, 24, 32, 40,
  44, 48, 56, 72, 80, 96, 120, 152, 30, 60, 100]` (`0x181d830` in 2.0.101652, read by a 17-byte
  lookup the avatar's drawers call). Phoenix's own callers pass the two words before `&App` from
  a helper reading their view (`0x12e96232`, `([x+0x30], f([x+0x20]))`), in both builds;
  vibecord passes 1, 1 as it did when seen live on 2.0.101321. The builder asks the `&App` (its
  sixth stack argument) for an avatar provider and calls its entry `[rax+0x2C8]` with every
  argument, or builds a plain avatar from the name when there is none. It is found by its own
  shape, so Who Reacted does not wait on the platform icons' kit: every match of `call
  [rax+disp32]; add rsp, 0x30; mov edx, <size>` (the size the avatar's `into_any` copies) whose
  function, from the last `sub rsp, imm32` within 0x100 bytes walked back over its pushes, copies
  all six argument registers away, reads the sixth stack argument into `rdi` for its first call,
  a slot call, and pushes six words before the provider call; exactly one must match.
  `platform_badges::avatar_builder` (the slot the DM and Friends rows share) is the fallback.
  The avatar becomes an `AnyElement` with `into_any(out, &avatar)` (`0x134c31e0`, `0x142430d0` in
  2.0.101652, the function whose prologue `push rbx; sub rsp, imm32; mov rbx, rdi` lies within
  0x80 bytes before a `lea` of `mana_gpui::components::avatar::Avatar`; it copies 0x180 bytes
  and consumes the avatar). The row is `items_center` only when the platform icons' kit
  resolved (`platform_badges::centre_setter`); without it the avatars sit at the row's top.
  Names are interned and leaked, since the builder may keep them.
  Both the reaction pill and each avatar's `element_button` (`Clickable`) render via
  `leyline::gpui_backend::ClickBox`, whose `paint` (`0x151624b0` in 2.0.102204, `0x16e12ed0` in
  2.0.102276) registers its own `mouse_down` and `mouse_up` listeners before painting children.
  In GPUI's `Window::dispatch_mouse_event` (`0x166ec390` in 2.0.102204), `DispatchPhase::Bubble`
  iterates `mouse_listeners` in reverse and breaks when `cx.propagate_event` is 0. The inner
  avatar button's `ClickBox::on_mouseup` (`0x14d24a50` in 2.0.102204, `0x16969dc0` in 2.0.102276)
  therefore runs before the pill's and unconditionally writes `cx.propagate_event = false`
  (`[cx+0x5F0]=0` in 2.0.102204, `[cx+0x618]=0` in 2.0.102276) right before invoking `on_click`,
  so clicking an avatar opens the profile popout without bubbling to toggle the reaction.

Reactors come over the control socket (`query` `reactors <ids…>`, answered
`{messages: [[id, [[key, [[user, name]…]]…], channel, guild]…]}`: per message, each reaction
whose reactors are known, in reaction order, by the same key Phoenix uses without its `-n`;
the guild `null` outside a server and `null` for the whole answer while the plugin or its
`avatars` setting is off). As for the platform icons, the control worker asks when the last
answer is 100 ms old, batching the ids drawn since, and an answer that changes a message's reactors refreshes
the main window. A pill drawn
without reactors (Who Reacted fetches those of a reaction made before the launch in the
background) is kept waiting for ten seconds: the question about the waiting pills' messages comes back every 500 ms
while `main-thread` has a dispatcher. The refresh re-renders the
kept pill views too. Seen live (December 2026, test server, 2.0.101321, pointer still after
opening the channel): the test message's 🔥 and 🐸 pills each drew empty at first and then with
the one reactor's 16 px avatar right after the pill, 4 px from it and 4 px before the next pill,
and a click on the avatar opened that reactor's server profile beside it. On 2.0.101652
(December 2026, test server) `reaction-pill-ids` read the message id and the `🔥-n` and `🐸-n`
keys, `reaction-pill-views` matched the closure's vtable, and with a reactor put in by a
temporary test build each pill drew the avatar the same way, through scrolling; Who Reacted's
real answer stayed empty because Discord refused every REST request that day (`surface.md`).

**Clicking a reactor avatar** (`hooks/profile_popout.rs`). Every profile popout goes through
one `open(host, &request, window, cx)` (`0xfda0eb0` in 2.0.101321, `0x103a3c3f` in
2.0.101652), which a click reaches by queueing it: `queue(&WeakEntity<Workspace>, &mut Window,
&mut App, &request)` (`0xf56d75d`; `0xf5c7318`) upgrades the borrowed weak handle, downgrades it
again into a 0x88-byte state (the 0x68-byte request, then the 0x20-byte handle: `{entity id,
the App's entity map Weak}` and the Workspace `TypeId` as two immediates), and the boxer
(`0xf52d843`, `(window, app, &state)`) copies it with the window's own 0x28-byte handle (from
`Window+0x37A0`) into a 0xB0-byte closure and defers it (`App::defer`). The deferred task
(`0xf7ebecc`, `call_once` of vtable `0x19710de0`) calls the window update `(app, &window handle,
&state)` (`0xf661a0d`), which runs `update_window` with the in-window closure (`0xf6d537b`, `lea
r8` of its vtable); that one takes the state and updates the Workspace entity, named by its type
name, with the innermost closure (`0xf70b638`, `lea r9`), which downcasts the root view, copies
the request and the `&mut Window` after it out of an `Option` (the tag is the request's first
word, 2 for none) and calls `open`. So a caller passes only a borrowed handle of the window's
Workspace and the request, and Phoenix does every reference count. The request, read live from an
author avatar click in 2.0.101321 and unchanged in 2.0.101652 (its other caller, `0xf8d95ec`,
fills it field by field): guild, channel and message as `Option<u64>` (tag word, value; +0x00,
+0x10, +0x20), the analytics source slice `&[&str]` (+0x30, Phoenix's own say `"avatar"` or
`"voice user"`; vibecord passes `"reaction"`), the user (+0x40), the click point as two `f32`
(+0x48) and an optional anchor rectangle (+0x50, a `u32` tag then four `f32`; left `None`).
Without the guild the popout is the global profile; with it, the server's (seen: its **Add role**
row).

How each part is found (2.0.101652 dropped the `push 0x68; pop rcx; … rep movsb` copy the
earlier byte pattern for `queue`'s tail matched, copying with `mov ecx, 0xd; rep movsq`, so
everything is walked from the opener now):
- The opener is the last slot call of the function behind the site of the `"voice user"` source
  slice (the slice's word pair, its `lea`, the first slot call after it; of the two sites only
  the one whose callee calls through a slot counts in 2.0.101652, the other reaches `open`
  through a direct call).
- From the opener backwards, each step takes a function's start as the highest function pointer
  in read-only data within 0x800 bytes before a site that decodes to the site without a `ret`
  (`asm::function_containing`): the functions calling the opener through its GOT slot (the
  innermost closure), those loading with `lea r9` a vtable whose `call_mut` (`+0x20`) is that
  closure (the in-window closure), those loading with `lea r8` a vtable whose `call_mut` is that
  (the window update), the functions calling it through its slot (the deferred task), those
  loading with `lea rdx` a vtable whose `call_once` (`+0x18`) is that (the boxer), and the
  functions calling the boxer through its slot (`queue`). Exactly one chain must come out; the
  twin `queue` that ends in another opener (`0xda3f3d9` in 2.0.101321) is never reached.
- The shapes are checked, not assumed: the deferred task's `lea rsi, [rdi+D]` (the window handle
  after the state) must equal the boxer's first `mov edx, imm32` (its copy of the state, 0x88);
  `queue`'s copy into the state before the boxer call (a `rep movs` with its count from `mov
  ecx, imm` or `push imm; pop rcx`, times the element size) must be the request's 0x68 bytes; the
  state must be the request plus 0x20; and the innermost closure, its frame followed from its
  `sub rsp` (`lea`s and `mov`s of `rsp`-based pointers, the copy's base one word before the `rep
  movs` destination when the taken tag was stored there), must read every request word from
  +0x08 to +0x40 and the window at +0x68 as whole registers and the point into `xmm0`/`xmm1` from
  +0x48 and +0x4C. A mismatch leaves the click disabled.
- The window id is the first two `u32`s at the offset the boxer copies from the `Window` with
  `movups xmm, [rdi+D]` (0x37A0 in both builds). The Workspace handle comes from
  `workspace_of(out, id low, id high, &App)` (`0xfd74ad8`; `0x1019aa79`), which looks the window
  up in the `discord_desktop_workspace::window_workspaces` global: among the code after each
  `window_workspaces.rs` `Location`'s `lea` (0x100 bytes), the slot call whose `esi` and `edx`
  were loaded since the previous call from `[r+D]` and `[r+D+4]` of one register (an entry's id
  at `+0xE8`/`+0xEC`); every site must agree on one target. 2.0.101321 reached it through a
  collect, an iterator and two thunks instead. Its result is read from its own stores: in
  2.0.101652 it writes a tag word (`mov qword [out], 0` or `1`) and the 0x20-byte handle at +8
  (`Presence::Tagged`); 2.0.101321 returned the handle at +0 with a zero id for none
  (`Presence::Niche`). The handle must be 0x20 bytes and word aligned. The weak count
  `workspace_of` takes is never given back (one per click).
- The click point is the window's mouse position, read from the `Window` at the offset GPUI's
  hover checks load it from: `Bounds::contains(&bounds, &point)` (`0x14106c70`, the short function that reads the bounds' four floats and the
  point's two and calls nothing) is called through its GOT slot from 216 sites, and the offset most of them load
  the point from (`movsd`/`movups xmm, [reg+D]`, spilled with `movsd [rsp+X]`, then
  `lea rsi, [rsp+X]`) is taken when it has at least three votes and twice the runner-up's
  (0x4068 in both builds, 0x4300 in 2.0.101989: 17 votes in 2.0.101321, no other offset more than two). The
  `ClickEvent` the button's handler gets holds no coordinates in its first 32 words. Without the
  offset the popout opens at the window's top-left.
- The place comes from Who Reacted's answer (the message's channel and the guild `Session`
  knows for it), kept per message; each button's data is a leaked `RcBox` of the reactor and
  the message, its element id `vibecord-reactor-<user>`.

The whole resolution takes about 15 ms with a debug shim and no scan cache. When the opener
resolves, each avatar is pushed into a button of the Silent Typing kit (`element_button`, with
the push `Button::child` makes after converting its `Svg`) whose click queues the request, so a
click also needs that kit. Seen live on 2.0.101321 (December 2026, test server): a click on the
reactor avatar opened that reactor's server profile popout beside the avatar. On 2.0.101652 the
opener resolves in the offline check; the click is not yet seen live (`docs/VERIFICATION.md`).

## vibecord's own icons (`hooks/svg_assets.rs`)

GPUI rasterises an SVG in a closure its sprite atlas calls, `render(out, &[owner, &params,
&bytes])` (`0x140923f0` in 2.0.101321): with `bytes.ptr` set it renders those bytes, otherwise it
gets the path with `params.path.as_str()` (the `call [slot]` after `mov rdi, rdx`) and loads it
through the asset source's vtable (`call [reg+0x18]`, the result `-3` for an error and `-2` for
none). `svg-assets` finds it as the function holding a `lea` of `can't render at a zero size`
(another function only formats errors with it) that passes the params, followed from `rdx`
through its register copies and branches, to the path getter before the loader's vtable call. Its
prologue is not used: the registers it saves change between builds. For a path in its table
(`vibecord/KeyboardSlash.svg`, the file under `crates/vibecord-inject/icons/`) the detour passes
a copy of the arguments whose bytes point at the static SVG, so Phoenix's own renderer draws it
as a mask tinted like any icon; every other path goes through untouched. The SVG is white on
transparent with `mask` cut-outs, which Phoenix's renderer honours. `serving()` says whether it
installed, so a caller falls back to one of Phoenix's icons otherwise.

## The message menu's own entries (`hooks/message_menu.rs`)

Phoenix builds the chat's message menu (one function, its telemetry name `MessageContextMenu`,
`0xf90dfe8` in 2.0.101652, `(out, &state, window, …)`) as a `Vec` of sections, each a `Vec` of
items (0x210 bytes in 2.0.101321, 0x218 in 2.0.101652); a `Vec` here is `{capacity, ptr, len}`.
The kind-based items (Edit, Reply, Copy Text, Delete, ...) come from kind lists a layout
function fills; each list becomes a section through `build_section(out, &iter)` (through a GOT
slot), and the last list is the developer one (**Copy Message ID**, kind 0x1C, reading the
message id the state holds). **Search with Google** (only with a selection) is built by hand:
an item allocated with Phoenix's allocator, the selection turned into a Google URL `String` by
`search_url(out, text, len)` (`usize::MAX` in its first word for none), the label translated,
then `search_item(out, window, &label, &url)`, `set_id(out, item, id, len)` and an icon. The
menu is rebuilt on every frame it is open, and another function that builds a similar menu
from `COPY_MESSAGE_LINK` is not the one shown. 2.0.101321 pushed every section with a direct
`push(&sections, &section)` call and allocated with `alloc(align, size)`; 2.0.101652 inlines
every push (`mov r, [rsp+V+len]; cmp r, [rsp+V]; jne; lea rdi, [rsp+V]; call [grow_one]`, then
the 24-byte store) and allocates with `__rust_alloc(size, align)` through a GOT slot.

`message-menu` decodes around the lea of `SEARCH_WITH_GOOGLE` (three code sites; only the menu
has the shape) and requires: before it, the allocator call, whose `edi`/`esi` immediates give the
item size and the argument order (the one that is 8 is the alignment); the URL builder, the slot
call followed by `cmp qword [rsp+X], -1` on its out slot; the menu state's stack slot `M`, the
`mov r, [rsp+M]` whose register the builder's `rsi`/`rdx` (text and length) are read through
(`0x30`); and the first `mov r, [rsp+M]; …; mov rax, [r+A]; mov [..], rax; mov rax, [r+B]` with
`r` unchanged in between, which gives the message id at `A` and the channel id at `B` (`0x88`,
`0x80` in 2.0.101652; Copy Message ID reads `0x88`). After it: the translate, item and id slot
calls (the `rsi` read between the first two is the window), the first inline push after them,
which gives the sections' stack offset `V` (`0x58`), the `Vec` field layout and `grow_one`, and
the one slot call whose `rdi` is `lea [rsp+S]`, followed at once by a push into `V` that reads
`[rsp+S]`: the developer section's `build_section` (`0xf9105c7`). That call is redirected
(`redirect_call`) through a naked stub passing the caller's frame. The detour reads the ids,
asks the plugins `menu_entries` (`hooks/menu_entries.rs`: waiting up to 150 ms when the menu opens, kept per
message for one second since the menu redraws every frame, and then asked again by the control worker while
the same menu stays open), builds each entry as a Search with Google item
whose URL carries the marker `vibecord-menu-<n>`, pushes them into `V` as one section the way
the inline push does (calling `grow_one` when full), and then calls `build_section`, so they sit
between **Delete Message** and **Copy Message ID**. Seen live on 2.0.101652 (December 2026,
test server): a kept deletion's menu showed **Edit History** with a pencil and **Remove From
Log** with a bin in their own section between **Delete Message** and **Copy Message ID**, and
**Edit History** answered in the channel. Labels go
through translate with an FNV-hashed `VIBECORD_MENU_<PLUGIN>_<COMMAND>` key, which misses the
catalog and draws the command's name. A click opens the marked URL; `open-link` hands it to
`message_menu::follow`, which refuses the link and fires `run_message_command`. Seen live (December 2026, test server): a kept deletion's menu showed **Edit History**
and **Remove From Log** in their own section, a message the logger holds nothing for showed
none, and **Edit History** answered in the channel.

An entry whose command declares a `MenuIcon` gets Phoenix's own icon: the item icon setter
`set_icon(out, item, icon: u32)` is the slot call after `set_id` with a `mov edx, imm32` among
the three instructions before it (`0xfd30b6b` in 2.0.101321, which Search with Google calls with
`MagnifyingGlass`, 388; `0x1031c7cc` and 395 in 2.0.101652), and the ids are the positions of `Pencil` (485), `Trash` (641), `Language`
(376, for `translate`) and `EyeSlash` (290, for `hide`) in Phoenix's icon name list (`settings_icon::icon_names`). The detour then sets the id into a
scratch item and the icon into the section's slot; without the setter or the name the entry is
drawn as before, without an icon. Seen live (December 2026, test server): **Edit History** with
a pencil and **Remove From Log** with a bin, like **Edit Message** and **Delete Message**, and on
2.0.101652 **Translate** with the language icon and **Hide Translation** with the crossed eye.

## A file's name switch in the message box (`hooks/file_name_toggle.rs`)

Each attachment waiting in the message box is a tile drawn by `tile(out, &item, …)` (eight
arguments, two on the stack; `0xf900660` in 2.0.101321, `chat/uploads/tray.rs`), whose item is
the upload the send serialises. Its buttons (spoiler, modify, remove) are built inline in
`tile_actions` (`0xf5e83f7`), reached from the tile through one wrapper (`0xf5e8268`), each
called only from there: a button is `make(out, &id, &label, icon)` (`0xf424a94`: id 0x28 bytes at
+0, label 0x18 at +0x28, icon `u16` at +0x50), then `on_click(out, button, data, vtable)`
(`0xf424acb`, wraps a `Box<dyn Fn(event, window, app)>` into an `Rc` and copies the 0x58-byte
button), then `child(out, bar, button)` (`0x10c1ec14`, pushes the button into the bar's `Vec`
and copies the 0x2C8-byte bar out). Phoenix drops a box whose vtable size is 0 without freeing
it, so vibecord's handler data is a leaked `FileKey` with a static vtable of size 0.

- `upload-tile` hooks the tile's entry and keeps the item in a thread-local while it draws. The
  item's layout is read from the upload serializers, the functions that name `filename` and
  `file_size`: a key is either a `lea` of the key's text (2.0.101321) or, as 2.0.101652 builds
  `json!` keys inline, a `mov r64, imm64` of its first eight bytes followed within eight
  instructions by a store of its length. The size is the first `mov r64, [item+D]` or
  `add item, D` within eight instructions after `file_size` (0x388); the name is the
  `lea rsi, [item+D]` after the last `filename` before it (0x1E8), passed to the first slot call
  after it, a reader (`String::clone` `0x193c1cb0`, or the JSON value from a `&String`
  `0x190aba90` in 2.0.101652) whose own code gives the pointer (+8) and length (+0x10): the
  `[rsi+D]` loads into callee-saved registers, passed as `rsi` and `rdx` to its memcpy. Every
  serializer found must agree (`0x179c0ffa` and `0x179bfb5c` in 2.0.101652; `is_clip` is gone).
  The tile (`0xf9845b3` in 2.0.101652) is the last `push rbp … sub rsp, imm32` prologue before
  the one `lea` of `tile-media`, taken only when it reads at most two stack arguments, copies
  `rsi` into a callee-saved register and reads the name's pointer and length through it before
  anything overwrites it. On 2.0.102276, `tile-media` moved into a packed-args helper (`0xecd629a`,
  reading `item` from `[rdi+0x100]` before reading its name pointer and length): when no direct tile
  matches, `packed_tile_function` walks two sole GOT callers up from `tile-remove` (`0xeb73f5c` <-
  `0xeb73db7` <- `0xee656a5`) and confirms that the outer tile reads at most two stack arguments,
  packs `rsi` (`item`) into `[args+0x100]` passed in `rsi` to a call reaching `0xecd629a`
  (`0xeb0ad76` -> `0xeb0d647` -> `0xecd629a`).
- `file-name-toggle` redirects the remove button's `child` call (`0xf5e8947`), the first slot
  call after `on_click` after the `lea` of `tile-remove`, inside the function two unique slot
  calls from the tile. The id layout comes from the stack stores around that `lea` (tag 5 at 0,
  `0x18` at +0x10, name at +0x18, length 11 at +0x20), the translate from the slot call after a
  `mov rcx, imm64` hash, `on_click` the first slot call after the translate that calls something
  else, and `child` the slot call after it. Each is checked by decoding, not by bytes (2.0.101652
  copies with `mov ecx, n; rep movsq` and `mov edx, n` to a memcpy where 2.0.101321 used `push n;
  pop rcx; rep movsb`): `on_click` moves `rdx` to `rdi` and `rcx` to `rsi` for its first call and
  copies no more than the scratch; `child` multiplies by an element size, copies at least twice, all
  within the scratch. The button layout is read directly from the remove button's inline stores
  (`button_layout`): label at `+0x28`, handler at `+0x40` (zeroed by an immediate 0 or a zeroed
  register such as `xor eax, eax; mov [rsi+0x40], rax`), and `Trash` icon (`+0x50` in 0x58-byte
  buttons through 2.0.102204; `+0x60` with `danger: bool` at `+0x62` and an extra zeroed `Option<Rc>`
  at `+0x50` in 2.0.102276's 0x68-byte button, where actions is `0xeb73f5c`, the redirected call
  `0xeb744c1`, `on_click` `0xe96876a`, `child` `0x148dfdb7` and the bar still 0x2C8 bytes). It
  requires `upload-tile`. While Anonymise File Names is on, the detour builds a button with the
  remove button's id renamed `vibecord-file-name`, `TextLock` (617) and "Keep File Name" for a file
  to be anonymised or `Text` (615) and "Anonymise File Name" for one that keeps its name, pushes it
  into the bar and then the remove button, so it sits just before it. A click marks the file at once,
  fires `control`
  `file` with the opposite state and calls `Window::refresh`. The state comes
  from `query` `marks`, a feed that is fresh for a second, or the plugin's
  `anonymise_by_default` setting before the first answer. Seen live (December 2026, test
  server): both hooks installed, each tile showed the lock-text button just left of its bin, a
  click turned it into the plain text icon, and the message arrived with that file under its own
  name and the other anonymised, once the plugin decided at the send (Phoenix uploads on attach).
With `anonymise_by_default` off, both tiles showed the plain text icon, a click turned one into
the lock, and that file arrived under a random name (`mBDe3YA.txt`) and the other under its own.
On 2.0.101652 (December 2026, test server, a file pasted from the clipboard and removed unsent):
the switch drew left of the bin as `TextLock` (a `#` with a lock, Discord's locked-channel
glyph) and a click turned it into `Text` (a plain `#`).

## The text toolbar's code button (`hooks/code_block.rs`)

Selecting text in a `rich_text` field shows a toolbar (Bold, Italic, Underline, Strikethrough,
Quote, Code, Spoiler; `format_toolbar.rs`). Its inline buttons are kinds 0–5 of the markup
crate's style enum (Bold, Italic, Underline, Strikethrough, Code, Spoiler; Quote is `0xFF` and
goes elsewhere), and two functions read each kind's marker from a table of `&'static str`
pointers (`**`, `*`, `__`, `~~`, `` ` ``, `||`) and a byte table of their lengths:
`toggle(out: *mut Edit, text, len, anchor, head, kind)` (`0x16c91430` in 2.0.101321) wraps or
unwraps the selection and writes `Edit { capacity, ptr, len, start, end }` (a `String` of
Phoenix's allocator with the whole new text, then the new selection; `capacity == usize::MAX`
is no change), and `is_active(text, len, anchor, head, kind) -> bool` (`0x16c913a0`) tells the
toolbar which buttons to draw pressed.

`code-block-toggle` finds the toggle by its prologue and the two table `lea`s, and installs only
when the tables hold exactly those six markers, which also proves Code is kind 4.
`code-block-state` is the other `lea` of the marker table, checked against the state function's
tail, with its entry the last `mov rax, rdx; cmp rdx, rcx; ...` head within 0x80 bytes before.
While Code Block Button is on, kind 4 is handled in Rust: the selection is fenced as
`` ```<tag>\n…\n``` `` on lines of its own (a newline is added before or after when the selection
sits inside a line) and the returned selection is a caret right after the closing fence, so
Enter sends the block. `<tag>` is `language::detect` of the selection when the plugin's
`detect_language` setting is on (read with `plugin_switches::is_switched_on_now`), else empty: every
language has weighted signs (substrings, line prefixes, whole lines, line endings, a JSON parse),
a language that refines another (`typescript` over `javascript`, `cpp` over `c`) adds its base's
score only when one of its own signs shows, and a tag is used only when the best score is at
least 4 and beats the runner-up. A selection that is already fenced (the line before it is
`` ``` `` plus an optional tag of `[A-Za-z0-9_+#.-]`, and `` \n``` `` follows it), or that
includes its fences, is unfenced with its tag. The new text is allocated with Phoenix's
allocator, the one `frames.rs` resolves. Every other kind, and kind 4 with the plugin off, calls
the original. Seen live (December 2026, test server, composer only, nothing sent), before the
caret and the tag: `run cargo test now` with `cargo test` selected became
`run`, `` ``` ``, `cargo test`, `` ``` ``, `now` on five lines with the button pressed, and a
second click took the fences off.
With the caret and the tag (December 2026, same place): `fn main() { println!("hi"); }`
selected and clicked became `` ```rust ``, the code and `` ``` `` on lines of their own with no
selection left and the caret right after the closing fence; `hello there` got a bare fence; and
selecting the inside of a bare or a `rust` block and clicking took its fences off, tag included,
leaving the text selected.

## Member counts (`hooks/member_counts.rs`)

`MemberListView::render` (`0xdaa310a` in 2.0.102204, `0xe0f67b8` in 2.0.102276) populates the
top banner slot of `member-list-aside` (directly above `member-list-scroller`) by calling
`member_list_referral(out: *mut Option<AnyElement>, target: *const ReferralTarget, window, cx) ->
out` (`0xdaa1212` in 2.0.102204, `0xe0f3e63` in 2.0.102276). The 16-byte `ReferralTarget` holds
`{ tag: u64, id: u64 }`, where tag 0 is none, tag 1 is a server channel with `id` the guild id,
and tag 2 is a group DM with `id` the channel id; `Option<AnyElement>` is 32 bytes (`[out] == 0`
for `None`, two 16-byte moves from `into_any` for `Some`). `member-list-heading` is a 1×1
visually hidden screen-reader label, so the banner goes in the referral slot instead. Threads
skip `member_list_referral` and write `None` directly, so threads draw no banner.

`member-counts` finds `member_list_referral` as the unique function referencing
`member-list-referral-embed`, verified to save `rdi`/`rsi`/`rdx`, read `[rcx]`, read `[target]`
and `[target+8]`, compare against tag 2, write 0 and two 16-byte stores to `out`, and return
`out`. It builds its plain text line using `leyline::hosted::display::Heading` (0xC0 bytes) and
`ViewKit`:

- `Heading::into_any` (`0x151b52f0` in 2.0.102204, `0x16eb2a90` in 2.0.102276): the one function
  holding `leyline::hosted::display::Heading` with its length stored next to the `lea` and a
  non-zero copy size within `SCRATCH_BYTES`.
- `Div::child<Heading>` (`0xb7a881b`, `0xdaddadf`): the small (`<= 0x100` bytes) caller of
  `Heading::into_any`'s GOT slot that loads a `Location` and copies the `Div` size (`0x88`, read
  from `ViewKit`'s `flex_col`).
- `Heading::new(out, variant: u32, text: *mut SharedString) -> out` (`0x13eb0bb9`, `0x15962df5`):
  voted among leaf callees right before calls to `Div::child<Heading>` that return `rdi`, read a
  24-byte `SharedString` from `rdx`, and store `si` as `u16`.
- Typography variant: index of `body-xs/medium` (`13`) in the 5-word table starting at
  `heading-*` (`0x1ab2ad48`, `0x1ccadd18`).
- Muted colour (`field_offset 0x40`, tag `3`): found from the colour jump table of `Heading`'s
  style helper (`0x149a6750` and inlined in `0x14ddd940` on 2.0.102204; `0x16581f60` on
  2.0.102276), reached via `Heading`'s `dyn Fn` render wrapper and `Heading::render`, cross-checked
  against `Heading::new`'s default colour store (`1u32`) and `theme_colours::ThemeNames::field_of`
  for `text-muted` (`0xAD0`); all stylers found must agree on one `(field_offset, tag)`.
- `Div::flex_none` (`0x16281650`, `0x174d0cd0`): small function storing `1u64` at two adjacent
  words (`flex_grow`/`flex_shrink`) and `u32::MAX` (`Auto` `flex_basis`) on `style_mut` (verified
  against `ViewKit`'s `padding.style`), copying the `Div` size, so the banner keeps its height
  above the `size_full` scroller.

While Member Counts is off (`plugin_switches::is_on`), `target.tag != 1`, or the plugin has not
answered yet, the detour does nothing beyond calling the original. Otherwise it asks `query`
`member-counts` `counts <guild_id>` through `control_feed` (cached per guild, re-queried every
5 s while shown, redrawing the main window on change), formats `● N online  ○ M members` (or
whichever `show` keeps), wraps it in a padded `flex_none` `Div` with `Heading` set to `body-xs/medium`
and `TextColor::Muted`, and writes it into `out` (stacking it above any `Some` referral element in
a `flex_col` `Div` if the original returned one). Verified offline on 2.0.101652 through
2.0.102276; live check pending (`docs/VERIFICATION.md`).

## Channel typing (`hooks/channel_typing.rs`)

Phoenix's server channel list (`channel-list-box`) renders
`discord_desktop_channel_list::mana_list::ChannelListManaView` through a `leyline` retained
`VirtualList` whose row builder (`0xdb03628` in 2.0.102204, `0xe15a3c8` in 2.0.102276) is the
unique function referencing `ch-actions-line` (introduced in 2.0.101966; absent in 2.0.101321 and
2.0.101652). Its `rdi` argument (`&ChannelRowProps`) carries `channel_id: u64` (`[rdi+0xD8]` in
2.0.102204, `[rdi+0x110]` in 2.0.102276), spilled to a stack slot in the prologue and passed as
`rcx` to both the inner `"ch"` keyed id and the converged row's
`set_keyed_id(row_node, "row", 3, channel_id) -> row_node` (`0xdb04c38` in 2.0.102204,
`0xe15b984` in 2.0.102276), where both the with-actions (`channel-row`) and without-actions
(`sidebar-channel`) horizontal flex rows meet.

`channel-typing` redirects that `set_keyed_id` GOT call through `frame_entry!` and resolves its
retained-node helpers directly from the row builder and client:

- `new_node` (`0x14ff78f0` in 2.0.102204, `0x105b4cd0` in 2.0.102276) and `append(parent, child)`
  (`0xdab8e3f`, `0xe10ae17`), verified across the branch merge.
- Phoenix's own 216-byte animated `typing_dots(key: u64, colour: u32, size: f32, opacity: f32) ->
  node` (`0x14f448f0` in 2.0.102204, `0x16bbb710` in 2.0.102276), found uniquely from
  `typing-dots`, calling `new_node`, clamping opacity with `maxss`/`minss` against `1.0f`, and
  attaching custom `typing-dots` paint; called with `channel_id`, size `4.0` (scaled internally),
  and opacity `1.0`.
- Optional `flex_none`, `padding_left` (`4.0 * ui_scale`), `ui_scale` thread-local reader, and
  live `text-muted` colour read directly from the row builder's frame right after `set_keyed_id`
  (either the inline tagged-theme frame slots on 2.0.101966–2.0.102204 or the 53-byte leaf
  `theme_deref` call on 2.0.102276, falling back to `0x949ba4ff`).

The detour checks `plugin_switches::is_on` and watches `query` `channel-typing` `typing` via
`control_feed` (`TypingSource::due` locks only its own state and never reaches `nudge`, `fire`,
or `Feed::latest`, avoiding the worker `desk` deadlock). While channels are drawn, the worker
polls every 500 ms and triggers a main-window redraw only when the typing channel set changes; a
`null` answer (plugin off) stops watching and redraws only if marks were shown. Resolved cleanly
with zero missing parts on 2.0.101966 through 2.0.102276.

**That redraw does not reach the rows.** Seen live on 2.0.102204 (December 2026): the dots draw
right, but neither `Window::refresh` nor hovering runs the row builder again, only a change in
Phoenix's data for the row, so dots appear and leave late (`docs/BUGS.md`).

## What a real hook attaches to

Two facts from the earlier live runs steer the targets:

- **FreeType is cold.** The client exports and links FreeType (`FT_Get_Char_Index`,
  `FT_Load_Glyph`, `FT_Get_Advance`, `FT_Get_First_Char`) but calls none of them while rendering.
  GPUI shapes and rasterizes with Rust crates (`harfrust`, `read-fonts`, `swash`). Never target
  FreeType for render-path work.
- **Locking is futex-based.** `pthread_mutex_lock` is hit only during C-library init, because
  `parking_lot` and `std` locks use futex syscalls directly. Hot Rust paths are not reachable
  through libc pthread symbols.

So UI hooks attach to Phoenix's own GPUI render, paint and menu functions, found with the
`phoenix-hook-dev` skill and `vibecord-xref`. Phoenix calls most of its own functions through GOT
slots (`call qword ptr [rip+slot]`), so a function's callers are found through its slot, and
labels go through one translation function taking `(out, key, key_len, hash, &default)` where the
default is `{ text, len, 1, 0 }`. A hook on a hot path uses `InlineHook::install_with`, which sets
the trampoline before the patch goes live.
