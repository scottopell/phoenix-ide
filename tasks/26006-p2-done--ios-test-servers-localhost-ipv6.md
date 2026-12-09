iOS test flake: `ReconciliationIdentityTests.testProvisioningRowThatTheListNamesIsListedOnceAndKeepsItsQueue` failed in CI run 48234030125 (PR #1454, which touches only terminal views): "the list stream never sent the list; online true, events task true, reconciling false, reconciliations started 0, client true, server http://localhost:56370". The app's list stream task was running and the stub server saw no request.

Cause: the stub's URL alternated its host between 127.0.0.1 and localhost on each read, while its listener binds only 127.0.0.1 (the fix of 42016). A request to localhost is tried on [::1] first, and the simulator shares the host's network, so anything listening on [::1] at that port answers in the stub's place.

Evidence (iPhone 17 Pro simulator, 20 rounds): with a decoy listener on [::1] at the stub's port, http://localhost:<port> was answered by the decoy 10 of 10 times and the 127.0.0.1 stub saw nothing; without it, the request fell back to 127.0.0.1 10 of 10 times. No test server binds [::1], so on CI the answer came from outside the tests (not shown which process).

## Outcome

- The reconciliation stub's URL is always http://127.0.0.1:<port>. Its alternation was not needed: setting a model's server URL rebuilds its client whether or not the URL changed (the comment that said otherwise was wrong).
- Two AppModelProductConversationTests that need a client but no server use http://127.0.0.1:1 instead of http://localhost (port 80, reached the same way).
- `TestServerAddressTests` fails when any test or UI-test source reaches a server by localhost.
