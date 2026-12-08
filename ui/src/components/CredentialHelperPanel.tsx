import { useEffect, useRef, useState, type ReactNode } from 'react';
import { credentialHelperRunUrl } from '../api';
import './CredentialHelperPanel.css';

const URL_RE = /https?:\/\/[^\s)>\]]+/g;

function linkifyLine(line: string): ReactNode {
  const parts: ReactNode[] = [];
  let last = 0;
  for (const match of line.matchAll(URL_RE)) {
    const idx = match.index!;
    if (idx > last) parts.push(line.slice(last, idx));
    parts.push(
      <a key={idx} href={match[0]} target="_blank" rel="noopener noreferrer" className="auth-strip-link">
        {match[0]}
      </a>
    );
    last = idx + match[0].length;
  }
  if (last < line.length) parts.push(line.slice(last));
  return parts.length > 1 ? parts : line;
}

interface CredentialHelperPanelProps {
  /** When true, connects to the SSE endpoint and runs the helper */
  active: boolean;
  /** Called when the user explicitly dismisses after completion/error */
  onDismiss: () => void;
  /** Helper access plan to run; omitted when only one helper plan exists. */
  plan?: string | undefined;
  /** Called once per panel instance when the helper completes. */
  onComplete?: (() => void) | undefined;
}

type StripState = 'connecting' | 'running' | 'complete' | 'error' | 'retrying';

interface ErrorInfo {
  exit_code: number | null;
  stderr: string;
  connectivityMessage: string | null;
}

const MAX_RETRIES = 3;

export function CredentialHelperPanel(props: CredentialHelperPanelProps) {
  return <CredentialHelperPanelInstance key={props.plan} {...props} />;
}

function CredentialHelperPanelInstance({ active, onDismiss, plan, onComplete }: CredentialHelperPanelProps) {
  const [lines, setLines] = useState<string[]>([]);
  const [stripState, setStripState] = useState<StripState>('connecting');
  const [errorInfo, setErrorInfo] = useState<ErrorInfo | null>(null);
  const [expanded, setExpanded] = useState(true);
  const [retryDisplay, setRetryDisplay] = useState(0);
  // Bumping this triggers the effect to reconnect. The retry button and
  // auto-retry timer both use this instead of calling a loose function.
  const [connectEpoch, setConnectEpoch] = useState(0);
  const outputRef = useRef<HTMLDivElement>(null);
  const doneRef = useRef(false);
  const retryCountRef = useRef(0);
  const retryTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const onCompleteRef = useRef(onComplete);
  const completedRef = useRef(false);
  useEffect(() => {
    onCompleteRef.current = onComplete;
  }, [onComplete]);

  useEffect(() => {
    if (!active) {
      setLines([]);
      setStripState('connecting');
      setErrorInfo(null);
      setExpanded(true);
      doneRef.current = false;
      retryCountRef.current = 0;
      setRetryDisplay(0);
      return;
    }

    const es = new EventSource(credentialHelperRunUrl(plan));
    doneRef.current = false;

    es.addEventListener('message', (event) => {
      try {
        const data = JSON.parse(event.data);
        if (data.type === 'line') {
          setStripState('running');
          setLines(prev => [...prev, data.text]);
        } else if (data.type === 'complete') {
          doneRef.current = true;
          retryCountRef.current = 0;
          setRetryDisplay(0);
          setStripState('complete');
          setExpanded(false);
          es.close();
          if (!completedRef.current) {
            completedRef.current = true;
            onCompleteRef.current?.();
          }
        } else if (data.type === 'error') {
          doneRef.current = true;
          es.close();
          const connectivityMessage =
            typeof data.connectivity_message === 'string' ? data.connectivity_message : null;
          if (connectivityMessage === null && retryCountRef.current < MAX_RETRIES) {
            retryCountRef.current += 1;
            setRetryDisplay(retryCountRef.current);
            setLines([]);
            setStripState('retrying');
            retryTimerRef.current = setTimeout(() => {
              setConnectEpoch(e => e + 1);
            }, 2000);
          } else {
            setStripState('error');
            setErrorInfo({
              exit_code: data.exit_code ?? null,
              stderr: data.stderr ?? '',
              connectivityMessage,
            });
          }
        }
      } catch {
        // ignore parse errors
      }
    });

    es.onerror = () => {
      if (!doneRef.current) {
        es.close();
        if (retryCountRef.current < MAX_RETRIES) {
          retryCountRef.current += 1;
          setRetryDisplay(retryCountRef.current);
          setLines([]);
          setStripState('retrying');
          retryTimerRef.current = setTimeout(() => {
            setConnectEpoch(e => e + 1);
          }, 2000);
        } else {
          setStripState('error');
          setErrorInfo({ exit_code: null, stderr: 'Connection to server lost.', connectivityMessage: null });
        }
      } else {
        es.close();
      }
    };

    return () => {
      es.close();
      if (retryTimerRef.current) {
        clearTimeout(retryTimerRef.current);
        retryTimerRef.current = null;
      }
    };
  }, [active, connectEpoch, plan]);

  // Auto-scroll output
  useEffect(() => {
    if (outputRef.current) {
      outputRef.current.scrollTop = outputRef.current.scrollHeight;
    }
  }, [lines]);

  if (!active && stripState === 'connecting') {
    return null;
  }

  const stateIndicator = {
    connecting: { symbol: '...', label: 'Connecting', className: 'running' },
    running:    { symbol: '...', label: 'Authenticating', className: 'running' },
    retrying:   { symbol: '...', label: `Retrying (${retryDisplay}/${MAX_RETRIES})...`, className: 'running' },
    complete:   { symbol: '\u2713', label: 'Authenticated', className: 'valid' },
    error:      { symbol: '\u2717', label: 'Auth failed', className: 'error' },
  }[stripState];

  return (
    <div className={`auth-strip ${stateIndicator.className}${expanded ? ' expanded' : ''}`}>
      <button
        className="auth-strip-header"
        onClick={() => setExpanded(!expanded)}
        type="button"
      >
        <span className="auth-strip-indicator">{stateIndicator.symbol}</span>
        <span className="auth-strip-label">{stateIndicator.label}{plan ? ` (${plan})` : ''}</span>
        <span className="auth-strip-chevron">{expanded ? '\u25B4' : '\u25BE'}</span>
        {(stripState === 'complete' || stripState === 'error') && (
          <span
            className="auth-strip-dismiss"
            role="button"
            tabIndex={0}
            onClick={(e) => { e.stopPropagation(); onDismiss(); }}
            onKeyDown={(e) => { if (e.key === 'Enter') { e.stopPropagation(); onDismiss(); } }}
          >
            dismiss
          </span>
        )}
      </button>
      {expanded && (
        <div className="auth-strip-body">
          {lines.length > 0 && (
            <div className="auth-strip-output" ref={outputRef}>
              {lines.map((line, i) => (
                <div key={i} className="auth-strip-line">
                  {line ? linkifyLine(line) : '\u00a0'}
                </div>
              ))}
            </div>
          )}
          {stripState === 'error' && errorInfo && (
            <div className="auth-strip-error">
              {errorInfo.connectivityMessage && (
                <div className="auth-strip-connectivity" role="alert">
                  {errorInfo.connectivityMessage}
                </div>
              )}
              {errorInfo.exit_code !== null && (
                <div>Exit code: {errorInfo.exit_code}</div>
              )}
              {errorInfo.stderr && (
                <pre className="auth-strip-stderr">{errorInfo.stderr}</pre>
              )}
              <button
                className="auth-strip-retry"
                type="button"
                onClick={() => {
                  retryCountRef.current = 0;
                  setRetryDisplay(0);
                  setLines([]);
                  setErrorInfo(null);
                  setStripState('connecting');
                  setConnectEpoch(e => e + 1);
                }}
              >
                Retry
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
