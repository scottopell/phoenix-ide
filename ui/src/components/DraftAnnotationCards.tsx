import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { ArrowUpRight, ChevronRight, Trash2 } from 'lucide-react';
import type { AnnotationDraft, DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { useIsCompactLayout } from '../hooks';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import { SelectionDialog } from './SelectionDialog';
import { AnnotationSourceMarkers } from './AnnotationSourceMarkers';
import './DraftAnnotationCards.css';

const STRIP_HEIGHT = 44;
const TAP_RADIUS = 24;
const notesAttached = (count: number) => count === 0 ? 'No notes attached' : `${count} note${count === 1 ? '' : 's'} attached`;

function useReturnToSource(draft: AnnotationDraft, onFound: (annotation: DraftAnnotation) => void) {
  const navigation = useRef<AbortController | null>(null);
  const [notice, setNotice] = useState('');
  useEffect(() => () => navigation.current?.abort(), [draft]);
  const cancel = () => {
    navigation.current?.abort();
    setNotice('');
  };
  const show = async (annotation: DraftAnnotation) => {
    cancel();
    const request = new AbortController();
    navigation.current = request;
    try {
      const found = await draft.returnToSource(annotation.source, request.signal);
      if (request.signal.aborted) return;
      if (found) onFound(annotation);
      else setNotice('The source passage is unavailable. Your annotation is retained.');
    } catch {
      if (!request.signal.aborted) setNotice('Could not return to the source passage. Your annotation is retained.');
    }
  };
  return { notice, show, cancel };
}

function useHiddenCounts(annotations: readonly DraftAnnotation[], rowSelector: string, exposedHeight?: number) {
  const scroller = useRef<HTMLDivElement | null>(null);
  const [hidden, setHidden] = useState({ above: 0, below: 0 });
  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const measure = () => {
      const bounds = element.getBoundingClientRect();
      const rows = [...element.querySelectorAll(rowSelector)].map(row => row.getBoundingClientRect());
      const above = rows.filter(row => row.top < bounds.top - 1).length;
      const below = rows.filter(row => row.top + (exposedHeight ?? row.height) > bounds.bottom + 1).length;
      setHidden(previous => previous.above === above && previous.below === below ? previous : { above, below });
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    element.addEventListener('scroll', measure, { passive: true });
    measure();
    return () => { observer.disconnect(); element.removeEventListener('scroll', measure); };
  }, [annotations, rowSelector, exposedHeight]);
  const label = [hidden.above > 0 ? `↑ ${hidden.above} above` : '', hidden.below > 0 ? `${hidden.below} more below ↓` : ''].filter(Boolean).join(' · ');
  return { scroller, label };
}

function AnnotationEditor({ draft, annotation, disabled, onClose, onFound, onDelete, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotation: DraftAnnotation;
  disabled: boolean;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onDelete: (event: MouseEvent) => void;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-editor');
  const { notice, show } = useReturnToSource(draft, onFound);
  const locked = disabled || annotation.submission !== null;
  return (
    <SelectionDialog title={`Annotation ${annotation.number}`} onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-editor" footer={<>
      <button type="button" className="annotation-editor-delete" disabled={locked} onClick={event => onDelete(event.nativeEvent)}>Delete annotation</button>
      <button type="button" className="selection-dialog__apply" onClick={onClose}>Done</button>
    </>}>
      <div className="annotation-editor-source-heading">
        <span>Message #{annotation.source.sequenceId}</span>
        <button type="button" onClick={() => void show(annotation)}>Show in conversation <ArrowUpRight size={14} aria-hidden="true" /></button>
      </div>
      <blockquote>{annotation.source.quote}</blockquote>
      <label className="annotation-editor-label" htmlFor="draft-annotation-comment">Your comment</label>
      <textarea id="draft-annotation-comment" aria-label={`Annotation ${annotation.number} comment`} data-selection-dialog-autofocus={!locked || undefined} rows={4} value={annotation.body} disabled={locked} onChange={event => draft.edit(annotation.id, event.target.value)} />
      <p className="annotation-editor-status" role="status">{notice || (annotation.submission !== null ? 'Sending…' : 'Changes are saved to your draft as you type.')}</p>
    </SelectionDialog>
  );
}

interface DraftAnnotationCardsProps {
  draft: AnnotationDraft;
  annotations: readonly DraftAnnotation[];
  disabled: boolean;
}

/**
 * Replacing one dialog with another can put a destructive control under the pointer
 * that caused the change, where a repeated tap would activate it unread. The returned
 * predicate claims such a tap. It is positional rather than timed: interacting anywhere
 * else, or using the keyboard, releases it.
 */
function useRepeatedTapGuard(surface: string) {
  const lastTap = useRef<{ x: number; y: number } | null>(null);
  const guarded = useRef<{ x: number; y: number } | null>(null);
  const isNear = (point: { x: number; y: number }, event: MouseEvent) => Math.hypot(point.x - event.clientX, point.y - event.clientY) <= TAP_RADIUS;
  useEffect(() => {
    const down = (event: PointerEvent) => {
      lastTap.current = { x: event.clientX, y: event.clientY };
      if (guarded.current && !isNear(guarded.current, event)) guarded.current = null;
    };
    const key = () => { lastTap.current = null; guarded.current = null; };
    window.addEventListener('pointerdown', down, true);
    window.addEventListener('keydown', key, true);
    return () => { window.removeEventListener('pointerdown', down, true); window.removeEventListener('keydown', key, true); };
  }, []);
  useLayoutEffect(() => { guarded.current = lastTap.current; }, [surface]);
  return (event: MouseEvent) => {
    if (event.detail === 0 || !guarded.current || !isNear(guarded.current, event)) return false;
    if (event.detail === 1) guarded.current = null;
    return true;
  };
}

function AnnotationSheet({ draft, annotations, disabled, initialId, onClose, onFound, onEdit, onFocusRow, isRepeatedTap, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotations: readonly DraftAnnotation[];
  disabled: boolean;
  initialId: string | null;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onEdit: (annotation: DraftAnnotation) => void;
  onFocusRow: (id: string | null) => void;
  isRepeatedTap: (event: MouseEvent) => boolean;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-sheet');
  const { notice, show, cancel } = useReturnToSource(draft, onFound);
  const { scroller, label } = useHiddenCounts(annotations, '.annotation-sheet-row:not(.is-gone)');
  const previewId = useId();
  // Rows keep their place until the sheet closes: a departing row must not move
  // another row's Remove control under the pointer.
  const [held, setHeld] = useState<readonly Pick<DraftAnnotation, 'id' | 'number'>[]>(annotations);
  const [removedIds, setRemovedIds] = useState<ReadonlySet<string>>(new Set());
  const unseen = annotations.filter(annotation => !held.some(row => row.id === annotation.id));
  if (unseen.length) setHeld([...held, ...unseen]);
  const initialRow = annotations.find(annotation => annotation.id === initialId) ?? annotations[0];
  const done = useRef<HTMLButtonElement | null>(null);
  useEffect(() => {
    scroller.current?.querySelector('[data-selection-dialog-autofocus]')?.scrollIntoView?.({ block: 'nearest' });
  }, [scroller]);
  useEffect(() => {
    // Accepted rows can unmount under keyboard focus, which drops focus to the body.
    if (document.activeElement !== document.body) return;
    (scroller.current?.querySelector<HTMLElement>('.annotation-sheet-edit') ?? done.current)?.focus({ preventScroll: true });
  }, [annotations, scroller]);
  return (
    <SelectionDialog title="Attached notes" description={<span className="annotation-sheet-count"><span>{notesAttached(annotations.length)}</span><span>{label}</span></span>}
      onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-sheet" footer={<>
        <p className="annotation-sheet-status" role="status">{notice}</p>
        <button ref={done} type="button" className="selection-dialog__apply" onClick={onClose}>Done</button>
      </>}>
      <div ref={scroller} className="annotation-sheet-scroller">
        <ul className="annotation-sheet-list">
          {held.map(row => {
            const annotation = annotations.find(item => item.id === row.id);
            if (!annotation) return (
              <li className="annotation-sheet-row is-gone" key={row.id}>
                <span className="draft-annotation-number">{row.number}</span>
                <span>{removedIds.has(row.id) ? 'Removed' : 'No longer attached'}</span>
              </li>
            );
            const index = annotations.indexOf(annotation);
            const inFlight = annotation.submission !== null;
            const removeLocked = disabled || inFlight;
            return (
              <li className="annotation-sheet-row" key={annotation.id} data-annotation-id={annotation.id} onFocus={() => onFocusRow(annotation.id)} onBlur={() => onFocusRow(null)}>
                <button type="button" className="annotation-sheet-edit" aria-label={`${inFlight ? 'Inspect' : 'Edit'} annotation ${annotation.number}`} aria-haspopup="dialog"
                  aria-describedby={`${previewId}-${annotation.number}`}
                  data-selection-dialog-autofocus={annotation === initialRow || undefined}
                  onClick={() => onEdit(annotation)}>
                  <span className="draft-annotation-number">{annotation.number}</span>
                  <span className="draft-annotation-preview" id={`${previewId}-${annotation.number}`}>
                    <span className="draft-annotation-source">“{annotation.source.quote}”</span>
                    <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
                  </span>
                  {inFlight && <span className="draft-annotation-state">Sending…</span>}
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Show annotation ${annotation.number} in conversation`} onClick={() => void show(annotation)}>
                  <ArrowUpRight size={18} aria-hidden="true" />
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Remove annotation ${annotation.number}`} aria-disabled={removeLocked || undefined} onClick={event => {
                  if (removeLocked || isRepeatedTap(event.nativeEvent)) return;
                  cancel();
                  const adjacent = annotations[index + 1] ?? annotations[index - 1];
                  const next = adjacent && scroller.current?.querySelector<HTMLElement>(`[data-annotation-id="${adjacent.id}"] .annotation-sheet-edit`);
                  (next ?? done.current)?.focus({ preventScroll: event.detail > 0 });
                  setRemovedIds(new Set(removedIds).add(annotation.id));
                  draft.remove(annotation.id);
                }}>
                  <Trash2 size={18} aria-hidden="true" />
                </button>
              </li>
            );
          })}
        </ul>
      </div>
    </SelectionDialog>
  );
}

type View =
  | { kind: 'closed'; locatedId: string | null }
  | { kind: 'sheet'; initialId: string | null }
  | { kind: 'editor'; id: string };

const CLOSED: View = { kind: 'closed', locatedId: null };

export function DraftAnnotationCards({ draft, annotations, disabled }: DraftAnnotationCardsProps) {
  const compact = useIsCompactLayout();
  const [state, setState] = useState<{ draft: AnnotationDraft; view: View }>({ draft, view: CLOSED });
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const section = useRef<HTMLElement | null>(null);
  const restoreId = useRef<string | null>(null);
  const ownsFocus = useRef(false);
  // Resolved when focus moves, so it reflects the tier and the dialog present by then.
  const [restoreFocus] = useState<React.RefObject<HTMLElement | null>>(() => ({
    get current() {
      const open = document.querySelector<HTMLElement>('.annotation-sheet[open], .annotation-editor[open]');
      if (open) return open.contains(document.activeElement) ? document.activeElement as HTMLElement : open;
      const root = section.current;
      return root?.querySelector<HTMLElement>('.draft-annotation-chip')
        ?? root?.querySelector<HTMLElement>(`.draft-annotation[data-annotation-id="${restoreId.current}"]`)
        ?? root?.querySelector<HTMLElement>('.draft-annotation')
        ?? document.getElementById('message-input');
    },
  }));
  const setView = (view: View) => setState({ draft, view });
  const { view } = state;
  const isRepeatedTap = useRepeatedTapGuard(view.kind === 'editor' ? view.id : view.kind);
  const edited = view.kind === 'editor' ? annotations.find(annotation => annotation.id === view.id) : undefined;
  const orphaned = view.kind === 'editor' ? !edited : view.kind === 'sheet' && !compact;
  if (state.draft !== draft || orphaned) {
    setState({ draft, view: CLOSED });
    setFocusedId(null);
  }
  useLayoutEffect(() => {
    // The strips and the chip replace each other, taking focus with them.
    const active = document.activeElement;
    if (ownsFocus.current && (!active?.isConnected || active === document.body)) {
      restoreFocus.current?.focus({ preventScroll: true });
    }
  }, [compact, restoreFocus]);
  if (!annotations.length && view.kind !== 'sheet') return null;
  const focusRow = (id: string | null) => {
    if (id) restoreId.current = id;
    setFocusedId(id);
  };
  const close = () => { setFocusedId(null); setView(CLOSED); };
  const found = (annotation: DraftAnnotation) => {
    setFocusedId(null);
    setView({ kind: 'closed', locatedId: compact ? annotation.id : null });
  };
  const edit = (annotation: DraftAnnotation) => {
    restoreId.current = annotation.id;
    setView({ kind: 'editor', id: annotation.id });
  };
  const known = (id: string | null) => annotations.find(annotation => annotation.id === id)?.id;
  const emphasizedId = edited?.id ?? (compact
    ? view.kind === 'closed' ? view.locatedId : focusedId
    : known(hoveredId) ?? known(focusedId) ?? null);
  return (
    <section ref={section} className="draft-annotations" aria-label="Annotations"
      onFocus={event => { if (event.currentTarget.contains(event.target)) ownsFocus.current = true; }}
      onBlur={event => { if (event.currentTarget.contains(event.target)) ownsFocus.current = false; }}>
      <AnnotationSourceMarkers annotations={annotations} emphasizedId={emphasizedId} showAllNumbers={compact} />
      {!compact
        ? <AnnotationStack annotations={annotations} emphasizedId={emphasizedId} onHover={setHoveredId} onFocusStrip={focusRow} onSelect={edit} />
        : annotations.length > 0 && <button type="button" className="draft-annotation-chip" aria-haspopup="dialog" onBlur={() => {
          if (view.kind === 'closed' && view.locatedId) setView(CLOSED);
        }} onClick={() => setView({ kind: 'sheet', initialId: null })}>
          <span className="draft-annotation-chip-label">{notesAttached(annotations.length)}</span>
          <ChevronRight size={14} aria-hidden="true" />
        </button>}
      {compact && view.kind === 'sheet' && <AnnotationSheet draft={draft} annotations={annotations} disabled={disabled} initialId={view.initialId}
        onClose={close} onFound={found} onEdit={edit} onFocusRow={focusRow} isRepeatedTap={isRepeatedTap} restoreFocusRef={restoreFocus} />}
      {edited && <AnnotationEditor key={edited.id} draft={draft} annotation={edited} disabled={disabled}
        onClose={() => setView(compact ? { kind: 'sheet', initialId: edited.id } : CLOSED)} onFound={found} onDelete={event => {
          if (compact && isRepeatedTap(event)) return;
          const index = annotations.indexOf(edited);
          const adjacent = annotations[index + 1] ?? annotations[index - 1];
          restoreId.current = adjacent?.id ?? null;
          setView(compact && adjacent ? { kind: 'sheet', initialId: adjacent.id } : CLOSED);
          draft.remove(edited.id);
        }} restoreFocusRef={restoreFocus} />}
    </section>
  );
}

function AnnotationStack({ annotations, emphasizedId, onHover, onFocusStrip, onSelect }: {
  annotations: readonly DraftAnnotation[];
  emphasizedId: string | null;
  onHover: (id: string | null) => void;
  onFocusStrip: (id: string | null) => void;
  onSelect: (annotation: DraftAnnotation) => void;
}) {
  const previewId = useId();
  const { scroller, label } = useHiddenCounts(annotations, '.draft-annotation', STRIP_HEIGHT);
  return (
    <>
      <div className="draft-annotation-heading">
        <span>{annotations.length} annotation{annotations.length === 1 ? '' : 's'}</span>
        <span>{label}</span>
      </div>
      <div ref={scroller} className="draft-annotation-scroller" tabIndex={label ? 0 : undefined} aria-label="Scroll annotations">
        <div className="draft-annotation-stack">
          {annotations.map(annotation => (
            <button type="button" className={`draft-annotation${annotation.id === emphasizedId ? ' is-emphasized' : ''}`} key={annotation.id} data-annotation-id={annotation.id}
              aria-label={`Edit annotation ${annotation.number}`} aria-haspopup="dialog" aria-describedby={`${previewId}-${annotation.number}`}
              onPointerEnter={event => { if (event.pointerType !== 'touch') onHover(annotation.id); }} onPointerLeave={() => onHover(null)}
              onFocus={() => onFocusStrip(annotation.id)} onBlur={() => onFocusStrip(null)} onClick={() => onSelect(annotation)}>
              <span className="draft-annotation-number">{annotation.number}</span>
              <span className="draft-annotation-preview" id={`${previewId}-${annotation.number}`}>
                <span className="draft-annotation-source">“{annotation.source.quote}”</span>
                <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
              </span>
              {annotation.submission !== null && <span className="draft-annotation-state">Sending…</span>}
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          ))}
        </div>
      </div>
    </>
  );
}
