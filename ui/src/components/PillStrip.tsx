import { useEffect, useMemo, useRef } from 'react';

export interface PillItem {
  /** Unique key for React reconciliation. */
  key: string;
  /** Visible text of the pill. */
  label: string;
  /** Extra CSS class names (e.g. variant/color classes), space-joined onto the base pill class. */
  className?: string | undefined;
  /** When true, the `active` class is applied. */
  active?: boolean | undefined;
  /** When true, the pill stays at the strip's nearest edge instead of scrolling out of view. */
  pinned?: boolean | undefined;
  /** Accessible label for the pill element. */
  ariaLabel?: string | undefined;
  /** Click handler for the pill. */
  onClick?: (() => void) | undefined;
}

interface PillStripProps {
  items: PillItem[];
  /** Auto-scroll the strip to its end whenever `items` changes. */
  autoScrollToEnd?: boolean;
  /** id applied to the scrolling <nav> wrapper. */
  navId?: string;
  /** id applied to the inner flex container. */
  trailId?: string;
  /** Base class applied to every pill element. */
  pillClassName?: string;
  /** Class applied to the active pill (in addition to `pillClassName`). */
  activeClassName?: string;
  /** Class for the `→` arrow separators. */
  arrowClassName?: string;
}

/** Scroll `pill` clear of the strip's edges and of the pinned pill, which
 *  overlays the edge on its own side of `pill` and is itself always in view. */
function revealPill(bar: HTMLElement, pill: HTMLElement): void {
  const pinned = bar.querySelector<HTMLElement>('.pill-pinned');
  if (pinned?.contains(pill)) return;
  const style = getComputedStyle(bar);
  const edge = bar.getBoundingClientRect();
  // The strip's padding carries the safe-area insets.
  let left = edge.left + (parseFloat(style.paddingLeft) || 0);
  let right = edge.right - (parseFloat(style.paddingRight) || 0);
  if (pinned) {
    const width = pinned.getBoundingClientRect().width;
    const precedes = (pinned.compareDocumentPosition(pill) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
    const rightToLeft = style.direction === 'rtl';
    if (precedes !== rightToLeft) left = Math.max(left, edge.left + width);
    else right = Math.min(right, edge.right - width);
  }
  const rect = pill.getBoundingClientRect();
  if (rect.left < left) bar.scrollLeft += rect.left - left;
  else if (rect.right > right) bar.scrollLeft += rect.right - right;
}

export function PillStrip({
  items,
  autoScrollToEnd = false,
  navId,
  trailId,
  pillClassName = 'pill-item',
  activeClassName = 'active',
  arrowClassName = 'pill-arrow',
}: PillStripProps) {
  const barRef = useRef<HTMLElement>(null);

  const activeItemKey = useMemo(() => items.find((item) => item.active)?.key ?? null, [items]);
  const pinnedItemKey = useMemo(() => items.find((item) => item.pinned)?.key ?? null, [items]);

  useEffect(() => {
    if (autoScrollToEnd && barRef.current) {
      barRef.current.scrollLeft = barRef.current.scrollWidth;
    }
  }, [items, autoScrollToEnd]);

  useEffect(() => {
    const bar = barRef.current;
    const activePill = activeItemKey === null ? null : bar?.querySelector<HTMLElement>('[data-active="true"]');
    if (bar && activePill) revealPill(bar, activePill);
    // Pinning and unpinning move and uncover pills under an unchanged current one.
  }, [activeItemKey, pinnedItemKey]);


  return (
    <nav id={navId} ref={barRef}>
        <div id={trailId}>
          {items.map((item, i) => {
            const isLast = i === items.length - 1;
            const classes = [
              pillClassName,
              item.active ? activeClassName : '',
              item.className ?? '',
            ].filter(Boolean).join(' ');

            // A pill with an `onClick` is an interactive control, so it must
            // be keyboard-operable (focusable + Enter/Space), not just
            // clickable — these are navigation/expand affordances. Pills
            // without `onClick` stay inert, non-focusable text.
            const onClick = item.onClick;

            return (
              <span key={item.key} className={item.pinned ? 'pill-pinned' : undefined}>
                <span
                  className={classes}
                  data-index={i}
                  data-active={item.active ? 'true' : undefined}
                  role={onClick ? 'button' : undefined}
                  tabIndex={onClick ? 0 : undefined}
                  onClick={onClick}
                  onFocus={onClick ? (event) => {
                    // A press also focuses; scrolling then would move the pill from under it.
                    if (barRef.current && event.currentTarget.matches(':focus-visible')) revealPill(barRef.current, event.currentTarget);
                  } : undefined}
                  onKeyDown={
                    onClick
                      ? (e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            onClick();
                          }
                        }
                      : undefined
                  }
                  aria-label={item.ariaLabel}
                >
                  {item.label}
                </span>
                {!isLast && <span className={arrowClassName}>→</span>}
              </span>
            );
          })}
        </div>
    </nav>
  );
}
