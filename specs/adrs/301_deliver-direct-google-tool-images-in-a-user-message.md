# ADR-301: Deliver direct Google tool-result images in a user message

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-LLM-004, REQ-BT-003, REQ-BT-006
- **Amends:** ADR-277

## Context

ADR-277 sends Gemini tool-result images as `image_url` parts of the tool-role
message, qualified against a gateway. Google's own OpenAI-compatible endpoint
rejects that shape with HTTP 400, `Invalid content part type: image_url`. The
rejected request replays from history, so a conversation holding any tool image
cannot continue on that endpoint.

Synthetic probes of the direct endpoint accepted text-only tool messages
followed by one user message carrying the images, identified two images'
colors in call order, and accepted further signed tool rounds afterwards.

## Options considered

1. Use the user-message shape for every built-in Gemini endpoint.
2. Select the shape from the endpoint host.
3. Drop tool-result images on the direct endpoint.

## Decision

Choose option 2. A built-in Gemini model whose endpoint host is
`generativelanguage.googleapis.com` keeps text, error text, and call identity in
the tool-role message. Images from one uninterrupted run of tool results follow
that run in a single user message, each group preceded by a text part naming its
tool call. Other configured endpoints keep the ADR-277 shape.

## Consequences

Direct Google conversations can inspect tool images. The model receives them in
user-role content, attributed to a call only by the label text. The gateway
shape is unchanged. An unrecognized proxy in front of Google's endpoint gets the
gateway shape.

## References

- [LLM requirements](../llm/requirements.md), REQ-LLM-004.
- [Chat Completions contract](../llm/chat-completions.allium).
- [ADR-277](277_preserve-gemini-tool-result-images.md).
- `ChatRoute::for_model` and `chat_tool_result_content`.
