---
paths:
  - crates/vibecord/src/config.rs
---

# Configuration

`~/.config/vibecord/config.toml` carries `version`. A missing file means defaults; nothing is written unasked.

- `Config::parse` reads the raw TOML table, refuses a `version` newer than `CURRENT_VERSION`, then applies
  `MIGRATIONS[found - 1..]` in order (entry `n - 1` turns a version-`n` table into version `n + 1`), stamps the
  current version and only then deserialises. A file without `version` counts as the current version.
- A change to the stored shape (renamed section, renamed or removed plugin id or setting, changed meaning) bumps
  `CURRENT_VERSION` and adds a migration tested against the older shape. Existing files must keep loading.
- Sections are strict (`deny_unknown_fields`) and plugin settings are validated against their specs, so typos are
  errors. A `[plugins.<id>]` table for a plugin this build does not have only logs a warning, so configs survive
  plugin removals.
- `[plugins.<id>]` takes `enabled` plus the plugin's settings; `[phoenix]` takes `executable`, `install_roots` and
  `args`; `[inject]` takes `enabled` (default `false`, `inject.md`); `[surface]` takes `SurfaceOverrides`.
- Settings are validated by kind (`bool`, `integer` within `min..=max`, `text`, `choice` among `options`) in
  `vibecord-plugin-api/src/settings.rs`; `vibecord plugins` prints each with its kind and default.
