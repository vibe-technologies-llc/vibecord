# vibecord

A client mod for **Discord Phoenix**, Discord's native Rust client, in the spirit of Vencord and
Equicord.

Phoenix has no JavaScript layer to patch, so vibecord works at two layers:

- **Network.** A local TLS-intercepting proxy sits between the client and Discord and runs plugins
  on REST and gateway traffic. Its certificate authority is name-constrained to Discord's own
  domains and never leaves your machine.
- **Injection.** An inline-hook engine loaded into the client adds a **vibecord** page to Phoenix's
  settings sidebar: vibecord's status and in-client switch, then every plugin as a native switch
  in a two-column grid, each with a view of its own settings.

vibecord never depends on offsets or symbols inside the Discord binary: hooks find their targets
by strings and byte patterns at startup, and traffic it does not understand is passed through
untouched. When a Phoenix update does break an assumption, `vibecord doctor` says which one.

Linux only for now.

## Plugins

Built in: No Track, Hide Quests, Hide Client Mods, Silent Typing, Message Logger, No Blocked Messages,
No Reply Mention, Clear URLs, Fake Nitro, Anonymise File Names, Experiments, View Raw,
Unit Converter, Translate, Media Links, Original Images, Relationship Notifier, Read All and Open In App.

Turn them on and off from the vibecord page in Discord's settings, the `/vibecord` command, or
`~/.config/vibecord/config.toml`. `vibecord plugins` lists each one with its state and settings.

## Building

Needs a current Rust toolchain.

```sh
cargo build --workspace --release
```

Build the whole workspace: `vibecord` loads `libvibecord_shim.so`, which must sit next to it.

To build and install in one step, run `cargo xtask install`: it builds `vibecord` and its shim in
release mode and runs `vibecord install` (add `--debug` for a debug build). Run it again after
pulling to update the installed copy.

## Using

Install Discord Phoenix through the Discord launcher first, then:

```sh
./target/release/vibecord doctor    # check the installed Phoenix against everything vibecord assumes
./target/release/vibecord run       # start Discord through vibecord
./target/release/vibecord install   # make Discord's menu entry start through vibecord
```

`vibecord uninstall` removes the installed copy and its menu entry, so Discord starts as before. Set `VIBECORD_LOG` (an `EnvFilter`, such as
`info,vibecord_proxy=debug`) for more output.

## Disclaimer

Client modifications are against Discord's Terms of Service. Use vibecord at your own risk.

## License

vibecord is licensed under the [GNU Affero General Public License v3.0](LICENSE).
