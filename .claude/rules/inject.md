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
  as `(out: *mut [u8; 32], window, data, cx)` that writes the page view. While the page is
  borrowed the detour returns `(0, 0)`; otherwise it calls Phoenix's getter, so Phoenix Dev
  stays intact for staff. Returning vibecord's own builder here is how the page body will land
  (`docs/FEATURES.md`).
- `settings-sidebar-entry` patches the visibility closure (byte pattern, unique). For a
  candidate page it asks the original closure about every candidate whose body hook installed,
  records the borrowed page, and reports it visible. It refuses to install when no body hook
  installed, so a borrowed page can never show Phoenix's body under vibecord's name.

Seen live on a normal account: the row sits in Other between Developer and Log Out with the
Phoenix flame icon, and the page reads vibecord over an empty body. The staff path (Party Mode
borrowed, Phoenix Dev left alone) is covered by `borrows_the_first_candidate_phoenix_hides` and
waits on a live check (`docs/VERIFICATION.md`).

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
