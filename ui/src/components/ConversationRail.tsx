import { useCallback, useLayoutEffect, useRef } from 'react';
import { truncateLabel } from '../conversation/conversationChapters';
import { navItemAccessibleName } from './conversationNavItems';
import type { ConversationNavItem } from './conversationNavItems';
import './ConversationRail.css';

// Bounds DOM text and accessible names; CSS clamps the visible lines.
const RAIL_TEXT_MAX_CHARS = 200;

interface ConversationRailProps {
  items: ConversationNavItem[];
  labelLines: 1 | 2;
}

/** Left-hand chapter list, scrolled independently of the transcript. */
export function ConversationRail({ items, labelLines }: ConversationRailProps) {
  const trailRef = useRef<HTMLDivElement>(null);
  const activeIndex = items.findIndex((item) => item.active);
  const activeKey = items[activeIndex]?.key ?? null;

  const revealActive = useCallback(() => {
    const trail = trailRef.current;
    const active = trail?.querySelector<HTMLElement>('[data-active="true"]');
    if (!trail || !active) return;
    const top = active.offsetTop;
    const bottom = top + active.offsetHeight;
    // Leave neighbouring stops visible on the side the reader is moving towards.
    const context = trail.clientHeight / 4;
    if (top < trail.scrollTop) trail.scrollTop = Math.max(0, top - context);
    else if (bottom > trail.scrollTop + trail.clientHeight) trail.scrollTop = bottom - trail.clientHeight + context;
  }, []);

  // `activeIndex` covers stops inserted above an unchanged current chapter.
  useLayoutEffect(revealActive, [activeKey, activeIndex, labelLines, revealActive]);

  useLayoutEffect(() => {
    if (!trailRef.current || typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(revealActive);
    observer.observe(trailRef.current);
    return () => observer.disconnect();
  }, [revealActive]);

  return (
    <nav id="conversation-nav" className="conversation-rail" aria-label="Conversation chapters" data-label-lines={labelLines}>
      <div id="conversation-nav-trail" ref={trailRef}>
        {items.map((item) => {
          const text = truncateLabel(item.text, RAIL_TEXT_MAX_CHARS);
          return (
            <div
              key={item.key}
              className={['conversation-nav-item', item.active ? 'active' : '', item.className ?? ''].filter(Boolean).join(' ')}
              data-kind={item.kind}
              data-active={item.active ? 'true' : undefined}
              aria-current={item.active ? 'location' : undefined}
              role="button"
              tabIndex={0}
              title={item.originLabel === undefined ? text : `${item.originLabel} · ${text}`}
              aria-label={navItemAccessibleName(item, text)}
              onClick={item.onSelect}
              onKeyDown={(event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                item.onSelect();
              }}
            >
              <span className="conversation-rail__label">
                {text}
                {item.originLabel !== undefined && <span className="conversation-rail__origin"> · {item.originLabel}</span>}
              </span>
            </div>
          );
        })}
      </div>
    </nav>
  );
}
