# Features

## In-client integration

- [L] **Text settings on the vibecord page.** A plugin's view draws `bool`, `choice` and
  `integer` settings (`.claude/rules/inject.md`), but `text` settings (Message Logger's
  `deleted_marker`, ReviewDB's `service_url`, Music Rich Presence's `username`) are still edited
  on the `/vibecord` panel. Phoenix's text input is `mana-gpui`'s `rich_text` editor
  (`components/rich_text/state.rs` and `element.rs`) inside a `components/field.rs` field, and
  unlike the switch row it is an entity: it must be created once per setting in the window's
  context, kept across renders (the page today rebuilds everything from scratch buffers each
  draw), focused, and read back. Find the editor's constructor and its change or blur event
  from a settings field that edits text (a profile's display name, `profile_view::editor::fields`),
  keep one entity per setting for the page's lifetime, and send `Request::SetValue` when editing
  ends. Found so far (2.0.101321): the settings sidebar's search box takes an existing
  `Entity<RichTextState>` kept in the `UserSettings` view at `+0x348`; `0x12a4d500(out,
  &entity)` makes a 0xF0-byte field builder holding a clone of the handle, `0x10738ae3(out,
  &builder, id, len)` gives it its id (`user-settings-search`), and `0x10828663` and
  `0x141ec200` turn it into the element (all called from the sidebar render `0xac9302a` after
  the `lea` of `user-settings-search`). GPUI here has no keyed-state helper, so the missing piece
  is creating the entity, now mapped on 2.0.101321 (live backtraces from temporary
  pass-through detours printing `_Unwind_Backtrace` return addresses, which Phoenix's
  `.eh_frame` unwinds):
  - **Creation.** Opening settings makes `HostState` (`0xabd23a5`, GPUI's `cx.new` for it),
    which makes the search field with `0xabc58d3(out: *mut [u64; 4], app: &mut App, window:
    &mut Window)`, a whole `cx.new(|cx| RichTextState::new(window, cx))`: it reserves a slot
    (`0x11ee75ef`), builds a context, calls `0x13312ab0(&mut value, window, &cx)` (which is
    `0x13312ad0(out, 0, window, cx)`) for the 0xE8-byte state, inserts it with `0x11ee6ce8`
    (`EntityMap::insert`, 648 callers, boxing it with the `Any` vtable whose `type_id` is
    `0x108ad43c`, `TypeId` `0x06237f22d4feac32_3d868b327a2af5bd` at `0x17747e0`) and returns the
    32-byte handle (entity id, entity map pointer, type id). `HostState` keeps it, and
    `UserSettings::new` (`0x11c94e7c`) copies it to `+0x338`. Calling `0xabc58d3` once per text
    setting from the page builder (it has `App` and `Window`) and keeping the handles for the
    page's lifetime is the creation step; find it from its call sites in `HostState`'s
    constructor or from `0x13312ab0`, which is reached through a GOT slot.
  - **Rendering**, in the sidebar render `0xac9302a`: `0x12a4d500(out, &handle)` makes the
    0xF0-byte field builder, `0x10738ae3(out, &builder, id, len)` gives it its id, the sidebar
    sets `builder[0xE4] = 1` and attaches a change handler with `0xaafc287(out, &builder, arc)`,
    which stores an `Rc<dyn Fn(&self)>` at `+0xC0` (data) and `+0xC8` (vtable `0x17f27e50`,
    whose call `0xac39ce3` only notifies `HostState`: the handler gets no text), then
    `0x10828663(out, &div, &builder)` adds it to a `div` and `0x141ec200` makes the element.
  - **Left:** reading the text back. The handler carries none, so either the field's text is
    read from the `RichTextState` (the text-input renderers `0x12e281d0`, `0x12eefb90`,
    `0x12efd6d0` downcast it by that `TypeId` and draw its text, which shows where it sits), or
    the event `UserSettings` subscribes to (it keeps the query at `+0x188`) is found and
    subscribed to the same way. Then send `Request::SetValue` a second after the last change.
  **Done when** every text setting can be changed on the vibecord page, the change lands
  in `config.toml`, takes effect in the running session and shows after a relaunch.
- [L] **Keep a file's own name from the composer.** Anonymise File Names renames every upload while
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
- [M] **Top-level entries in the message context menu.** Plugins' message commands reach Phoenix
  only under **Apps ▸** today. The user asked again (2026-12-12, with a screenshot of the menu
  of an edited message) for Message Logger's entries, removing an edit history or a kept
  deletion, to sit with **Delete Message** in the menu itself. Put them at the top level of the message menu (anchor
  `discord-desktop-chat/src/chat/context_menu.rs`) the way the settings row was added: borrow an
  existing item or provider rather than extend an enum, and prefer string anchors over byte
  patterns. **Done when** each running plugin's message commands appear at the top level of the
  menu and run, and `vibecord hooks` shows the hook on.
- [M] **Skip the pin confirmation.** After Vencord's BypassPinPrompt, as a plugin of its own
  like Always Trust (`link-trust`). Phoenix's **Pin Message** opens `PinMessageDialog`
  (`discord-desktop-chat/src/chat/dialogs/pin_message.rs`): the action handler at `0xf8f87fd`
  in 2.0.101321 builds the texts (`PIN_MESSAGE_BODY`) and opens the modal, and
  `pin_message_shared.rs` (`0xf8fa7fc`, called by the dialog's confirm closure with a `bool`
  from its state) either goes straight to `0xf8fac15` or takes a longer path. Which branch pins,
  and whether that `bool` is "pin rather than unpin" or "already confirmed", has to be read in
  a live trace (temporary `eprintln!` markers in a pass-through detour on both), since pinning
  needs a channel where the user may pin. Then hook the handler that opens the dialog and
  take the confirm path directly while the plugin is on. **Done when** a message pins without
  a prompt with the plugin on, the prompt is back with it off, and `vibecord hooks` shows the
  hook on.
- [L] **GPUI theming and message decorations.** The vibecord page shows a hook can run inside
  a render path and build native elements (`hooks/settings_view.rs`). Draw decorations the wire
  cannot express and read Discord's design tokens, confirming each struct layout live before
  relying on it and keeping layouts out of fixed offsets (`.claude/rules/inject.md`). The user
  wants Message Logger's deletions drawn like its faint earlier versions but red: Discord
  markdown has no red outside an `ansi` code block, so the `faint` default is grey today and the
  `red` style is a boxed code block that loses the text's formatting. For ClientTheme, Phoenix's
  tokens come from a built-in Zed-style theme file (`{"name": "Mana", "themes": [{"id": "dark",
  "mode": …, "style": {"background-base-lower": "#323339ff", …}}]}`, generated by
  `mana-gpui/tools/gen_tokens.py`, about 220 KB, followed by `built-in theme file parses`), and
  it carries Discord's Nitro Custom Themes (`ClientThemes.CUSTOM_THEME_*`, `custom theme colours
  are #rrggbb`, `/users/@me/custom-themes`, mixed in by `mana-gpui/src/theme_mix.rs`). The user
  set theming aside on 2026-12-11 and does not want the account's appearance setting changed to
  test it, so a ClientTheme plugin would rewrite the parsed theme locally. **Done when** a
  deleted message shows as faint text in Discord's danger colour, keeping its markdown, tinted by
  an in-client hook, with no code block.
- [L: blocked GPUI theming and message decorations] **Who reacted.** After Equicord's
  WhoReacted. The Who Reacted plugin lists reactors under **Apps ▸** today; this entry is the
  drawn version, built into that plugin. Draw the avatars of the first few reactors beside each reaction, clickable to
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

- [L: blocked GPUI theming and message decorations] **Vencord's UI-only plugins.** Every
  Vencord plugin that the wire can reach has a built-in (`.claude/rules/builtin-plugins.md`)
  or an entry above. What is left changes only how Phoenix draws or behaves, so each needs a
  hook of its own (notes from looking: DisableCallIdle's timer lives in
  `discord-desktop-voice/src/voice/call_idle.rs`, `voice::HoldCallIdle` and
  `call_idle::prevent_idle`, checkable only in a real call; NotificationVolume's sounds go to the
  media process as `play_sound` requests with a gain, so the hook belongs where Phoenix builds
  that request; ShowHiddenThings' discovery part does not apply, since Phoenix's discovery sends
  no Algolia filters; NoMaskedUrlPaste found no masked-link-on-paste code in Phoenix, so check
  the composer before building it): NoPendingCount (badge counts), ReplyTimestamp, ImageLink (keep an image's
  link text), RevealAllSpoilers, ImageZoom, NoMosaic, MentionAvatars, RoleColorEverywhere,
  IrcColors, ShowTimeoutDuration, TypingTweaks, NoTypingAnimation, PreviewMessage,
  CharacterCounter, QuickReply and QuickMention keybinds, MessageClickActions, PinDMs,
  BetterFolders, SortFriendRequests, ImplicitRelationships (Phoenix has implicit-relationship
  strings of its own, so check its UI first), FavoriteEmojiFirst, NoServerEmojis,
  ServerListIndicators, MutedServersActivityBadge, UserVoiceShow, VcNarrator, VoiceMessages
  (sending a file as a voice message), DisableCallIdle, NoOnboardingDelay,
  PermissionFreeWill, AccountPanelServerProfile, AddAttachments (adding files while editing),
  AlwaysAnimate, AlwaysExpandRoles, BetterGifAltText, BetterRoleContext, BetterRoleDot,
  BetterSearch, BetterSettings, BetterUploadButton, BiggerStreamPreview, ClientTheme,
  ColorSighted, DirectFileDownload, DontRoundMyTimestamps, ExpressionManager (editing and
  deleting expressions and pruning frequently used ones; cloning is Expression Cloner),
  FixCodeblockGap, ForceOwnerCrown, FullSearchContext, GifPaste, ImageFilename,
  KeepCurrentChannel, MoreQuickReactions, NoMaskedUrlPaste,
  NoUnblockToJump, NotificationVolume, Oneko,
  PictureInPicture, PlainFolderIcon, SecretRingTone, ShikiCodeblocks,
  ShowAllMessageButtons, ShowHiddenThings (timeout icons, the invites-paused tooltip, mod view
  and discovery's client-side filters), SpotifyControls, StickerPaste, SuperReactionTweaks,
  UnlockedAvatarZoom, VcDoubleClick, FullUserInChatbox, FavoriteGifSearch, BetterNotesBox,
  BANger, CtrlEnterSend, YoutubeAdblock (if Phoenix plays YouTube embeds in its own player),
  Summaries (Phoenix carries `CONVERSATION_SUMMARY_UPDATE` and a `summaries_open` state) and
  NoDefaultHangStatus (Phoenix has hang statuses; on the wire the automatic one cannot be told
  from one the user picked, so it needs the code that sets it). Split one out into its own
  entry when it is started. **Done when** each
  is built or ruled out here with its reason.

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
