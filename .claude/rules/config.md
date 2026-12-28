---
paths:
  - crates/vibecord/src/config.rs
  - crates/vibecord/src/plugins.rs
  - crates/vibecord/src/settings_file.rs
---

# Configuration

`~/.config/vibecord/config.toml` carries `version`. A missing file means defaults; nothing is written unasked.

- `Config::parse` reads the file as a `toml_edit` document, refuses a `version` newer than `CURRENT_VERSION`, then
  `config::migrate` applies `MIGRATIONS[found - 1..]` in order (entry `n - 1` turns a version-`n` table into version
  `n + 1`), stamps the current version and only then deserialises. A file without `version` counts as the current
  version. Migrations work on `toml_edit::Table` so the settings writer can run the same ones in place.
- Version 2 (Message Logger's `ignore_self` became `ignore_own_edits` and `ignore_own_deletes`, both taking its
  value unless already set) is the first migration. Version 3 moves `[plugins.last-fm-rich-presence]` to
  `[plugins.music-rich-presence]` (the plugin gained ListenBrainz), unless the new table already exists.
  Version 4 removes `enabled` from `[plugins.no-track]` and `[plugins.hide-client-mods]`, which became
  required; after it, `enabled = false` on a required plugin fails with `RequiredPluginOff` and
  `enabled = true` is accepted. Version 5 removes `[plugins.platform-spoof]`, whose plugin was removed. Version 6 moves
  `[plugins.hide-open-dm-bubble]` to `[plugins.fix-discord]` (the plugin took on more fixes), unless the new
  table already exists. Version 7 turns Questify's nine `hide_*` reward and task switches into the lists
  `hidden_rewards` and `hidden_tasks` (the switches that were on), and its `auto_complete_quest_combinations`
  text into `auto_complete_rewards` and `auto_complete_tasks`: every reward and task appearing in a selected
  pair, read with the old grammar (`reward:task`, `task:reward`, `reward:N`, `task:NAME`, task prefixes), `all`
  leaving both at their defaults (`config/questify_lists.rs`). A list already present is kept. The same step removes Replace
  Google Search's `custom_url` when it is not an http(s) address holding `%s`, which the plugin
  ignored before and its `TextRule` now refuses. Version 8 folds the other groups of switches into lists the same way, each
  switch the table did not set counting at its default and the list written only when one was set
  (`config/switch_lists.rs`): Reverse Image Search's engines into `engines`, Platform Indicators'
  places into `places`, Ignore Activities' `hide_*` into `hidden_kinds`, Relationship Notifier's
  four into `notify_about`, Auto DND's `exclude_invisible` into `leave_alone`; Music Rich
  Presence's `listening` becomes the choice `activity_type`.
- A change to the stored shape (renamed section, renamed or removed plugin id or setting, changed meaning) bumps
  `CURRENT_VERSION` (which is `MIGRATIONS.len() + 1`, so adding the migration is the bump) and adds a
  migration tested against the older shape. Existing files must keep loading.
- vibecord writes the file only when the user changes something with `vibecord plugins`, on the `/vibecord` panel or
  through the control socket (`plugins.rs`, `settings_file.rs`, `app.md`, `control.md`), or settings sync the user
  signed into brings a change from another machine (`sync.md`, which may also remove a key): one key under `[plugins.<id>]`, `enabled` under `[inject]` for the page's in-client
  switch, or `automatic` under `[update]`, comments and layout kept. A file at an older version is migrated in place first (its `version`
  rewritten where it stands, comments kept); one newer than this build, or below 1, is refused.
- Every plugin is hosted, on or off; a turned-off plugin whose settings are invalid only warns and
  starts from its defaults if turned on, so a typo in an unused table never stops a launch.
- Sections are strict (`deny_unknown_fields`) and plugin settings are validated against their specs, so typos are
  errors. A `[plugins.<id>]` table for a plugin this build does not have only logs a warning, so configs survive
  plugin removals.
- `[plugins.<id>]` takes `enabled` plus the plugin's settings; `[phoenix]` takes `executable`, `install_roots` and
  `args`; `[inject]` takes `enabled` (default `true`, `inject.md`); `[update]` takes `automatic` (default `true`, `update.md`); `[surface]` takes `SurfaceOverrides`.
- Settings are validated by kind (`bool`, `integer` within `min..=max`, `text` passing its `TextRule`,
  `choice` among its option values, `list` as a TOML array of option values, duplicates dropped and
  kept in option order) in `vibecord-plugin-api/src/settings.rs`; `vibecord plugins` prints each with its
  value and `SettingKind::describe`. The settings writer writes a list as an array, keeps the comments of a value it
  replaces, and keeps an emptied plugin table whose header carries a comment.
