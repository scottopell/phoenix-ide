# Render static SVG and document-relative images in Markdown

## Observed behavior

Standalone raw SVG in rendered Markdown is not shown as an image. Relative Markdown images in nested files currently use the workspace root, even though the viewer knows the file's absolute path. Arbitrary temporary SVG paths are outside `/preview` authority by design. Explore cannot call file-based `present_svg`.

## Deliverable

Start a fresh branch from current public main, independent of the math PR. Render standalone, complete static SVG in assistant Markdown, including saved history and Ember, and the shared Markdown file viewer. Reuse the existing bounded XML-aware SVG validator; render accepted bytes only as an image, not injected HTML or navigable executable content. Preserve fenced and inline code, unsupported or incomplete source, current link and math behavior, and original Markdown copy. Give invalid or unavailable illustrations a readable fallback. For ordinary document-relative Markdown images, use the viewed file's directory when known and retain server preview containment checks. Do not extend filesystem authority, open arbitrary temporary paths, or add a remote fetch/proxy. Make inline static SVG the documented durable Explore workflow; for file references outside the workspace, explain to inline the drawing or stage it inside an authorized workspace via a write-capable workflow.

## Verification

- Generic public tests: multiline static SVG, denied active/external content, literal code and unfinished SVG, document-relative nested images, unavailable image fallback, math and existing links. Exercise actual assistant/history/Ember and document viewer routes, including reload, dark mode, and narrow viewport; use disposable data only.
- Verify the two original illustrations locally from a read-only source; keep all private content and paths out of public artifacts. Do not edit the source project. Separately check whether pasted image attachments survive a slash-skill invocation using a disposable fixture; report separately and do not fold an unrelated fix into this PR.
- Independently review the exact PR head and wait for full green CI, including downstream Rust checks if run. Leave merge and deployment to the requester.
