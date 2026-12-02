# ADR-350: macOS symbols come from the shipped link

- **Status:** Accepted
- **Date:** 2026-12-02
- **Affects:** REQ-DESKTOP-REL-002

## Context

The macOS server is published stripped, and Phoenix.app embeds the same signed bytes. A panic records addresses, the build UUID and the load address, but nothing published can resolve them. [ADR-344](344_linux-symbols-come-from-the-shipped-link.md) made the same change for Linux.

## Options considered

1. **A second, unstripped build.** Simple, but its addresses would not match the published server, and it doubles the slowest job.
2. **Publish the unstripped server.** Matches, but every user downloads the debug information, and the published bytes would no longer be the signed size-optimized server.
3. **Link once with debug information, let rustc write a dSYM beside it, strip the copy that is signed, and publish the dSYM zipped.** Matches by UUID and leaves the shipped server's size and kind as before.

## Decision

Option 3. The server is built with limited debug information and `split-debuginfo=packed`, so rustc runs `dsymutil` on the linked file. The release step strips that file into the asset that is then signed, notarized and embedded, and refuses unless the server, its stripped copy and the dSYM share a UUID, stripping left `__TEXT,__text` unchanged, no debug map remains, and at least half of a sample of 100 to 200 Phoenix functions resolve to source lines through `atos`. After signing, the signed server's UUID is compared with the dSYM again before `phoenix_ide-<target>-dSYM.zip` joins the release. C dependencies are built without debug information, as in ADR-344.

Measured on hosted `macos-15` (Xcode 16.4), one build each: the server build took 1,078 to 1,145 seconds against 837 to 990 for today's build; the published server grew by 34,832 bytes (0.06%) and its `__TEXT,__text` by 13,440 bytes (0.05%); the dSYM zip is 59.9 MB. With the dSYM, lldb attached to the running stripped server resolved 453 of 518 frames to source lines; without it, none of 254.

## Consequences

- An address, UUID and load address from a published macOS server resolve with that release's dSYM, and the same dSYM serves the server inside Phoenix.app.
- The published server's code is not byte-identical to a build without debug information; the cause was not isolated.
- Each macOS target adds about 60 MB to a release, and the build takes a few minutes longer.
- Preparation runs build and check the dSYM but do not carry it.
- A published tag keeps its assets: its retry is refused when digests differ. Only a tag not yet published gets the dSYM.
