# Federation subscription test panics with "database is locked"

`api::federation_two_instance::subscriptions::healthy_300ms_subscription_requests_finish_across_bounded_passes_without_restarting_create`
failed once in CI (run 46543489088 attempt 1, `check (rust test 3-4)`, merge of 5cbea6ffa into 2ff5e3baa; that
change touched no Rust). The shard had run 1,146 passing tests before it.

```
thread '...healthy_300ms_subscription_requests_finish_across_bounded_passes_without_restarting_create' (15097)
panicked at crates/phoenix-ide/src/api/federation_two_instance.rs:205:10:
called `Result::unwrap()` on an `Err` value: Sqlx(Database(SqliteError { code: 5, message: "database is locked" }))
  unwrap<ClaimAuthoritativeTurnResult, DbError>   federation_two_instance.rs:205
  called from                                      federation_two_instance/subscriptions.rs:46
  called from                                      federation_two_instance/subscriptions.rs:1523
```

The failing call is `claim_authoritative_turn`, the production claim path, inside the fixture's `materialize_received`.
Not reproduced. The test failed 1.661 s in. No matching failure in the 25 most recent failed CI runs at the time.

Questions to answer:
- Which other connection held the write lock, and for how long?
- Is the busy timeout missing on this connection, or was it a deferred read upgraded to a write (SQLITE_BUSY returned
  without waiting)? Plain code 5 does not distinguish them.
- Can the production claim path return this error to a caller, and does that caller retry?

Do not fix it by retrying only in the test.
