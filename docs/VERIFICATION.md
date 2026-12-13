# Verification

Built and tested headless, never seen in the real client. The `live-check` skill covers the launch
path without Phoenix; a real run is `./target/debug/vibecord run` with Discord closed first. Live
UI checks happen in the user's test server only (never in their DMs).

## In-client layer

- [S] **A file's name switch in the message box.** `upload-tile` and `file-name-toggle`
  (`inject.md`) resolve offline against the 2.0.101321 binary mapped with its relocations (tile
  `0xf900660`, child call `0xf5e8947`, `make` `0xf424a94`, `on_click` `0xf424acb`, `child`
  `0x10c1ec14`, translate `0x1335e700`, icons 617 and 615), the control socket's `control` and
  the plugin's marks are tested, but nothing has been drawn or clicked: the button's struct
  layout, the click handler's `(data, event, window, app)` call and Phoenix uploading a file only
  at send time (so a mark set in the box is there for `POST channels/*/attachments`) are read
  from code. With Anonymise File Names on, attach two files in the test channel's message box.
  **Done when** `vibecord hooks` shows `upload-tile` and `file-name-toggle` installed, each tile
  shows a lock-text button just left of its bin, a click on one turns it into the plain text
  icon, and the message arrives with that file under its own name and the other anonymised;
  with `anonymise_by_default` off the files keep their names until switched.

- [S] **Better GIF Picker opening on the favourites.** The `gif-picker-favourites` locator
  resolves on the 2.0.101321 binary laid out from the file (render `0xcea3ef7`, `select_tile`
  `0xcea2213`, tiles `0xce9d508`, tile size 0x38, kind 0x31, `view` 0x48e, `result` 0x48f) and is
  unit-tested, but it has never run in Phoenix: calling `select_tile` from inside the picker's
  render, and `result` starting at `0xff`, are read from the code only. With Better GIF Picker
  on, open the GIF picker from the composer in the test channel, close it and open it again,
  once with the front page cached and once right after a relaunch (tiles still loading), then
  press **Back**, open Trending and go back. **Done when** `vibecord hooks` shows
  `gif-picker-favourites` installed, the picker opens on Favorites (after the tiles load on the
  first open) without a crash or a stuck frame, **Back** shows the tiles and stays there, and
  with the plugin off the picker opens on the tiles as before. If the picker draws the refreshed
  design (`gif-refresh-front` strips), note whether it still opens on Favorites.

- [S] **Hide Open DM Bubble in the real client.** Under the gdb harness on 2.0.101321 both
  hooks install (`open-place` at the place apply, `rail-dm-bubble` at the rail's DM filter, as
  `inject.md` describes) and the locators are unit-tested, but no window has been opened with it,
  and that a DM place is tag 4 with the channel at +8 is read from `open_place.rs`'s
  open-a-private-channel path, not seen. DMs are off limits for live checks, so the user turns the
  plugin on (it is off by default) and runs it themselves after a relaunch through vibecord.
  **Done when** `vibecord hooks` shows `open-place` and `rail-dm-bubble` installed, a message from
  someone else in the DM or group DM the user has open shows no bubble in the rail, a message in
  another DM still shows its bubble, and with the plugin off the open DM's bubble pops in and out
  again.

- [S] **Call Timer through a gateway reconnect.** Seen live (December 2026, test server): joining
  General drew `Voice Connected · 0:05` counting up with the pointer still, it held for seven
  minutes with hovers, clicks and channel switches (hovering rolls the line to Phoenix's own
  **Voice Details**, which is Phoenix's), and leaving cleared it. The user reported the timer
  vanishing at random mid-call; the likely cause was READY clearing the call when Phoenix
  re-identifies after a dropped gateway while voice stays up, which READY no longer does.
  **Done when** a call kept through a gateway reconnect (suspend and wake, or a network drop
  of under a minute) still shows the timer from the original start, and a long call (an hour
  or more) never loses it. If it still vanishes, the other suspects are a status line drawn
  outside `call-timer-redraw`'s row (`ROW_TIME` unset) and an op 4 with a `null` channel for
  another guild ending the call. Check minute-only mode too.

- [S] **Platform icons beside the name in chat, the friends lists and profiles.** Seen live
  (December 2026): in the member list after names; on the Friends page, in the DM list and on
  profiles beside the name but sitting high, and only after a hover; in chat, under the name with
  both `inline-block` and an `inline-flex` row, then beside the name inside a row with it but
  overlapping the time, which stays where the name alone ends, and only about ten seconds after
  the channel opened, then left of the name in the header's first slot (the time still right of
  it). Chat now puts its icon row in the header's first item, seen live right of the name and
  before the time, and asks again for an unknown author after 100 ms; that icons wait for a
  redraw is in `BUGS.md`. The GPUI rows get
  `items_center` and the hooks ask the plugin during the draw; all 27 hooks install on
  2.0.101321. With Platform Indicators on, in the test server, the
  user looks at someone online from a phone and a desktop. **Done when** the icons follow that
  person's name on the same line, vertically centred and spaced from the name and the time, on
  their messages (a live one and one loaded by scrolling up) within a second of the channel
  opening, on the Friends page, in their DM in the Direct Messages list (a group DM shows none),
  in their profile popout and full profile, right after Discord starts and without hovering; a
  status change shows at once; turning a place's switch off removes the icons there at the next
  redraw; scrolling stays smooth; and the third member row builder (`0x1048c755`, likely the
  group DM member list) shows them too.

- [S] **Platform icons on the Active Now cards.** `active-now-platforms` installs on 2.0.101321
  (its prologue pattern ended in wildcards and never parsed, which made it `NotFound` at its first
  launch), but nothing has been drawn: wrapping the returned `fsb-name` `Div` in a row and its
  callers styling the row instead are read from code. With Platform Indicators on, open the
  Friends page while a friend on two platforms shows in Active Now. **Done when** both icons
  follow their name on the card, the card keeps its width and long names still truncate, hover
  and the expanded card work, and the `active_now` switch removes the icons.

- [S] **The Silent Typing button in the light theme.** Seen in the dark theme in the composer of
  the test server (December 2026): the keyboard sits at the end of the row, after the send
  button, centred and sized like the gift, GIF, sticker and emoji buttons, grey like them while
  off and the red crossed keyboard while on; a click flips `silent-typing` in `config.toml` and
  typing with it on is answered locally (`channels/*/typing` 204 in the proxy log). Not seen: the
  light theme, which needs the user's appearance setting changed. **Done when** the user
  switches to the light theme once and the keyboard matches the attach button's colour while
  off and the theme's red while on.

## Network layer

- [S] **Questify on the real Quests page.** Built and tested on quest objects shaped after
  Equicord's types (snake_case on the wire); the field names are in the 2.0.101321 binary (the
  `quests` doctor probe), but no live `quests/@me` answer has been read. With Questify on and
  `VIBECORD_LOG=info,vibecord_proxy=debug`, open the Quests home once with nothing hidden, then
  with `hide_orbs` or a `hidden_terms` entry naming a listed game. **Done when** the hidden quest
  is gone from the page and the rest stay, no sponsored quest promo shows over the account panel,
  and a quest that appears later gives one desktop notice; if a field differs from what
  `questify.rs` reads, fix it and record the real shape in `surface.md`.

- [S] **Anonymise File Names on a real upload.** Phoenix's binary points to the upload-URL flow
  for files (`.claude/rules/surface.md`), and the plugin now renames them in
  `POST channels/*/attachments` and the message send that follows, but no file has been sent
  during a vibecord run. With the plugin on and `VIBECORD_LOG=info,vibecord_proxy=debug`, have the
  user send a file in their test channel. **Done when** the log shows the `attachments` request
  then a JSON message send, the file appears in the channel under the anonymised name, and the
  surface note drops "not yet seen on the wire"; if Phoenix sent multipart instead, the multipart
  parsing goes back into `BUGS.md`.

- [S] **Hide Quests in the member list and the Quests home.** At startup Hide Quests answers
  `GET /quests/@me` and `GET /quests/get-decisions` itself, the client takes the empty answers
  without a warning, and the account panel shows no promo (`.claude/rules/surface.md`). Not
  seen: a server's member list, where quest promos also show, and the Quests home, which needs a
  click in the DM sidebar's column. With `VIBECORD_LOG=info,vibecord_proxy=debug` and the user's
  OK for those two views, open them. **Done when** neither shows a quest or orb promo, the log
  has `answered by a plugin` for every `/quests` request and no `/quests` request without one,
  and any quest route or event the log shows that `surface.md` lacks is added there and to the
  plugin.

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

- [M] **Message Link Embeds, DeArrow and background fetches in the real client.** Background fetches
  (`Effect::Fetch`, `.claude/rules/app.md`) are tested end to end against the fake upstream
  only, and whether Phoenix draws a `rich` embed with an author icon and image pushed in a
  `MESSAGE_UPDATE` has not been seen. With the plugin on and
  `VIBECORD_LOG=info,vibecord_proxy=debug`, post a link to an older message with an image in the
  test channel, then relaunch and scroll back to it. **Done when** the preview (author name and
  avatar, text, image) appears under the link within a second or two both times, the log shows
  the background fetch using the client's session, and a link into a channel the account cannot
  see shows nothing. With DeArrow on, post a popular YouTube video: **done when** its embed's
  title and thumbnail change to DeArrow's within a few seconds of the unfurl, and stay changed
  after scrolling away and back.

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

- [S] **GIF Provider Switcher in the real client.** The routes are read from the binary and
  the answers built in Discord's web shape; Phoenix's own parsing of them is unseen. **Done
  when** with `provider = "tenor"` and then `"giphy"` the picker's trending page, a search and
  its suggestions show the provider's GIFs, picking one sends it, and with a wrong key the
  picker still shows Discord's own results.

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
  `hide_playing`) stays off the profile while running, Auto DND While Playing shows the user
  as Do Not Disturb to the alt while a game (or Custom RPC with `activity_type = "playing"`)
  shows and online after, and `.claude/rules/surface.md` records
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

## vibecord application

- [S] **Edit History in the real client.** The `/vibecord` panel (plugin select, toggles, a
  choice select, **Edit values** and its modal), **View Raw**, **View JSON** and **Remove From
  Log** were seen answering in the test server (December 2026), every interaction answered
  locally. **Apps ▸ Edit History** has not been run on a message with logged versions. Have the
  alt edit a message twice (or set `ignore_own_edits` off and edit one), then run it. **Done
  when** it lists the earlier texts with their times.
- [S] **Vencord parity commands in the real client.** Seen answering in the test server
  (December 2026): `/server-info`, `/jump-to-top` in a server channel (its link scrolls to the
  first message in place), `/tag-add` with `{{who=you}}` and `/tag` with and without `values`
  (sent as the user's own message, "hello you" and "hello world"), `/smug` (posts `ಠ_ಠ`),
  **Apps ▸ User Link** and **Apps ▸ Permissions** on the user's own message (owner: every
  permission). The rest are tested through their plugin hooks only. In the test channel, with
  each plugin on: **Apps ▸ Reverse Image Search** on a message
  with an image and on one with an embed; **Apps ▸ View Icons** on a message of someone with a
  banner and a server avatar, and `/server-icons`; `/create-friend-invite`, `/view-friend-invites`
  and `/revoke-friend-invites` (opening the link from the alt); `/tag` with `ephemeral`; `/track`, `/album` and `/artist` while Spotify plays on
  the account; `/pause-invites` then `/resume-invites` in the test server
  (an invite from the alt fails in between); **Apps ▸ Unsuppress Embeds** on a message whose
  link preview was removed; **Apps ▸ Emoji Markdown** on a message with custom emojis and
  reactions; **Apps ▸ Hide Attachments** on a message with an image, a relaunch, and again to
  show it; **Apps ▸ Friends Since** on a friend's message; **Apps ▸ User Reviews** and
  `/server-reviews`; **Apps ▸ Who Reacted** on a message with a unicode and a custom reaction;
  **Apps ▸ Clone Expressions** on a message with another server's emojis and on one with a sticker;
  **Apps ▸ Permissions** on the alt's message in a channel with overwrites and in a thread;
  **Apps ▸ Mutual Group DMs**, **Apps ▸ Connections** on the alt's
  message; `/petpet` on the alt (the GIF animates and its transparent corners show the
  channel behind them); `/edit-user` on the alt with a name, then a relaunch (the alt shows under it in
  messages, the member list and its profile); **Apps ▸ AutoMod Context** on an AutoMod alert in the test server's alert channel; `/sessions`, then `/session-name` on one (the startup notice of Better Sessions needs a new
  login on the user's account, an account action to ask the user for);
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
  the fake upstream only. Launch with it on and
  `VIBECORD_LOG=info,vibecord_proxy=debug`, and open a channel with a large image in the test
  server. **Done when** the log shows the media-proxy request without `width`/`height`, the image
  shows at its original resolution when opened, chat scrolling stays smooth, and the request shape
  in `surface.md` drops "not yet seen on the wire".

- [S] **Media Links in the real client.** **Apps ▸ Media** is tested on message objects shaped
  like Discord's, never on one Phoenix fetched. In the test channel, post an image, a small
  `.txt` or `.rs` file, a sticker and a voice message, and run it on each. **Done when** every
  link opens the file, the sticker link shows the sticker, the voice message is labelled with
  its length, and the text file's contents show in a code block.

## Launching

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
