# Roadmap

- **First run against real Phoenix.** The chain is verified with the fake upstream in `tests/end_to_end.rs` and with
  curl through the real launcher (`live-check` skill), not yet with Phoenix itself. Confirm that Phoenix accepts the
  trust bundle, decodes the raw-block zstd stream, and renders MessageLogger tombstones and edit history.
- **Multipart request bodies.** Messages sent with files may use `multipart/form-data` with a `payload_json` part;
  REST hooks only see JSON bodies, so ClearURLs, FakeNitro and AnonymiseFileNames miss those messages. Check what
  Phoenix sends, then parse `payload_json` (and file part names) in `exchange.rs`.
- **Concrete in-client hooks.** The `vibecord-inject` engine is built, tested and proven live (it has inline-hooked
  functions inside the running client, which stayed healthy, and the detour executed). `hooks::builtin()` holds only
  the `mutex-probe` diagnostic — replace it. Author the first real hooks with the `phoenix-hook-dev` skill: a vibecord
  entry in the settings sidebar (anchor `discord-desktop/src/nav/settings/user/footer.rs`) and message context-menu
  items (anchor `discord-desktop-chat/src/chat/context_menu.rs`). They must attach to GPUI render/menu functions
  located by pattern — FreeType and libc pthread symbols are confirmed off the hot path (`.claude/rules/inject.md`).
  `InlineHook::install_with` sets the trampoline before patching, which a hot hook needs. Each target needs live
  iteration against the client.
- **GPUI element construction and theming.** Once a hook runs inside a render path, build vibecord panels and
  decorations as GPUI elements and read Discord's design tokens; confirm each struct layout before relying on it.
- **Windows and macOS.** The shim is Linux-only. Windows needs DLL-proxy injection hooking `ws2_32`; macOS needs
  `DYLD_INSERT_LIBRARIES`, which the hardened runtime blocks unless the app is re-signed.
- **ETF gateway encoding** is relayed without plugins; bridge it if Phoenix ever switches from JSON.
- **Upstream gateway bandwidth.** The bridge asks Discord for an uncompressed gateway (READY is about 1 MB instead of
  about 150 KB on the wire); decoding upstream zstd-stream would remove that cost.
