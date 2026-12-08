# iOS test flake: Markdown copy tests read an empty clipboard

In a full unit-suite run on an iPhone 17 Pro simulator (iOS 26.5), two copy tests
failed together, each reading nil from `UIPasteboard.general` after copying:
`MarkdownLayoutTests.testCopyIsPlainTextAndPasteIsNotOffered` ("bold link") and
`MarkdownTableTests.testCopyKeepsCharactersMarkdownWouldRead`. Seen once in six
full-suite runs at main (2b5c22adb-era) during the 42016 investigation; they pass
alone.

Likely the shared general pasteboard: another test or the simulator writes or clears
it between the copy and the read, or the write has not landed yet.

## Done when

- The cause is found (which test or process touches the pasteboard in that window),
  and the tests either use a pasteboard of their own or wait for the write, so that
  they pass reliably in full-suite runs.
