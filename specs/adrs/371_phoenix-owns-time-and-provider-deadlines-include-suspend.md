# ADR-371: Phoenix owns time access and provider deadlines include suspend

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-LLM-011 and the Rust workspace time boundary
- **Amends:** [ADR-048](048_absolute-llm-provider-attempt-deadline.md)

## Context

A production Coordinator request began as its Mac went to sleep. Phoenix recorded ten minutes on its attempt clock and expired the request after 77 minutes of wall time. The queued message reached the transcript after retry. Tokio's clock on macOS excluded suspend, leaving the old request active after resume.

Phoenix code also accessed native clocks, calendar clocks and async timers directly. A specific call site could change clock semantics without an explicit choice at an application boundary.

## Options considered

1. Keep Tokio's deadline and clear the busy indicator on wake. That leaves the old provider attempt active.
2. Use a UTC expiry. Changes to the civil clock could extend the attempt or expire it early.
3. Use a shared Phoenix time API and an elapsed clock that includes suspend for the provider deadline.

## Decision


Rust callers acquire clock readings and timers through `phoenix-time`, exposed alongside the filesystem environment by `phoenix_core::runtime_env::time`. The workspace's structural and compiler checks reject direct access to native clock types, calendar-clock reads and timer APIs. Existing uses of calendar timestamps, native elapsed measurements, and Tokio scheduling keep their respective semantics. The time boundary also owns native clock calls used by forked helpers.

The provider service uses `DeadlineClock` for ADR-048's single absolute attempt deadline. It reads a suspend-inclusive monotonic clock on macOS and Linux. At every poll it checks the deadline before polling the provider. If the provider stays pending, the local timer gives Phoenix a chance to recheck at intervals no greater than one second of scheduler time. The clock does not depend on changes to the civil clock. The timeout metric uses elapsed time from the deadline's own clock.

## Consequences

Other runtime timers continue to use their existing clocks. An in-flight provider attempt that never receives another event incurs at most one extra clock check per second while waiting.

Tests may use virtual Tokio time for existing timing scenarios. Additional tests advance a simulated suspend-inclusive clock while Tokio time stays paused. They cover both a provider that is ready on resume and a provider that never wakes the runtime.
