import { AlertCircle } from 'lucide-react';
import { useRef, useState, type ReactNode } from 'react';
import type { ErrorKind } from '../generated/ErrorKind';
import type { ErrorPresentation } from '../errorPresentation';
import { CodexResetAction } from './CodexResetAction';

interface ErrorBannerProps {
  message: string;
  error?: ErrorPresentation | undefined;
  onRetry?: (() => void) | undefined;
  onDismiss?: (() => void) | undefined;
  /** Identity of the errored conversation; scopes the reset action to it. */
  conversationId?: string | undefined;
  /** Counts user sends/dismissals on this conversation; any change since this
   * banner mounted means the user already acted, so a redemption must not resume. */
  userActionSeq?: { readonly current: number } | undefined;
  /** Another advertised plan serving the conversation's model, offered for quota/rate-limit/auth errors. */
  planSwitch?: { model: string; plan: string; onSwitch: () => void | Promise<void> } | undefined;
}

const PLAN_SWITCH_ERROR_KINDS: ReadonlySet<ErrorKind> = new Set<ErrorKind>(['auth', 'rate_limit', 'usage_limit_reached']);

/**
 * Parse and humanize an error message from the backend.
 * The backend often returns JSON-formatted error strings.
 *
 * For `usage_limit_reached` the backend already supplies a plan-aware
 * string that mirrors codex CLI's `UsageLimitReachedError::fmt`
 * verbatim — including the upgrade / usage-page URLs and the reset
 * time. We pass it through unmodified and let `linkify` turn the URLs
 * into anchors at render time.
 */
function humanizeError(
  message: string,
  errorKind?: ErrorKind,
): { title: string; details: string | null } {
  if (errorKind === 'usage_limit_reached') {
    return { title: 'Usage limit reached', details: message };
  }

  if (errorKind === 'invalid_response') {
    return {
      title: 'Malformed response',
      details:
        'The provider returned a response we could not parse. This is usually temporary — retry.',
    };
  }

  if (errorKind === 'prompt_rejected') {
    return {
      title: 'Prompt rejected',
      details:
        'The provider rejected the assembled prompt. Revise your next message or retry with “continue” to keep working in this conversation.',
    };
  }

  // Try to parse as JSON (backend often wraps errors)
  try {
    const parsed = JSON.parse(message);

    // Anthropic-style error
    if (parsed.type === 'error' && parsed.error) {
      const errorType = parsed.error.type || 'unknown_error';
      const errorMsg = parsed.error.message || 'An error occurred';

      const titles: Record<string, string> = {
        api_error: 'API Error',
        rate_limit_error: 'Rate Limited',
        overloaded_error: 'Service Overloaded',
        invalid_request_error: 'Invalid Request',
        authentication_error: 'Authentication Failed',
      };

      return {
        title: titles[errorType] || 'Server Error',
        details: errorMsg,
      };
    }

    if (parsed.message) {
      return { title: 'Error', details: parsed.message };
    }
  } catch {
    // Not JSON, use as-is
  }

  if (message.includes('Internal server error')) {
    return {
      title: 'Server Error',
      details: 'The AI service encountered an internal error. This is usually temporary.',
    };
  }

  if (message.includes('rate limit') || message.includes('Rate limit')) {
    return {
      title: 'Rate Limited',
      details: 'Too many requests. Please wait a moment before retrying.',
    };
  }

  if (message.includes('timeout') || message.includes('Timeout')) {
    return {
      title: 'Request Timeout',
      details: 'The request took too long to complete.',
    };
  }

  return {
    title: 'Error',
    details: message,
  };
}

// Split a string on http/https URLs and return an array of strings and
// anchor elements. Keeps trailing punctuation outside the link — codex
// CLI's strings end sentences with URLs ("…purchase more credits.") and
// a greedy match would swallow the period into the href.
const URL_RE = /(https?:\/\/[^\s)\]<>]+[^\s)\].,;:!?<>])/g;

function linkify(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  for (const match of text.matchAll(URL_RE)) {
    const start = match.index ?? 0;
    if (start > last) out.push(text.slice(last, start));
    const url = match[0];
    out.push(
      <a key={`${start}-${url}`} href={url} target="_blank" rel="noopener noreferrer">
        {url}
      </a>,
    );
    last = start + url.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

export function ErrorBanner({ message, error, onRetry, onDismiss, conversationId, userActionSeq, planSwitch }: ErrorBannerProps) {
  const errorKind = error?.kind;
  const [switchingPlan, setSwitchingPlan] = useState(false);
  const offeredPlanSwitch = planSwitch && errorKind && PLAN_SWITCH_ERROR_KINDS.has(errorKind) ? planSwitch : undefined;
  const handlePlanSwitch = async () => {
    if (!offeredPlanSwitch || switchingPlan) return;
    actedRef.current = true;
    setSwitchingPlan(true);
    try {
      await offeredPlanSwitch.onSwitch();
    } catch {
      // The upgrade path reports its own failure.
    } finally {
      setSwitchingPlan(false);
    }
  };
  const canUserResume = (error?.can_user_resume ?? false) && !!onRetry && !!onDismiss;
  const actedRef = useRef(false);
  const actionSeqAtMountRef = useRef(userActionSeq?.current ?? 0);
  const handleRetry = () => {
    actedRef.current = true;
    onRetry?.();
  };
  const handleDismiss = () => {
    actedRef.current = true;
    onDismiss?.();
  };
  const resumeAfterRedemption = () => {
    if (actedRef.current) return;
    if (userActionSeq && userActionSeq.current !== actionSeqAtMountRef.current) return;
    actedRef.current = true;
    onRetry?.();
  };

  const { title, details } = humanizeError(message, errorKind);
  const displayTitle = title;

  return (
    <div className="error-input-area">
      {/* Error body — mirrors the conversation area */}
      <div className="error-body">
        <div className="error-body-icon">
          <AlertCircle size={20} />
        </div>
        <div className="error-body-content">
          <div className="error-body-title">{displayTitle}</div>
          {details && <div className="error-body-details">{linkify(details)}</div>}
          {canUserResume && errorKind === 'usage_limit_reached' && (
            <CodexResetAction key={conversationId} surface="error" onRedeemed={resumeAfterRedemption} />
          )}
        </div>
      </div>

      {/* Retry bar — mirrors the input actions bar */}
      <div className="error-action-bar">
        {offeredPlanSwitch && (
          <button className="error-retry-btn error-plan-switch-btn" onClick={() => void handlePlanSwitch()} disabled={switchingPlan}>
            Switch to {offeredPlanSwitch.model} via {offeredPlanSwitch.plan}
          </button>
        )}
        {canUserResume ? (
          <>
            <button className="error-retry-btn" onClick={handleRetry}>
              ↺ Retry — sends &ldquo;continue&rdquo;
            </button>
            {/* Dismiss returns the conversation to Idle. Offered only for
                resumable errors: a non-resumable error is a dead end (no Idle
                to return to), and the server rejects DismissError for it. */}
            <button className="error-dismiss-btn" onClick={handleDismiss} title="Dismiss error">
              Dismiss
            </button>
          </>
        ) : (
          <span className="error-action-hint">
            {errorKind === 'auth'
              ? 'Refresh or fix authentication, then retry to continue this conversation.'
              : 'Start a new conversation to continue.'}
          </span>
        )}
      </div>
    </div>
  );
}
