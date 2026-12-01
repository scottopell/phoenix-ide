# iOS: status indicator and readable state row (audit Phase 1c)

Every row shows the same 8pt circle with color as the only signal, so states are indistinguishable without color. In the state detail area, the running tool's name shows in monospace with "(pending)", and unrecognized states show their raw type name. (The monospace "awaiting user response / needs action" row in the audit's captures is `FixtureStateInspection`, which exists only in DEBUG fixtures.) Implement the REQ-IOS-024 state indicator and the REQ-IOS-011 wording and card-in-view rules.

## Scope
- `StateDot` and `ConversationRow` in `Views/ConversationListView.swift`; `Views/StateViews.swift`.
- No reason word: list rows carry no state, only a presentation mode. Shape, color and accessibility text distinguish states. No wire change.
- List order and sections stay as they are.

## Done when
- A fixture list scenario shows every state, including `context_exhausted` both as needs-action and as done; a grayscale capture keeps them distinct; VoiceOver labels are asserted.
- Status text is exact-string tested, and an unrecognized state never shows its type name.
- A needs-action or error card (REQ-IOS-011) stays bounded, leaves the composer on screen, scrolls to its controls, and keeps entered answers when the available height changes.
