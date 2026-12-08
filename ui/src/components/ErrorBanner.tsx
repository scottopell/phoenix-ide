import { AlertCircle } from 'lucide-react';
import { lazy, Suspense, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { refreshModels } from '../modelsPoller';
import type { AccessPlanInfo } from '../api';
import type { ErrorKind } from '../generated/ErrorKind';
import type { ErrorPresentation } from '../errorPresentation';
import { CodexResetAction } from './CodexResetAction';
import { ConnectivityRecheck } from './ConnectivityRecheck';
import './ErrorBanner.css';

const CodexLoginPanel = lazy(() =>
  import('./CodexLoginPanel').then((module) => ({ default: module.CodexLoginPanel })),
);
const CredentialHelperPanel = lazy(() =>
  import('./CredentialHelperPanel').then((module) => ({ default: module.CredentialHelperPanel })),
);

interface ErrorBannerProps {
  message: string;
  error?: ErrorPresentation | undefined;
  onRetry?: (() => void) | undefined;
  onDismiss?: (() => void) | undefined;
  /** Identity of the errored conversation; scopes the reset action to it. */
  conversationId?: string | undefined;
  /** Counts user sends/dismissals on this conversation; any change since this
   * banner mounted means the user already acted, so a recovery must not resume. */
  userActionSeq?: { readonly current: number } | undefined;
  accessPlan?: { name: string; authKind?: AccessPlanInfo['auth_kind'] | undefined } | undefined;
  planSwitch?: { plans: readonly string[]; onSwitch: (plan: string) => Promise<void> } | undefined;
}

const PLAN_SWITCH_ERROR_KINDS: ReadonlySet<ErrorKind> = new Set<ErrorKind>([
  'auth',
  'rate_limit',
  'usage_limit_reached',
  'connectivity_unavailable',
]);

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
  if (errorKind === 'auth') {
    return { title: 'Authentication failed', details: message.replace(/^Authentication failed(?::\s*|$)/, '') };
  }
  if (errorKind === 'usage_limit_reached') {
    return { title: 'Usage limit reached', details: message };
  }
  if (errorKind === 'connectivity_unavailable') {
    return { title: "Can't reach access plan", details: message };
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

export function ErrorBanner({ message, error, onRetry, onDismiss, conversationId, userActionSeq, accessPlan, planSwitch }: ErrorBannerProps) {
  const errorKind = error?.kind;
  const [switchingPlan, setSwitchingPlan] = useState<string | null>(null);
  const [signInOpen, setSignInOpen] = useState(false);
  const signInId = useId();
  const signInTrigger = useRef<HTMLButtonElement>(null);
  const signInPanel = useRef<HTMLDivElement>(null);
  const canUserResume = (error?.can_user_resume ?? false) && !!onRetry && !!onDismiss;
  const showAccessPlan = errorKind !== undefined && PLAN_SWITCH_ERROR_KINDS.has(errorKind);
  const alternatives = canUserResume && showAccessPlan ? planSwitch?.plans ?? [] : [];
  const signInKind = canUserResume && errorKind === 'auth' ? accessPlan?.authKind : undefined;
  const canSignIn = signInKind === 'codex_oauth' || signInKind === 'helper';
  useEffect(() => {
    if (canSignIn && signInOpen) signInPanel.current?.focus();
  }, [canSignIn, signInOpen]);
  const handlePlanSwitch = async (plan: string) => {
    if (!planSwitch || switchingPlan) return;
    actedRef.current = true;
    actionCountRef.current += 1;
    setSwitchingPlan(plan);
    setSignInOpen(false);
    try {
      await planSwitch.onSwitch(plan);
    } catch {
      // The upgrade path reports its own failure.
    } finally {
      setSwitchingPlan(null);
    }
  };
  const closeSignIn = () => {
    setSignInOpen(false);
    void refreshModels().catch(() => {});
    signInTrigger.current?.focus();
  };
  const actedRef = useRef(false);
  // Counts Retry, Dismiss and plan-switch clicks on this banner.
  const actionCountRef = useRef(0);
  const actionSeqAtMountRef = useRef(userActionSeq?.current ?? 0);
  // Set once this banner has sent its "continue", by any path.
  const retriedRef = useRef(false);
  const handleRetry = () => {
    actedRef.current = true;
    actionCountRef.current += 1;
    retriedRef.current = true;
    onRetry?.();
  };
  const handleDismiss = () => {
    actedRef.current = true;
    actionCountRef.current += 1;
    onDismiss?.();
  };
  const userAlreadyActed = () =>
    actedRef.current || (!!userActionSeq && userActionSeq.current !== actionSeqAtMountRef.current);
  const resumeAfterRecovery = () => {
    if (userAlreadyActed()) return;
    handleRetry();
  };
  // A user's own check click may follow an earlier plan switch, so only an
  // earlier retry from this banner suppresses it.
  const retryAfterCheck = () => {
    if (retriedRef.current) return false;
    handleRetry();
    return true;
  };
  // A manual check's result is dropped if the user acted after it started.
  const beginManualCheck = () => {
    const count = actionCountRef.current;
    const seq = userActionSeq?.current;
    return () => count === actionCountRef.current && seq === userActionSeq?.current;
  };
  const recheckPlan = canUserResume && errorKind === 'connectivity_unavailable' ? accessPlan?.name : undefined;

  const { title, details } = humanizeError(message, errorKind);
  const switchButton = (plan: string) => (
    <button
      key={plan}
      type="button"
      className="error-dismiss-btn error-recovery-btn"
      onClick={() => void handlePlanSwitch(plan)}
      disabled={switchingPlan !== null}
    >
      {switchingPlan === plan ? `Switching to ${plan}…` : `Switch to ${plan}`}
    </button>
  );

  return (
    <div className="error-input-area">
      {/* Error body — mirrors the conversation area */}
      <div className="error-body">
        <div className="error-body-icon">
          <AlertCircle size={20} />
        </div>
        <div className="error-body-content">
          <div className="error-body-title">{title}</div>
          {showAccessPlan && accessPlan && (
            <div className="error-access-plan">Access plan <strong>{accessPlan.name}</strong></div>
          )}
          {details && <div className="error-body-details">{linkify(details)}</div>}
          {canUserResume && errorKind === 'usage_limit_reached' && (
            <CodexResetAction key={conversationId} surface="error" onRedeemed={resumeAfterRecovery} />
          )}
        </div>
      </div>

      {canSignIn && signInOpen && (
        <div id={signInId} className="error-sign-in" ref={signInPanel} tabIndex={-1} role="region" aria-label={`Sign in for ${accessPlan?.name}`}>
          <div className="error-sign-in__hint">Continues automatically after sign-in.</div>
          <Suspense fallback={<span role="status">Loading sign-in…</span>}>
            {signInKind === 'codex_oauth' ? (
              <CodexLoginPanel onDismiss={closeSignIn} onSignedIn={resumeAfterRecovery} />
            ) : (
              <CredentialHelperPanel
                active
                plan={accessPlan?.name}
                onDismiss={closeSignIn}
                onComplete={resumeAfterRecovery}
              />
            )}
          </Suspense>
        </div>
      )}
      {/* Retry bar — mirrors the input actions bar */}
      <div className="error-action-bar">
        {canUserResume ? (
          <>
            <button className="error-retry-btn" onClick={handleRetry} disabled={switchingPlan !== null}>
              ↺ Retry — sends &ldquo;continue&rdquo;
            </button>
            {/* Dismiss returns the conversation to Idle. Offered only for
                resumable errors: a non-resumable error is a dead end (no Idle
                to return to), and the server rejects DismissError for it. */}
            <button className="error-dismiss-btn error-dismiss-action" onClick={handleDismiss} disabled={switchingPlan !== null} title="Dismiss error">
              Dismiss
            </button>
            {(canSignIn || alternatives.length > 0 || recheckPlan) && (
              <div className="error-recovery-actions">
                {recheckPlan && (
                  <ConnectivityRecheck plan={recheckPlan} onResume={resumeAfterRecovery} onRetryNow={retryAfterCheck} beginManualCheck={beginManualCheck} isStale={userAlreadyActed} />
                )}
                {canSignIn && (
                  <button
                    ref={signInTrigger}
                    type="button"
                    className="error-dismiss-btn error-recovery-btn"
                    aria-expanded={signInOpen}
                    aria-controls={signInOpen ? signInId : undefined}
                    onClick={() => setSignInOpen((open) => !open)}
                    disabled={switchingPlan !== null}
                  >
                    {signInKind === 'codex_oauth' ? 'Sign in with Codex' : 'Run sign-in helper'}
                  </button>
                )}
                {alternatives.length === 1 && alternatives.map(switchButton)}
                {alternatives.length > 1 && (
                  <details className="error-plan-switch">
                    <summary className="error-dismiss-btn error-recovery-btn">Switch access plan</summary>
                    <div className="error-plan-switch__options">{alternatives.map(switchButton)}</div>
                  </details>
                )}
              </div>
            )}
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
