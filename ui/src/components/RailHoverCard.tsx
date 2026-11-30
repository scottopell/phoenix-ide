import { useEffect, useLayoutEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { truncateLabel } from '../conversation/conversationChapters';
import { claimTopmostEscape } from '../hooks/topmostEscape';
import type { RailRow } from './conversationRailRows';

const EDGE_PX = 8;
const CARD_TEXT_MAX_CHARS = 400;

interface RailHoverCardProps {
  id: string;
  row: RailRow;
  anchor: HTMLElement;
  onDismiss: () => void;
  onPointerEnter: (event: React.PointerEvent) => void;
  onPointerLeave: () => void;
}

export function RailHoverCard({ id, row, anchor, onDismiss, onPointerEnter, onPointerLeave }: RailHoverCardProps) {
  const ref = useRef<HTMLDivElement>(null);
  // Held only while the card is mounted: its Escape belongs to the card, not to
  // the app, and every other Escape to the app.
  useLayoutEffect(() => claimTopmostEscape(onDismiss), [onDismiss]);
  useEffect(() => {
    window.addEventListener('resize', onDismiss);
    return () => window.removeEventListener('resize', onDismiss);
  }, [onDismiss]);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    const rail = anchor.closest('.conversation-rail') ?? anchor;
    const top = Math.min(anchor.getBoundingClientRect().top, window.innerHeight - element.offsetHeight - EDGE_PX);
    element.style.top = `${Math.max(EDGE_PX, top)}px`;
    element.style.left = `${rail.getBoundingClientRect().right + 4}px`;
  }, [anchor, row]);

  const text = row.kind === 'earlier' ? row.accessibleName : row.item.text;
  const origin = row.kind === 'item' ? row.item.origin : undefined;
  return createPortal(
    <div ref={ref} id={id} role="tooltip" className="conversation-rail-card" onPointerDown={onDismiss} onPointerEnter={onPointerEnter} onPointerLeave={onPointerLeave}>
      {row.prompt !== undefined && <div className="conversation-rail-card__prompt">{truncateLabel(row.prompt, CARD_TEXT_MAX_CHARS)}</div>}
      <div className="conversation-rail-card__text">{truncateLabel(text, CARD_TEXT_MAX_CHARS)}</div>
      {origin !== undefined && <div className="conversation-rail-card__origin">{origin}</div>}
    </div>,
    document.body,
  );
}
