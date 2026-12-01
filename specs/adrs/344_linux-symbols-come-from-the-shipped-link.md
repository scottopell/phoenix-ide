# ADR-344: Linux symbols come from the shipped link

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-DESKTOP-REL-002

## Context

Each Linux release job compiles the server twice: once with `release-min` for the published binary and once with `--release` for the `-debug` asset. The second build took 14 to 20 of the job's 33 to 39 minutes in 0.13.2-rc.33 and produced a 1.3 GB file. It is a different program, optimized for speed instead of size, so its addresses do not match the published binary and a core dump from a user cannot be resolved with it.

## Options considered

1. **Keep the second build.** The `-debug` asset is runnable by itself, but costs half the job and does not describe what users run.
2. **Publish the unstripped server as `-debug`.** Matches the published bytes and is runnable. Compressed, it was 88 to 91 MB with limited debug information.
3. **Publish a separate symbol file (`objcopy --only-keep-debug`) with a debug link from the server.** Matches the published bytes and was 41 to 48 MB. gdb finds it beside the server by name or by build-id. It cannot be run.

Debug information was measured on hosted runners, one build each. Time and peak memory are for x86_64 and then aarch64:

| | Time | Peak memory | Symbol file |
|---|---|---|---|
| none | 10:38, 12:05 | 5.0, 10.9 GB | |
| line tables only | 13:25, 16:45 | 5.9, 12.0 GB | 31, 38 MB |
| limited | 14:07, 13:00 | 6.1, 12.1 GB | 41, 48 MB |
| full | 12:07, 16:24 | 11.4, 15.3 GB | 73, 75 MB |

Differences of a few minutes are within what these single runs can tell apart. The memory differences are not.

## Decision

Link the Linux server once with limited debug information and publish option 3. Limited keeps function names, source lines and inlined frames at almost the memory of line tables. Full debug information is rejected because its aarch64 link peaks at 15.3 GB on a runner with 16 GB.

The release job refuses to continue unless both artifacts carry the link's build-id, stripping left the code unchanged, and at least half of a sample of Phoenix functions resolve to source lines. Some merged functions have no line of their own, so a single address proves nothing.

## Consequences

- A core dump or address from a published Linux server resolves with that release's `-debug` file.
- `-debug` files are no longer runnable, and local variables and types are not available in a debugger.
- The published server's code is not byte-identical to one built without debug information. The cause was not isolated. The stripped size differs by less than 0.1%.
- The browser CLI is built without debug information and so does not share dependencies compiled for the server.
- A retried older tag gets the new kind of `-debug` file, because the workflow, not the tag, defines the split.
