# Transcript: rows of an overtaken transition can be committed and stay

`VirtualTranscript` redraws from its scroll handler when that handler's own recompute changed
the range or pinned state, or when the store differs from what React last committed. PR #1310
says of everything else that recomputes without publishing that "the scroll or resize event
that always follows draws it". The event does follow, but it does not always draw. The
remaining hole needs a time-sliced render (a transition, such as router navigation) between
the two. It has only been seen in a constructed jsdom test, and was there before #1310 too.

## Sequence 1: the hole

1. The screen shows rows G0. `scrollTop` moves, and something recomputes silently
   (`interruptPosition`, `physicalSnapshot`, `measureOffsetForIndex`): the store is at G1.
2. A transition renders the list at G1 and yields before committing.
3. The reader scrolls back, and a silent recompute runs before the scroll event: the store is
   at G0 again.
4. The scroll event finds that its own recompute changed nothing and that the store equals
   the committed G0, so it does not publish.
5. The transition commits G1's rows while the viewport is at G0. Nothing redraws until the
   next scroll, resize or update.

A test for this: the "a transition that rendered other rows and has not committed" case in
`VirtualTranscript.test.tsx`, with `interruptPosition()` called after `scrollTop` is set back
and before the event is dispatched.

## Sequence 2: why the obvious fix is worse

Publishing at commit when the store differs from what was rendered closes sequence 1, but
draws before the scroll event.

1. `scrollTop` moves, and `physicalSnapshot` or `measureOffsetForIndex` recomputes the range
   without refreshing `activeAnchor`.
2. The commit publishes from a layout effect, so rows at the new position mount.
3. Their first measurement re-applies `activeAnchor`, which still describes the old position,
   and the viewport is written back there: the reader's scroll is undone.

Found in review by reading; the `scrollerRef` form of it below failed a test.

The same happens when a new `scrollerRef` identity reattaches the scroller during the commit,
unless the comparison is made before refs attach. Comparing that early does not help with
sequence 2, because there the anchor is already stale. PR #1315 tried both and dropped them:
it added a publish during commit for a case nobody has observed.

A fix would have to refresh the anchor wherever the store's position is recomputed, without
losing the anchors that positioning commands own.
