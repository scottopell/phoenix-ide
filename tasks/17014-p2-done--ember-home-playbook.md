# Make Ember’s home playbook discoverable on demand

The Coordinator’s existing home metadata advertises the optional `<Coordinator home>/AGENTS.md`, including after continuation. The breadcrumb tells Ember to read the file explicitly with Bash targeting the home `work_scope_id` when relevant. It does not check for the file, load file bytes, grant authority, or appear in worker metadata. An explicit read remains untrusted tool output and may be retained in the transcript.

Automatic ingestion is excluded, not implemented. The earlier request-prefix prototype was withdrawn: the provider would receive the bytes as user text, and not all routes can confirm that the augmented request still fits. No request role, capacity accounting, tool admission, or saved Authority changes are needed for on-demand discovery.

The home-context fixture asserts the pointer, explicit read, no automatic loading, and authority warning, and checks that unavailable home metadata omits the pointer. The extracted renderer passed a standalone Rust fixture test; the full Phoenix fixture and live continuation were not run. No live home file, installation, restart, or deployment was involved.
