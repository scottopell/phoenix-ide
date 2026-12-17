import { useEffect, useRef, useState } from 'react';
import { api } from '../api';
import { useIsCompactLayout } from '../hooks';
import { subscribeCloseSnapshotChanged } from '../notifications';
import './WorkActions.css';

interface WorkControlBarProps {
  mutationEnabled?: boolean;
  conversationId: string;
  convModeLabel: string | undefined;
  phaseType: string;
  continuedInConvId: string | null | undefined;
  onCloseCompleted?: () => void;
}

type CloseActionKind = 'clean_up' | 'abandon';

function InfoHint({ text }: { text: string }) {
  return (
    <details className="work-actions-info-hint">
      <summary aria-label={text} title={text}>ⓘ</summary>
      <span role="tooltip">{text}</span>
    </details>
  );
}

function CloseConversationButton({
  kind,
  variant,
  primary = false,
  busy = false,
  disabled,
  onClick,
}: {
  kind: CloseActionKind;
  variant: 'mobile-hero' | 'mobile-menu' | 'desktop';
  primary?: boolean;
  busy?: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  const cleanUp = kind === 'clean_up';
  const label = busy ? 'Closing…' : 'Close conversation';
  if (variant === 'desktop') {
    return (
      <div className="desktop-work-actions-terminal">
        <button
          className={`work-actions-btn ${cleanUp ? 'work-actions-clean-up' : 'work-actions-abandon'}${primary ? ' work-actions-btn--primary' : ''}`}
          data-testid={cleanUp ? 'clean-up-button' : 'abandon-button'}
          aria-label="Close conversation"
          disabled={disabled}
          onClick={onClick}
        >{label}</button>
        <InfoHint text="Closes this conversation. If Phoenix reports blockers, resolve them and retry Close." />
      </div>
    );
  }
  return (
    <button
      type="button"
      className={`mobile-work-action ${cleanUp ? 'mobile-work-action--cleanup' : 'mobile-work-action--danger'}${variant === 'mobile-hero' ? ' mobile-work-action--hero' : ''}`}
      aria-label="Close conversation"
      disabled={disabled}
      onClick={onClick}
    >{label}</button>
  );
}

const eligibleModes = new Set(['Work', 'Branch']);
const eligiblePhases = new Set(['idle', 'error', 'recoverable_continuation_failure']);

export function WorkControlBar({
  mutationEnabled = true,
  conversationId,
  convModeLabel,
  phaseType,
  continuedInConvId,
  onCloseCompleted,
}: WorkControlBarProps) {
  const [error, setError] = useState<string | null>(null);
  const [closing, setClosing] = useState<CloseActionKind | null>(null);
  const [closed, setClosed] = useState(false);
  const [fallbackPanel, setFallbackPanel] = useState<'info' | 'menu' | null>(null);
  const fallbackDockRef = useRef<HTMLDivElement>(null);
  const fallbackInfoButtonRef = useRef<HTMLButtonElement>(null);
  const fallbackMenuButtonRef = useRef<HTMLButtonElement>(null);
  const compact = useIsCompactLayout();
  const visible = eligibleModes.has(convModeLabel ?? '') && eligiblePhases.has(phaseType);
  const continued = continuedInConvId != null && continuedInConvId !== '';
  const readOnly = !mutationEnabled || closed;
  const stuck = phaseType === 'error' || phaseType === 'recoverable_continuation_failure';
  const primaryClose = stuck ? 'abandon' : 'clean_up';

  useEffect(() => {
    let cancelled = false;
    let requestId = 0;
    const refresh = () => {
      const request = ++requestId;
      void api.getProductConversationSnapshot(conversationId)
        .then((snapshot) => {
          if (!cancelled && request === requestId) {
            setClosed(snapshot.ordinary_lifecycle === 'history');
          }
        })
        .catch(() => undefined);
    };
    refresh();
    const unsubscribe = subscribeCloseSnapshotChanged(conversationId, refresh);
    return () => { cancelled = true; unsubscribe(); };
  }, [conversationId]);

  useEffect(() => {
    setClosed(false);
    setFallbackPanel(null);
  }, [conversationId]);

  useEffect(() => {
    if (!fallbackPanel) return;
    const outside = (event: MouseEvent) => {
      if (!fallbackDockRef.current?.contains(event.target as Node)) setFallbackPanel(null);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      event.stopPropagation();
      const previous = fallbackPanel;
      setFallbackPanel(null);
      (previous === 'info' ? fallbackInfoButtonRef : fallbackMenuButtonRef).current?.focus();
    };
    document.addEventListener('mousedown', outside);
    document.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('mousedown', outside);
      document.removeEventListener('keydown', escape);
    };
  }, [fallbackPanel]);

  if (!visible && !error) return null;

  const close = async (kind: CloseActionKind) => {
    setError(null);
    setClosing(kind);
    try {
      if (kind === 'clean_up') await api.markMerged(conversationId);
      else await api.abandonTask(conversationId);
      onCloseCompleted?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to close conversation');
    } finally {
      setClosing(null);
    }
  };

  if (!visible) return <div className="work-actions-error" role="alert">{error}</div>;

  if (compact) {
    return (
      <div ref={fallbackDockRef} className="mobile-work-fallback" data-testid="mobile-work-fallback">
        <div className="mobile-work-fallback-status">
          <span className="mobile-work-fallback-status-copy mobile-work-fallback-status-copy--muted">
            <span aria-hidden="true">{continued ? '✓' : stuck ? '⚠' : '…'}</span>
            <span>{continued ? 'Continued elsewhere' : stuck ? 'Work needs attention' : 'Workspace ready'}</span>
          </span>
          <button
            type="button"
            className="mobile-work-fallback-info-button"
            ref={fallbackInfoButtonRef}
            aria-label="Work status details"
            aria-expanded={fallbackPanel === 'info'}
            onClick={() => setFallbackPanel((panel) => panel === 'info' ? null : 'info')}
          >ⓘ</button>
        </div>
        {!continued && <div className="mobile-work-fallback-actions">
          <CloseConversationButton kind={primaryClose} variant="mobile-hero" busy={closing !== null} disabled={readOnly || closing !== null} onClick={() => { void close(primaryClose); }} />
          <button
            ref={fallbackMenuButtonRef}
            type="button"
            className="mobile-work-fallback-menu-button"
            aria-label="More work actions"
            aria-expanded={fallbackPanel === 'menu'}
            onClick={() => setFallbackPanel((panel) => panel === 'menu' ? null : 'menu')}
          >•••</button>
        </div>}
        {fallbackPanel === 'info' && <div className="mobile-work-fallback-panel" role="status">
          <span>{continued ? 'This work was continued in another conversation.' : 'Close this conversation when you no longer need it.'}</span>
          <span className="mobile-work-fallback-panel-item--terminal">Exact blockers remain visible after a failed Close. Resolve them, then retry Close.</span>
        </div>}
        {fallbackPanel === 'menu' && !continued && <div className="mobile-work-fallback-menu" aria-label="More work actions">
          <CloseConversationButton kind={stuck ? 'clean_up' : 'abandon'} variant="mobile-menu" disabled={readOnly || closing !== null} onClick={() => { void close(stuck ? 'clean_up' : 'abandon'); }} />
        </div>}
        {error && <div className="work-actions-error mobile-work-fallback-error" role="alert">{error}</div>}
      </div>
    );
  }

  return (
    <div className="desktop-work-actions-compact" data-testid="desktop-work-controls">
      <div className="desktop-work-actions-rail" aria-label="Work actions">
        {!continued && <CloseConversationButton kind={primaryClose} variant="desktop" primary busy={closing !== null} disabled={readOnly || closing !== null} onClick={() => { void close(primaryClose); }} />}
        {continued && <span className="work-actions-note desktop-work-actions-note">Continued elsewhere</span>}
      </div>
      {error && <div className="work-actions-error desktop-work-actions-error" role="alert">{error}</div>}
    </div>
  );
}

export const WorkActions = WorkControlBar;
