MarkdownStreamTests.testATextBeforeTheDrawingWaitsForIt fails about one run in five in Catalyst under load, on main as on other branches: it measures 0.20 s where it expects at least 0.38 s.

The test hosts a view whose update sleeps 0.2 s for the first text, then checks that the second parse waits as long again. When the host is slow, the run loop observer that records the cost can run before the slow update is counted, so the second text is parsed after 0.2 s only.

Find what decides the order under load and make the test wait for the measured cost, not for the clock; do not lengthen the bound.
