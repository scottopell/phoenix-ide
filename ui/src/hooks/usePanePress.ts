import { useEffect } from 'react';

const RAIL_SURFACES = '.conversation-rail, .conversation-rail-card';
const MARGIN_SURFACES = '.annotation-margin-item, .annotation-popover';

/** Marks the pane with the side a mouse or pen press began on, for as long as
 *  the press lasts. Written to the DOM directly: it must apply before the
 *  browser hit-tests the next move, and no component reads it.
 *
 *  The attribute is dropped on any sign that the press is over, including the
 *  first move with no button held, so a release that never arrives cannot leave
 *  the rail inert. */
export function usePanePress(pane: HTMLElement | null): void {
  useEffect(() => {
    if (!pane) return undefined;
    const end = () => { if ('press' in pane.dataset) delete pane.dataset['press']; };
    const start = (event: PointerEvent) => {
      end();
      if (event.pointerType === 'touch' || event.button !== 0 || !(event.target instanceof Element)) return;
      if (event.target.closest(RAIL_SURFACES)) pane.dataset['press'] = 'rail';
      else if (event.target.closest(MARGIN_SURFACES)) pane.dataset['press'] = 'margin';
      else if (event.target.closest('#messages') && pane.contains(event.target)) pane.dataset['press'] = 'transcript';
    };
    const move = (event: PointerEvent) => { if (event.buttons === 0) end(); };
    const ended = (event: Event) => { if (event.type !== 'blur' || event.target === event.currentTarget) end(); };
    const ends = ['pointerup', 'pointercancel', 'dragstart', 'dragend', 'blur'] as const;
    window.addEventListener('pointerdown', start, true);
    window.addEventListener('pointermove', move, true);
    for (const type of ends) window.addEventListener(type, ended, true);
    return () => {
      window.removeEventListener('pointerdown', start, true);
      window.removeEventListener('pointermove', move, true);
      for (const type of ends) window.removeEventListener(type, ended, true);
      end();
    };
  }, [pane]);
}
