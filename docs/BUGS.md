# Bugs

Something built that was seen misbehaving in the real Phoenix client.

## In-client layer

- [M] **Active Now icons' hook finds no code.** `active-now-platforms` (merged December 2026)
  reported "pattern matched no code" at its first real launch on 2.0.101321, although its tests
  resolve `card_id_at` on the builder's real bytes, so the failing step is the prologue walk or
  the `div` slot-call requirement before the `fsb-name` `lea`. Once it installs, the live check
  that was filed is still owed: a friend on two platforms shows both icons after their name on
  the Active Now card, the card keeps its width and long names still truncate, hover and the
  expanded card work, and the `active_now` switch removes the icons. **Done when** `vibecord
  hooks` shows it on and that check passes.

- [M] **Always Trust does not skip the masked-link warning.** Clicking `[docs](https://example.org)`
  in the test server showed **Leaving Discord** with Always Trust and `domain` on (December
  2026), and a marker in `link-trust`'s detour never printed: the click never reaches the check
  it hooks (`0x14b8ce7e` in 2.0.101321, keyed by `libdiscord.masked_link.trusted`, called only
  from `0x14b89cfb` and `0x14b8cc06`). The dialog is `discord_desktop_base::features_ui::
  masked_link::MaskedLink` (`MASKED_LINK_ALERT_V2_*`), and a second setting key,
  `masked_link.trusted`, sits apart from the one hooked; the code holding
  `features_ui/masked_link.rs` `Location`s is `0x125878b1` and `0x1258a199`. The only other
  reader of the trusted list, `0x11ebcf54 (store, url, len) -> bool` (prologue `41 57 41 56 41
  55 41 54 53 48 81 ec … 48 89 d3 49 89 f6 49 89 fc 48 8b 3f 48 83 c7 ? ff 15 … 49 89 c7`, the
  list's `lea` at +0x29, called from the markup click handler `0x11e988bd`), was hooked as a
  test and is not called by this click either, so the message path decides before any trust
  lookup or keeps its own copy of the list. The dialog is drawn by the modal host `0x112864c4`
  (the one `lea` of `MASKED_LINK_ALERT_V2_HEADER`). Ruled out with gdb on the live client
  (December 2026): the click does not open it through the modal manager that the pin dialog
  uses (`open_modal` `0xf58e5cc` → manager getter `0x11cd81eb` → its `+0x650` open,
  `0xf3c8e76`, which fires for **Unpin Message** but not for this click), nor through any of
  the dialog's own entry points near the host (`0x11009e40`..`0x1100b64f`, `0x1100bd84`,
  `0x110d3941`, `0x11137f7d`; `0x1100c09d` is **Go Back**), nor `0x125878b1`/`0x1258a199`. Its
  render `0x1106c971` is called from `0x12b31189` in the frame, so the view is an overlay the
  window root draws while some state holds it; find who sets that state (the parent render
  under `0x12b31189`), trace that to the condition that picks it, hook that, and record it in
  `inject.md`. With `kernel.yama.ptrace_scope` at 0, `gdb -p` attaches to the running client. **Done when** with the
  plugin and `domain` on the link opens without the dialog, with either off the dialog shows,
  and `link-trust` either moves to the new target or is removed.

- [M] **The vibecord row on Party Mode's page draws Phoenix's confetti cannon.** Whichever vibecord
  row sits on page 13 (Party Mode; About in the section on a staff account, whether it has three
  rows or two, the single borrowed row before that) shows the cannon instead of its icon, although `settings-icon` answers the
  row's icon (`PuzzlePiece` 506, `CircleInformation` 123) and the sidebar asks for it
  (`0xac949f1` in 2.0.101321). Ruled out with live markers: no `icons/*.svg` is rendered for
  that row and `features_ui/poggermode/confetti-cannon.svg` never passes the SVG render
  `svg-assets` hooks; neither code that loads that path (`0xabd8f5e`, `0xacab338`) runs while
  the sidebar draws; and the sidebar's nine-entry per-page list built at `0xac92c64` (`mov byte
  [rsp+0x1f8], 0xd` among `[18 11 9 2 8 21 13 3 20]`) changes nothing when its 13 is patched
  out before settings opens. The cannon is likely a raster or animated asset keyed by page 13
  downstream of the row builder (`0xab9c5b0`, whose paint closure is `0xab5da40`); trace the
  row's paint for page 13. **Done when** the row on Party Mode's page shows the icon its role
  names, and `SPARE_KEYS` can put Party Mode back in any slot.

- [L] **Chat platform icons wait for a redraw.** A message header is drawn once and redrawn only
  when its own data changes (a hover, an edit, the author's member data), never on a presence
  change, so icons for an author whose platforms or owner arrive after the draw show only at the
  next hover, and for someone outside the loaded member list only after their profile is opened
  (which loads their presence and member data). Seen live in the test server (December 2026).
  Phoenix's member list redraws on presence because it reads the presence store during its
  render; GPUI marks a view dirty when an entity it read is notified, so reading that store's
  entity from the header detour (found through the member list's render) would make chat redraw
  with it. Another way is a main-thread `Window::refresh` once an answer brings news for an
  author drawn without icons. **Done when** an author's icons appear in chat within a second of
  their status changing, without a hover.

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
