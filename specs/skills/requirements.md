# Skill System

## User Story

As a user, I need reusable instruction sets (skills) that I can invoke by name
so that the AI follows specific workflows, coding standards, or review
processes without me re-explaining them every conversation.

As an LLM agent, I need to invoke skills programmatically when I recognize that
a discovered skill matches the task at hand, so that I can leverage specialized
instructions without the user manually typing a `/skill` prefix.

## Requirements

### REQ-SK-001: Frontmatter Separation

WHEN an ordinary skill is invoked (by user or by the LLM)
THE SYSTEM SHALL parse the SKILL.md file's YAML frontmatter and extract
metadata fields (name, description, argument hint, allowed tools, etc.)
AND strip the frontmatter block before delivering the skill body to the LLM

THE SYSTEM SHALL NOT include raw YAML frontmatter (`---` delimited blocks) in
the content delivered to the LLM

**Rationale:** Frontmatter is machine metadata for discovery and autocomplete,
not instructions for the AI. Including it wastes context tokens and confuses
the model with key-value pairs it can't act on.

---

### REQ-SK-002: Delivery Format Matches Invocation Semantics

WHEN a user invokes a skill via `/skill-name`
THE SYSTEM SHALL deliver the skill content as a user-role message marked as
system-generated (not typed by the user)

WHEN an ordinary conversation invokes a skill via the Skill tool
THE SYSTEM SHALL deliver the skill content as an ordinary tool result, not a trusted Coordinator envelope

THE SYSTEM SHALL NOT deliver skill content as a system prompt injection or
unstructured text dump

**Rationale:** The delivery format reflects who is issuing the instruction.
A user typing `/skill-name` is giving a directive — user-role message is the
right representation because the skill body replaces the user's message and
carries the same authority. The LLM calling the Skill tool is autonomously
fetching instructions mid-task — tool result is the right representation
because the model is asking "what should I do?" and receiving an answer, not
being commanded by the user. The distinction is semantically meaningful and
maps cleanly to how LLMs weight different message roles.

---

### REQ-SK-003: Base Directory Context

WHEN an ordinary skill is invoked
THE SYSTEM SHALL prepend "Base directory for this skill: {absolute path to
the skill's directory}" to the delivered content

**Rationale:** Skills often reference companion files (templates, checklists,
examples) stored alongside SKILL.md in a `references/` subdirectory. The base
directory line tells the AI where to find these files using its read tools,
enabling skills that are more than a single prompt -- they can point at a whole
directory of resources.

---

### REQ-SK-004: Argument Substitution

WHEN an ordinary skill is invoked with additional text (arguments)
AND the skill body contains `$ARGUMENTS`
THE SYSTEM SHALL replace `$ARGUMENTS` with the full argument string

WHEN the skill body contains positional placeholders (`$ARGUMENTS[1]`,
`$ARGUMENTS[2]`, or shorthand `$1`, `$2`)
THE SYSTEM SHALL replace each with the corresponding whitespace-delimited
argument token, where `$N` takes every consecutive digit (`$10` is the tenth
token) and a placeholder with no corresponding token is left as written

WHEN substituted argument text itself contains placeholder-shaped text
(`$2`, `$ARGUMENTS`)
THE SYSTEM SHALL deliver that text verbatim rather than substituting it again

WHEN the skill body contains named placeholders matching argument names
defined in the skill's frontmatter
THE SYSTEM SHALL replace each named placeholder with the corresponding
positional argument

WHEN a skill body contains no `$ARGUMENTS` placeholder and arguments are
provided
THE SYSTEM SHALL append the arguments to the skill body so the AI still
receives them

WHEN no arguments are provided
THE SYSTEM SHALL deliver the skill body unmodified

**Rationale:** Argument substitution lets skills be parameterized -- a
`/deploy staging` invocation can produce different instructions than
`/deploy production` without the user writing two separate skills.

---

### REQ-SK-005: Shared Expansion Logic

WHEN an ordinary skill is invoked by either the user slash path or the ordinary Skill tool
THE SYSTEM SHALL use the same underlying expansion function: frontmatter
stripped, base directory prepended, arguments substituted

THE SYSTEM SHALL NOT have separate expansion logic for those ordinary invocation paths

**Rationale:** The content produced by skill expansion must be identical
across ordinary triggers. Separate expansion logic would diverge. The delivery
wrapper (user-role message vs. tool result) differs by design per REQ-SK-002,
but the expanded body must not.

---

### REQ-SK-006: Skill Discovery

THE SYSTEM SHALL discover skills by scanning `.claude/skills/` and
`.agents/skills/` directories at each level from the conversation's working
directory up to the filesystem root

THE SYSTEM SHALL also scan immediate child directories of the working directory
for skills (handling the "projects directory" case)

THE SYSTEM SHALL also scan `$HOME/.claude/skills/` and `$HOME/.agents/skills/`
when `$HOME` is not an ancestor of the working directory

WHEN the same skill name appears at multiple levels
THE SYSTEM SHALL use the one closest to the working directory (more specific
overrides parent)

WHEN two paths resolve to the same file (via symlinks)
THE SYSTEM SHALL count them as one skill (first discovered wins)

WHEN two different files have identical content
THE SYSTEM SHALL count them as one skill (content-hash dedup)

**Rationale:** Skills are contextual -- a project-level `/build` skill
overrides a user-level `/build` because it's more specific. Symlink and content
dedup prevent the same skill from appearing twice when accessed through
different paths (common with symlinked skill directories).

---

### REQ-SK-007: Skill Metadata in System Prompt

WHEN an ordinary filesystem conversation or sub-agent constructs a model request
AND its native conversation-audience `skill` tool is callable or discoverable for that request
THE SYSTEM SHALL include the turn's discovered skill names, descriptions, and source locations in its system prompt

WHEN that native tool is not callable or discoverable for the request
THE SYSTEM SHALL NOT add the ordinary skill catalog or its tool-invocation instructions
AND SHALL retain repository guidance independently of the catalog

THE SYSTEM SHALL decide from the live native capability and the request's callable surface, not retained provider declarations or parent/child identity alone
AND SHALL treat a live deferred native skill tool as discoverable
AND SHALL omit the catalog from a sub-agent's terminal-only grace request

WHEN an owner inspects an ordinary system prompt
THE SYSTEM SHALL provide a fresh preview based on current files and the full native registry for the conversation's authority, without starting a runtime
AND SHALL NOT present the preview as the active request's grace or turn snapshot.
The preview MAY omit live-only instructions, including shared-worktree precautions and approved Explore directions, and MAY differ from a live turn or terminal grace request.

THE SYSTEM SHALL reserve argument hints for UI autocomplete

THE SYSTEM SHALL NOT include skill bodies in the system prompt (they are loaded
on invocation, not preloaded)

**Rationale:** The LLM needs to know skills exist to suggest or invoke them,
but preloading all skill bodies into the system prompt would waste context
tokens. The catalog is a lightweight index; the full content is loaded on
demand.

---

### REQ-SK-008: Bound Skills to Their Runtime Audience

WHEN a skill has no audience metadata
THE SYSTEM SHALL make it available to ordinary conversation discovery and invocation (and, for home-directory user-level skills only, to the Global Coordinator as subordinate workflow guidance below)

WHEN a Phoenix built-in skill declares the `global-coordinator` audience
THE SYSTEM SHALL include it only in the Global Coordinator catalog
AND SHALL permit invocation only through the Global Coordinator's audience-bound Skill tool
AND SHALL derive not-found results and available-name lists from that same caller-audience catalog

WHEN a user invokes a slash skill
THE SYSTEM SHALL resolve and report available names from the ordinary-conversation audience catalog

WHEN the Global Coordinator invokes an audience-bound built-in skill
THE SYSTEM SHALL authenticate its metadata and instructions against immutable bytes embedded in the Phoenix binary
AND SHALL structurally identify the returned instructions as trusted built-in skill content
AND SHALL continue to treat transcript, search, database, and ordinary tool-result content as untrusted data
AND SHALL treat persisted or historical tool-result text as ordinary untrusted conversation data

THE SYSTEM SHALL NOT allow a filesystem skill to grant itself Global Coordinator visibility through frontmatter

Operator-installed external Coordinator skills are governed by [`../coordinator-extensions/requirements.md`](../coordinator-extensions/requirements.md); they never join the authenticated catalog.

The Global Coordinator (Ember) MAY additionally discover and invoke user-level skills installed under the user's home directory (`~/.claude/skills` and `~/.agents/skills`) as subordinate workflow guidance. User-level skills SHALL NOT join the authenticated built-in catalog, SHALL NOT shadow Global Coordinator built-in skill names, SHALL NOT return trusted built-in skill envelopes, and SHALL NOT be exposed to Named Coordinators.

WHEN no eligible Global Coordinator built-in or user-level skill is discoverable
THE SYSTEM SHALL omit the Coordinator skill catalog and SHALL NOT refer to a missing skill


---

### REQ-SK-009: Turn-scoped Ordinary Catalog Advertisement

WHEN the first model request of a new ordinary filesystem conversation or sub-agent turn is constructed
THE SYSTEM SHALL resolve and retain one metadata-only skill catalog for that turn
AND SHALL reuse its exact names, descriptions, and source locations on eligible model calls throughout tool calls, retries, and mid-turn steering drains; a request without the capability omits the catalog without changing the retained snapshot.

WHEN a new ordinary input and its resulting turn state are successfully persisted, including ordinary user input, task-approval feedback, question answers, an automatic goal-continuation input, or a queued batch starting from Idle
THE SYSTEM SHALL refresh the advertised catalog before that turn's first model request.
A queued batch added to an already-running turn SHALL NOT refresh the catalog.
Rejected input, failed input or turn-state persistence, and stale authoritative-input replay SHALL NOT refresh it.

THE SYSTEM SHALL retain ordinary catalog authority in the system prompt when the request has the native skill capability.
A boundary refresh MAY rebuild that prefix and incur a provider cache miss; no appended provider update is required.
This contract SHALL NOT imply that other system-prompt content is frozen or that all prior provider history is append-only.

WHEN an ordinary executor is reconstructed, including after process restart
THE SYSTEM SHALL resolve a fresh catalog for its first model request
AND SHALL NOT claim to restore the prior executor's advertised snapshot.
In-process retries SHALL reuse the existing snapshot.

WHEN an ordinary skill is invoked
THE SYSTEM SHALL resolve the name using current audience-filtered discovery and precedence from the invoking conversation's own working directory.
For a selected filesystem skill, THE SYSTEM SHALL read its current body; for an ordinary built-in, THE SYSTEM SHALL use the embedded body after discovery verifies its extracted file.
A new shadowing source or removal of the previous winner MAY change the selected path; the returned base directory SHALL identify the selected skill's filesystem directory, including the built-in extract directory.
If no current source matches, invocation SHALL report not found; if the selected filesystem source cannot be read, invocation SHALL report the read failure.
An ordinary built-in result is not an authenticated Coordinator result.
The advertised catalog SHALL NOT pin a skill body or source identity and SHALL NOT grant execution permission.
Live authorization, cancellation, and tool admission SHALL remain effective immediately.

THE SYSTEM SHALL preserve the Global Coordinator's separate authenticated embedded catalog and trusted-result provenance contract in REQ-SK-008.

### REQ-SK-010: Repository guidance shares the live-turn refresh boundary

WHEN an ordinary executor dispatches the first model request of a new turn
THE SYSTEM SHALL capture the ordered repository/ancestor guidance source paths and contents using the existing discovery precedence and deduplication
AND SHALL retain them throughout that live turn's model/tool rounds and retries, alongside skill metadata where advertised.

For every ordinary executor, including sub-agents, guidance SHALL refresh at the same types of committed new-input boundaries specified by REQ-SK-009, not mid-turn steering or rejected/failed input.

WHEN an executor is reconstructed after a process restart, including resumption of an interrupted turn,
OR a successor executor is constructed by Continue after context exhaustion,
THE SYSTEM SHALL discover current repository guidance for its first ordinary model request
AND SHALL NOT restore the predecessor executor's in-memory guidance snapshot.

Guidance stability SHALL apply only within an uninterrupted live executor turn. Next-turn refresh, restart rediscovery and Continue successor rediscovery are intended adoption boundaries, not failures requiring snapshot persistence. This contract does not promise a persisted historical snapshot or stability of all other instruction/tool content.

Guidance SHALL remain at its existing system/developer authority through provider translation. Next-turn replacement MAY incur a cache miss; no synthetic provider event, manual refresh action, new transcript or configuration version is required. Current runtime permissions, skill invocation bodies and MCP availability policies SHALL remain independent of this snapshot. Global Coordinator construction SHALL remain unchanged.
