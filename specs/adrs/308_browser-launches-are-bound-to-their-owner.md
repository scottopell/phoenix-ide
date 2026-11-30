# ADR-308: Browser launches are bound to their owner

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-BROWSER-000, REQ-BROWSER-001

## Context

Fourteen headless Chromes, aged 4 to 21 days, were found reparented to PID 1 on one host. Nine of their profile names are the hash of a work scope in that host's production database, so production launched at least those. Production is routinely stopped with SIGTERM, and the server's shutdown path never closed browser sessions. The exec shim gives each Chrome its own process group, which also takes it out of reach of launchd's group cleanup. `kill_on_drop` covers none of this.

None of the abandoned profiles still held its ownership marker. They sit under the macOS per-user temp directory, where `dirhelper` deletes files unread for three days.

Separately, each Chrome launch on macOS clones the application bundle under `/private/var/folders/.../X`. Measured on Chrome 158, only a prompt CDP `Browser.close` removed the clone. SIGTERM to the root, SIGTERM then SIGKILL to the group, plain SIGKILL, and a `Browser.close` that hit Chrome's teardown watchdog all left it.

## Options considered

1. **Close browsers at server shutdown only.** Does nothing for SIGKILL, abort or panic.
2. **`PR_SET_PDEATHSIG`.** Linux only, and tied to the death of the spawning thread rather than the process.
3. **A pipe held by the owner.** Any child that inherits the write end delays detection, and macOS cannot create a pipe close-on-exec atomically.
4. **A guardian that watches the owner's birth identity.** Portable, independent of descriptors, and can be running before Chrome execs.
5. **Sweep by name, age or PPID.** Cannot tell an abandoned Chrome from one that belongs to another worktree or tool.
6. **For clones: close gracefully, or sweep them.** Graceful close is not reliable. A clone does not name its Chrome, and Chrome holds no file in it open, so ownership cannot be established.
7. **For clones: disable the `MacAppCodeSignClone` feature.** No path leaves a clone because none is made.

## Decision

Options 1, 4 and 7, with launch records for reclamation. The shim starts the guardian and waits for it before exec. Records live in the state directory rather than the profile, and grant authority only together with a live match of birth identity, user, arguments and group. Existing clones and unrecorded profiles are never swept.

Chromes under an owner without the shim, which only test binaries are, get a guardian forked after launch.

A PID means nothing outside its own host, boot and PID namespace, and state directories can be shared across all three. Records therefore name all three, and any mismatch or missing value makes the launch unreclaimable rather than dead.

Deletion moves the profile aside under the launch lock and removes it after releasing the lock, so a large profile does not block launches. An interrupted removal is finished by a later sweep.

A process outside the launch group cannot be ended, because nothing identifies it, yet it can name the profile, write into it through an open directory, or recreate it. The sweep has no later turn in the same run, so it retries those three for five seconds and otherwise leaves the record. On Linux a thread group whose leader has exited reads as a zombie while its other threads can still write, so it counts as alive until one thread is left.

Chromium is understood to have its Linux helpers replace their argument vector with one space-joined string. This comes from knowledge of Chromium and was not checked on a Linux host. If it is wrong, the only cost is that a profile is spared more often. The search for processes using a profile therefore looks for the profile argument inside each argument. Identifying the recorded root stays exact, because there a match grants authority instead of withholding it.

Draining a group on macOS also treats EPERM from a group signal as undelivered when the owned root is waitable: the kernel answers EPERM once only zombies remain, which failed closes that raced Chrome's exit and retained their profiles.

## Consequences

- **Positive:** Chrome ends when its owner does, including by SIGKILL. An abandoned launch group no longer blocks its scope's next launch once reclaimed.
- **Negative:** One small extra process per Chrome, polling ten times a second. A launch fails if the state directory is not writable. Reclaiming a dead owner's profile discards its cookies; launch-group profiles could not be reused before either.
- **Limits:** If the guardian and the owner are both killed, the Chrome lives until the next startup under the same scratch root. A launch stranded by a reboot, or by the end of its container, is never reclaimed, and neither is one on a Linux host without `/etc/machine-id`. A record that cannot be read at all blocks profile deletion until someone removes it. An owner without the shim that dies between spawning Chrome and forking the guardian leaves a Chrome that reclamation cannot identify. Orphans and clones from earlier builds have no record and need manual removal.
- **Limits:** The clone protects a running Chrome's code signature when the application is updated in place. Headless sessions do not depend on it.
