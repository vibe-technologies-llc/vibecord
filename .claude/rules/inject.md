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
or struct layout. Every hook is a data-defined `Hook` whose `locate` **scans the live code for an authored byte
pattern** (`scan::Pattern`, `?` wildcards) rather than trusting an address. At startup the engine resolves each hook,
and a hook whose pattern no longer matches uniquely resolves to `NotFound`/`Ambiguous`, `verify` can reject a wrong
site, installation is wrapped in `catch_unwind`, and the outcome of every hook is written to `inject-status.json`.
A Phoenix update therefore disables the hooks it broke and leaves the rest — and `vibecord doctor` / `vibecord hooks`
name exactly which broke. The layer is on by default; `[inject] enabled = false` turns it off, and a launch without a client binary
skips it with a warning.

## Engine pieces

- `scan.rs`: `Pattern` (two-hex-digit bytes or `?`), `find_unique` (reports ambiguity), `find_all`.
- `image.rs`: `MainImage::current` reads `/proc/self/maps`, keeps the running executable's `r-xp` ranges, and
  `locate` scans them, treating a pattern found in two places as ambiguous.
- `hook.rs`: `Trampoline::build` steals ≥14 bytes of prologue, relocates them with `iced-x86`'s `BlockEncoder` (so
  RIP-relative operands and branches stay correct) and appends a **direct** jump back to the resumption point; the
  direct back-edge and a trampoline allocated within ±2 GB (`patch::reserve_near`) are what keep CET's indirect-branch
  tracking from faulting. `InlineHook::install` patches the target (5-byte rel jump when the detour is near, 14-byte
  indirect when far) and restores it on drop. `InlineHook::redirect_call` instead repoints one
  `call qword ptr [rip+disp32]` at a pointer slot allocated within ±2 GB, for hooking a single
  call site without touching the shared callee.
- `registry.rs`: runs every `Hook` with panic isolation and records a `HookReport`.
- `status.rs`: the JSON report the launcher clears before launch and the client writes; `doctor`/`hooks` read it.

## Loading contract

The shim's `boot.rs` registers an `.init_array` constructor that calls `vibecord_inject::init()` only when
`/proc/self/exe` equals `VIBECORD_INJECT_CLIENT` (the resolved main client binary), so Phoenix's helper processes,
which inherit `LD_PRELOAD`, never inject. `init()` is a no-op unless `VIBECORD_INJECT_STATUS` is set. The launcher
sets both only when `[inject]` is enabled and a client binary was found.

## Locating by string, not only by bytes

Code bytes shift between builds; translation keys do not. `MainImage::find_data` finds a byte
string in the executable's read-only segments, `lea_references` finds every
`lea r64, [rip+disp32]` in its code that points at a set of addresses, `code_before` returns the
code leading up to a site so a known prologue can be found backwards, and `readable` reads data
or GOT slots. A hook that can reach its target from a stable string (a translation key such as
`DESKTOP_PHOENIX_DEV`) does that first, and keeps byte patterns for code with no anchor. A short,
generic prologue is never enough on its own: the settings title prologue matches 79 functions.
`vibecord-inject` is built at `opt-level = 3` even in dev, because these scans run over the
whole 220 MB `.text` before Phoenix's `main`.

## The settings sidebar entry (`hooks/settings_page.rs`)

Phoenix 2.0.101321's user settings pages are a `u8` enum (32 values). The sidebar reads a static
table of six sections (General, Billing, Experience, Games & Apps, Staff Only, Other), each a
translation message plus a slice of page ids, and filters each slice through a visibility
closure before drawing a row per page with the page's title and icon. vibecord **borrows a page
Phoenix hides** rather than adding a value to the enum, so every `match` on the enum stays valid.
Which pages are hidden depends on the account: a normal account never sees Phoenix Dev, but a
staff account (or one with staff experiments, as the user's laptop has) sees Phoenix Dev with
Phoenix's own body. So the borrowed page is chosen at runtime from `CANDIDATE_KEYS`, in order:
Phoenix Dev (`DESKTOP_PHOENIX_DEV`, in Other), then Party Mode (`POGGERMODE`, in Experience),
taking the first one Phoenix's own visibility check hides. If both are shown, no row appears.

- `settings-title` finds the page title function from the one `lea` of `DESKTOP_PHOENIX_DEV`,
  walks back to its prologue and reads the translation function's address from the shared tail.
  Each candidate's page id comes from its key's `lea` inside the title function (Party Mode's key
  also occurs inside other strings, so only references inside the title function count) and the
  title's jump table. The detour answers the borrowed page with vibecord's own key, hash and
  default text, so the sidebar row and the page header say vibecord.
- `settings-body-phoenix-dev` / `settings-body-party-mode` redirect the provider call in that
  page's arm of the content dispatcher (`host/section.rs`; found from the one `lea` of
  `phoenix-switch-loading` and the `movzx`/jump-table pattern before it) through a pointer slot
  of vibecord's (`InlineHook::redirect_call`, which rewrites only the `call [rip+slot]`
  displacement). Every feature page draws its body through such a provider: the getter returns a
  `(data, build)` pair, `data == 0` means "draw nothing", and `build()` returns a builder called
  as `(out: *mut AnyElement, view, window, cx: &Context)` (the first word of `cx` is
  `&mut App`) inside Phoenix's `update_entity` of the `UserSettings` view. While the page is
  borrowed the detour returns vibecord's provider (`settings_view::provider`); otherwise it
  calls Phoenix's getter, so Phoenix Dev stays intact for staff. Both body hooks report
  `NotFound` unless the page view below resolved, so a broken view takes the row away rather
  than showing an empty page.
- `settings-sidebar-entry` patches the visibility closure (byte pattern, unique). For a
  candidate page it asks the original closure about every candidate whose body hook installed,
  records the borrowed page, and reports it visible. It refuses to install when no body hook
  installed, so a borrowed page can never show Phoenix's body under vibecord's name.
- `settings-icon` (`hooks/settings_icon.rs`) gives the borrowed page the `PuzzlePiece` icon.
  A page's sidebar icon comes from a 16-byte function, `movzx eax, dil; lea rcx, [table];
  movzx eax, word [rcx+rax*2]; ret`, over a 32-entry `u16` table indexed by page. Fourteen
  functions in 2.0.101321 match that pattern, so the one meant is the only match called directly
  within 0x60 bytes after a `call [slot]` whose GOT slot holds the title function (the sidebar
  asks for a page's title and then its icon). An icon id is the position of its name in
  Phoenix's space-separated icon name list, found by its start `A Accessibility Achievements `
  (Fire is 293, PuzzlePiece 506 in 2.0.101321). The detour answers the borrowed page with that
  id and calls the original for every other page.

## The page body (`hooks/settings_view.rs`)

The body is built from Phoenix's own GPUI functions, called in the order the Developer arm of
the content dispatcher calls them to draw its native "Developer Mode" switch row. `resolve`
finds that arm as the dispatcher arm holding the one `lea` of `set-devmode`, decodes it into
`Step`s (calls, RIP-relative `lea`s, `mov rdi, [mem]`), and `pick_arm` takes the functions by
position around the switch id, checked against two anchors: the plain translate must be the
one `settings-title` resolved, and the `lea` before the keyed wrapper must point at
`developer_mode`. Before the switch id: `div(out, &Location)` and two column styles. After it:
`Switch::new(out, id: &'static str, checked)`, translate, `label(out, row, text)`, a URL
conversion, the rich translate, `description(out, row, rich)`, a weak-handle getter,
`on_click`, `row_element(out, row)`, `keyed(out, id: &'static str, element, app)` and
`child(out, column, keyed)`. `into_any(out, column)` is the call that follows `div` with
`rdi` loaded from memory in any dispatcher arm (the empty-page arm). Every value moves through
out-pointers, so each step writes into a 4 KiB, 16-aligned scratch buffer; no struct size is
assumed.

- Labels are the 24-byte `{tag 0x18, ptr, len}` string the plain translate returns.
  Descriptions must come from the rich translate `(out, key, len, hash, &default, args,
  count)` called with no arguments: `description` reads its argument as a slice of 0x38-byte
  rich-text spans, and a plain string there aborts Phoenix with a garbage allocation size.
  Keys are `VIBECORD_PLUGIN_<ID>_NAME`/`_DESCRIPTION` with an FNV-1a hash, so Phoenix's catalog
  misses and the default text (`tag 1`, `&'static str`) is drawn. Ids and texts are leaked once
  per plugin, since every one of these takes `&'static str`.
- The row's click handler is an `Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>` that
  `on_click` stores at an offset read from its own code (the `mov [reg+D], rax` after the
  `lea` of its vtable; `D - 8` is the slot, 0x240 in 2.0.101321). `Switch::new` leaves it
  `None`, so vibecord writes a leaked `RcBox { strong: 1 << 40, weak, plugin index }` and a
  static vtable (`drop` a no-op, size 8, align 8, `call_once`/`call_mut`/`call` all `toggle`)
  there without dropping anything. The counts never reach zero, so Phoenix never frees memory
  its allocator did not hand out. `toggle` gets the new state by value and sends
  `set_enabled` over the control socket.
- Under each running plugin's row, each of its `bool` settings gets a switch row of its own
  (`switch_settings`), labelled with `setting_label` (the key in sentence case, as on the
  `/vibecord` panel) and described by the setting's description, under keys
  `VIBECORD_PLUGIN_<ID>_SETTING_<KEY>_NAME`/`_DESCRIPTION`. Its handler is the same leaked
  `RcBox` shape whose value points at a leaked `SettingTarget { plugin, key }`, with a second
  static vtable whose calls are `flip_setting`, which sends `SetValue`; either answer's
  `PluginView` replaces that plugin in the cached list by id. A plugin that is off shows no
  setting rows. Seen live: the rows draw like Phoenix's own, and a click flips the switch and
  lands in `config.toml`.
- The page is laid out in sections drawn with the heading Phoenix Dev's page uses for
  "Folders": the plain translate, then `heading(out, &text)` and `append(out, column,
  heading)`, the two calls after the translate that follows the one `lea` of
  `DESKTOP_PHOENIX_FOLDERS`. The first section, headed `Plugins · <on> of <total> on`, lists
  every plugin's switch row sorted by name; each running plugin with `bool` settings then gets
  its own `<Name> settings` section. Phoenix's column styles are flex flags with no gap, and a
  heading has no top margin, so a heading with a single space stands before each settings
  section as its spacing. Heading texts are leaked once per distinct text under
  `VIBECORD_PAGE_HEADING_<hash>` keys. Without the heading the page falls back to one column,
  each plugin row followed by its setting rows.
- The settings search filters the page. The sidebar keeps its query in the `UserSettings` view,
  but the page builder's `view` argument is a per-page entity, not that view, so the query is
  read where the sidebar reads it: `settings-search` hooks the function the sidebar calls
  directly after the `lea` of `user-settings-search` (two code sites reference the string; the
  one with the call is used). That function takes `(out, &UserSettings, cx)` and starts with
  `add rsi, <offset>` (0x188), copies the query into `[rsp+A]` and reads it with `as_str`
  (`call [slot]` right after `lea rdi, [rsp+A]`), returning `(ptr, len)` in `rax:rdx`. The
  detour calls `as_str` on the live field, keeps a copy of the query, and calls the original.
  A plugin matches when its name, id or description contains the query (case-insensitive) and
  then shows all its settings; a plugin matching only by settings (of any kind, so a plugin
  that is off can be found by them) shows just those. The first heading then reads `N plugins
  match “q”` or `No plugins match “q”`. Phoenix lists the vibecord row in search results when
  nothing else matches or when the Other section has a match (Log Out for "log"), but not when
  other sections match and Other does not ("cord" lists Account and others without it).
- The plugin list comes from the control socket (`Client::plugins`, 250 ms timeout), cached
  for two seconds so a change made on the `/vibecord` panel shows on the next render.
- A click redraws the page by itself: Phoenix re-renders the `UserSettings` view within a few
  milliseconds of `toggle` returning, and `draw` then reads the state `set_enabled` cached, so
  vibecord needs no redraw call of its own after a change made on the page. A redraw without
  input (a ticking value) still needs one. Phoenix's GPUI is Discord's fork `gpui-pre`, which
  caches views (`view/discord_cached.rs`); `App::notify` is inlined everywhere, but
  `Window::refresh(&mut Window)` is out of line in 2.0.101321: the 70-byte function matching
  `48 89 f8 48 8b bf ? ? ? ? 48 b9 ff ff ff ff ff ff ff 7f 48 39 4f 10 73 ? 0f b6 4f ? 80 c1 fd
  80 f9 fd 77 ? c6 80 ? ? ? ? 01 be 01 00 00 00 e9` (unique), whose borrow-panic `Location`
  names `gpui-pre/src/window/discord_invalidation.rs`. It sets the window's refresh flag and
  calls the invalidator's `set_dirty(true)`, which requests a frame. Whether that frame
  re-renders a cached view without a notify is unproven.

Seen live on a normal account: the row sits in Other between Developer and Log Out with the
puzzle-piece icon, and the page lists every plugin as a native switch row with its name and
description under the section headings; a toggle lands in `config.toml` and survives a
relaunch, and typing in the settings search narrows the open page keystroke by keystroke. The
staff path (Party Mode borrowed, Phoenix Dev left alone) is covered by
`borrows_the_first_candidate_phoenix_hides` and waits on a live check (`docs/VERIFICATION.md`).

## Opening links (`hooks/open_link.rs`)

Phoenix opens every link through one opener, a zero-sized closure kept as an
`Rc<dyn Fn>`, whose body is the only code referencing `the OpenURI portal didn't open a link`
(twice). It takes `(closure, url, url_len, token, token_len)` in `rdi`..`r8`, where `token` is
an optional `XDG_ACTIVATION_TOKEN` (null when absent), with no stack arguments. It checks the
scheme, then tries the opener commands (`xdg-open`, `gio`, `open`) and the OpenURI portal.
`open-link` finds it from that string and walks back to its prologue, which saves the four
argument registers and passes `(url, url_len)` straight to the scheme check; that prologue is
unique across the whole 2.0.101321 binary. The detour asks the plugins over the control socket
(`open_link`, 250 ms timeout) and calls the original with their link, or with Phoenix's own
when the socket fails, the link is not UTF-8 or no plugin changed it. The replacement lives
until the original returns, which is enough because the opener copies what it spawns.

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
