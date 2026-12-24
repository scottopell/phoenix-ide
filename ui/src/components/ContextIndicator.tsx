import { useState, useRef, useEffect } from 'react';
import { api } from '../api';
import type { ConversationUsage, UsageTotals } from '../api';
import { compactionThreshold, defaultCompactionThreshold } from '../utils/compactionThreshold';

// Warn at 8/9 of the compaction point: 80% of the window by default.
const WARNING_FRACTION_OF_COMPACTION = 8 / 9;

interface ContextIndicatorProps {
  used: number;
  max: number;
  /** Used tokens at which the conversation compacts; defaults to 90% of `max`. */
  compactsAt?: number | undefined;
  conversationId: string;
  /** When provided, the trigger menu includes a "Summarize & continue" action. */
  onTriggerContinuation?: (() => void) | undefined;
}

const formatTokens = (n: number): string => {
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1)}M`;
  }
  if (n >= 1000) {
    return `${(n / 1000).toFixed(0)}k`;
  }
  return n.toString();
};

interface ContextLevel {
  percent: number;
  levelClass: string;
  /** Set only when compaction is configured below the default point. */
  marker: { tokens: number; percent: number } | null;
}

function contextLevel(used: number, max: number, compactsAt: number | undefined): ContextLevel {
  const percent = Math.min((used / max) * 100, 100);
  const defaultThreshold = defaultCompactionThreshold(max);
  const threshold = compactionThreshold(max, compactsAt);
  const levelClass = used >= threshold ? ' critical'
    : used >= threshold * WARNING_FRACTION_OF_COMPACTION ? ' warning'
      : '';
  const marker = threshold < defaultThreshold
    ? { tokens: threshold, percent: (threshold / max) * 100 }
    : null;
  return { percent, levelClass, marker };
}

function contextUsageText(used: number, max: number, { percent, marker }: ContextLevel): string {
  const usage = `Context window usage: ${formatTokens(used)} / ${formatTokens(max)} tokens (${percent.toFixed(1)}%).`;
  return marker ? `${usage} Compacts at ${formatTokens(marker.tokens)}.` : usage;
}

function CompactionMarker({ marker }: { marker: ContextLevel['marker'] }) {
  return marker && <span className="context-compaction-marker" style={{ left: `${marker.percent}%` }} />;
}

/** Non-interactive context usage for surfaces that are themselves one control. */
export function ContextReadout({ used, max, compactsAt }: Pick<ContextIndicatorProps, 'used' | 'max' | 'compactsAt'>) {
  const level = contextLevel(used, max, compactsAt);
  const { percent, levelClass, marker } = level;
  return (
    <span className={`context-readout${levelClass}`} title={contextUsageText(used, max, level)}>
      <span className="context-readout__label">{Math.floor(percent)}%</span>
      <span className="context-readout__bar" aria-hidden="true">
        <span className="context-readout__fill" style={{ width: `${percent}%` }} />
        <CompactionMarker marker={marker} />
      </span>
    </span>
  );
}

function UsageStatsSection({ label, totals }: { label: string; totals: UsageTotals }) {
  return (
    <div className="usage-stats-section">
      <div className="usage-stats-label">{label}</div>
      <table className="usage-stats-table" title={`${label} token usage breakdown`}>
        <tbody>
          <tr>
            <td className="usage-stat-name">Input</td>
            <td className="usage-stat-value">{totals.input_tokens.toLocaleString()}</td>
          </tr>
          <tr>
            <td className="usage-stat-name">From cache</td>
            <td className="usage-stat-value">{totals.cache_read_tokens.toLocaleString()}</td>
          </tr>
          <tr>
            <td className="usage-stat-name">Cache writes</td>
            <td className="usage-stat-value">{totals.cache_creation_tokens.toLocaleString()}</td>
          </tr>
          <tr>
            <td className="usage-stat-name">Output</td>
            <td className="usage-stat-value">{totals.output_tokens.toLocaleString()}</td>
          </tr>
        </tbody>
      </table>
      <div className="usage-stats-turns">{totals.turns} {totals.turns === 1 ? 'turn' : 'turns'}</div>
    </div>
  );
}

export function ContextIndicator({ used, max, compactsAt, conversationId, onTriggerContinuation }: ContextIndicatorProps) {
  const [panelOpen, setPanelOpen] = useState(false);
  const [usage, setUsage] = useState<ConversationUsage | null>(null);
  const [usageLoading, setUsageLoading] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!panelOpen) return;
    const handleClick = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setPanelOpen(false);
      }
    };
    document.addEventListener('mousedown', handleClick);
    return () => document.removeEventListener('mousedown', handleClick);
  }, [panelOpen]);

  useEffect(() => {
    if (!panelOpen) return;
    setUsageLoading(true);
    api.getConversationUsage(conversationId)
      .then(data => { setUsage(data); setUsageLoading(false); })
      .catch(() => setUsageLoading(false));
  }, [panelOpen, conversationId]);

  const level = contextLevel(used, max, compactsAt);
  const { percent, levelClass, marker } = level;
  const canTrigger = !!onTriggerContinuation;

  const usageText = contextUsageText(used, max, level);
  const tooltipText = canTrigger
    ? `${usageText} Phoenix can prepare a handoff summary for a continuation conversation.`
    : usageText;

  const handleTrigger = () => {
    setPanelOpen(false);
    onTriggerContinuation?.();
  };

  return (
    <div className={`context-indicator${levelClass}`} title={tooltipText} ref={menuRef}>
      <div
        className="context-bar-wrapper"
        onClick={() => setPanelOpen(!panelOpen)}
        title={panelOpen ? 'Hide context usage details' : 'Show context usage details'}
      >
        <div className="context-bar">
          <div className="context-fill" style={{ width: `${percent}%` }} />
          <CompactionMarker marker={marker} />
        </div>
        <span className="context-label">{formatTokens(used)} / {formatTokens(max)}</span>
        <span className="context-menu-indicator">&#9660;</span>
      </div>
      {panelOpen && (
        <div className="context-menu usage-panel">
          <div className="usage-panel-header">
            <span className="usage-panel-header-label">Context window</span>
            <span className="usage-panel-header-value">
              {formatTokens(used)} / {formatTokens(max)} tokens ({percent.toFixed(1)}%)
            </span>
          </div>
          {marker && (
            <div className="usage-panel-header">
              <span className="usage-panel-header-label">Compacts at</span>
              <span className="usage-panel-header-value">{formatTokens(marker.tokens)} tokens</span>
            </div>
          )}
          <div className="usage-panel-stats">
            {usageLoading ? (
              <div className="usage-panel-loading">Loading...</div>
            ) : usage ? (
              <>
                <UsageStatsSection label="This conversation" totals={usage.own} />
                {usage.total.turns > usage.own.turns && (
                  <UsageStatsSection label="Total incl. sub-agents" totals={usage.total} />
                )}
              </>
            ) : (
              <div className="usage-panel-empty">No usage data yet</div>
            )}
          </div>
          {canTrigger && (
            <>
              <div className="context-menu-divider" />
              <button
                className="context-menu-item"
                onClick={handleTrigger}
                title="Prepare a handoff summary for a continuation conversation"
              >
                Summarize &amp; continue
              </button>
              <div className="context-menu-hint">
                Prepares a summary so you can continue in a new conversation
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
