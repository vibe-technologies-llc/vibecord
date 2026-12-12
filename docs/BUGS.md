# Bugs

Something built that was seen misbehaving in the real Phoenix client.

## In-client layer

- [M] **Always Trust does not skip the masked-link warning.** Clicking `[docs](https://example.org)`
  in the test server showed **Leaving Discord** with Always Trust and `domain` on (December
  2026), and a marker in `link-trust`'s detour never printed: the click never reaches the check
  it hooks (`0x14b8ce7e` in 2.0.101321, keyed by `libdiscord.masked_link.trusted`, called only
  from `0x14b89cfb` and `0x14b8cc06`). The dialog is `discord_desktop_base::features_ui::
  masked_link::MaskedLink` (`MASKED_LINK_ALERT_V2_*`), and a second setting key,
  `masked_link.trusted`, sits apart from the one hooked; the code holding
  `features_ui/masked_link.rs` `Location`s is `0x125878b1` and `0x1258a199`. Find the function
  that decides to open that modal (from its callers, or from what reads `masked_link.trusted`),
  hook it or its trust check instead, and record it in `inject.md`. **Done when** with the
  plugin and `domain` on the link opens without the dialog, with either off the dialog shows,
  and `link-trust` either moves to the new target or is removed.

## Network layer

- [S] **An own deletion sometimes vanishes instead of drawing faint.** With Message Logger's
  `ignore_own_deletes` off, deleting "log check to delete" through the confirmation dialog in the
  test server (the first message of a group, with another of the user's after it) removed it
  from view, although the log recorded the deletion and the next launch showed it faint in its
  place; a second deletion the same way drew faint at once. Reproduce with
  `VIBECORD_LOG=info,vibecord_proxy=debug` and compare the order of the `DELETE` answer, the
  tombstone `MESSAGE_UPDATE` and Phoenix's local removal. **Done when** the cause is known and
  every own deletion draws faint live, or the entry records that Phoenix drops the update in a
  case vibecord cannot reach.
