# Verify TLS for Phoenix client connections

The client verifies HTTPS certificates and hostnames by default, accepts an explicit CA bundle, and requires an explicit destination. `PHOENIX_TLS_INSECURE=1` is a warned opt-in; passwords are never sent over HTTP. The same policy applies to requests, authentication and SSE. ADR-403 records the compatibility changes.

Validation: 67 client tests passed on macOS with Python 3.11 and 3.13, including name-constrained CAs, invalid certificates and hostnames, credential redaction, HTTP/SSE failures and slow streams. The devpy wrapper passed. Linux was not tested locally; tests used mock or local servers, not production.
