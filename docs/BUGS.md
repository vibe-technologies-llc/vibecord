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
- [S] **The user's own member row lags their status change.** Phoenix applies a status the
  user picks locally and rebuilds their member row at once, before the gateway's
  `PRESENCE_UPDATE` reaches Platform Indicators, and the echo changes nothing Phoenix shows, so
  the row is not rebuilt again: the platform icon keeps the previous status's colour until the
  next rebuild (seen live, December 2026: green dot, red icon after Do Not Disturb → Online, and
  the reverse). A `Window::refresh` does not rebuild member rows. Chat headers follow at once.
  **Done when** the user's own row shows the new colour within a second of a status change.
- [M] **Chat icons wait while nothing that asks is drawn.** Chat catches up through
  `frames::refresh_main_window_after_frame` (`inject.md`), but only once some render asks
  Platform Indicators again: the member list, a profile, the DM list, the Friends page or Active
  Now. With the member list hidden in a server channel, an author's status change reaches the
  plugin and no render asks, so chat waits for the next hover. Needs a way to wake the main
  thread from the background (GPUI's foreground dispatcher) for one question and the refresh.
  **Done when** an author's icons change within a second of their status with the member list
  hidden.
