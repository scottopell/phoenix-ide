import { useEffect, useRef, useState } from 'react';
import { api, NotFoundError } from '../api';
import type { ConnectivityCheckResponse } from '../generated/ConnectivityCheckResponse';
import './ConnectivityRecheck.css';

export const RECHECK_INTERVAL_MS = 5_000;
export const BACKGROUND_CHECK_WINDOW_MS = 10 * 60_000;

interface ConnectivityRecheckProps {
  plan: string;
  /** Automatic resume; the caller owns the once-only and user-acted guards. */
  onResume: () => void;
  /** Resume after the user's own click; false when this banner already retried. */
  onRetryNow: () => boolean;
  /** True once the user acted on the banner, so checking must stop. */
  isStale: () => boolean;
  /** Called as a manual check starts; the returned probe reports whether
   * the user has done nothing since. */
  beginManualCheck: () => () => boolean;
}

type CheckResult = ConnectivityCheckResponse | { status: 'unknown_plan' } | { status: 'failed' };
type Polling = 'active' | 'stopped' | 'off';
type LastResult = { kind: 'unreachable' | 'failed'; at: string } | null;

function formatTime(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

async function check(plan: string): Promise<CheckResult> {
  try {
    return await api.checkPlanConnectivity(plan);
  } catch (error) {
    return error instanceof NotFoundError ? { status: 'unknown_plan' } : { status: 'failed' };
  }
}

/** The plan cannot be checked at all, so the control disappears. */
const uncheckable = (result: CheckResult) =>
  result.status === 'not_configured' || result.status === 'unknown_plan';

export function ConnectivityRecheck({ plan, onResume, onRetryNow, isStale, beginManualCheck }: ConnectivityRecheckProps) {
  const [polling, setPolling] = useState<Polling>('active');
  const [last, setLast] = useState<LastResult>(null);
  const [restored, setRestored] = useState(false);
  const [checking, setChecking] = useState(false);
  const [hidden, setHidden] = useState(false);
  // Outcome of the user's last click, announced to assistive tech.
  const [manualOutcome, setManualOutcome] = useState('');
  const [reachableUnsent, setReachableUnsent] = useState(false);
  const onResumeRef = useRef(onResume);
  const onRetryNowRef = useRef(onRetryNow);
  const isStaleRef = useRef(isStale);
  const stoppedRef = useRef(false);
  const mountedRef = useRef(false);
  useEffect(() => {
    onResumeRef.current = onResume;
    onRetryNowRef.current = onRetryNow;
    isStaleRef.current = isStale;
  }, [onResume, onRetryNow, isStale]);

  const record = (result: CheckResult) => {
    if (result.status === 'unreachable' || result.status === 'failed') {
      setLast({ kind: result.status, at: formatTime(new Date()) });
    }
  };

  useEffect(() => {
    mountedRef.current = true;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let removeFocusListener: (() => void) | null = null;
    const deadline = Date.now() + BACKGROUND_CHECK_WINDOW_MS;
    stoppedRef.current = false;

    const halted = () => cancelled || stoppedRef.current || isStaleRef.current();
    // A suspended timer (e.g. a sleeping laptop) can fire long after the window.
    const expired = () => Date.now() > deadline;
    const tick = async () => {
      if (halted()) {
        if (!cancelled) setPolling('off');
        return;
      }
      if (expired()) {
        setPolling('stopped');
        return;
      }
      const result = await check(plan);
      if (halted()) {
        if (!cancelled) setPolling('off');
        return;
      }
      if (expired()) {
        setPolling('stopped');
        return;
      }
      if (result.status === 'reachable') {
        stoppedRef.current = true;
        setPolling('off');
        if (document.hasFocus()) {
          onResumeRef.current();
          return;
        }
        setRestored(true);
        const onFocus = () => {
          removeFocusListener?.();
          removeFocusListener = null;
          onResumeRef.current();
        };
        window.addEventListener('focus', onFocus);
        removeFocusListener = () => window.removeEventListener('focus', onFocus);
        return;
      }
      if (uncheckable(result)) {
        stoppedRef.current = true;
        setHidden(true);
        return;
      }
      record(result);
      if (Date.now() + RECHECK_INTERVAL_MS > deadline) {
        setPolling('stopped');
        return;
      }
      timer = setTimeout(() => void tick(), RECHECK_INTERVAL_MS);
    };
    timer = setTimeout(() => void tick(), RECHECK_INTERVAL_MS);

    return () => {
      cancelled = true;
      mountedRef.current = false;
      clearTimeout(timer);
      removeFocusListener?.();
    };
  }, [plan]);

  const handleCheck = async () => {
    if (checking) return;
    const stillCurrent = beginManualCheck();
    setChecking(true);
    const result = await check(plan);
    // The banner may have unmounted (conversation or plan switched) meanwhile.
    if (!mountedRef.current) return;
    setChecking(false);
    if (!stillCurrent()) return;
    if (result.status === 'reachable') {
      if (!onRetryNowRef.current()) {
        setReachableUnsent(true);
        setManualOutcome('Plan is reachable. Use Retry to continue.');
      }
    } else if (uncheckable(result)) {
      stoppedRef.current = true;
      setHidden(true);
    } else {
      record(result);
      setManualOutcome(result.status === 'unreachable' ? 'Plan is still unreachable.' : 'Connection check failed.');
    }
  };

  if (hidden) return null;

  return (
    <div className="connectivity-recheck">
      <button
        type="button"
        className="error-dismiss-btn error-recovery-btn"
        onClick={() => void handleCheck()}
        disabled={checking}
      >
        {checking ? 'Checking connection…' : 'Check connection & retry'}
      </button>
      <span className="connectivity-recheck__status">
        {reachableUnsent && (
          <span>
            <span className="connectivity-recheck__ok" aria-hidden="true">✓</span> Reachable · use Retry
          </span>
        )}
        {!restored && !reachableUnsent && last && (
          <span>
            <span className="connectivity-recheck__fail" aria-hidden="true">✗</span>{' '}
            {last.kind === 'unreachable' ? 'Still unreachable' : 'Check failed'} · checked {last.at}
          </span>
        )}
        {!restored && polling === 'active' && (
          <span className="connectivity-recheck__muted">… Checking again every 5s</span>
        )}
        {/* Only state transitions are announced, not each timestamped check. */}
        <span role="status">
          {restored && (
            <span>
              <span className="connectivity-recheck__ok" aria-hidden="true">✓</span> Connection restored
            </span>
          )}
          {!restored && polling === 'stopped' && (
            <span className="connectivity-recheck__muted">Stopped checking automatically</span>
          )}
        </span>
      </span>
      <span className="connectivity-recheck__announce" role="status">{manualOutcome}</span>
    </div>
  );
}
