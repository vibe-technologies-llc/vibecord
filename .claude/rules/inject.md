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
  indirect when far) and restores it on drop.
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
closure before drawing a row per page with the page's title and icon. Several pages never show
for a normal user: Party Mode and Phoenix (Experience), the three Staff Only pages, and Phoenix
Dev (Other). vibecord **borrows Phoenix Dev** rather than adding a value to the enum: every
`match` on the enum stays valid, and its row sits in Other between Developer and Log Out.

- `settings-title` finds the page title function from the one `lea` of the
  `DESKTOP_PHOENIX_DEV` key, walks back to its prologue, reads its jump table to learn the
  borrowed page's id, and reads the translation function's address from the shared tail. The
  detour answers the borrowed page with the translation function called on vibecord's own key,
  hash and default text (`vibecord`), so the sidebar row and the page header both say vibecord.
- `settings-sidebar-entry` patches the visibility closure (byte pattern, unique) to report the
  borrowed page as visible. It refuses to install when the title hook could not resolve the
  page, so the row never appears under Phoenix's own name.

Both were seen live: the row shows with the Phoenix flame icon, clicking it selects the page and
the header reads vibecord. The body is empty, because the content dispatcher
(`host/section.rs`, a jump table on the same page id) asks a TypeId-keyed registry for a Phoenix
Dev page provider and release builds register none. That provider is the plug-in point for
vibecord's page (`docs/FEATURES.md`): the registry value is a pair whose second word is a
function returning a builder; the builder is called as `(out: *mut [u8; 32], window, data, cx)`
and writes the page view.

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
