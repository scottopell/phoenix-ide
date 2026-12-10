import { llmAttemptReasonText, type SubAgentActivityView } from '../conversation/atom';
import { compactStateLabel, formatElapsed } from '../utils';

/** One-line live status for a pending sub-agent card:
 *  - backing off:      `retry 2/3 server error in 3s`
 *  - retry in flight:  `attempt 2/3 (server error) · 4m 10s`
 *  - reconnecting:     `reconnecting · gives up in 9m 12s`
 *  - running a tool:   `running bash · 12s`
 *  - otherwise:        `model wait · 42s` (compact phase + time in phase)
 *  Specs: `specs/llm-retry-visibility/` REQ-LRV-004. */
export function formatSubAgentLiveStatus(activity: SubAgentActivityView, nowMs: number): string {
  const { retry, reconnect } = activity;
  if (reconnect && Number.isFinite(reconnect.deadlineAt)) {
    if (nowMs < reconnect.deadlineAt) {
      return `reconnecting · gives up in ${formatElapsed(Math.ceil((reconnect.deadlineAt - nowMs) / 1000))}`;
    }
    return 'reconnecting · giving up';
  }
  if (retry && Number.isFinite(retry.retryAt)) {
    const attempt = `${retry.attempt}/${retry.maxAttempts}`;
    const reason = llmAttemptReasonText(retry.reason);
    if (nowMs < retry.retryAt) {
      return `retry ${attempt} ${reason} in ${formatElapsed(Math.ceil((retry.retryAt - nowMs) / 1000))}`;
    }
    return `attempt ${attempt} (${reason}) · ${formatElapsed(Math.floor((nowMs - retry.retryAt) / 1000))}`;
  }
  const phase = activity.tool ? `running ${activity.tool}` : compactStateLabel(activity.state);
  if (!Number.isFinite(activity.stateUpdatedAt)) return phase;
  return `${phase} · ${formatElapsed(Math.max(0, Math.floor((nowMs - activity.stateUpdatedAt) / 1000)))}`;
}
