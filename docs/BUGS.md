# Bugs

Something built that was seen misbehaving in the real Phoenix client.

## In-client layer

- [M] **Canary 2.0.102276 keeps 5 of 50 hooks off.**
  `hooks --check` and a signed-out launch (30 December 2026); stable follows canary within days.
  Off: `upload-tile` and `file-name-toggle` (the attachment tile), `message-platforms`, and two
  platform badge places (`dm-list-platforms`, `friends-page-platforms`, missing `friend-row-name`).
  **Done when** all install there, each address read in the client, with older clients'
  addresses unchanged.
- [S] **Hovering a reaction shows nobody, as the user reports.** The user could not see who
  reacted by hovering a reaction (December 2026). Phoenix draws that itself: on hover it sends
  `GET channels/<c>/messages/<m>/reactions/<emoji>` and shows a card from it (2.0.101321:
  `reaction-tooltip-card-{}`, `reactor-username`, `0xce1870e`). In the nested test client it
  worked (":fire: reacted by Tecnio" after the fetch went through the proxy untouched), and again
  after Who Reacted began reading that route's answers (it never changes them). Next: with `VIBECORD_LOG=info,vibecord_proxy=debug`, have the user hover
  a reaction where it fails and read whether the fetch went out and what it answered (a 429, a
  slow answer, a custom or burst reaction). **Done when** the failing case is named and the
  card shows reactors there, or it is shown to be Phoenix's own and filed as such.
