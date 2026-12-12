# iOS: state cards cut off errors and context summaries

`ErrorStateCard` limits the error message to 4 lines and `NeedsActionStateCard` limits its detail (for example a context summary) to 3, both in `ios/PhoenixMobile/Sources/Views/StateViews.swift`. Nothing in the card reveals the rest. The limits predate task 42004, which gave the cards a bounded height and their own scrolling, so the limits are no longer needed to protect the composer.

Show the whole text, or offer a control that does. Check at the largest Dynamic Type size that the card scrolls to its buttons. Scope: these two limits; the plan preview already expands.
