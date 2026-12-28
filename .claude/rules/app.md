---
paths:
  - crates/vibecord-proxy/src/app/**
  - crates/vibecord-proxy/src/background.rs
  - crates/vibecord-proxy/src/exchange.rs
  - crates/vibecord-proxy/src/fetch.rs
  - crates/vibecord-proxy/src/gateway.rs
  - crates/vibecord/src/settings_file.rs
---

# The vibecord application

vibecord's settings UI and its context-menu entries are a **virtual user-installed Discord
application** that exists only inside the proxy (`crates/vibecord-proxy/src/app/`). Phoenix draws
it with its own slash-command picker, ephemeral messages, buttons, selects and modals, so it
looks native, needs nothing inside the binary and survives updates the same way the rest of the
network layer does. The in-client hook route (`docs/FEATURES.md`) is only for things this cannot
reach, such as a top-level entry in the settings sidebar.

## Identity

`APPLICATION_ID` is a fixed synthetic snowflake (minted for 2026-12-11), its bot user has the same
id, `/vibecord` is `APPLICATION_ID + 1`, message commands follow from `+ 2` and plugins' chat
commands from `+ 1000`, each in `builtin()` order across every plugin, whether on or off, so ids
stay stable while plugins are toggled.
Every command is `integration_types: [1]` (user install) and `contexts: [0, 1, 2]`.

## Listing (`App::extend_index`)

Phoenix fetches `GET /users/@me/application-command-index` when the composer opens the command
picker (observed live, December 2026). The exchange buffers that response and appends the
application and its commands: `/vibecord` with an optional free-text `plugin` option, one type-3
command per `MessageCommand` of each running plugin, which show under **Apps ▸** in the message
context menu (those a plugin names in `menu_commands` also show at the top level of the menu,
drawn by the `message-menu` hook and run over the control socket, `control.md`), and one type-1 command per `ChatCommand` of each running plugin, its options mapped
to string (3), integer (4), boolean (5) and user (6) options, a `Choice` becoming a string option with
choices. Upstream's `version` is kept.

## Answering (`App::recognise`, `App::respond`)

`POST /interactions` is always buffered. A payload (JSON, or the `payload_json` part of a
multipart body) whose `application_id` is ours never leaves the machine: the exchange answers
`204` and, after a short delay so the HTTP reply lands first, publishes the gateway events the
real service would send on the `App` feed (`tokio::sync::broadcast`). Anything else is forwarded
byte for byte, and plugins' request hooks do not see interactions.

| Interaction | Events pushed to the client |
|---|---|
| `/vibecord` (type 2, command type 1) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_CREATE` (type 20, ephemeral) |
| Apps ▸ command (type 2, command type 3) | the same with message type 23, then any `CommandReply::dispatches` |
| A plugin's slash command (type 2, command type 1) | the same as `/vibecord`, then any `CommandReply::dispatches` |
| A command whose reply has `fetches` | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_CREATE` with `flags` 192 (ephemeral and loading, empty content); later a `MESSAGE_UPDATE` of that message with `flags` 64 and the answer |
| A command whose reply is `CommandReply::quiet()` | from **Apps ▸** or a slash command: `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, an empty `MESSAGE_CREATE` carrying the nonce and a `MESSAGE_DELETE` of it, then the dispatches; from the top-level menu (no nonce) only the dispatches |
| A command whose reply is `CommandReply::fetching_quietly(..)` | no loading message: from **Apps ▸** or a slash command the placeholder is retired at once as for a quiet reply, from the top-level menu nothing; then the dispatches, and for a text answer (a failure) a fresh ephemeral `MESSAGE_CREATE` without a nonce |
| Button or select (type 3) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_UPDATE` of the panel |
| **Edit values** button | `INTERACTION_CREATE`, `INTERACTION_MODAL_CREATE` |
| Modal submit (type 5) | `INTERACTION_CREATE`, `INTERACTION_SUCCESS`, `MESSAGE_UPDATE` of the panel named in the modal's `custom_id` |

Seen live (December 2026): Phoenix posts every interaction as JSON (`application/json`, no
multipart), and the panel's plugin select opens a plugin's view, whose toggle buttons, choice
select and **Edit values** modal each redraw it in place with "Saved." and land in
`config.toml`.

A plugin's slash command shows in Phoenix's picker under vibecord, and a fetched answer lands
in the reply (seen with `/read-all`, December 2026); a plugin turned on mid-run reaches the
picker only after a relaunch, since Phoenix reads the command index once.

A quiet reply is for a command whose effect already shows in the client (a message removed,
changed or posted as the user), so no bot message confirms it; refusals and failures still
answer in text. The empty message exists only to retire the placeholder below. Seen live
(December 2026, test server): **Remove From Log** from the top-level menu and from **Apps ▸**
took the deletion out of view with no reply and no placeholder left. A command that needs the
network first and then shows its effect itself (Translate) is `fetching_quietly`, so the app is
never shown thinking beside a message about to change.

Every injected message carries the interaction's `nonce`. Phoenix draws a local "<app> is
thinking..." placeholder for a pending command and retires it only when a `MESSAGE_CREATE`
with that nonce arrives; without it (seen live, December 2026) the placeholder stayed beside
the answer until a relaunch. Phoenix also fetches `GET /applications/public` for the app's
name and icon then, which goes to Discord and is answered there.

The `/vibecord` panel has no **Turn off** button for a required plugin and its status reads
"always on"; the in-client page starts its description with "Always on.", and a click on its
switch is refused, so the switch stays on at the next redraw.

A message command needs the target message, which the client does not send (only `target_id`).
The exchange fetches `GET <api>/channels/<channel>/messages?around=<id>&limit=3` with the
client's own headers (after the header hooks) and passes the match, or `None` for a deleted
message, as `MessageInvocation::message`. That request can take a second, so it is made only when
the plugin's `wants_command_target(command, message)` says so (`App::message_to_fetch`, the
default is yes); otherwise the command runs at once with `None`.

Every bridge subscribes to the feed and writes injected dispatches through its encoder with
`s` set to the highest sequence the host has seen (`PluginHost::last_sequence`), so a resume
after an injection never skips a real event. With no gateway open the reply is dropped with a
warning.

## Requests a plugin makes (`fetch.rs`)

A command hook that needs something from the network returns `CommandReply::fetching(..)`. The
answer is then deferred the way a bot's is: `App::respond` returns an `Answer` whose `Pending`
holds the owned invocation and the fetches; the exchange's reply task publishes the loading
message (none for a quiet fetch, `Placeholder::Retired`), runs every fetch of the round concurrently through `Fetcher`, and hands the `Fetched`
results (each tagged as the plugin asked) to `App::resume`, which calls `on_fetched`. A reply
with more fetches starts another round, up to `MAX_FETCH_ROUNDS` (4); the last reply edits the
loading message. A plugin turned off meanwhile answers that it stopped.

- `FetchTarget::Discord { route }` goes to the host and `/api/v<n>` prefix of the interaction
  request, with that request's headers (`session_headers` drops the body, transfer and
  conditional ones, so a borrowed `If-None-Match` never turns an answer into a bodiless `304`)
  and then the header hooks, as Phoenix itself would send it.
- `FetchTarget::Web { url }` takes only `https://host/path` with no port or user info, and
  carries nothing of the session: its headers are `Host`, `User-Agent: vibecord/<version>`,
  `Accept-Encoding: identity`, the body's type and length and any the plugin added with
  `Fetch::header` (unless it used `.without_redirects()`). It follows up to five redirects
  (`301`, `302`, `303`, `307`, `308`), each target checked the same way (so never to `http`),
  `303` turning it into a bodiless `GET`; a relative target resolves against the URL it came
  from (`//host`, `/path`, `?query`, `name`; dot segments are not removed); more end in `FetchError::TooManyRedirects`. Discord
  fetches never follow one.
- `FetchTarget::Loopback { url }` (`Fetch::loopback`) is the one plain-`http` fetch, for a server
  the user runs on this machine (Ask AI): the host must be `localhost`, `127.0.0.1` or `[::1]`,
  any port, connected to the loopback address itself without TLS, with the headers of a web
  fetch and never following a redirect. A web fetch still refuses `http` and ports.
- `FetchTarget::Server { url }` (`Fetch::server`) is `https` to a server whose address the user
  typed (Media Rich Presence): the rules of a web URL except that it may name a port, and it
  never follows a redirect. Only a fetch built this way may name a port, so a URL taken from a
  message or a redirect still cannot.
- A body is JSON (`Fetch::json`) or raw bytes with their content type (`Fetch::bytes`, for an
  image upload or a multipart form the plugin builds); setting one clears the other.
- `FetchTarget::Stored { key }` and `Fetch::stored_as` use the plugin's own directory under the
  root the CLI hands `PluginHost::set_file_store` (the plugins' saved-state directory), one
  directory per plugin id, so a plugin reaches only its own files. A stored body is written
  through a `.part` file and a rename, off the async threads; `Fetcher` knows which plugin
  asked. `Fetch::stored(Method::PUT, key).bytes(..)` writes raw bytes the same way and answers
  204 with an empty body (a `PUT` without a raw body fails with `UnsupportedStore`). Without a
  root, or with a key that is not a plain file name, the fetch fails with `NoFileStore` or
  `InvalidStoreKey`.
- Each fetch opens its own connection through `Upstream` (webpki roots; the fixed resolver in
  tests sends it to the fake upstream), times out after 20 s and refuses bodies over 16 MiB.
  `Fetch::within` shortens that limit; only a command's own rounds (`Fetcher::for_a_command`,
  each interaction in its own reply task, so a slow one holds up neither the gateway nor another
  fetch) let it lengthen it, up to 5 minutes. A
  failure reaches the plugin as a `FetchError` variant; the underlying error is logged at debug.
- Responses do not pass the response hooks, and the requests are not seen by request hooks.

Any other hook asks for requests with `Effect::Fetch(fetches)`. The host queues them (64
deep) to `background::run`, which keeps at most 4 effects in flight at once (one slow host
does not hold up the others, nor a flood of them the proxy; 64 more may wait for a slot, and
waiting never delays the gateway commands and timers queued behind them), runs at most 8 fetches
per effect concurrently and passes the results to the plugin's `on_background_fetched`; the dispatches it returns are published to the client
like a command's. There is no interaction to borrow a session from, so Discord fetches use the
headers of the last API request Phoenix sent with an `Authorization` header (`Shared::
latest_session`, recorded by the exchange after the header hooks); before the first one they
fail with `NoDiscordSession`. There is a single round: a plugin wanting another queues a new
effect from `on_background_fetched`. `Effect::Gateway(command)` takes the same queue and is
sent upstream by every open bridge (`proxy-gateway.md`); with none open it is dropped with a
warning.

## The panel (`panel.rs`)

A crashed plugin's status names the hook and panic message. It offers **Start again** (the
`enable:<id>:on` button) while `can_restart`, and otherwise says it stays off until Discord
restarts. **Turn off** is left out when the action row would pass five buttons.

Rendering is pure: `overview` and `plugin` build the content and at most five action rows; a
`custom_id` is `vibecord:<verb>[:plugin[:key]]` and `Action::parse` reads it back, so the panel
keeps no state of its own.

Plugins come in pages of 25 (what a select holds), in `builtin()` order. The overview lists and
offers only its page, names it and the total, and adds **Previous** / **Next**
(`vibecord:page:<n>`, out of range clamping, `vibecord:home` meaning the first) when there is
more than one. Each line and the notice are clipped so that any page fits the 4000 characters of
a message. A plugin's view offers the picker of the page holding it and **All plugins** returns
there; it has no page buttons, which would cost it a row of controls.

The command's `plugin` option (`search.rs`) takes an exact id, else a name ignoring case, else a
part of an id or name that only one plugin has. Otherwise the overview says that nothing matches
or names up to ten that do. It is plain text, not autocomplete: whether Phoenix asks a local
application for completions is unknown.

Bools are toggle buttons, choices are selects showing their labels,
and a list is a select taking any number of its options (`vibecord:pick:<plugin>:<key>`,
`min_values` 0). Integers and text go through the **Edit values** modal, five to a modal: a
plugin with more gets one button per page (`vibecord:edit:<plugin>:<page>`, at most three pages,
a bare `edit:<plugin>` meaning page 0), and saving reads the inputs by key whatever the page. A
setting whose `requires` fails (`PluginSettings::shown`) is left out of the text, the controls
and the modal. What does not fit in five rows or three
pages is named as config-only.

## Saving

Changes go through `App::set_enabled` / `App::set_value`, which the control socket shares
(`control.md`): `PluginHost::set_enabled` / `update_setting` (validated, then the plugin is
`configure`d again) and then the `SettingsStore` the CLI passes to `Proxy::bind` (`background::run`
also calls `App::save_enabled` on `BackgroundWork::Switched`, reading the plugin's current
`enabled` state from the host so a switch back on in between is not overwritten):
`ConfigFileSettings` edits `config.toml` with `toml_edit`, so comments and layout survive, writes
through a sibling file and a rename, adds `version` to a new file, migrates an older one in place and refuses
a newer one rather than mix shapes (`config.md`). A failed save keeps the change for the
session and says so on the panel. Tests use `SessionOnlySettings`.

A plugin turned on mid-session only sees traffic from then on; anything it rewrites at login
(READY spoofs) needs a Discord restart, which the panel says.
