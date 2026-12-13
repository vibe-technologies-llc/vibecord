# Bugs

Something built that was seen misbehaving in the real Phoenix client.

## In-client layer

- [S] **Hovering a reaction shows nobody, as the user reports.** The user could not see who
  reacted by hovering a reaction (December 2026). Phoenix draws that itself: on hover it sends
  `GET channels/<c>/messages/<m>/reactions/<emoji>` and shows a card from it (2.0.101321:
  `reaction-tooltip-card-{}`, `reactor-username`, `0xce1870e`). In the nested test client it
  worked (":fire: reacted by Tecnio" after the fetch went through the proxy untouched), and again
  after Who Reacted began reading that route's answers (it never changes them). Next: with `VIBECORD_LOG=info,vibecord_proxy=debug`, have the user hover
  a reaction where it fails and read whether the fetch went out and what it answered (a 429, a
  slow answer, a custom or burst reaction). **Done when** the failing case is named and the
  card shows reactors there, or it is shown to be Phoenix's own and filed as such.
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
