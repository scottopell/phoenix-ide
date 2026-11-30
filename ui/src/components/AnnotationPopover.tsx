import { useEffect, useLayoutEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import type { DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { claimTopmostEscape } from '../hooks/topmostEscape';
import { useFocusScope } from '../hooks/useFocusScope';
import { annotationHandlers, editLabel, type AnnotationActions } from './annotationActions';
import { watchTranscriptGeometry } from './watchTranscriptGeometry';

const EDGE_PX = 8;
const ANCHOR_GAP_PX = 4;
const CONTROL = 'a[href], button, input, textarea, select, summary, [contenteditable], [role="button"]';

/** Lists the annotations of one gutter marker. Not modal: the transcript stays usable. */
export function AnnotationPopover({ annotations, findAnchor, actions, onSelect, onClose, onEscape }: {
  annotations: readonly DraftAnnotation[];
  findAnchor: () => HTMLElement | null;
  actions: AnnotationActions;
  onSelect: (annotation: DraftAnnotation) => void;
  onClose: () => void;
  onEscape: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const latest = useRef({ findAnchor, onClose, onEscape });
  useLayoutEffect(() => { latest.current = { findAnchor, onClose, onEscape }; });

  const position = useRef(() => {
    const element = ref.current;
    const anchor = latest.current.findAnchor()?.getBoundingClientRect();
    const transcript = document.getElementById('messages')?.getBoundingClientRect();
    if (!element) return;
    if (!anchor || !transcript || anchor.bottom <= transcript.top || anchor.top >= transcript.bottom) {
      latest.current.onClose();
      return;
    }
    const top = Math.min(anchor.top, window.innerHeight - element.offsetHeight - EDGE_PX);
    element.style.top = `${Math.max(EDGE_PX, top)}px`;
    element.style.left = `${Math.max(EDGE_PX, anchor.left - ANCHOR_GAP_PX - element.offsetWidth)}px`;
  });
  useLayoutEffect(() => watchTranscriptGeometry(() => position.current()), []);
  // A recomputed layout can move the marker without any change the watcher sees.
  useLayoutEffect(() => position.current());

  // A scope registered after this opened belongs to a surface above it.
  const { scopes } = useFocusScope();
  const beneath = useRef(scopes);
  beneath.current = beneath.current.filter(scope => scopes.includes(scope));
  const covered = scopes.some(scope => !beneath.current.includes(scope));
  const coveredNow = useRef(covered);
  useLayoutEffect(() => { coveredNow.current = covered; });
  useLayoutEffect(() => {
    if (covered) return undefined;
    return claimTopmostEscape(() => {
      const active = document.activeElement;
      const holdsFocus = active === null || active === document.body
        || Boolean(ref.current?.contains(active) || latest.current.findAnchor()?.contains(active));
      if (holdsFocus) latest.current.onEscape();
      else latest.current.onClose();
    });
  }, [covered]);

  useLayoutEffect(() => {
    ref.current?.querySelector('button')?.focus({ preventScroll: true });
  }, []);

  useEffect(() => {
    const down = (event: PointerEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      // A press on a surface above belongs to that surface. The marker's own
      // press reaches its click, which closes the popover.
      if (!target || coveredNow.current || ref.current?.contains(target) || latest.current.findAnchor()?.contains(target)) return;
      const anchor = latest.current.findAnchor();
      latest.current.onClose();
      if (!target.closest(CONTROL)) returnFocusAfterPress(anchor);
    };
    window.addEventListener('pointerdown', down, true);
    return () => window.removeEventListener('pointerdown', down, true);
  }, []);

  // Focus in another surface's control ends the popover, whose Escape would be taken from it.
  useEffect(() => {
    const focused = (event: FocusEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target?.closest(CONTROL) || ref.current?.contains(target) || latest.current.findAnchor()?.contains(target)) return;
      latest.current.onClose();
    };
    document.addEventListener('focusin', focused);
    return () => document.removeEventListener('focusin', focused);
  }, []);

  const label = `Annotation${annotations.length === 1 ? '' : 's'} ${annotations.map(annotation => annotation.number).join(', ')}`;
  return createPortal(
    <div ref={ref} className="annotation-popover" role="dialog" aria-label={label}>
      {annotations.map(annotation => (
        <button key={annotation.id} type="button" className="annotation-popover-row" aria-label={editLabel(annotation)} aria-haspopup="dialog"
          aria-describedby={`annotation-popover-${annotation.number}`} onClick={() => onSelect(annotation)} {...annotationHandlers([annotation.id], actions)}>
          <span className="draft-annotation-number">{annotation.number}</span>
          <span className="draft-annotation-preview" id={`annotation-popover-${annotation.number}`}>
            <span className="draft-annotation-source">“{annotation.source.quote}”</span>
            <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
          </span>
          {annotation.submission !== null && <span className="draft-annotation-state">Sending…</span>}
        </button>
      ))}
    </div>,
    document.body,
  );
}

/** The browser moves focus during the press, so it is returned once the press
 *  ends, unless the press selected text or focused something else. */
function returnFocusAfterPress(anchor: HTMLElement | null): void {
  const end = () => {
    window.removeEventListener('pointerup', end, true);
    window.removeEventListener('pointercancel', end, true);
    requestAnimationFrame(() => {
      const active = document.activeElement;
      const elsewhere = active !== null && active !== document.body && active.closest(CONTROL) !== null;
      const selection = window.getSelection();
      if (anchor?.isConnected && !elsewhere && (!selection || selection.isCollapsed)) anchor.focus({ preventScroll: true });
    });
  };
  window.addEventListener('pointerup', end, true);
  window.addEventListener('pointercancel', end, true);
}
