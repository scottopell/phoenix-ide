# iOS Markdown parity

What the web conversation renderer does, and what the native client does for the
same source. REQ-IOS-010 makes this normative. Evidence names the web test that
states the behavior; "CSS" or "rendered" means no web test does. Vectors shared by
both sides are in `crates/phoenix-markdown/tests/parity.json`.

Web test files: **CM** conversationMarkdown, **MC** MessageComponents, **ST**
StreamingMessage.tables, **SD** StreamingMessage.disclosures, **MD**
MarkdownDetails, **PM** prepareMarkdown, **IN** markdown-disclosures/interpret.

## Blocks and inline

| Feature | Web behavior | Evidence | iOS target | iOS test |
| --- | --- | --- | --- | --- |
| Headings | 600 weight; h1 1.5, h2 1.3, h3 1.15, h4 1.05, h5-h6 1 rem; 16/8 spacing, none above a first h1-h4 | `index.css` `.agent-text-block h1`..`h6` (CSS) | same ratios over Dynamic Type; header trait | golden, trait, size order |
| Soft and hard break | soft break is a space, two spaces or backslash a line | rendered | same | golden |
| Strikethrough | `~~x~~` and `~x~` | PM "detects %s and preserves full GFM AST parity"; MC "keeps finalized agent message strikethrough and email autolinks enabled" | both forms | golden |
| Inline code | tinted rounded box; `short-atomic` when 1-12 characters without space, else `breakable` | MC "classifies finalized table columns and inline code at the renderer boundary"; ST; `index.css` | box; token kind applies in cells | shared vectors |
| Lists, nested, start, loose | native markers, start number kept, 24px indent, empty item kept | rendered | same, except the spacing of a loose list; an empty item shows its marker | golden |
| Task lists | disabled checkbox for `-`, `+` and ordered items | MC "keeps finalized agent message task lists enabled for plus and ordered markers"; PM | drawn box, "Completed"/"Not completed" | golden, label |
| Quote | accent bar, tint, nests; an empty quote is an empty box | `index.css` blockquote (CSS); rendered | same; an empty quote has the height of a line and keeps the marker of the item around it | golden, capture |
| Rule | line | `index.css` hr (CSS) | same | golden |
| Code block | box, scrolls sideways; an empty fence is an empty box | `index.css` pre; rendered | the same, empty fence an empty box | golden, layout |
| Code language | chooses the highlighter; no label | MC "renders readable code immediately and upgrades highlighting during idle time" | no label | golden |
| Syntax highlighting | Prism, after idle | same test | none | - |
| Mermaid | diagram, source controls, falls back to source | MC "renders mermaid fences as diagrams with source controls", "falls back to source when mermaid rendering fails" | source code block | golden |
| Raw HTML | never parsed; its text is shown literally | MD "does not enable raw HTML parsing inside or outside an envelope"; rendered | visible source | golden |

### Math fallback on iPhone and iPad

The native app does not typeset Markdown math. Conversation messages and the
Markdown document sheet show dollar delimiters and TeX commands as ordinary
paragraph text. Markdown soft breaks become spaces: a `$$` block with
`\text{Reachable} \subseteq \text{Acceptable}` on its own line displays as
`$$ \text{Reachable} \subseteq \text{Acceptable} $$`, not a centered equation.
Same-line `$$x^2$$` and inline `$x^2$` also remain text.

`MarkdownRowsTests.testMathStaysReadableAsProseInMessagesAndDocuments` covers the
row projection for streaming and finalized messages and Markdown documents.

## Links, images, references

| Feature | Web behavior | Evidence | iOS target | iOS test |
| --- | --- | --- | --- | --- |
| Link appearance | underlined without hover, 4.5:1 contrast | CM "underlines inline links without hover, including on touch, with theme-aware color", "has at least 4.5:1 text contrast on %s conversation surfaces" | underline and 4.5:1 | attribute, contrast |
| External link | new tab, noopener | CM "opens external destinations in a separate safe browsing context"; MC "opens finalized agent Markdown links in a new tab with safe rel attributes" | opens in the browser on tap, no preview | delegate |
| Unsafe schemes | non-navigable unsupported text (no `<a href="">`): file, javascript, data, tel, sms, custom schemes, credential-bearing URLs | CM "renders unsafe or malformed href as non-navigable unsupported text: %s"; conversationLinkRegression | no link (rejected by `phoenix-markdown` and `shouldOpenExternally`) | scheme table, `ConversationLinkTests` |
| Other destinations | `http`, `https`, `mailto` (credential-free) and allowlisted SPA routes; unrecognized relative paths render non-navigable unsupported text | CM, conversationLinkRegression | `http(s)` and `mailto` only, without credentials, control, invisible or reordering characters | scheme table |
| Bare URL, www, email | linked, a host without a dot too; trailing punctuation excluded | PM (https, www, email); MC strikethrough/email test, "keeps finalized agent plain URL auto-links opening in a new tab"; rendered | linked | shared vectors |
| `@conv:` link | routes to the conversation | CM "routes the actual typed conversation citation through the Markdown sanitizer and router" | opens the conversation in the app; only `@conv:` with a UUID, as on the web | `links_into_phoenix_take_the_webs_forms`, `ConversationLinkTests` |
| `@transcript:` link | routes with exact pinning | CM "routes the literal transcript citation with exact pinning and return state (%s)" | opens that transcript in the app, at `#message-<id>` when given; going back returns to the conversation it was followed from | `links_into_phoenix_take_the_webs_forms`, `ConversationLinkTests` |
| In-app paths | routed before file detection | CM "routes supported path %s before local file detection, including same-origin absolute URLs" | relative `/c/`, `/product-conversations/`, `/chains/`, `/transcript?source_transcript=...`, `/global`, `#message-<id>` anchors AND exact configured same-origin absolute conversation URLs open in the app; exact allowlisted non-conversation web-only SPA routes (`/`, `/new`, `/terminal`, `/about`, `/usage`, `/codex/login`, `/settings/{llm-language,slack,mcp}`, `/s/<token>`) prompt explicit same-origin Safari handoff without sharing app credentials (ADR-406; explicit web escapes such as `SvgArtifact` "Open on the web" remain Safari; peer/unrelated origins always open externally; unrecognized routes stay plain text) | `links_into_phoenix_take_the_webs_forms`, `ConversationLinkTests` |
| File paths | open the authorized in-app file viewer for any plausible text/source filename regardless of niche extension (sibling, parent-relative, dotfiles, known extensionless files, `:line` and `#Lline-Lend`; bare prose requires `/`) | CM "preserves local file-path viewer behavior"; conversationLinkRegression | tap-only read-only document sheet (`DocumentSheetView`, ADR-406) accepting any plausible file path regardless of niche extension (sibling & parent-relative inside the confirmed active conversation root, dotfiles, known extensionless files, `:line`/`#Lline-Lend`), using lexical client-side root containment and Bearer-authenticated `GET /api/files/read` (which enforces the server's shared instance-wide canonical allowlist and distinguishes 404 inaccessible vs 400 unsupported binary from unsupported link syntax), verifying non-redirected exact same-origin JSON/image responses; archived/unconfirmed/outside-root paths show explicit unavailable states; general file browser and file-review annotations (`REQ-IOS-019`–`021`) remain deferred by ADR-309 | `shared_conversation_link_matrix_matches_phoenix_markdown_contract`, `ConversationLinkTests` |
| References | full, collapsed, shortcut; first definition wins | CM "resolves full, collapsed, and shortcut reference links without promoting shared image definitions"; IN "uses source-order first wins and keeps definition node identity" | same | golden |
| Unused definition | hidden | rendered | hidden, as on the web | golden |
| Footnotes | superscript links, one "Footnotes" section, first definition wins | MC "keeps finalized agent message footnotes enabled when GFM syntax is present"; SD "couples cross-code late footnotes with global order, duplicate refs, first definition wins and one footer" | the same for a note that is referred to; one that is not is shown where it stands (see below) | shared vectors, golden |
| Undefined footnote | literal `[^9]` | rendered | same | golden |
| Remote image | loaded | MC "keeps finalized agent remote Markdown image URLs unchanged" | alt text, link, never loaded (REQ-IOS-010) | structural |
| Local and screenshot images | via `/preview` | MC "renders finalized agent local Markdown images through the preview allowlist path", "renders finalized browser screenshot attachment images through the bounded preview path" | alt text | - |
| data: and blob: images | loaded | MC "keeps safe data image URLs through ReactMarkdown sanitization", "keeps blob image URLs through ReactMarkdown sanitization" | alt text, no link | scheme table |

## Tables

| Feature | Web behavior | Evidence | iOS target | iOS test |
| --- | --- | --- | --- | --- |
| Own scroll container | table alone scrolls; column count exposed | MC "wraps finalized agent message tables in a local horizontal scroll container", and the streaming version | only the table scrolls, at least full width | layout at 320, 390, 1024 |
| Structure | one header row, then body; a header alone is a table; every cell present | ST (`assertTableStructure`) | same | golden |
| Column kinds | numeric, atomic, compact, prose, label from body text | MC "classifies finalized table columns and inline code at the renderer boundary"; ST expects atomic, atomic, label | port `classifyTableColumn` | shared vectors |
| Column widths | numeric and atomic never wrap; compact 5.5rem/26vw to 11rem/42vw; label 5.5rem/24vw to 16rem/48vw; prose 10rem/44vw to 30rem/76vw | `index.css` `[data-column-kind]` (CSS) | same limits, scaled by Dynamic Type | layout |
| Alignment | left, center, right from the delimiter row; unspecified is left | rendered, `index.css` (CSS) | same, natural leading when unspecified | golden, layout |
| Header and stripes | weight 600, tint; even rows striped | `index.css` th, `tr:nth-child(even)` (CSS) | same; a cell is spoken after its column's and row's headers | capture, accessibility |
| Inline formatting in cells | bold, code, links | ST (`strong`, `code` token kinds) | same | golden, capture |
| Short row | padded with empty cells | rendered | same | golden |
| Too many cells | extra cells are dropped | rendered | dropped, as on the web; copying the message keeps them | golden |
| Pipe-less and quoted tables | tables | PM | same, but a pipe-less table directly after a line of text is a paragraph | golden |
| Streaming | no table until the delimiter row is complete; then live and final markup are identical at every partial token | ST "preserves the actual ACL reply through cumulative partial table tokens and finalization" | same, with the same fixture `fixtures/assistantFinalization/acl-reply.md` | the ST cut points |
| Selection across rows | browser selection | no test | across cells, and into the blocks around | delegate, pasteboard |
| Copy | per message, as Markdown; none per table or code block | MC "copies finalized agent text blocks as markdown from the mobile copy button" | Copy table and Copy code are additions beyond the web | pasteboard |

## Disclosures (REQ-CONV-025)

| Rule | Evidence | iOS test |
| --- | --- | --- |
| Same-line and adjacent roots admitted | MD "renders admitted root and adjacent envelopes after %j"; IN "admits same-line adjacent completed root envelopes" | shared vectors |
| Boolean `open` only | MD "preserves boolean presence %s and drops other source properties" | shared vectors |
| Inline, nested, quoted or listed wrappers stay literal | MD "keeps inline wrappers literal in the same paragraph: %s", "rejects inline nesting in a completed root envelope"; IN "rejects invalid or non-root frames: %j" | shared vectors |
| Code, links, titles, tables, footnotes, opaque HTML own their tags | IN "retains native same-line body structure: %j", "preserves opaque %s with lead %s"; MD "preserves %s tokens in the summary and body" | shared vectors |
| Reference labels shield by syntax, defined or not | IN "syntax-first label %s, defined=%s" | shared vectors |
| Recovery after malformed or unclosed wrappers | IN "promotes a native-root child only from an unclosed body", "restarts after a malformed but closed root envelope", "suppresses a completed invalid ancestor but accepts a following independent wrapper", "does not retroactively promote a child after reaching body phase: %j" | shared vectors |
| Paragraph ownership | IN "keeps adjacent inline candidates in one paragraph: %s", "releases paragraph ownership at native boundary %j", "does not lend a closed root admission to subsequent prose" | shared vectors |
| Multi-line tags; no grammar across a blank line | IN "retains valid multiline attributes: %j", "does not complete tag grammar across a blank line: %j" | shared vectors |
| Summary is phrasing, never definitions | IN "parses summaries as phrasing, never definitions or block structure" | shared vectors |
| Global definitions and footnotes | IN "uses source-order first wins and keeps definition node identity", "resolves late GFM footnotes across the disclosure boundary" | shared vectors |
| BOM and CRLF offsets in UTF-16 | IN "uses original UTF-16 offsets and line coordinates with BOM and %j" | offsets |
| Bounded work | IN "bounds lazy validation with %i overlapping long candidates" and the other "bounds" tests; "accepts a 150k source without a semantic size cap" | timing budget at the same sizes |

## Streaming

| Rule | Evidence | iOS test |
| --- | --- | --- |
| Settled chunks do not change when the tail grows | SD "keeps completed chunk revisions stable when only the tail grows" | prefix identity |
| A late definition does change earlier chunks | SD "invalidates an earlier reference chunk when its global destination changes" | prefix |
| Fence closure is the parser's, not a heuristic | SD "uses canonical values and narrow fence closure for %j", "removes the legacy same-delimiter markdown nesting heuristic only from streaming rendering" | the same 12 cases |
| An incomplete disclosure is not promoted | SD "does not promote an incomplete disclosure containing real unfinished quote code" | shared vectors |
| Containers and disclosures are not split | SD "keeps complete root containers and disclosures together" | golden |

- The last text of a reply that is arriving is bounded as a finished one is, and shows
  its end, whose start moves a quarter of the bound at a time. A finished text shows its
  start, with "Show all". An arriving text over 4,000 characters that has a label is one
  VoiceOver stop, without its links.
- A row is drawn again when it is no longer the last one, so a selection in the last
  row, made while the reply arrives, is lost.

## Known parser differences

The native parser is pulldown-cmark; the web's is micromark. Names in parentheses
are vectors that pin a difference. "Text" means the rendered text differs, so
annotation offsets and quotations can differ from the web's for that message.

Links and addresses:

- Text: a bare URL with markup, escapes or an entity directly against it. The web
  takes them into the URL as written; the native client ends the URL at the markup
  or decodes the entity, and the link opens that other URL
  (`url-against-emphasis`, `url-against-code`, `url-against-underscores`,
  `url-against-entity`, `url-before-escape`, `url-before-escaped-underscore`).
- The web runs its GFM syntax only on a message that looks as if it has some, and
  the native client always does. So an uppercase `HTTPS://` or `WWW.` URL alone is
  text on the web and a link natively (`url-upper-alone`, `www-upper-alone`), as is
  an email whose domain has an underscore (`email-underscore-domain`).
- An email address with a one-letter top-level domain is text natively. The web
  links it only in a message that has other GFM syntax
  (`email-one-letter-domain-prefiltered`).
- An email directly after a non-ASCII letter, directly beside other text, or whose
  local part is only punctuation, may link on one side only
  (`email-after-letter`).
- A `www.` URL directly after a link or image may end elsewhere
  (`www-after-link-before-star`).
- A link target with a control character, as from `&#13;`, is refused natively.
- A bare URL after an escaped or markup-hidden `[` may link on one side only.
- A paragraph of nothing but an empty link is an empty paragraph on the web and no
  block natively; neither has text (`empty-link-paragraph`).

Footnotes:

- A note that nothing refers to is hidden on the web and shown where it stands
  natively, its first text after `[^label]:` (ADR-339; `lone-unreferenced-note`,
  `unreferenced-note-in-item`, `unreferenced-note-with-list-first`,
  `unreferenced-note-that-refers`, `unreferenced-note-beside-referenced`,
  `note-before-paren-image`, `note-before-paren-escaped`, `disclosure-62`,
  `unreferenced-note-in-quote`, `unreferenced-note-first-in-quote`,
  `unreferenced-note-after-blocks-in-disclosure`,
  `reference-in-a-hidden-repeated-note`). A
  reference inside such a note does not count. While a
  message arrives, a reference that comes later moves its note to the end, and a
  repeated definition of that label disappears. A later definition of a label that
  is referred to is hidden on both.
- Text: a label with spaces is a note natively, and never one
  on the web. There the line is ordinary text, unless it is a whole, valid link
  definition that does not continue a paragraph, as a body of one word makes it
  (`[^Note 1]: see`, `footnote-label-with-space`): then it is hidden on the web too.
  Where it is text on the web and nothing refers to it, which is usual for text that
  was not meant as a note, the line and what continues it are natively a paragraph of their own, which differs after a line of text (`unreferenced-spaced-label-after-text`).
- Text: on the line directly after a note's text, one complete
  tag alone that cannot interrupt a paragraph (`<t>`, `</t>`, `<t a="b">`, but not
  `<div>`, a comment or `<t> x`) ends the note on the web after that line. Natively
  the tag and what follows stay in the note as its paragraph, until a blank line or
  a line that ends a paragraph, such as a heading, list, quote or fence. `[^1]: Note text`, `<instructions>`, `Do the work`,
  `</instructions>` is ordinary in a prompt, and when nothing refers to the note
  all of it is one paragraph, where the web shows the lines after the tag
  (`html-line-after-unreferenced-note`). When something does, the lines are shown
  in the note instead (`html-line-after-referenced-note`). **Text is lost** natively
  when a label that is referred to is defined twice: only its first note is shown, so what a later one takes in is lost even when it is
  referred to (`html-line-after-repeated-note`).
- Text: a footnote reference inside link text or image alternative text makes the
  outer markup literal natively (`footnote-in-link`, `footnote-in-image-alt`,
  `note-before-paren-in-link`).
- Text: a defined reference link directly before a footnote reference is a link
  natively and text with its brackets on the web; both show the note
  (`note-after-reference`).
- Text: an image whose label is a footnote reference, followed by a defined
  reference, is that image on the web. Natively it is `!`, the note and a link
  (`image-of-note-label-reference`).
- Text: labels that match only under full case folding, such as `ß` and `SS`, match
  on the web only (`footnote-label-sharp-s`). Natively nothing then refers to the
  note, and it is shown where it stands (`unreferenced-sharp-s-label`).

Other:

- Text: a strikethrough over a line break, in a message with no other GFM syntax,
  shows its tildes on the web (`strikethrough-over-lines-alone`).
- Text: a single-tilde strikethrough directly against a word character or
  punctuation is struck on the web, literal natively (`single-tilde-in-word`).
- Text: emphasis delimiters directly against an emoji sequence or other character
  past U+FFFF (`emphasis-before-emoji`), between a strikethrough and a word
  (`strong-after-strike-before-word`), or around an escape (`escape-in-strong`).
  Adjacent strong runs may also join, which changes no text.
- Text: a list that could not interrupt a paragraph (ordered from a number other
  than 1, or with an empty first item) directly after indented code is a paragraph
  on the web, a list natively (`ordered-list-after-indented-code`,
  `empty-item-after-indented-code`, `ordered-list-after-indented-code-in-quote`).
- Text: a definition in a later nested item after indented code may be used on one
  side only (`definition-in-item-after-indented-code`).
- Text: an empty item nested in a list that interrupts a paragraph is its marker's
  text on the web (`empty-item-in-list-after-paragraph`).
- Text: an empty nested item in a list that interrupts a paragraph takes the next
  line on the web (`text-after-nested-item-in-paragraph`,
  `setext-after-nested-empty-item`).
- Text: a pipe-less delimiter row that is also a list marker is a list on the web, a
  table natively (`pipe-less-delimiter-that-starts-a-list`), with lone carriage
  returns too (`lone-cr-pipe-less-table`). **Text is lost** natively: cells beyond
  the header's columns are dropped from what the web shows as a list
  (`pipe-less-list-delimiter-with-more-cells`).
- Text: a line of HTML directly after a quote's paragraph ends the quote on the web
  and continues it natively (`html-line-after-quote`).
- Text: an indented line directly after a table is code on the web and a row
  natively (`indented-line-after-table`). **Text is lost** natively: what follows
  one pipe too many on that line, as in a shell pipeline, is dropped
  (`indented-line-after-table-with-more-cells`). Directly after a quote, the web splits
  indented code at blank lines (`indented-code-after-quote`).
- Text: table lines directly after a list that ends in a table are a paragraph on
  the web, a table natively (`table-line-after-list-table`).
- Text: a task marker on the line after its list marker is a task natively
  (`task-on-a-later-line`). A hard break directly after a task marker leaves a line
  break on the web (`task-before-hard-break`).
- Text: a fence left open inside a list item keeps a trailing newline natively
  (`fence-left-open-in-item`, `open-fence-in-task`, `indented-code-in-task-item`,
  `disclosure-77`),
  as does one in a quote (`fence-left-open-in-quote-with-blanks`).
- Text: a table whose header ends in a backslash, has only an escaped pipe, or has
  one column and follows a line of text or a delimiter without a pipe is a paragraph
  natively (`table-header-ends-in-backslash`, `table-header-only-escaped-pipe`,
  `table-one-column-after-text`).
- Text: a table whose header has no leading pipe, directly after a line of text, is
  part of that paragraph natively, with all its text (`table-after-text`,
  `table-after-text-in-quote`, `table-after-text-in-item`,
  `table-after-text-in-loose-item`, `table-after-two-lines`,
  `table-after-text-indented`, `table-after-text-definition-in-header`).
- **Text is lost** natively: a table header line that is a whole, valid link
  definition (`[a]: b|c`, `[a]: <b | c>`, `[a]: b "c | d"`) is taken for one. The
  header is not shown at all, and the rest of the table is a paragraph
  (`definition-like-table-header`, `definition-like-table-header-with-row`,
  `definition-as-header`, `angle-definition-as-header`,
  `titled-definition-as-header`). `[a]: b | c` is not a valid definition and is the
  table's header on both sides. Copying the message keeps the text.
- Text: such table lines in a footnote's paragraph. The web ends the table, and so
  the note, at the first line that is not indented. Natively that line stays in the
  note (`table-like-lines-in-referenced-note`), whether or not anything refers to it
  (`table-like-lines-in-note`).
- A loose list has a tight list's spacing natively: the block model does not record
  which a list is.
- Text is bounded in the transcript: at most about 3,500 points of one paragraph,
  heading, summary, code block or source block are drawn, and a line of code at most as wide.
  "Show all" opens the whole text, where it scrolls and can be selected and copied.
  The web draws everything.
- A form feed takes no space natively.
- VoiceOver hears a marker with its text and not as an element of its own.
- Tables: a column is never narrower than its longest word. On the web the column's
  `max-width` wins, and a longer word is drawn over the next cell.
- Tables: a date such as `2024-11-30` can break at its hyphens on the web and not
  natively. Between ends of lines the system's rules apply: a long address may break
  after a slash, which the web does not do.
- Tables: at most 100 rows, 400 cells, 40 columns, 20,000 characters and 2,000 of one
  cell (fewer at larger text sizes) are drawn. "Show all" opens the whole table as
  Markdown text. The web draws everything. The column kinds are those of the part drawn.
- Tables: the web's own table background and its row hover are absent, so stripes are
  seen here. Padding grows with the text, up to 1.4 times; the web's is 8 and 12 pixels.
- Tables: without a label or prose column, the spare width is shared equally, as on
  the web.
- Tables: with several windows on iPad, `vw` is the width of the first one.
- Tables: a cell copied with its table has no inline styles, and characters Markdown
  would read are escaped, except in addresses.
- Text: a vertical tab or form feed at the end of a line is space natively, and is
  dropped (`vertical-tab-in-text`).
- **Text is lost** natively: a line like a link definition with a vertical tab or
  form feed beside its destination or after its title is one natively, and so is
  hidden. On the web it is text (`form-feed-ends-definition`,
  `form-feed-ends-title`). Elsewhere these characters can decide whether a line is
  blank or a marker on one side only, which changes blocks.
- Text: an ordered list that does not begin at 1, as the first thing in a quote that
  interrupts a paragraph, is text on the web (`ordered-list-after-quoted-text`).
- Text: a line of HTML directly after a list item or a table is a block on the web,
  and part of the item or a row natively (`html-line-after-item`,
  `html-line-after-table`).
- Text: a label left open directly after a defined reference keeps the reference's
  brackets on the web (`label-left-open-after-reference`).
- A reference in a fence's info string is decoded on the web only
  (`fence-info-reference`).
- Text: a numeric reference to a noncharacter is U+FFFD on the web and that
  character natively (`noncharacter-reference`).
- Text: a message is one source block natively when it has a line with more than 256
  container marks and steps of indentation, counted wherever they stand, or when the
  parser could read more than 128 MiB of it again at lines with `[^`. Lines inside
  code count too: one indented by more than 512 columns or 128 tabs, or with more
  than 256 separate `>`, makes the whole message source. Trailing space does not.
- A message shown as one source block is not byte for byte what was sent: line
  endings are LF, a NUL is U+FFFD, a byte order mark at the start is gone, and so is
  space at the end.
- Text: a message on which the parser panics is one source block natively. One way
  is a definition in a list item followed by a line of only blanks, or of a form
  feed or vertical tab (`definition-in-item-then-blanks`,
  `form-feed-after-definition`).

Disclosures:

- A tag the web recognizes but does not accept is literal text on both sides.
  A line ending inside it is a space on both, with the spaces beside it. Text: a tab
  beside one is dropped natively (`rejected-tag-tab-after-line-ending`), and so are
  spaces before a line that does not begin with a letter. The web drops the spaces of a
  tag that runs to the end of its block (`rejected-tag-to-the-end-of-its-lines`).
- Only the chevron opens and closes a disclosure. On the web the whole summary does;
  natively its text can be selected instead. VoiceOver reads the summary as the
  chevron's label, and after it only the links in it. Of a summary over 200 characters
  the chevron speaks the start, and the text after it all.
- What the user opened or closed stays so for the life of the app, or until its cached
  data is cleared, also when the message is scrolled away or parsed again. On the web it does not.
- Random malformed combinations of tags, fences, unfinished code spans and unfinished
  titles may be accepted on one side only.
- A message whose envelopes and surrounding text disagree about what owns a tag, or
  that would take more than 32 times its length (at least 1 MiB) to search for root
  blocks, shows its disclosures as source.
- Text: a comment left open keeps its last line ending on the web
  (`comment-left-open`).
