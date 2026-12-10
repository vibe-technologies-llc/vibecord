---
name: phoenix-update
description: Use when a new Discord Phoenix build stops working with vibecord (client offline, TLS errors, plugins inert, gateway relayed without plugins) or when checking a fresh Phoenix release for compatibility.
---

# Responding to a Phoenix update

1. Build and run the probes: `cargo build --workspace && ./target/debug/vibecord doctor`. Each `FAIL`/`warn` names
   the assumption that broke:
   - `install`: layout changed. Inspect `~/.config/discord/phoenix-*/` and `discord-packaging.json`; adapt
     `crates/vibecord/src/phoenix.rs`.
   - `preload` or `dns`: the shim cannot redirect any more. Check `nm -D --undefined-only <binary> | grep -E 'getaddrinfo|connect'`
     and whether a resolver crate appeared. This needs a new interception approach, not a constant tweak.
   - `trust`: the client may pin roots or stopped reading `SSL_CERT_FILE`.
   - `gateway`: a new compression name. Add it to `DEFAULT_COMPRESSIONS` in `vibecord-surface` (users can bridge it
     immediately with `[surface.gateway_compressions]`) and, if the framing differs, a codec in `codec.rs`.
2. Read the endpoints the new build uses:
   `grep '"endpoints"' ~/.config/discord/phoenix/logs/libdiscord.log | tail -1`. New hosts go into the surface defaults.
3. For anything else, mine the binary: `strings -n 6 <binary> > /tmp/s.txt`, then look for crate paths
   (`ld_desktop_crates__<crate>-<version>`), gateway strings (`encoding=`, `compress`, `-stream`) and env names
   (`LIBDISCORD_`, `SSL_CERT`, `PROXY`). Strings are concatenated without separators, so grep for substrings.
4. Encode every new fact as a surface default plus a doctor probe, update `.claude/rules/surface.md`, and verify with
   the `live-check` skill.
