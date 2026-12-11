# Features

## In-client integration

- [L] **Plugin settings on the vibecord page.** The page lists every plugin with a native switch
  row; its settings are still edited on the `/vibecord` panel. Add a native row per setting from
  `PluginView::settings` (`kind` gives `bool`, `integer { min, max }`, `text`,
  `choice { options }`): a switch row for `bool` the way plugins get one today, and a select and a text field built
  from Phoenix's own GPUI functions, found with `vibecord-xref` from a settings page that draws
  each one, with their change handlers swapped for vibecord's the way `on_click`'s slot is. A
  change goes through `Request::SetValue`. A faulted plugin should say so on its row. **Done
  when** every setting of every plugin can be changed on the vibecord page, the change lands in
  `config.toml`, takes effect in the running session, and shows after a relaunch.
- [L] **Keep a file's own name from the composer.** AnonymiseFileNames renames every upload while
  it is on. Add a toggle next to the remove (X) button on each attachment tile in the composer, as
  Equicord's AnonymiseFileNames does, drawn with Phoenix's own icon-button functions found from
  the tile's remove handler (`REMOVE_ATTACHMENT` and the attachment-utilities strings are the
  first anchors to try). The click goes over the control socket as a plugin-addressed request (a
  new `Request` variant routed to a new `Plugin` hook, so later in-client controls reuse it)
  naming the file by `filename` and `file_size`, which is what `POST channels/*/attachments`
  carries in `files[]`; the plugin leaves a marked file's name alone in that request and the send
  that follows, and forgets the mark once used or after a few minutes. Add an
  `anonymise_by_default` setting (default on) so the toggle can opt files in instead. **Done
  when** a file toggled off in the composer arrives in the test channel under its own name while
  the other files of the same message are anonymised, and `vibecord hooks` shows the hook on.
- [M] **Open the GIF picker on favourites.** After Equicord's BetterGifPicker. Phoenix's
  picker (`gif-picker-page`) opens on its trending and category view; open it on the
  favourites category instead, found from the picker's category keys
  (`GIF_PICKER_RESULT_TYPE_TRENDING_GIFS`, `FAVORITE_GIF_CATEGORIES_*`) and the state the picker
  starts with. A `keep_open` setting keeps the picker open after a GIF is sent. **Done when** the
  GIF picker opens straight on the favourites and `vibecord hooks` shows the hook on.
- [M] **Call timer.** After Equicord's CallTimer. Show how long the current call has lasted in
  the voice panel's status line, the way the settings row renames a page: answer the
  translation of `CONNECTION_STATUS_VOICE_CONNECTED` with the label plus the elapsed time
  (`stopwatch` format, seconds behind a setting). The proxy knows when the call started from
  the user's own voice state (the op 4 command and `VOICE_STATE_UPDATE`), restarts it on a
  channel change, and serves it over the control socket. The panel must redraw once a second or
  minute with no input behind it: try the out-of-line `Window::refresh` recorded in
  `.claude/rules/inject.md` first, timed with log markers rather than screenshots, and fall back
  to notifying the panel's view if a refresh does not re-render a cached view. **Done when** the
  voice panel shows the elapsed time while connected, it ticks without the pointer moving, and
  it restarts after moving to another channel.
- [M] **Top-level entries in the message context menu.** Plugins' message commands reach Phoenix
  only under **Apps ▸** today. Put them at the top level of the message menu (anchor
  `discord-desktop-chat/src/chat/context_menu.rs`) the way the settings row was added: borrow an
  existing item or provider rather than extend an enum, and prefer string anchors over byte
  patterns. **Done when** each running plugin's message commands appear at the top level of the
  menu and run, and `vibecord hooks` shows the hook on.
- [M] **Open links in their own apps.** After Equicord's OpenInApp. Phoenix opens links through
  the OpenURI portal with an `xdg-open` fallback (`the OpenURI portal` in its error strings), so
  hook the function that hands a URL to them, found from that string, and rewrite Spotify,
  Steam, Epic, Tidal and Apple Music web links to their app URIs before they leave. The rewrite
  is a pure, unit-tested function; a plugin with one `bool` per service owns the settings and
  the hook reads them over the control socket. **Done when** clicking an `open.spotify.com`
  track link in Phoenix opens it in the Spotify app, and a link to any other site still opens
  in the browser.
- [M] **Skip the link and pin confirmations.** After Equicord's AlwaysTrust and
  BypassPinPrompt. Phoenix asks before following a masked link
  (`MASKED_LINK_ALERT_V2_WARNING_WEBSITE`) and before pinning (`PIN_MESSAGE_BODY`). Hook the
  decision to show each prompt, found from those keys, and take the confirm path directly,
  each behind its own setting. **Done when** a masked link opens and a message pins without a
  prompt, and turning the setting off brings the prompt back.
- [L] **GPUI theming and message decorations.** The vibecord page shows a hook can run inside
  a render path and build native elements (`hooks/settings_view.rs`). Draw decorations the wire
  cannot express (MessageLogger's red is an `ansi` code block today, so deleted text loses its
  formatting) and read Discord's design tokens, confirming each struct layout live before
  relying on it and keeping layouts out of fixed offsets (`.claude/rules/inject.md`). **Done
  when** a deleted message keeps its markdown and is tinted with Discord's danger colour by an
  in-client hook.
- [L: blocked GPUI theming and message decorations] **Who reacted.** After Equicord's
  WhoReacted. Draw the avatars of the first few reactors beside each reaction, clickable to
  their profile. Reactors come from `MESSAGE_REACTION_ADD`/`REMOVE` while vibecord runs, and for
  older reactions from the reactions route (`/reactions/`) Phoenix's own reactor list uses,
  fetched once per message on first draw and capped so it never floods Discord. **Done when**
  reactions in the test channel show their reactors' avatars, including reactions added before
  the launch, and a new reaction adds its avatar at once.
- [L: blocked GPUI theming and message decorations] **Platform and latency badges.** After
  Equicord's PlatformIndicators and MessageLatency. The data is on the wire: `client_status`
  in `PRESENCE_UPDATE` and READY presences gives each user's desktop, mobile and web state, and
  the proxy can time each `MESSAGE_CREATE` against its snowflake more exactly than the client.
  A plugin keeps both and serves them over the control socket; the decoration draws a platform
  icon by the author's name and a latency mark when a message arrived late. **Done when**
  messages and the member list show each author's platforms and a delayed message shows its
  delay.
- [L: blocked GPUI theming and message decorations] **Typing in the channel list.** After
  Equicord's TypingIndicator. `TYPING_START` dispatches name the channel and user; draw a
  typing mark on each channel row someone is typing in, muted channels excluded by a setting.
  **Done when** a channel other than the open one shows the mark while someone types there.
- [L: blocked GPUI theming and message decorations] **Member counts.** After Equicord's
  MemberCount. Online and total counts come from `GUILD_MEMBER_LIST_UPDATE` and the guild's
  `approximate_member_count`; show both at the top of the member list. **Done when** the member
  list of a guild shows its online and total counts and they follow joins and leaves.

## Plugins

Network-layer plugins, after the Equicord plugins worth carrying over to Phoenix.

- [M] **Requests a plugin makes itself.** Plugins can only rewrite or answer the traffic that
  passes them; several entries below need to fetch something of their own (a CDN file, a
  translation, an `ack-bulk`). Give the plugin API a way to ask the proxy for an outbound
  request and get the result back asynchronously, with interactions answered as deferred until
  it arrives, requests to Discord sent with the session's own headers, and anything else sent
  without them. Plugins declare only message commands today; add chat-input commands to
  `PluginMeta` here too. **Done when** a test plugin's message command answers from a
  fake-upstream fetch in `tests/end_to_end.rs`.
- [S] **Hide quests.** After Equicord's Questify. Phoenix carries the quest UI (`/quests`
  routes, orbs, account-panel and member-list promos). From a `VIBECORD_LOG` run, list the quest
  routes it calls, answer them locally with empty results, and record them in
  `.claude/rules/surface.md`. **Done when** no quest promo shows in the account panel or member
  list and no quest request reaches Discord.
- [M] **RelationshipNotifier.** Tell the user when a friend removes them, a friend request is
  cancelled, they are removed from a guild or a group DM: `RELATIONSHIP_REMOVE`,
  `GUILD_DELETE` without `unavailable`, and `CHANNEL_RECIPIENT_REMOVE` for the current user.
  Notify through the desktop's `org.freedesktop.Notifications` (pure-Rust D-Bus). For removals
  while offline, keep a versioned snapshot of friends, guilds and groups in the data directory
  and compare it with each READY. **Done when** a removal made from another client while
  Phoenix runs, and one made while it is closed, each produce a notification naming who or
  what.
- [M: blocked Requests a plugin makes itself] **Keep MessageLogger's log across launches.**
  After Equicord's MessageLoggerEnhanced. Save deleted and edited messages to a versioned store
  in the data directory, with the images of deleted messages, and list a channel's log from a
  slash command. Find out first whether the CDN still serves an attachment just after its
  message is deleted; if it does not, images are saved when they arrive, behind a size cap.
  **Done when** a message deleted before a relaunch is still listed after it, with its image.
- [M: blocked Requests a plugin makes itself] **Mark everything read.** After Equicord's
  ReadAllNotificationsButton. A slash command builds `POST read-states/ack-bulk` (Phoenix uses
  the route) from the read states in READY and each channel's last message id. **Done when**
  running it clears every unread badge and the badges stay clear after a relaunch.
- [M: blocked Requests a plugin makes itself] **Translate.** After Equicord's Translate. An
  **Apps ▸ Translate** command answers with the message translated into the chosen language.
  The text goes to a third-party service, so the plugin is off by default and its description
  names the service. **Done when** a message in another language comes back translated in the
  client.
- [S] **Convert units.** After Equicord's UnitConverter. An **Apps ▸ Convert Units** command
  finds lengths, weights, temperatures and volumes in a message and answers with them in the
  user's system (metric or imperial). The parser is pure and unit-tested. **Done when** a
  message with imperial units comes back converted in the client.
- [M: blocked Requests a plugin makes itself] **Media links and file contents.** After
  Equicord's CopyStickerLinks, VoiceDownload and CopyFileContents. An **Apps ▸ Media** command
  answers with the direct CDN links of a message's attachments, stickers and voice message, and
  the contents of small text attachments in code blocks. **Done when** each kind of media in a
  test message yields a working link and a text file shows its contents.
- [M] **Original-quality images.** After Equicord's FixImagesQuality. Phoenix loads images from
  `media.discordapp.net` with resize parameters. Confirm the URL shape it asks for, then
  intercept the media proxy host (a surface entry and a name constraint, only while the plugin
  is on, since every image then passes the proxy) and drop the resize parameters, with a
  `doctor` probe for the shape. **Done when** an image in chat loads at its original resolution.
## Launching

- [S] **Start with the desktop session through vibecord.** Phoenix has its own autostart module
  (`discord-desktop-platform/src/autostart/`), which writes an entry that starts the client
  without vibecord when the user turns on opening Discord at login. Turn the setting on in a
  vibecord run, see which file Phoenix writes under `~/.config/autostart/`, and have
  `vibecord install` point that entry at the installed copy too (keeping Phoenix's own
  arguments, such as starting minimised), with a `doctor` probe for the file name. **Done when**
  logging in starts Discord with `vibecord hooks` reporting this launch, and `vibecord uninstall`
  leaves Phoenix's own entry as Phoenix wrote it.
- [M] **Hand a `discord://` link to the running client.** While vibecord's Phoenix runs, a
  second `vibecord run` (a link clicked in the browser, the menu entry again) exits without
  starting anything and drops its arguments, because Phoenix runs a second instance instead of
  forwarding (`.claude/rules/launch.md`). Find how Phoenix passes a link between its own
  instances (its single-instance lock and `slot` strings are the first anchors) and send the
  link that way, or through a control-socket request the in-client code acts on. **Done when**
  clicking a `discord://` link in a browser while Discord runs through vibecord opens it in the
  running client and no second client starts.

## Platforms

- [L] **Windows.** The shim is Linux-only. Windows needs DLL-proxy injection hooking `ws2_32`'s
  resolver and `connect`, plus a way to make the client trust the per-launch authority. **Done
  when** `vibecord run` on Windows reaches the proxy with plugins active and `vibecord doctor` has
  Windows probes for each new assumption.
- [L: blocked decision] **macOS.** `DYLD_INSERT_LIBRARIES` is blocked by the hardened runtime
  unless Discord is re-signed ad hoc, which breaks its own updater and code-signature checks. The
  user decides whether re-signing is acceptable or macOS waits for another route. **Done when**
  the ruling is recorded and, if accepted, `vibecord run` on macOS reaches the proxy with plugins
  active.

## Gateway

- [M] **ETF gateway encoding.** A gateway asked for with `encoding=etf` is relayed without
  plugins. Phoenix uses JSON today; if the doctor's `gateway` probe or the startup log ever shows
  ETF, decode it to the same `Dispatch`/`GatewayCommand` events in the bridge and encode back.
  **Done when** an ETF gateway in `tests/end_to_end.rs` runs plugins the same as JSON.
