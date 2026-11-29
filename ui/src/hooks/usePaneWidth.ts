import { useLayoutEffect, useState } from 'react';

/** Rendered width of `element`, or null before its first non-zero measurement.
 *  A hidden element measures zero; the last visible width is retained so
 *  hiding and revealing a pane does not rearrange it. */
export function usePaneWidth(element: HTMLElement | null): number | null {
  const [width, setWidth] = useState<number | null>(null);
  useLayoutEffect(() => {
    if (!element) return undefined;
    const accept = (next: number) => { if (next > 0) setWidth(next); };
    accept(element.getBoundingClientRect().width);
    if (typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      if (entry) accept(entry.contentRect.width);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [element]);
  return width;
}
