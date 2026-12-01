The hosted `Settled reading browser QA` workflow (job `delayed-image`) fails
intermittently with `Copy jumped the transcript scroller: 1483 -> 0`, asserted by
`assertEmberTracking` in `ui/scripts/capture-product-conversation.mjs`, story
`ember-tracking-observations`, viewport `tracking-393-dark`.

On mobile the script focuses and clicks "Copy system observation" and then finds
the transcript at scroll position 0. Cause unknown. It may be a product defect
(the transcript really jumps to the top after Copy on a phone) or a script defect
(measuring before layout settles).

Evidence: the same commit (`db8854fbd`) passed in run 46364366425 and failed in run
46364365223. Also failed with the same numbers on `3d1529f43` (run 46330676608) and
`e297999e3` (run 46554049351 attempt 1; attempt 2 passed). Failures of the same
assertion go back to 2026-11-23 on `fix/compact-ember-observation`.

Done when the cause is explained and fixed without widening the tolerance or adding
sleeps or retries.
