import { useLayoutEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { truncateLabel } from '../conversation/conversationChapters';
import type { RailRow } from './conversationRailRows';

const EDGE_PX = 8;
const CARD_TEXT_MAX_CHARS = 400;

interface RailHoverCardProps {
  id: string;
  row: RailRow;
  anchor: HTMLElement;
  onPointerEnter: () => void;
  onPointerLeave: () => void;
}

export function RailHoverCard({ id, row, anchor, onPointerEnter, onPointerLeave }: RailHoverCardProps) {
  const ref = useRef<HTMLDivElement>(null);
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
    <div ref={ref} id={id} role="tooltip" className="conversation-rail-card" onPointerEnter={onPointerEnter} onPointerLeave={onPointerLeave}>
      {row.prompt !== undefined && <div className="conversation-rail-card__prompt">{truncateLabel(row.prompt, CARD_TEXT_MAX_CHARS)}</div>}
      <div className="conversation-rail-card__text">{truncateLabel(text, CARD_TEXT_MAX_CHARS)}</div>
      {origin !== undefined && <div className="conversation-rail-card__origin">{origin}</div>}
    </div>,
    document.body,
  );
}
