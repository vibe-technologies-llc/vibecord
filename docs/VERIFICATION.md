# Verification

On Linux, the `live-check` skill covers the launch path without Phoenix. For a real run, close
Discord first and run `./target/debug/vibecord run`. Live UI checks happen in the user's test
server only (never in their DMs).

## Windows

The signed-in Windows tester confirmed voice connected after the voice gateway tunnel began
preserving the requested port. Run `cargo test --locked -p vibecord 'panel::' -- --include-ignored`
on a Windows desktop with WebView2 for the real button, page, navigation and settings tests.
They run with a test window and local plugin host without touching Discord or the trust store.

- [S] **Windows panel: defaults, files and Start again.** Compiled and linted, never run. Reset a
  changed text setting with **Default**, open `config.toml` and the data folder from the panel, and
  restart a crashed plugin with **Start again**. **Done when** each works on a Windows desktop.
- [S] **Windows panel layout.** Open User Settings and scroll to Phoenix. Check that the
  Vibecord entry sits directly below it and Discord draws its own Games & Apps heading. Scroll
  with the pointer over Vibecord, then expand Registered Games and confirm Vibecord stays
  visible above the heading. Check the original close button, native search, plugin filter
  and Escape. Switch tabs, resize, move between monitors and reopen Settings.
  **Done when** the rounded highlight stays separate from Phoenix, the
  row scrolls smoothly through both edges of the viewport, Registered Games stays clickable
  and closing Settings leaves no visible panel at each display scale.
- [S] **Signed-in gateway and settings.** A separate, signed-out Windows Phoenix 2.0.102170
  reached the local proxy for an API request and the temporary certificate was removed on exit.
  The gateway and plugin checks used a local test upstream. **Done when** a signed-in launch
  through `vibecord run --temporary-trust` receives READY, `/vibecord` can change a plugin in
  a test server, the change persists across a restart and `vibecord doctor` reports no leftover
  root after exit.

- [S] **Installer and updater on Windows.** Unit tests, `vibecord install`, `uninstall` and the
  installer's `check` ran under Wine; no build has. On a Windows desktop with the C++ build tools,
  double-click `vibecord-installer.exe`, install, press **Start Discord** and accept the prompt.
  **Done when** no console window stays open, the copy in `%LOCALAPPDATA%\vibecord\bin` starts Discord,
  the panel's **Automatic updates** row follows a check, and a newer version replaces the running
  `vibecord.exe` after Discord closes.

- [S] **Plugin notices as Windows toasts.** Registered without a shortcut, which one Microsoft page
  allows and another denies (`windows.md`). **Done when** a Better Sessions notice, or any other
  plugin's, shows on the desktop as a toast named vibecord, a click on it does nothing, and
  `vibecord uninstall` removes the registration.
- [M] **Phoenix restarts and updates on Windows.** The job object, admission and following ran under
  Wine with stand-in processes, replacing a client that lost the proxy argument only as decision
  logic. Unknown: whether Phoenix's updater leaves the job, goes through `Update.exe` or keeps
  `--proxy-server`, and whether a helper outlives the client. **Done when** plugins and the panel
  work in the client a Phoenix update starts, the root is removed when it quits, a normal quit ends
  vibecord within seconds, Ctrl+C and closing the terminal stop Phoenix before and after a restart,
  and a browser opened from Discord stays open.

## In-client layer

- [S] **Hosted settings pages on a build after 2.0.102204.** Seen live on 2.0.102204 (30 December
  2026, the staff account): Plugins on the hosted `PhoenixSwitch` page, Themes and About all drew
  their bodies and icons, and Appearance and Phoenix Dev kept Phoenix's own pages when switching
  between them. **Done when**, signed in on 2.0.102276 or the next stable build, where every
  borrowed page but Phoenix Dev is hosted, the three pages draw on a staff and on a normal account,
  and Server Settings, which shares the frame's code there, still opens normally.
- [S] **vibecord's own page on a build that hosts Phoenix Dev (`settings-own-page`).** No build does
  yet. Checked with a made-up dispatcher that runs, and with `hooks --check` on copies of canary
  2.0.102020, 2.0.102180 and 2.0.102276 whose jump table sends Phoenix Dev to the shared arm; nothing
  was drawn in a client. **Done when**, signed in on the first build where `vibecord hooks` lists
  `settings-own-page`, Plugins, Themes and About draw and redraw on a click on a normal and on a staff
  account, Appearance, My Account, Connections and, for staff, Phoenix Dev keep Phoenix's own pages
  when switching between them and vibecord's, and a build it refuses says which part it misses.
- [S] **Reactor avatars inside a pill: the cases not seen yet.** Seen live on 2.0.102204 (30
  December 2026, the test server): the avatar between emoji and count, the pill grown to fit, a new
  reaction drawn with its avatar at once, a click on the avatar opening the profile with the
  reaction kept, a click on the pill still toggling it, and the `avatars` setting taking effect at
  the pill's next redraw. **Done when** a pill with several reactors, a super reaction beside a
  normal one, and a pill on 2.0.102276 or the next stable build are seen drawing right.
- [S] **Message Latency: the cases not seen yet.** Seen live on 2.0.102204 (30 December 2026, the
  test server, dark theme): a send held back three seconds drew `3.2 s` between the name and the
  time in the muted colour, and `ignore_self`, `threshold_ms` and turning the plugin off each
  redrew it within seconds. **Done when** the mark is seen beside Platform Indicators' icons, on
  someone else's message, with `measure` at `arrived` (live messages only, fast ones unmarked), in
  the light theme and on 2.0.102276 or the next stable build.
- [S] **Hosted settings pages borrowed by vibecord (`settings-hosted-pages`).** Checked offline on
  all 11 cached clients (installed on 2.0.101652–2.0.102276, including `0xb0fa43b` on 2.0.102204
  and `0xb9f9fe3` on 2.0.102276) and by unit tests only. **Done when**, signed in on 2.0.102204
  (staff account, borrowing hosted `PhoenixSwitch` for Plugins) and on 2.0.102276 or the next
  stable build (where Experiments, Build Overrides, PhoenixSwitch, Profiles and Party Mode are all
  hosted), Plugins, Themes and About each draw vibecord's page body cleanly, switching between them
  and Phoenix's own hosted pages (Appearance, My Account) keeps Phoenix's pages intact, Phoenix Dev
  still draws Phoenix's own page on a staff account, and Server Settings still opens normally.
- [S] **Member Counts: the cases not seen yet.** Seen live on 2.0.102204 (30 December 2026, the
  test server, dark theme): `● 1 online  ○ 1 member` above the list in the muted colour, the
  online count a few seconds after the total. Left: a server with a referral banner, joins and
  leaves, `show` with one option, a light theme, a group DM, turning the plugin off while the list
  is open, and all of it on 2.0.102276 or the next stable build. **Done when** the line stays above
  the banner, follows the counts, respects `show`, reads well on a light theme, and shows nothing
  in group DMs or once the plugin is off.
- [S: blocked Channel Typing's dots do not follow the typing] **Channel Typing: the cases not seen
  yet.** Seen live on 2.0.102204 (30 December 2026, own typing let through by a throwaway build):
  the dots on a row without and, under the pointer, with action icons, in the dark theme. **Done
  when** another account's typing shows, muted servers, categories and channels and blocked users
  stay out unless `include_muted` or `include_blocked` is on, turning the plugin off clears the
  dots, and they read well in the light theme and on 2.0.102276 or the next stable build.
- [S] **The settings pages on the first stable build after 2.0.102204.** The settings hooks, the
  view kit and `leyline::hosted::display::Heading` were repaired on canary 2.0.102276 and checked
  offline and by a signed-out launch only (`inject-updates.md`). **Done when**, signed in on that
  build, the vibecord section shows with its icons under its own name, Plugins, Themes and About
  each draw their own sections with headings (and an opened plugin shows its back arrow beside the
  heading), a plugin switch and a plugin's **Settings** link work and save, the sidebar search
  narrows the rows, Phoenix Dev opened from its own row draws Phoenix's page, and Phoenix's hosted
  pages draw their own content.
- [S] **Canary 2.0.102276 hooks: downloads, GIF picker, Read All, Silent Typing button.**
  `download-trust`, `gif-picker-favourites-2` (niche-tagged event enum), `read-all-button`
  (handler-taking rail tile builder with `ClickVtable::zero_sized`) and `silent-typing-button`
  (`IntoIter` children call and `widgets.rs` skipping the out-of-line theme deref before
  `Svg::colour`) were repaired and verified offline only (`inject-updates.md`). **Done when**,
  signed in on 2.0.102276 or the next stable build, an `.exe` link opens without the dangerous
  download dialog with Always Trust's `file` on (and shows it off), the GIF picker opens on
  Favorites with the search box focused and **Back** returns to the tiles, the Read All tile draws
  under Home with its tooltip and no focus-handle warnings in the log (and marks unread read when
  pressed), and the Silent Typing keyboard button draws in the message box and toggles typing on
  and off on click.
- [S] **Canary 2.0.102276 hooks: platform indicators and the attachment file-name switch.**
  `message-platforms` / `-2` (tagged 16-byte header items on a 7-arg + `xmm0` container),
  `dm-list-platforms` (independent `avatar_builder` lookup), `friends-page-platforms` (retained-node
  `{}-name-line` / `{}-username` builder), `profile-platforms`, `active-now-platforms`,
  `upload-tile` (outer tile packing `item` into the `tile-media` helper's args) and
  `file-name-toggle` (0x68-byte button) were repaired and verified offline only (`inject-updates.md`,
  `inject.md`). **Done when**, signed in on 2.0.102276 or the next stable build, platform icons draw
  vertically centred after names in the theme's status colours on chat messages (live and scrolled
  history), on the Friends page, in the Direct Messages list (none on group DMs), on profile popouts
  and full profiles, and on Active Now cards; and attaching a file in the message box shows the
  `TextLock`/`Text` switch left of the bin, toggles cleanly on click, and sends with the chosen
  anonymisation state.
- [S] **List settings and dependent rows on the plugin views.** Lists (`SettingKind::List`)
  draw one toggle row per option, and a setting whose `requires` fails is left out
  (`SettingView::shown`), on the page and the `/vibecord` panel; unit-tested, not seen in
  Phoenix. Open Questify's view in the test client: **Done when** `Hidden rewards` and
  `Auto complete tasks` draw a row per option that toggles and lands in `config.toml` as an
  array, the auto-complete rows appear when **Auto complete quests** is turned on and vanish when
  it is turned off, and the panel's multi-select for the same list saves several entries at once.
- [S] **The deletion tint beside edit history.** `deleted-message-tint` was seen live on kept
  deletions and on an ordinary subtext message, but never beside an earlier version: the user's
  own edits draw none in Phoenix, and nobody else edited in the test channel. **Done when** another
  account's edited message draws its earlier version grey beside a red deletion.
- [S] **No Call Disconnect in a live call.** On Phoenix 2.0.101321, the debugger confirmed that the
  hook installs at the decision before `BOT_CALL_IDLE_DISCONNECT_2`. With the switch on, the
  expired timer takes Phoenix's cleanup branch. With the switch off, it calls the original
  decision. **Done when** a solo call that normally times out stays connected past that timeout
  with the switch on, and the hang-up button still disconnects immediately.
- [S] **How soon chat follows someone else's status with nothing drawing.** With the member list
  hidden and the pointer still, `main-thread` dispatched its job and a frame drew 7 ms later,
  taking a member's platform icon off their chat header (test server, December 2026), but the
  status change itself was not timed against its gateway event. **Done when** another member's
  status change, timed from the `PRESENCE_UPDATE` the proxy logs, recolours their chat headers
  within a second with the member list hidden.
- [S] **Reaction avatars from other people.** `reaction-avatars` drew the user's own avatar
  right after each of two reactions made before the launch (`inject.md`); several reactors on
  one pill and a live reaction were not seen, since the test server has no second account at
  hand. With Who Reacted on, have the alt account (or a friend) react in the test channel to a
  message the user reacted to, once with the user's emoji and once with another. **Done when**
  the new reactor's avatar joins the user's after the shared pill within a redraw, the other
  pill shows only the new reactor, and removing a reaction takes its avatar away from that pill.
- [S] **Reaction avatars and super reactions.** On 2.0.102204 (28 December 2026) the user's real
  avatar was drawn after each of two pills in the test server, and a click on it opened their
  profile beside it. **Done when** a super reaction is seen to draw none.

- [S] **Fix Discord in the real client.** On 2.0.101652 (December 2026) `open-place`,
  `rail-dm-bubble` and `home-badge` install, and `home-badge`'s detour was seen called during a
  launch; the Home button showed no count with `hide_pending_count` on, but none with it off
  either, since nothing was pending that day, and the stuck count it was made for was not
  there to hide. That a DM place is tag 4 with the channel at +8 is read from
  `open_place.rs`'s open-a-private-channel path, not seen. DMs are off limits for live checks,
  so the user runs it after a relaunch through vibecord (it is on by default). **Done when** the
  Home button carries no count while a friend request or message request is pending and shows
  it with `hide_pending_count` off, a message from someone else in the DM or group DM the user
  has open shows no bubble in the rail, a message in another DM still shows its bubble, and
  with `hide_open_dm_bubble` off the old bubble comes back after a relaunch.

- [S] **Call Timer over long calls.** Seen live (December 2026, test server): the timer counts
  with the pointer still, held for seven minutes of hovers, clicks and channel switches, kept its
  start through a gateway stalled for 100 seconds and resumed mid-call, and went away on
  leaving. The user reported it vanishing at random; the causes fixed are READY clearing the
  call and the previous server's `null` voice state ending it after a move between servers,
  neither caught in the act. **Done when** a move from a voice channel in one server to one in
  another keeps the timer, a suspend and wake mid-call keeps it, and a call of an hour or more
  never loses it. If it still vanishes, ask the control socket (`query` `call-timer` `call`)
  while it is gone: an answer with a start means a status line drawn outside
  `call-timer-redraw`'s row (`0x10d07330` in 2.0.101652 also lays out `rtc-status-*`), `null`
  means the plugin lost the call. Check minute-only mode too.
  The user reported it broken again on 2.0.102170 (December 2026) and it was not reproduced: both hooks
  install there, on code identical to 2.0.101989's, and no call was joined because the user was in
  one on another device. A call there is the first check.

- [S] **The hooks repaired for 2.0.102180.** `settings-icon`, `svg-assets`, `page-links`,
  `masked-link-alert`, `code-block-toggle`, `call-timer-redraw` and `message-platforms` were
  repaired against the canary client, and only the offline check has seen them there. **Done
  when** a stable build that inlines the icon lookup (2.0.102180 or later) shows vibecord's rows
  with their icons, the crossed keyboard in the message box, a page link redrawing at once, a
  masked link opening with no dialog, the code button fencing a selection, the call timer
  counting and platform icons in chat.

- [S] **Platform icons beside the name in chat, the friends lists and profiles.** Seen live
  (December 2026): in the member list after names; on the Friends page, in the DM list and on
  profiles beside the name but sitting high, and only after a hover; in chat, under the name with
  both `inline-block` and an `inline-flex` row, then beside the name inside a row with it but
  overlapping the time, which stays where the name alone ends, and only about ten seconds after
  the channel opened, then left of the name in the header's first slot (the time still right of
  it). Chat now puts its icon row in the header's first item, seen live right of the name and
  before the time, asks again for an unknown author after 100 ms, and catches up with status
  changes by itself, the member list hidden or not (`inject.md`). The GPUI rows get
  `items_center` and the hooks ask the plugin during the draw. On 2.0.101652 every site
  resolves offline, but Phoenix changed what the detours call, all read statically: the member
  rows call the crown builder with `(node, &{text, theme})` (the theme read from `+0x18`), the
  icon size reads the UI scale through a thread-local key, the message container takes four
  arguments with the items in `rcx`, and the Friends row is keyed by its avatar's user
  (`inject.md`). The GPUI places and the message icon row's styling also wait on the Silent Typing button's
  kit. On 2.0.101989 the icons drew after the name in the member list and on a profile popout,
  centred on its line; messages drew none, because Discord refused the channel's page over REST and
  so the plugin never learned their authors, and no friend was active for an Active Now card. With Platform Indicators on, in the test server, the
  user looks at someone online from a phone and a desktop. **Done when** the icons follow that
  person's name on the same line, vertically centred and spaced from the name and the time, on
  their messages (a live one and one loaded by scrolling up) within a second of the channel
  opening, on the Friends page, in their DM in the Direct Messages list (a group DM shows none),
  in their profile popout and full profile, right after Discord starts and without hovering; a
  status change shows at once; turning a place's switch off removes the icons there at the next
  redraw; scrolling stays smooth; and the third member row builder (`0x10ebd78e` in
  2.0.101652, likely the group DM member list) shows them too.

- [S] **A long name on an Active Now card with platform icons.** The icons were seen on the cards
  (December 2026), but no card had a name long enough to truncate. With Platform Indicators on,
  look at a card whose name fills its line. **Done when** the name still ends in an ellipsis and
  the icons stay visible after it, inside the card.

- [S] **Theme colours on Phoenix 2.0.101652, dark and light.** Seen in the dark theme on
  2.0.101321 in the composer of the test server (December 2026): the keyboard sits at the end of
  the row, after the send button, centred and sized like the gift, GIF, sticker and emoji
  buttons, grey like them while off and the red crossed keyboard while on. On 2.0.101652 the
  token lookup changed, and `theme_colours.rs` now reads each token's field from Phoenix's table
  of token names, calibrated by the lookup's own arms (`inject.md`); it resolves in the offline
  check (`interactive-text-default` `0x6B0`, `icon-feedback-critical` `0x5EC`, the status
  tokens `0x620`, `0x618`, `0x614`, the composer's theme at `[rsp+0x130]`/`[rsp+0x138]`), but no
  colour has been drawn from it on that build. On 2.0.101989 (December 2026, dark theme) the crossed
  keyboard drew red, the plain one grey like its neighbours, and the member list's and a
  profile's platform icons took the do-not-disturb red of the status dot. **Done when**, in the test server, in the dark theme and once
  in the light theme (the user changes the appearance setting), the keyboard matches the attach
  button's colour while off and the theme's red while on, and the platform icons in the member
  list and on chat headers take the theme's online, idle and do-not-disturb colours, matching
  the status dots on the avatars.
- [S] **Own typing in the DM list.** `own-typing` was seen live only in the test server's member
  list (`inject.md`): with Silent Typing on, no typing dots on the user's avatar and no typing
  request. The DM list's typing status was not seen, since DMs are off limits for live checks.
  **Done when** the user types in a DM with Silent Typing on and neither the DM list nor the
  conversation shows them as typing, and with it off Phoenix shows what it did before.
- [S] **Better GIF Picker's `keep_open` on Phoenix 2.0.101989 or later.** Opening on Favorites was seen
  live there (`inject.md`, the newer picker). `gif-picker-anchor` and `gif-picker-keep-open` install, but
  were last seen working with the older picker, and no GIF was sent from the newer one. **Done
  when**, in the test server with `keep_open` on, a favourite GIF sent from the picker lands and the
  picker is open again on Favorites.

- [S] **The hooks repaired for 2.0.101652 that changed what they call.** All install in the
  live client. `message-menu` was seen working on 2.0.101652 (`inject.md`). Two still call
  Phoenix differently from what was seen, read from the code alone: `pin-prompt` drops the
  dialog's `Rc` state by decrementing it and calling `drop_slow`; `system-badge` redirects the
  badge sum's call instead of the inlined dot decision. With No System Badge off a relaunch
  sent `count 0`, `count-visible false` (December 2026), since nothing was unread, so the hook's
  effect could not show. **Done when**, in the test server, pin and unpin go out without the
  dialog with Bypass Pin Prompt on (and show it off), and with unread mentions the launcher
  entry's `Update` carries `count 0` with No System Badge on and the count with it off.
- [S] **Pressing Read All on Phoenix 2.0.101652 or later.** The tile draws under Home with its tooltip
  and a focus handle of its own (December 2026, `inject.md`), but its click handler is now
  pushed inline into the interactivity's `Vec` at `+0x2E8` and has not been pressed, since it
  marks the whole account read. **Done when** the user presses it once and every server and
  channel turns read.

- [S] **The crash notice on a desktop.** The crash guard was seen restarting a stand-in client
  without hooks and holding them back, with no session bus to show its notice on. **Done when** the
  next real early crash, or a `kill -SEGV` of the client within a minute of starting, shows one
  notification saying the in-client features are off.

- [S] **In-client features after the December 2026 refactors.** On 2.0.102204 (28 December 2026) two
  launches installed all 51 hooks, and the vibecord section, the Plugins page and the reaction
  avatars drew. The hooks then moved to the
  shared helpers of `hooks/ffi.rs`, the settings view was split and draws from
  `page_model::layout`, and every hook now asks through the one worker of `hooks/control_feed.rs`,
  all checked only by unit tests and by finding their targets. **Done when** those still draw; the
  About page, a search, and an opened plugin with its back arrow and a text field draw; the call
  timer, the file name switch, the Silent Typing button and the Read All button work; a switch on
  the settings page flips at once and its dependent rows follow with the pointer still, and
  switching Silent Typing, Loading Quotes and Fix Discord takes effect; platform icons in chat, the
  DM list, the Friends page, profiles and Active Now appear and change with the pointer still, and
  in the member list along with a status change; opening a channel shows no flicker of icons or
  reaction avatars; and the first right click on a logged message shows every entry.

## Network layer

- [S] **Steam Status Sync with Steam running.** Unit-tested on the plugin, pid-file check and
  coalescing only. With Steam Status Sync on and Steam open, switch Discord to Do Not Disturb and
  back, then close Steam and switch status again. Unknown until then: whether Steam still honours
  `busy`, and whether Phoenix sends op 3 for a status changed on another device. **Done when**
  setting Do Not Disturb sets Steam to busy (or the mapping is adjusted if Steam ignores `busy`)
  and changing status with Steam closed leaves Steam closed.

- [S] **Silent Messages' `one_send` in the real client.** Tested against the fake upstream only. In
  the test server, turn Silent Messages and `one_send` on and send two messages. **Done when** the
  first carries the silent mark and the second does not, and the plugin's switch on the vibecord
  page and `enabled` in `config.toml` both read off.

- [S] **Edit History's diffs in the real client.** Unit tests only. In the test server, have
  another account (or the user's own with `ignore_own_edits` off) send a two-line message holding
  bold text, a mention and a link with an underscore, then edit it: add a word, remove one, and
  change one on each line. **Done when** Apps ▸ Edit History strikes through the removed words and
  bolds the added ones on both lines, no stray `~~`, `**` or backslash shows (in the link
  included), the mention pings nobody, and `edit_history = "versions"` shows both versions in full.

- [S] **Message Logger's export and import in the real client.** Unit tests only. In the test
  server, delete a logged message, run `/message-log-export`, then `/message-log-clear` for that
  channel only and `/message-log-import` with the exported name. **Done when** the file is in
  `plugins/message-logger/` of the data folder, `/message-log` lists the message again and its
  deletion shows once the channel is loaded anew.

- [M] **File Upload with a real host.** Assumed of Phoenix and never seen: that it accepts an
  `upload_url` on Discord's own host, sends the file whole, takes a bare `200` as done and shows the
  refusals. With a Zipline, S3-compatible or WebDAV server set up, in the test server attach a small
  file and send it, attach one and stop the server before sending, and attach one over the account's
  size limit. Nest's answer shape is Equicord's, not documented, so it needs its own try. **Done
  when** the first arrives as its link, the second is refused with a reason the user can see, and
  `surface.md` says whether Phoenix refuses the third before asking for an upload address.
- [S] **Orbolay Bridge with a real Orbolay.** With Orbolay running, join a voice channel in the
  test server, have someone join, mute and leave, change channel, turn on Orbolay's voice chat and
  restart Orbolay. **Done when** the overlay follows each step, with every name right.
- [M] **The second half of the added settings.** Tested on wire shapes only. In the test server
  with a second account: a Show Me Your Name template with a friend nickname; Fake Nitro's masked
  links embedding, and a received fake emoji and sticker drawn as real ones; Silent Typing hiding
  others where set and showing them after a send; Message Link Embeds' allow list and compact
  preview; a reaction's time in **Apps ▸ Who Reacted**, and no avatars in a read-only channel.
  **Done when** each looks as its setting says.
- [M] **Presence settings as others see them.** Activity Editor on a game, Status While In Voice on
  joining and leaving a call (Auto DND must win while playing), and Music Rich Presence's member
  list field and logos, watched from a second account. **Done when** each shows there and the own
  status comes back.
- [S] **Questify's and Better Sessions' new settings.** Questify's notice filters, ignored ids and
  timer on a real listing, and the profile badge, whose id `quest_completed` is a guess. Better
  Sessions' periodic check needs a new login on the user's account, so ask first. **Done when**
  each holds, or the badge id is corrected.
- [M] **The message notice plugins.** Tested on wire shapes only. With a second account in the test
  server: Message Notifier names the server and channel, `/keyword-log` jumps to the match, Ping
  Notifications fires for a role mention, and Bypass Do Not Disturb fires only while the status set
  in Phoenix is Do Not Disturb. **Done when** each shows one notice, and none for own messages.
- [S] **Scheduled Messages across a relaunch.** In the test server: a message a minute ahead, one
  due while Discord is closed for a few minutes, and one more than an hour late. The save that
  removes an entry is queued before its send but written in the background, so a crash between the
  two could send it again. **Done when** the first two arrive once and the third gives a notice.
- [S] **Voice Join Messages in a friend's DM.** The line is a local ephemeral message with a made-up
  id. The DM is the user's own, so ask before opening one. Watch the proxy's log for an ack of
  that id going to Discord. **Done when** the line shows, nothing about it reaches Discord, and
  the DM's unread state stays right.
- [M] **Message Logger's lists, expiry, log pages and Hide From Loggers.** Tested on wire shapes
  only. In the test server: the ignore and allow lists, webhooks and a muted channel
  (`ignore_muted` makes the connect ask for the full READY); `keep_minutes` and
  `forget_at_launch`; a deleted file that is no image opening after a relaunch; `/message-log`
  with `page`, `user` and `everywhere`; `/message-log-clear` taking the tombstones away and
  staying cleared after a relaunch; and **Apps ▸ Hide From Loggers** on an own message, seen from
  a second account with a logger. **Done when** each holds and that logger keeps only the
  placeholder.
- [M] **No Blocked Messages in loaded history.** A hidden person's messages are blanked in loaded
  pages, so that a page keeps its length. In the test server with a second account blocked, then
  ignored: new messages, replies to them, history and AutoMod alerts. **Done when** nothing of
  theirs shows, no empty rows are left, and scrolling back still reaches older messages.
- [S] **Translated sends, DeepL and Auto Translate.** DeepL was never called with a real key. In
  the test server: a send with a mention, an emoji and a link goes out translated with all three
  intact, and a German message from a second account gets its English subtext, also after a
  reload. **Done when** both work with Google, and with DeepL if the user has a key.
- [M] **The voice plugins in a real call.** Tested on made-up voice states. In the test server with
  a second account: `/voice-log` after a join, mute, stream, soundboard sound and leave;
  **Voice Time** and `/voice-stats` after a few minutes, and again after a relaunch; `/voice-move`,
  `/voice-mute`, `/voice-unmute` and `/voice-disconnect`, right after launch and later; and Exit
  Sounds, whose held leave must never leave the user in the channel. **Done when** each answers or
  acts, and the others hear the exit sound while Phoenix shows the call as left.
- [M] **Sends that vibecord splits, joins or sends again.** In the test server: two quick messages
  with Message Burst (Phoenix gets the edited message as the answer, and no event with its nonce,
  so its pending copy may stay), 3000 characters with Split Large Messages (Phoenix may refuse
  them before the wire; then the plugin moves to a hook), a forward into a channel that refuses
  it with Better Forwards, and an `.mkv` with Fix File Extensions. **Done when** each arrives as
  its description says with nothing left pending.
- [M] **The filters on what arrives, in the real client.** Block Keywords, Clean Channel Names,
  Client-side Block, Content Warning, Hide Profile Cosmetics, Ignore Calls, Reply Ping Control,
  Silence Users, Sticker Blocker and Disable Cameras are tested on made-up payloads, and rest on
  wire shapes not yet seen from Discord: member list `ops`, `CALL_CREATE.ringing`, READY's
  `merged_members` and op 4 `self_video`. In the test server, each plugin on in turn. **Done
  when** listed words, users and stickers are gone or spoilered both live and after reloading
  history, history still scrolls past a blanked message, a decorated channel the user cannot
  manage shows its plain name, others lose their cosmetics and the user does not, a listed call
  does not ring but can be joined, joining voice sends no video and the camera button agrees, and
  each wire shape is written into `surface.md` with a `vibecord doctor` probe where one can tell.
- [S] **Sed Edit and Plus Reacts in the real client.** Both answer the send with a 204, and what
  Phoenix does with its pending copy of the message is unknown. In the test channel send
  `s/teh/the/` after a message holding `teh`, and `++` with an emoji picked and with `:fire:`
  typed (Plus Reacts reads both).
  **Done when** the edit and the reaction land, nothing is posted or left pending or failed, and
  if a 204 leaves something the answer is changed and `vibecord doctor` or `surface.md` says so.
- [S] **Polish Wording, Write Upper Case, Signature and Google That in the real client.** Tested on
  request bodies only. **Done when** `dont do that`, `hi. ok` and a signed message arrive as
  written by the plugins with no leftover pending copy, a skipped channel stays unsigned, and
  `/googlethat` posts one link with and without `engine`.
- [S] **Clear URLs with the ClearURLs rules.** The ruleset, its refresh at READY and the send
  path are unit-tested (`clear_urls.rs`, `clear_urls/rules.rs`); the old hand-written list was
  the one seen live. Not seen: the background fetch of `rules_url` through the real fetcher, and
  a send cleaned by a rule only ClearURLs has. In the test server, send one message holding
  `https://www.amazon.com/dp/B0/ref=sr_1_1?crid=2&qid=1` and
  `https://youtu.be/dQw4w9WgXcQ?si=x&t=5`. **Done when** the log shows the rules fetched once
  after READY and the message arrives as `https://www.amazon.com/dp/B0` and
  `https://youtu.be/dQw4w9WgXcQ?t=5`.

- [S] **Read All past 100 unread.** Pressed once on the user's account (December 2026): 86
  channels went out in one `ack-bulk`, Discord answered 204 and no server or DM badge was left.
  Not seen: more than 100 unread, where chunks go one at a time and a 429 waits out its
  `retry_after` (`read_all.rs`). **Done when** a press with well over 100 channels unread (a long
  time closed is enough) leaves no badge and the log shows the chunks in turn.
- [S] **Questify's new-quest notice.** Hiding by name was seen working on the real Quests home
  (`surface.md`), with no promo over the account panel. Not seen: a quest that Discord adds while
  vibecord runs, which only time brings. With `notify_new` on, keep a launch running across a
  day. **Done when** a quest that appears gives exactly one desktop notice naming it.

- [S] **Questify's auto-completion in the real client.** Enrollment, the video-progress and
  heartbeat request shapes, the `discordsays.com` achievement chain, 429 cooldowns, sequential
  stagger, resume, completion notices and the stop on a settings change are tested against the
  fake upstream and plugin unit tests only. With Questify on, `auto_enroll_quests` and
  `auto_complete_quests` on and an available quest's reward and task ticked in
  `auto_complete_rewards` and `auto_complete_tasks`, open the Quests home or wait for the
  listing, then watch the log and the Quests page: the quest enrols, reports progress on its
  schedule, completes, and shows its completion notice once. Try a play quest and an
  achievement-in-activity quest, and relaunch mid-completion with `resume_interrupted_quests` on.
  **Done when** a video, play and achievement quest each complete in the real account through the
  proxy, the log shows the expected POSTs and timers, a 429 wait is respected, with
  `auto_enroll_quests` off only quests accepted by hand are completed, and turning
  `auto_complete_quests` off (or unticking the running quest's reward) mid-run stops it, an
  achievement quest's grant still being removed, with only Orbs ticked in
  `auto_complete_rewards` an available collectible quest is neither enrolled nor completed, the
  "Quest started" notice comes when an entry starts, `/quests` lists the running quest with its
  progress, and the Quests page shows the quest accepted and its progress moving from the
  pushed `QUESTS_USER_STATUS_UPDATE`s without reopening it (if Phoenix ignores or chokes on that
  event, record the shape it wants in `surface.md`). Never run it on an account the user would
  mind losing quest access. With no console linked, a PlayStation or Xbox quest must stay
  unaccepted and be named by `/quests` as left alone; linking one starts it without a relaunch.
- [S] **Translate after an edit and from Apps.** Seen live on 2.0.101652 (December 2026, test
  server): the entry with its icon, someone else's message translated under it with no bot
  message, no thinking line and no false edit in Message Logger, an own message's translation in
  an embed, and **Hide Translation** restoring it. **Done when** an edit by the alt drops the
  translation, and **Apps ▸ Translate** on their message does the same as the top-level entry with
  no "thinking" line left behind.
- [S] **Profile themes in the real client.** No Profile Themes and Fake Profile Themes rewrite
  `GET users/<id>/profile`, whose route and fields come from the binary's strings
  (`.claude/rules/surface.md`), tested on profiles shaped like the web client's only. Phoenix
  may also draw a theme only for a Nitro account. With `VIBECORD_LOG=info,vibecord_proxy=debug`:
  with No Profile Themes on, open the profile of someone in the test server who has a Nitro
  theme, then the user's own; with Fake Profile Themes on, run `/profile-theme`, paste its text
  into the user's (or the alt's) bio and open that profile. **Done when** the log shows
  `GET users/<id>/profile`, the Nitro profile draws in the default colours while the user's own
  keeps its theme in the profile editor, the bio's hidden colours draw as a theme on a
  profile without Nitro, and the surface note drops "not yet seen on the wire".

- [S] **New Guild Settings in the real client.** Tested on events shaped like the web
  client's; whether Phoenix's `GUILD_CREATE` for a server joined while running carries
  `joined_at` has not been seen. Needs the user to join a server (an account action) with the
  plugin on. **Done when** the server shows muted with only mentions notifying, as the defaults
  say, right after joining, and a relaunch leaves other servers' settings unchanged.

- [S] **One Ping Per DM in the real client.** Tested on events shaped like the web client's;
  whether Phoenix skips the notification sound and desktop notice for a received message with
  `SUPPRESS_NOTIFICATIONS` has not been seen. Needs the alt to send three DMs in a row while the
  user's DM with it is not open. **Done when** only the first plays a sound and shows a notice,
  all three are unread, and after opening the DM the next one notifies again.

- [S] **Blur NSFW in the real client.** Tested on events shaped like the web client's; which
  of the `SPOILER_` prefix and the `IS_SPOILER` flag Phoenix reads is inferred from its
  strings. Needs an age-restricted channel in the test server with an image in it. **Done
  when** the image shows behind the spoiler cover, live and after scrolling back, and opens on
  a click.

- [M] **Music Rich Presence and plugin gateway commands in the real client.** Upstream
  commands (`Effect::Gateway`) are tested end to end against the fake gateway only. Needs the
  user's Last.fm user name and API key, or a ListenBrainz user name, and something scrobbling;
  for ListenBrainz, a scrobbler that sends MusicBrainz ids so a cover is found. With
  `VIBECORD_LOG=info,vibecord_proxy=debug`, launch with the plugin set up and play a song.
  **Done when** the alt sees the user listening with the song, artist, cover and the button
  within a minute, the user's status (and custom status) is unchanged, the activity goes when
  playback stops, and Discord did not close the gateway (no reconnect in the log).

- [S] **Greet Sticker Picker in the real client.** Tested on a request body shaped like the
  web client's; Phoenix's `/greet` body has not been seen. Needs a new member's welcome message
  in the test server (the alt joining, an account action) and a sticker id set. **Done when**
  waving answers with the chosen sticker, and with an id Discord refuses the wave fails
  visibly rather than silently.

- [M] **Message Logger's saved images in the real client.** Tested on the wire shape only:
  whether the CDN still serves a deleted message's attachment for a while is unknown, and so
  is whether Phoenix draws an image answered in its original format where it asked the media
  proxy for webp. Needs `save_images` on before a launch and an image the alt sends and then
  deletes (account actions). **Done when** the deleted message keeps showing its image, also
  after a relaunch, the proxy log shows the image answered from disk, and other images still
  load.

- [S] **UserPFP, Global Badges and Decor in the real client.** The CDN routes and fields are read
  from the binary, and nobody has seen Phoenix accept the made-up hashes. Needs the three plugins
  on before a launch and someone listed by each (`890228870559698955` had a Decor decoration in
  December 2026). **Done when** a listed person shows their UserPFP avatar in chat and on their
  profile, animated when the listed image is a GIF; a profile with a Vencord badge shows it after
  Discord's own badges, icon included; a Decor user shows their decoration; and other avatars,
  badges and emojis still load.

- [M] **USRBG in the real client.** The banner route is read from the binary and the made-up
  hash's acceptance by Phoenix is unseen. Needs the plugin on before a launch (the CDN is
  intercepted from then) and a user with a USRBG banner (the alt can request one, an account
  action) or any listed id. **Done when** that user's profile shows the USRBG banner, a user
  with a Nitro banner keeps it with `nitro_first`, and avatars and emojis still load.

- [S] **Valid User in the real client.** Phoenix's `unknown-user` placeholder is read from the
  binary; whether it learns users from a message's `mentions` for mentions in embeds is
  unseen. Needs a bot message whose embed mentions someone the client has not seen (a
  leaderboard). **Done when** the mention shows the name after the fetch, and the message is not
  marked as mentioning the user.

- [S] **Valid Reply in the real client.** Phoenix shows "Message could not be loaded", but which
  of its loads leave `referenced_message` out has not been seen. Needs a reply whose referenced
  message Phoenix does not load (an old reply, or one reached through search or pins). **Done
  when** the proxy log shows the fetch and the reply then shows its quote, or the entry records
  that Phoenix never receives such a reply and the plugin is retired.

- [S] **NSFW Gate Bypass in the real client.** The fields are read from the binary, not seen
  on the wire. Needs an account whose READY says `nsfw_allowed: false` (or none) and an
  age-restricted channel in the test server. **Done when** the channel opens without the age
  gate and its messages load, or, where Discord withholds them, the entry says so.

- [S] **No Screenshare Preview in the real client.** The route is read from the binary
  (`/streams/<key>/preview`), not seen on the wire. Needs a screen share in the test server and
  the alt watching the channel (an account action). **Done when** the proxy log shows the
  thumbnail `POST` answered locally, the share still runs, and the alt sees no preview image
  before joining it.

- [S] **iLoveSpam in the real client.** Tested on events and pages shaped like the web
  client's; which flag Phoenix reads is inferred from its flag names (`.claude/rules/surface.md`).
  Needs a channel with a message from an account Discord flags as a likely spammer, which the
  user may not have. **Done when** such a message shows in full with the plugin on and behind
  the notice with it off.

- [S] **Custom RPC, Ignore Activities, Custom Idle and Auto DND While Playing in the real client.** Tested on commands shaped like
  the web client's;
  whether Phoenix's IDENTIFY carries a `presence` and when it sends op 3 has not been seen.
  With `VIBECORD_LOG=info,vibecord_proxy=debug` and a `name` set, launch, then change the
  user's status once, and look at the profile from the alt. **Done when** the activity shows
  with its details, buttons and elapsed time (no later than after the status change), the
  user's custom status stays, a game named in Ignore Activities' `names` (or every game with
  `playing` in `hidden_kinds`) stays off the profile while running, Auto DND While Playing shows the user
  as Do Not Disturb to the alt while a game runs, hidden by Ignore Activities or not, but not for
  Custom RPC's own `playing` activity, and online after, and `.claude/rules/surface.md` records
  when Phoenix sends op 3 and whether it reports games on Linux. With
  Custom Idle on, leave the client untouched past its idle timeout: the alt keeps seeing the
  chosen status, and the log shows the op 3 Phoenix sent (the automatic idle's shape goes into
  `surface.md`).

- [S] **Show Me Your Name in the real client.** Tested on events and pages shaped like the web
  client's. With it on, open a test-server channel where someone has a nickname and a DM with
  someone who has a display name. **Done when** their messages show `Nickname (username)` and
  `Display (username)`, history loaded by scrolling does too, and what else picked up the pair
  (member list, DM list, profile) is recorded in `.claude/rules/builtin-plugins.md`.

- [S] **User Messages Pronouns in the real client.** Tested on profiles and messages shaped
  like the web client's. With the plugin on, open the alt's profile (with pronouns set) in the
  test channel, then have the alt send a message and reload the channel. **Done when** the
  alt's new and loaded messages show its name with its pronouns, and nobody whose profile was
  not opened changes.
- [S] **Override Forum Defaults in the real client.** Tested on READY and channel events shaped
  like the web client's; whether Phoenix's READY carries guild channels or its local cache
  supplies them is not known. With the plugin on, launch and open a forum in the test server
  whose server default is gallery. **Done when** it opens as a list sorted by date posted, and
  a forum created during the run does too.

- [S] **Show Song Name in the real client.** Whether Phoenix honours `status_display_type` on
  someone else's Spotify activity is unknown. Needs someone listening to Spotify. **Done when**
  the member list shows the song's name, or the plugin is removed.
- [M] **Login With QR, Profile Sets, Duplicate Category and Show Embeds against Discord.** The
  remote-auth routes (`/finish`, `/cancel`), `POST unfurler/embed-urls` and the profile fields are
  written from general knowledge and never sent. Each is an account action, so ask first.
  **Done when** a second device signs in only after `confirm` and `cancel` refuses one, a saved set
  brings back every field after an edit, a category in the test server is copied with its order
  and overwrites and the notice says so, and a link without a preview gets one.
- [S] **Local Time, Ask AI and Zip Preview in the real client.** **Done when** Apps ▸ Local Time
  answers for someone with a saved zone, an endpoint (ideally one on localhost) answers about a
  message within the fetcher's 20 seconds, and an uploaded ZIP lists its files, the CDN honouring
  the `Range` requests.

- [M] **Media Rich Presence with real services.** Each service's answer is written from its source,
  Plex's from Equicord's plugin alone, and stats.fm's `404` is only assumed to mean that nothing
  plays. No request has been sent, nor any TLS connection made to a port other than 443. Needs an
  account or server for each (the user's to give). **Done when** Jellyfin, Plex, Navidrome,
  AudioBookShelf, stats.fm and osu! through tosu each show what plays, with a cover for the last
  two, a pause clears it, it stands beside Music Rich Presence, and AudioBookShelf's 45 second
  window neither flickers nor lingers; a service nobody can check is said so in the README.

- [S] **Invite Defaults in the real client.** Tested on wire shapes only: what Phoenix puts in
  `POST channels/<id>/invites` from each place it makes an invite has not been seen. In the test
  server, turn Invite Defaults on with an expiry of 1 hour, 5 uses and temporary membership, then
  make an invite with the dialog untouched and one with a hand-picked expiry. Also check whether
  the dialog offers or preselects 14, 30 or 60 days (the client carries a default-invite-expiration
  experiment), which the plugin treats as a choice. **Done when** the first invite has the
  plugin's three terms in Server Settings' invite list and the second keeps what was picked.

- [S] **Status Presets in the real client.** Tested on wire shapes only, with made-up settings
  built from the public `discord-protos` definitions: Discord has never been asked for or sent
  `settings-proto/1` by it. In the test server, with another status setting changed from its
  default (do not disturb, say), save a status with a typed emoji and one with a server emoji,
  set each, set one with `minutes` 1, then `/status-clear`. **Done when** the client's user area
  shows each status and its emoji without a relaunch, the timed one goes after a minute, clearing
  removes it, and do not disturb and the other status settings are as they were throughout.

- [S] **Wait For Slot in the real client.** Tested on wire shapes only. Unknown: whether
  `GET /channels/<id>` answers as assumed, whether `READY_SUPPLEMENTAL` lists `voice_states` for
  every server (a server it leaves out gets no notice and no "has room" answer), and whether a
  notice shows. In the test server, give a voice channel a limit of 1, have someone sit in it,
  relaunch, run `/wait-for-slot` with its link, then have them leave; also try raising the limit,
  and an empty channel with a limit. **Done when** each wait gives exactly one notice naming the
  channel (and the server if its name is known) and the empty channel is said to have room.

- [S] **User Voice in the real client.** Tested on wire shapes only. Unknown: whether
  `GET /channels/<id>` answers as assumed when Phoenix's delta READY left the channel out, and
  whether `READY_SUPPLEMENTAL` lists the author's voice state. In the test server, relaunch with
  someone sitting in a voice channel and use **Apps ▸ Voice Channel** on a message of theirs,
  then again while they are muted and streaming. **Done when** both answers name the channel,
  company and flags (and the server if its name is known).

- [S] **Markdown Tables in the real client.** Tested on wire shapes only: how Phoenix draws the
  rewritten `content`, and that a wide table stays readable, have not been seen. In the test
  server, turn Markdown Tables on and have the other account send a table with all three
  alignments and one between two paragraphs, reply to one of them, and send one yourself. Scroll
  away and reload the channel. **Done when** the other account's tables show as aligned code
  blocks live, in the reply preview without breaking it and after the reload, and your own
  message and its edit box keep the text as typed.

- [S] **Summaries in the real client.** Tested on wire shapes only, taken from
  discord-userdoccers. Unknown: whether `GET /channels/<id>/summaries` answers a user account as
  documented, what it answers in a server without the feature, and how the list and its links look
  in Phoenix. In a server with summaries, run `/summaries` in a summarised channel, then
  `/summaries` with that channel's link from elsewhere, then in the test server. **Done when** the
  first two list the same summaries with links that jump to their first messages, and the third
  says there are none or none you can see.

- [S] **Tone Indicators in the real client.** Tested on message shapes only. In the test server,
  send `ok /j, really /srs` and a message with `/j` only inside a code span, then use **Apps ▸
  Tone Indicators** on both. **Done when** the first answer lists joking then serious and the
  second says there are none.

- [S] **Friendship ranks in the real client.** Tested on wire shapes only. Use **Apps ▸ Friends
  Since** on a friend's message, then turn `show_rank` off and use it again. **Done when** the
  first answer ends in the rank matching the date shown and the second has no rank line.

## vibecord application

- [S] **Save Favorite GIFs' check.** The settings were read only from a blob built by the tests.
  Run `/favorite-gifs`, then with `check`. **Done when** the count matches Phoenix's picker, the
  links called dead do not open, and the ones that open are not called dead (some hosts may refuse
  `HEAD`).
- [S] **Export Messages and Save Favorite GIFs' export.** Unit-tested only. In the test server,
  run **Apps ▸ Export Message** (in JSON and text), `/export-friends`, and `/favorite-gifs` with
  `export` (after a `check` and combined with `check`). **Done when** each file lands under
  `plugins/export-messages/` or `plugins/save-favorite-gifs/` in vibecord's data folder with the
  expected contents and the reply names it.
- [S] **Voice Message Transcriber against a real server.** Set `endpoint` to a local server
  (whisper.cpp's needs `--inference-path /v1/audio/transcriptions --convert`) and use Apps ▸
  Transcribe on a voice message in the test server, once with one that takes over 20 s.
  **Done when** both texts replace the loading message, shown only to the user.
- [S] **Sync's state on the pages, and a plugin left out.** Tested with simulated machines. Against
  a real sync server: stop it, change a setting and reopen the vibecord page on Linux and the panel
  on Windows; then leave a plugin out on one of two machines, change it on both, and include it
  again. **Done when** both pages show the failure and clear it after the next sync, and each
  machine keeps the settings it should.
- [M] **The first half of the added settings, in the real client.** Each is tested on made-up
  payloads only: Anonymise File Names' `consistent`, `date_format` and `spoiler_all`, Blur NSFW's
  `everywhere` and `skip_channels`, Ignore Activities by application id and as an allow list, No
  Reply Mention's exceptions, One Ping Per DM's `ignore_users`, View Icons' `format` and `size`,
  Platform Indicators' `show_bots` changed mid-session, Relationship Notifier's `role_removals`,
  ReviewDB's `hide_blocked` and `hide_times`, Copy Emoji Markdown's `copy_unicode`, Fake Profile
  Themes with `nitro_first` off, Greet Sticker Picker as a message (does Phoenix take the message
  as the greeting's answer?), Show Connections' `show_github_orgs`, `/hidden-attachments
  show_all`, and a `rules_url` that answers with HTML. **Done when** each does what its
  description says.
- [S] **The settings page with every built-in listed.** The control socket's answer passed its old
  64 KiB cap at 110 plugins, which would have left the page empty; responses now have a cap of
  4 MiB. **Done when** the in-client page lists every plugin and opening it is not slower.
- [M] **The lookup commands in the real client.** Tested through their plugin hooks only. In the
  test server, with each plugin on: **Decode Base64** on `dmliZWNvcmQ=`, **Copy Profile Colors** on
  a themed profile, **Copy Status URLs** on an activity with buttons (whether presences carry
  `session_id` and the metadata route takes the application id is unknown), **Find Reply**, the
  three `/jump-to` choices (also in a direct message), **Last Active**, **GitHub Repos**, **Song
  Link** on a Spotify link, `/in-role` (Discord may refuse it without Manage Roles), **Repeat
  Message** with an attachment and with `as_reply`, `/view-raw-channel` and `/view-raw-server`.
  **Done when** each answers as its description says.
- [S] **Hide Messages in the real client.** The pushed `MESSAGE_DELETE` carries an extra
  `vibecord_local_hide` field so that Message Logger lets it pass, and a hidden message is taken
  out of later pages, which Phoenix may read as the start of the channel. **Done when** a hidden
  message stays gone through a reload with Message Logger on, older messages still load above it,
  and it returns after a relaunch.
- [M] **Starting a crashed plugin again, and the notice for unsaved data.** Tested with stand-in
  plugins only. With a build whose plugin panics once on purpose, check that the in-client page and
  `/vibecord` name the hook and the message, switch it on again from each, and see it work with its
  saved data; then make a plugin's data directory read-only and run `/tag-add` twice. **Done
  when** it runs again, a second panic keeps it off, and the save gives exactly one notice.
- [S] **`/vibecord` in pages.** Tested on the built-in list only. After a relaunch, page
  `/vibecord` to the last plugin and turn it on, then run `/vibecord plugin:<part of a name>`.
  **Done when** the page buttons draw, disabled at the ends, and Phoenix sends the typed text,
  which opens that plugin.
- [S] **Vencord parity commands in the real client.** Seen answering in the test server
  (December 2026): `/server-info`, `/jump-to-top` in a server channel (its link scrolls to the
  first message in place), `/tag-add` with `{{who=you}}` and `/tag` with and without `values`
  (sent as the user's own message, "hello you" and "hello world"), `/smug` (posts `ಠ_ಠ`),
  **Apps ▸ User Link** and **Apps ▸ Permissions** on the user's own message (owner: every
  permission) and on another member's message in a channel without overwrites (no roles but
  @everyone, the server list, "same as server"), **Apps ▸ Reverse Image Search** on an uploaded
  image and on a YouTube link's embed ("Embedded image", the same four), **Apps ▸ View Icons**
  on the user's own message (avatar and banner), `/server-icons` in a server with none, `/tag`
  with `ephemeral` (answered only to the user, nothing sent), `/sessions` and `/session-name`
  (the named session listed under its name), **Apps ▸ Who Reacted** with two unicode reactions
  (each emoji with its reactor) and **Unsuppress Embeds** on the user's own link message whose
  preview Phoenix's remove button had taken off (the preview came back; run over the control
  socket, as the **Apps ▸** submenu search closed under the pointer). The rest are tested
  through their plugin hooks only. In the test channel, with each plugin on: **Apps ▸ View Icons** on a message of someone with
  a server avatar; `/create-friend-invite`, `/view-friend-invites`
  and `/revoke-friend-invites` (opening the link from the alt); `/track`, `/album` and `/artist` while Spotify plays on
  the account; `/pause-invites` then `/resume-invites` in the test server
  (an invite from the alt fails in between); **Apps ▸ Emoji Markdown** on a message with custom emojis and
  reactions; **Apps ▸ Friends Since** on a friend's message; **Apps ▸ User Reviews** and
  `/server-reviews`; **Apps ▸ Who Reacted** on a message with a custom reaction;
  **Apps ▸ Clone Expressions** on a message with another server's emojis and on one with a sticker;
  **Apps ▸ Permissions** on the alt's message in a channel with overwrites and in a thread;
  **Apps ▸ Mutual Group DMs**, **Apps ▸ Connections** on the alt's
  message; `/petpet` on the alt (the GIF animates and its transparent corners show the
  channel behind them); `/edit-user` on the alt with a name, then a relaunch (the alt shows under it in
  messages, the member list and its profile); **Apps ▸ AutoMod Context** on an AutoMod alert in the test server's alert channel; the startup notice of Better Sessions (it needs a new login on the user's account, an account
  action to ask the user for);
  `/jump-to-top` in a DM with the alt.
  **Done when** each answers in the client as its row in
  `.claude/rules/builtin-plugins.md` says and every link opens the search it names.

- [S] **Message Logger in a busy channel.** The saved log, `/message-log` and the tombstones
  inserted into message pages were seen after a relaunch in the test server (December 2026):
  `/message-log` listed both deletions and the edit with its earlier text and times, and
  `~/.local/share/vibecord/plugins/message-logger.json` held them. Not seen: a busy channel.
  **Done when** a channel with many edits and deletions scrolls and loads without a hitch with
  the plugin on.
- [M] **Relationship Notifier in the real client.** Tested on READY and events shaped like
  Discord's and on the effect queue. Phoenix's READY was seen live (all guilds and
  relationships, only part of `private_channels`, `surface.md`), after the user got false "no
  longer in" notices that the partial group list explains; groups now merge instead. A desktop
  notification has not been seen by vibecord's own checks. With the plugin on, launch once so it saves a snapshot, then from another client (the
  user's alt or a friend) unfriend the account and remove it from a test server, once while
  Phoenix runs and once while it is closed. **Done when** each removal shows a desktop
  notification naming who or what, the user's own removals show none, and a plain relaunch with
  nothing changed shows none either (no false "no longer in" from a partial READY).

- [S] **Original Images in the real client.** With the plugin on, the media proxy is
  intercepted and resized attachment requests lose `width`/`height` (`.claude/rules/surface.md`).
  The `live-check` skill's curl run confirms the launch adds `media.discordapp.net` to the
  interception (vibecord's issuer, the request reaching Discord); the rewrite is tested against
  the fake upstream only. Phoenix keeps every image it loaded or sent in
  `~/.config/discord/phoenix/media` and never fetches it again, so an image the account posted
  or already saw shows no request (seen December 2026). Launch with it on and
  `VIBECORD_LOG=info,vibecord_proxy=debug`, and open a large image the client has never shown,
  posted by the alt while Phoenix is closed. **Done when** the log shows the media-proxy request without `width`/`height`, the image
  shows at its original resolution when opened, chat scrolling stays smooth, and the request shape
  in `surface.md` drops "not yet seen on the wire".

- [S] **Media Links on a voice message.** **Apps ▸ Media** was seen on an image, a `.txt`
  file and a Lottie sticker (December 2026). Left: a voice message, which only Discord's mobile
  app records, so it needs the user's phone or the alt. **Done when** the voice message is
  listed under **Voice message** with its length.

## Launching

- [S] **No RPC against the real client.** The shim's `bind` is tested on address bytes and, in a
  test process, on Unix sockets in a temporary directory; Phoenix's RPC server has never met it.
  Turn `no-rpc` on, restart Discord, then list its listeners (`ss -lxp` for `discord-ipc-`, `ss
  -ltnp` for ports 6463 to 6472). Check that the client starts and logs that every slot is taken,
  that a `vibecord run -- discord://…` link still reaches it, and that turning the plugin off and
  restarting brings the server back. **Done when** all of that holds with no crash.

- [S] **The log file of a real launch.** Tested without Discord. Start it from the menu on Linux and
  from the installer on Windows, then click the menu entry again. **Done when** the path
  `vibecord paths` names holds that launch, the second click leaves it alone and the launch before
  is in `vibecord.previous.log`.
- [M] **Going back a version, and updating offline, on an installed copy.** Tested against made-up
  records only. After a real update run `vibecord update --back`, and once the installer's **Go
  back**, with Discord open and closed; then run `vibecord update` offline with a finished build
  waiting. Both versions must hold this feature, since an older one ignores the skip. **Done when**
  the old version is installed and stays through the automatic check until the next passing push,
  and the waiting build installs offline.
- [S] **`vibecord plugins set` and `reset` while Discord runs.** Tested over a control socket served
  by a test. With Discord running through vibecord, set and reset one setting and turn a plugin off
  and on. **Done when** the page and the plugin's behaviour follow at once and `config.toml` keeps
  its comments.
- [S] **Starting at login through vibecord.** With the installed copy, Phoenix's start-at-login
  entry was seen pointed at vibecord within a second of Phoenix rewriting it, the switch still
  read on, and turning it off deleted the file (`.claude/rules/launch.md`). Logging in with it on
  has not been tried. Turn the switch on in a run through the installed vibecord, log out and in.
  **Done when** Discord comes up with `vibecord hooks` reporting that launch, and `vibecord
  uninstall` (then `vibecord install` again) leaves Phoenix's line back in the file.

- [S] **A `discord://` link clicked in Firefox.** `vibecord run` hands its link to the running
  client (`.claude/rules/launch.md`): seen from the installed copy and through `xdg-open`, the
  client navigating at once with no second Phoenix, but not yet from a click in a browser.
  Firefox has no saved choice for `discord://`, so it asks first. With Discord running through
  vibecord, click a `discord://-/channels/@me` link in Firefox and pick Discord. **Done when**
  the client shows the Friends page, the journal shows vibecord's `handed this launch to it`, and
  no second `discord-phoenix` process appears.

## In-client injection

- [S] **Loading Quotes on the real connecting screen.** The `loading-quotes` hook installs on
  2.0.101321 at the loading line (`0x10c2f8e6`), but Phoenix has not drawn its connecting screen
  in a live launch: it starts on the UI of its local cache, and a gateway held back 25 seconds at
  the proxy (gateway state `Connecting` throughout) still drew no loading line (no call of the
  detour, checked with log markers). The screen needs a start without that cache, such as a
  fresh sign-in or a new profile (`~/.config/discord/phoenix`), which is the user's to allow.
  Then look at its line, and again with `custom_quotes` set and `preset_quotes` off. **Done
  when** the screen shows a vibecord or custom quote that stays put rather than flickering, with
  no crash.

- [S] **The vibecord page on the user's own display.** On the private nested display the
  overview, the two-column grid, the **Settings** and **Back to all plugins** links and every
  switch redraw at once (`.claude/rules/inject.md`). On the user's own display and window size,
  open the page, click a switch and a **Settings** link, and leave the pointer still. **Done
  when** the grid's columns are even, the switch flips and the plugin's view opens at once; if
  a redraw lags, file it in `FEATURES.md` with what `Window::refresh` did.

## Settings sync

- [M] **Settings sync through a deployed vibecord-server.** Login, sealing, merge, conflicts and
  the rollback check are tested against the real server on loopback with a fake Discord
  (`vibecord-server`'s flow test, the CLI's two-machine test), never against Discord's real
  OAuth or across machines. The user deploys the server on their own host
  (`docs/sync-server.md`). **Done when** `vibecord sync login` there completes Discord's consent
  and the passphrase prompt, a plugin turned on through `/vibecord` on one machine is in the
  other's `config.toml` and running after its next launch, `sync status` shows no waiting
  changes on both, a tag added with `/tag-add` on one machine answers `/tag` on the other after
  its next launch, and an account outside `allowed_users` is turned away on the consent's
  return.

- [S] **Devices and a new passphrase on a deployed server.** Tested with simulated machines and the
  real server code, the terminal prompts never. Needs the deployed server and two machines, both
  signed in again so they have names. **Done when** each lists the other by name, one revoked from
  the other can no longer sync, and after a passphrase change the other machine, holding an
  unsent setting, says to enter the new one and after `vibecord sync passphrase --enter` both have
  that setting.
