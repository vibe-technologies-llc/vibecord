# Errors

- Errors are enums derived with `thiserror`, one per module that can fail: `PathsError`,
  `ConfigError`, `LocateError`, `TrustError`, `LaunchError`, `InstallError`, `AutostartError` in the CLI; `AuthorityError` and
  `ProxyError` in the proxy; `HookError`, `PatternError`, `ImageError`, `StoredImageError` in the hook engine;
  `SurfaceError`, `HostPatternError`, `SettingsError` in the data crates; `RulesError` in Clear
  URLs' rule parser; `SyncError` in the
  CLI's `sync.rs`; `CryptoError`, `DeviceNameError`, `HttpError`, `RandomError` in `vibecord-sync`; `UpdateError` in
  `vibecord-update`; `InstallerError`, `WorkerError` in `vibecord-installer`; `ServerError`,
  `ConfigError`, `StoreError`, `OAuthError`, `LoginRefusal` in `vibecord-server`.
- One variant per failure, named for what went wrong and carrying typed data:
  `ShimMissing { path }`, `AlreadyRunning { pids }`, `UnsupportedVersion { path, found,
  supported }`. Never a catch-all such as `Other(String)`; a new failure mode gets a new variant.
- Underlying errors are kept with `#[source]` or `#[from]`, never formatted into the message. The
  CLI's `report` prints the error and then walks `source()` as `caused by:` lines, so a `Display`
  says what vibecord was doing (`starting the proxy failed`) and never repeats its source's text.
  A wrapper that adds nothing uses `#[error(transparent)]`.
- `Display` strings are lowercase except for proper names (Phoenix), have no trailing period, and
  may end with the fix when the user can act (`build the whole workspace (...) so it sits next to
  vibecord`).
- Errors stop vibecord only before Phoenix starts. Once traffic flows, a failure is contained to
  the request (a `502`), the connection, the plugin (disabled for the session) or the hook
  (`NotFound`, `Ambiguous`, `VerifyFailed`, `Errored` or `Panicked` in the status report), per
  the fail-open invariant.
