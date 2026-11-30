import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef } from 'react';
import { truncateLabel } from '../conversation/conversationChapters';
import { navItemAccessibleName } from './conversationNavItems';
import type { ConversationNavItem } from './conversationNavItems';
import { buildRailRows, toggleReplyGroup } from './conversationRailRows';
import type { RailRow } from './conversationRailRows';
import { RailHoverCard } from './RailHoverCard';
import { useRailHoverCard } from './useRailHoverCard';
import './ConversationRail.css';

// Bounds DOM text and accessible names; CSS clamps the visible lines.
const RAIL_TEXT_MAX_CHARS = 200;

export interface RailExpansion {
  expandedReplies: ReadonlySet<string>;
  onExpandedRepliesChange: (update: (current: ReadonlySet<string>) => ReadonlySet<string>) => void;
}

interface ConversationRailProps extends RailExpansion {
  items: ConversationNavItem[];
}

/** The row that holds focus, kept after the row unmounts so focus can move to
 *  whatever now stands for it. */
interface FocusedRow {
  element: HTMLElement;
  /** Loaded stop the row stands for: its own, or a count row's last reply. */
  member: string;
  from: RailRow['kind'];
}

function findRow(trail: HTMLElement, key: string): HTMLElement | undefined {
  return Array.from(trail.children).find((child): child is HTMLElement =>
    child instanceof HTMLElement && child.dataset['rowKey'] === key);
}

/** Row now standing for a stop whose focused row was unmounted. */
function replacementRowKey(rows: readonly RailRow[], focused: FocusedRow): string | undefined {
  const own = rows.find((row) => row.kind === 'item' && row.item.key === focused.member);
  const count = rows.find((row) => row.kind === 'earlier' && row.group.members.includes(focused.member));
  return (focused.from === 'earlier' ? count ?? own : own ?? count)?.key;
}

function scrollIntoTrail(trail: HTMLElement, top: number, bottom: number): void {
  const height = trail.clientHeight;
  // Leave neighbouring rows visible on the side the reader is moving towards,
  // without pushing the far edge of the revealed range out of view.
  const context = Math.max(0, Math.min(height / 4, height - (bottom - top)));
  if (top < trail.scrollTop) trail.scrollTop = Math.max(0, top - context);
  else if (bottom > trail.scrollTop + height) trail.scrollTop = Math.min(top, bottom - height + context);
}

/** Left-hand chapter list, scrolled independently of the transcript. */
export function ConversationRail({ items, expandedReplies, onExpandedRepliesChange }: ConversationRailProps) {
  const trailRef = useRef<HTMLDivElement>(null);
  const focusedRef = useRef<FocusedRow | null>(null);
  const rows = useMemo(() => buildRailRows(items, expandedReplies), [items, expandedReplies]);
  const activeKey = items.find((item) => item.active)?.key ?? null;
  // Changes exactly when stops are inserted, removed or reordered, and never
  // when only expansion changes.
  const stops = useMemo(() => items.map((item) => item.key).join('\n'), [items]);

  const revealActive = useCallback(() => {
    const trail = trailRef.current;
    const active = trail?.querySelector<HTMLElement>('[data-active="true"]');
    if (!trail || !active) return;
    const latest = active.classList.contains('conversation-rail__earlier') ? active.nextElementSibling : null;
    if (!(latest instanceof HTMLElement)) {
      scrollIntoTrail(trail, active.offsetTop, active.offsetTop + active.offsetHeight);
      return;
    }
    const bottom = latest.offsetTop + latest.offsetHeight;
    const fits = bottom - active.offsetTop <= trail.clientHeight;
    scrollIntoTrail(trail, fits ? active.offsetTop : latest.offsetTop, bottom);
  }, []);

  useLayoutEffect(revealActive, [activeKey, stops, revealActive]);

  useLayoutEffect(() => {
    if (!trailRef.current || typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(revealActive);
    observer.observe(trailRef.current);
    return () => observer.disconnect();
  }, [revealActive]);

  useLayoutEffect(() => {
    const focused = focusedRef.current;
    const trail = trailRef.current;
    if (!focused || !trail || focused.element.isConnected) return;
    focusedRef.current = null;
    if (document.activeElement !== null && document.activeElement !== document.body) return;
    const key = replacementRowKey(rows, focused);
    if (key !== undefined) findRow(trail, key)?.focus({ preventScroll: true });
  }, [rows]);

  const cardId = useId();
  const { card, open, close, keep, dismiss } = useRailHoverCard();
  const cardRow = card ? rows.find((row) => row.key === card.key) : undefined;
  const cardOrphaned = card !== null && cardRow === undefined;
  useLayoutEffect(() => { if (cardOrphaned) dismiss(); }, [cardOrphaned, dismiss]);

  // Stable, so a row re-renders only when what it shows changes.
  const rowsRef = useRef(rows);
  useLayoutEffect(() => { rowsRef.current = rows; }, [rows]);
  const releaseRef = useRef<(() => void) | null>(null);
  useEffect(() => () => releaseRef.current?.(), []);
  const actions = useMemo((): RowActions => ({
    enter: (event, key) => {
      if (event.buttons !== 0) dismiss();
      else if (event.pointerType !== 'touch') open(key, event.currentTarget);
    },
    leave: close,
    press: (kind) => {
      dismiss();
      releaseRef.current?.();
      if (kind !== 'earlier') return;
      // Safari blurs the focused row when a button is pressed, before the click
      // that may unmount it; the record must outlive that press and no longer.
      const end = () => setTimeout(() => releaseRef.current?.(), 0);
      const release = () => {
        window.removeEventListener('pointerup', end, true);
        window.removeEventListener('pointercancel', end, true);
        releaseRef.current = null;
        if (focusedRef.current && document.activeElement !== focusedRef.current.element) focusedRef.current = null;
      };
      window.addEventListener('pointerup', end, true);
      window.addEventListener('pointercancel', end, true);
      releaseRef.current = release;
    },
    focus: (event, kind, member) => {
      focusedRef.current = { element: event.currentTarget, member, from: kind };
      if (event.currentTarget.matches(':focus-visible')) open(event.currentTarget.dataset['rowKey']!, event.currentTarget);
    },
    // Switching windows blurs the row but leaves it the document's active
    // element; React reports no blur for a row that is unmounted.
    blur: (event) => {
      dismiss();
      if (releaseRef.current === null && document.activeElement !== event.currentTarget) focusedRef.current = null;
    },
    toggle: (key) => {
      const row = rowsRef.current.find((candidate) => candidate.key === key);
      if (row?.kind === 'earlier') onExpandedRepliesChange((current) => toggleReplyGroup(current, row.group));
    },
  }), [close, dismiss, onExpandedRepliesChange, open]);

  return (
    <nav id="conversation-nav" className="conversation-rail" aria-label="Conversation chapters">
      <div id="conversation-nav-trail" ref={trailRef} onScroll={dismiss}>
        {rows.map((row) => {
          const describedBy = cardRow?.key === row.key ? cardId : undefined;
          return row.kind === 'earlier' ? (
            <EarlierRow
              key={row.key}
              rowKey={row.key}
              count={row.count}
              accessibleName={row.accessibleName}
              lastMember={row.group.members[row.group.members.length - 1]!}
              expanded={row.group.expanded}
              current={row.current}
              describedBy={describedBy}
              actions={actions}
            />
          ) : <ItemRow key={row.key} item={row.item} current={row.current} describedBy={describedBy} actions={actions} />;
        })}
      </div>
      {card && cardRow && (
        <RailHoverCard id={cardId} row={cardRow} anchor={card.anchor} onDismiss={dismiss} onPointerEnter={(event) => event.buttons !== 0 ? dismiss() : keep()} onPointerLeave={close} />
      )}
    </nav>
  );
}

interface RowActions {
  enter: (event: React.PointerEvent<HTMLElement>, key: string) => void;
  leave: () => void;
  press: (kind: RailRow['kind']) => void;
  focus: (event: React.FocusEvent<HTMLElement>, kind: RailRow['kind'], member: string) => void;
  blur: (event: React.FocusEvent<HTMLElement>) => void;
  toggle: (key: string) => void;
}

interface RowProps {
  current: boolean;
  describedBy: string | undefined;
  actions: RowActions;
}

function rowAttributes(key: string, kind: RailRow['kind'], member: string, { current, describedBy, actions }: RowProps) {
  return {
    'data-row-key': key,
    'data-active': current ? 'true' : undefined,
    'aria-current': current ? 'location' as const : undefined,
    'aria-describedby': describedBy,
    onPointerEnter: (event: React.PointerEvent<HTMLElement>) => actions.enter(event, key),
    onPointerLeave: actions.leave,
    onPointerDown: () => actions.press(kind),
    onFocus: (event: React.FocusEvent<HTMLElement>) => actions.focus(event, kind, member),
    onBlur: actions.blur,
  };
}

const EarlierRow = memo(function EarlierRow({ rowKey, count, accessibleName, lastMember, expanded, ...row }: RowProps & {
  rowKey: string;
  count: number;
  accessibleName: string;
  lastMember: string;
  expanded: boolean;
}) {
  return (
    <button
      type="button"
      className={row.current ? 'conversation-rail__earlier active' : 'conversation-rail__earlier'}
      aria-expanded={expanded}
      aria-label={accessibleName}
      onClick={() => row.actions.toggle(rowKey)}
      {...rowAttributes(rowKey, 'earlier', lastMember, row)}
    >
      {count} earlier
    </button>
  );
});

const ItemRow = memo(function ItemRow({ item, ...row }: RowProps & { item: ConversationNavItem }) {
  const text = truncateLabel(item.text, RAIL_TEXT_MAX_CHARS);
  return (
    <div
      className={['conversation-nav-item', row.current ? 'active' : '', item.className ?? ''].filter(Boolean).join(' ')}
      data-kind={item.kind}
      role="button"
      tabIndex={0}
      aria-label={navItemAccessibleName(item, text)}
      onClick={item.onSelect}
      onKeyDown={(event) => {
        if (event.key !== 'Enter' && event.key !== ' ') return;
        event.preventDefault();
        item.onSelect();
      }}
      {...rowAttributes(item.key, 'item', item.key, row)}
    >
      <span className="conversation-rail__label">{text}</span>
    </div>
  );
});
