# Authenticated standalone synthetic source65 input

This directory retains original manifest bytes and a fresh read-only GitHub
artifact-metadata response for the successful disposable lifecycle artifact:

- artifact: `16131654519`, run `47980601645`;
- controller: `f8aa3c73504c44c100f2f82b08ad8ccd1905afc4`;
- archive SHA256: `0526626dfa0fa3d968b3ccc56346b068291f661a3d4379b1f2eb6f7d3bbb63e2`;
- selected database SHA256: `b17ea67a296530ecb51818b04d98f79499a121abca2cc569a3bcd2bbb8494818`;
- original manifest SHA256: `cf5615cd2c540dcd54da2fdefc04712e30332a8dd80479f393530fc3a52451fa`.

The ZIP was freshly downloaded through the read-only artifacts API and its digest
matched the previously retained lifecycle artifact digest. The exact selected
regular members, sizes and hashes were checked. An offline invocation of the real
`hosted.fixtures` staging path using those actual bytes passed
`runtime_guest.approved_source65`, without executing any binary. The download and
offline verification did not launch a guest, server or provider and are not runtime
qualification. The ZIP/database/executable bytes are not checked into this directory;
the hosted route must re-fetch and verify the same artifact before use.

This supersedes the *input choice*, not the raw historical receipts, from the failed
`bc68d79ff` export. That earlier manifest hashed an incomplete WAL-era main file and
must not authenticate a standalone runtime fixture. Fresh migration exports also
contain wall-clock ledger timestamps and cannot satisfy a fixed historical byte pin.
No historical manifest is rewritten, and no freshly generated DB is relabelled as
this retained input.

`local-validation.log` records the repaired source's three passing local lanes.
`fixture-regression.log` records the genuine201 Rust schema/Conversation regression,
not a published-executable test. Those checks do not qualify the full runtime,
exact-origin retry, refusal cases, production data or on-host deployment.
