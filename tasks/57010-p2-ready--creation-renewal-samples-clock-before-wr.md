A delayed creation-claim renewal can revive an expired lease.

`renew_conversation_creation_claim` and `renew_product_creation_claim` take `now` from the caller, sampled before the wait for a pool connection and the write lock. A renewal that waits past the lease compares the lease with a stale `now`, passes, and extends a claim that had already expired. The creation spec says an expired claim cannot be revived and that the clock is sampled under write authority.

Fix: sample the clock inside the transaction that holds write authority, in both functions. Test: a renewal delayed past its lease by a held write lock must report the claim lost. Found in the independent review of PR #1278; not caused by it.
