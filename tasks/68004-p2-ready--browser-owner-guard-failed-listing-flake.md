# owner_guard failed-listing test sometimes observes no failed listing

`phoenix-browser owner_guard::tests::a_failed_process_listing_is_not_an_empty_group` failed in CI
(run 46562255843, `check (rust test 4-4)`, PR #1270 at b6fe7dbfa), 0.184 s in:

```
panicked at crates/phoenix-browser/src/owner_guard.rs:912:9:
assertion `left == right` failed: a failed listing ended the wait
  left: 3
 right: 0
```

`left: 3` means the injected listing error was never returned: no listing ran while the leader was already `Gone`.
The test therefore did not observe the failed-listing path at all, so this failure alone does not show that a failed
listing ended the wait. Not reproduced.

Questions to answer:
- Can `terminate_among` return without listing after the leader is gone, and is that correct?
- Should the test drive the state it needs instead of racing the kill against the first listing?
