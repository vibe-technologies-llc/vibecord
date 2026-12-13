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
- [L] **Chat platform icons wait for a redraw.** A message header is drawn once and redrawn only
  when its own data changes (a hover, an edit, the author's member data), never on a presence
  change, so icons for an author whose platforms or owner arrive after the draw show only at the
  next hover, and for someone outside the loaded member list only after their profile is opened
  (which loads their presence and member data). Seen live in the test server (December 2026).
  Presence is not a GPUI entity a detour could read: it is a domain of libdiscord's state store
  (`crates/state-core/src/domains/presence.rs`), which views follow through memoised selectors
  as the Home count does (`home_badge.rs`), and the header detours get no `cx` to call one with.
  So the way left is a main-thread `Window::refresh` once an answer brings news for an author
  drawn without icons, which needs the chat's window: the header and its container get none, so
  it has to be kept from a render that does (as `page-links` keeps the settings page's) or found
  from `&App`, which `reaction-avatars` gets beside chat. **Done when** an author's icons appear in chat within a second of
  their status changing, without a hover.
