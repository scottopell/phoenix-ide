Part of 04006. A conversation's goal (`/api/product-conversations/:reference/goal`, `/goal/state`, `/goal/history`) has no surface on iOS: its objective, state (active, paused…) and history are not shown, and its state cannot be changed. Read the web's goal UI, then show the goal and its state where the web does, with its state actions gated on the server's lifecycle. Tests and a fixture.

Blocked: the web has no goal UI (only a "Goal changed" label on event cards), and iOS follows the web. Unblock when the web shows a goal.
