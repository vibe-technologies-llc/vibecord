---
paths:
  - crates/vibecord-inject/**
  - crates/vibecord-shim/src/boot.rs
  - crates/vibecord/src/crash_guard.rs
---

# Surviving a Phoenix update in the client

What each hook attaches to is in `inject.md`. This file is how hooks are found and kept safe when the
binary under them changes, which Discord does every few days.

## Why hooks broke

Every update recompiles the whole client. Byte patterns encode register allocation and instruction
choice, which change although the source did not. Functions get inlined, split or merged, and now and
then an anchor string disappears. So a hook is found by, in order of preference:

1. **What it names** (a translation key, a panic `Location`, an element id), then the **function
   holding it** with exact bounds, never "the last prologue before the string".
2. **What it does with its arguments and fields**, followed through registers: `first_call_of(code)`
   tells which arguments a function keeps (`keeps`) and which it passes on (`passes`) at its first
   call; layouts are read from the stores and loads that use them; `jump_tables` reads a `match`
   whatever its registers.
3. **A shape** (below), when the code has no anchor.
4. Plain bytes only for what no compiler would reorder (one `addss`, one `cmp imm`).

A hook that a shape alone identifies must also prove what the function does. The click on a masked
link crashed Phoenix 2.0.101989 because a prologue-only shape matched an unrelated function: a
prologue is never evidence.

An object vibecord builds for Phoenix to read takes its layout from the code that reads it, never
from a `#[repr(C)]` struct written for one build. A hook can install perfectly and still hand over
an object laid out for the last build, which no check on the hook's address sees (`task_layout.rs`,
`inject.md`).

## The pieces

- `functions.rs` reads `.eh_frame_hdr`, the unwinder's sorted table of every function, so
  `MainImage::function_at`, `functions_between`, `functions_holding(sites)` and `function_code` give
  exact starts and ends. Decoding from a true start is always in step, so nothing retries from
  sixteen starting bytes where the table is present. `asm::last_before` returns the site's own
  function when the prologue fits it, and otherwise searches only inside that function; it never
  walks into a neighbour.
- `shape.rs` parses an authored byte pattern into steps that ignore which callee-saved register is
  used, the length of the push run and the frame size, as long as one consistent mapping of
  registers explains the match (`find_shaped`, `locate_shaped`, `shaped_in`, `starts_shaped`).
- `parts.rs`: `resolve(..).part("the link opener")?` records what a hook could not find, with file
  and line. The status report carries it (`HookReport::missing`) and `hooks` and `doctor` print it,
  so a broken update names the part to repair instead of "pattern matched no code".
- `stored.rs` lays a client **file** out in memory the way the loader does, relocations applied, so
  `vibecord hooks --check [CLIENT]` resolves and installs every hook on a build that is not running
  (exit 1 when one is missing). `doctor` does the same when the installed build has not been
  launched yet. `fetch-client.sh` in the `phoenix-update` skill downloads the stable, ptb and canary
  clients, so a break is seen on canary days before stable gets it.
- `Located::NotInThisBuild` is for a place some builds do not have (the fifth copy of the member
  row); it leaves the hook out of the report rather than calling it broken.
- `registry.rs` refuses (`VerifyFailed`) to patch an address that is neither a call nor the exact
  start of a function. Only a hook whose `landing` is `AnyInstruction` (`settings-own-page`) may land
  inside a function, and then on the exact start of an instruction.
- `VIBECORD_INJECT_SCANS` hashes `functions.rs`, `image.rs`, `memo.rs`, `scan.rs` and `shape.rs`.

A change to any of these is checked against every client in `~/.cache/vibecord/clients`, comparing
the addresses with what they were before, not only the count: a wrong address installs fine.

## The crash guard (`crates/vibecord/src/crash_guard.rs`)

A hook that installs on the wrong code can kill the client. When Phoenix dies of a crash signal
within 60 seconds of a launch with hooks, vibecord records it in `inject-crashes.json` (the build,
the engine's fingerprint, the count), starts Phoenix again at once without the hooks and says so in
a desktop notification. After two such crashes of the same build the hooks stay off for it, until
Phoenix or vibecord changes or the user runs `vibecord hooks --retry`. A launch with hooks that lives
past the minute forgets earlier crashes. `hooks` and `doctor` say when hooks are held back. Seen
(December 2026) with a stand-in client that kills itself when given hooks: restarted without them,
held back at the third launch, used again after `--retry`.

## 2.0.102170 and canary 2.0.102180 (December 2026)

- **2.0.102170 (stable) moved code without changing what the hooks use.** All 51 install. The voice
  panel (the status text, the status row `0xecf9b10`, the roll `0xecf80a5`, the panel `0xecf869e` and
  its slide `0xecfb6f6`) is instruction for instruction that of 2.0.101989, 0x340 later. The panel draws
  its status through the hooked row; `0xf0e4a2f` calls the roll without it and was not followed.
- **2.0.102180 (canary) inlined small functions and stopped sharing others**, which broke seven hooks, each
  repaired to find its target by what it does (`inject.md`): `settings-icon` (the icon lookup
  is inlined), `svg-assets` (another prologue), `Window::refresh` (the invalidator is part of
  the window), which `page-links`, `masked-link-alert`, `code-block-toggle` and `call-timer-redraw` need,
  and `message-platforms` (`new` called through a thunk).
- `asm::decode_up_to` decodes from the exact start of the function holding a site. Decoding
  backwards from a guessed offset until it lines up misread canary's code, so no hook does it.
- Party Mode shares the dispatcher's common arm on canary builds from 2.0.102020, so `settings-body-party-mode` is
  `NotInThisBuild` there rather than broken. Where Phoenix Dev shares it,
  the old route has no page at all, and `settings-own-page` (`inject.md`) is what draws them.

Seen live on 2.0.102170 (a private X display): 51 of 51 hooks; the vibecord section with its icons, the
plugin grid, a plugin's view redrawing on a click and its back arrow; the Silent Typing button's own
icon. The canary build has only been through `hooks --check`.

## Canary 2.0.102276 (December 2026)

- **The settings hooks broke three ways.** `section.rs`'s panic `Location` is gone (the dispatcher
  is found by its loading ids), Phoenix Dev's page has no Folders string (the view kit falls back to
  `shaped.rs`), and the Folders heading is gone (`shaped.rs` now resolves
  `leyline::hosted::display::Heading` directly: `Heading::into_any` `0x16eb2a90`,
  `Div::child<Heading>` `0xdaddadf`, leaf `Heading::new(out, variant, &text)` `0x15962df5` with
  variant 7 `heading-lg/semibold` from table `0x1ccadd18`; `page_model::layout` also keeps Plugins,
  Themes and About separate even without headings). Party Mode is `NotInThisBuild`.
- **All remaining hooks repaired offline against 2.0.102276** (51 of 51 install; live checks in
  `docs/VERIFICATION.md`):
  - `download-trust` (`0x1b790280`): drops `push rbp` and passes `(rsi, rdx)` straight to the URL
    parser; now found by `.eh_frame_hdr` + out-pointer `-1` store.
  - `gif-picker-favourites-2` (render `0x12343c4d`, handler `0x122f4457`): event enum uses bit-63
    niche encoding (`btc rax, 63; test rbx, rbx; mov ecx, 0xe; cmovs rcx, rax`), `open_tile` arm 2
    reads index from `[rsi+8]`, tiles `+0x450`, page `+0x4d1`, favourites `+0x3f0`, `context`
    spilled to `[rsp+0x18]`.
  - `read-all-button` (`rail_item` `0xd10eed7`): Download Apps tile builder (`0xd0f9468`) now takes
    `Option<Box<dyn Fn>>` directly with 3-word state `[&unselected, window, model]`, kind `0x0b`,
    `into_any` `0x165786e3`, id lookup `0xd103ee8`; detour passes `ClickVtable::zero_sized`.
  - `silent-typing-button` (`0xeea7565` -> `0xe98c767`): composer converts its stack `Vec`
    (`[rsp+0x188]`) into a 4-word `IntoIter<AnyElement>` in `rsi` and calls `children(div, &mut
    IntoIter) -> div`; `attach_run` calls an out-of-line theme deref (`0x1743a4a0`) before
    `Svg::colour` (`0x174d4850`) and inlines `[rsi+0x1c8]` (leaving `theme_colours`'s inline frame
    read off, so `silent-typing-button` falls back to its dark-theme colours; platform icon status
    colours do not use that frame read and keep reading live `&Theme` offsets via
    `theme_colours::field_offset`). Unblocked `profile-platforms` (`0xc482856`, `id_at = 0x180`,
    5 reg args) and `active-now-platforms` (`0xd3d615b` -> `0x15b44cc8`, `key_at = 0xa8`, 4 reg
    args).
  - `message-platforms` (`0xeb45ed8` in `0xeb451fb`, container `0xeb44b90`, 3 items) and
    `message-platforms-2` (`0xeb470b1` in `0xeb4659e`, container `0xeb44ebf`, 4 items):
    `display:inline;margin-inline-end:0.25rem` is gone; containers now take 7 GP/stack args +
    `xmm0` (`[rsp+8]` is `&[HeaderItem; N]`, 16-byte tagged items: `node = 0`, `spacer = 1`,
    `none = 2`, item wrapper `0xeb47703`, name builder `0xeb43e3d`, message slots `+0x58` /
    `+0x38`); naked stub passes caller frame in unused `xmm1`.
  - `dm-list-platforms` (`0xc69a6c8` in `0xc6962b8`, `Div::child` `0x17fe6980`, `key_slot = 0xa8`)
    and `friends-page-platforms` (`0x107dee05` in `0x107de5b3`, `{}-username` `0x1078cc80`): badge
    places now resolve independently; DM identifies `avatar_builder` (`0x15baa767`, slot
    `0x1d716918`) directly without `friend-row-name`; Friends page moved to retained nodes
    (`FRIENDS_ROW_ACCESSIBILITY_LABEL_OPEN_DM` -> `-name-line` -> `{}-username`, `friend` at
    `[rsi+0x10]`, user id at `+0x0`, `&Theme` at `[rsi+0x28]`).
  - `upload-tile` (`0xee656a5`, 8 args / 2 on stack) and `file-name-toggle` (`0xeb744c1` in
    `0xeb73f5c`, `on_click` `0xe96876a`, `child` `0x148dfdb7`): `tile-media` moved into a packed
    helper (`0xecd629a`, reading `item` at `[rdi+0x100]`); outer `tile` is found from
    `tile-remove`'s sole callers (`0xeb73f5c` <- `0xeb73db7` <- `0xee656a5`) and verified to pack
    `rsi` at `[args+0x100]` before reaching `0xecd629a` (`0xeb0ad76` -> `0xeb0d647` -> `0xecd629a`).
    Button grew from `0x58` to `0x68` bytes (`handler` zeroed via `xor eax, eax; mov [rsi+0x40],
    rax`, extra `Option<Rc>` at `+0x50`, `icon` `u16` at `+0x60`, `danger` `bool` at `+0x62`).
- Its dispatcher (`0xb9130ac`, table `0x1ae9dd8`) leaves only pages 6, 7, 12, 21, 25 and 30 an arm
  of their own. Phoenix Dev (25) is one, but the section draws through
  `settings-own-page` at `0xb913254` (`0xafe6c91` on 2.0.102204). To try the old route on a build
  that does not need it, check a copy of the client whose shared arm loads another stack slot.
- Compared offline with 2.0.102204 and matching: the switch, label, description, row, child,
  `into_any`, `div` and flex code, the switch's checked byte, click slot and field size, the click
  handler's vtable slot, the translate calls' arguments, the dispatcher arm's provider protocol, the
  view wrapper, the title and search prologues and the section table's layout.
- The client run with `HOME` elsewhere kept its profile in `$XDG_CONFIG_HOME/discord-phoenix`.

Run signed out on it (a private X display): the login screen, 38 hooks, no crash. Nothing signed in.

## How a hosted settings page is drawn (2.0.102204, 2.0.102276)

Traced in the running client and confirmed statically across 2.0.101321–2.0.102276. A page with an
arm of its own is drawn by the `PageContent` view, whose render updates the `UserSettings` entity,
which calls the content dispatcher. A hosted page never renders `PageContent` and never reaches the
dispatcher: `UserSettingsFrame` holds a `HashMap<Page, Rc<dyn Factory>>` of hosted page overrides
(`+0x38` on 2.0.101652–2.0.102204, `+0xe8` on 2.0.102180/2.0.102276) alongside its `FrameHost`
(`+0x80` / `+0x130`). In its `us-sidebar-native` render body (`0xb0fa24a` on 2.0.102204,
`0xb9f9f55` on 2.0.102276), it calls `contains_key(&overrides, &page)` (`0xb0fa43b` / `0xb9f9fe3`;
a 20-byte by-value wrapper on 2.0.101321) and then `host.should_use_fallback(page, cx)` through the
host vtable (`+0x30` / `+0x38`). When `contains_key` returns `false`, it clears any cached hosted
page and calls `host.build_page_area(page, cx)`, which builds `frame::PageArea` -> `PageContent` ->
content dispatcher, where every page `0..31` still has a jump-table entry (even hosted ones, pointing
at the shared catch-all arm). From 2.0.102180 on, `UserSettingsFrame<GuildSettingsSection>` (server
settings) emits a second `us-sidebar-native` render body (`0x1066c695` on 2.0.102180, `0x115ad009`
on 2.0.102276); following calls only from the non-generic `UserSettingsFrame` type name selects the
user settings frame uniquely. `settings-hosted-pages` redirects that `contains_key` call site to
return `false` for borrowed pages (`role_of(page).is_some()`), making hosted pages eligible in
`slot_preference` so `settings-section-arms` can answer them (`docs/VERIFICATION.md`).

## 2.0.101989 (December 2026)

Addresses to start from next time; nothing in the code depends on them.

- **Settings pages are moving to a hosted path.** Sixteen pages share one catch-all arm of the content
  dispatcher (`0xafe4491`, table `0x19633b8`, the arm `0xafe49aa`; pages 1, 2, 3, 4, 5, 8, 10, 11, 14–19,
  27, 29, against eight pages in 2.0.101652) and their pane never calls it, so a vibecord page
  borrowed there draws nothing. A page is borrowed only when its arm is its own
  (`PageSet`, `pages_with_an_arm_of_their_own`). That rules out PhoenixSwitch (16): the two-page
  staff account gets Plugins on 0 and About on 13. Canary 2.0.102020 moved 13, 22, 26 and 28 as
  well, which leaves that account one combined page (`docs/FEATURES.md`).
- The dispatcher is found from the `Location` of `src/nav/settings/user/host/section.rs`;
  `phoenix-switch-loading` is gone.
- **Every in-app link goes through one router**, `open_url(url, len, window, app)` (`0x1563ab00`,
  about a thousand callers): it asks an app-global handler (`+0x28` of its vtable) and otherwise
  jumps to the platform opener `(app, url, len)` (`0x1625c000`). Two siblings have the same body up to
  the vtable entry; the router is the one that ends by jumping through a slot with its own `app`,
  `url` and `len`. 2.0.101652 has the router too but also calls the opener under it directly, so
  `UrlOpener::Spawning` is tried first and `Routed` is for builds where it is gone.
- Two switch description setters exist: the plain one (`0x14d85be0`) and one that attaches a fixed help
  link (`0xaf5ea35`, more call sites). A setter that takes the address of a vtable brings its own
  link handler and is never voted for; with it, a plugin's **Settings** opened a Discord help page.
- The link opener (`0x132fe6ec`) takes a sixth argument in `r9`, passed on unchanged.
- The member row has four builders (`0xda7bc0a`, `0xda7ebb6`, `0x1143d443`, `0x11440376`), so there are
  up to six `member-list-platforms` hooks and four `message-platforms`.
- The attachment button maker is inlined; the button (0x58 bytes, label `+0x28`, handler `+0x40`,
  icon `+0x50`) is laid out from the remove button's own stores (`button_layout`).
- The Active Now name is filled in place (`inlined_card_name_call`, user at `+0xA8`), and 2.0.102020
  addresses the profile name's id with `lea rsi, [copy+0x180]` where others use `add rsi, 0x180`.
- The message menu's item is 0x220 bytes, its text at `+0x18`/`+0x20` of the menu state, the message
  id at `+0x98` and the channel at `+0x90`.
- `Bounds::contains` (`0x1666c120`) compares with `ucomiss` instead of integers, so it is known by the
  six floats it reads and by calling nothing. The mouse position is at `Window+0x4300`, the window id
  at `+0x3978`.
- Others: title getter's list check `0x17393de9` with the trusted-list getter `0x1738afdf`, own typing
  `0x17e8bad0`, idle-call decision `0x17c76f90` called at `0x1799cbd2`, voice status row `0xecf97d0`
  (found by `rtc-popout-anchor`), rail item `0xca87cfe`, Download Apps builder `0xcaa2d9c`, message
  headers `0xe7134d2` and `0xe71438b`, message menu `0xe9b692a`, profile name `0xbbe2985`.

Seen live on it (December 2026, the staff account, a private X display): 50 of 50 hooks; the
vibecord section with Plugins and About and Staff Only under it; the grid, its search bar, a plugin's
view with its back arrow and a choice row saving; page links redrawing at once; a masked link opening
with no dialog and an ordinary link opening; deleted messages; the message menu's entries; the
file-name switch; the Silent Typing button turning typing on and off in `config.toml`; no typing dots
of the user's own; platform icons in the theme's do-not-disturb red in the member list and on a
profile popout; the code button fencing a selection; the call timer counting in a voice channel.
What is left is in `docs/VERIFICATION.md`.
