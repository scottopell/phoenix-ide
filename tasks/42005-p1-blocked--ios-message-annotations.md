# iOS: annotate agent messages (audit Phase 2)

Implement REQ-IOS-025 and the annotation rules of `specs/ios_client/ios_draft.allium` (ADR-309). Matches the web compact layout shipped under ADR-305.

## Depends on
The durable composer draft (42003) and the selectable Markdown layer (04008, all four leaves: tables and disclosures change `block_index`).

## Scope
- Add note in the native edit menu, dock, highlight and number markers, chip, sheet with the annotation pushed inside it, Jump to passage.
- Swift port of `formatAnnotatedMessage` and `formatInlineReaction`, checked against golden vectors that the web formatter's tests read too. Adding the vectors to web tests touches `ui/`: agree that with the conversation pane session first. Include a vector with whitespace around the draft text, note and quotation: only the draft text is trimmed. The client has no occurrence token, so it sends `message_id` as the identity, as the web does without one.

## Done when
- Three notes on one reply survive kill and relaunch; one is edited, one removed; the message is sent offline and drains on reconnect as one message whose text matches the web formatter.
- A mid-turn send shows "Queued for after current turn".
- Streaming, tool and user text offer no Add note.
- A repeated tap on Remove, or across the list and annotation, removes nothing else and sends nothing. In-flight notes open read-only. Focus returns as specified.
- A simulated storage failure keeps the notes.

## Physical device checks (user)
Selection handles and edit menu; dock and sheet with the keyboard and in landscape; airplane-mode queue and drain; largest Dynamic Type; VoiceOver Add note action.
