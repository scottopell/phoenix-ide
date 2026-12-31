# Conversation Retrieval — Executive Summary

## Requirements Summary

Conversation Retrieval is a single, scope-filtered retrieval primitive
over the content of every conversation Phoenix has recorded. Given a typed retrieval request containing a natural-language query, a **scope** — a set of conversation ids, or "everything" — and a result policy, it returns the most relevant message chunks with their provenance (which conversation, which message, when, what role). The primitive has exactly one index over all messages. Chain Q&A passes the chain's member ids and requests ordinary message hits; application-wide consumers pass the global scope. The command palette additionally requests user-visible top-level rows, final-token prefix matching, and the best hit per conversation. All read from the same index through the same call.

The first consumer is a read-only **agentic** Q&A loop (chains'
REQ-CHN-009): the primitive is exposed to that agent as a search tool,
alongside a scope-bound read-content tool, so the agent can search,
read full conversations, and iterate within its scope. The scope is
bound by the host, so the same agent becomes chain Q&A or global Q&A
purely by which boundary it is handed — and cannot escape it. Global search
also offers an opt-in exclusion of the exact executing transcript, resolved
from tool context rather than a model-supplied ID.

This primitive exists so that recall over conversation content scales
with the **specificity of the question**, not with the size of the
corpus, and so that every recall surface in Phoenix is built on one
substrate rather than each re-deriving its own context-assembly
strategy.

## Startup availability correction — local qualification

The candidate replaces deferred read-to-write orphan pruning with read-only
keyset discovery and at most 128 revalidated candidates per `BEGIN IMMEDIATE`
transaction. It does not reserve the writer for the full scan. Physical FTS
rows and locators remain atomic within each page.

Startup status distinguishes pending, running, ready, and failed. An owned
attempt guard records interruption on cancellation or panic; no retry is added.
`GET /api/deployment/retrieval` exposes this status under normal authentication
without database work, raw errors, or content. Global and palette search retain
readiness gating and distinguish terminal failure from warming.

Local qualification at `034fece8d` executed 48 DB tests (47 retrieval-module
tests plus the message-hiding retrieval regression) and three API/share tests,
all passing with no ignored tests. This includes the WAL snapshot race,
revalidation, rollback, cancellation/panic, nested database-code retention,
orchestration-owned readiness, and authenticated status/search behavior.
The harness expected 47 DB tests and recorded a false count assertion; the
original receipt remains unchanged. A separate retained-output validator
verified all 51 individual test names/results and the 48+3 summaries; an
independent evidence review accepted this focused qualification.

Hosted review corrections to benchmark setup and behavioral specifications
require their own final-head checks. Hosted CI and review are tracked on
PR #896; earlier local passes are not final-head or production-recovery proof.

## Benchmark fixture interpreter qualification

Exact-source full devpy qualification at `61a4791e19ec` exposed the snapshot-help fixture launching a literal `python` executable that was absent from the managed runtime's PATH. The fixture now launches `sys.executable`, preserving the admitted interpreter and the existing assertion that snapshot has no custom-output option. No benchmark or retrieval behavior changes. Focused fixture/module and full-lane successor qualification remain pending; earlier benchmark evidence does not qualify this correction.

## Technical Summary

The index stores searchable text in an SQLite FTS5 virtual table,
extracted from the typed `MessageContent` of each message (not raw
JSON). An ordinary indexed `message_fts_rows` table is the sole owner of
chunk provenance and content fingerprints and maps them to FTS rowids;
scope filtering and maintenance use its B-tree indexes while ranking and
snippets use FTS text. Both tables form a single **derived cache** over
the `messages` table (the source of truth): some writes update the index
atomically with message persistence, while post-commit upserts read the
source hidden state under their own write transaction. An idempotent
startup backfill reconciles missing or changed index rows, and the index
can be rebuilt from `messages`. Until repair, stale indexed text can
produce a hidden-message search hit: ranked search deliberately trusts
the index instead of checking source `display_data` for every candidate.
Their schema and backfills are introduced through migrations.

Retrieval is exposed behind a `MessageRetriever` trait. The first
backend is FTS5/BM25 (lexical), chosen because the bundled SQLite ships
FTS5 with bounded query-side Porter suffix handling — no embedding provider and no
network on the query path. The trait is the seam: a vector backend (embeddings +
similarity) or a hybrid backend (rank-fused lexical + vector) drops in
behind it without changing any caller. The typed request selects scope, visibility, result grouping, and lexical match mode. General Coordinator recall uses `GlobalExcludingCoordinators`, which checks the persisted role in the search query instead of capturing transcript IDs in advance. Scope and top-level-conversation eligibility are applied as query predicates; hidden messages are represented by empty indexed text. Best-per-conversation grouping is applied in SQL before the final limit, so the requested bound is honored after indexed eligibility and grouping rules.

Chain Q&A consumes this primitive as a **read-only agent loop**, not a
one-shot bundle: the agent is given a search tool (this primitive, scoped
to the chain) and a scope-bound full-content read tool, plus a
lightweight chain skeleton for orientation, and it iterates —
search, read promising members in full, search again — until it can
answer, then streams the answer. A first-pass retrieval miss is therefore
recoverable, and the agent can inspect any member's full content on
demand. Because every search and read runs against the live index and
live messages, answers reflect the chain's current state by
construction.

## Status Summary

The FTS5/BM25 backend and existing consumers provide the retrieval substrate.
Ordinary parents receive the separately host-bound predecessor capability from
ADR-051, including restricted planning parents.

| Requirement | Status | Notes |
|---|---|---|
| **REQ-RET-001:** Scope-Filtered Retrieval Primitive | ✅ Complete | `Fts5Retriever::retrieve` over typed `RetrievalRequest` policy |
| **REQ-RET-002:** One Index Over All Conversation Messages | ✅ Complete | Single `message_fts` table over all messages |
| **REQ-RET-003:** Index Is a Rebuildable Derived Cache | ✅ Complete | Migration-introduced FTS5 table and indexed row locator + idempotent `Fts5Retriever::reconcile` backfill |
| **REQ-RET-004:** Text Extracted From Typed Message Content | ✅ Complete | Shared `ContentBlock::render_text` extraction, also used by the chain-qa read path |
| **REQ-RET-005:** Retrieval Backend Is Swappable | ✅ Complete | FTS5/BM25 behind the `MessageRetriever` trait; vector/hybrid drop in behind it |
| **REQ-RET-006:** Results Carry Provenance | ✅ Complete | `RetrievedChunk` carries conversation/message/type/timestamp |
| **REQ-RET-007:** Scope Is Applied In-Query, Not Post-Hoc | ✅ Complete | Scope is a query predicate so `top_k` is honored after scoping |
| **REQ-RET-008:** Scope Is Host-Bound When Retrieval Is a Tool | Implemented; focused local tests passed | Global search optionally omits the exact transcript from trusted tool context before ranking. DB and tool tests cover crowded self-hits, omitted/false, siblings and predecessors, and the live Coordinator exclusion; no end-to-end runtime/provider journey was run. |
| **REQ-RET-009:** Continuing Agents Can Discover and Inspect Predecessor Transcripts | ✅ Complete | `PreviousTranscriptsBinding`, `GlobalReadService::previous_transcripts`, and `ToolRegistryExecutor` lifecycle coverage |

## Predecessor Recall Delivery

`previous_transcripts` gives each ordinary parent a closed, nested-request
list/search/read surface with operation-specific fields and corrective errors, bound to its persisted ProductConversation identity and executing
transcript. Each operation revalidates the strict predecessor prefix from the
ordinary aggregate. Search applies that prefix before ranking; listing and
bounded source reads remain usable independently of index readiness.

Ordinary planning and write-capable parents also get host-authored orientation
from the immediate predecessor. Their binding survives runtime reconstruction
and Explore-to-Work registry upgrades.

A named Coordinator can opt into `previous_transcripts`. Each call verifies that
its binding is still the current head and reads only the validated predecessor
chain of that named Coordinator. Ember and sub-agents do not get this tool.
Tests cover topology exclusion, forged and stale bindings, message provenance,
scope- and target-bound cursors, and response size limits.

## Scope

The implemented scope is REQ-RET-001 through REQ-RET-009 with the
FTS5/BM25 backend, chain Q&A, and predecessor recall for ordinary parents and
opted-in named Coordinators. REQ-RET-008 makes host-bound tool scope structural.
Application-wide Q&A uses `Global`; predecessor recall uses only the validated
predecessor prefix.

## Out of Scope (Tracked for Future)

- **Vector / hybrid retrieval backend.** The `MessageRetriever` seam
  exists for it; the MVP does not implement it. Trigger to pivot:
  lexical recall proves insufficient for paraphrase-heavy questions, or
  a product decision to add semantic ambient memory. A vector backend
  additionally requires an embedding provider (the Anthropic provider
  offers none) and a chunk-splitting strategy for long messages.
- **Re-ranking or query rewriting inside the primitive.** One `retrieve`
  call is one ranked lookup; the consuming agent supplies iteration by
  calling it repeatedly (REQ-RET-008).
- **Indexing of non-message artifacts** (task files, PR feedback, diffs).
  The index covers conversation messages only.
- **Per-user or cross-database federation.** One database, one index.
