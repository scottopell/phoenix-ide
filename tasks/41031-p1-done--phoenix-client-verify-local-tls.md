# Verify TLS for Phoenix client connections

The client verifies HTTPS certificates and hostnames by default, accepts an explicit CA bundle, and requires an explicit destination. `PHOENIX_TLS_INSECURE=1` is a warned opt-in; passwords are never sent over HTTP. The same policy applies to requests, authentication and SSE. ADR-403 records the compatibility changes.

Validation: the client suite and devpy wrapper passed on macOS, covering name-constrained CAs, invalid certificates and hostnames, credential-safe HTTP errors, cookie isolation and slow streams. Tests used mock or local servers, not production; Linux was not tested locally.
