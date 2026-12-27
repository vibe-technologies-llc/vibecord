# Code style

- **No comments, in any language.** `.claude/hooks/no_comments.py` enforces it for `*.rs` and
  `*.toml`: a `PreToolUse` hook rejects a Write or Edit that would leave one, and `--all` checks
  every tracked file. What a comment would say becomes a name, a type or an extracted function;
  design rationale goes into these rules files or `docs/`.
- **Paragraphs by kind.** Bindings together, then assertions, then the next bindings, a blank line
  between groups. Binding the subject of a test is its own paragraph. A preference, broken where
  following the data flow reads better.
- **Imports:** std/core/alloc, then external crates, then `crate`/`super`/`self`, merged to one
  `use` per crate. `rust-formatter .` enforces both (never `cargo fmt`); it drives nightly
  rustfmt, which is why the repo has no `rust-toolchain.toml` pin.
- **Edition 2024, no MSRV.** Edition comes from `[workspace.package]`; no manifest sets
  `rust-version`. Use let-chains, `#[unsafe(..)]` attributes and the other 2024 idioms.
- **Synchronisation uses `parking_lot`** (`Mutex`, `RwLock`); atomics stay `std`.
- **`ahash`** may replace the hasher only of a map or set whose keys are not attacker
  controlled. Everything keyed by wire data (snowflakes, hosts, route segments, header names)
  keeps the std hasher. Never introduce a hash map just to use it.
- **`unsafe` stays where it is needed**: the shim's FFI in `interpose.rs`, the `.init_array`
  entry in the shim's `boot.rs`, the hook engine in `vibecord-inject` (`patch.rs`, `hook.rs`,
  `image.rs`, `stored.rs`, `registry.rs`, `hooks/`), the `SIGTERM` forward in `launch/linux.rs`,
  and the Win32 calls under `launch/windows/` and in `phoenix/windows.rs`. Decisions are
  made in safe, unit-tested code and the `unsafe` side only converts. `unsafe_op_in_unsafe_fn`
  is denied workspace-wide.
- **Lints:** `[workspace.lints]` sets `clippy::all` to warn; every crate opts in with
  `[lints] workspace = true`. `cargo clippy --workspace --all-targets` stays clean, and an
  `#[allow]` sits on the narrowest item.
- **Stubs never panic.** No `todo!()` or `unimplemented!()`; an unbuilt path returns a specific
  error or fails open.
