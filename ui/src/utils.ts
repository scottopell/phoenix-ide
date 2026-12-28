// Utility functions

import type {
  ConversationState,
  RecoveryResumeTarget,
  ServerOverloadPhase,
  ServerOverloadTarget,
  ToolCall,
  PendingSubAgent,
  SubAgentResult,
  UserQuestion,
} from './api';
import { getErrorPresentation } from './errorPresentation';
import { unresolvedTools } from './conversation/toolActivity';
import type { ErrorKind } from './generated/ErrorKind';

export function isApplePlatform(): boolean {
  return typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
}

/** Format a keyboard shortcut for the current platform (Cmd on macOS, Ctrl elsewhere) */
export function formatShortcut(shortcut: string): string {
  return shortcut.replace(/Ctrl/g, isApplePlatform() ? 'Cmd' : 'Ctrl');
}

export function formatGitShaForDisplay(gitSha: string): string {
  const match = /^([0-9a-f]{40})(-dirty)?$/.exec(gitSha);
  if (!match) return gitSha;
  return `${match[1]!.slice(0, 12)}${match[2] ?? ''}`;
}

export function formatRelativeTime(isoStr: string): string {
  if (!isoStr) return '';
  const date = new Date(isoStr);
  const now = new Date();
  const diffMs = now.getTime() - date.getTime();
  const diffMins = Math.floor(diffMs / 60000);
  const diffHours = Math.floor(diffMs / 3600000);
  const diffDays = Math.floor(diffMs / 86400000);

  if (diffMins < 1) return 'just now';
  if (diffMins < 60) return `${diffMins}m ago`;
  if (diffHours < 24) return `${diffHours}h ago`;
  if (diffDays < 7) return `${diffDays}d ago`;
  return date.toLocaleDateString();
}

export function formatShortDateTime(isoStr: string): string {
  if (!isoStr) return '';
  const date = new Date(isoStr);
  const now = new Date();
  
  const timeStr = date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  
  // Same year: "Jan 5, 10:30 AM"
  // Different year: "Jan 5 '24, 10:30 AM"
  if (date.getFullYear() === now.getFullYear()) {
    const dateStr = date.toLocaleDateString([], { month: 'short', day: 'numeric' });
    return `${dateStr}, ${timeStr}`;
  }
  const dateStr = date.toLocaleDateString([], { month: 'short', day: 'numeric', year: '2-digit' });
  return `${dateStr}, ${timeStr}`;
}

export function isAgentWorking(state: ConversationState): boolean {
  switch (state.type) {
    case 'idle': case 'client_decode_error': case 'error': case 'recoverable_continuation_failure': case 'terminal': case 'completed': case 'failed': case 'handed_off': case 'context_exhausted': case 'creation_failed': case 'creation_cancelled':
    case 'awaiting_task_approval': case 'awaiting_user_response':
      return false;
    case 'awaiting_llm': case 'llm_requesting': case 'server_overload_retrying': case 'seeded_llm_requesting': case 'tool_executing':
    case 'awaiting_sub_agents': case 'awaiting_continuation':
    case 'cancelling': case 'cancelling_tool': case 'cancelling_sub_agents':
    case 'awaiting_recovery': case 'provisioning':
      return true;
    default: state satisfies never; return false;
  }
}

export function canCancelConversationState(state: ConversationState): boolean {
  switch (state.type) {
    case 'llm_requesting': case 'server_overload_retrying': case 'seeded_llm_requesting': case 'tool_executing':
    case 'awaiting_sub_agents': case 'awaiting_task_approval': case 'awaiting_recovery': case 'provisioning':
      return true;
    case 'idle': case 'creation_failed': case 'creation_cancelled': case 'client_decode_error': case 'error': case 'recoverable_continuation_failure': case 'terminal': case 'completed': case 'failed': case 'handed_off': case 'context_exhausted':
    case 'awaiting_llm': case 'awaiting_continuation': case 'awaiting_user_response':
    case 'cancelling': case 'cancelling_tool': case 'cancelling_sub_agents':
      return false;
    default: state satisfies never; return false;
  }
}

export function isCancellingState(state: ConversationState): boolean {
  switch (state.type) {
    case 'cancelling': case 'cancelling_tool': case 'cancelling_sub_agents':
      return true;
    case 'idle': case 'provisioning': case 'creation_failed': case 'creation_cancelled': case 'client_decode_error': case 'error': case 'recoverable_continuation_failure': case 'terminal': case 'completed': case 'failed': case 'handed_off': case 'context_exhausted':
    case 'awaiting_task_approval': case 'awaiting_user_response':
    case 'awaiting_llm': case 'llm_requesting': case 'server_overload_retrying': case 'seeded_llm_requesting': case 'tool_executing':
    case 'awaiting_sub_agents': case 'awaiting_continuation':
    case 'awaiting_recovery':
      return false;
    default: state satisfies never; return false;
  }
}

export function getStateDescription(state: ConversationState): string {
  switch (state.type) {
    case 'awaiting_llm':
      return 'preparing request...';
    case 'server_overload_retrying':
      return 'server overloaded; retrying...';
    case 'llm_requesting':
      // Pre-first-byte: request is on the wire but we have no observable
      // evidence of model activity (could be queued, prefilling, throttled,
      // generating-but-buffering). `awaiting LLM response` describes the
      // client's actual state — neutral about what the server is doing.
      // The "LLM" qualifier disambiguates from `awaiting_user_response`
      // (which means waiting on the human user, not the model).
      // Post-first-byte the StateBar switches to `streaming` because
      // tokens flowing IS observable evidence (REQ-WPV-007).
      //
      // No `(retry N)` suffix here — the StateBar appends a richer
      // `(retry K/N after <reason>)` from `turnRetryContext` (REQ-LRV-001)
      // and the pending bubble does the same; baking the bare attempt
      // count into the description would double up.
      return 'awaiting LLM response...';
    case 'seeded_llm_requesting':
      // Same rationale as `llm_requesting`: defer to
      // `turnRetryContext` for retry surfacing.
      return 'starting...';
    case 'tool_executing': case 'cancelling_tool': {
      if (state.type === 'cancelling_tool') return 'cancelling...';
      const tools = unresolvedTools(state);
      return tools.length === 1 ? `${tools[0]?.name || 'tool'} (pending)` : `${tools.length} tools pending`;
    }
    case 'awaiting_sub_agents': {
      const pending = state.pending.length;
      const completed = state.completed_results.length;
      const total = pending + completed;
      if (completed > 0) return `sub-agents (${completed}/${total} done)`;
      return `waiting for ${pending} sub-agent${pending !== 1 ? 's' : ''}`;
    }
    case 'awaiting_continuation':
      return 'Compacting conversation...';
    case 'cancelling': case 'cancelling_sub_agents':
      return 'cancelling...';
    case 'idle': case 'terminal':
      return 'ready';
    case 'completed':
      return 'completed';
    case 'failed':
      return 'failed';
    case 'provisioning':
      return 'provisioning';
    case 'creation_failed':
      return 'creation failed';
    case 'creation_cancelled':
      return 'creation cancelled';
    case 'handed_off':
      return 'handed off';
    case 'awaiting_task_approval':
      return 'awaiting approval';
    case 'awaiting_user_response':
      // Disambiguated from `llm_requesting`'s "awaiting LLM response":
      // this one is waiting on the *human user* to reply to an
      // agent-posed question. Direct address ("your") makes the
      // expected next action unmistakable.
      return 'awaiting your reply';
    case 'client_decode_error':
      return 'unreadable state';
    case 'error':
      return 'error';
    case 'recoverable_continuation_failure':
      return 'continuation failed';
    case 'awaiting_recovery':
      return 'authenticating...';
    case 'context_exhausted':
      return 'context full';
    default: state satisfies never; return '';
  }
}

export const COMPACT_STATE_LABEL_MAX_CHARS = 14;

const compactStateLabels = {
  awaiting_llm: 'preparing',
  llm_requesting: 'model wait',
  server_overload_retrying: 'model retry',
  seeded_llm_requesting: 'starting',
  tool_executing: 'tools pending',
  awaiting_sub_agents: 'sub-agents',
  awaiting_continuation: 'compacting',
  cancelling: 'cancelling',
  cancelling_tool: 'cancelling',
  cancelling_sub_agents: 'cancelling',
  idle: 'ready',
  terminal: 'completed',
  completed: 'completed',
  failed: 'failed',
  provisioning: 'setting up',
  creation_failed: 'setup failed',
  creation_cancelled: 'setup stopped',
  handed_off: 'handed off',
  awaiting_task_approval: 'needs approval',
  awaiting_user_response: 'your reply',
  client_decode_error: 'unreadable',
  error: 'error',
  recoverable_continuation_failure: 'compact failed',
  awaiting_recovery: 'authenticating',
  context_exhausted: 'context full',
} satisfies Record<ConversationState['type'], string>;

/** Compact label for a bare state kind (no state payload to refine it). */
export function compactStateLabel(type: ConversationState['type']): string {
  return compactStateLabels[type];
}

/** Format whole seconds as a compact duration: `4s`, `1m 4s`, `2m`. */
export function formatElapsed(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return s > 0 ? `${m}m ${s}s` : `${m}m`;
}

export function getCompactStateDescription(state: ConversationState): string {
  if (state.type === 'awaiting_sub_agents') {
    const completed = state.completed_results.length;
    const progress = `agents ${completed}/${state.pending.length + completed}`;
    if (progress.length <= COMPACT_STATE_LABEL_MAX_CHARS) return progress;
  }
  if (state.type === 'tool_executing' && unresolvedTools(state).length === 1) return 'tool pending';
  return compactStateLabels[state.type];
}

function stringOr(value: unknown, fallback: string): string {
  return typeof value === 'string' ? value : fallback;
}

function invalidStateError(message: string): ConversationState {
  return { type: 'client_decode_error', message };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function parseServerOverloadTarget(raw: unknown): ServerOverloadTarget | null {
  if (!isRecord(raw)) return null;
  if (raw['type'] === 'ordinary') return { type: 'ordinary' };
  if (raw['type'] === 'continuation'
    && typeof raw['operation_id'] === 'string'
    && Array.isArray(raw['rejected_tool_calls'])) {
    return {
      type: 'continuation',
      operation_id: raw['operation_id'],
      rejected_tool_calls: raw['rejected_tool_calls'] as ToolCall[],
    };
  }
  return null;
}

function parseServerOverloadPhase(raw: unknown): ServerOverloadPhase | null {
  if (!isRecord(raw)) return null;
  if (raw['type'] === 'in_flight') return { type: 'in_flight' };
  if (raw['type'] === 'waiting' && typeof raw['retry_at'] === 'string') {
    return { type: 'waiting', retry_at: raw['retry_at'] };
  }
  return null;
}

function parseRecoveryResumeTarget(raw: Record<string, unknown>): RecoveryResumeTarget | null {
  if (raw['type'] === 'conversation_turn') return { type: 'conversation_turn' };
  if (raw['type'] === 'continuation_summary' && isRecord(raw['request'])) {
    const request = raw['request'];
    if (typeof request['operation_id'] !== 'string'
      || typeof request['attempt'] !== 'number'
      || !Array.isArray(request['rejected_tool_calls'])) return null;
    return {
      type: 'continuation_summary',
      request: {
        operation_id: request['operation_id'],
        rejected_tool_calls: request['rejected_tool_calls'] as ToolCall[],
        attempt: request['attempt'],
      },
    };
  }
  if (raw['type'] === 'server_overload_retry' && isRecord(raw['retry'])) {
    const retry = raw['retry'];
    const target = parseServerOverloadTarget(retry['target']);
    const phase = parseServerOverloadPhase(retry['phase']);
    if (!target
      || !phase
      || typeof retry['attempt'] !== 'number'
      || typeof retry['started_at'] !== 'string'
      || typeof retry['deadline_at'] !== 'string'
      || typeof retry['logical_request_id'] !== 'string'
      || typeof retry['model_id'] !== 'string') return null;
    return {
      type: 'server_overload_retry',
      retry: {
        target,
        phase,
        attempt: retry['attempt'],
        started_at: retry['started_at'],
        deadline_at: retry['deadline_at'],
        logical_request_id: retry['logical_request_id'],
        model_id: retry['model_id'],
      },
    };
  }
  return null;
}

export function parseConversationState(raw: unknown): ConversationState {
  if (!raw || typeof raw !== 'object') {
    return { type: 'idle' };
  }
  const obj = raw as Record<string, unknown>;
  const phase = parseConversationPhase(obj);
  const occurrence = obj['stop_occurrence'];
  return typeof occurrence === 'string' && occurrence.length > 0
    && canCancelConversationState(phase)
    ? { ...phase, stopOccurrence: occurrence }
    : phase;
}

function parseConversationPhase(obj: Record<string, unknown>): ConversationState {
  const type = obj['type'];
  switch (type) {
    case 'idle':
    case 'awaiting_llm':
    case 'cancelling':
    case 'terminal':
    case 'completed':
      return { type };
    case 'failed':
      return { type, message: stringOr(obj['error'], 'Unknown error') };
    case 'provisioning':
      return { type: 'provisioning', prompt: typeof obj['prompt'] === 'string' ? obj['prompt'] : null };
    case 'creation_failed':
      return {
        type: 'creation_failed',
        message: typeof obj['message'] === 'string'
          ? obj['message']
          : typeof obj['error'] === 'string'
            ? obj['error']
            : null,
        prompt: typeof obj['prompt'] === 'string' ? obj['prompt'] : null,
      };
    case 'creation_cancelled':
      return {
        type: 'creation_cancelled',
        prompt: typeof obj['prompt'] === 'string' ? obj['prompt'] : null,
      };
    case 'llm_requesting':
    case 'awaiting_continuation':
      return { type, attempt: (obj['attempt'] as number) ?? 1 };
    case 'server_overload_retrying': {
      const retry = isRecord(obj['retry']) ? obj['retry'] : obj;
      const publicTarget = retry['target'];
      const target = publicTarget === 'continuation' ? 'continuation' : 'ordinary';
      const phase = isRecord(retry['phase']) ? retry['phase'] : null;
      const retryAtRaw = phase?.['retry_at'] ?? obj['retry_at'];
      const retryAt = typeof retryAtRaw === 'string' ? Date.parse(retryAtRaw) : null;
      return {
        type,
        attempt: typeof retry['attempt'] === 'number' ? retry['attempt'] : 1,
        maxAttempts: typeof obj['max_attempts'] === 'number' ? obj['max_attempts'] : 5,
        retryAt: retryAt !== null && Number.isFinite(retryAt) ? retryAt : null,
        target: target ?? { type: 'ordinary' },
      };
    }
    case 'seeded_llm_requesting': {
      const seed = obj['seed_message_id'];
      if (typeof seed !== 'string' || seed.trim() === '') {
        return invalidStateError('Invalid seeded request state: missing seed message');
      }
      return {
        type: 'seeded_llm_requesting',
        seed_message_id: seed,
        attempt: (obj['attempt'] as number) ?? 1,
      };
    }
    case 'tool_executing':
      return {
        type: 'tool_executing',
        current_tool: obj['current_tool'] as ToolCall,
        remaining_tools: (obj['remaining_tools'] as ToolCall[]) ?? [],
        pending_sub_agents: obj['pending_sub_agents'] as PendingSubAgent[] | undefined,
        assistant_message: obj['assistant_message'] as { message_id: string } | undefined,
        completed_results: obj['completed_results'] as import('./api').ToolRoundState['completed_results'],
      };
    case 'cancelling_tool':
      return {
        type: 'cancelling_tool', tool_use_id: obj['tool_use_id'] as string,
        skipped_tools: (obj['skipped_tools'] as ToolCall[]) ?? [],
        assistant_message: obj['assistant_message'] as { message_id: string } | undefined,
        completed_results: obj['completed_results'] as import('./api').ToolRoundState['completed_results'],
      };
    case 'awaiting_sub_agents':
      return {
        type: 'awaiting_sub_agents',
        pending: (obj['pending'] as PendingSubAgent[]) ?? [],
        completed_results: (obj['completed_results'] as SubAgentResult[]) ?? [],
      };
    case 'cancelling_sub_agents':
      return { type: 'cancelling_sub_agents', pending: (obj['pending'] as PendingSubAgent[]) ?? [] };
    case 'awaiting_task_approval':
      return {
        type: 'awaiting_task_approval',
        title: (obj['title'] as string) ?? '',
        priority: (obj['priority'] as string) ?? '',
        plan: (obj['plan'] as string) ?? '',
      };
    case 'awaiting_user_response': {
      const requestId = obj['request_id'];
      const askMessageId = obj['ask_message_id'];
      return {
        type: 'awaiting_user_response',
        questions: (obj['questions'] as UserQuestion[]) ?? [],
        ...(typeof requestId === 'string' ? { request_id: requestId } : {}),
        ...(typeof askMessageId === 'string' ? { ask_message_id: askMessageId } : {}),
      };
    }
    case 'context_exhausted':
      return {
        type: 'context_exhausted',
        ...(typeof obj['summary'] === 'string' ? { summary: obj['summary'] } : {}),
      };
    case 'recoverable_continuation_failure': {
      const failure = obj['failure'];
      if (!failure || typeof failure !== 'object' || Array.isArray(failure)) {
        return invalidStateError('Invalid recoverable continuation failure');
      }
      const value = failure as Record<string, unknown>;
      const errorKind = value['error_kind'];
      const presentation = typeof errorKind === 'string' ? getErrorPresentation(errorKind as ErrorKind) : undefined;
      if (!presentation || typeof value['message'] !== 'string' || !isRecord(value['request'])) {
        return invalidStateError('Invalid recoverable continuation failure');
      }
      return {
        type: 'recoverable_continuation_failure',
        message: stringOr(value['message'], 'Continuation summary generation failed'),
        error_kind: presentation.kind,
        operation_id: stringOr(
          (value['request'] as Record<string, unknown> | undefined)?.['operation_id'],
          'legacy-continuation-operation',
        ),
        attempt: typeof (value['request'] as Record<string, unknown> | undefined)?.['attempt'] === 'number'
          ? (value['request'] as Record<string, unknown>)['attempt'] as number
          : 1,
      };
    }
    case 'handed_off': {
      const successor = obj['successor_conv_id'];
      if (typeof successor !== 'string' || successor.trim() === '') {
        return invalidStateError('Invalid handed-off state: missing successor conversation');
      }
      return { type: 'handed_off', successor_conv_id: successor };
    }
    case 'error': {
      const errorKind = obj['error_kind'];
      if (typeof errorKind !== 'string' || errorKind.length === 0) {
        return invalidStateError(stringOr(obj['message'], 'Unknown error'));
      }
      const presentation = getErrorPresentation(errorKind as ErrorKind);
      if (!presentation) {
        return invalidStateError(`Unknown error kind: ${errorKind}`);
      }
      return {
        type: 'error',
        message: stringOr(obj['message'], 'Unknown error'),
        error_kind: presentation.kind,
        error: presentation,
      };
    }
    case 'awaiting_recovery': {
      const resume = isRecord(obj['resume'])
        ? parseRecoveryResumeTarget(obj['resume'])
        : null;
      if (!resume) return invalidStateError('Invalid recovery resume target');
      return {
        type: 'awaiting_recovery',
        message: (obj['message'] as string) ?? '',
        recovery_kind: (obj['recovery_kind'] as string) ?? 'credential',
        resume,
      };
    }
    default:
      console.warn(`Unknown conversation state type: ${String(type)}`);
      return invalidStateError(`Unknown state: ${String(type)}`);
  }
}
