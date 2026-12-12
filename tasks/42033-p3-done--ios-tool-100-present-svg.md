Part of 04007. Renderer for `present_svg`: the SVG artifact presented by the agent. Decide with REQ-IOS-010 (no scripts, no remote loads) how it is drawn safely on iOS, or show its title with an action to open it on the web, never the raw markup as the only content. Cover: valid SVG, invalid SVG, error.

## Resolution (2026-12-11)

The app does not draw the SVG (REQ-IOS-010). A result the web accepts (`svgArtifactFromResult`'s checks, including that the reference names the result's own conversation) gets a card with its title, description and size, and an "Open on the web" link to `/c/<id>?source_transcript=<id>#message-<result id>`, where the web draws it. A failed or rejected SVG, and a reference the web would not accept, keep the generic card. Fixture `present-svg`; `SvgArtifactTests`.
