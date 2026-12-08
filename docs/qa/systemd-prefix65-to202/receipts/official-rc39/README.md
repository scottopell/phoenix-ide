# Official rc39 identity receipts

These are official publication identity observations, not CPU, migration, runtime,
or systemd qualification results. Production remains **NO-GO** pending those
executions and separate host admission.

- Release: `v0.13.2-rc.39`, original Release run `47967451269`, attempt 2.
- Source: `259791e33667eccdebf741d3d3f7ffdf54b77a09`.
- Annotated tag object: `e42fb5dcd2feca19b9baabe398c7aebc0bbba54e`.
- Executable SHA256: `f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`.
- Debug SHA256: `36eb4c3a5ff7cd0d40b74a3db814a69afcbeb9b72ebb50f286ffd4fb76c86da9`.
- Shared GNU ELF BuildID: `ecb0ae9149a1c38f94fd7a0a80bbab5dff4bbe7e`.

`rc39-official-release.json`, `rc39-official-run.json` and
`rc39-official-tag.json` retain GitHub API responses. `SHA256SUMS` is the official
release asset. Executable/debug bytes were downloaded from that exact release,
compared with its checksum asset and metadata, and independently parsed for the
GNU type-3 ELF note recorded in `rc39-official-elf-verification.json`. The large
binary assets are not checked into this tree. `receipt-files.sha256` inventories
the retained identity responses and checksum asset; it is not a signature.

The exact 199-entry source migration registry (versions 1..202 excluding
99/154/157) and its digest are bound by `../../release-binding.json`. Frozen201
receipts remain historical and are not relabelled as published202 results.
