---
paths:
  - crates/vibecord-plugins/**
  - crates/vibecord-plugin-api/**
---

# Writing plugins

A plugin is a type implementing `vibecord_plugin_api::Plugin`, added to `builtin()` in
`crates/vibecord-plugins/src/lib.rs`. Its `PluginMeta` is a `static` holding a kebab-case `id` (the config table name),
the display name, a description, `enabled_by_default`, `required` (always on: no off switch
anywhere, `enabled = false` in the config is an error) and its `SettingSpec`s.

- **Gate before hooking.** Every hook has a `wants_*` companion (`wants_dispatch(name)`, `wants_command(op)`,
  `wants_request_headers(head)`, `wants_request(head)`, `wants_response(head)`). The host only parses, buffers or re-serialises traffic some plugin
  wants, so a `wants_*` that returns `true` too broadly costs every user bandwidth and latency. `wants_command(op)` also gates `on_client_command`, which sees a gateway command exactly as the client sent it before any plugin's `on_command` runs, and never runs for commands sent through `Effect::Gateway`.
- **Hooks are synchronous and must not block or do I/O.** The host holds the plugin's mutex while calling it.
- **Dispatch results:** `DispatchFlow::Forward`, `Drop`, or `Replace(events)`. Replacements flow through the remaining
  plugins. Dispatches a command reply pushes flow through every other plugin; those from
  `on_background_fetched` through the plugins after it in `builtin()` order
  (`plugin-host.md`), since it builds them from events that already carry the earlier
  plugins' rewrites. A plugin's `on_dispatch` must therefore be idempotent when a plugin before
  it pushes such an update: setting a value is, appending one again is not. `SendFlow::Drop` swallows a client command. `RequestFlow::Respond` answers a request locally without
  reaching Discord.
- **Request targets:** `on_request_target` may rewrite a request's `path` and `query` (never its
  host) before anything else sees it; the exchange sends the rewritten URI upstream.
  Original Images drops resize parameters this way.
- **Links:** `on_open_link` gets a link Phoenix is about to open (a click on a message link,
  through the in-client `open-link` hook and the control socket) and may replace it, for example
  with an app's own URI. It runs only while the injection layer is on.
- **Answering in-client code:** `on_control(name, input)` is the one way code inside Phoenix
  asks a plugin something (`control.md`), and it refuses a name the plugin does not have with
  `ControlRefusal::UnknownControl` (the default) or an input it cannot read with `InvalidInput`.
  A question for state only the wire knows (when Call Timer's call started) and a click that
  should do something (Read All's `read_all`) arrive with a `null` input. A question must be
  cheap, since hooks may ask once a second; a click may push effects, which `take_effects`
  collects after it, and its answer says what it queued. A control with a JSON input of its own
  (Anonymise File Names' `file`, from the switch beside a file in the message box) answers with
  the new state.
- **Hosts of its own:** a plugin that needs a host intercepted that the surface does not
  intercept returns it, taken from the surface, from `intercept_hosts`. The launch adds the hosts
  of the plugins that are on to the surface before it builds the authority and the shim's host
  list, so turning such a plugin on or off takes effect at the next launch, which its
  description says.
- **Refusing the client's local RPC server:** `refuses_local_rpc` returns `true` for a plugin that
  wants it never to open (No RPC). The launch reads it from the plugins that are on, beside
  `intercept_hosts`, and hands the shim what to refuse (`shim.md`), so it too takes effect at the
  next launch, which the description says along with its being Linux only.
- **Headers vs bodies:** `on_request_headers` edits the `HeaderMap` of every request it wants (including WebSocket
  upgrades) without buffering anything; prefer it over `on_request` whenever the body is irrelevant.
- **Panics are contained:** the host catches them, disables that plugin until the user starts it again or Discord restarts, and keeps traffic flowing.
- **Session:** `HookContext::session` is a read-only `Session` (the account, its `gateway_session` id, guild ownership of channels and emoji) that the host updates from `READY`, guild, channel,
  emoji, sticker, relationship and user events before plugins run, so it reflects the real account even when a plugin
  rewrites those events for the client (Fake Nitro's premium spoof relies on this).
- **Hosts come from the surface.** `builtin(&Surface)` hands each plugin the `Surface` at
  construction; a plugin that matches or writes a Discord or third-party host takes it from there
  (`Surface::is_crash_report`, `Surface::media`), never from a constant in its own module, so a
  host change is a `[surface]` override instead of a rebuild.
  The web hosts a plugin is about rather than talks to (Open In App's music and game stores) are
  that plugin's own data, not Phoenix knowledge, and stay in its module.
- **Routes:** `RequestHead::matches(&Method, &["channels", "*", "messages"])` matches the API route with the
  `/api/v<n>` prefix stripped; `crates/vibecord-plugins/src/routes.rs` collects shared route predicates.
- **Context-menu entries:** `PluginMeta::message_commands` lists `MessageCommand`s (name ≤ 32
  characters); the vibecord application shows them under **Apps ▸** on every message
  (`app.md`). `on_message_command` gets a `MessageInvocation` with the target message as
  Discord has it (`None` once deleted) and returns a `CommandReply`: ephemeral markdown, plus
  dispatches to push to the client (Message Logger's **Remove From Log** sends `MESSAGE_DELETE`).
  Fetching that copy delays the command by a round trip to Discord, so a plugin that can answer
  without it returns `false` from `wants_command_target(command, message)` and gets `None`.
  A command whose effect shows by itself (removing, hiding or posting something) answers
  success with `CommandReply::quiet()` (plus its dispatches), so no bot message confirms it;
  failures and refusals stay `CommandReply::text`. One that fetches first uses
  `CommandReply::fetching_quietly(..)`, which shows no loading message.
  To redraw a message whose look the plugin's own `on_dispatch` adds (a translation under it),
  reply with `redrawing(message)`, Discord's own copy: the host sends it as a `MESSAGE_UPDATE`
  through every plugin, the replying one included, so each adds its part as it would to an
  event from Discord. Pushing the finished message as a dispatch instead shows the added text
  to the plugins before this one, and Message Logger recorded it as an edit.
  A command's `icon` (`MenuIcon::Edit`, `Delete`, `Translate`, `Hide`, or `None`) is what the in-client menu draws
  beside it. `Plugin::menu_commands(message)` names the declared commands that also belong at the top
  level of that message's menu (Message Logger: only for a message it has an edit or deletion
  of); the host drops any name the plugin does not declare, and the in-client `message-menu`
  hook draws them (`inject.md`). It runs on every frame the menu is open, so keep it a lookup.
- **Slash commands:** `PluginMeta::chat_commands` lists `ChatCommand`s with their `ChatOption`s
  (`Text`, `Integer`, `Bool`, `Choice`, `User`, Discord's user picker); names follow Discord's rules (lowercase, digits, `-`,
  `_`, at most 32) and must not collide with each other or `vibecord`, which a `lib.rs` test
  checks. `on_chat_command` gets a `ChatInvocation` and reads options with `text`, `integer`,
  `bool` and `user`.
- **Requests of its own:** since hooks cannot do I/O, a command hook that needs the network
  returns `CommandReply::fetching(vec![Fetch::discord(..) | Fetch::web(..)])` (with a
  `json` or raw `bytes` body when it sends one), each `tagged` so
  the result can be found again. The client shows the command as thinking; `on_fetched` then
  gets the same `Invocation` and the `Fetched` results (`Fetched::tagged`, `response()`,
  `FetchResponse::json`/`text`) and returns the answer, or more fetches (`app.md` has the
  limits). Discord fetches carry the user's session; web fetches carry nothing of it, so a
  plugin that sends message text to a third party is off by default and names the service in
  its description.
- **Answering a request from requests of its own:** `on_request` may return
  `RequestFlow::Fetch(fetches)`; the client's request waits while the exchange runs them (Discord
  fetches with that request's own headers) and hands the results to `on_request_fetched`, which
  returns `Respond`, `Forward` (the later plugins then run and the request goes on) or more
  fetches, up to four rounds of at most eight, all within six seconds, after which the request
  is passed on as if the plugin had forwarded it. Fail open: when the fetches fail, forward rather
  than answer with an error. GIF Provider Switcher answers the GIF picker this way, and USRBG
  answers image requests with `SyntheticResponse::bytes(status, content_type, data)`.
- **Streaming a file to another host:** a plugin that hands the client an `upload_url` under
  `UPLOAD_PATH` on the request's own host claims its `PUT` with `wants_upload`. `on_upload` gets the
  head, content type and length, never the bytes, and returns `UploadFlow::Stream(Upload)` with an
  `UploadTarget::Server` or `Loopback`, headers and framing; `on_uploaded` gets the host's answer or
  an `UploadError` and returns what the client is told (`proxy-rest.md`). File Upload is the one
  user.
- **Files of its own:** a web fetch marked `.stored_as(key)` writes its body to the plugin's own
  directory (`~/.local/share/vibecord/plugins/<id>/<key>`) instead of handing it over (the plugin
  gets the status and type with an empty body); `Fetch::stored(GET, key)` reads one back (404
  when absent), `Fetch::stored(PUT, key).bytes(content_type, data)` writes raw bytes and answers
  204, and `Fetch::stored(DELETE, key)` removes it. Keys are plain file names (letters,
  digits, `.`, `_`, `-`, at most 128, no leading dot). A plugin keeps the list of its files in
  its saved document and bounds their size itself. Message Logger saves images and log exports this
  way, and Export Messages and Save Favorite GIFs write their exports through it (`exported_file.rs`).
- **What a plugin may write or start** (the user's ruling, 2026-12-29): an export is text vibecord
  writes itself, into the plugin's own data directory, under a name vibecord makes up. Strangers'
  files are never saved for the user, since a file manager's thumbnailer can be attacked by a file
  nobody opened; that rules out Equicord's DownloadAllAttachments and GuildPickerDumper. (Message
  Logger's opt-in saved images are only read back to Phoenix, named by id alone.) Nothing
  starts a program or opens a link of a plugin's choosing: an effect that must reach another
  program takes a fixed enum, such as Steam's statuses.
- **Effects:** hooks cannot do I/O, so a plugin queues `Effect`s instead and hands them over in
  `take_effects`, which the host calls after every hook: `Effect::Notify(Notice)` shows a desktop
  notification, `Effect::Save(Value)` replaces the plugin's saved document, and
  `Effect::Fetch(fetches)` runs requests in the background from any hook (a dispatch, a
  response), handing the results to `on_background_fetched`, which returns dispatches to push to
  the client (`app.md`), `Effect::Gateway(command)` sends a gateway command to Discord through
  every plugin's `on_command` (the sender's own included), skipping `on_client_command`,
  `Effect::TurnOff` turns the plugin itself off immediately and saves the new state as a switch
  click would (`plugin-host.md`, `app.md`), and `Effect::SteamStatus(SteamStatus)` updates Steam's
  friends status through the CLI's effect task while Steam is already running. At launch the host
  calls `restore` with the document saved last, after `configure`. At launch that is before the proxy routes
  background work, so a fetch, gateway command or timer queued from `restore` is dropped; arm them
  from a later hook (Scheduled Messages uses READY and the heartbeat). The document carries its own
  `version`; a change to its shape bumps it and `restore` upgrades the older shape (or starts
  fresh only when it cannot), per the migration rule. A plugin whose document is the user's own configuration (tags, rules,
  names) returns `true` from `syncs_saved_state`, and settings sync carries the document whole
  between the user's machines (`sync.md`); a log, a cache or other people's data never does.
- **Local sockets:** `Effect::Socket(SocketRequest)` talks to a program on this machine that
  runs a WebSocket server, and `on_socket(context, event)` hears `SocketEvent::Opened`, `Text`
  and `Closed` (`plugin-host.md`). The plugin reconnects itself with `Effect::Timer`, and does
  not count on a timer or a `Closed` arriving: both are dropped while it is off.
- **Fetch options:** a `Fetch` may carry extra headers with `.header(name, value)` and skip
  redirects with `.without_redirects()` and set its time limit with `.within(..)` (20 s by default and at most, except that a command's fetches may ask for up to 5 minutes), so native helpers can talk to a host that needs its own
  headers or must refuse a redirect.
- **Requests in flight** are remembered with the time they were asked for and forgotten after
  `background::in_flight`'s minute, so a request the host dropped (queue full, proxy restarting)
  is asked again rather than never. A plugin that looks something up per id keeps a
  `background::Lookups<K, V, A>`: `ask(key, now, &mut budget)` says whether to fetch (refusing
  a spent budget, a remembered result and a request still in flight, and taking one from the
  budget), `ask_about` also keeps what `asked` needs to read the answer, and `settle(key,
  &Fetched)` forgets the request and returns `Settled::Retry` (no answer, 429 or 5xx),
  `Found(json)` or `Refused` (any other answer that is not successful JSON). What the JSON means,
  and whether an answer nobody asked for counts (`asked(..)?` first), is the plugin's to decide;
  `remember` stores the result, bounded by `Lookups::new`'s count (0 for a plugin that keeps the
  answer elsewhere).
- **Messages pushed again** once a lookup lands are kept as last seen in a bounded
  `background::Waiting<T>`: `updates` pushes redrawn copies as `MESSAGE_UPDATE` and leaves what
  was seen alone, `advance` lets each message be left, updated in place or forgotten.
- **One `Effect::Fetch`** holds at most `MAX_FETCHES_PER_ROUND` (from the plugin API) requests;
  the host drops the rest, so queue them through `background::queue`.
- **Time:** `HookContext::now` is the moment the host called the hook; tests use
  `testing::NOW`. `Timestamp::markdown` renders Discord's `<t:…>` markup, which the client shows
  in the user's own time zone.
- **Settings:** declare each key with a constructor: `SettingSpec::bool(key, description,
  default)`, `integer(.., default, min, max)`, `text(.., default)`, `choice(.., default, options)`
  or `list(.., default: &[..], options)`. Options are `(value, label)` pairs (`Options`); the
  value is stored, the label drawn. A group of switches that pick among related things is one
  `list`, never a row of bools, and a set of named modes is one `choice`, never several bools.
  `configure` receives validated values and reads them with `settings.bool`, `integer`, `text`,
  `list(key)` (option values in option order) or `contains(key, value)`; a `choice` whose values
  map to codes reads `choice_index(key)` into a table of the plugin's own, kept the same length
  as its options by a test, instead of matching the text with a silent fallback.
  - **Dependencies.** `.requires(&[Condition::On(key)])` (also `Off`, `Is(key, value)`,
    `IsNot`) makes a setting matter only while its conditions hold. Until then the page and the
    panel leave it out (`PluginSettings::shown`), `bool` reads `false` and `list` empty, so a
    plugin needs no check of its own: what auto-completion runs never reads its sub-settings as
    on while auto-completion is off. A condition names a setting declared before it (`bool` for
    `On`/`Off`, `choice` for `Is`/`IsNot`), which the `lib.rs` test checks.
  - **Text rules.** `.accepting(TextRule::UrlTemplate { placeholder })` refuses a non-empty text
    that is not an http(s) address holding the placeholder (`SettingsError::Rejected`), so a
    plugin never has to guess what a broken value meant. `TextRule::ServerAddress` takes an
    `https://` address or an `http://` one on this machine (`is_loopback_http`), for a server a
    token is sent to; such a plugin fetches with `Fetch::server` or `Fetch::loopback`.
  - **Credentials.** `.secret()` marks a setting that holds a credential (an API key, a token):
    `vibecord plugins` says only `set` or `empty`, and a refusal never repeats the value.
  - **Addresses.** A text setting holding a service's address is read with
    `settings.address(key)`: trimmed, and its default when left empty, so clearing the field
    restores the service instead of breaking it. A setting whose empty value means "off" (Clear
    URLs' `rules_url`) keeps reading `text`.
  - Reading an undeclared key panics, which disables the plugin. A setting that changes mid-session
    must leave nothing stale behind: `configure` runs again with every change, so it compares
    the new values with the old, drops what the old ones produced (caches, results of a previous
    address) and ignores late replies to what it asked before (match the fetch's address, or tag
    fetches with a generation it bumps). A plugin that edits the presence re-sends the client's
    last one through `presence::LastPresence` when a change alters what it adds or removes.
- **Tests:** `src/testing.rs` has `configured(plugin, json!({..}))`, `reconfigure(&mut plugin, json!({..}))` (a settings change mid-session), `request(..)`, `head(..)`, `context(..)`, `NOW`, and, for what a hook queued,
  `fetches`, `saved` (the last saved document), `notices`, `gateway` and `timers`, each taking
  `&mut plugin` (socket requests are in `Queued::sockets`, turn-offs in `Queued::turn_offs`). A test that needs several kinds from one hook, or the number of effects, takes
  `queued(&mut plugin)` (`Queued::of` for effects already in hand). Tests never match `Effect`
  themselves.
  `lib.rs` tests check that ids are unique kebab-case, that every plugin accepts its defaults,
  and that settings are consistent (unique keys, unique option values, conditions naming an
  earlier setting of the right kind, message command names of at most 32 characters).

An id, setting key or request name that code on both sides of the control socket uses (a hook or
the Windows panel as well as the plugin) is a constant in `vibecord_control::known`, which the
plugin's `META` and its callers name; a `lib.rs` test checks every entry against `builtin()`.

Renaming or removing a plugin id or setting key breaks existing configs (unknown settings are errors): it needs a
config migration (`.claude/rules/config.md`).
