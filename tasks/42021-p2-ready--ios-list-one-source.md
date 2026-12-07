# iOS: the list stream is the list's one source

After 42010 the iOS list comes from the list stream, but two paths still read
`GET /api/product-conversations` over HTTP: pull to refresh / Retry
(`AppModel.refreshList`) and the close flow's `listStore.refresh` calls after a
close attempt or confirmation. A stream list supersedes a read in flight, and a
read started before an applied list cannot replace it, so neither can show an
older list; but they are a second source for the same value.

## Do

- Pull to refresh and Retry connect the list stream anew (a request by the user:
  the short first deadline) and finish when its first list is applied or the
  attempt fails.
- The close flow relies on the stream's next list instead of reading the list;
  where it must know the result at once, it reads the conversation itself.
- Remove `ConversationListStore.refresh` and its during-refresh bookkeeping if
  nothing else uses it.

## Done when

- No iOS path reads the list over HTTP while the app is in the foreground.
- Tests cover pull to refresh reconnecting and the close flow's list update.
