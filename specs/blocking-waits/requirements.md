# Blocking Waits — Requirements

## User need

Several conversation states stop work until something happens: a plan awaits review, a question awaits an answer, a credential awaits recovery, context awaits continuation. A Coordinator supervising conversations needs each such state to have a known way out and a known reason. Where the Coordinator can legitimately act, it needs a native tool, locally and on saved peers. Where only the user or the runtime can act, it needs to be able to see that, so it does not wait on something nobody will do.

## REQ-BW-001 — Every state is classified

THE SYSTEM SHALL classify every persisted conversation state by who can move it out and through which transition: the runtime, the Coordinator with a named native tool, the user alone, something outside Phoenix, or no one
AND SHALL fail the build when a state is added without a classification
AND SHALL verify that every tool a classification names is registered for the current Coordinator.

## REQ-BW-002 — Coordinator actions are typed and guarded

WHEN the Coordinator may move a waiting conversation
THE SYSTEM SHALL provide a typed tool that names the exact stable owner, current transcript and the occurrence or request identity it observed
AND SHALL refuse stale identities without effect
AND SHALL make an exact retry return the original result
AND SHALL provide no generic transition, forced state change, Stop, pause release or approval bypass.

## REQ-BW-003 — Human-only decisions are never impersonated

THE SYSTEM SHALL keep Stop, dismissal of a question, and unrecoverable-error repair with the user
AND SHALL record any decision a Coordinator makes with the Coordinator's origin, never the user's.

## REQ-BW-004 — Saved peers: explicit capability, no fallback

WHEN a Coordinator selects a saved peer for a waiting-state action
THE SYSTEM SHALL send it only to that peer
AND SHALL report a peer that predates the action as lacking the capability, naming it
AND SHALL NOT run the action locally or on another peer.

## REQ-BW-005 — Automatic and external exits are visible

WHEN a state leaves only by runtime action or an outside change
THE SYSTEM SHALL let the Coordinator see the state and what it waits for, and SHALL NOT offer a button that forces the exit.
