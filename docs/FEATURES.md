# Features

## In-client integration

- [L] **Platform icons in Active Now.** Platform Indicators draws in the member list, on
  messages, on the Friends page, in the Direct Messages list and on profiles (`inject.md`); the
  Active Now sidebar is left (asked 2026-12-12; its `active_now` setting exists and says it is not
  drawn yet). Its card is `0xcad3e5e` in 2.0.101321 (`friends-sidebar-row`, element id
  `fsb-row-{}-{}` formatted from the user id at `[entry+0x238]` and a kind byte), but the name is
  not built there: the card goes through `0xc9e5e3b` → `0xc9e5cb7` → `0x11d036fb`, a generic
  row component used from 16 sites, and no string near the name was found. The way in is
  probably that component's text child: trace `0x11d036fb`'s callees for the `Div::child` that
  takes the name, keyed by the user id it was given, then wrap that element like the other GPUI
  places (`platform_badges.rs`). **Done when** a friend playing a game, online on a phone and a
  desktop, shows both icons after their name in Active Now and `vibecord hooks` shows the hook
  on.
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
  like Always Trust (`link-trust`). Traced live in the test server (December 2026, with
  pass-through detours): **Pin Message** in the message menu calls the dialog handler
  `0xf8f87fd` in 2.0.101321 (prologue `41 57 41 56 41 55 41 54 53 48 81 ec 70 03 00 00 4d 89 c7
  49 89 ce 49 89`, unique), which opens `PinMessageDialog` ("Pin It. Pin It Good.",
  `PIN_CONFIRM`); it is registered as an action handler by the function returning it,
  `0xfa2fccc` (`lea rax, [handler]; ret`), from the `on_action` run at `0xf7a8198`. Confirming
  sends `PUT channels/<c>/messages/pins/<m>` without calling `pin_message_shared.rs`'s
  `0xf8fa7fc`. A shift-click on **Pin Message** pins at once without calling the handler at
  all, so the menu item's click picks between the dialog action and a direct pin by the shift
  modifier. Find that click (from the menu's `Pin Message` entry, or from the action the shift
  branch dispatches), and take the shift branch while the plugin is on, or call the direct pin
  from a detour on the handler. **Done when** a message pins without a prompt with the plugin
  on, the prompt is back with it off, and `vibecord hooks` shows the hook on.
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
- [L: blocked GPUI theming and message decorations] **Latency badges in messages.** After
  Equicord's MessageLatency. The proxy can time each `MESSAGE_CREATE` against its snowflake more
  exactly than the client and serve it over the control socket, the way Platform Indicators
  answers `platforms`; the decoration draws a latency mark after the author's name, through the
  same name builder `message-platforms` redirects. **Done when** a delayed message shows its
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
  BANger, CtrlEnterSend, YoutubeAdblock (Phoenix plays YouTube and TikTok embeds in a web
  view and injects a script of its own into those pages, the one wrapping
  `HTMLMediaElement.prototype.play` after `youtube-nocookie\.com$/.test(location.hostname)`, so
  an ad-blocking script can ride along where Phoenix hands that script over; checkable only by
  playing an embed in a channel),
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
