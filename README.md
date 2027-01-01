# vibecord

A client mod for **Discord Phoenix**, Discord's native Rust client, in the spirit of Vencord and
Equicord. It comes with 156 built-in plugins and optional end-to-end encrypted settings sync.

**Linux** supports network plugins and in-client features, including a settings page inside Discord.
**[Windows](#windows)** supports network plugins and a settings panel that appears over Phoenix
when you launch it through vibecord. Some features still require the Linux renderer hooks.

## How it works

Phoenix has no JavaScript layer to patch. The network layer is shared across platforms, and each
platform displays settings differently.

- **Network.** A local TLS proxy runs plugins on REST and gateway traffic. It generates an
  authority on your machine, constrains it to the configured domains and only directs Phoenix
  through the proxy. On Linux Phoenix gets its own trust bundle. Windows requires temporary
  trust for the current Windows user.
- **Injection (Linux).** An inline-hook engine loaded into the client draws what the wire cannot reach: a
  **vibecord** page in Phoenix's settings sidebar (vibecord's status, its in-client switch, and
  every plugin as a native switch with its own settings view), plus the in-client parts of
  plugins such as Call Timer or Platform Indicators. It is on by default. Setting `enabled = false`
  under `[inject]` in the config turns it off and leaves the network layer alone.
- **Panel (Windows).** The launcher uses Windows UI Automation to locate User Settings. It
  places a Win32 button below Phoenix and displays plugin settings in a WebView2 window
  over the content pane. This overlay uses the same plugin controls as Linux.
  It does not add a tab to Phoenix’s GPUI tree. The same `[inject]` switch controls the panel.

vibecord passes through traffic it does not understand. If a plugin panics, vibecord disables it
for the session and Discord keeps working. Run `vibecord doctor` to check compatibility after a
Phoenix update.

On Linux, hooks find their targets at startup by the strings they use and by what they do.
`vibecord hooks` shows which hooks attached. vibecord follows Discord through an update or
restart and retries without hooks if Discord crashes just after starting.

## Installing

You need Discord Phoenix, installed through the Discord launcher.

### The installer

`vibecord-installer` downloads the newest version that passed its checks, builds it on your computer
for your processor, and installs it. The first build takes a few minutes. It uses the Rust on
your system when that is recent enough, and otherwise downloads a private copy. Linux needs a C
linker (your distribution's `gcc` package) and Windows the Visual Studio C++ build tools.

Get it from the artifacts of the newest passing run under **Actions ▸ CI** (GitHub asks you to sign
in), or run it from a checkout.

```sh
cargo run --release -p vibecord-installer
```

With no arguments it opens a window. It also works from a terminal.

| Command | Does |
| --- | --- |
| `vibecord-installer install [--commit <sha>]` | Build and install the newest version, or one commit |
| `vibecord-installer back` | Go back to the version the installed one replaced, as the window's **Go back** does |
| `vibecord-installer check` | Show the installed and the newest version |
| `vibecord-installer uninstall` | Remove vibecord and its build files. Your settings stay |

On Windows, read [what starting through vibecord asks you to trust](#windows) first.

### Updates

An installed copy keeps itself up to date. While Discord runs it looks for a newer version every six
hours, builds it in the background at low priority, and installs it once you close Discord.
**Automatic updates** on vibecord's page in Discord's settings shows what it is doing, checks on
request and turns it off, as does `automatic = false` under `[update]` in the config.
`vibecord update` does the same from a terminal. A copy you built yourself is only replaced when you
ask for it. `vibecord update --back` returns to the version the last update replaced, and automatic
updates skip the one you left until a newer version passes its checks. Without a network,
`vibecord update` installs a build that is already finished.

### Windows

Building from a checkout needs 64-bit Rust for MSVC and the Visual Studio C++ build tools with a Windows SDK. Check that
Phoenix is installed under `%LOCALAPPDATA%\Discord\phoenix-<version>`. A standalone `app-*` folder
contains the Electron client and will be ignored. The panel needs the Microsoft Edge WebView2
Runtime. If it is missing, `vibecord doctor` warns and network plugins can still run.

The installer puts `vibecord.exe` in `%LOCALAPPDATA%\vibecord\bin`, and its **Start Discord** button runs
the command below. To install the CLI from a checkout instead, which gives a copy that does not update
itself, use PowerShell.

```powershell
cargo xtask install
vibecord doctor
```

**Quit Discord from the tray first.** Start it through vibecord each time you want plugins.

```powershell
vibecord run --temporary-trust
```

**Trust applies to your whole Windows user account.** Each run generates a new certificate
authority and asks Windows to add its public certificate to the
[current user's trusted roots](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certopensystemstorew).
Other apps under your account may trust it too. Check the thumbprint printed by vibecord against any Windows
prompt. The signing key stays in memory. The proxy accepts connections only from the Phoenix
it starts and the processes that Phoenix starts from its own folder. Discord's files, shortcuts and the Windows proxy settings stay as they were.
The authority expires after seven days. Restart through vibecord for longer sessions.

Keep the terminal open. Quit Discord normally and approve removal if Windows asks. After a
forced shutdown or a failed removal, run `vibecord doctor` with vibecord closed. If it reports
a leftover certificate, open `certmgr.msc` and check **Trusted Root Certification Authorities ▸
Certificates**. Remove only the `vibecord local interception authority` entry that matches the
reported thumbprint.

Open **User Settings**, scroll to **Phoenix**, then select **Vibecord** directly below it.
The button follows Phoenix as you scroll and leaves the next section heading to Discord.
It hides while searching or when there is too little space.
If the entry is missing, close Settings and use **Vibecord** in the title bar. Select a plugin
name for its settings. Press Escape to go back or close the panel.

| Feature | Windows behavior |
| --- | --- |
| Plugin settings | Search, filter and change plugins. The panel labels unsupported plugins **Linux only**. |
| Call Timer and Loading Quotes | The title bar shows elapsed call time or a short startup quote. |
| Platform Indicators | **Devices** shows presence for recent message authors when the plugin is enabled. Inline icons require Linux. |
| Read All | Enable it, restart Discord, then use **Read All** in the panel and confirm. |
| No System Badge | Requests removal of the taskbar overlay while enabled. |
| Who Reacted and Anonymise File Names | Use the Apps command for reaction lists and plugin settings for upload names. Inline avatars and per-file switches require Linux. |

The panel matches the dark theme. The `/vibecord` command and
`%APPDATA%\vibecord\config.toml` also work with the panel disabled. Plugin data and the sync
profile live under `%LOCALAPPDATA%\vibecord`. Plugin notifications are
shown by Windows and printed in the terminal. The
`vibecord hooks` command and menu entries are Linux only.
When Phoenix restarts itself, for an update for example, vibecord stays with the new client, and starts it
again if it came up without plugins. If the terminal says vibecord has stopped while Discord is open, quit Discord
and start it through vibecord again.

To run from source without installing, use `cargo run --locked -p vibecord -- run --temporary-trust`.
To remove the installed CLI, run `vibecord uninstall`, which also removes the entry that lets it show
notifications, then `cargo uninstall vibecord`. Your config and plugin data stay in place.

### Linux

To install from a checkout, with a current Rust toolchain:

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

You can turn plugins on and off and change their settings in any of these places.

- **Discord's settings ▸ vibecord** on Linux, drawn by the injection layer.
- **Vibecord** below **Phoenix** in User Settings or in the title bar on Windows.
- The **`/vibecord`** command in any chat, answered by vibecord itself.
- The configuration file shown by `vibecord paths`, one `[plugins.<id>]` table per plugin.

vibecord writes the config file only for a change you make in Discord or through sync, one key at a
time, and keeps your comments and layout. Older config files are migrated in place when a plugin or
setting changes shape.

Many plugins add entries to a message's **Apps** menu or new slash commands; their descriptions say
which.

| Command | Does |
| --- | --- |
| `vibecord run [-- <Phoenix args>]` | Start Discord through vibecord on Linux (the default command) |
| `vibecord run --temporary-trust [-- <Phoenix args>]` | Start Discord with plugins and the Windows panel |
| `vibecord plugins [<id>…] [--enabled]` | List plugins with their state, the settings in use and commands |
| `vibecord plugins enable` / `disable <id>` | Turn a plugin on or off, with Discord open (Linux) or closed |
| `vibecord plugins set <id> <key> <value>` / `reset <id> <key>` | Change a setting or put it back to its default |
| `vibecord doctor` | Check the installed Phoenix against vibecord's assumptions |
| `vibecord hooks` | Linux only. Show which hooks attached at the last launch. `--check` tries them on the installed Discord without starting it, `--retry` turns them back on after crashes held them back |
| `vibecord paths` | Show configuration and data paths for this platform |
| `vibecord install` / `uninstall` | Install or remove this copy. On Linux this also takes over or gives back Discord's menu entry and links |
| `vibecord update [--check]` | Build and install the newest version, or only look for one |
| `vibecord update --back` | Build and install the version the last update replaced |
| `vibecord sync login <server>` | Sign in to settings sync; also `status`, `now`, `exclude`, `include`, `devices`, `passphrase`, `logout` |

Set `VIBECORD_LOG` (an `EnvFilter`, such as `info,vibecord_proxy=debug`) for more output. Each
`vibecord run` also writes it to `vibecord.log`, keeping the previous launch's as
`vibecord.previous.log`; `vibecord paths` shows where both are.

## Settings sync

`vibecord sync` keeps plugin settings in step across your machines through a `vibecord-server` you
host yourself. You sign in with Discord; settings are encrypted on each machine with a passphrase
the server never sees, so the server learns nothing but your Discord user id. Setting up a server is
described in [docs/sync-server.md](docs/sync-server.md).

`vibecord sync devices` lists the machines signed in, and `vibecord sync devices revoke <id>` signs
one out. `vibecord sync passphrase` changes the passphrase; run it with `--enter` on every other
machine afterwards.

## Plugins

`vibecord plugins` prints the full description and every setting of each one. Plugins marked
*in-client* describe the Linux integration. See the [Windows feature table](#windows) for the panel equivalents.

**Privacy**

- **No Track** (always on): keeps analytics, metrics and crash reports on your machine.
- **Hide Client Mods** (always on): tells Discord no client mods are in use.
- **Silent Typing**: stops sending and showing your typing indicator, and can hide others'.
- **Clear URLs**: strips tracking parameters from links you send.
- **Anonymise File Names**: renames the files you upload, with a per-file switch to keep a name.
- **No Screenshare Preview**: uploads no thumbnail of your screen share.
- **Custom Idle**: stops Discord from setting you Idle on its own.
- **Ignore Activities**: keeps chosen activities or whole kinds of them off your status.
- **No RPC**: closes Discord's local RPC server, so no program on your computer can set an activity
  or read who is signed in (Linux).
- **Activity Editor**: rewrites the type, name, text and pictures of chosen activities.
- **Disable Cameras**: joins calls with your camera off.
- **Login With QR**: `/qr-login` approves another device's QR login, only after you confirm it.

**Messages**

- **Message Logger**: keeps deleted messages and earlier versions of edits in view, across restarts, with
  lists of what to log, an Edit History that marks what each edit changed, `/message-log` and Hide From Loggers
  for your own messages.
- **No Blocked Messages**: hides blocked (and optionally ignored) users' messages entirely.
- **Block Keywords**: hides messages containing words you list.
- **Client-side Block**: hides chosen people's messages, typing, voice and member list rows.
- **Content Warning**: puts words you list behind spoilers.
- **Sticker Blocker**: hides stickers you list.
- **Reply Ping Control**: always or never pings you for replies to your messages.
- **Silence Users**: chosen people's messages never ping or badge.
- **iLoveSpam**: shows messages Discord hides as likely spam.
- **No Reply Mention**: replies without a ping by default.
- **Silent Messages**: sends every message as `@silent`.
- **One Ping Per DM**: only the first unread message of a DM notifies you.
- **Unindent**: removes shared indentation from code blocks you send.
- **Normalize Message Links**: turns PTB, Canary and discordapp.com message links into discord.com.
- **Send Timestamps**: turns `<14:30>` into a Discord timestamp.
- **Text Replace**: rewrites text you send by your own plain or regex rules.
- **Polish Wording**: adds missing apostrophes, sentence capitals and a final full stop.
- **Write Upper Case**: capitalises each sentence you send.
- **Signature**: adds your signature under the messages you send.
- **Sed Edit**: `s/find/replace/` corrects your last message.
- **Message Burst**: a quick second message is added to your last one.
- **Split Large Messages**: sends a message over your length limit in several parts.
- **Better Forwards**: sends a refused forward as an ordinary message.
- **Fix File Extensions**: renames files such as `.mkv` so they show inline.
- **File Upload**: puts the files you attach on your own Zipline, S3 or WebDAV server, or nest.rip,
  and sends their links.
- **Plus Reacts**: `+:emoji:` reacts to the last message, `++` to the one above it.
- **Message Tags**: saves messages under a name and sends them with `/tag`, with placeholders.
- **More Kaomoji**: `/smug`, `/happy` and friends, like `/shrug`.
- **Fake Nitro**: sends emojis and stickers you cannot use as links.
- **Translate**: shows a translation under a message, from its context menu, and can translate what you
  send, through Google Translate or DeepL.
- **Auto Translate**: translates others' messages as they arrive, through Google Translate or DeepL.
- **Markdown Tables**: shows tables in other people's messages as aligned code blocks.
- **Unit Converter**: converts lengths, weights, temperatures and volumes in a message.
- **Valid Reply**: loads the message a reply points to when Discord left it out.
- **Valid User**: loads mentioned users the client has never seen.
- **Message Link Embeds**: previews the message a message link points to.
- **Show Me Your Name**: shows usernames next to nicknames.
- **Message Latency**: marks messages that took long to arrive, with how long (*in-client*).
- **User Messages Pronouns**: shows pronouns next to names.
- **Edit Users**: shows someone under a name of your choice, only to you.
- **Who Reacted**: avatars of the reactors next to each reaction (*in-client*), and a full list.
- **Hide Attachments**: hides a message's files and embeds until you show them again (also `/hidden-attachments`).
- **Hide Messages**: takes a message out of your view until Discord restarts.
- **Unsuppress Embeds**: brings back link previews someone removed.
- **Show Message Embeds**: previews for links that have none, shown only to you.
- **Blur NSFW**: hides files in age-restricted places behind a spoiler.
- **NSFW Gate Bypass**: lets the client show age-restricted channels Discord sends.
- **Summaries**: `/summaries`, Discord's own AI summaries of a channel, where a server has them.

**Message menu (Apps ▸)**

- **Tone Indicators**: what the `/j`, `/srs` or `/lh` in a message mean.
- **View Raw**: a message's text and JSON (also `/view-raw-channel` and `/view-raw-server`).
- **Media Links**: direct links to attachments, stickers and voice messages.
- **Reverse Image Search**: links to Google Lens, Yandex, SauceNAO and others.
- **View Icons**: full-size avatars, banners and server icons (also `/server-icons`).
- **Copy Emoji Markdown**: the markdown of every custom emoji in a message.
- **Copy User URLs**: the author's profile link.
- **Friends Since**: since when you and the author have been friends, with a friendship rank.
- **Mutual Group DMs**: the group DMs you share with the author.
- **Show Connections**: the accounts the author linked to their profile.
- **Permissions Viewer**: the author's roles and permissions here.
- **ReviewDB**: what people wrote about a user or server on ReviewDB (also `/server-reviews`).
- **Expression Cloner**: copies a message's emojis and sticker into the current server.
- **AutoMod Context**: the messages before an AutoMod alert.
- **Base64 Decoder**: the text hidden in a message's base64.
- **Copy Profile Colors**: the hex codes of the author's profile theme.
- **Copy Status URLs**: the links behind the buttons of the author's activity.
- **Find Reply**: a link to the first reply to a message.
- **Last Active**: a link to the author's newest message.
- **GitHub Repos**: the author's public repositories, from api.github.com.
- **Song Link**: a song's links on other services from api.song.link (also `/song-link`).
- **Repeat Messages**: posts a message again as you.
- **Ask AI**: asks an AI endpoint of your own about a message and the five before it.
- **Zip Preview**: the files inside a ZIP attachment.
- **Export Messages**: saves a message to a file, and `/export-friends` saves your friends list.
- **Voice Message Transcriber**: a voice message as text, from a transcription endpoint of your own.
- **Local Time**: the author's local time, from the zone you gave them with `/set-timezone`.

**Commands**

- **Server Info**: `/server-info`.
- **Google That**: `/googlethat`, a search link posted as your message.
- **Better Sessions**: `/sessions` and `/session-name`, and a notice about new logins.
- **Friend Invites**: create, list and revoke friend invite links.
- **Pause Invites Forever**: pause a server's invites with no end date.
- **Invite Defaults**: your own expiry, use limit and temporary membership for new server invites.
- **Status Presets**: `/status-save` and `/status-set`, custom statuses kept by name and set again
  for as long as you like.
- **Spotify Share Commands**: `/track`, `/album` and `/artist`.
- **Petpet**: `/petpet`, a GIF of someone's avatar being petted.
- **Jump To Top**: `/jump-to-top`, a link to a channel's first message, and `/jump-to` for its last
  message or a user's first or last one.
- **In Role**: `/in-role`, the members of a role.
- **Save Favorite GIFs**: `/favorite-gifs` counts your favourite GIFs and, on request, finds the dead ones.
- **Duplicate Category**: `/duplicate-category`, a category copied with its channels and permissions.

**Profiles and presence**

- **Steam Status Sync**: sets your Steam status when your Discord status changes, while Steam is running.
- **Platform Indicators**: which devices people are online from (*in-client*).
- **No Profile Themes**: draws others' profiles without their Nitro theme.
- **Hide Profile Cosmetics**: removes others' avatar decorations, nameplates, profile effects
  and server tags.
- **Fake Profile Themes**: reads and makes profile theme colours hidden in a bio.
- **USRBG**: shows profile banners set through USRBG.
- **UserPFP**: shows avatars submitted to UserPFP, animated ones too.
- **Global Badges**: adds other client mods' badges to profiles.
- **Decor**: shows avatar decorations picked in Decor.
- **Custom RPC**: an activity of your own on your profile.
- **Music Rich Presence**: your Last.fm or ListenBrainz scrobbles as your activity.
- **Media Rich Presence**: what you play on Jellyfin, Plex, Navidrome, AudioBookShelf, stats.fm
  or osu! as your activity.
- **Auto DND While Playing**: Do Not Disturb while you play a game.
- **Status While In Voice**: a chosen status while you are in a call.
- **Profile Sets**: `/profile-save` and `/profile-load` switch between saved names, bios and colours.
- **Show Song Name**: the song instead of the artist under people on Spotify.

**Voice**

- **Voice Channel Log**: `/voice-log`, who joined, left, muted or streamed in a voice channel.
- **Voice Stats**: the time you have shared voice with each person (also `/voice-stats`).
- **Voice Chat Utilities**: `/voice-move`, `/voice-mute`, `/voice-unmute` and `/voice-disconnect`
  for everyone else in your channel.
- **Exit Sounds**: plays a soundboard sound of your choice as you leave a voice channel.
- **Orbolay Bridge**: shows your call and its chat in the Orbolay overlay (not who is speaking).
- **Wait For Slot**: `/wait-for-slot`, a desktop notice when a full voice channel has room.
- **User Voice**: which voice channel a message's author is in, under Apps.

**Servers and notifications**

- **Read All**: `/read-all` and a Read All button under Home (*in-client*).
- **Relationship Notifier**: tells you when a friend removes you or you are removed from a server.
- **Message Notifier**: a desktop notice for every message from people you list.
- **Keyword Notify**: a desktop notice for your keywords, and `/keyword-log` for recent matches.
- **Bypass Do Not Disturb**: listed people, channels and servers still give a notice.
- **Ping Notifications**: desktop notices for friends, mentions and DMs.
- **Scheduled Messages**: `/schedule` sends a message later.
- **Voice Join Messages**: a line in a friend's DM when they join or leave voice.
- **New Guild Settings**: applies your notification settings to every server you join.
- **Clean Channel Names**: strips emojis and decoration from channel names.
- **Ignore Calls**: chosen people and group chats do not ring you.
- **Override Forum Defaults**: opens every forum in the layout and order you choose.
- **Greet Sticker Picker**: welcomes new members with the sticker you choose.
- **Member Counts**: a server's online and total members above its member list (*in-client*).
- **Channel Typing**: marks the channels where someone is typing (*in-client*).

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
plugins are off until you turn them on: Translate and Auto Translate (Google Translate or DeepL), ReviewDB, DeArrow, Music Rich
Presence (Last.fm or ListenBrainz), Media Rich Presence (your own Jellyfin, Plex, Navidrome or
AudioBookShelf server, api.stats.fm, or tosu on this machine), GIF Provider Switcher (Tenor or Giphy), USRBG, UserPFP (userpfp.github.io and
raw.githubusercontent.com), Global Badges (badges.equicord.org and the badge icons' hosts), Decor (decor.fieryflames.dev, which is sent the ids
of people you see), GitHub Repos
(api.github.com), Show Connections when its GitHub organisations are turned on (api.github.com), Song Link (api.song.link), Petpet (its frames from GitHub), Ask AI and Voice
Message Transcriber (the endpoints you set), File Upload (your own server, or nest.rip) and Save Favorite GIFs when asked to check (each
favourite's host). Clear URLs, on by default, fetches its rule list from GitHub once per
launch unless its `rules_url` is emptied.

## Developing

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

Every pull request runs these on Linux and Windows, with Clippy warnings as errors, and checks the
formatting with [rust-formatter](https://github.com/vibe-technologies-llc/rust-formatter).

[CLAUDE.md](CLAUDE.md) maps the crates and their invariants, `.claude/rules/` holds the design one
subject per file, and [docs/ROADMAP.md](docs/ROADMAP.md) indexes the open work.

## Disclaimer

Client modifications are against Discord's Terms of Service. Use vibecord at your own risk.

## License

vibecord is licensed under the [GNU Affero General Public License v3.0](LICENSE).
