import { useEffect, useRef, useState } from 'react';
import { api } from '../api';
import type { ConnectivityCheckResponse } from '../generated/ConnectivityCheckResponse';
import './ConnectivityRecheck.css';

export const RECHECK_INTERVAL_MS = 5_000;
/** 10 minutes of background checks at {@link RECHECK_INTERVAL_MS}. */
export const MAX_BACKGROUND_CHECKS = 120;

interface ConnectivityRecheckProps {
  plan: string;
  /** Resumes the conversation; the caller owns the once-only guards. */
  onResume: () => void;
  /** True once the user acted on the banner, so checking must stop. */
  isStale: () => boolean;
}

type Polling = 'active' | 'stopped' | 'off';

function formatTime(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

async function check(plan: string): Promise<ConnectivityCheckResponse | null> {
  try {
    return await api.checkPlanConnectivity(plan);
  } catch {
    return null;
  }
}

export function ConnectivityRecheck({ plan, onResume, isStale }: ConnectivityRecheckProps) {
  const [polling, setPolling] = useState<Polling>('active');
  const [uncheckedAt, setUncheckedAt] = useState<string | null>(null);
  const [restored, setRestored] = useState(false);
  const [checking, setChecking] = useState(false);
  const onResumeRef = useRef(onResume);
  const isStaleRef = useRef(isStale);
  const stoppedRef = useRef(false);
  useEffect(() => {
    onResumeRef.current = onResume;
    isStaleRef.current = isStale;
  }, [onResume, isStale]);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let removeFocusListener: (() => void) | null = null;
    let checks = 0;
    stoppedRef.current = false;

    const halted = () => cancelled || stoppedRef.current || isStaleRef.current();
    const tick = async () => {
      if (halted()) {
        if (!cancelled) setPolling('off');
        return;
      }
      checks += 1;
      const result = await check(plan);
      if (halted()) {
        if (!cancelled) setPolling('off');
        return;
      }
      if (result?.status === 'reachable') {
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
      if (result?.status === 'not_configured') {
        stoppedRef.current = true;
        setPolling('off');
        return;
      }
      if (result?.status === 'unreachable') setUncheckedAt(formatTime(new Date()));
      if (checks >= MAX_BACKGROUND_CHECKS) {
        setPolling('stopped');
        return;
      }
      timer = setTimeout(() => void tick(), RECHECK_INTERVAL_MS);
    };
    timer = setTimeout(() => void tick(), RECHECK_INTERVAL_MS);

    return () => {
      cancelled = true;
      clearTimeout(timer);
      removeFocusListener?.();
    };
  }, [plan]);

  const handleCheck = async () => {
    if (checking) return;
    setChecking(true);
    const result = await check(plan);
    setChecking(false);
    if (result?.status === 'reachable') {
      onResumeRef.current();
    } else if (result?.status === 'unreachable') {
      setUncheckedAt(formatTime(new Date()));
    } else if (result?.status === 'not_configured') {
      stoppedRef.current = true;
      setPolling('off');
    }
  };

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
      <span className="connectivity-recheck__status" role="status">
        {restored ? (
          <span>
            <span className="connectivity-recheck__ok">✓</span> Connection restored
          </span>
        ) : (
          <>
            {uncheckedAt && (
              <span>
                <span className="connectivity-recheck__fail">✗</span> Still unreachable · checked {uncheckedAt}
              </span>
            )}
            {polling === 'active' && (
              <span className="connectivity-recheck__muted">… Checking again every 5s</span>
            )}
            {polling === 'stopped' && (
              <span className="connectivity-recheck__muted">Stopped checking automatically</span>
            )}
          </>
        )}
      </span>
    </div>
  );
}
