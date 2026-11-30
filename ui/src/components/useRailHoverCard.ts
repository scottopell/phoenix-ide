import { useCallback, useEffect, useRef, useState } from 'react';

const OPEN_DELAY_MS = 350;
// Long enough to cross from the row to the card.
const CLOSE_DELAY_MS = 150;

interface OpenCard {
  key: string;
  anchor: HTMLElement;
}

/** Open state of the rail's supplementary card. Pointer and keyboard open it
 *  after a delay; it never takes focus. */
export function useRailHoverCard() {
  const [card, setCard] = useState<OpenCard | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const schedule = useCallback((next: OpenCard | null, delay: number) => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setCard(next), delay);
  }, []);
  const open = useCallback((key: string, anchor: HTMLElement) => schedule({ key, anchor }, OPEN_DELAY_MS), [schedule]);
  const close = useCallback(() => schedule(null, CLOSE_DELAY_MS), [schedule]);
  const keep = useCallback(() => clearTimeout(timer.current), []);
  const dismiss = useCallback(() => {
    clearTimeout(timer.current);
    setCard(null);
  }, []);
  useEffect(() => () => clearTimeout(timer.current), []);

  useEffect(() => {
    if (!card) return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      // This Escape belongs to the card, not to the app's global shortcut.
      event.stopImmediatePropagation();
      dismiss();
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [card, dismiss]);

  return { card, open, close, keep, dismiss };
}
