import { useCallback, useEffect, useLayoutEffect } from 'react';
import { useLocation, useNavigate, useNavigationType } from 'react-router-dom';
import {
  recordTrailLocation,
  stepConversationTrail,
  type TrailDirection,
} from '../conversation/conversationTrail';
import { isApplePlatform } from '../utils';

export function useStepConversationTrail(): (direction: TrailDirection) => void {
  const navigate = useNavigate();
  return useCallback((direction) => {
    const target = stepConversationTrail(direction);
    if (!target) return;
    const { state, ...to } = target;
    navigate(to, { state });
  }, [navigate]);
}

function shortcutDirection(event: KeyboardEvent): TrailDirection | null {
  const apple = isApplePlatform();
  const modifier = apple ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
  if (!modifier || event.altKey || event.shiftKey || event.isComposing) return null;
  // Ctrl+[ is Escape to a shell, so off macOS a focused terminal keeps it.
  if (!apple && event.target instanceof Element && event.target.closest('.xterm')) return null;
  if (event.key === '[') return 'back';
  return event.key === ']' ? 'forward' : null;
}

/** Native dialogs, plus the ones drawn as plain elements over the page. */
const OPEN_MODAL = 'dialog:modal, [aria-modal="true"], .modal-overlay';

/** Records visited chats and owns Cmd/Ctrl+[ and Cmd/Ctrl+]. Mount once inside the router. */
export function useConversationTrailRouting(): void {
  const location = useLocation();
  const action = useNavigationType();
  const step = useStepConversationTrail();

  useLayoutEffect(() => {
    recordTrailLocation(location, action);
  }, [location, action]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const direction = shortcutDirection(event);
      if (!direction || document.querySelector(OPEN_MODAL)) return;
      event.preventDefault();
      event.stopPropagation();
      step(direction);
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [step]);
}
