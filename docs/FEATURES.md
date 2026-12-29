# Features

## In-client integration

- [M] **The vibecord pages when Phoenix's hidden pages are all hosted.** Phoenix is moving its
  settings pages to a path that never calls the content dispatcher (`inject-updates.md`), and a
  vibecord page can only be borrowed where a page still has an arm of its own. Canary 2.0.102020
  leaves the two-page staff account one such page, so vibecord falls back to the single combined
  page, and a later build may leave none and no page at all. The pane is traced as far as
  `inject-updates.md` ("How a hosted settings page is drawn"): pointing the dispatcher at a hosted
  page is not enough, because the dispatcher is never reached for one. Direction: find where the
  component framework is handed the `PageArea` factory for one page and a page entity's factory for
  another, and answer a borrowed page with `PageArea`'s. **Done when** Plugins, Themes and About
  draw on a build where no hidden page has an arm of its own.
- [M] **Who reacted: avatars inside each pill.** After Equicord's WhoReacted, whose avatars sit
  inside each reaction pill beside its count. `reaction-avatars` (`inject.md`) already draws each
  reaction's own reactors right after its pill, by wrapping the element the pill's render closure
  (`0xce86cb5` in 2.0.101321) returns in a row. Inside the pill means building them into the
  pill's own row before its count: find, in that closure, the `child` call that adds the count
  (the `reaction-count-{}-{}` id is formatted in the bar's render and stored in the closure's
  data) and add the avatars before it, keyed by the closure data `reaction-pill-views` already
  ties to the message and emoji. **Done when** each pill in the test channel draws its reactors'
  avatars between its emoji and its count, the pill growing to fit, and a click on one still
  opens that person's profile.
- [L] **Latency badges in messages.** After
  Equicord's MessageLatency. The proxy can time each `MESSAGE_CREATE` against its snowflake more
  exactly than the client and serve it over the control socket, the way Platform Indicators
  answers `platforms`; the decoration draws a latency mark after the author's name, through the
  same name builder `message-platforms` redirects. **Done when** a delayed message shows its
  delay.
- [L] **Typing in the channel list.** After
  Equicord's TypingIndicator. `TYPING_START` dispatches name the channel and user; draw a
  typing mark on each channel row someone is typing in, muted channels excluded by a setting.
  **Done when** a channel other than the open one shows the mark while someone types there.
- [L] **Member counts.** After Equicord's
  MemberCount. Online and total counts come from `GUILD_MEMBER_LIST_UPDATE` and the guild's
  `approximate_member_count`; show both at the top of the member list. **Done when** the member
  list of a guild shows its online and total counts and they follow joins and leaves.

## Plugins

Network-layer plugins, after the Equicord plugins worth carrying over to Phoenix.

- [L] **Vencord's UI-only plugins.** Every
  Vencord plugin that the wire can reach has a built-in (`.claude/rules/builtin-plugins.md`)
  or an entry above. What is left changes only how Phoenix draws or behaves, so each needs a
  hook of its own (notes from looking: NotificationVolume's sounds go to the
  media process as `play_sound` requests with a gain, so the hook belongs where Phoenix builds
  that request; ShowHiddenThings' discovery part does not apply, since Phoenix's discovery sends
  no Algolia filters; NoMaskedUrlPaste found no masked-link-on-paste code in Phoenix, so check
  the composer before building it): NoPendingCount (the counts beside Friends and Message Requests; the Home
  button's is Fix Discord's `hide_pending_count`), ReplyTimestamp, ImageLink (keep an image's
  link text), RevealAllSpoilers, ImageZoom, NoMosaic, MentionAvatars, RoleColorEverywhere,
  IrcColors, ShowTimeoutDuration, TypingTweaks, NoTypingAnimation, PreviewMessage,
  CharacterCounter, QuickReply and QuickMention keybinds, MessageClickActions, PinDMs,
  BetterFolders, SortFriendRequests, ImplicitRelationships (Phoenix has implicit-relationship
  strings of its own, so check its UI first), FavoriteEmojiFirst, NoServerEmojis,
  ServerListIndicators, MutedServersActivityBadge, UserVoiceShow, VcNarrator, VoiceMessages
  (sending a file as a voice message), NoOnboardingDelay,
  PermissionFreeWill, AccountPanelServerProfile, AddAttachments (adding files while editing),
  AlwaysAnimate, AlwaysExpandRoles, BetterGifAltText, BetterRoleContext, BetterRoleDot,
  BetterSearch, BetterSettings, BetterUploadButton, BiggerStreamPreview, ClientTheme,
  ColorSighted, DirectFileDownload, DontRoundMyTimestamps, ExpressionManager (editing and
  deleting expressions and pruning frequently used ones; cloning is Expression Cloner),
  FixCodeblockGap, ForceOwnerCrown, FullSearchContext, GifPaste, ImageFilename,
  KeepCurrentChannel, MoreQuickReactions, NoMaskedUrlPaste,
  NoUnblockToJump, NotificationVolume, Oneko (and its Equicord successor CursorBuddy),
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
  entry when it is started.
  For ClientTheme, Phoenix's tokens come from a built-in Zed-style theme file (`{"name": "Mana",
  "themes": [{"id": "dark", "mode": …, "style": {"background-base-lower": "#323339ff", …}}]}`,
  generated by `mana-gpui/tools/gen_tokens.py`, about 220 KB, followed by `built-in theme file
  parses`), and it carries Discord's Nitro Custom Themes (`ClientThemes.CUSTOM_THEME_*`,
  `custom theme colours are #rrggbb`, `/users/@me/custom-themes`, mixed in by
  `mana-gpui/src/theme_mix.rs`). The user set theming aside on 2026-12-11 and does not want the
  account's appearance setting changed to test it, so a ClientTheme plugin would rewrite the
  parsed theme locally.
  **Done when** each
  is built or ruled out here with its reason.
- [L] **Equicord's UI-only plugins.** From the
  Equicord comparison of December 2026: plugins that change only how Phoenix draws or behaves,
  each needing a hook of its own, grouped by where it lands. Split one out into its own entry
  when it is started.
  - Messages and markdown: BetterPollDetails, MarkdownTables, MessageColors (swatches for hex
    codes), MessageLinkTooltip, PinIcon, RichMagnetLinks, ShowBadgesInChat, ShowRolesInChat,
    MoreUserTags, CustomTimestamps, CustomUserColors, ToneIndicators, UrlHighlighter,
    FriendshipRanks, BetterInvites (the data is in the invite response), TidalEmbeds,
    BetterAudioPlayer, MediaPlaybackSpeed, BetterBackreading, MessageFetchTimer (the proxy can
    time `GET channels/*/messages`).
  - Composer and pickers: BetterCommands, BetterTimeMention (its parsing could extend Send
    Timestamps), HideChatButtons, UniversalMention, WhitelistedEmojis, DragFavoriteEmotes,
    FavoriteAnything, GifCollections, MoreStickers, DraftNavigator, KeyboardSounds, AutoZipper,
    ClipUpload, GifMaker, BetterImageEditor, RemixRevived.
  - Channel and server lists: ChannelBadges, CleanerChannelGroups, FastDeleteChannels,
    ShowResourceChannels, UnreadCountBadge (Read All already tracks unread), CustomFolderIcons,
    HideServers, ServerSearch, ChannelTabs, CollapsibleUI, SidebarChat.
  - DMs, friends and profiles: Ghosted, MessagePeek, HomeTyping, RecentDMSwitcher, FriendTags,
    FrequentQuickSwitcher, CommandPalette, AlwaysExpandProfiles, BetterMutualServers,
    BannersEverywhere, BetterActivities, CancelFriendRequest, BetterBlockedUsers, SongSpotlight,
    Streaks, ClickableRoles, UnlimitedAccounts.
  - Voice and streams: AltKrispSwitch, BlockKrisp, FollowVoiceUser, FullVCPFP,
    InstantScreenshare, LimitlessScreenshare, NeverPausePreviews, NoPushToTalk, RandomVoice,
    StreamingCodecDisabler, ToggleVideoBind, VCPanelSettings, VoiceButtons,
    VoiceMessagesInBackground, VoiceRejoin, WaitForSlot (the slot watch is wire), WhosWatching,
    MicLoopbackTester, ClipsEnhancements, MusicControls (SpotifyControls' successor).
  - Menus, dialogs and the rest: AdvancedPermissions, BetterBanReasons, InviteDefaults,
    FlattenCopyServerInfo, CustomStatusTimeouts, StatusPresets, StopAutoUnread, AutoJumpToMessage,
    NotificationTitle, ToastNotifications, CustomSounds (where Phoenix builds `play_sound`),
    FontLoader, KeyboardNavigation, MiddleClickTweaks (beside `primary-paste`), Title, NoRPC
    (the shim could refuse `bind` on `discord-ipc-*`), Dragify, NoRoleHeaders, Declutter's
    upsells, shop and gift button.
  **Done when** each is built or ruled out here with its reason.

## Equicord plugins on the wire

From the Equicord comparison of December 2026: plugins the proxy can build from REST and gateway
traffic. Ones that only change how Phoenix draws are in the UI-only entries above; joke, meme
and NSFW plugins were left out. Each is off by default unless its entry says otherwise, and one
that sends anything to a third party names the host in its description.

- [S] **Export Messages.** After Equicord's ExportMessages: an Apps ▸ entry writing the message
  (JSON or text), and `/export-friends` for the relationships list, both through the stored `PUT`
  that `/message-log-export` uses (`plugins.md`). **Done when** both files land in the plugin's
  data directory and the answer names them.
- [M] **Orbolay Bridge: what the wire cannot do.** The bridge sends Orbolay the call's members and
  chat. Left for hooks: who is speaking (it travels on the voice connection, which vibecord never
  intercepts), and Orbolay's own buttons (`TOGGLE_MUTE`, `TOGGLE_DEAF`, `DISCONNECT`,
  `STOP_STREAM`, `NAVIGATE`), which are ignored today. **Done when** Orbolay shows who speaks in
  the test call and its mute button mutes, or each is ruled out here.
- [S] **Save Favorite GIFs: export.** After
  Equicord's SaveFavoriteGIFs: `/favorite-gifs` counts them and finds dead links; what is left is
  writing the list to disk through the stored `PUT`. **Done when** the list is exported with dead links marked.
- [S] **Steam Status Sync.** After Equicord's SteamStatusSync: on the user's own status change,
  open `steam://friends/status/<status>`. Needs a new effect that takes a Steam status from a fixed
  enum, never a link or a program name. **Done when** setting Do Not Disturb sets Steam to busy.

## Settings missing from built-ins

Equicord settings of plugins vibecord already has, from the same comparison. Parts that only
Phoenix's drawing could do are named at the end of an entry as hook work and left for later.

- [M] **Hook work left from the settings.** What the wire could not do of settings already added:
  No Reply Mention's shift inverting and DM toggle, One Ping Per DM always playing the sound,
  Platform Indicators' coloured mobile icon and console icon, Relationship Notifier's in-app
  notice bar, Message Logger's edit diffs and collapsed deletions, No Blocked Messages
  silencing notices from blocked people, Fake Nitro's stream quality bypass, Silent Typing hiding
  others per place (chat box, member list, DM list), Show Me Your Name outside messages (mentions,
  typing, member list, voice, reactions, profiles, colours), Questify's account panel, friends and
  member list promos, and Message Link Embeds' background colour. **Done when** each is built or ruled out.

## Platforms

- [L] **Windows GPUI integration.** The launcher hosts a settings panel over the Windows
  client. The title bar, Devices and Read All cover some in-client features. Inline message
  decorations, per-file switches and plugins marked Linux only still require the Linux renderer.
  **Done when** Phoenix owns the settings tab and its navigation, the remaining features work
  on Windows and `vibecord doctor` can check their availability.
- [M: blocked Windows GPUI integration] **Trust the authority in Phoenix alone on Windows.**
  `--temporary-trust` puts the authority in the current user's root store, so every program of that
  user may trust it while Discord runs, and a killed vibecord leaves it there. The user ruled
  (2026-12-28) to keep the store until code is loaded into the client anyway, and then have that
  code answer the client's own `crypt32` root lookups with the authority added, as `SSL_CERT_FILE`
  does on Linux. **Done when** Phoenix on Windows trusts the authority with nothing in the user's
  root store.
