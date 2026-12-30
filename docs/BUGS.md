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
- [L] **Channel Typing's dots do not follow the typing.** Seen live on 2.0.102204 (30 December
  2026, the test server): `channel-typing` draws the dots right (animated, muted colour, at the
  row's right edge, clear of the action icons) and the plugin's `typing` answer is right, but the
  rows sit in a retained `VirtualList`, and neither `Window::refresh` nor hovering runs their
  builder again. Only a change in Phoenix's data for the row does (selecting another channel did),
  so the dots did not appear when typing began, and once drawn stayed after it ended. Next: find
  what makes the list rebuild a row and call it on the main thread, or keep the mark's node on
  every row and change its style through a retained-node setter. Own typing never counts, so a test
  with one account needs a throwaway build that lets it through, and Silent Typing off. **Done
  when**, with the pointer still, a row gains the dots within a second of someone typing there and
  loses them when they stop, and the plugin's description no longer warns about it.
