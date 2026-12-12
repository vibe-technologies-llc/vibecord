# Verification

Built and tested headless, never seen in the real client. The `live-check` skill covers the launch
path without Phoenix; a real run is `./target/debug/vibecord run` with Discord closed first. Live
UI checks happen in the user's test server only (never in their DMs).

## In-client layer

- [S] **Call Timer in a real call.** The `call-timer` hook installs on 2.0.101321 (`vibecord
  hooks`), and the plugin and hook are tested apart, but no call has been made with it on. With
  Call Timer on, the user joins a voice channel. **Done when** the voice panel reads `Voice
  Connected · 0:05` and counts up while the pointer stays still, restarts from `0:00` after
  moving to another channel, and goes away on leaving. If it does not tick on its own, the panel
  caches its status (the status row copies a cached status unless a byte of its state is `2`,
  `0xe529cfb` in 2.0.101321): time it with `eprintln!` markers in the detour, then try
  `Window::refresh` (`inject.md`) on the window the panel draws into, and failing that notify
  the panel's view, and record what Phoenix does in `inject.md`.

- [S] **The Silent Typing button in the composer.** `silent-typing-button` installs on
  2.0.101321 and its button was drawn and clicked live, but only as a temporary preview in the
  server rail, since the composer needs an open channel. There it showed the keyboard grey, a
  click turned `silent-typing` on in `config.toml` and the icon to the red crossed keyboard, and a second click turned it
  off. In the composer (seen by the user, December 2026) it drew 6 px above the other icons,
  since the button lacked the attach button's centring calls; it now makes them, resolved live
  to the same three functions. With the user's OK, open their test channel. **Done when** the
  button's icon is centred like the other buttons' and the button sits in the composer's row with the gift, GIF, sticker and emoji buttons at their size and spacing, its
  keyboard is the colour of the attach button's icon while off and the theme's red crossed while
  on (in the dark and the light theme; the colours come from the composer's frame, never read
  there yet), a click flips the plugin and the icon, and typing with it on sends no typing
  indicator (the proxy log shows `channels/*/typing` answered locally).

- [S] **A Read All button click.** `read-all-button` draws a Read All tile (double check icon)
  under Home while Read All is on, seen live; it was never clicked, since a click marks the
  account read. With the user's OK and some channels unread, click it. **Done when** every
  unread badge clears within a few seconds, the log shows `read-states/ack-bulk` requests
  answered `2xx`, and the badges stay clear after a relaunch.

## Network layer

- [S] **Message Logger's faint deletions and own edits in the real client.** Seen live: an edited
  message shows its earlier versions as faint subtext marked `(edited)`, and the `red` style's
  `ansi` block renders coloured. Not yet seen: the `faint` default for deletions and an edit of
  the user's own message. **Done when** a deleted message shows as faint lines ending in
  `(deleted)` with no code block, editing one of the user's own messages (with `ignore_own_edits` off)
  starts the edit box from its own text, and what Phoenix drew is recorded in
  `.claude/rules/builtin-plugins.md`.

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

- [S] **Message rewrites of the Vencord parity plugins.** Unindent, Normalize Message
  Links, Silent Messages, Text Replace and Send Timestamps rewrite sends (and all but Silent Messages edits),
  tested on request bodies only. In the test channel, with each plugin on,
  send a message it should change: an indented code block for Unindent, a
  `canary.discord.com/channels/…` link for Normalize Message Links, any message for Silent
  Messages (it shows the silent bell and pings nobody), a plain and a `/…/gi` rule added with
  `/text-replace-add` for Text Replace, which also survive a relaunch, and `<2:30pm>` for Send Timestamps (it shows
  that time today in the user's zone). **Done when** each
  message arrives rewritten as its row in `.claude/rules/builtin-plugins.md` says, and editing
  it afterwards starts from the rewritten text.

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

- [M] **`/vibecord` panel and Apps entries in the real client.** Phoenix fetched
  `users/@me/application-command-index` live and its context menu has **Apps ▸**, but the
  injected application has not been seen there yet (`.claude/rules/app.md`). Open the picker,
  run `/vibecord`, use each control (plugin picker, on/off, a toggle, a choice, **Edit values**
  and its modal), then **Apps ▸ View Raw**, **View JSON**, **Edit History** and **Remove
  Deleted**. Record in `app.md` what Phoenix needed that the fake upstream did not (body
  encoding of `POST /interactions`, fields it requires on the injected messages, whether it
  sends a resolved message). **Done when** each one answers in the client without "The
  application did not respond", a panel change lands in `config.toml`, and nothing for the
  vibecord application id reaches Discord.

- [S] **Vencord parity commands in the real client.** Each is tested through its plugin hook
  only. In the test channel, with each plugin on: **Apps ▸ Reverse Image Search** on a message
  with an image and on one with an embed; **Apps ▸ View Icons** on a message of someone with a
  banner and a server avatar, and `/server-icons`; `/create-friend-invite`, `/view-friend-invites`
  and `/revoke-friend-invites` (opening the link from the alt); `/tag-add` with a `{{who=you}}` placeholder, then `/tag`
  with and without `values` (the tag arrives as the user's own message) and with `ephemeral`; `/track`, `/album` and `/artist` while Spotify plays on
  the account; `/server-info`; `/pause-invites` then `/resume-invites` in the test server
  (an invite from the alt fails in between); **Apps ▸ Unsuppress Embeds** on a message whose
  link preview was removed; **Apps ▸ Emoji Markdown** on a message with custom emojis and
  reactions; **Apps ▸ Hide Attachments** on a message with an image, a relaunch, and again to
  show it; **Apps ▸ Friends Since** on a friend's message; **Apps ▸ User Reviews** and
  `/server-reviews`; **Apps ▸ Who Reacted** on a message with a unicode and a custom reaction;
  `/smug` with a message; **Apps ▸ Clone Expressions** on a message with another server's emojis and on one with a sticker;
  **Apps ▸ Permissions** on the alt's message in a channel with overwrites and in a thread;
  **Apps ▸ Mutual Group DMs**, **Apps ▸ Connections** and **Apps ▸ User Link** on the alt's
  message; `/petpet` on the alt (the GIF animates and its transparent corners show the
  channel behind them); `/edit-user` on the alt with a name, then a relaunch (the alt shows under it in
  messages, the member list and its profile); **Apps ▸ AutoMod Context** on an AutoMod alert in the test server's alert channel; `/sessions`, then `/session-name` on one (the startup notice of Better Sessions needs a new
  login on the user's account, an account action to ask the user for);
  `/jump-to-top` in the test channel and in a DM with the alt (the link scrolls to the first message).
  **Done when** each answers in the client as its row in
  `.claude/rules/builtin-plugins.md` says and every link opens the search it names.

- [S] **Convert Units in the real client.** Unit Converter answers **Apps ▸ Convert Units**
  (`.claude/rules/builtin-plugins.md`), tested on its parser and through the plugin hook only.
  In the test channel, post a message with imperial units (`5'11", 3 miles, 72°F, 16 fl oz`)
  and run the command on it, then once more with `system = "imperial"` on a metric message.
  **Done when** each reply lists the conversions in the client, and a message without
  convertible units says so.

- [S] **Message Logger's saved log in the real client.** The log is saved through the effect
  queue and restored at launch (`.claude/rules/builtin-plugins.md`), tested in the plugin and on
  the queue only. In the test channel, edit and delete a message during a vibecord run, relaunch,
  and run `/message-log` there. **Done when** both show with their text, earlier versions and
  times, `~/.local/share/vibecord/plugins/message-logger.json` holds them, and a busy channel
  with many edits does not slow the client.

- [S] **Message Logger's deletions and edits after a relaunch.** Message pages
  (`GET channels/<id>/messages`) now get logged deletions inserted and logged edits'
  earlier versions shown (`.claude/rules/builtin-plugins.md`), tested on pages shaped like
  Discord's only. Phoenix may keep its own message cache across launches and skip the fetch,
  or refuse a message the server did not list. In the test channel, edit and delete a message
  during a vibecord run, relaunch, open the channel and scroll up past both, then run
  **Apps ▸ Remove From Log** on each. **Done when** both show as they did before the relaunch
  in their places, scrolling back to them from a later page finds them, and Remove From Log
  takes the deletion away and leaves the edited one with its current text only, also after
  another relaunch.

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

- [S] **Translate in the real client.** Translate answers **Apps ▸ Translate** from a web fetch
  to Google Translate (`.claude/rules/builtin-plugins.md`), tested with canned answers only; the
  endpoint's shape is the one Equicord's Translate reads. With the plugin on, run it on a
  message in another language in the test channel. **Done when** the reply first shows as
  thinking and then holds the translation with the detected language, and the log shows the
  request to `translate.googleapis.com` and none for the vibecord application to Discord. This
  is also the first live run of a deferred answer (the next entry covers slash commands).

- [M] **Read All and plugin slash commands in the real client.** Plugins can declare slash
  commands and answer from requests of their own (`.claude/rules/app.md`, `fetch.rs`), and
  Read All's `/read-all` is the first built-in that does both, but Phoenix has not yet drawn a
  plugin's slash command, a loading message (`flags` 192) that a later `MESSAGE_UPDATE` fills
  in, or an `ack-bulk` sent this way (`.claude/rules/surface.md` on its partial READY). With
  Read All on and `VIBECORD_LOG=info,vibecord_proxy=debug`, relaunch, leave some channels unread,
  and run `/read-all` in the test channel. **Done when** the command shows in the picker, the
  reply shows as thinking and then counts the channels, every unread badge clears and stays
  clear after a relaunch, and nothing for the vibecord application id reaches Discord. If
  badges clear only after a relaunch, push `MESSAGE_ACK` dispatches with the reply; if guild
  channels stay unread, READY's read states are partial and the rule for channels without one
  needs the live shape. Anything Phoenix needed that the fake upstream did not goes into
  `app.md`.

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

- [S] **Open In App on a real link.** The `open-link` hook installs on 2.0.101321 (`vibecord
  hooks` shows it on, and Phoenix boots with it), and the rewrite runs through the control
  socket in tests, but no link has been clicked with it in place. Spotify is not installed on
  the user's machine and Steam is (`steam.desktop` handles `steam://`), so test with Steam: turn
  Open In App on, post `https://store.steampowered.com/app/620/` in the test channel and click it,
  then click a link to any other site. **Done when** the Steam link opens in the Steam client,
  the other link opens in the browser, and a message link click is confirmed to reach the
  opener (if it does not, find the path it takes and record it in `inject.md`).

- [S] **Always Trust on a real masked link.** The `link-trust` hook installs on 2.0.101321
  (`vibecord hooks` shows it on at the trust check, and Phoenix boots with it), but no masked
  link has been clicked with it in place. In the test channel, post `[docs](https://example.org)`
  and click it with Always Trust off, then on (the switch on the vibecord page takes effect
  within two seconds). **Done when** the warning shows with the plugin off and the link opens
  straight away with it on; if the warning still shows, find what else `getOnClick`
  (`ops-chat/src/masked_links.rs`) consults and record it in `inject.md`. With `domain` off,
  the warning shows again while the plugin is on.

- [S] **Always Trust on a real download link.** The `download-trust` hook installs on
  2.0.101321 at the suspicious download check (`0x16c826a0`, `vibecord hooks` shows it on and
  Phoenix boots with it), but no flagged link has been opened with it in place. In the test
  channel, post `https://example.org/setup.exe` and click it with Always Trust off, then on,
  then on with `file` off. **Done when** the potentially dangerous download warning shows with
  the plugin off or `file` off, and the link goes straight to the browser with both on; if it
  still shows, find which caller of the check (`0xfd61259`, `0xfd61a15`, `0x11e988bd` in
  2.0.101321) decides on its own and record it in `inject.md`.

- [S] **Loading Quotes on the real connecting screen.** The `loading-quotes` hook installs on
  2.0.101321 at the loading line (`0x10c2f8e6`), but Phoenix has not drawn its connecting screen
  in a live launch: it starts on the UI of its local cache, and a gateway held back 25 seconds at
  the proxy (gateway state `Connecting` throughout) still drew no loading line (no call of the
  detour, checked with log markers). The screen needs a start without that cache, such as a
  fresh sign-in or a new profile (`~/.config/discord/phoenix`), which is the user's to allow.
  Then look at its line, and again with `custom_quotes` set and `preset_quotes` off. **Done
  when** the screen shows a vibecord or custom quote that stays put rather than flickering, with
  no crash.

- [S] **Replace Google Search on the real menu.** The link shape and the `open-link` path are
  read from the binary and tested on strings, but **Search with Google** has not been clicked
  with the plugin on. In the test channel, select a word in a message, choose **Search with
  Google**, with the plugin off and then on. **Done when** the search opens on Google with it
  off and on DuckDuckGo with it on; if the link Phoenix opens has another shape, record it in
  `surface.md` and widen `replaced`.

- [S] **The vibecord settings row on a staff account.** With staff experiments on, Phoenix shows
  Phoenix Dev with its own body, so vibecord must borrow Party Mode instead
  (`.claude/rules/inject.md`). On the user's laptop, launch through vibecord and open settings.
  **Done when** a Phoenix Dev row still shows Phoenix's own page, the Staff Only section keeps
  Phoenix's Experiments, Build Overrides and Developer Options pages (the vibecord section must
  stay off while Phoenix shows them), a vibecord row shows in Experience with the plugin list,
  and `vibecord hooks` shows the settings hooks and `page-links` on.
- [S] **The vibecord page on the user's own display.** On the private nested display the
  overview, the two-column grid, the **Settings** and **Back to all plugins** links and every
  switch redraw at once (`.claude/rules/inject.md`). On the user's own display and window size,
  open the page, click a switch and a **Settings** link, and leave the pointer still. **Done
  when** the grid's columns are even, the switch flips and the plugin's view opens at once; if
  a redraw lags, file it in `FEATURES.md` with what `Window::refresh` did.
