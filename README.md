# vibecord

A client mod for **Discord Phoenix**, Discord's native Rust client, in the spirit of Vencord and
Equicord. It comes with 84 built-in plugins, a settings page inside Discord's own settings, and
optional end-to-end encrypted settings sync between your machines.

Linux only for now.

## How it works

Phoenix has no JavaScript layer to patch, so vibecord works at two layers:

- **Network.** A local TLS-intercepting proxy sits between Phoenix and Discord and runs plugins on
  REST and gateway traffic. Its certificate authority is created on your machine, never leaves it,
  and is name-constrained to Discord's own domains, so it cannot vouch for any other site. Only
  Phoenix is pointed at the proxy; the rest of the system is untouched.
- **Injection.** An inline-hook engine loaded into the client draws what the wire cannot reach: a
  **vibecord** page in Phoenix's settings sidebar (vibecord's status, its in-client switch, and
  every plugin as a native switch with its own settings view), plus the in-client parts of
  plugins such as Call Timer or Platform Indicators. It is on by default; `[inject] enabled =
  false` in the config turns it off and leaves the network layer alone.

vibecord never depends on offsets or symbols inside the Discord binary. Hooks find their targets at startup by the strings they use and by what they do, and traffic vibecord does not understand is passed through
untouched. A plugin that panics is turned off for the session while Discord keeps working. When a
Phoenix update does break an assumption, `vibecord doctor` says which one and `vibecord hooks`
shows which in-client hooks still attach and what each missing one lacks. vibecord stays with Discord when it updates
and restarts itself, and if Discord crashes right after starting with the hooks, vibecord starts it again without them.

## Installing

You need a current Rust toolchain and Discord Phoenix installed through the Discord launcher.

```sh
cargo xtask install
```

This builds `vibecord` and its preload shim in release mode (`--debug` for a debug build), copies
them to `~/.local/share/vibecord/bin`, and points Discord's menu entry, its start-at-login entry and
`discord://` links at vibecord. Run it again after pulling to update the installed copy.
`vibecord uninstall` puts everything back, so Discord starts as before.

To run vibecord from the checkout without installing it, build the whole workspace (the shim has to
sit next to the binary):

```sh
cargo build --workspace --release
./target/release/vibecord doctor   # check the installed Phoenix against everything vibecord assumes
./target/release/vibecord run      # start Discord through vibecord; close Discord first
```

## Using

Turn plugins on and off and change their settings in any of these places:

- **Discord's settings ▸ vibecord**, drawn by the injection layer;
- the **`/vibecord`** command in any chat, answered by vibecord itself;
- `~/.config/vibecord/config.toml`, one `[plugins.<id>]` table per plugin.

vibecord writes the config file only for a change you make in Discord or through sync, one key at a
time, and keeps your comments and layout. Older config files are migrated in place when a plugin or
setting changes shape.

Many plugins add entries to a message's **Apps** menu or new slash commands; their descriptions say
which.

| Command | Does |
| --- | --- |
| `vibecord run [-- <Phoenix args>]` | Start Discord through vibecord (the default command) |
| `vibecord plugins` | List every plugin with its state, settings and commands |
| `vibecord doctor` | Check the installed Phoenix against vibecord's assumptions |
| `vibecord hooks` | Show each in-client hook and whether it attached at the last launch; `--check` tries them on the installed Discord without starting it, `--retry` turns them back on after crashes held them back |
| `vibecord paths` | Show where the config, key, trust bundle and control socket live |
| `vibecord install` / `uninstall` | Take over or give back Discord's menu entry and links |
| `vibecord sync login <server>` | Sign in to settings sync; also `status`, `now`, `logout` |

Set `VIBECORD_LOG` (an `EnvFilter`, such as `info,vibecord_proxy=debug`) for more output.

## Settings sync

`vibecord sync` keeps plugin settings in step across your machines through a `vibecord-server` you
host yourself. You sign in with Discord; settings are encrypted on each machine with a passphrase
the server never sees, so the server learns nothing but your Discord user id. Setting up a server is
described in [docs/sync-server.md](docs/sync-server.md).

## Plugins

`vibecord plugins` prints the full description and every setting of each one. Plugins marked
*in-client* need the injection layer.

**Privacy**

- **No Track** (always on): keeps analytics, metrics and crash reports on your machine.
- **Hide Client Mods** (always on): tells Discord no client mods are in use.
- **Silent Typing**: stops sending and showing your typing indicator.
- **Clear URLs**: strips tracking parameters from links you send.
- **Anonymise File Names**: renames the files you upload, with a per-file switch to keep a name.
- **No Screenshare Preview**: uploads no thumbnail of your screen share.
- **Custom Idle**: stops Discord from setting you Idle on its own.
- **Ignore Activities**: keeps chosen activities or whole kinds of them off your status.

**Messages**

- **Message Logger**: keeps deleted messages and earlier versions of edits in view, across restarts.
- **No Blocked Messages**: hides blocked users' messages entirely.
- **iLoveSpam**: shows messages Discord hides as likely spam.
- **No Reply Mention**: replies without a ping by default.
- **Silent Messages**: sends every message as `@silent`.
- **One Ping Per DM**: only the first unread message of a DM notifies you.
- **Unindent**: removes shared indentation from code blocks you send.
- **Normalize Message Links**: turns PTB, Canary and discordapp.com message links into discord.com.
- **Send Timestamps**: turns `<14:30>` into a Discord timestamp.
- **Text Replace**: rewrites text you send by your own plain or regex rules.
- **Message Tags**: saves messages under a name and sends them with `/tag`, with placeholders.
- **More Kaomoji**: `/smug`, `/happy` and friends, like `/shrug`.
- **Fake Nitro**: sends emojis and stickers you cannot use as links.
- **Translate**: shows a translation under a message, from its context menu, through Google Translate.
- **Unit Converter**: converts lengths, weights, temperatures and volumes in a message.
- **Valid Reply**: loads the message a reply points to when Discord left it out.
- **Valid User**: loads mentioned users the client has never seen.
- **Message Link Embeds**: previews the message a message link points to.
- **Show Me Your Name**: shows usernames next to nicknames.
- **User Messages Pronouns**: shows pronouns next to names.
- **Edit Users**: shows someone under a name of your choice, only to you.
- **Who Reacted**: avatars of the reactors next to each reaction (*in-client*), and a full list.
- **Hide Attachments**: hides a message's files and embeds until you show them again.
- **Unsuppress Embeds**: brings back link previews someone removed.
- **Blur NSFW**: hides files in age-restricted places behind a spoiler.
- **NSFW Gate Bypass**: lets the client show age-restricted channels Discord sends.

**Message menu (Apps ▸)**

- **View Raw**: a message's text and JSON.
- **Media Links**: direct links to attachments, stickers and voice messages.
- **Reverse Image Search**: links to Google Lens, Yandex, SauceNAO and others.
- **View Icons**: full-size avatars, banners and server icons (also `/server-icons`).
- **Copy Emoji Markdown**: the markdown of every custom emoji in a message.
- **Copy User URLs**: the author's profile link.
- **Friends Since**: since when you and the author have been friends.
- **Mutual Group DMs**: the group DMs you share with the author.
- **Show Connections**: the accounts the author linked to their profile.
- **Permissions Viewer**: the author's roles and permissions here.
- **ReviewDB**: what people wrote about a user or server on ReviewDB (also `/server-reviews`).
- **Expression Cloner**: copies a message's emojis and sticker into the current server.
- **AutoMod Context**: the messages before an AutoMod alert.

**Commands**

- **Server Info**: `/server-info`.
- **Better Sessions**: `/sessions` and `/session-name`, and a notice about new logins.
- **Friend Invites**: create, list and revoke friend invite links.
- **Pause Invites Forever**: pause a server's invites with no end date.
- **Spotify Share Commands**: `/track`, `/album` and `/artist`.
- **Petpet**: `/petpet`, a GIF of someone's avatar being petted.
- **Jump To Top**: `/jump-to-top`, a link to a channel's first message.

**Profiles and presence**

- **Platform Indicators**: which devices people are online from (*in-client*).
- **No Profile Themes**: draws others' profiles without their Nitro theme.
- **Fake Profile Themes**: reads and makes profile theme colours hidden in a bio.
- **USRBG**: shows profile banners set through USRBG.
- **Custom RPC**: an activity of your own on your profile.
- **Music Rich Presence**: your Last.fm or ListenBrainz scrobbles as your activity.
- **Auto DND While Playing**: Do Not Disturb while you play a game.

**Servers and notifications**

- **Read All**: `/read-all` and a Read All button under Home (*in-client*).
- **Relationship Notifier**: tells you when a friend removes you or you are removed from a server.
- **New Guild Settings**: applies your notification settings to every server you join.
- **Override Forum Defaults**: opens every forum in the layout and order you choose.
- **Greet Sticker Picker**: welcomes new members with the sticker you choose.

**Quests**

- **Hide Quests**: hides every quest and orb promo.
- **Questify**: hides the quests you do not care about, announces new ones, and can enrol in and
  auto-complete them. Auto-completing reports progress that did not happen, which Discord forbids.

**Media**

- **Original Images**: loads images at their original resolution.
- **DeArrow**: replaces clickbait YouTube titles and thumbnails.
- **GIF Provider Switcher**: fills the GIF picker from Tenor or Giphy.
- **Better GIF Picker**: opens the GIF picker on your favourites (*in-client*).

**Client**

- **Fix Discord**: fixes for Phoenix's own annoyances, such as unread bubbles for the DM you have
  open and a Home count that never clears (*in-client*).
- **Experiments**: unlocks the client's staff experiments and developer tools.
- **Always Trust**: no "do you trust this link" or dangerous download prompts (*in-client*).
- **Bypass Pin Prompt**: pins and unpins without a confirmation (*in-client*).
- **Open In App**: opens Spotify, Steam, Epic, Tidal and Apple Music links in their apps
  (*in-client*).
- **Replace Google Search**: sends Search with Google to another engine (*in-client*).
- **Code Block Button**: the toolbar's code button makes a fenced block (*in-client*).
- **No Middle Click Paste**: middle click no longer pastes the primary selection (*in-client*).
- **Call Timer**: how long you have been in the current call (*in-client*).
- **No Call Disconnect**: stays in a call when you are alone in it (*in-client*).
- **No System Badge**: no unread badge on the taskbar or dock icon (*in-client*).
- **Loading Quotes**: your own quotes on the loading screen (*in-client*).

### Outside services

Everything stays between Phoenix and Discord except where a plugin says otherwise, and those
plugins are off until you turn them on: Translate (Google Translate), ReviewDB, DeArrow, Music Rich
Presence (Last.fm or ListenBrainz), GIF Provider Switcher (Tenor or Giphy), USRBG, and Petpet
(its frames from GitHub). Clear URLs, on by default, fetches its rule list from GitHub once per
launch unless its `rules_url` is emptied.

## Developing

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

[CLAUDE.md](CLAUDE.md) maps the crates and their invariants, `.claude/rules/` holds the design one
subject per file, and [docs/ROADMAP.md](docs/ROADMAP.md) indexes the open work.

## Disclaimer

Client modifications are against Discord's Terms of Service. Use vibecord at your own risk.

## License

vibecord is licensed under the [GNU Affero General Public License v3.0](LICENSE).
