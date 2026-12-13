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

- [S] **Reactor avatars wait for a scroll.** Who Reacted fetches a reaction's reactors in the
  background when `reaction-avatars` first asks about a message (a reaction made before the
  launch), and the answer only reaches a later draw of the bar. Hovering the message does not
  rebuild the bar, so the avatars showed only after scrolling the chat (seen December 2026, test
  server, three launches). Ask again from outside the render while a drawn message's answer is
  pending, as `message-platforms`' `vibecord-chat-icons` thread does, and refresh the main window
  after the frame when the answer changes what was drawn. **Done when** the avatar of a reaction
  made before the launch appears within a second of opening the channel with the pointer still.
