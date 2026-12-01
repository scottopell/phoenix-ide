On v0.13.2-rc.33, 31 minutes after a start (2026-12-01 15:38:23-15:38:34 UTC), six pool acquires waited 6.3 to 11.1 seconds and then all got a connection within 30 ms of each other. Nothing failed. The pool flight record:

```json
{"version":1,"trigger":"slow_acquire","boundary":null,"written_at":"2026-12-01T15:38:25.674115+00:00","pid":80944,"uptime_ms":1883979,"pool_max":10,"pool_size":5,"pool_idle":0,"unlisted":4,"probe_wait_ms":2240,"runtime_silent_ms":193,"settlement_retries_total":0,"settlements_waiting":0,"holders":[{"held_ms":2464,"acquiring":false,"operation":"unlabeled"}],"wal_bytes":2723352,"host":{"load_one":2.20947265625,"available_memory_bytes":8922890240,"swap_used_bytes":14536081408,"disk_available_bytes":23900086272}}
```

Proven: the pool had 5 of 10 connections, none idle, one listed holder and 4 unlisted; the holder kept its connection 11.0 seconds; the runtime answered (193 ms); no slow statement is logged inside those seconds; the startup reconcile had ended 20 minutes before.

Inferred, not proven: opening connections, or their first reads, stalled on disk or swap. 14.5 GB of swap was in use and the process footprint was 7.2 GiB, most of it left from the startup reconcile (ADR-341 bounds that).

Do nothing unless it recurs on a build with ADR-341. If it does, find out whether the unlisted connections were opening and what they waited on.
