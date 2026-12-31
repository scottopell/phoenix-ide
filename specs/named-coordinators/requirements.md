# Named Coordinators

## User Story

As a Phoenix operator, I want a client I trust as owner to ask a configured Coordinator to use only an explicitly approved MCP tool, then reopen the same conversation after continuation without granting the Coordinator Ember's capabilities.

## Requirements

### REQ-NCO-001: Opt In at Startup and Retain Identity

WHEN Phoenix starts after migration with owner authentication configured
THE SYSTEM SHALL read `/etc/phoenix-ide/coordinators.toml` and the Phoenix user's `$XDG_CONFIG_HOME/phoenix-ide/coordinators.toml` (or `~/.config/phoenix-ide/coordinators.toml` when `XDG_CONFIG_HOME` is unset or empty) once into a startup snapshot, applying [REQ-CEXT-002](../coordinator-extensions/requirements.md) path and file trust checks with a 64 KiB limit per file
AND SHALL parse the files without environment variable expansion, accepting only `version = 1` and an optional `coordinators` table at the top level, with entries of the form `[coordinators.<name>]` that have an explicit `enabled` boolean and, when enabled, nonblank `instructions` of at most 8 KiB
AND SHALL match exact names without case folding (1–64 ASCII characters, starting with a lowercase letter and containing only lowercase letters, digits or hyphens), reserving `ember` for the existing Global Coordinator.

THE SYSTEM SHALL validate the system file as a whole: a missing, untrusted or invalid system file, including one with any invalid entry, SHALL supply no definitions. This SHALL NOT invalidate valid entries in the user file.

WHEN the user file is absent or is trusted, has valid TOML and top-level structure, and omits an exact name
THE SYSTEM SHALL use the system definition for that name, if available.

WHEN the trusted user file has valid TOML and top-level structure and contains an exact valid name
THE SYSTEM SHALL use the entire user entry instead of the system entry, without merging any fields. A disabled entry or an entry with invalid contents SHALL block execution for that name without falling back to its system entry or affecting unrelated names. A reserved or invalid user name SHALL NOT claim any valid name.

WHEN the user file is untrusted or unreadable rather than absent, or its TOML syntax or top-level structure is invalid
THE SYSTEM SHALL block named execution without falling back to the system file.

Diagnostics SHALL NOT include configuration contents. Without owner authentication Phoenix SHALL NOT enable named execution; Ember's existing behavior is unaffected.

For each effective enabled name, Phoenix SHALL atomically establish one unique, immutable name-to-product binding and its initial top-level transcript with a model plan if absent. Concurrent provisioning SHALL retain one binding and root. For a name without an exact model route, if no default route is available, Phoenix SHALL leave existing bindings and history accessible and defer new bindings without blocking startup.

WHEN a name is no longer enabled by the startup snapshot
THE SYSTEM SHALL block new execution and preserve its binding and owner history access. Re-enabling SHALL reuse that identity; there is no rename, reassignment or reload API.

### REQ-NCO-002: Keep Ember the Only Global Coordinator

THE SYSTEM SHALL distinguish Ember from named Coordinators using persisted identity, not a request label or the generic Coordinator runtime role. Both kinds SHALL retain Coordinator product kind and runtime role; only Ember's current transcript SHALL have the singleton `coordinator_head` marker. The marker SHALL continue to identify the authoritative Ember head, not the head of an arbitrary Coordinator product.

THE SYSTEM SHALL bind `ember` to the existing Ember product without changing its ID, chain, Authority, home or pending deliveries, and bind it on normal lazy creation for an instance without Ember. Named provisioning SHALL NOT create Ember early. `/global`, existing Global lookup, history and action defaults, the singleton home and playbook, and scanner, tracking, reminder and watch delivery SHALL remain Ember-only. Named histories SHALL NOT enter automatic Ember context or scanning. Ember MAY inspect named history explicitly with its existing bounded local `read_conversation` and an exact reference. This is separate conversation context and tool authority, not private storage.

### REQ-NCO-003: Run Only the Named Instructions and Approved Tools

WHEN a named transcript runs, including after continuation or restart
THE SYSTEM SHALL resolve its persisted identity and load that identity's enabled startup instructions and [extension policy](../coordinator-extensions/requirements.md) before building or recovering its runtime. Missing, disabled or invalid configuration SHALL block execution through the existing recovery handling, never run with another identity's instructions or fall back to ordinary Work. Resolving the named definition between files SHALL NOT change how extensions are activated or which extension definitions take precedence under REQ-CEXT-003.

THE SYSTEM SHALL provide no WorkScope, Phoenix filesystem or shell tools, Ember Authority or playbook, native tools, embedded or external skills, agent catalog, delegated or ordinary recall, cross-instance tools, SQL, spawn, watches, tracking, Goals, reminders or admin powers. The only exceptions are the bounded native observation tools for the explicitly selected product under [REQ-NOBS-001](../named-observations/requirements.md) and the opt-in predecessor reader below. The exclusion for other powers SHALL apply to discovery, dispatch and side paths such as resource inspection, prompt inspection, recovery and lifecycle actions. Without an explicitly allowed and connected extension under REQ-CEXT-009 or an enabled user-catalog follow mode under REQ-CEXT-011, the named runtime SHALL offer no MCP tools. The follow mode adds only the local catalog search helper and eligible MCP tools; it SHALL NOT add other Phoenix tools. The explicitly selected observation tools may report the configured reader unavailable while it is disconnected.

A named runtime not following the user catalog MAY use MCP tools admitted through an operator-pinned native-user OAuth reference under REQ-CEXT-010's named spelling, subject to REQ-CEXT-009's admission checking; that reference is not a Phoenix native tool and exposes no other tool or path. Ember's reference spelling SHALL NOT grant a named runtime anything, and a named runtime SHALL NOT receive Ember's capabilities through a reference.

WHEN the effective startup entry for an enabled named Coordinator sets `predecessor_history = true`
THE SYSTEM SHALL offer `previous_transcripts` only to that name's active top-level transcript. The tool SHALL list, search and read only persisted earlier transcripts on its own contiguous continuation chain. The host SHALL bind requests and cursors to the executing product and transcript, reject stale heads and unrelated references, and return bounded excerpts with provenance. It SHALL NOT preload history or read the current transcript's messages, opening, or pending steering. Without the setting, the tool SHALL be absent and uncallable for that name. The setting SHALL NOT alter MCP catalog access or ordinary predecessor reads.

### REQ-NCO-004: Continue Without Moving the Product or Its Evidence

THE SYSTEM SHALL derive each named product's head from its own unique top-level continuation leaf and fail closed if that head is invalid. It SHALL reuse shared continuation reservation, opening and durable dispatch-intent handling without attaching a WorkScope or changing the product binding. A successor MAY exist before it is writable. Steering carried from the predecessor SHALL remain queued until the reserved opening materializes, including during restart and cancellation. The reserved opening SHALL accept only generated predecessor context through the internal intent, not an owner-authored chat or handoff. The head change SHALL reserve both the unqualified opening message ID (without a colon) and its transcript-qualified ID in the same transaction. No competing steering input or other named input SHALL consume either reserved ID. A user-selected named handoff SHALL exactly match a retained generated predecessor summary, without an interactive rewrite or shortening step. An opening carries working context, not a promise that all old messages fit the model window. The persisted original messages remain the evidence.

### REQ-NCO-005: Pin an Exact Model and Access Plan

WHEN an enabled named Coordinator specifies `model_route = { model = "…", access_plan = "…" }` in its trusted startup entry
THE SYSTEM SHALL use that exact registered model ID and access plan when creating its first transcript. It SHALL defer creation if the pair is not registered without blocking other names. Provisioning SHALL NOT wait for a remote model listing or imply that the head can execute yet. It SHALL NOT rewrite an existing transcript's selection. Continuation SHALL retain the saved model and plan.

WHILE an exact route is configured
THE SYSTEM SHALL refuse fresh chat and outbound execution on a route that is unadvertised, missing, or different from the saved model and plan. If the access plan has a listing source, a successful, non-stale listing must match the exact route; pending, failed, stale or unrecognized results SHALL NOT qualify. The existing listing refresh SHALL remain asynchronous. Immediately before invoking the provider for input counting or a model response, including a continuation summary, Phoenix SHALL recheck that the selected exact service is still advertised. It SHALL refuse a change rather than substituting a model, alias or plan. The owner SHALL retain history and exact already-accepted chat replay; lookup and history SHALL report no writable transcript when the saved head cannot use the pin. The combined model upgrade endpoint SHALL NOT modify a pinned named product. Names without a pin and Ember SHALL keep their existing behavior.

WHILE a configured listing is still awaiting its first result after startup
THE SYSTEM SHALL refuse new owner inputs for the exact pin. It SHALL allow already-accepted, still-owed work (including a reserved opening whose input was accepted) to wait up to 15 seconds inside its cancellable request task, without waiting in global startup or sending input for token counting. It SHALL proceed only on confirmation of the same exact service. Stop, process shutdown, and an existing shorter retry deadline SHALL still apply. A timeout or mismatch SHALL not send work or replay a previously interrupted request; the normal turn receipt and error handling SHALL remain in force.

WHEN Phoenix restarts again after materializing an exact-route accepted input while its request was waiting for initial catalog confirmation
THE SYSTEM SHALL apply the existing interrupted materialized-request settlement. Where the turn has no separate durable recovery owner, it SHALL preserve the input and receipt, report a recoverable interruption on the transcript, and SHALL NOT replay the request. This includes an already-materialized continuation opening without a separate recovery owner.

## Scope

Existing operator-level [local SQL](../global-recall/requirements.md) and [enrolled peer SQL](../remote-query-database/requirements.md) SHALL remain available to the same callers under their existing restrictions. Where those tools can read application rows, named history is readable too, including after disablement. This does not grant SQL to the named runtime or expose named history through typed peer reads. It does not redact copies of information an authorized reader saved elsewhere.

This is owner chat and a model-tool boundary, not a delegated credential, a federation protocol or host-OS isolation from the operator or same-user programs. An allowed MCP server owns its own actions and data. Phoenix stores the conversation, not a schedule or proposal record. No new UI, proposal protocol, live revocation, automatic replay of MCP effects, or cross-version compatibility guarantee is included.
