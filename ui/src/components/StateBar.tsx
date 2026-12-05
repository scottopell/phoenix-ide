import {
  useState,
  useMemo,
  useRef,
  useEffect,
  useLayoutEffect,
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
  type ReactNode,
} from "react";
import { Link } from "react-router-dom";
import { useLastSseEventAtRef } from "../conversation/useConversationAtom";
import { FolderTree, TerminalSquare } from "lucide-react";
import type { TerminalPanelStatus } from "./TerminalPanel";
import {
  canChangeModelInState,
  isTerminalConversationState,
  type Conversation,
  type ConversationState,
  type EffortCapabilities,
  type ModelEffort,
  type ModelInfo,
  type ServiceTier,
} from "../api";
import type { ConversationPrStatusHandle } from "../hooks/useConversationPrStatus";
import type { ConnectionState } from "../hooks";
import { useIsCompactLayout } from "../hooks";
import { getCompactStateDescription, getStateDescription, isAgentWorking } from "../utils";
import {
  getConversationIdentity,
} from '../utils/conversationIdentity';
import { ContextIndicator, ContextReadout } from "./ContextIndicator";
import { useConversationReminders } from "../reminders/useConversationReminders";
import {
  ReminderAnnouncement,
  ReminderDrawerSection,
  ReminderWakeGlyph,
  ReminderWakeStatus,
} from "../reminders/ReminderWake";
import { SelectionDialog } from "./SelectionDialog";
import "./StateBar.css";
import { defaultAccessPlan, hasPlanChoice, modelPlanNames, resolvePlanRoute, upgradeAccessPlan } from "../accessPlans";
import { derivePrRailAvailability } from './prRailAvailability';
import { unavailablePrHint } from "./prBadge";
import {
  ActivePrSelector,
  StateBarMonitoredBadge,
  StateBarPrBadge,
  handleChoiceGroupKeyDown,
} from "./StateBarPrControls";

const CheckIcon = () => (
  <svg
    width="12"
    height="12"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="3"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <polyline points="20 6 9 17 4 12" />
  </svg>
);

/**
 * Continuation can only be triggered from the idle phase. The trigger is
 * bundled with the `idle` discriminant so a non-idle phase structurally
 * cannot carry one — there is exactly one source of truth (the phase the
 * caller derived this from), eliminating the old two-prop race where
 * `onTriggerContinuation` and a separate `convState.type === 'idle'` read
 * could disagree (task 04001). Consumers narrow on `.phase`; TypeScript
 * forbids reaching `.onTrigger` without it, so no ad-hoc guard is needed.
 *
 * `unavailable` covers every non-idle phase (working, terminal, error,
 * awaiting-approval, …) — the only relevant fact is that continuation
 * cannot be triggered, not that the agent is "busy".
 */
export type ContinuationState =
  | { phase: "idle"; onTrigger: () => void }
  | { phase: "unavailable" };

export interface StateBarConversationExtension {
  summary: ReactNode;
  details: ReactNode;
  /** Identifies what needs attention. Details opens for each new value, even after the user closed it. */
  attention?: string | null;
}

interface StateBarProps {
  displayName?: string;
  conversation: Conversation | null;
  convState: ConversationState;
  connectionState: ConnectionState;
  connectionAttempt: number;
  nextRetryIn: number | null;
  contextWindowUsed: number;
  /** Model's maximum context window in tokens */
  modelContextWindow: number;
  /** Available models from the API (used to populate the model picker) */
  availableModels?: ModelInfo[];
  onRetryNow?: () => void;
  /** Continuation trigger, structurally bound to the idle phase. Absent or
   *  `{ phase: 'unavailable' }` means the trigger is unavailable. */
  continuation?: ContinuationState;
  /** Callback invoked when the user confirms model, effort, and Codex service tier together. */
  onUpgradeModel?: (
    newModelId: string,
    effort?: ModelEffort | null,
    serviceTier?: ServiceTier,
    accessPlan?: string,
  ) => void | Promise<void>;
  /** `Date.now()` timestamp when the current tool_executing phase began.
   *  Used to render a live elapsed-time counter ("running bash ... 4s").
   *  `null` or `undefined` when not in tool_executing.
   *  @deprecated Stage A: superseded by `phaseStateUpdatedAt` (server-
   *  authoritative; covers every working phase). Retained while the
   *  tool widget header continues to read it; the StateBar's elapsed
   *  counter now derives from `phaseStateUpdatedAt`. */
  toolExecutingStartedAt?: number | null;
  /** Server clock (unix ms) at which the conversation entered its
   *  current phase. Sourced from `Conversation.state_updated_at` and
   *  bumped on every `StateChange` SSE event. Used by the StateBar's
   *  elapsed counter for every working phase (REQ-WPV-001). `null`
   *  before the first Init/StateChange lands. */
  phaseStateUpdatedAt?: number | null;
  /** Ref to the client-clock (unix ms) of the most recent SSE event
   *  observed on this connection (including the typed `ping` keep-alive).
   *  Fed into the heartbeat watchdog: when the connection is `connected`
   *  AND the conversation is in a working phase AND
   *  `now() - current > 35000`, the StateBar surfaces a "no signal from
   *  server for Ns" degraded indicator (REQ-WPV-004).
   *
   *  Passed as a REF, not a value: the heartbeat bumps on every token and
   *  every `ping`, but the watchdog only samples it on its 1s interval.
   *  Reading from a ref keeps the bump out of the render path so the
   *  StateBar subtree does not re-render per event (the indicator clears
   *  on the next tick after signal resumes — within the watchdog's own 1s
   *  granularity). `<ConnectedStateBar>` supplies it via
   *  `useLastSseEventAtRef`; tests inject a plain `{ current }`. */
  lastSseEventAtRef?: { readonly current: number };
  /** Request id of the LLM request whose first byte has been observed
   *  on this turn, or `null` before the first `LlmFirstByte` event.
   *  When non-null AND the phase is `llm_requesting`, the StateBar
   *  switches from `awaiting LLM response Ns` (with counter) to `streaming` (no
   *  counter) per REQ-WPV-007 — the stream itself is the visible
   *  progress signal so an additional counter is redundant. */
  firstByteRequestId?: string | null;
  /** Per-turn retry context populated by the `sse_llm_attempt` reducer.
   *  When non-null AND the conversation is in a working phase, the
   *  StateBar appends "(retry K/N <reason>)" after the base reason and
   *  the elapsed counter — REQ-WPV-003 / REQ-LRV-001. Cleared on
   *  `agent_done` and on terminal `error`. */
  turnRetryContext?: {
    attempt: number;
    maxAttempts: number;
    reasonText: string;
  } | null;
  /** Mobile/tablet-only: opens the file browser overlay. When omitted (e.g. on
   *  desktop where `FileExplorerPanel` provides the same affordance), the
   *  button is not rendered. The explicit `| undefined` is required under
   *  `exactOptionalPropertyTypes: true`: ConversationPage's call site
   *  assigns `undefined` from a ternary, which the strict mode rejects
   *  without this annotation. */
  onOpenFiles?: (() => void) | undefined;
  /** Mobile/tablet-only terminal launcher rendered in expanded details. */
  terminalLauncher?: {
    status: TerminalPanelStatus;
    onOpen: () => void;
    buttonRef: RefObject<HTMLButtonElement>;
  } | undefined;
  conversationExtension?: StateBarConversationExtension | undefined;
  workActionsAvailable?: boolean;
  prStatusHandle?: ConversationPrStatusHandle;
  /** Top-level conversation whose reminders drive the next-wake item.
   *  Omitted for sub-conversations, which own no reminders. */
  reminders?: { conversationId: string; readOnly: boolean } | undefined;
}

/** Format a context window size in tokens for compact display (e.g. 200k, 1M). */
function formatContextWindow(n: number): string {
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (n >= 1000) {
    return `${Math.round(n / 1000)}k`;
  }
  return n.toString();
}

const EFFORT_LABELS: Record<ModelEffort, string> = {
  none: 'None',
  minimal: 'Minimal',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'X-High',
  max: 'Max',
};

function effortLabel(effort: ModelEffort): string {
  return EFFORT_LABELS[effort];
}

function effortTriggerLabel(effort: ModelEffort | null | undefined, capabilities: EffortCapabilities | undefined): string {
  if (!effort) {
    if (capabilities?.support === 'supported') {
      const nativeDefault = capabilities.native_default;
      if (nativeDefault && typeof nativeDefault === 'object' && 'known' in nativeDefault) {
        return `Effort: default (${effortLabel(nativeDefault.known)})`;
      }
    }
    return 'Effort: default';
  }
  return `Effort: ${effortLabel(effort)}`;
}

function effortCompatible(capabilities: EffortCapabilities | undefined, effort: ModelEffort | null | undefined): boolean {
  if (!effort) return true;
  return capabilities?.support === 'supported' && capabilities.levels.includes(effort);
}

function resolveAvailableModel(models: ModelInfo[], selectedId: string): ModelInfo | undefined {
  return models.find((model) => model.id === selectedId)
    ?? models.find((model) => model.recommended)
    ?? models[0];
}

interface PendingModelSelection {
  catalog: ModelInfo[];
  model: ModelInfo;
  effort: ModelEffort | null;
  serviceTier: ServiceTier;
  accessPlan: string | null;
}

interface ModelSelectionBaseline {
  model: string;
  effort: ModelEffort | null;
  serviceTier: ServiceTier;
  accessPlan: string | null;
}

/**
 * Plan to preselect for `model`: the conversation's pinned plan when staying on
 * its model (even if a listing no longer advertises it), else the routing default.
 */
function initialPlanFor(model: ModelInfo | undefined, preferredPlan: string | null): string | null {
  return preferredPlan ?? defaultAccessPlan(model);
}

/**
 * True when `plan` is a pinned plan the model's advertised routes no longer
 * include: its capabilities are unknown here, so existing settings are kept
 * and the server validates them against the pinned route.
 */
function unadvertisedPlan(model: ModelInfo | undefined, plan: string | null): boolean {
  return !!plan && (model?.access_plans?.length ?? 0) > 0 && !modelPlanNames(model).includes(plan);
}

/** Shown while Ember (the Coordinator) holds an active watch on this conversation. */
function modelLockReason(state: ConversationState): string | null {
  if (canChangeModelInState(state) || isTerminalConversationState(state)) return null;
  switch (state.type) {
    case 'awaiting_task_approval':
    case 'awaiting_user_response':
      return 'Model, effort, and speed are locked while this conversation awaits your response or approval.';
    default:
      return 'Model, effort, and speed are locked until the current operation settles.';
  }
}

/** Format elapsed seconds as a compact duration string.
 *  < 60s  -> "4s"
 *  >= 60s -> "1m 4s" (seconds part omitted when 0: "2m")
 */
function formatElapsed(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return s > 0 ? `${m}m ${s}s` : `${m}m`;
}

/** The status label split by truncation policy: `reason` and `modifier` may be
 *  ellipsized, `elapsed` never is. */
interface StatusLabel {
  reason: string;
  compactReason?: string | undefined;
  elapsed?: string | undefined;
  elapsedInDetailsOnly?: true;
  modifier?: string | undefined;
}

function statusLabelText({ reason, elapsed, modifier }: StatusLabel): string {
  return [reason, elapsed, modifier].filter(Boolean).join(' ');
}

function StatusLabelText({ id, label, compact = false }: { id?: string; label: StatusLabel; compact?: boolean }) {
  return (
    <span id={id} className="state-text" title={statusLabelText(label)}>
      <span className="state-text__reason">{compact ? label.compactReason ?? label.reason : label.reason}</span>
      {label.elapsed && !(compact && label.elapsedInDetailsOnly) && <>{' '}<span className="state-text__elapsed">{label.elapsed}</span></>}
      {!compact && label.modifier && <>{' '}<span className="state-text__modifier">{label.modifier}</span></>}
    </span>
  );
}

/** Heartbeat watchdog threshold (REQ-WPV-004). 35 s is ~2.3x the 15 s
 *  server keep-alive interval, so a single missed keep-alive does not
 *  trigger the watchdog. Defined here (rather than imported from a
 *  shared config) because the StateBar is the sole consumer; if a
 *  second consumer materialises this should move to `config.ts`. */
const HEARTBEAT_WATCHDOG_SECONDS = 35;

export function StateBar({
  displayName,
  conversation,
  convState,
  connectionState,
  connectionAttempt,
  nextRetryIn,
  contextWindowUsed,
  modelContextWindow,
  availableModels,
  onRetryNow,
  continuation,
  onUpgradeModel,
  toolExecutingStartedAt: _deprecatedToolStartedAt,
  phaseStateUpdatedAt,
  lastSseEventAtRef,
  firstByteRequestId,
  turnRetryContext,
  onOpenFiles,
  terminalLauncher,
  prStatusHandle,
  conversationExtension,
  workActionsAvailable = true,
  reminders,
}: StateBarProps) {
  // `toolExecutingStartedAt` is kept on the prop type for the
  // tool-widget header (which still reads it from the atom). The
  // StateBar's own elapsed counter switched to `phaseStateUpdatedAt`
  // in Stage A — the destructured value is intentionally unused here.
  void _deprecatedToolStartedAt;
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickerConversationId, setPickerConversationId] = useState<string>();
  const [pickerShowAll, setPickerShowAll] = useState(false);
  const [modelSelectionBaseline, setModelSelectionBaseline] = useState<ModelSelectionBaseline | null>(null);
  const [stagedModel, setStagedModel] = useState('');
  const [stagedEffort, setStagedEffort] = useState<ModelEffort | null>(null);
  const [stagedServiceTier, setStagedServiceTier] = useState<ServiceTier>('standard');
  const [stagedAccessPlan, setStagedAccessPlan] = useState<string | null>(null);
  const [pendingModelSelection, setPendingModelSelection] = useState<PendingModelSelection | null>(null);
  const modelMutationPending = pendingModelSelection !== null;
  const [modelMutationError, setModelMutationError] = useState<string | null>(null);
  const usesCompactLayout = useIsCompactLayout();
  const reminderHandle = useConversationReminders(reminders?.conversationId ?? null);
  const remindersReadOnly = reminders?.readOnly ?? true;
  const reminderItems = reminders ? {
    announcement: <ReminderAnnouncement handle={reminderHandle} />,
    status: <ReminderWakeStatus key={reminders.conversationId} handle={reminderHandle} readOnly={remindersReadOnly} />,
    glyph: <ReminderWakeGlyph handle={reminderHandle} iconOnly={conversationExtension !== undefined} />,
    drawer: <ReminderDrawerSection handle={reminderHandle} readOnly={remindersReadOnly} />,
  } : null;
  const [mobileExpanded, setMobileExpanded] = useState(false);
  const [detailsExpanded, setDetailsExpanded] = useState(false);
  const hasDetailsControl = Boolean(conversation || conversationExtension);
  const [composerClearance, setComposerClearance] = useState(64);
  // Collapse the mobile-expanded section when the viewport widens past
  // mobile — otherwise a user who expanded on phone, rotated to landscape,
  // would see a desktop bar with a stale "expanded" affordance.
  useEffect(() => {
    if (!usesCompactLayout) setMobileExpanded(false);
  }, [usesCompactLayout]);

  useEffect(() => {
    if (!conversationExtension?.attention) return;
    if (usesCompactLayout) {
      setMobileExpanded(true);
    } else {
      setDetailsExpanded(true);
    }
  }, [conversationExtension?.attention, usesCompactLayout]);

  useLayoutEffect(() => {
    if (!hasDetailsControl || usesCompactLayout) return;
    // `detailsExpanded` is a dependency so a composer that mounted or was
    // replaced since the last measurement is picked up before the popover paints.
    const inputArea = document.getElementById("input-area");
    if (!inputArea) return;
    const update = () => setComposerClearance(inputArea.getBoundingClientRect().height + 16);
    update();
    const observer = new ResizeObserver(update);
    observer.observe(inputArea);
    return () => observer.disconnect();
  }, [detailsExpanded, hasDetailsControl, usesCompactLayout]);
  const pickerTriggerRef = useRef<HTMLButtonElement>(null);
  const detailsRef = useRef<HTMLDivElement>(null);
  /** The control that reveals the model control: details toggle or mobile chevron. */
  const detailsToggleRef = useRef<HTMLButtonElement>(null);
  const modelDialogRestoreRef = useMemo(() => ({
    get current(): HTMLElement | null {
      return pickerTriggerRef.current ?? detailsToggleRef.current;
    },
  }), []);
  const hasConversationExtension = conversationExtension !== undefined;
  useEffect(() => {
    // The Coordinator's activity disclosure stays open until toggled; the
    // ordinary model popover dismisses like the other StateBar popovers.
    if (!detailsExpanded || hasConversationExtension || pickerOpen) return;
    const onPointer = (event: PointerEvent) => {
      if (!detailsRef.current?.contains(event.target as Node)) setDetailsExpanded(false);
    };
    document.addEventListener("pointerdown", onPointer);
    return () => document.removeEventListener("pointerdown", onPointer);
  }, [detailsExpanded, hasConversationExtension, pickerOpen]);
  useEffect(() => {
    if (!detailsExpanded || usesCompactLayout || pickerOpen) return;
    // Focus may be on the body: WebKit does not focus a clicked button, and
    // neither engine focuses plain text inside the popover.
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      const target = event.target instanceof Element ? event.target : document.body;
      const ownsFocus = target === document.body || Boolean(detailsRef.current?.contains(target));
      if (!ownsFocus && (hasConversationExtension || target.closest('[role="dialog"], [role="menu"]'))) return;
      event.preventDefault();
      // Keeps the window-level Escape-to-list shortcut from leaving the conversation.
      event.stopPropagation();
      setDetailsExpanded(false);
      if (ownsFocus) detailsToggleRef.current?.focus();
    };
    document.addEventListener("keydown", onEscape);
    return () => document.removeEventListener("keydown", onEscape);
  }, [detailsExpanded, hasConversationExtension, pickerOpen, usesCompactLayout]);
  const conversationIdentityRef = useRef(conversation?.id);
  const modelMutationGenerationRef = useRef(0);
  useEffect(() => {
    conversationIdentityRef.current = conversation?.id;
    modelMutationGenerationRef.current += 1;
    setPickerOpen(false);
    setPickerShowAll(false);
    setPickerConversationId(undefined);
    setModelSelectionBaseline(null);
    setStagedModel('');
    setStagedEffort(null);
    setStagedServiceTier('standard');
    setStagedAccessPlan(null);
    setPendingModelSelection(null);
    setModelMutationError(null);
  }, [conversation?.id]);
  useEffect(() => {
    // Only the Coordinator keeps its disclosure across transcript changes.
    if (!hasConversationExtension) setDetailsExpanded(false);
  }, [conversation?.id, hasConversationExtension]);

  // Live elapsed-time counter, generalized for every working phase
  // (REQ-WPV-001 / REQ-WPV-003). The source of truth is the server-
  // authoritative `phaseStateUpdatedAt` (unix ms) carried on
  // StateChange + Init, so the counter survives reconnect, page reload,
  // and multi-tab observation. Ticks every second; reset to 0 the
  // instant the phase leaves the working set.
  // Working-phase set (elapsed counter, heartbeat watchdog gating,
  // last-known-activity capture) is the single `isAgentWorking`
  // predicate from utils — same set the rest of the UI gates on, with
  // exhaustiveness enforced via `satisfies never`.
  const phaseIsWorking = isAgentWorking(convState);
  const [phaseElapsedSeconds, setPhaseElapsedSeconds] = useState(0);
  useEffect(() => {
    if (!phaseIsWorking || phaseStateUpdatedAt == null) {
      setPhaseElapsedSeconds(0);
      return;
    }
    // Compute immediately to avoid the 1s render lag after a phase
    // transition; then tick once per second.
    setPhaseElapsedSeconds(
      Math.max(0, Math.floor((Date.now() - phaseStateUpdatedAt) / 1000)),
    );
    const interval = window.setInterval(() => {
      setPhaseElapsedSeconds(
        Math.max(0, Math.floor((Date.now() - phaseStateUpdatedAt) / 1000)),
      );
    }, 1000);
    return () => window.clearInterval(interval);
  }, [phaseIsWorking, phaseStateUpdatedAt]);
  const overloadRetrySeconds = convState.type === 'server_overload_retrying' && convState.retryAt != null
    ? Math.max(0, Math.ceil((convState.retryAt - Date.now()) / 1000))
    : null;

  // Heartbeat watchdog (REQ-WPV-004). When the connection is healthy
  // AND the agent is working AND no SSE event of any kind (typed
  // `ping` keep-alives included) has arrived for HEARTBEAT_WATCHDOG_MS,
  // we surface a degraded-signal indicator. Ticks once per second to
  // re-evaluate; cleared the instant any event lands or the connection
  // leaves the healthy state. The 35 s threshold is ~2.3x the 15 s
  // server keep-alive interval — one missed keep-alive does not
  // trip the watchdog.
  const [watchdogSeconds, setWatchdogSeconds] = useState(0);
  const watchdogArmed =
    (connectionState === "connected" || connectionState === "reconnected") &&
    phaseIsWorking &&
    typeof lastSseEventAtRef?.current === "number";
  useEffect(() => {
    if (!watchdogArmed) {
      setWatchdogSeconds(0);
      return;
    }
    // Read the heartbeat clock from the ref on each tick rather than from a
    // render-time value. The ref is mutated (silently, no re-render) by
    // `useLastSseEventAtRef` on every event; sampling it here at 1 Hz is the
    // watchdog's only consumer, so the StateBar never re-renders per event.
    // The interval is created once per armed window — `lastSseEventAtRef` is
    // a stable object, so a fresh event does not tear it down and rebuild it.
    const compute = () => {
      const elapsed = Math.max(
        0,
        Math.floor((Date.now() - lastSseEventAtRef!.current) / 1000),
      );
      setWatchdogSeconds(elapsed);
    };
    compute();
    const interval = window.setInterval(compute, 1000);
    return () => window.clearInterval(interval);
  }, [watchdogArmed, lastSseEventAtRef]);
  const watchdogStale =
    watchdogArmed && watchdogSeconds >= HEARTBEAT_WATCHDOG_SECONDS;

  // Last-known activity capture (REQ-WPV-005). When the connection
  // leaves the healthy set during a working phase, freeze a snapshot
  // of (phase, elapsed-at-disconnect) so the reconnecting/offline
  // display shows "reconnecting (N) — last: awaiting LLM response 12s" instead of
  // masking the agent's state entirely. Cleared on return to a
  // healthy connection.
  const lastKnownActivityRef = useRef<{
    phase: ConversationState;
    elapsedSecondsAtDisconnect: number;
    // REQ-WPV-007: whether the live label was `streaming` (first byte had
    // landed) at the moment we degraded. Without this the frozen "last: …"
    // line regresses to "awaiting LLM response Ns" even though tokens were
    // already flowing when the connection dropped.
    wasStreaming: boolean;
  } | null>(null);
  const connectionHealthy =
    connectionState === "connected" || connectionState === "reconnected";
  useEffect(() => {
    if (connectionHealthy) {
      // Healthy connection — drop any frozen snapshot so the live
      // path takes over again.
      lastKnownActivityRef.current = null;
      return;
    }
    // Degraded — capture iff we were working at the moment we
    // degraded and we don't already have a snapshot for this
    // degraded window.
    if (
      lastKnownActivityRef.current == null &&
      phaseIsWorking &&
      phaseStateUpdatedAt != null
    ) {
      const wasStreaming =
        (convState.type === "llm_requesting" ||
          convState.type === "server_overload_retrying" ||
          convState.type === "seeded_llm_requesting" ||
          convState.type === "awaiting_llm") &&
        firstByteRequestId != null;
      lastKnownActivityRef.current = {
        phase: convState,
        elapsedSecondsAtDisconnect: Math.max(
          0,
          Math.floor((Date.now() - phaseStateUpdatedAt) / 1000),
        ),
        wasStreaming,
      };
    }
    // No-op on subsequent renders during the same degraded window —
    // the snapshot is by-construction frozen.
  }, [
    connectionHealthy,
    phaseIsWorking,
    phaseStateUpdatedAt,
    convState,
    firstByteRequestId,
  ]);

  let dotClass = "dot";
  let status: StatusLabel = { reason: "" };
  const phaseStatus = (reason: string): StatusLabel => ({ reason, compactReason: getCompactStateDescription(convState) });

  // REQ-WPV-003 / REQ-LRV-001: when a retry has fired this turn, append
  // "(retry K/N after <reason>)" to the base reason.
  const retrySuffix =
    turnRetryContext != null
      ? `(retry ${turnRetryContext.attempt}/${turnRetryContext.maxAttempts} after ${turnRetryContext.reasonText})`
      : undefined;
  const retrySuffixForPhase = (phase: ConversationState): string | undefined =>
    retrySuffix ?? (phase.type === 'server_overload_retrying'
      ? `(retry ${phase.attempt}/${phase.maxAttempts} after model overloaded)`
      : undefined);
  const effectiveRetrySuffix = retrySuffixForPhase(convState);

  const workingStatus = (
    phase: ConversationState,
    elapsedSeconds: number,
    streaming = false,
  ): StatusLabel => {
    const modifier = retrySuffixForPhase(phase);
    // REQ-WPV-007: no counter once the first byte has landed, including in
    // the frozen last-known-activity display.
    if (streaming) return { reason: 'streaming', modifier };
    return {
      // Working-phase descriptions end in an ellipsis the counter replaces.
      reason: getStateDescription(phase).replace(/\.{3}$/, ""),
      compactReason: getCompactStateDescription(phase),
      elapsed: elapsedSeconds > 0 ? formatElapsed(elapsedSeconds) : undefined,
      modifier,
    };
  };
  const lastKnownStatus = (
    connectionLabel: string,
    compactReason: string,
    snap: NonNullable<typeof lastKnownActivityRef.current>,
  ): StatusLabel => {
    const activity = workingStatus(snap.phase, snap.elapsedSecondsAtDisconnect, snap.wasStreaming);
    return { ...activity, reason: `${connectionLabel} — last: ${activity.reason}`, compactReason, elapsedInDetailsOnly: true };
  };

  if (!conversation) {
    dotClass += " hidden";
    status = { reason: "" };
  } else if (watchdogStale) {
    // REQ-WPV-004: degraded-signal indicator overrides every working-
    // state message. The user needs to know the channel is suspect
    // before they trust further detail.
    dotClass += " degraded";
    status = { reason: "no signal from server for", compactReason: "no signal", elapsed: formatElapsed(watchdogSeconds) };
  } else {
    // Determine dot and text based on connection state first.
    switch (connectionState) {
      case "disconnected":
        dotClass += " connecting";
        status = { reason: "connecting..." };
        break;

      case "connecting":
        dotClass += " connecting";
        status = { reason: "connecting..." };
        break;

      case "reconnecting": {
        // REQ-WPV-005: don't mask agent activity. If we were working
        // when we degraded, show both the connection chip AND the
        // last-known agent activity with its elapsed FROZEN at
        // disconnect (honest about what we don't know — the agent
        // may or may not still be doing the thing).
        dotClass += " reconnecting";
        const snap = lastKnownActivityRef.current;
        if (snap) {
          status = lastKnownStatus(`reconnecting (${connectionAttempt})`, "reconnecting", snap);
        } else {
          status = { reason: `reconnecting (${connectionAttempt})...`, compactReason: "reconnecting" };
        }
        break;
      }

      case "offline": {
        // Same composition as reconnecting; the connection-chip text
        // changes from "reconnecting (N)" to "offline" but the
        // last-known activity is still surfaced when we have it.
        dotClass += " offline";
        const snap = lastKnownActivityRef.current;
        if (snap) {
          status = lastKnownStatus("offline", "offline", snap);
        } else {
          status = { reason: "offline" };
        }
        break;
      }

      case "reconnected":
        dotClass += " reconnected";
        status = { reason: "reconnected" };
        break;

      case "connected": {
        // When connected, show agent state
        switch (convState.type) {
          case "idle":
            dotClass += " idle";
            status = phaseStatus("ready");
            break;
          case "terminal":
          case "completed":
          case "handed_off":
          case "creation_cancelled":
            dotClass += " terminal";
            status = phaseStatus(convState.type === "handed_off"
              ? "handed off"
              : convState.type === "creation_cancelled"
                ? "creation cancelled"
                : "completed");
            break;
          case 'awaiting_task_approval':
                  dotClass += ' approval';
            status = phaseStatus('awaiting approval');
            break;
          case "awaiting_user_response":
            dotClass += " approval";
            // "your reply" disambiguates from `awaiting LLM response`
            // (the llm_requesting label). Both surface in the same
            // StateBar slot; the prose has to make clear who the user
            // is waiting on.
            status = phaseStatus("awaiting your reply");
            break;
          case "failed":
            dotClass += " error";
            status = phaseStatus("failed");
            break;
          case "client_decode_error":
            dotClass += " error";
            status = phaseStatus("unreadable state");
            break;
          case "error":
            dotClass += " error";
            status = phaseStatus("error");
            break;
          case "recoverable_continuation_failure":
            dotClass += " error";
            status = phaseStatus("continuation failed");
            break;
          case "creation_failed":
            dotClass += " error";
            status = phaseStatus("creation failed");
            break;
          case "context_exhausted":
            dotClass += " error";
            status = phaseStatus("context full");
            break;
          case "awaiting_llm":
          case "llm_requesting":
          case "server_overload_retrying":
          case "seeded_llm_requesting":
          case "tool_executing":
          case "awaiting_sub_agents":
          case "awaiting_continuation":
          case "cancelling":
          case "cancelling_tool":
          case "cancelling_sub_agents":
          case "awaiting_recovery":
          case "provisioning":
            // REQ-WPV-001/003: elapsed counter is keyed off the
            // server-authoritative `phaseStateUpdatedAt`, so every
            // working phase gets a live "<reason> Ns" display (not
            // just tool_executing). The previous tool-only counter
            // is retained on the tool widget header itself via
            // `toolExecutingStartedAt`.
            dotClass += " working";
            // REQ-WPV-007: once the first byte for the current LLM
            // request lands, switch the base reason from `awaiting LLM response Ns`
            // to `streaming` (no counter — the stream itself is the
            // progress signal). The transition applies only while
            // the phase is one of the llm_requesting family; tool/
            // sub-agent phases retain their elapsed counter.
            if (
              (convState.type === "llm_requesting" ||
                convState.type === "server_overload_retrying" ||
                convState.type === "seeded_llm_requesting" ||
                convState.type === "awaiting_llm") &&
              firstByteRequestId != null
            ) {
              // REQ-WPV-003: retry suffix carries through every working
              // phase, including streaming. A turn that retried once and
              // is now streaming should still surface "(retry 2/3 …)"
              // so the user has the full context for "why has this
              // taken so long?".
              status = { reason: "streaming", modifier: effectiveRetrySuffix };
            } else if (convState.type === 'server_overload_retrying' && overloadRetrySeconds != null) {
              status = { reason: "model overloaded — retrying in", compactReason: "LLM retry in", elapsed: `${overloadRetrySeconds}s`, modifier: effectiveRetrySuffix };
            } else {
              status = workingStatus(convState, phaseElapsedSeconds);
            }
            break;
          default:
            convState satisfies never;
        }
        break;
      }

      default:
        dotClass += " connecting";
        status = { reason: "connecting..." };
    }
  }

  const showOfflineBanner =
    connectionState === "offline" && nextRetryIn !== null;
  const offlineBanner = showOfflineBanner ? (
    <div className="offline-banner">
      <span className="offline-banner-text">
        Connection lost. Reconnecting in {nextRetryIn}s...
      </span>
      {onRetryNow && (
        <button className="offline-banner-retry" onClick={onRetryNow}>
          Retry now
        </button>
      )}
    </div>
  ) : null;

  // Context window indicator -- use model-specific limit, fallback for legacy
  const maxTokens = modelContextWindow || 200_000;
  // Trigger menu only available in idle phase (the indicator gates on the
  // context threshold itself). The capability is structurally inseparable
  // from the idle discriminant, so no `convState.type` re-check is needed
  // here — narrowing the discriminated union is the guard (task 04001).
  const indicatorTrigger =
    continuation?.phase === "idle" ? continuation.onTrigger : undefined;

  // Derived display values
  const identity = conversation ? getConversationIdentity(conversation) : null;
  const mode = identity?.mode.key ?? conversation?.conv_mode_label?.toLowerCase() ?? 'unknown';
  const isWork = mode === "work";
  const isBranchMode = mode === "branch";
  const modeLabel = identity?.mode.label ?? null;
  const modeClass = `statebar-mode statebar-mode--${mode}`;
  // Model picker: available when no operation is in flight (idle or error)
  // and we have models and a callback. Error-state switch lets the user
  // recover from overload/quota by picking another model, then retrying.
  const currentModel = conversation?.model ?? "";
  const currentAccessPlan = conversation?.access_plan ?? null;
  const currentModelCatalogInfo = availableModels?.find((model) => model.id === currentModel);
  const currentModelInfo = currentModelCatalogInfo
    ? resolvePlanRoute(currentModelCatalogInfo, currentAccessPlan)
    : undefined;
  const currentPlanUnavailable = currentAccessPlan !== null
    && currentModelCatalogInfo?.access_plans !== undefined
    && !modelPlanNames(currentModelCatalogInfo).includes(currentAccessPlan);
  const showCurrentPlan = currentAccessPlan !== null
    && (hasPlanChoice(currentModelCatalogInfo) || currentPlanUnavailable);
  const currentEffortCapabilities = currentModelInfo?.effort_capabilities;
  const persistedEffort = conversation?.effort ?? null;
  const effortIsStale = persistedEffort !== null
    && !effortCompatible(currentEffortCapabilities, persistedEffort);
  const currentEffort = persistedEffort;
  const currentServiceTier = conversation?.service_tier ?? 'standard';
  const canPickModel = !!(
    onUpgradeModel &&
    availableModels &&
    availableModels.length > 0 &&
    canChangeModelInState(convState)
  );

  useEffect(() => {
    if (canPickModel || !pickerOpen || modelMutationPending) return;
    setPickerOpen(false);
    setModelSelectionBaseline(null);
    setStagedModel('');
    setStagedEffort(null);
    setStagedServiceTier('standard');
    setStagedAccessPlan(null);
    setModelMutationError(null);
  }, [canPickModel, modelMutationPending, pickerOpen]);

  const modelSelectionBaselineMatchesPersisted = modelSelectionBaseline?.model === currentModel
    && modelSelectionBaseline.effort === persistedEffort
    && modelSelectionBaseline.serviceTier === currentServiceTier
    && modelSelectionBaseline.accessPlan === currentAccessPlan;

  useLayoutEffect(() => {
    if (!pickerOpen || modelMutationPending || modelSelectionBaselineMatchesPersisted) return;
    setPickerOpen(false);
    setPickerConversationId(undefined);
    setModelSelectionBaseline(null);
    setStagedModel('');
    setStagedEffort(null);
    setStagedServiceTier('standard');
    setStagedAccessPlan(null);
    setModelMutationError(null);
  }, [modelMutationPending, modelSelectionBaselineMatchesPersisted, pickerOpen]);

  useLayoutEffect(() => {
    if (modelMutationPending || !pickerOpen || pickerConversationId !== conversation?.id || !availableModels?.length) return;
    const reconciledCatalogModel = resolveAvailableModel(availableModels, stagedModel);
    if (!reconciledCatalogModel) return;
    const reconciledPlan = stagedAccessPlan && modelPlanNames(reconciledCatalogModel).includes(stagedAccessPlan)
      ? stagedAccessPlan
      : initialPlanFor(reconciledCatalogModel, reconciledCatalogModel.id === currentModel ? currentAccessPlan : null);
    if (reconciledPlan !== stagedAccessPlan) setStagedAccessPlan(reconciledPlan);
    const reconciledModel = resolvePlanRoute(reconciledCatalogModel, reconciledPlan);
    if (reconciledModel.id !== stagedModel) setStagedModel(reconciledModel.id);
    if (unadvertisedPlan(reconciledCatalogModel, reconciledPlan)) return;
    if (!effortCompatible(reconciledModel.effort_capabilities, stagedEffort)) setStagedEffort(null);
    if (reconciledModel.service_tier_capabilities !== 'supported' && stagedServiceTier !== 'standard') {
      setStagedServiceTier('standard');
    }
  }, [
    availableModels,
    conversation?.id,
    modelMutationPending,
    pickerConversationId,
    pickerOpen,
    stagedAccessPlan,
    stagedEffort,
    stagedModel,
    stagedServiceTier,
    currentModel,
    currentAccessPlan,
  ]);

  const pickerCatalog = pendingModelSelection?.catalog ?? availableModels;
  const pickerModels: ModelInfo[] = (() => {
    if (!pickerCatalog) return [];
    if (pickerShowAll) return pickerCatalog;
    const recommended = pickerCatalog.filter((model) => model.recommended);
    const selectedId = stagedModel || currentModel;
    if (selectedId && !recommended.some((model) => model.id === selectedId)) {
      const selected = pickerCatalog.find((model) => model.id === selectedId);
      if (selected) return [selected, ...recommended];
    }
    return recommended.length > 0 ? recommended : pickerCatalog;
  })();
  const stagedCatalogModelInfo = pickerCatalog?.find((model) => model.id === stagedModel);
  const stagedModelInfo = stagedCatalogModelInfo
    ? resolvePlanRoute(stagedCatalogModelInfo, stagedAccessPlan)
    : undefined;
  const advertisedPlanChoices = modelPlanNames(stagedCatalogModelInfo);
  const stagedPlanChoices = stagedModel === currentModel
    && currentAccessPlan
    && !advertisedPlanChoices.includes(currentAccessPlan)
    ? [currentAccessPlan, ...advertisedPlanChoices]
    : advertisedPlanChoices;
  const stagedEffortCapabilities = stagedModelInfo?.effort_capabilities;
  const stagedSupportsFastMode = stagedModelInfo?.service_tier_capabilities === 'supported';
  const modelSelectionChanged = stagedModel !== currentModel
    || stagedEffort !== persistedEffort
    || stagedServiceTier !== currentServiceTier
    || (stagedAccessPlan !== null
      && stagedAccessPlan !== (currentAccessPlan ?? defaultAccessPlan(currentModelCatalogInfo)));
  const currentModelLockReason = onUpgradeModel && availableModels && availableModels.length > 0
    ? modelLockReason(convState)
    : null;

  const openModelDialog = () => {
    if (!canPickModel || !availableModels) return;
    const initialModel = resolveAvailableModel(availableModels, currentModel);
    if (!initialModel) return;
    setStagedModel(initialModel.id);
    const initialPlan = initialPlanFor(initialModel, initialModel.id === currentModel ? currentAccessPlan : null);
    const initialRoute = resolvePlanRoute(initialModel, initialPlan);
    setStagedAccessPlan(initialPlan);
    const keepSettings = unadvertisedPlan(initialModel, initialPlan);
    setStagedEffort(keepSettings || effortCompatible(initialRoute.effort_capabilities, persistedEffort) ? persistedEffort : null);
    setStagedServiceTier(keepSettings || initialRoute.service_tier_capabilities === 'supported' ? currentServiceTier : 'standard');
    setModelSelectionBaseline({
      model: currentModel,
      effort: persistedEffort,
      serviceTier: currentServiceTier,
      accessPlan: currentAccessPlan,
    });
    setModelMutationError(null);
    setPickerOpen(true);
    setPickerConversationId(conversation?.id);
  };

  const closeModelDialog = () => {
    if (modelMutationPending) return;
    setPickerOpen(false);
    setModelMutationError(null);
    setPickerConversationId(undefined);
    setModelSelectionBaseline(null);
  };

  const stageModel = (modelId: string) => {
    const targetCatalogModel = pickerCatalog?.find((model) => model.id === modelId);
    const targetPlan = initialPlanFor(targetCatalogModel, modelId === currentModel ? currentAccessPlan : null);
    const targetModel = targetCatalogModel ? resolvePlanRoute(targetCatalogModel, targetPlan) : undefined;
    setStagedModel(modelId);
    setStagedAccessPlan(targetPlan);
    setStagedEffort((effort) => effortCompatible(targetModel?.effort_capabilities, effort) ? effort : null);
    setStagedServiceTier((tier) => targetModel?.service_tier_capabilities === 'supported' ? tier : 'standard');
    setModelMutationError(null);
  };

  const stagePlan = (plan: string) => {
    const targetModel = stagedCatalogModelInfo ? resolvePlanRoute(stagedCatalogModelInfo, plan) : undefined;
    setStagedAccessPlan(plan);
    setStagedEffort((effort) => effortCompatible(targetModel?.effort_capabilities, effort) ? effort : null);
    setStagedServiceTier((tier) => targetModel?.service_tier_capabilities === 'supported' ? tier : 'standard');
    setModelMutationError(null);
  };

  const applyModelSelection = async () => {
    if (
      !onUpgradeModel
      || !stagedModelInfo
      || !modelSelectionChanged
      || modelMutationPending
      || !modelSelectionBaselineMatchesPersisted
    ) return;
    const keepSettings = unadvertisedPlan(stagedCatalogModelInfo, stagedAccessPlan);
    const submittedEffort = keepSettings || effortCompatible(stagedModelInfo.effort_capabilities, stagedEffort)
      ? stagedEffort
      : null;
    const submittedServiceTier = keepSettings || stagedModelInfo.service_tier_capabilities === 'supported'
      ? stagedServiceTier
      : 'standard';
    const submittedSelection: PendingModelSelection = {
      catalog: [...(availableModels ?? [stagedModelInfo])],
      model: stagedModelInfo,
      effort: submittedEffort,
      serviceTier: submittedServiceTier,
      accessPlan: stagedAccessPlan,
    };
    const submittedAccessPlan = upgradeAccessPlan(
      stagedCatalogModelInfo,
      stagedAccessPlan,
      currentAccessPlan,
      stagedModel === currentModel,
    );
    const submittedConversationId = conversation?.id;
    const operationGeneration = ++modelMutationGenerationRef.current;
    const ownsMutation = () => conversationIdentityRef.current === submittedConversationId
      && modelMutationGenerationRef.current === operationGeneration;
    setPendingModelSelection(submittedSelection);
    setModelMutationError(null);
    try {
      await onUpgradeModel(
        submittedSelection.model.id,
        submittedSelection.effort,
        submittedSelection.serviceTier,
        ...(submittedAccessPlan !== undefined ? [submittedAccessPlan] : []),
      );
      if (ownsMutation()) {
        setPickerOpen(false);
        setPickerConversationId(undefined);
        setModelSelectionBaseline(null);
      }
    } catch (error) {
      if (ownsMutation()) {
        setModelMutationError(error instanceof Error ? error.message : 'Failed to update model, effort, and speed');
      }
    } finally {
      if (ownsMutation()) setPendingModelSelection(null);
    }
  };

  const baseBranch = identity?.branch.base ?? null;
  const branchName = identity?.branch.active ?? null;
  const taskTitle = identity?.taskTitle ?? null;
  const projectName = identity?.projectLabel ?? null;
  const prStatus =
    prStatusHandle?.state.status === "ready" ? prStatusHandle.state.prStatus : null;
  const prLoading = prStatusHandle?.state.status === "loading";
  const prHint =
    prStatus && !prStatus.found
      ? unavailablePrHint(prStatus.unavailable_reason)
      : null;
  const prRailAvailability = prStatusHandle
    ? derivePrRailAvailability(prStatusHandle, usesCompactLayout)
    : null;
  const workActionsPrRailOwnsSelection = Boolean(
    workActionsAvailable
    && (isWork || isBranchMode)
    && ['idle', 'error', 'recoverable_continuation_failure', 'context_exhausted'].includes(convState.type)
    && prRailAvailability?.shouldRender
  );

  const cwdSummary = identity?.path.summary ?? '—';
  const displayedPath = identity?.path.full ?? null;
  const modeHelp = identity?.mode.title ?? 'Effective access is unavailable';
  const modeDetail = identity?.mode.detail ?? 'Access unavailable';

  const selectorHasContent = Boolean(
    prStatusHandle
    && (
      prStatusHandle.activePrSummary
      || prStatusHandle.ambiguous
      || prStatusHandle.activeSelection?.associated_prs.some(
        (pr) => pr.display_state === 'open' || pr.display_state === 'draft',
      )
    ),
  );
  const prStatusContent = (
    <>
      <StateBarMonitoredBadge productConversationId={conversation?.product_conversation_id} />
      {prStatus && prStatus.found && prStatus.url && <StateBarPrBadge pr={prStatus} />}
      {!workActionsPrRailOwnsSelection && prStatusHandle && (
        <ActivePrSelector key={conversation?.id} handle={prStatusHandle} />
      )}
      {prHint && !prLoading && (
        <span
          className="pr-hint"
          title="Install and authenticate GitHub CLI to enable PR tracking"
        >
          {prHint}
        </span>
      )}
    </>
  );
  const hasPrContent = Boolean(
    (prStatus?.found && prStatus.url)
    || (!workActionsPrRailOwnsSelection && selectorHasContent)
    || (prHint && !prLoading),
  );

  const modelDialog = pickerOpen
    && pickerConversationId === conversation?.id
    && (canPickModel || modelMutationPending) ? (
      <SelectionDialog
        title="Model, effort, and speed"
        description="Choose the model, reasoning effort, and request speed for the next turn. Changes apply together."
        onClose={closeModelDialog}
        dismissible={!modelMutationPending}
        restoreFocusRef={modelDialogRestoreRef}
        ariaBusy={modelMutationPending}
        className="model-selection-dialog"
        footer={
          <>
            <button type="button" className="selection-dialog__cancel" onClick={closeModelDialog} disabled={modelMutationPending}>Cancel</button>
            <button
              type="button"
              className="selection-dialog__apply"
              onClick={() => void applyModelSelection()}
              disabled={!stagedModelInfo || !modelSelectionChanged || modelMutationPending || !modelSelectionBaselineMatchesPersisted}
            >
              {modelMutationPending ? 'Applying…' : 'Apply'}
            </button>
          </>
        }
      >
        <fieldset className="model-picker-section" disabled={modelMutationPending}>
          <legend>Model</legend>
          <div className="model-picker-list" role="radiogroup" aria-label="Select model" onKeyDown={(event) => handleChoiceGroupKeyDown(event, (index) => { const model = pickerModels[index]; if (model) stageModel(model.id); })}>
            {pickerModels.map((model, index) => {
              const selected = model.id === stagedModel;
              return (
                <button
                  key={model.id}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  className={`model-picker-item${selected ? " model-picker-item--selected" : ""}`}
                  onClick={() => stageModel(model.id)}
                  title={model.description || model.id}
                  data-selection-dialog-autofocus={selected || (!stagedModel && index === 0) ? '' : undefined}
                  tabIndex={selected || (!stagedModel && index === 0) ? 0 : -1}
                >
                  <span className="model-picker-item-check" aria-hidden="true">{selected ? <CheckIcon /> : null}</span>
                  <span className="model-picker-item-main">
                    <span className="model-picker-item-id">{model.id}</span>
                    {model.description && <span className="model-picker-item-description">{model.description}</span>}
                  </span>
                  <span className="model-picker-item-ctx">{formatContextWindow(model.context_window)}</span>
                </button>
              );
            })}
          </div>
          <label className="model-picker-show-all-toggle">
            <input type="checkbox" checked={pickerShowAll} onChange={(event) => setPickerShowAll(event.target.checked)} />
            <span>Show all models</span>
          </label>
        </fieldset>
        {stagedPlanChoices.length > 1 && (
          <label className="model-picker-plan">
            <span>via</span>
            <select
              aria-label="Access plan"
              value={stagedAccessPlan ?? ''}
              disabled={modelMutationPending}
              onChange={(event) => stagePlan(event.target.value)}
            >
              {stagedPlanChoices.map((plan) => <option key={plan} value={plan}>{plan}</option>)}
            </select>
            {stagedModelInfo && <span className="model-picker-plan-ctx">{formatContextWindow(stagedModelInfo.context_window)}</span>}
          </label>
        )}
        {stagedEffortCapabilities?.support === 'supported' ? (
          <fieldset className="model-picker-section" disabled={modelMutationPending}>
            <legend>Effort</legend>
            <div className="model-picker-list model-picker-effort-list" role="radiogroup" aria-label="Select effort" onKeyDown={(event) => handleChoiceGroupKeyDown(event, (index) => setStagedEffort(index === 0 ? null : stagedEffortCapabilities.levels[index - 1] ?? null))}>
              <button
                type="button"
                role="radio"
                aria-checked={stagedEffort === null}
                tabIndex={stagedEffort === null ? 0 : -1}
                className={`model-picker-item${stagedEffort === null ? ' model-picker-item--selected' : ''}`}
                onClick={() => setStagedEffort(null)}
              >
                <span className="model-picker-item-check" aria-hidden="true">{stagedEffort === null ? <CheckIcon /> : null}</span>
                <span className="model-picker-item-id">{effortTriggerLabel(null, stagedEffortCapabilities)}</span>
              </button>
              {stagedEffortCapabilities.levels.map((level) => {
                const selected = stagedEffort === level;
                return (
                  <button
                    key={level}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    tabIndex={selected ? 0 : -1}
                    className={`model-picker-item${selected ? ' model-picker-item--selected' : ''}`}
                    onClick={() => setStagedEffort(level)}
                  >
                    <span className="model-picker-item-check" aria-hidden="true">{selected ? <CheckIcon /> : null}</span>
                    <span className="model-picker-item-id">{effortLabel(level)}</span>
                  </button>
                );
              })}
            </div>
          </fieldset>
        ) : stagedEffortCapabilities?.support === 'unknown' ? (
          <div className="model-picker-capability-note">Effort controls are unavailable because this model's effort capabilities are unknown.</div>
        ) : null}
        {stagedSupportsFastMode && (
          <fieldset className="model-picker-section" disabled={modelMutationPending}>
            <legend>Speed</legend>
            <div className="model-picker-list model-picker-speed-list" role="radiogroup" aria-label="Select speed" onKeyDown={(event) => handleChoiceGroupKeyDown(event, (index) => setStagedServiceTier(index === 1 ? 'fast' : 'standard'))}>
              <button
                type="button"
                role="radio"
                aria-checked={stagedServiceTier === 'standard'}
                tabIndex={stagedServiceTier === 'standard' ? 0 : -1}
                className={`model-picker-item${stagedServiceTier === 'standard' ? ' model-picker-item--selected' : ''}`}
                onClick={() => setStagedServiceTier('standard')}
              >
                <span className="model-picker-item-check" aria-hidden="true">{stagedServiceTier === 'standard' ? <CheckIcon /> : null}</span>
                <span className="model-picker-item-main">
                  <span className="model-picker-item-id">Standard</span>
                  <span className="model-picker-item-description">Standard speed and usage</span>
                </span>
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={stagedServiceTier === 'fast'}
                tabIndex={stagedServiceTier === 'fast' ? 0 : -1}
                className={`model-picker-item${stagedServiceTier === 'fast' ? ' model-picker-item--selected' : ''}`}
                onClick={() => setStagedServiceTier('fast')}
              >
                <span className="model-picker-item-check" aria-hidden="true">{stagedServiceTier === 'fast' ? <CheckIcon /> : null}</span>
                <span className="model-picker-item-main">
                  <span className="model-picker-item-id">Fast</span>
                  <span className="model-picker-item-description">Approximately 1.5x speed, increased usage</span>
                </span>
              </button>
            </div>
          </fieldset>
        )}
        {modelMutationError && <div className="model-picker-error" role="alert">{modelMutationError}</div>}
      </SelectionDialog>
  ) : null;

  const renderModelControl = () => (
    <span className="conv-model-wrapper">
      {canPickModel ? (
        <button
          ref={pickerTriggerRef}
          type="button"
          className="conv-model conv-model--button"
          title={`Model: ${conversation?.model ?? "default"} (click to change)`}
          onClick={(event) => {
            event.stopPropagation();
            openModelDialog();
          }}
          aria-haspopup="dialog"
          aria-expanded={pickerOpen}
        >
          <span className="conv-model-value">
            {conversation?.model ?? "default"}
            {(currentEffortCapabilities?.support !== 'unsupported' || effortIsStale) && (
              <span className="conv-model-effort"> · {currentEffort ? `${effortLabel(currentEffort)}${effortIsStale ? ' (unsupported)' : ''}` : effortTriggerLabel(null, currentEffortCapabilities).replace('Effort: ', '')}</span>
            )}
            {showCurrentPlan && (
              <span className={`conv-model-plan${currentPlanUnavailable ? ' conv-model-plan--unavailable' : ''}`}
                title={currentPlanUnavailable ? `Access plan ${currentAccessPlan} no longer serves this model` : undefined}>
                {' · via '}{currentAccessPlan}{currentPlanUnavailable ? ' \u2717' : ''}
              </span>
            )}
            {currentServiceTier === 'fast' && <span className="conv-model-effort"> · Fast</span>}
          </span>
          <span className="conv-model-caret" aria-hidden="true">&#9662;</span>
        </button>
      ) : (
        <span className="conv-model-readonly">
          <span className="conv-model" title={`Model: ${conversation?.model ?? "default"}`}>
            {conversation?.model ?? "default"}
            {(currentEffortCapabilities?.support !== 'unsupported' || effortIsStale) && (
              <span className="conv-model-effort"> · {currentEffort ? `${effortLabel(currentEffort)}${effortIsStale ? ' (unsupported)' : ''}` : effortTriggerLabel(null, currentEffortCapabilities).replace('Effort: ', '')}</span>
            )}
            {showCurrentPlan && (
              <span className={`conv-model-plan${currentPlanUnavailable ? ' conv-model-plan--unavailable' : ''}`}
                title={currentPlanUnavailable ? `Access plan ${currentAccessPlan} no longer serves this model` : undefined}>
                {' · via '}{currentAccessPlan}{currentPlanUnavailable ? ' \u2717' : ''}
              </span>
            )}
            {currentServiceTier === 'fast' && <span className="conv-model-effort"> · Fast</span>}
          </span>
          {onUpgradeModel && availableModels && availableModels.length > 0 && currentModelLockReason && (
            <span className="conv-model-lock-reason">{currentModelLockReason}</span>
          )}
        </span>
      )}
    </span>
  );

  const renderFilesButton = () =>
    onOpenFiles ? (
      <button
        type="button"
        className="statebar-files-btn"
        onClick={(e) => {
          e.stopPropagation();
          onOpenFiles();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.stopPropagation();
          }
        }}
        aria-label="Browse project files"
        title="Browse project files"
      >
        <FolderTree size={18} aria-hidden="true" />
      </button>
    ) : null;

  const terminalLauncherAccessibleName = terminalLauncher
    ? `Open terminal, ${terminalLauncher.status.activity}, ${terminalLauncher.status.cwd || 'Shell'}${
      terminalLauncher.status.unreadLines > 0
        ? `, ${terminalLauncher.status.unreadLines} unread lines`
        : ''
    }`
    : undefined;



  if (usesCompactLayout) {
    const toggleMobileExpanded = () => setMobileExpanded((v) => !v);
    const handleCollapsedKey = (e: ReactKeyboardEvent) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        setMobileExpanded(true);
      }
    };

    return (
      <>
        <header
          id="state-bar"
          className={`statebar-mobile ${mobileExpanded ? "statebar-mobile-expanded" : "statebar-mobile-collapsed"}`}
          role={!mobileExpanded ? "button" : undefined}
          tabIndex={!mobileExpanded ? 0 : undefined}
          aria-expanded={mobileExpanded}
          aria-label={!mobileExpanded ? "Expand status bar" : undefined}
          onClick={!mobileExpanded ? () => setMobileExpanded(true) : undefined}
          onKeyDown={!mobileExpanded ? handleCollapsedKey : undefined}
        >
          <div className={`statebar-mobile-primary${conversationExtension ? " statebar-mobile-primary--coordinator" : ""}`}>
            {conversation ? (
              <Link
                to="/"
                className="statebar-slug statebar-mobile-slug"
                title="Back to conversations"
                onClick={(e) => e.stopPropagation()}
              >
                <span className="back-arrow">&larr;</span>
                <span className="slug-text">{displayName ?? conversation.slug}</span>
              </Link>
            ) : (
              <span className="statebar-slug">&mdash;</span>
            )}
            <div
              className={`statebar-mobile-status${conversationExtension ? " statebar-mobile-status--conversation" : ""}`}
              title={statusLabelText(status)}
            >
              <span className={dotClass}></span>
              {(!mobileExpanded || conversationExtension) && (
                <StatusLabelText label={status} compact />
              )}
            </div>
            {!mobileExpanded && (
              <div className="statebar-mobile-metrics">
                {contextWindowUsed > 0 && <ContextReadout used={contextWindowUsed} max={maxTokens} />}
                {reminderItems?.glyph}
              </div>
            )}
            <div className="statebar-mobile-actions">
              {!conversationExtension && renderFilesButton()}
              <button
                ref={detailsToggleRef}
                type="button"
                className="statebar-chevron"
                onClick={(e) => {
                  e.stopPropagation();
                  toggleMobileExpanded();
                }}
                aria-label={
                  mobileExpanded ? "Collapse status bar" : "Expand status bar"
                }
                aria-expanded={mobileExpanded}
              >
                {mobileExpanded ? "▾" : "▴"}
              </button>
            </div>
          </div>

          {(conversation || conversationExtension) && (
            <div className="statebar-mobile-details" hidden={!mobileExpanded}>
              {conversationExtension && (
                <section
                  className="statebar-mobile-section statebar-mobile-section--conversation-extension"
                  aria-label="Global activity and settings"
                >
                  <div className="statebar-conversation-extension-summary">
                    {conversationExtension.summary}
                  </div>
                  {conversationExtension.details}
                </section>
              )}
              {mobileExpanded && conversationExtension && onOpenFiles && (
                <div className="statebar-mobile-section statebar-mobile-section--launcher">
                  <button type="button" className="statebar-drawer-launcher" onClick={onOpenFiles}>
                    <FolderTree size={20} aria-hidden="true" />
                    <span>Browse project files</span>
                  </button>
                </div>
              )}
              {mobileExpanded && conversation && (
                <>
              <section
                className="statebar-mobile-section"
                aria-label="Working directory"
              >
                <span className="statebar-mobile-label">Path</span>
                <code
                  className="statebar-mobile-value statebar-mobile-path"
                  title={displayedPath ?? undefined}
                >
                  {cwdSummary}
                </code>
                {displayedPath && (
                  <button
                    type="button"
                    className="statebar-mobile-copy"
                    onClick={() =>
                      void navigator.clipboard?.writeText(displayedPath)
                    }
                    aria-label={`Copy full working directory ${displayedPath}`}
                    title={displayedPath}
                  >
                    Copy cwd
                  </button>
                )}
              </section>

              <section
                className="statebar-mobile-section"
                aria-label="Conversation identity"
              >
                {modeLabel && (
                  <div className="statebar-mobile-row">
                    <span className="statebar-mobile-label">Mode</span>
                    <span className={modeClass} title={modeHelp}>
                      {modeLabel}
                    </span>
                    <span className="statebar-mobile-help">{modeDetail}</span>
                  </div>
                )}
                <div className="statebar-mobile-row">
                  <span className="statebar-mobile-label">Model</span>
                  {renderModelControl()}
                </div>
                {taskTitle && (
                  <div className="statebar-mobile-row">
                    <span className="statebar-mobile-label">Task</span>
                    <span className="statebar-mobile-value" title={taskTitle}>
                      {taskTitle}
                    </span>
                  </div>
                )}
              </section>

              {branchName && (
                <section
                  className="statebar-mobile-section"
                  aria-label="Branch and pull request"
                >
                  <span className="statebar-mobile-label">Branch</span>
                  <code
                    className="statebar-mobile-value statebar-mobile-branch"
                    title={branchName}
                  >
                    {branchName}
                  </code>
                  <span className="statebar-mobile-pr">{prStatusContent}</span>
                </section>
              )}

              {reminderItems?.drawer}

              {terminalLauncher && (
                <section
                  className="statebar-mobile-section statebar-mobile-section--launcher"
                  aria-label="Terminal"
                >
                  <button
                    ref={terminalLauncher.buttonRef}
                    type="button"
                    className="statebar-drawer-launcher"
                    onClick={(event) => {
                      event.stopPropagation();
                      terminalLauncher.onOpen();
                    }}
                    aria-label={terminalLauncherAccessibleName}
                  >
                    <TerminalSquare size={20} aria-hidden="true" />
                    <span className="statebar-terminal-launcher-copy">
                      <span className="statebar-terminal-launcher-title">
                        Terminal
                        <span
                          className={`statebar-terminal-dot statebar-terminal-dot--${terminalLauncher.status.activity}`}
                          aria-hidden="true"
                        />
                      </span>
                      <code className="statebar-terminal-launcher-path" title={terminalLauncher.status.cwd}>
                        {terminalLauncher.status.cwd || 'Shell'}
                      </code>
                    </span>
                    {terminalLauncher.status.unreadLines > 0 && (
                      <span className="statebar-terminal-unread">
                        +{terminalLauncher.status.unreadLines}
                      </span>
                    )}
                    <span className="statebar-terminal-arrow" aria-hidden="true">›</span>
                  </button>
                </section>
              )}

              <section
                className="statebar-mobile-section statebar-mobile-section--runtime"
                aria-label="Runtime and context"
              >
                <div className="statebar-mobile-runtime">
                  <span className={dotClass}></span>
                  <StatusLabelText label={status} />
                </div>
                {contextWindowUsed > 0 && (
                  <ContextIndicator
                    used={contextWindowUsed}
                    max={maxTokens}
                    conversationId={conversation.id}
                    onTriggerContinuation={indicatorTrigger}
                  />
                )}
              </section>
                </>
              )}
            </div>
          )}
        </header>
        {reminderItems?.announcement}
        {modelDialog}
        {offlineBanner}
      </>
    );
  }

  return (
    <>
      <header id="state-bar">
        <div id="state-bar-left">
          {conversation ? (
            <>
              {/* Line 1: nav slug + mode + title */}
              <div className="statebar-line1">
                <Link
                  to="/"
                  className="statebar-slug"
                  title="Back to conversations"
                >
                  <span className="back-arrow">&larr;</span>
                  <span className="slug-text">{displayName ?? conversation.slug}</span>
                </Link>
                {modeLabel && (
                  <span
                    className={modeClass}
                    title={modeHelp}
                  >
                    {modeLabel}
                  </span>
                )}
                <span className="statebar-desktop-heading" title={displayName ?? identity?.title ?? conversation.slug}>
                  {displayName ?? identity?.title ?? conversation.slug}
                </span>
                {projectName && (
                  <span className="statebar-project" title={identity?.path.full ?? conversation.cwd}>
                    {projectName}
                  </span>
                )}
                <span className="statebar-desktop-mode-detail" title={modeHelp}>{modeDetail}</span>
              </div>

              {(taskTitle || branchName || hasPrContent) && (
                <div className="statebar-line2">
                  {taskTitle && taskTitle !== identity?.title && (
                    <span
                      className="statebar-task-title"
                      title={taskTitle}
                    >
                      {taskTitle}
                    </span>
                  )}
                  {branchName && (
                    <span className="git-branch-block" title={branchName}>
                      <span className="git-label">Branch</span>
                      <span className="git-branch">{branchName}</span>
                    </span>
                  )}
                  {branchName && baseBranch && (
                    <span className="git-base-block" title={baseBranch}>
                      <span className="git-label">from</span>
                      <span className="git-base">{baseBranch}</span>
                    </span>
                  )}
                  {hasPrContent && <span className="statebar-pr-slot">{prStatusContent}</span>}
                </div>
              )}
            </>
          ) : (
            <span className="statebar-slug">&mdash;</span>
          )}
        </div>
        <div id="state-bar-right">
          <div id="state-indicator">
            <span id="state-dot" className={dotClass}></span>
            <StatusLabelText id="state-text" label={status} />
          </div>
          {conversation && contextWindowUsed > 0 && (
            <ContextIndicator
              used={contextWindowUsed}
              max={maxTokens}
              conversationId={conversation.id}
              onTriggerContinuation={indicatorTrigger}
            />
          )}
          {reminderItems?.status}
          {onOpenFiles && (
            <button
              type="button"
              className="statebar-files-btn"
              onClick={(e) => {
                e.stopPropagation();
                onOpenFiles();
              }}
              onKeyDown={(e) => {
                // The collapsed StateBar (≤768px) has its own Enter/Space
                // handler on `<header>` that calls preventDefault to expand
                // the bar. Stop propagation so the button's default
                // activation isn't suppressed and the bar doesn't toggle.
                if (e.key === "Enter" || e.key === " ") {
                  e.stopPropagation();
                }
              }}
              aria-label="Browse project files"
              title="Browse project files"
            >
              <FolderTree size={18} aria-hidden="true" />
            </button>
          )}
        </div>
        {hasDetailsControl && (
          <div
            ref={detailsRef}
            className="statebar-conversation-extension"
          >
            <button
              ref={detailsToggleRef}
              type="button"
              className="statebar-conversation-extension-toggle"
              aria-expanded={detailsExpanded}
              aria-controls="statebar-conversation-extension-details"
              onClick={() => setDetailsExpanded((expanded) => !expanded)}
            >
              Details
              {conversationExtension?.attention && (
                <span className="statebar-details-attention" title="Automatic continuation needs attention" aria-label="needs attention"> !</span>
              )}
            </button>
            <div
              id="statebar-conversation-extension-details"
              className={`statebar-conversation-extension-details${conversationExtension ? "" : " statebar-conversation-extension-details--model-only"}`}
              style={{ bottom: `calc(100% + ${composerClearance}px)` }}
              hidden={!detailsExpanded}
            >
              {conversation && detailsExpanded && (
                <section className="statebar-details-model" aria-label="Model, effort, and speed">
                  <span className="statebar-details-label">Model</span>
                  {renderModelControl()}
                </section>
              )}
              {conversationExtension && (
                <div className="statebar-conversation-extension-summary">{conversationExtension.summary}</div>
              )}
              {conversationExtension?.details}
            </div>
          </div>
        )}
      </header>
      {reminderItems?.announcement}
      {modelDialog}
      {offlineBanner}
    </>
  );
}

/**
 * StateBar wired to the live heartbeat clock. Subscribes to `lastSseEventAt`
 * as a REF (`useLastSseEventAtRef`) rather than a value, so the per-event
 * bump (every token, every `ping`) does NOT re-render this wrapper — and
 * therefore does not re-render the StateBar subtree below it. The watchdog
 * reads the ref on its 1s interval. The page passes every other
 * (low-frequency) prop through; `<StateBar>` stays a pure presentational
 * component so its tests can inject a plain `{ current }` ref directly.
 */
export function ConnectedStateBar({
  slug,
  ...rest
}: Omit<StateBarProps, "lastSseEventAtRef"> & { slug: string }) {
  const lastSseEventAtRef = useLastSseEventAtRef(slug);
  return <StateBar {...rest} lastSseEventAtRef={lastSseEventAtRef} />;
}
