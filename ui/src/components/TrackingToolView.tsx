// Expanded card and compact group chip for Ember's `tracking` tool calls.
// All stored tracking text is untrusted: it is only ever rendered as React
// text nodes (never markdown or HTML).

import { useState, type ReactNode } from 'react';
import { safePrefix } from '../utils/textBounds';
import type { TrackingStripEntry, TrackingSummary } from './trackingToolSummary';
import './TrackingToolView.css';

const RAW_DISPLAY_LIMIT = 20_000;

function prettyRaw(text: string): string {
  if (!text) return '';
  let shown = text;
  try {
    shown = JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    // not JSON — show the server text as-is
  }
  return shown.length > RAW_DISPLAY_LIMIT
    ? `${safePrefix(shown, RAW_DISPLAY_LIMIT)}\n… (${shown.length - RAW_DISPLAY_LIMIT} more chars)`
    : shown;
}

function Disclosure({ label, count, children }: { label: string; count?: number | undefined; children: ReactNode }) {
  return (
    <details className="tracking-tool-details">
      <summary>{label}{count !== undefined ? ` (${count})` : ''}</summary>
      <div className="tracking-tool-details-body">{children}</div>
    </details>
  );
}

function HighlightedLine({ text, highlight }: { text: string; highlight: { start: number; end: number } | null }) {
  if (!highlight || highlight.end <= highlight.start || highlight.start >= text.length) return <>{text}</>;
  return (
    <>
      {text.slice(0, highlight.start)}
      <mark className="viewer-find-inline-match viewer-find-inline-match--active">{text.slice(highlight.start, highlight.end)}</mark>
      {text.slice(highlight.end)}
    </>
  );
}

interface FragmentHighlight {
  fragmentId?: string;
  start: number;
  end: number;
}

export interface TrackingToolViewProps {
  summary: TrackingSummary;
  toolId: string;
  /** Status chip rendered by the host tool-block header. */
  statusNode: ReactNode;
  /** Copy-input button owned by the host. */
  copyNode: ReactNode;
  rawInput: string;
  rawOutput: string;
  inputHighlight?: { start: number; end: number } | null;
  /** Active find match on one of the card's visible result fragments. */
  resultHighlight?: FragmentHighlight | null;
}

export function TrackingToolView({ summary, toolId, statusNode, copyNode, rawInput, rawOutput, inputHighlight = null, resultHighlight = null }: TrackingToolViewProps) {
  const { error } = summary;
  const fragment = (id: string, text: string) => (
    <span data-fragment-id={id}>
      <HighlightedLine text={text} highlight={resultHighlight?.fragmentId === id ? resultHighlight : null} />
    </span>
  );
  return (
    <div className={`tool-block tracking-tool-block ${summary.tone}`} data-tool-id={toolId}>
      <div className="tool-block-header">
        <span className="tool-block-name">tracking</span>
        {statusNode}
      </div>
      <div className="tracking-tool-headline">
        <span className="tracking-tool-line" data-fragment-id="tool-use-input">
          <HighlightedLine text={summary.line} highlight={inputHighlight} />
        </span>
        {copyNode}
      </div>
      {(summary.kindLabel || summary.needsReview) && (
        <div className="tracking-tool-badges">
          {summary.kindLabel && (
            <span className={`tracking-tool-badge ${summary.kind === 'bookmark' ? 'bookmark' : 'requested-work'}`}>{summary.kindLabel}</span>
          )}
          {summary.needsReview && <span className="tracking-tool-badge attention">New evidence to review</span>}
        </div>
      )}
      {summary.facts.length > 0 && (
        <dl className="tracking-tool-facts">
          {summary.facts.map((fact, index) => (
            <div key={fact.label}><dt>{fact.label}</dt><dd>{fragment(`tracking-fact-${index}`, fact.text)}</dd></div>
          ))}
        </dl>
      )}
      {summary.notes.length > 0 && (
        <div className="tracking-tool-notes">
          {summary.notes.map((note, index) => (
            <div key={`${note.label}-${index}`} className="tracking-tool-note">
              <span className="tracking-tool-note-label">{note.label}</span>
              <span className="tracking-tool-note-text">{fragment(`tracking-note-${index}`, note.text)}</span>
            </div>
          ))}
        </div>
      )}
      {summary.rows.length > 0 && (
        <ul className="tracking-tool-rows">
          {summary.rows.map((row, index) => (
            <li key={row.id}>
              <span className="tracking-tool-row-title">{fragment(`tracking-row-${index}-title`, row.title)}</span>
              <span className="tracking-tool-row-meta">{fragment(`tracking-row-${index}-meta`, `${row.kindLabel} · ${row.status}`)}</span>
            </li>
          ))}
        </ul>
      )}
      {summary.evidence.length > 0 && (
        <Disclosure label="Evidence" count={summary.evidence.length}>
          {summary.evidence.map((row, index) => (
            <figure key={`${row.ordinal ?? 'new'}-${index}`} className="tracking-tool-evidence">
              <blockquote>{row.quotation}</blockquote>
              <figcaption>{row.ordinal !== null ? `#${row.ordinal} · ` : ''}{row.source}</figcaption>
            </figure>
          ))}
        </Disclosure>
      )}
      {summary.references.length > 0 && (
        <Disclosure label="References" count={summary.references.length}>
          <ul>{summary.references.map((ref, index) => <li key={index}>{ref}</li>)}</ul>
        </Disclosure>
      )}
      {summary.revisions.length > 0 && (
        <Disclosure label="Revisions">
          <dl className="tracking-tool-facts">
            {summary.revisions.map((rev) => (
              <div key={rev.label}><dt>{rev.label}</dt><dd>{rev.text}</dd></div>
            ))}
          </dl>
        </Disclosure>
      )}
      {summary.provenance.length > 0 && (
        <Disclosure label="Provenance" count={summary.provenance.length}>
          <ul>{summary.provenance.map((line, index) => <li key={index}>{line}</li>)}</ul>
        </Disclosure>
      )}
      {error && (
        <Disclosure label="Raw error">
          <pre className="tracking-tool-raw">{error.raw}</pre>
        </Disclosure>
      )}
      <Disclosure label="Raw input">
        <pre className="tracking-tool-raw">{prettyRaw(rawInput)}</pre>
      </Disclosure>
      {!error && rawOutput && (
        <Disclosure label="Raw output">
          <pre className="tracking-tool-raw">{prettyRaw(rawOutput)}</pre>
        </Disclosure>
      )}
    </div>
  );
}

export type TrackingReadGroupEntry<T> = Extract<TrackingStripEntry<T>, { kind: 'group' }>;

/**
 * Compact-strip chip standing in for a run of successful tracking lookups.
 * Expanding it lists every individual call as its normal compact card.
 */
export function TrackingReadGroup<T>({
  group,
  titles,
  renderCard,
  collapsedExtras,
  anchorOf,
}: {
  group: TrackingReadGroupEntry<T>;
  titles: readonly string[];
  renderCard: (item: T, index: number) => ReactNode;
  collapsedExtras?: ReactNode;
  /** Message/tool identity of a grouped call, kept addressable while the group is collapsed. */
  anchorOf: (item: T) => { messageId: string; toolId: string; sequenceId: number };
}) {
  const [expanded, setExpanded] = useState(false);
  const titleList = titles.join('\n');
  const preview = titles.join(' · ');
  const review = group.reviewCount > 0 ? ` · ${group.reviewCount} with new evidence` : '';
  return (
    <div className="tracking-read-group" data-tracking-group={group.key}>
      <div className={`compact-tool-card tracking${group.reviewCount > 0 ? ' attention' : ''}`}>
        <button
          type="button"
          className="compact-tool-card-expand"
          aria-expanded={expanded}
          aria-label={`${group.label}${review}: ${preview} — ${expanded ? 'hide' : 'show'} individual calls`}
          title={titleList}
          onClick={() => setExpanded((value) => !value)}
        >
          <span className="compact-tool-card-header">
            <span className="compact-tool-card-name">tracking</span>
            <span className="compact-tool-card-status">{expanded ? 'hide' : 'show'}</span>
          </span>
          <span className="compact-tool-card-summary">{group.label}{review}</span>
          {!expanded && <span className="compact-tool-card-summary tracking-read-group-titles">{preview}</span>}
        </button>
        {!expanded && collapsedExtras}
        {!expanded && group.entries.map(({ item }) => {
          const anchor = anchorOf(item);
          return (
            <span
              key={`${anchor.messageId}-${anchor.toolId}`}
              className="tracking-read-group-anchor"
              aria-hidden="true"
              data-sequence-id={anchor.sequenceId}
              data-message-id={anchor.messageId}
              data-tool-id={anchor.toolId}
            />
          );
        })}
      </div>
      {expanded && (
        <div className="tracking-read-group-items">
          {group.entries.map((entry) => renderCard(entry.item, entry.index))}
        </div>
      )}
    </div>
  );
}
