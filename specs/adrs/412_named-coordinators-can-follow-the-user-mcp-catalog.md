# ADR-412: Named Coordinators Can Follow the User MCP Catalog

- **Status:** Accepted
- **Date:** 2026-12-30
- **Affects:** REQ-CEXT-011, REQ-NCO-003

## Context

Some named assistants should see the same user MCP connections as a coding session. Copying tool names or OAuth grant IDs into assistant configuration drifts as connections change. Eagerly sending every schema would make large catalogs compete with conversation context.

## Options considered

- Duplicate the ordinary MCP settings in Coordinator extensions. This creates a second connection and authorization configuration to maintain.
- Import the entire ordinary tool registry. This would also give names local shell, project, and other native privileges.
- Follow only the shared manager's eligible user MCP connections and use existing local tool discovery.

## Decision

Add a default-off, per-name option to follow the live user MCP catalog. Source eligibility excludes working-directory connections and another identity's shared grants. Use normal MCP discovery and dispatch, not the legacy named grant pin, on this path. Existing assistant extension names keep precedence. Load MCP schemas through local search rather than sending the whole catalog with every request.

## Consequences

Enabling the setting also makes future eligible connections available to that identity. The operator can still give the assistant instructions about when to act. This decision does not introduce a confirmation system. Other named Coordinators and Ember keep their existing policies.
